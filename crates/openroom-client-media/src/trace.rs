//! Wall-clock timing trace for one measurement run (`OPENROOM_HOP_TRACE=<path>`).
//!
//! Step 6D lines one screen frame up at three hops that live in three
//! processes: the browser publisher, the SFU, and this subscriber. Every process
//! on the host reads the same clock, so one appended line per event, stamped in
//! Unix milliseconds, is enough to say which hop saw a gap first.
//!
//! A line stamped at emit time says when *we* saw the unit; the media path
//! already carries the arrival `Instant` of a unit's first packet, so
//! [`unix_ms_of`] puts that on the same clock and the two together say how long
//! the unit sat between its first packet and this process's hand-off.
//!
//! Off unless `OPENROOM_HOP_TRACE` names a file. (`OPENROOM_TRACE` is taken: `jitter.rs`
//! reads it as a boolean.) Nothing in the product reads the output, and an
//! untraced run pays one atomic load rather than a formatted string. `emit`
//! takes `fmt::Arguments`, but `format_args!` still evaluates its argument
//! *expressions* eagerly, so the one non-trivial argument — the wall clock of a
//! unit's first packet — is passed as [`UnixMsOf`], a `Display` that computes the
//! value only if the line is actually formatted. The SFU crate carries the same
//! module — the two crates share no production dependency (`openroom-media` is only
//! a dev-dependency here), so the ~50 lines are duplicated on purpose.

use std::fmt;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Sink {
    file: Mutex<std::fs::File>,
}

static SINK: OnceLock<Option<Sink>> = OnceLock::new();
/// A monotonic instant paired with the wall clock at it, so a packet's arrival
/// `Instant` can be written in Unix milliseconds. Set when the sink opens.
static BASE: OnceLock<(Instant, f64)> = OnceLock::new();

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
        let _ = BASE.set((Instant::now(), unix_ms_now()));
        Some(Sink {
            file: Mutex::new(file),
        })
    })
    .as_ref()
}

/// The Unix-millisecond wall clock at a monotonic `Instant` from this process.
///
/// Saturates to the base instant for one that predates it, so the first unit of
/// a run is off by at most the few milliseconds before the first line rather
/// than by a wrong epoch.
pub fn unix_ms_of(at: Instant) -> f64 {
    let (t0, w0) = *BASE.get_or_init(|| (Instant::now(), unix_ms_now()));
    w0 + at.saturating_duration_since(t0).as_secs_f64() * 1000.0
}

/// [`unix_ms_of`] as a `Display`, so a `format_args!` argument that carries it is
/// computed only when a trace line is written. An untraced run never formats the
/// arguments, so this `Display` never runs.
pub struct UnixMsOf(pub Instant);

impl fmt::Display for UnixMsOf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.3}", unix_ms_of(self.0))
    }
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
    use super::{UnixMsOf, line, unix_ms_of};
    use std::time::Instant;

    #[test]
    fn the_wall_clock_is_positive_and_monotonic() {
        let early = Instant::now();
        let late = Instant::now();
        let a = unix_ms_of(early);
        let b = unix_ms_of(late);
        assert!(a > 0.0, "unix ms must be a real epoch, got {a}");
        assert!(b >= a, "a later instant must not map earlier: {b} < {a}");
    }

    #[test]
    fn the_display_wrapper_prints_milliseconds_to_three_decimals() {
        let s = format!("{}", UnixMsOf(Instant::now()));
        let (whole, frac) = s.split_once('.').expect("a decimal point");
        assert!(whole.parse::<u64>().is_ok(), "whole part: {whole}");
        assert_eq!(frac.len(), 3, "three decimals: {s}");
    }

    #[test]
    fn a_line_is_one_json_object() {
        assert_eq!(
            line(
                "in",
                1_700_000_000_123.456_7,
                format_args!(",\"ts\":90,\"kb\":12")
            ),
            "{\"k\":\"in\",\"t\":1700000000123.457,\"ts\":90,\"kb\":12}"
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
