//! The server clock, with a configurable offset.
//!
//! Every deadline and session expiry goes through [`now`]. The offset exists
//! so tests can move the clock without waiting: a restart test that must land
//! past a 30-hour deadline sets `clock_offset_secs` in `[meetings]` and the
//! same code that would end a real overdue meeting runs, unmodified. It is a
//! test instrument, not a feature: production configurations leave it at 0.
//! See docs/adr/0016 for the restart proof that uses it.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

static OFFSET_SECS: AtomicI64 = AtomicI64::new(0);

/// Set the process-wide clock offset in seconds. Called once at startup,
/// from configuration.
pub fn set_offset(secs: i64) {
    OFFSET_SECS.store(secs, Ordering::Relaxed);
}

pub fn offset_secs() -> i64 {
    OFFSET_SECS.load(Ordering::Relaxed)
}

/// The server's idea of now: the wall clock plus the configured offset.
/// A negative offset before the epoch is impossible for a server clock and
/// saturates instead of panicking.
pub fn now() -> SystemTime {
    let off = offset_secs();
    if off >= 0 {
        SystemTime::now() + Duration::from_secs(off as u64)
    } else {
        SystemTime::now()
            .checked_sub(Duration::from_secs(off.unsigned_abs()))
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }
}
