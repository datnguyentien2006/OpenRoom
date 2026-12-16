//! The encode-cost governor: when H.264 encoding costs too much of the frame
//! budget, step the simulcast send down before the call degrades.
//!
//! The send path has two layers (`q` 180p, `h` 360p) and one thread's worth of
//! CPU. On a host that cannot encode both inside a frame interval, sending both
//! anyway does not just drop frames — it eats the time the *next* frame needs,
//! and the deficit compounds until the stream is seconds behind. The governor is
//! the answer: it watches the measured encode time against the frame budget and
//! steps the shape of the send down while the deficit is real, up again when the
//! headroom returns.
//!
//! # Asymmetric hysteresis, because the cost is feedback
//!
//! Stepping down lowers the cost, which is exactly what would make a naive
//! governor step straight back up — a sawtooth that spends its CPU on the
//! transitions. The two edges are therefore deliberately far apart: a
//! [`DEMOTE_AFTER`] run of over-budget frames sheds a layer, but it takes
//! [`PROMOTE_AFTER`] consecutive under-budget frames to restore it. Between the
//! two water marks is a dead band where a load that is merely *high* changes
//! nothing.
//!
//! # Pure, and driven by the caller's clock
//!
//! [`EncodeGovernor`] holds no clock and takes no measurement of its own: the
//! caller times the encode and hands over microseconds. That is what makes
//! "overload → step down → recovery → no oscillation" a unit test rather than a
//! load test.
//!
//! This is deliberately the same shape as [`crate::policy`], the decode-side
//! governor: measured cost in, a decision out, hysteresis between the two.

/// What the governor allows for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allowance {
    /// Encode and send the high (`h`) layer this frame.
    pub high: bool,
    /// Encode the low (`q`) layer this frame. False only at the deepest step,
    /// where the frame rate itself is halved — and even then only on the frames
    /// that are skipped, never for a whole second at a time.
    pub low: bool,
}

impl Allowance {
    /// Both layers, the healthy case.
    pub const FULL: Allowance = Allowance {
        high: true,
        low: true,
    };
}

/// The step the send is currently at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// Both layers, every frame.
    #[default]
    Full,
    /// `q` only: the high layer is shed, the low layer keeps the full rate.
    HighShed,
    /// `q` only, at half rate: the last resort that still keeps `q` (and the
    /// audio, which is on another thread entirely) alive.
    LowFrameRate,
}

/// Over-budget frames before a step down. Short: a real deficit must be answered
/// within a fraction of a second, not after a visible stall.
pub const DEMOTE_AFTER: u32 = 8;

/// Under-budget frames before a step up. Long, and several times `DEMOTE_AFTER`,
/// so a layer that was shed for a reason is not restored into the same deficit.
pub const PROMOTE_AFTER: u32 = 45;

/// Above this fraction of the frame budget the encode is "too expensive".
const HIGH_WATER: f64 = 0.75;

/// Below this fraction there is clear headroom to restore a layer.
const LOW_WATER: f64 = 0.35;

/// Weight of a new sample in the encode-time average. Low enough that a single
/// slow frame (a keyframe, a scheduler hiccup) cannot alone move the decision.
const EMA_ALPHA: f64 = 0.25;

/// The measured encode time against the frame budget, with hysteresis.
pub struct EncodeGovernor {
    /// One frame interval in microseconds.
    budget_us: f64,
    /// The smoothed encode time in microseconds.
    ema_us: f64,
    /// Consecutive over-budget frames (reset by a frame in the dead band).
    over_run: u32,
    /// Consecutive under-budget frames.
    under_run: u32,
    stage: Stage,
    /// Frame counter for the half-rate stage, reset when that stage is entered.
    tick: u32,
    /// Steps down and up taken, for the report.
    pub demotions: u64,
    pub promotions: u64,
}

impl EncodeGovernor {
    /// A governor for a send running at `fps`.
    pub fn new(fps: u32) -> Self {
        Self {
            budget_us: 1_000_000.0 / f64::from(fps.max(1)),
            ema_us: 0.0,
            over_run: 0,
            under_run: 0,
            stage: Stage::Full,
            tick: 0,
            demotions: 0,
            promotions: 0,
        }
    }

    /// The layer shape for the frame about to be encoded, advancing the
    /// half-rate clock when that stage is active.
    pub fn begin_frame(&mut self) -> Allowance {
        match self.stage {
            Stage::Full => Allowance::FULL,
            Stage::HighShed => Allowance {
                high: false,
                low: true,
            },
            Stage::LowFrameRate => {
                self.tick = self.tick.wrapping_add(1);
                Allowance {
                    high: false,
                    low: self.tick % 2 == 1,
                }
            }
        }
    }

    /// Fold in the measured encode time of the frame just encoded, in
    /// microseconds, and re-evaluate the stage. Returns the stage now in force.
    pub fn observe(&mut self, encode_us: u64) -> Stage {
        let x = encode_us as f64;
        self.ema_us = if self.ema_us == 0.0 {
            x
        } else {
            self.ema_us * (1.0 - EMA_ALPHA) + x * EMA_ALPHA
        };

        if self.ema_us > self.budget_us * HIGH_WATER {
            self.over_run += 1;
            self.under_run = 0;
        } else if self.ema_us < self.budget_us * LOW_WATER {
            self.under_run += 1;
            self.over_run = 0;
        } else {
            // The dead band: a merely high load is not a deficit.
            self.over_run = 0;
            self.under_run = 0;
        }

        if self.over_run >= DEMOTE_AFTER {
            self.over_run = 0;
            self.step_down();
        } else if self.under_run >= PROMOTE_AFTER {
            self.under_run = 0;
            self.step_up();
        }
        self.stage
    }

    fn step_down(&mut self) {
        let next = match self.stage {
            Stage::Full => Stage::HighShed,
            Stage::HighShed | Stage::LowFrameRate => Stage::LowFrameRate,
        };
        if next != self.stage {
            if next == Stage::LowFrameRate {
                self.tick = 0;
            }
            self.stage = next;
            self.demotions += 1;
        }
    }

    fn step_up(&mut self) {
        let next = match self.stage {
            Stage::LowFrameRate => Stage::HighShed,
            Stage::HighShed => Stage::Full,
            Stage::Full => Stage::Full,
        };
        if next != self.stage {
            self.stage = next;
            self.promotions += 1;
        }
    }

    /// The stage in force, for a stats line.
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The smoothed encode time in milliseconds, for a stats line.
    pub fn ema_ms(&self) -> f64 {
        self.ema_us / 1000.0
    }

    /// The frame budget in milliseconds (one frame interval).
    pub fn budget_ms(&self) -> f64 {
        self.budget_us / 1000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A frame budget for 30 fps, 33.33 ms.
    fn gov() -> EncodeGovernor {
        EncodeGovernor::new(30)
    }

    /// Drive `n` frames with a constant encode time, returning the stage.
    fn run(g: &mut EncodeGovernor, n: u32, us: u64) -> Stage {
        let mut stage = g.stage();
        for _ in 0..n {
            let _ = g.begin_frame();
            stage = g.observe(us);
        }
        stage
    }

    #[test]
    fn a_healthy_send_keeps_both_layers_and_a_full_rate() {
        let mut g = gov();
        // 6 ms of a 33 ms budget: comfortable.
        let stage = run(&mut g, 200, 6_000);
        assert_eq!(stage, Stage::Full);
        assert_eq!(g.demotions, 0);
        assert_eq!(g.promotions, 0);
        assert_eq!(g.begin_frame(), Allowance::FULL);
    }

    #[test]
    fn sustained_overrun_sheds_the_high_layer_and_keeps_the_low_at_full_rate() {
        let mut g = gov();
        // 40 ms of a 33 ms budget: over the high water mark.
        run(&mut g, DEMOTE_AFTER, 40_000);
        assert_eq!(g.stage(), Stage::HighShed, "the high layer was not shed");
        assert_eq!(g.demotions, 1);
        let a = g.begin_frame();
        assert!(!a.high, "the high layer still encoded");
        assert!(a.low, "the low layer was shed with it");
    }

    #[test]
    fn continued_overrun_halves_the_frame_rate_but_never_silences_the_low_layer() {
        let mut g = gov();
        // Two demotions: one to shed `h`, one to halve the rate.
        run(&mut g, DEMOTE_AFTER, 40_000);
        run(&mut g, DEMOTE_AFTER, 40_000);
        assert_eq!(g.stage(), Stage::LowFrameRate);
        assert_eq!(g.demotions, 2);

        // Over the next frames the low layer is encoded on some and skipped on
        // others — half rate — and never skipped for a whole run.
        let mut encoded = 0;
        for _ in 0..20 {
            if g.begin_frame().low {
                encoded += 1;
            }
        }
        assert!(
            (5..=15).contains(&encoded),
            "the low layer encoded {encoded} of 20 frames, not about half"
        );
    }

    #[test]
    fn headroom_restores_the_layers_with_a_longer_hysteresis_than_the_step_down() {
        let mut g = gov();
        run(&mut g, DEMOTE_AFTER, 40_000);
        assert_eq!(g.stage(), Stage::HighShed);

        // Comfortable frames: the high layer comes back, but only after a promote
        // run longer than the demote run — and only after the smoothed cost has
        // decayed back into the headroom band.
        run(&mut g, DEMOTE_AFTER + 1, 2_000);
        assert_eq!(
            g.stage(),
            Stage::HighShed,
            "restored as fast as it was shed"
        );
        run(&mut g, PROMOTE_AFTER, 2_000);
        assert_eq!(g.stage(), Stage::Full);
        assert_eq!(g.promotions, 1);
    }

    #[test]
    fn a_load_between_the_water_marks_does_not_oscillate() {
        let mut g = gov();
        // 20 ms of a 33 ms budget: above the low water, below the high water.
        run(&mut g, 500, 20_000);
        assert_eq!(g.stage(), Stage::Full);
        assert_eq!(g.demotions, 0, "a merely-high load caused a step down");
        assert_eq!(g.promotions, 0);
    }

    #[test]
    fn a_single_slow_frame_does_not_move_the_decision() {
        let mut g = gov();
        // A long healthy run, one outlier keyframe, then more healthy frames.
        run(&mut g, 100, 5_000);
        let _ = g.begin_frame();
        g.observe(40_000);
        run(&mut g, 20, 5_000);
        assert_eq!(
            g.stage(),
            Stage::Full,
            "one slow frame shed a layer: ema {:.1} ms",
            g.ema_ms()
        );
    }

    #[test]
    fn the_budget_is_one_frame_interval_at_the_configured_rate() {
        assert!(
            (gov().budget_ms() - Duration::from_secs_f64(1.0 / 30.0).as_secs_f64() * 1000.0).abs()
                < 0.01
        );
        assert!((EncodeGovernor::new(15).budget_ms() - 66.666).abs() < 0.01);
    }
}
