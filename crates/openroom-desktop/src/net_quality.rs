//! Network-quality estimator feeding the in-meeting quality chip.
//!
//! Cheap hysteresis over the existing 500 ms stats snapshot: decode gaps /
//! decode errors deltas plus the audio ingress jitter p95 (the legacy
//! signals), and — when the transport stats feeder supplies them — RTT and
//! windowed loss fractions from str0m PeerStats / media stats. The RTT
//! comes from the publisher leg (PeerStats TWCC, RR fallback): a recvonly
//! subscriber has no TWCC send register and str0m 0.15 never answers DLRR,
//! so a subscriber-only leg honestly reports no RTT. Loss figures are
//! already-windowed fractions (`None` until traffic produces feedback),
//! never counter deltas.
//!
//! Each sample reduces to one raw tier — the worst axis wins:
//!
//! - **Poor** when legacy-bad (`gaps_delta >= 2`, `errors_delta > 0`, or
//!   `jitter_p95_ms >= 80`), or `rtt_ms >= 300`, or `loss_pct >= 5`.
//! - **Fair** when legacy-mid (one gap, or jitter in `[40, 80)`), or RTT in
//!   `[150, 300)`, or loss in `[2, 5)`.
//! - **Good** otherwise (all-`None` metrics plus a legacy-good sample is
//!   exactly the pre-FnF-4 behaviour).
//!
//! - 3 consecutive samples at a new raw tier flip the stored state to it;
//!   a single spike never flips the chip, and changing tier restarts the
//!   streak. A direct Good -> Poor jump is allowed.
//! - Overrides bypass the streaks entirely (stored state, candidate and
//!   streak are untouched): `reconnecting == true` ->
//!   `NetQuality::Reconnecting` (checked first, so it wins over a
//!   disconnected sample), and `!connected` -> `NetQuality::Disconnected`.
//!   Both apply immediately and clear on the first normal sample after the
//!   condition ends.
//!
//! FnF-4b smooths only the **displayed** number, not the tier: the finite
//! `rtt_ms` samples feed an EWMA ([`Estimator::RTT_EWMA_ALPHA`]) whose value
//! the chip reads via [`Estimator::display_rtt_ms`], latched behind a
//! [`Estimator::RTT_DISPLAY_DEADBAND_MS`] deadband so 1 Hz TWCC jitter does not
//! make the readout jump (`28 -> 46 -> 73 -> 31 ms`) every second. Tier
//! evaluation stays on the raw sample, so a real degradation is never hidden
//! — the tier flips on the same raw thresholds and hysteresis as before.

/// Stored (hysteresis) quality, plus the two immediate overrides.
/// The stored state is only ever `Good`/`Fair`/`Poor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetQuality {
    Good,
    Fair,
    Poor,
    /// Override while a reconnect/rebuild is in flight.
    Reconnecting,
    /// Override while the media connection is down.
    Disconnected,
}

/// One stats window. `rtt_ms`/`loss_pct` are `None` when unknown (no stats
/// feedback yet, publisher leg absent, or the feeder gate is off); a `None`
/// axis is neutral, never good or bad.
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
    /// Round-trip time to the SFU, ms (`>= 300` poor, `[150, 300)` fair).
    pub rtt_ms: Option<f32>,
    /// Windowed loss, percent `0..=100` (`>= 5` poor, `[2, 5)` fair).
    pub loss_pct: Option<f32>,
}

/// The raw tier of one sample: the worst of the legacy, RTT and loss axes.
fn raw_tier(s: &NetSample) -> NetQuality {
    let legacy_bad = s.gaps_delta >= 2 || s.errors_delta > 0 || s.jitter_p95_ms >= 80.0;
    let legacy_good = s.gaps_delta == 0 && s.errors_delta == 0 && s.jitter_p95_ms < 40.0;
    // Non-finite metric values are unknown, not evidence either way.
    let rtt_ms = s.rtt_ms.filter(|v| v.is_finite());
    let loss_pct = s
        .loss_pct
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 100.0));
    if legacy_bad
        || matches!(rtt_ms, Some(v) if v >= 300.0)
        || matches!(loss_pct, Some(v) if v >= 5.0)
    {
        NetQuality::Poor
    } else if !legacy_good
        || matches!(rtt_ms, Some(v) if v >= 150.0)
        || matches!(loss_pct, Some(v) if v >= 2.0)
    {
        NetQuality::Fair
    } else {
        NetQuality::Good
    }
}

/// 3-sample hysteresis estimator. Starts `NetQuality::Good`; the stored
/// state is only ever `Good`/`Fair`/`Poor` (`NetQuality::Reconnecting` and
/// `NetQuality::Disconnected` are returned overrides, never stored —
/// `quality()` therefore always reports the underlying stored state).
#[derive(Clone, Copy, Debug)]
pub struct Estimator {
    state: NetQuality,
    candidate: NetQuality,
    streak: u8,
    /// The smoothed display RTT (FnF-4b): an EWMA over the finite `rtt_ms`
    /// samples. `None` until the first finite sample.
    rtt_ewma: Option<f32>,
    /// The latched value the chip shows — the EWMA, but only moved when it has
    /// drifted at least [`Self::RTT_DISPLAY_DEADBAND_MS`] from the last shown
    /// value, so per-second jitter does not make the readout jump.
    rtt_shown: Option<f32>,
}

impl Estimator {
    /// Consecutive samples at one raw tier required to flip the state.
    const STREAK_TO_FLIP: u8 = 3;

    /// Weight of the newest sample in the display-RTT EWMA (0.25..0.30 is the
    /// useful band: fast enough to follow a real step, slow enough to hide the
    /// 1 Hz TWCC jitter).
    const RTT_EWMA_ALPHA: f32 = 0.3;

    /// A displayed-RTT change smaller than this is held back, so the readout
    /// settles instead of tracking every small wobble.
    const RTT_DISPLAY_DEADBAND_MS: f32 = 3.0;

    pub fn new() -> Self {
        Self {
            state: NetQuality::Good,
            candidate: NetQuality::Good,
            streak: 0,
            rtt_ewma: None,
            rtt_shown: None,
        }
    }

    /// Forget the stored state and any candidate streak (a rebuilt
    /// pipeline starts measurement from scratch).
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// The stored underlying quality (`Good`/`Fair`/`Poor`), ignoring any
    /// override a previous `sample` returned.
    // Stored-state accessor: sample() returns the override-aware word, this
    // is the underlying state the hysteresis tests pin.
    #[allow(dead_code)]
    pub fn quality(&self) -> NetQuality {
        self.state
    }

    /// The smoothed RTT the chip should show (FnF-4b). `None` until a finite,
    /// positive `rtt_ms` has been folded in. This is a display value only — the
    /// tier still reads the raw samples, so a real spike is never masked, only
    /// the displayed number is calmed.
    pub fn display_rtt_ms(&self) -> Option<f32> {
        self.rtt_shown
    }

    /// Fold one sample's RTT into the display smoother. A non-finite or
    /// non-positive value is not a round-trip measurement and leaves the
    /// smoother untouched.
    fn smooth_display_rtt(&mut self, rtt_ms: Option<f32>) {
        let Some(v) = rtt_ms.filter(|v| v.is_finite() && *v > 0.0) else {
            return;
        };
        // Seed from the first finite sample: the badge shows a real number at
        // once rather than ramping up from zero.
        self.rtt_ewma = Some(match self.rtt_ewma {
            None => v,
            Some(prev) => prev + Self::RTT_EWMA_ALPHA * (v - prev),
        });
        let smoothed = self.rtt_ewma.unwrap_or(v);
        self.rtt_shown = Some(match self.rtt_shown {
            None => smoothed,
            Some(shown) if (smoothed - shown).abs() >= Self::RTT_DISPLAY_DEADBAND_MS => smoothed,
            Some(shown) => shown,
        });
    }

    /// Fold one stats window in and return the quality to display.
    ///
    /// Precedence: `reconnecting` override first, then `!connected`
    /// override, then the candidate-streak logic. Overrides leave the
    /// stored state, candidate and streak untouched.
    pub fn sample(&mut self, s: NetSample, reconnecting: bool) -> NetQuality {
        if reconnecting {
            return NetQuality::Reconnecting;
        }
        if !s.connected {
            return NetQuality::Disconnected;
        }
        // FnF-4b: the display smoother reads the same sample the tier does but
        // never feeds the tier, which stays on the raw value.
        self.smooth_display_rtt(s.rtt_ms);
        let raw = raw_tier(&s);
        if raw == self.state {
            self.candidate = self.state;
            self.streak = 0;
        } else if raw == self.candidate {
            self.streak = self.streak.saturating_add(1);
            if self.streak >= Self::STREAK_TO_FLIP {
                self.state = raw;
                self.candidate = raw;
            }
        } else {
            self.candidate = raw;
            self.streak = 1;
        }
        self.state
    }
}

/// The chip's numeric suffix (language-neutral, so it lives in code rather
/// than the i18n catalogs): `" · 42 ms · 2.6%"`, or empty when nothing is
/// worth showing. RTT `<= 0` and loss `< 0.5%` are display noise and omit.
/// A sub-millisecond RTT that exists but rounds away reads `<1 ms`.
pub fn metrics_suffix(rtt_ms: Option<f32>, loss_pct: Option<f32>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(v) = rtt_ms.filter(|v| v.is_finite()) {
        if v > 0.0 && v < 0.5 {
            parts.push("<1 ms".to_string());
        } else if v >= 0.5 {
            parts.push(format!("{} ms", v.round() as u32));
        }
    }
    if let Some(v) = loss_pct.filter(|v| v.is_finite()) {
        if (0.5..10.0).contains(&v) {
            parts.push(format!("{v:.1}%"));
        } else if v >= 10.0 {
            parts.push(format!("{}%", v.round() as u32));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" · {}", parts.join(" · "))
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
            rtt_ms: None,
            loss_pct: None,
        }
    }

    fn bad() -> NetSample {
        NetSample {
            gaps_delta: 2,
            ..good()
        }
    }

    fn mid() -> NetSample {
        // One gap: legacy-mid (neither bad >= 2 nor good == 0), i.e. a
        // Fair-raw sample under the candidate model.
        NetSample {
            gaps_delta: 1,
            ..good()
        }
    }

    fn with_rtt(rtt_ms: Option<f32>) -> NetSample {
        NetSample { rtt_ms, ..good() }
    }

    fn with_loss(loss_pct: Option<f32>) -> NetSample {
        NetSample { loss_pct, ..good() }
    }

    #[test]
    fn single_bad_sample_does_not_flicker() {
        let mut est = Estimator::new();
        assert_eq!(est.quality(), NetQuality::Good);
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.quality(), NetQuality::Good);
    }

    #[test]
    fn three_bad_samples_flip_to_poor() {
        let mut est = Estimator::new();
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.sample(bad(), false), NetQuality::Poor);
        assert_eq!(est.quality(), NetQuality::Poor);
    }

    #[test]
    fn recovery_from_poor_needs_three_good() {
        let mut est = Estimator::new();
        for _ in 0..3 {
            est.sample(bad(), false);
        }
        assert_eq!(est.quality(), NetQuality::Poor);
        assert_eq!(est.sample(good(), false), NetQuality::Poor);
        assert_eq!(est.sample(good(), false), NetQuality::Poor);
        assert_eq!(est.sample(good(), false), NetQuality::Good);
        assert_eq!(est.quality(), NetQuality::Good);
    }

    #[test]
    fn mid_sample_resets_both_streaks() {
        let mut est = Estimator::new();
        est.sample(bad(), false);
        est.sample(bad(), false);
        // Mid is Fair-raw: the candidate switches, still Good.
        assert_eq!(est.sample(mid(), false), NetQuality::Good);
        // One more bad is streak 1 again, not 3.
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
        assert_eq!(est.quality(), NetQuality::Good);
        // And the recovery side: two good, mid, then good does not flip.
        for _ in 0..3 {
            est.sample(bad(), false);
        }
        assert_eq!(est.quality(), NetQuality::Poor);
        est.sample(good(), false);
        est.sample(good(), false);
        est.sample(mid(), false);
        assert_eq!(est.sample(good(), false), NetQuality::Poor);
        assert_eq!(est.sample(good(), false), NetQuality::Poor);
        assert_eq!(est.sample(good(), false), NetQuality::Good);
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

        // From Poor: override shows Reconnecting, underlying Poor survives.
        for _ in 0..3 {
            est.sample(bad(), false);
        }
        assert_eq!(est.sample(good(), true), NetQuality::Reconnecting);
        assert_eq!(est.quality(), NetQuality::Poor);
        assert_eq!(est.sample(good(), false), NetQuality::Poor);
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
        assert_eq!(est.sample(jittery, false), NetQuality::Poor);
        // Jitter in [40, 80) is Fair-raw: it restarts the recovery streak.
        let middling = NetSample {
            jitter_p95_ms: 50.0,
            ..good()
        };
        est.sample(good(), false);
        est.sample(good(), false);
        est.sample(middling, false);
        assert_eq!(est.sample(good(), false), NetQuality::Poor);
        assert_eq!(est.sample(good(), false), NetQuality::Poor);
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
        assert_eq!(est.sample(errored, false), NetQuality::Poor);
    }

    #[test]
    fn rtt_and_loss_tiers_hit_the_documented_boundaries() {
        // Three samples each, from Good: the flip (or not) pins the tier.
        let cases: [(NetSample, NetQuality); 8] = [
            (with_rtt(Some(149.9)), NetQuality::Good),
            (with_rtt(Some(150.0)), NetQuality::Fair),
            (with_rtt(Some(299.9)), NetQuality::Fair),
            (with_rtt(Some(300.0)), NetQuality::Poor),
            (with_loss(Some(1.9)), NetQuality::Good),
            (with_loss(Some(2.0)), NetQuality::Fair),
            (with_loss(Some(4.9)), NetQuality::Fair),
            (with_loss(Some(5.0)), NetQuality::Poor),
        ];
        for (sample, want) in cases {
            let mut est = Estimator::new();
            for _ in 0..3 {
                est.sample(sample, false);
            }
            assert_eq!(est.quality(), want, "sample {sample:?}");
        }
    }

    #[test]
    fn rtt_and_loss_axes_are_independent_and_worst_wins() {
        // Good RTT cannot soften a Poor loss axis.
        let mut est = Estimator::new();
        let sample = NetSample {
            rtt_ms: Some(50.0),
            loss_pct: Some(6.0),
            ..good()
        };
        for _ in 0..3 {
            est.sample(sample, false);
        }
        assert_eq!(est.quality(), NetQuality::Poor);

        // An unknown RTT axis does not hide a Fair loss axis.
        let mut est = Estimator::new();
        let sample = NetSample {
            loss_pct: Some(3.0),
            ..good()
        };
        for _ in 0..3 {
            est.sample(sample, false);
        }
        assert_eq!(est.quality(), NetQuality::Fair);
    }

    #[test]
    fn non_finite_metrics_are_unknown_not_evidence() {
        let mut est = Estimator::new();
        let sample = NetSample {
            rtt_ms: Some(f32::NAN),
            loss_pct: Some(f32::INFINITY),
            ..good()
        };
        for _ in 0..3 {
            assert_eq!(est.sample(sample, false), NetQuality::Good);
        }
    }

    #[test]
    fn a_single_spike_never_flips_and_alternation_never_accumulates() {
        let mut est = Estimator::new();
        // Poor, Good alternating: the candidate keeps switching, the
        // stored state never leaves Good.
        for _ in 0..6 {
            assert_eq!(est.sample(bad(), false), NetQuality::Good);
            assert_eq!(est.sample(good(), false), NetQuality::Good);
        }
        // Two Poor then three Good: still Good (no flip, then reset).
        est.sample(bad(), false);
        est.sample(bad(), false);
        for _ in 0..3 {
            assert_eq!(est.sample(good(), false), NetQuality::Good);
        }
    }

    #[test]
    fn sustained_fair_then_poor_transitions_one_streak_at_a_time() {
        let mut est = Estimator::new();
        // Sustained Fair-raw flips Good -> Fair on the third.
        let fair = with_loss(Some(3.0));
        assert_eq!(est.sample(fair, false), NetQuality::Good);
        assert_eq!(est.sample(fair, false), NetQuality::Good);
        assert_eq!(est.sample(fair, false), NetQuality::Fair);
        // Fair -> Poor needs its own three.
        assert_eq!(est.sample(bad(), false), NetQuality::Fair);
        assert_eq!(est.sample(bad(), false), NetQuality::Fair);
        assert_eq!(est.sample(bad(), false), NetQuality::Poor);
        // Poor -> Fair likewise (no skipping back up in one sample).
        assert_eq!(est.sample(fair, false), NetQuality::Poor);
        assert_eq!(est.sample(fair, false), NetQuality::Poor);
        assert_eq!(est.sample(fair, false), NetQuality::Fair);
    }

    #[test]
    fn direct_good_to_poor_jump_is_allowed() {
        let mut est = Estimator::new();
        est.sample(with_rtt(Some(400.0)), false);
        est.sample(with_rtt(Some(400.0)), false);
        assert_eq!(est.quality(), NetQuality::Good);
        assert_eq!(est.sample(with_rtt(Some(400.0)), false), NetQuality::Poor);
    }

    #[test]
    fn switching_candidate_restarts_the_streak() {
        let mut est = Estimator::new();
        // Poor, Poor, Fair, Poor, Poor: the Fair sample restarts the
        // Poor streak, so the chip is still Good at the end.
        let fair = with_rtt(Some(200.0));
        for sample in [bad(), bad(), fair, bad(), bad()] {
            assert_eq!(est.sample(sample, false), NetQuality::Good);
        }
        assert_eq!(est.quality(), NetQuality::Good);
    }

    #[test]
    fn reset_forgets_state_and_streak() {
        let mut est = Estimator::new();
        for _ in 0..3 {
            est.sample(bad(), false);
        }
        assert_eq!(est.quality(), NetQuality::Poor);
        est.reset();
        assert_eq!(est.quality(), NetQuality::Good);
        // A single bad sample after reset is streak 1, not a flip.
        assert_eq!(est.sample(bad(), false), NetQuality::Good);
    }

    #[test]
    fn metrics_suffix_matches_the_documented_table() {
        let cases: [(Option<f32>, Option<f32>, &str); 13] = [
            (None, None, ""),
            (Some(0.0), None, ""),
            (Some(0.2), None, " · <1 ms"),
            (Some(42.4), None, " · 42 ms"),
            (Some(42.5), None, " · 43 ms"),
            (None, Some(0.4), ""),
            (None, Some(0.5), " · 0.5%"),
            (None, Some(2.56), " · 2.6%"),
            (None, Some(9.99), " · 10.0%"),
            (None, Some(12.4), " · 12%"),
            (Some(42.0), None, " · 42 ms"),
            (Some(0.2), Some(3.0), " · <1 ms · 3.0%"),
            (Some(300.0), Some(7.5), " · 300 ms · 7.5%"),
        ];
        for (rtt_ms, loss_pct, want) in cases {
            assert_eq!(
                metrics_suffix(rtt_ms, loss_pct),
                want,
                "rtt {rtt_ms:?} loss {loss_pct:?}"
            );
        }
    }

    #[test]
    fn display_rtt_seeds_from_the_first_finite_sample() {
        let mut est = Estimator::new();
        assert_eq!(est.display_rtt_ms(), None);
        // 35 ms shows as 35 ms at once — not a ramp up from zero or 30 % of it.
        est.sample(with_rtt(Some(35.0)), false);
        assert_eq!(est.display_rtt_ms(), Some(35.0));
    }

    #[test]
    fn display_rtt_smooths_a_jittery_1hz_sequence_and_bounds_the_step() {
        // A localhost TWCC sequence: raw values swing 45-55 ms per tick, which
        // is what made the badge manic. The displayed value may never move more
        // than 20 ms between ticks and settles near the mean.
        let mut est = Estimator::new();
        let seq = [28.0, 73.0, 18.0, 65.0, 31.0, 58.0];
        let mut prev: Option<f32> = None;
        for v in seq {
            est.sample(with_rtt(Some(v)), false);
            let shown = est
                .display_rtt_ms()
                .expect("every finite sample yields a display value");
            assert!(shown.is_finite() && shown > 0.0, "shown {shown}");
            if let Some(p) = prev {
                assert!(
                    (shown - p).abs() <= 20.0,
                    "display jumped {} -> {} ms between ticks",
                    p,
                    shown
                );
            }
            prev = Some(shown);
        }
        let mean = seq.iter().sum::<f32>() / seq.len() as f32;
        let shown = est.display_rtt_ms().expect("a display value");
        assert!(
            (shown - mean).abs() < 15.0,
            "smoothed {shown} should be near the mean {mean}"
        );
    }

    #[test]
    fn display_rtt_follows_a_sustained_degradation_and_tier_still_flips_poor() {
        let mut est = Estimator::new();
        est.sample(with_rtt(Some(30.0)), false);
        assert_eq!(est.display_rtt_ms(), Some(30.0));
        // The tier reads the raw sample (350 ms >= 300 -> Poor) and flips on the
        // third; the display follows the sustained step upward.
        assert_eq!(est.sample(with_rtt(Some(350.0)), false), NetQuality::Good);
        assert_eq!(est.sample(with_rtt(Some(350.0)), false), NetQuality::Good);
        assert_eq!(est.sample(with_rtt(Some(350.0)), false), NetQuality::Poor);
        assert_eq!(est.quality(), NetQuality::Poor);
        let shown = est.display_rtt_ms().expect("a display value");
        assert!(
            shown > 200.0,
            "the display must follow a sustained spike, got {shown}"
        );
    }

    #[test]
    fn display_rtt_ignores_none_nan_and_nonpositive_samples() {
        let mut est = Estimator::new();
        for bad in [
            None,
            Some(f32::NAN),
            Some(f32::INFINITY),
            Some(-5.0),
            Some(0.0),
        ] {
            est.sample(with_rtt(bad), false);
            assert_eq!(est.display_rtt_ms(), None, "sample {bad:?}");
        }
        // A valid sample seeds it, and a later invalid one does not erase it.
        est.sample(with_rtt(Some(42.0)), false);
        assert_eq!(est.display_rtt_ms(), Some(42.0));
        est.sample(with_rtt(Some(f32::NAN)), false);
        assert_eq!(est.display_rtt_ms(), Some(42.0));
        // reset() forgets the smoother along with the tier state.
        est.reset();
        assert_eq!(est.display_rtt_ms(), None);
    }

    #[test]
    fn display_rtt_holds_a_sub_deadband_drift_until_it_matters() {
        // The deadband is the whole difference between "an EWMA" and "an EWMA
        // with a latch": without it the badge would follow every sub-3 ms
        // wobble. Each step below moves the EWMA but stays under the deadband,
        // so the displayed value must not move at all.
        let mut est = Estimator::new();
        est.sample(with_rtt(Some(100.0)), false);
        assert_eq!(est.display_rtt_ms(), Some(100.0));
        // EWMA walks 100.3 -> 100.51 -> 100.96; drift 0.3/0.51/0.96 < 3.0.
        for v in [101.0, 101.0, 102.0] {
            est.sample(with_rtt(Some(v)), false);
            assert_eq!(est.display_rtt_ms(), Some(100.0), "sample {v}");
        }
        // One sample past the deadband (EWMA 103.67, drift 3.67) releases it.
        est.sample(with_rtt(Some(110.0)), false);
        let shown = est.display_rtt_ms().expect("a display value");
        assert!(
            (103.0..104.0).contains(&shown),
            "the latch should release just past the deadband, got {shown}"
        );
    }
}
