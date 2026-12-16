//! The server clock, with a configurable offset.
//!
//! Every deadline and session expiry goes through [`now`]. The offset exists
//! so tests can move the clock without waiting: a restart test that must land
//! past a configured deadline sets `clock_offset_secs` in `[meetings]` and the
//! same code that would end a real overdue meeting runs, unmodified. It is a
//! test instrument, not a feature, and it is gated as one: a nonzero offset is
//! refused at startup unless [`TEST_CLOCK_ENV`] is set, and it says so in the
//! log when it is active. Production configurations leave it at 0.
//! See docs/adr/0016 for the restart proof that uses it.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

/// The environment flag a process must carry before a nonzero offset is
/// honoured. Named for the rule, not the test: anything that finds this set
/// knows the process's clock is not the wall clock.
pub const TEST_CLOCK_ENV: &str = "OPENROOMD_TEST_CLOCK";

static OFFSET_SECS: AtomicI64 = AtomicI64::new(0);

/// Set the process-wide clock offset in seconds. Private on purpose: the only
/// way in is [`install_offset`], which can refuse.
fn set_offset(secs: i64) {
    OFFSET_SECS.store(secs, Ordering::Relaxed);
}

/// Whether the test-only flag is set. Exactly `1` counts — a stray
/// `OPENROOMD_TEST_CLOCK=0` or an empty value must not quietly arm the clock.
pub fn test_clock_allowed() -> bool {
    std::env::var(TEST_CLOCK_ENV).as_deref() == Ok("1")
}

/// Install the configured offset, or refuse.
///
/// Zero is always fine and is the deployment's value. A nonzero offset bends
/// every deadline in the process, so without `allowed` it is an error the
/// caller must turn into a failed start: a config copied from a test kit
/// stops the server instead of silently re-dating every meeting. When it is
/// allowed it announces itself, because a log where an offset is active and
/// unmentioned is a log that cannot be trusted.
pub fn install_offset(secs: i64, allowed: bool) -> Result<(), String> {
    if secs == 0 {
        set_offset(0);
        return Ok(());
    }
    if !allowed {
        return Err(format!(
            "clock_offset_secs = {secs} is a test instrument, not a deployment \
             setting; it is refused unless {TEST_CLOCK_ENV}=1 is set"
        ));
    }
    set_offset(secs);
    tracing::warn!(
        offset_secs = secs,
        flag = TEST_CLOCK_ENV,
        "TEST CLOCK ACTIVE: every deadline and session expiry in this process is \
         shifted by {secs}s — this must never run as a deployment"
    );
    Ok(())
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

/// A clock as a value a handler can read.
///
/// A deployment always uses [`Clock::system`], which is [`now`]. A test pins a
/// moment with [`Clock::fixed`]: the rate limiter's windows are fixed
/// wall-clock minutes, so a test that walks up to a limit and one past it is
/// otherwise racing the boundary — "the second attempt in this minute" stops
/// being a fact if the minute rolls over between the two requests. It is a
/// plain `Copy` value, so nothing in the request path allocates or dispatches.
#[derive(Clone, Copy, Debug)]
pub struct Clock(Option<SystemTime>);

impl Clock {
    /// The deployment's clock: the wall clock plus the configured offset.
    pub const fn system() -> Self {
        Self(None)
    }

    /// A clock that does not move.
    pub const fn fixed(at: SystemTime) -> Self {
        Self(Some(at))
    }

    pub fn now(self) -> SystemTime {
        match self.0 {
            Some(at) => at,
            None => now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offset is process-global: the tests here are the only ones that
    /// install it, and they take this guard so they cannot observe each
    /// other's value. Poison-tolerant — a panic in one test should fail that
    /// test, not cascade into the others.
    static ORDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        ORDER.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn a_zero_offset_needs_no_flag() {
        // The deployment value: refused by nothing, warns about nothing.
        let _g = serial();
        install_offset(0, false).expect("zero is not a test instrument");
        assert_eq!(offset_secs(), 0);
    }

    #[test]
    fn a_nonzero_offset_without_the_flag_is_refused_and_does_not_take_effect() {
        let _g = serial();
        let err = install_offset(3600, false).expect_err("must refuse");
        assert!(
            err.contains(TEST_CLOCK_ENV),
            "the refusal must name the flag that would allow it: {err}"
        );
        assert_eq!(offset_secs(), 0, "a refused offset must not be installed");
    }

    #[test]
    fn the_flag_allows_the_offset() {
        let _g = serial();
        install_offset(90, true).expect("allowed");
        assert_eq!(offset_secs(), 90);
        set_offset(0);
    }

    #[test]
    fn a_fixed_clock_reads_the_same_instant_every_time() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_040);
        let clock = Clock::fixed(at);
        assert_eq!(clock.now(), at);
        assert_eq!(clock.now(), at);
    }
}
