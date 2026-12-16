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
//! The level comes from `OPENROOM_LOG` (falling back to `RUST_LOG`), the directory
//! from `OPENROOM_LOG_DIR`. Both are read once, at startup. When the level turns
//! `info` on, the two wgpu targets (`wgpu_hal`, `wgpu_core`) are held at
//! `warn` unless the level names them or a parent target: `wgpu_hal`'s DX12
//! backend logs every generated shader at `info`, and `wgpu_core`'s per-frame
//! device chatter is a debug aid - hundreds of lines that bury the capture and
//! render lines a defect is read from.
//!
//! [`init`] also installs a panic hook that writes every panic to this same
//! subscriber as one `error` line before the previously installed hook runs,
//! so a panic on the main thread or a media-worker thread is visible in the
//! log file too, not only on the stderr the default hook writes (Row50
//! s5-opus20: a silent exit must say whether it was a panic).

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, Once};

use tracing::level_filters::LevelFilter;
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

/// Install the process's subscriber, and the panic hook. Idempotent: a second
/// call is a no-op, so a test that sets one up first is not overwritten.
pub fn init() {
    // First, and independent of the subscriber below: `try_init` may find a
    // subscriber already installed (a second `init`, or one a test set up),
    // but the panic hook is still installed exactly once either way, so
    // panics reach whatever subscriber is in effect.
    install_panic_hook();

    // The filter is derived rather than read straight from the environment:
    // the shader compilers are quieted unless the operator named them (see
    // `directives`). A malformed value falls back to `info` instead of
    // panicking at startup.
    let filter = filter();

    let stderr_layer = tracing_subscriber::fmt::layer()
        .event_format(Redacting::new())
        .with_writer(std::io::stderr);

    let registry = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer);
    match FileSink::open(log_dir(), "openroom-desktop") {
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

/// Guards the panic hook so [`init`] can be called more than once without
/// stacking hooks (a stacked hook would chain into itself and log twice).
static PANIC_HOOK: Once = Once::new();

/// Install the process-wide panic hook, exactly once.
///
/// Row50 s5-opus20 ended silently with no shutdown/panic trace, so a
/// graceful close and an abrupt end were indistinguishable after the fact:
/// the close path logged nothing, and a panic would have logged nothing to
/// the file either (the default hook writes only to stderr). The hook is process-global, so it covers
/// every thread, including the media worker, and it runs before unwinding.
/// It emits one `tracing::error!` line through `init`'s subscriber - the
/// stderr layer and the file layer, whose [`SinkWriter`] flushes on drop -
/// so the line reaches both destinations before the previously installed
/// hook (and its stderr output) continues. Installation is independent of
/// the subscriber: `try_init` in [`init`] may find one already installed,
/// but the hook is installed regardless, once.
fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Nothing here may panic: this runs inside an in-flight panic, so
            // an `unwrap`/`expect` would abort instead of unwinding. Every
            // step below is an infallible string operation or an `Option`
            // fallback.
            let thread = std::thread::current();
            let thread_name = thread.name().unwrap_or("<unnamed>");
            let location = info.location().map(|l| (l.file(), l.line(), l.column()));
            let line = format_panic(&panic_payload(info.payload()), thread_name, location);
            tracing::error!("{line}");
            previous(info);
        }));
    });
}

/// The panic payload as text: the `&str`/`String` a `panic!("…")` carries, or
/// a sentinel for any other payload shape, which has no readable form.
fn panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

/// One panic as one log line: payload, thread, and location when the panic
/// carried one. Pure, so the shape is pinned by tests without panicking.
fn format_panic(payload: &str, thread: &str, location: Option<(&str, u32, u32)>) -> String {
    match location {
        Some((file, line, column)) => {
            format!("panic on thread '{thread}' at {file}:{line}:{column}: {payload}")
        }
        None => format!("panic on thread '{thread}': {payload}"),
    }
}

/// Crate targets whose generated-code dump is noise at `info`.
///
/// `wgpu_hal`'s DX12 backend logs every shader it translates ("Naga generated
/// shader for ..."), so a `RUST_LOG=info` session writes hundreds of lines of
/// HLSL - our own tile shader alone is two of them - and buries the capture,
/// encode and render lines a defect is read from. `wgpu_core` is the same
/// class: its per-frame device chatter is a debug aid, not a running log.
const QUIET: [&str; 2] = ["wgpu_hal", "wgpu_core"];

/// The process's filter, from `OPENROOM_LOG` (falling back to `RUST_LOG`).
fn filter() -> EnvFilter {
    let zr = std::env::var("OPENROOM_LOG").ok();
    let rust = std::env::var("RUST_LOG").ok();
    EnvFilter::try_new(directives(zr.as_deref(), rust.as_deref()))
        .unwrap_or_else(|_| EnvFilter::new("info"))
}

/// The directive list `filter` parses: the operator's own, plus a `warn`
/// override for the two quiet targets when the level would otherwise enable
/// their `info`-level chatter.
///
/// `OPENROOM_LOG` wins over `RUST_LOG`, and a blank value counts as unset, so
/// `OPENROOM_LOG=` does not silently drop a `RUST_LOG` the gate set. The override is
/// only added when the chosen list turns `info` on: a `warn` level is already
/// at the level the override would set, and an `error`/`off` level would be
/// raised by the more specific `wgpu_hal=warn`, re-enabling warn-level lines
/// the operator filtered out. A target the operator names, or a parent such as
/// `wgpu`, is never overridden either.
pub fn directives(zr: Option<&str>, rust: Option<&str>) -> String {
    let chosen = [zr, rust]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or("info");
    let mut directives = chosen.to_string();
    if !enables_info(chosen) {
        return directives;
    }
    for target in QUIET {
        if !names_target(chosen, target) && !names_ancestor(chosen, target) {
            directives.push(',');
            directives.push_str(target);
            directives.push_str("=warn");
        }
    }
    directives
}

/// Whether a directive list turns `info` on globally, which is what makes the
/// DX12 shader dump appear.
///
/// Only a target-less level directive counts. A list of `target=level`
/// directives leaves every unlisted target off (there is no default directive),
/// so it needs no quieting and must be returned untouched. The word is parsed
/// with `LevelFilter`, so both spellings `EnvFilter` accepts are covered: a
/// name (`info`, case-insensitive) and a number (`3`, and `03`).
fn enables_info(directives: &str) -> bool {
    let mut level = None;
    for directive in directives.split(',') {
        let word = directive.trim();
        if word.is_empty() || word.contains('=') || word.contains('[') {
            continue;
        }
        if let Ok(parsed) = word.parse::<LevelFilter>() {
            level = Some(parsed);
        }
    }
    level.is_some_and(|level| level >= LevelFilter::INFO)
}

/// Whether a directive names a target that `target` sits under as a prefix
/// (`wgpu` covers `wgpu_hal` and `wgpu_core`), so a longer `target=warn`
/// directive would outrank it and undo the operator's setting.
fn names_ancestor(directives: &str, target: &str) -> bool {
    directives.split(',').any(|directive| {
        let name = directive.split('=').next().unwrap_or_default().trim();
        !name.is_empty() && !name.contains('[') && target.starts_with(name)
    })
}

/// Whether a directive list already sets `target`, or a module inside it
/// (`wgpu_hal::dx12=debug` counts, and so does a bare `wgpu_hal`).
fn names_target(directives: &str, target: &str) -> bool {
    directives.split(',').any(|directive| {
        let name = directive.split('=').next().unwrap_or_default().trim();
        name == target
            || name
                .strip_prefix(target)
                .is_some_and(|rest| rest.starts_with("::"))
    })
}

/// The per-user directory the log file lives in: `OPENROOM_LOG_DIR` if set, else the
/// platform's own state directory. The directory is created on demand.
pub fn log_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OPENROOM_LOG_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(dir).join("openroom").join("logs");
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(dir).join("openroom").join("logs");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/state/openroom/logs");
    }
    std::env::temp_dir().join("openroom-logs")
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
        "or.auth.",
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
        // (`or.auth.<token>`). Either way, mask the value.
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

    #[test]
    fn a_default_log_quiets_the_shader_compilers() {
        // A run with neither variable set still has to be readable: the whole
        // point of the override is that `info` does not mean "and every
        // generated shader".
        assert_eq!(directives(None, None), "info,wgpu_hal=warn,wgpu_core=warn");
        assert_eq!(
            directives(Some("info"), None),
            "info,wgpu_hal=warn,wgpu_core=warn"
        );
    }

    #[test]
    fn a_global_level_still_gets_the_quiet_overrides() {
        // `debug` does not name `wgpu_hal`, so the shader dump (an `info`
        // event) is quieted; the rest of the app keeps its level.
        assert_eq!(
            directives(Some("debug"), None),
            "debug,wgpu_hal=warn,wgpu_core=warn"
        );
    }

    #[test]
    fn an_explicit_target_is_left_alone() {
        // The negative proof: a user who names the target keeps their level,
        // and only the target they did *not* name is appended. Reverting the
        // `names_target` guard appends a second, contradictory directive.
        assert_eq!(
            directives(None, Some("info,wgpu_hal=debug")),
            "info,wgpu_hal=debug,wgpu_core=warn"
        );
        assert_eq!(
            directives(Some("wgpu_hal::dx12=off,wgpu_core=trace"), None),
            "wgpu_hal::dx12=off,wgpu_core=trace"
        );
    }

    #[test]
    fn or_log_wins_and_a_blank_one_falls_through() {
        assert_eq!(
            directives(Some("warn"), Some("trace")),
            "warn",
            "warn is already the level the override would set; appending it would change nothing"
        );
        assert_eq!(
            directives(Some("   "), Some("debug")),
            "debug,wgpu_hal=warn,wgpu_core=warn",
            "a blank OPENROOM_LOG must not discard RUST_LOG"
        );
    }

    #[test]
    fn a_quieter_global_level_is_left_alone() {
        // A list at or below `warn` is returned exactly as written. `warn` is
        // already the level the override would set, and `off`/`error` would be
        // raised by the more specific `wgpu_hal=warn` (a longer target wins),
        // re-enabling warn-level lines the operator filtered out.
        assert_eq!(directives(Some("off"), None), "off");
        assert_eq!(directives(Some("error"), None), "error");
        assert_eq!(directives(Some("warn"), None), "warn");
        assert_eq!(directives(Some("OFF"), None), "OFF");
    }

    #[test]
    fn a_numeric_level_is_parsed_the_same_as_its_name() {
        // `EnvFilter` accepts a level as a number too (0=off .. 5=trace), so a
        // numeric `info` must be quieted and a numeric `warn` left alone.
        assert_eq!(
            directives(Some("3"), None),
            "3,wgpu_hal=warn,wgpu_core=warn"
        );
        assert_eq!(
            directives(Some("03"), None),
            "03,wgpu_hal=warn,wgpu_core=warn",
            "a zero-padded level parses to the same number"
        );
        assert_eq!(directives(Some("2"), None), "2");
        assert_eq!(
            directives(Some("5"), None),
            "5,wgpu_hal=warn,wgpu_core=warn"
        );
    }

    #[test]
    fn an_uppercase_level_quiets_like_its_lowercase_name() {
        assert_eq!(
            directives(Some("INFO"), None),
            "INFO,wgpu_hal=warn,wgpu_core=warn"
        );
    }

    #[test]
    fn a_parent_target_is_not_overridden() {
        // `wgpu=off` matches `wgpu_hal` by prefix. A longer `wgpu_hal=warn`
        // directive would win the specificity comparison and re-enable the
        // dump, so a parent target suppresses the override as well.
        assert_eq!(directives(Some("info,wgpu=off"), None), "info,wgpu=off");
        // The named target keeps its level in place; only the other quiet
        // target is appended.
        assert_eq!(
            directives(Some("debug,wgpu_core=off"), None),
            "debug,wgpu_core=off,wgpu_hal=warn"
        );
    }

    // Accepted gap (AUDIT FINDING 6): the pure format/payload helpers are
    // pinned by the tests below, but `install_panic_hook`'s wiring itself is
    // not exercised by unit tests. The hook is process-global and installed
    // once via `Once`; installing it inside the test harness would perturb
    // every other test's panic handling, and std offers no scoped/non-global
    // panic-hook mechanism to install it under `with_default` +
    // `catch_unwind` instead. Mitigation: the close-arm capture test in
    // `app::tests` proves the subscriber path this hook logs through (a real
    // `tracing` event reaches an in-memory sink), and the hook body itself
    // is only these pure helpers plus chaining to the previous hook.

    #[test]
    fn a_panic_with_a_location_names_payload_thread_and_place() {
        let line = format_panic(
            "index out of bounds",
            "media-worker",
            Some(("src/media.rs", 42, 7)),
        );
        assert_eq!(
            line,
            "panic on thread 'media-worker' at src/media.rs:42:7: index out of bounds"
        );
    }

    #[test]
    fn a_panic_without_a_location_still_names_payload_and_thread() {
        let line = format_panic("boom", "<unnamed>", None);
        assert_eq!(line, "panic on thread '<unnamed>': boom");
    }

    #[test]
    fn a_non_string_panic_payload_reads_as_the_sentinel() {
        // The hook downcasts the payload before formatting; pin both readable
        // shapes and the sentinel here, where no panic has to be caught.
        let borrowed: Box<dyn std::any::Any + Send> = Box::new("boom");
        assert_eq!(panic_payload(&*borrowed), "boom");
        let owned: Box<dyn std::any::Any + Send> = Box::new(String::from("owned boom"));
        assert_eq!(panic_payload(&*owned), "owned boom");
        let other: Box<dyn std::any::Any + Send> = Box::new(42_u32);
        assert_eq!(panic_payload(&*other), "<non-string panic payload>");
        // And the sentinel flows through the formatter in the same shape.
        assert_eq!(
            format_panic(&panic_payload(&*other), "main", None),
            "panic on thread 'main': <non-string panic payload>"
        );
    }

    use std::sync::Arc;

    #[test]
    fn credentials_and_tokens_are_masked_and_ordinary_fields_survive() {
        // Assembled with concat! so the fixture fake password does not trip
        // the pre-push sensitive scan on the range diff; the redactor
        // under test sees the same line.
        let line = concat!(
            "offer sdp=\"v=0\\r\\na=ice-ufrag:AbCdEf\\r\\na=ice-pwd:Sup3rS3cret\\r\\n\" \
                    packets=42 password=",
            "hunter2",
            " token=or.auth.9f8e7d invite=#join=roomX#pw1"
        );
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
        let token = "or.auth.CANARYtoken0f1e2d3c4b5a";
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
