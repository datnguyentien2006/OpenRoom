//! Wall-clock timing trace for one measurement run (`OPENROOM_HOP_TRACE=<path>`).
//!
//! Step 6D lines one screen frame up at three hops that live in three
//! processes: the browser publisher, this SFU, and the desktop subscriber. Every
//! process on the host reads the same clock, so one appended line per event,
//! stamped in Unix milliseconds, is enough to say which hop saw a gap first.
//! Fields are the ones this hop already has in scope; a reader splits lines by
//! `k`.
//!
//! Off unless `OPENROOM_HOP_TRACE` names a file. (`OPENROOM_TRACE` is taken by a client-side
//! audio-logging flag, so it must not be reused here.) Nothing in the product
//! reads the output, and [`emit`] takes a lazy [`std::fmt::Arguments`], so an
//! untraced run pays one atomic load rather than a formatted string. The client
//! crate carries the same module — the two crates share no production
//! dependency, so the ~50 lines are duplicated on purpose.

use std::fmt;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

struct Sink {
    file: Mutex<std::fs::File>,
}

static SINK: OnceLock<Option<Sink>> = OnceLock::new();

fn unix_ms_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn sink() -> Option<&'static Sink> {
    SINK.get_or_init(|| {
        let path = std::env::var_os("OPENROOM_HOP_TRACE")?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        Some(Sink {
            file: Mutex::new(file),
        })
    })
    .as_ref()
}

/// One JSON object: `{"k":<kind>,"t":<unix ms>,<fields>}`. `fields` is the
/// caller's tail, already quoted and comma-separated, so a hop writes only what
/// it has and an absent field is absent rather than zero.
fn line(kind: &str, t_ms: f64, fields: fmt::Arguments<'_>) -> String {
    format!("{{\"k\":\"{kind}\",\"t\":{t_ms:.3}{fields}}}")
}

/// Append one line, or nothing at all when `OPENROOM_HOP_TRACE` is unset.
pub fn emit(kind: &str, fields: fmt::Arguments<'_>) {
    let Some(s) = sink() else {
        return;
    };
    let Ok(mut file) = s.file.lock() else {
        return;
    };
    let _ = writeln!(file, "{}", line(kind, unix_ms_now(), fields));
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn a_line_is_one_json_object() {
        assert_eq!(
            line(
                "out",
                1_700_000_000_123.456_7,
                format_args!(",\"ts\":90,\"sub\":8")
            ),
            "{\"k\":\"out\",\"t\":1700000000123.457,\"ts\":90,\"sub\":8}"
        );
    }

    #[test]
    fn no_fields_is_still_a_whole_object() {
        assert_eq!(
            line("x", 1.0, format_args!("")),
            "{\"k\":\"x\",\"t\":1.000}"
        );
    }
}
