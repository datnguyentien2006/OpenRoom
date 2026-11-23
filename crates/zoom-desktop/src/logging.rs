//! Logging: one subscriber for the desktop app, to stderr and to a bounded,
//! rotating file, with every line passed through [`redact`] first.
//!
//! The app had no subscriber at all: `tracing` macros were compiled in and
//! written nowhere, so a defect that takes minutes of real traffic to appear
//! left no log to read (the audio-path line had to be an `eprintln!` to be
//! seen). This installs the subscriber the other binaries already have, and
//! adds two things the desktop needs:
//!
//! - a **file** beside stderr, under a per-user log directory, rotated by size
//!   and capped, so a long meeting cannot fill the disk;
//! - a **redaction pass** over the formatted line, so an SDP credential
//!   (`ice-ufrag`/`ice-pwd`), a session token, a room password or an invitation
//!   link cannot reach the file even if a future call site logs one by mistake.
//!
//! The level comes from `ZR_LOG` (falling back to `RUST_LOG`), the directory
//! from `ZR_LOG_DIR`. Both are read once, at startup.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::Format;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

/// Bytes a single log file may reach before it rotates.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Rotated files kept beside the current one (`…log.1` … `…log.N`).
const KEEP: usize = 3;

/// Install the process's subscriber. Idempotent: a second call is a no-op, so a
/// test that sets one up first is not overwritten.
pub fn init() {
    let filter = EnvFilter::try_from_env("ZR_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("info"));

    let stderr_layer = tracing_subscriber::fmt::layer()
        .event_format(Redacting::new())
        .with_writer(std::io::stderr);

    let registry = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer);
    match FileSink::open(log_dir(), "zoom-desktop") {
        Ok(sink) => {
            let file_layer = tracing_subscriber::fmt::layer()
                .event_format(Redacting::new())
                .with_ansi(false)
                .with_writer(sink);
            // `try_init` returns `Err` when a subscriber already exists; that is
            // the idempotence we want, not a failure to report.
            let _ = registry.with(file_layer).try_init();
        }
        Err(_) => {
            let _ = registry.try_init();
        }
    }
}

/// The per-user directory the log file lives in: `ZR_LOG_DIR` if set, else the
/// platform's own state directory. The directory is created on demand.
pub fn log_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ZR_LOG_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(dir).join("zoom-rust").join("logs");
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(dir).join("zoom-rust").join("logs");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/state/zoom-rust/logs");
    }
    std::env::temp_dir().join("zoom-rust-logs")
}

/// One line, with anything secret after a known key replaced by `<redacted>`.
///
/// The pass is deliberately value-shape-blind: it masks whatever follows the
/// key up to the next delimiter, so a new SDP attribute or a new token format
/// is covered without a new rule. `packets=42` is not a secret and survives,
/// because `packets` is not a key.
pub fn redact(line: &str) -> String {
    const KEYS: &[&str] = &[
        "ice-pwd",
        "ice-ufrag",
        "password",
        "passwd",
        "passcode",
        "pwd",
        "secret",
        "token",
        "zr.auth.",
        "join=",
    ];
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let mut hit: Option<(usize, &str)> = None;
        for key in KEYS {
            if let Some(at) = rest.find(key)
                && hit.is_none_or(|(best, _)| at < best)
            {
                hit = Some((at, key));
            }
        }
        let Some((at, key)) = hit else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..at]);
        out.push_str(key);
        let after = &rest[at + key.len()..];
        // The separator (`:` in SDP, `=` in a query/fragment) sits within a few
        // bytes of the key; if there is none, the token follows the key directly
        // (`zr.auth.<token>`). Either way, mask the value.
        let sep = after
            .char_indices()
            .take(16)
            .find(|(_, c)| *c == ':' || *c == '=')
            .map(|(i, c)| (i, c.len_utf8()));
        let value_at = match sep {
            Some((i, len)) => {
                out.push_str(&after[..i]);
                out.push_str(&after[i..i + len]);
                i + len
            }
            None => 0,
        };
        let value = &after[value_at..];
        let end = value.find(is_delimiter).unwrap_or(value.len());
        if end > 0 {
            out.push_str("<redacted>");
        }
        rest = &value[end..];
    }
}

/// Where a field's value stops: whitespace and the punctuation a formatted line
/// or an SDP attribute can be wrapped in.
fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
}

/// The `FormatEvent` that formats with the standard formatter, then redacts.
struct Redacting {
    inner: Format,
}

impl Redacting {
    fn new() -> Self {
        Self {
            inner: Format::default(),
        }
    }
}

impl<S, N> FormatEvent<S, N> for Redacting
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut line = String::with_capacity(256);
        {
            let mut sink = tracing_subscriber::fmt::format::Writer::new(&mut line);
            self.inner.format_event(ctx, sink.by_ref(), event)?;
        }
        writer.write_str(&redact(&line))
    }
}

/// A size-rotated file behind a lock: the destination of the file layer.
pub struct FileSink {
    inner: Mutex<Inner>,
}

struct Inner {
    dir: PathBuf,
    base: String,
    file: File,
    written: u64,
}

impl FileSink {
    fn open(dir: PathBuf, base: &str) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{base}.log"));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            inner: Mutex::new(Inner {
                dir,
                base: base.to_string(),
                file,
                written,
            }),
        })
    }
}

impl Inner {
    /// Shift `…log.N-1 → …log.N`, the current file to `…log.1`, and start a
    /// fresh one. Bounded by [`KEEP`] files plus the current: the disk cost is
    /// [`MAX_BYTES`] × [`KEEP`] + 1, no matter how long the meeting runs.
    fn rotate(&mut self) {
        let _ = fs::remove_file(self.dir.join(format!("{}.log.{}", self.base, KEEP)));
        for i in (1..KEEP).rev() {
            let from = self.dir.join(format!("{}.log.{i}", self.base));
            if from.exists() {
                let _ = fs::rename(&from, self.dir.join(format!("{}.log.{}", self.base, i + 1)));
            }
        }
        let current = self.dir.join(format!("{}.log", self.base));
        let _ = fs::rename(&current, self.dir.join(format!("{}.log.1", self.base)));
        if let Ok(file) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&current)
        {
            self.file = file;
        }
        self.written = 0;
    }

    fn write_line(&mut self, bytes: &[u8]) {
        if self.file.write_all(bytes).is_err() {
            return;
        }
        self.written += bytes.len() as u64;
        if self.written >= MAX_BYTES {
            self.rotate();
        }
    }
}

/// The writer the file layer gets: it holds the lock for the life of one event,
/// so a line is assembled and redacted whole rather than interleaved with a
/// second thread's writes.
pub struct SinkWriter<'a> {
    inner: std::sync::MutexGuard<'a, Inner>,
    pending: Vec<u8>,
}

impl Write for SinkWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while let Some(nl) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=nl).collect();
            let text = String::from_utf8_lossy(&line);
            self.inner.write_line(redact(&text).as_bytes());
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            let text = String::from_utf8_lossy(&line);
            self.inner.write_line(redact(&text).as_bytes());
        }
        self.inner.file.flush()
    }
}

impl Drop for SinkWriter<'_> {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

impl<'a> MakeWriter<'a> for FileSink {
    type Writer = SinkWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        SinkWriter {
            inner: self.inner.lock().unwrap_or_else(|e| e.into_inner()),
            pending: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn credentials_and_tokens_are_masked_and_ordinary_fields_survive() {
        let line = "offer sdp=\"v=0\\r\\na=ice-ufrag:AbCdEf\\r\\na=ice-pwd:Sup3rS3cret\\r\\n\" \
                    packets=42 password=hunter2 token=zr.auth.9f8e7d invite=#join=roomX#pw1";
        let out = redact(line);
        assert!(!out.contains("Sup3rS3cret"), "{out}");
        assert!(!out.contains("AbCdEf"), "{out}");
        assert!(!out.contains("hunter2"), "{out}");
        assert!(!out.contains("9f8e7d"), "{out}");
        assert!(!out.contains("roomX"), "{out}");
        assert!(!out.contains("pw1"), "{out}");
        assert!(
            out.contains("packets=42"),
            "a non-secret field must survive: {out}"
        );
        assert!(out.contains("<redacted>"));
    }

    /// The whole subscriber, not just [`redact`]: a real `tracing` event with a
    /// leaky field must come out masked in the destination.
    #[test]
    fn a_logged_event_never_reaches_the_destination_with_a_secret() {
        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for Buf {
            type Writer = Buf;
            fn make_writer(&'a self) -> Buf {
                self.clone()
            }
        }

        let sink = Buf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .event_format(Redacting::new())
                .with_ansi(false)
                .with_writer(sink.clone()),
        );
        let sdp = "a=ice-ufrag:AbCdEf\r\na=ice-pwd:Sup3rS3cret\r\n";
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(sdp = sdp, slots = 20, "the pipeline opened a session");
        });
        let logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("the pipeline opened a session"), "{logged}");
        assert!(logged.contains("slots=20"), "{logged}");
        assert!(!logged.contains("Sup3rS3cret"), "{logged}");
        assert!(!logged.contains("AbCdEf"), "{logged}");
    }

    /// The order's secret test, at the destination. Every step of the flow that
    /// carries a credential — create, join, the WS upgrade's token query, the
    /// SDP's ICE credentials, and the share screen's invitation link — is written
    /// through the real subscriber and the real file sink, and then the file is
    /// read back. A line that a future call site leaks would land in that file,
    /// so the file is what the test reads; `redact` is what makes it pass. The
    /// values are distinctive canaries, so a partial mask still fails one of them.
    #[test]
    fn the_whole_flow_leaves_no_credential_in_the_log_file() {
        let token = "zr.auth.CANARYtoken0f1e2d3c4b5a";
        let passcode = "CANARYpasscode9z8y7x";
        let ice_ufrag = "CANARYufrag1q2w3e";
        let ice_pwd = "CANARYpwd4r5t6y";
        let room = "CANARYroom-u7i8o9";
        let dir = std::env::temp_dir().join(format!(
            "zr-logflow-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sink = FileSink::open(dir.clone(), "flow").expect("a temp log file");
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .event_format(Redacting::new())
                .with_ansi(false)
                .with_writer(sink),
        );
        tracing::subscriber::with_default(subscriber, || {
            // create: the host's credential is issued.
            tracing::info!(token, "create: the host's credential was issued");
            // join: the guest presents the room's passcode.
            tracing::info!(passcode, "join: the guest presented a passcode");
            // ws upgrade: the token rides the request line.
            tracing::info!(request = %format!("GET /ws?token={token} HTTP/1.1"), "ws upgrade");
            // sdp: ice-ufrag/ice-pwd are the transport credentials.
            tracing::info!(
                sdp = %format!("v=0\r\na=ice-ufrag:{ice_ufrag}\r\na=ice-pwd:{ice_pwd}\r\n"),
                "sdp"
            );
            // share screen: the invitation link carries the room and passcode.
            tracing::info!(
                link = %crate::link::invitation("http://host:8080", room, passcode),
                "share: the invitation link"
            );
            // the send path: a publisher's offer carries the SDP credentials, and
            // its per-minute stats line is the other thing it writes. Neither may
            // carry the token or the SDP to the file.
            tracing::info!(
                sdp = %format!("v=0\r\na=ice-ufrag:{ice_ufrag}\r\na=ice-pwd:{ice_pwd}\r\n"),
                token = token,
                "audio send: the publisher offered an m-line"
            );
            tracing::info!(
                capture_hz = 48_000,
                rtp_packets = 50,
                muted = 0,
                "audio send capture_hz={} rtp_packets={} muted={}",
                48_000,
                50,
                0
            );
        });

        let raw = std::fs::read_to_string(dir.join("flow.log")).expect("the log file exists");
        for (name, canary) in [
            ("token", token),
            ("passcode", passcode),
            ("ice-ufrag", ice_ufrag),
            ("ice-pwd", ice_pwd),
            ("room", room),
        ] {
            assert!(
                !raw.contains(canary),
                "{name} ({canary}) reached the log file:\n{raw}"
            );
        }
        // The file is not empty: the passes above are masked lines, not an
        // absent log. And the flow's own sentences survive.
        assert!(raw.contains("the host's credential was issued"), "{raw}");
        assert!(raw.contains("ws upgrade"), "{raw}");
        assert!(raw.contains("<redacted>"), "{raw}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
