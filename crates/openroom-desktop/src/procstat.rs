//! `/proc` CPU accounting, in one place.
//!
//! Two callers read the same file format for different questions, and the
//! difference is the *path*, not the parser:
//!
//! - the app's media thread asks how much **this thread** has cost
//!   (`/proc/thread-self/stat`) — the decode governor's budget is the pipeline's
//!   CPU, per [ADR-0027](../../../docs/adr/0027-decode-budget-is-the-media-thread.md);
//! - the budget probe asks how much **the process** has cost
//!   (`/proc/self/stat`) and, for the per-thread split, each task
//!   (`/proc/self/task/<tid>/stat`).
//!
//! `stat` reports CPU in clock ticks, and USER_HZ is 100 on every Linux this
//! runs on; reading the file's own value would need `sysconf`, i.e. a libc call
//! these crates do not make. The constant is stated at the call sites rather
//! than assumed silently.
//!
//! Nothing here exists on Windows, where `/proc` is not mounted: every reader
//! returns `None`, and both callers treat that as "no measurement" rather than
//! as zero.

/// `utime + stime` from the `stat` file at `path`, in clock ticks.
pub fn ticks(path: &str) -> Option<u64> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_stat_ticks(&raw)
}

/// `se.sum_exec_runtime` from the `schedstat` file at `path`, in nanoseconds.
///
/// This is the reading *task's* own CPU, not the process total (`stat` above):
/// `/proc/self/schedstat` follows the calling thread, which is what a per-frame
/// cost wants — the work the frame did, not the sum of every thread's. The probe
/// and the render governor both read it this way.
pub fn schedstat_ns(path: &str) -> Option<u64> {
    parse_schedstat(&std::fs::read_to_string(path).ok()?)
}

/// The `schedstat` line's first field, `se.sum_exec_runtime`, in nanoseconds.
pub fn parse_schedstat(raw: &str) -> Option<u64> {
    raw.split_whitespace().next()?.parse().ok()
}

/// The stat file's second field is `(comm)` and may contain spaces and parens,
/// so the fields are counted from the *last* `)`, not from the start.
pub fn parse_stat_ticks(raw: &str) -> Option<u64> {
    let close = raw.rfind(')')?;
    let rest = &raw[close + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After `)`: state is field 3, so utime (14) and stime (15) are at 11 and 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_ticks_are_counted_after_the_command_name() {
        // A comm with spaces and parentheses is legal and would shift every
        // field if the parser counted from the left.
        let raw = "1234 (openroom (desk) top) S 1 2 3 4 5 6 7 8 9 10 111 222 13 14";
        assert_eq!(parse_stat_ticks(raw), Some(333));
        assert_eq!(parse_stat_ticks("garbage"), None);
    }

    #[test]
    fn an_unreadable_path_is_no_measurement_not_zero() {
        assert_eq!(ticks("/proc/does-not-exist/stat"), None);
        assert_eq!(schedstat_ns("/proc/does-not-exist/schedstat"), None);
    }

    #[test]
    fn schedstat_is_read_from_its_first_field() {
        // Field 1 is `se.sum_exec_runtime`, the task's own CPU in nanoseconds;
        // the rest of the line is scheduling counters this crate does not use.
        assert_eq!(parse_schedstat("123456789 42 7\n"), Some(123_456_789));
        assert_eq!(parse_schedstat(""), None);
        assert_eq!(parse_schedstat("not-a-number 1"), None);
    }
}
