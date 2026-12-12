//! Network-quality estimator feeding the in-meeting quality chip.
//!
//! Cheap hysteresis over the existing 500 ms stats snapshot: decode gaps /
//! decode errors deltas plus the audio ingress jitter p95. RTT and loss are
//! deliberately omitted in v1 — per the W2-L16 diagnostic, enabling PeerStats
//! needs pipeline passthrough this wave does not touch, so rtt/loss stay
//! None upstream and are not estimator inputs.
//!
//! - A sample is **bad** when `gaps_delta >= 2`, `errors_delta > 0`, or
//!   `jitter_p95_ms >= 80`.
//! - A sample is **good** when `gaps_delta == 0 && errors_delta == 0 &&
//!   jitter_p95_ms < 40`.
//! - Anything else (e.g. one gap, or jitter in `[40, 80)`) is **mid**: it
//!   resets both streaks and leaves the stored state unchanged.
//! - 3 consecutive bad -> `NetQuality::Weak`; 3 consecutive good ->
//!   `NetQuality::Good`. A single bad/good sample never flips the chip.
//! - Overrides bypass the streaks entirely (stored state and streaks are
//!   untouched): `reconnecting == true` -> `NetQuality::Reconnecting`
//!   (checked first, so it wins over a disconnected sample), and
//!   `!connected` -> `NetQuality::Disconnected`. Both apply immediately and
//!   clear on the first normal sample after the condition ends.

/// Stored (hysteresis) quality, plus the two immediate overrides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetQuality {
    Good,
    Weak,
    /// Override while a reconnect/rebuild is in flight.
    Reconnecting,
    /// Override while the media connection is down.
    Disconnected,
}

/// One 500 ms stats window. RTT/loss are omitted in v1 (see module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetSample {
    /// Media pipeline/subscriber currently connected.
    pub connected: bool,
    /// Decode gaps observed in this window (`>= 2` is bad).
    pub gaps_delta: u64,
    /// Decode errors observed in this window (`> 0` is bad).
    pub errors_delta: u64,
    /// Audio ingress jitter p95 for this window, ms (`>= 80` bad, `< 40` good).
    pub jitter_p95_ms: f32,
}

/// 3-sample hysteresis estimator. Starts `NetQuality::Good` with zero streaks;
/// the stored state is only ever `Good`/`Weak` (`NetQuality::Reconnecting` and
/// `NetQuality::Disconnected` are returned overrides, never stored —
/// `quality()` therefore always reports the underlying stored state).
#[derive(Clone, Copy, Debug)]
pub struct Estimator {
    state: NetQuality,
    bad_streak: u8,
    good_streak: u8,
}

impl Estimator {
    /// Consecutive bad/good samples required to flip the stored state.
    const STREAK_TO_FLIP: u8 = 3;

    pub fn new() -> Self {
        Self {
            state: NetQuality::Good,
            bad_streak: 0,
            good_streak: 0,
        }
    }

    /// The stored underlying quality (`Good`/`Weak`), ignoring any override a
    /// previous `sample` returned.
    // Stored-state accessor: sample() returns the override-aware word, this
    // is the underlying Good/Weak state the hysteresis tests pin.
    #[allow(dead_code)]
    pub fn quality(&self) -> NetQuality {
        self.state
    }

    /// Fold one stats window in and return the quality to display.
    ///
    /// Precedence: `reconnecting` override first, then `!connected`
    /// override, then the bad/good/mid streak logic. Overrides leave the
    /// stored state and both streaks untouched.
    pub fn sample(&mut self, s: NetSample, reconnecting: bool) -> NetQuality {
        if reconnecting {
            return NetQuality::Reconnecting;
        }
        if !s.connected {
            return NetQuality::Disconnected;
        }
        let bad = s.gaps_delta >= 2 || s.errors_delta > 0 || s.jitter_p95_ms >= 80.0;
        let good = s.gaps_delta == 0 && s.errors_delta == 0 && s.jitter_p95_ms < 40.0;
        if bad {
            self.bad_streak = self.bad_streak.saturating_add(1);
            self.good_streak = 0;
            if self.bad_streak >= Self::STREAK_TO_FLIP {
                self.state = NetQuality::Weak;
            }
        } else if good {
            self.good_streak = self.good_streak.saturating_add(1);
            self.bad_streak = 0;
            if self.good_streak >= Self::STREAK_TO_FLIP {
                self.state = NetQuality::Good;
            }
        } else {
            // Mid sample: neither streak survives, state unchanged.
            self.bad_streak = 0;
            self.good_streak = 0;
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> NetSample {
        NetSample {
            connected: true,
            gaps_delta: 0,
            errors_delta: 0,
            jitter_p95_ms: 10.0,
        }
    }

    fn bad() -> NetSample {
        NetSample {
            gaps_delta: 2,
            ..good()
        }
    }

    fn mid() -> NetSample {
        // One gap: neither bad (>= 2) nor good (== 0).
        NetSample {
            gaps_delta: 1,
            ..good()
        }
    }

    #[test]
    fn single_bad_sample_does_not_flicker() {
        let mut est = Estimator::new();
        assert_eq!(est.quality(), NetQuality::Good);
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.quality(), NetQuality::Good);
    }

    #[test]
    fn three_bad_samples_flip_to_weak() {
        let mut est = Estimator::new();
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.sample(bad(), false), NetQuality::Weak);
        assert_eq!(est.quality(), NetQuality::Weak);
    }

    #[test]
    fn recovery_from_weak_needs_three_good() {
        let mut est = Estimator::new();
        for _ in 0..3 {
            est.sample(bad(), false);
        }
        assert_eq!(est.quality(), NetQuality::Weak);
        assert_eq!(est.sample(good(), false), NetQuality::Weak);
        assert_eq!(est.sample(good(), false), NetQuality::Weak);
        assert_eq!(est.sample(good(), false), NetQuality::Good);
        assert_eq!(est.quality(), NetQuality::Good);
    }

    #[test]
    fn mid_sample_resets_both_streaks() {
        let mut est = Estimator::new();
        est.sample(bad(), false);
        est.sample(bad(), false);
        // Mid: neither bad nor good — streaks reset, still Good.
        assert_eq!(est.sample(mid(), false), NetQuality::Good);
        // One more bad is streak 1 again, not 3.
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.quality(), NetQuality::Good);
        // And the recovery side: two good, mid, then good does not flip.
        for _ in 0..3 {
            est.sample(bad(), false);
        }
        assert_eq!(est.quality(), NetQuality::Weak);
        est.sample(good(), false);
        est.sample(good(), false);
        est.sample(mid(), false);
        assert_eq!(est.sample(good(), false), NetQuality::Weak);
    }

    #[test]
    fn reconnecting_override_is_immediate_both_ways() {
        let mut est = Estimator::new();
        // Good sample, but reconnecting wins immediately.
        assert_eq!(est.sample(good(), true), NetQuality::Reconnecting);
        // Stored state untouched by the override.
        assert_eq!(est.quality(), NetQuality::Good);
        // Clears on the first normal sample.
        assert_eq!(est.sample(good(), false), NetQuality::Good);

        // From Weak: override shows Reconnecting, underlying Weak survives.
        for _ in 0..3 {
            est.sample(bad(), false);
        }
        assert_eq!(est.sample(good(), true), NetQuality::Reconnecting);
        assert_eq!(est.quality(), NetQuality::Weak);
        assert_eq!(est.sample(good(), false), NetQuality::Weak);
    }

    #[test]
    fn disconnected_override_is_immediate_and_loses_to_reconnecting() {
        let mut est = Estimator::new();
        let down = NetSample {
            connected: false,
            ..good()
        };
        assert_eq!(est.sample(down, false), NetQuality::Disconnected);
        assert_eq!(est.quality(), NetQuality::Good);
        // Reconnecting is checked first and wins over a disconnected sample.
        assert_eq!(est.sample(down, true), NetQuality::Reconnecting);
        // Recovery sample returns to the stored state.
        assert_eq!(est.sample(good(), false), NetQuality::Good);
    }

    #[test]
    fn jitter_alone_degrades_and_recovers() {
        let mut est = Estimator::new();
        let jittery = NetSample {
            jitter_p95_ms: 90.0,
            ..good()
        };
        assert_eq!(est.sample(jittery, false), NetQuality::Good);
        assert_eq!(est.sample(jittery, false), NetQuality::Good);
        assert_eq!(est.sample(jittery, false), NetQuality::Weak);
        // Jitter in [40, 80) is mid: resets the recovery streak.
        let middling = NetSample {
            jitter_p95_ms: 50.0,
            ..good()
        };
        est.sample(good(), false);
        est.sample(good(), false);
        est.sample(middling, false);
        assert_eq!(est.sample(good(), false), NetQuality::Weak);
        assert_eq!(est.sample(good(), false), NetQuality::Weak);
        assert_eq!(est.sample(good(), false), NetQuality::Good);
    }

    #[test]
    fn errors_alone_are_bad() {
        let mut est = Estimator::new();
        let errored = NetSample {
            errors_delta: 1,
            ..good()
        };
        for _ in 0..2 {
            assert_eq!(est.sample(errored, false), NetQuality::Good);
        }
        assert_eq!(est.sample(errored, false), NetQuality::Weak);
    }
}
