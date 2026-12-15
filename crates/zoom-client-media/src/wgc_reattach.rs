//! Pure retry policy for Windows Graphics Capture re-attach.
//!
//! When a WGC capture item closes mid-share (the ALT+TAB fullscreen drop, a
//! display mode change, a compositor restart), the backend in
//! [`crate::screen_wgc`] rebuilds the item/pool/session instead of ending the
//! share at once. This module is that rebuild's budget arithmetic: how long to
//! wait between attempts, and when to give up. It has no Win32 in it, so the
//! policy is unit-testable on any platform — a share that recovers in 200 ms
//! and a share that exhausts its budget are both decided here, off the clock
//! the caller passes in.
//!
//! The odd-dimension test below also pins the conversion the WGC backend now
//! uses for its no-target path: a native frame can carry an odd axis (a
//! 1920×1079 window), which [`crate::screen::bgra_to_i420`] refuses by
//! contract, while the fit conversion floored to even succeeds.

use std::time::Duration;

/// How long to wait before the next re-attach attempt.
///
/// `attempt` is the count of attempts already made (1-based once the first
/// failure lands; 0 is treated as the first). The ladder climbs
/// 50/100/200/300 ms and then caps at 500 ms: long enough to let a
/// compositor settle after an ALT+TAB fullscreen toggle, short enough that a
/// share which can recover comes back inside a second or two.
pub fn reattach_backoff(attempt: u32) -> Duration {
    match attempt.max(1) {
        1 => Duration::from_millis(50),
        2 => Duration::from_millis(100),
        3 => Duration::from_millis(200),
        4 => Duration::from_millis(300),
        _ => Duration::from_millis(500),
    }
}

/// Whether the re-attach budget is spent: both the attempt count and the
/// wall-clock window must be exhausted, so a burst of fast failures inside
/// the window still gets its remaining attempts, and a slow trickle that
/// merely crosses the time window with few attempts keeps trying.
pub fn reattach_exhausted(attempts: u32, elapsed: Duration) -> bool {
    attempts >= 12 && elapsed >= Duration::from_secs(4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{bgra_to_i420, bgra_to_i420_fit};

    #[test]
    fn backoff_climbs_the_ladder_then_caps() {
        assert_eq!(reattach_backoff(0), Duration::from_millis(50));
        assert_eq!(reattach_backoff(1), Duration::from_millis(50));
        assert_eq!(reattach_backoff(2), Duration::from_millis(100));
        assert_eq!(reattach_backoff(3), Duration::from_millis(200));
        assert_eq!(reattach_backoff(4), Duration::from_millis(300));
        assert_eq!(reattach_backoff(5), Duration::from_millis(500));
        assert_eq!(reattach_backoff(99), Duration::from_millis(500));
    }

    #[test]
    fn exhaustion_needs_both_the_count_and_the_window() {
        assert!(!reattach_exhausted(11, Duration::from_secs(10)));
        assert!(!reattach_exhausted(12, Duration::from_millis(3900)));
        assert!(reattach_exhausted(12, Duration::from_secs(4)));
        assert!(reattach_exhausted(100, Duration::from_secs(4)));
        assert!(!reattach_exhausted(12, Duration::ZERO));
    }

    #[test]
    fn an_odd_native_frame_needs_the_fit_conversion() {
        // A 1920x1079 window: an odd axis I420 cannot hold at native size.
        let pitch = 1920u32 * 4;
        let buf = vec![0u8; pitch as usize * 1079];
        assert!(bgra_to_i420(&buf, 1920, 1079, pitch).is_none());
        let fitted = bgra_to_i420_fit(&buf, 1920, 1079, pitch, 1920, 1078)
            .expect("the fit conversion floors an odd axis to even");
        assert_eq!((fitted.width, fitted.height), (1920, 1078));
    }
}
