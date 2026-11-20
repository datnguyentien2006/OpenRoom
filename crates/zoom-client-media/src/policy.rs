//! The decode-budget governor: what to do with each tile when the CPU runs out.
//!
//! A meeting with 20 participants is 19 H.264 streams decoded in software, and
//! the sum of them is not a constant — a screen-share, a camera at 1080p and a
//! burst of motion all cost more than a talking head. The product's answer to
//! that (M2's decode-budget governor) is not "drop a participant" but "spend
//! less on the tiles that matter least": a tile off the bottom of the scroll is
//! worth nothing, a thumbnail is worth half, and the tile the user is looking at
//! is worth the most. This module is that decision as pure logic, so it can be
//! tested at any load without a codec or a window.
//!
//! Three properties are the whole design:
//!
//! - **Monotone degradation.** As pressure rises, every class of tile is
//!   demoted in a fixed order — hidden first, then visible, then focused — and
//!   never promoted while another class is still worse off. No tile is ever
//!   dropped while a less important one is being decoded in full.
//! - **Hysteresis, so nothing flaps.** A step only happens after the measured
//!   load has been outside a band (`HIGH`/`LOW` around the budget) for
//!   [`HOLD`]. A single expensive frame cannot move the policy, and a load
//!   hovering on the budget cannot oscillate between two levels — the failure
//!   that makes a governor worse than no governor, because a tile that skips
//!   every other frame is a stutter, not a degradation.
//! - **Whole-GOP throttling, so no unit loses its reference.** A throttled
//!   stream decodes whole GOPs and drops whole GOPs, alternating, and the
//!   decision is taken once — at each keyframe — so a dropped unit is never a
//!   non-keyframe whose reference was dropped. The unit-alternating scheme this
//!   replaced broke exactly that rule: the decoder kept meeting non-keyframes
//!   whose references it had skipped, refused them, and asked the publisher to
//!   repair a stream the client had damaged itself (ADR-0027's 1 162–1 222
//!   decode errors).
//!
//! The unit of load is *cores*: the app's own measurement of how much CPU the
//! decoders are using, averaged over a window. The policy does not measure it —
//! it is told — because the measurement is platform-specific and the decision is
//! not.

use std::fmt;
use std::time::Duration;

/// How important one stream is to the person watching. The UI assigns this; the
/// policy only ranks it. `Ord` is the escalation order: `Hidden` is degraded
/// first, `Focused` last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Off the bottom of the scroll, a minimised grid, a strip of thumbnails.
    Hidden,
    /// On screen but not the one the user is looking at.
    Visible,
    /// The speaker, or the tile under the pointer.
    Focused,
}

impl Priority {
    /// This class's slot in the per-class action table.
    pub fn index(self) -> usize {
        match self {
            Self::Hidden => 0,
            Self::Visible => 1,
            Self::Focused => 2,
        }
    }
}

/// What to do with one stream's access units for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeAction {
    /// Decode everything.
    Full,
    /// Decode every other GOP: half the CPU, half the motion.
    Throttle,
    /// Decode nothing; the tile holds its last picture.
    Skip,
}

/// The history a stream's decode decision needs between access units: which GOP
/// is in progress, whether it is being decoded, and whether the last unit the
/// policy handed this stream's decoder was decoded.
///
/// The policy is pure and holds no stream state, so the caller keeps one of
/// these per slot and hands it back with every unit. `Default` is a stream that
/// has seen nothing yet, which is the same thing as a stream waiting for its
/// first keyframe.
#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeState {
    /// Whether the GOP in progress is scheduled for decode. Chosen once, at the
    /// GOP's keyframe, so a kept GOP is kept whole and a dropped one dropped
    /// whole.
    gop: bool,
    /// Whether the last unit this policy handed the decoder was decoded. A chain
    /// this policy broke can only be resumed by a keyframe.
    chain: bool,
}

impl DecodeAction {
    /// Whether to decode one access unit, advancing the stream's `state`.
    ///
    /// `Full` decodes everything and `Skip` nothing; `Throttle` decodes **whole
    /// GOPs, alternating** — one in full, the next dropped in full. The GOP's
    /// decision is taken once, at its keyframe, and a unit is decoded only if
    /// its GOP is scheduled *and* the unit this policy last handed the decoder
    /// was decoded (or this unit is a keyframe). A stream this policy has just
    /// dropped from therefore resumes at its next keyframe, never on a
    /// non-keyframe whose reference it took away — the tear the unit-alternating
    /// scheme produced (ADR-0027's 1 162–1 222 decode errors, each one a
    /// keyframe request).
    ///
    /// This governs only the units *the policy* drops. A unit lost on the wire
    /// is the network's, and the session's own gap handling already asks for a
    /// keyframe; `state` says nothing about it.
    pub fn decode(self, keyframe: bool, state: &mut DecodeState) -> bool {
        if keyframe {
            state.gop = match self {
                Self::Full => true,
                Self::Throttle => !state.gop,
                Self::Skip => false,
            };
        }
        let keep = match self {
            Self::Skip => false,
            Self::Full | Self::Throttle => state.gop && (keyframe || state.chain),
        };
        state.chain = keep;
        keep
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Throttle => "throttle",
            Self::Skip => "skip",
        }
    }
}

impl fmt::Display for DecodeAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Load above this fraction of the budget moves the policy up a step.
const HIGH: f32 = 1.10;
/// Load below this fraction moves it down a step.
const LOW: f32 = 0.80;
/// How long the load must stay outside the band before a step is taken.
pub const HOLD: Duration = Duration::from_secs(2);
/// The event ticks each step: all-full down to all-skip.
const MAX_PRESSURE: u8 = 4;

/// The governor. Cheap and `Clone` because the app holds one and a snapshot of
/// its decision is published without lending the live one out.
#[derive(Clone, Debug)]
pub struct LayerPolicy {
    /// The decode budget, in cores. The default is the product's: one core.
    budget_cores: f32,
    pressure: u8,
    /// Time accumulated since the last step, in the current direction.
    held: Duration,
    /// The load last reported, for the snapshot.
    load: f32,
    /// True once [`pin`](Self::pin) has fixed the level: `observe` then records
    /// the load but never steps. A measurement instrument, not product
    /// behaviour — it lets the harness hold the governor in a state this host
    /// cannot reach on its own, so a throttled run can be measured directly.
    pinned: bool,
}

impl Default for LayerPolicy {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl LayerPolicy {
    /// A policy that keeps the decoders under `budget_cores` cores.
    pub fn new(budget_cores: f32) -> Self {
        debug_assert!(
            budget_cores > 0.0 && budget_cores.is_finite(),
            "a budget of {budget_cores} cores is not a budget"
        );
        Self {
            budget_cores,
            pressure: 0,
            held: Duration::ZERO,
            load: 0.0,
            pinned: false,
        }
    }

    /// Fix the decision level and stop responding to [`observe`](Self::observe).
    ///
    /// This exists for one purpose: a measurement harness that has to hold the
    /// governor in `Throttle` (or any level) to measure what that state does to
    /// the streams, on a host whose own load would never reach it. It is not
    /// product behaviour and nothing calls it on the product path.
    pub fn pin(&mut self, pressure: u8) {
        self.pinned = true;
        self.pressure = pressure.min(MAX_PRESSURE);
    }

    pub fn budget_cores(&self) -> f32 {
        self.budget_cores
    }

    /// How hard the policy is currently squeezing, 0 (nothing) to
    /// [`MAX_PRESSURE`] (everything skipped). A number a stats panel can show.
    pub fn pressure(&self) -> u8 {
        self.pressure
    }

    pub fn load(&self) -> f32 {
        self.load
    }

    /// Report the measured decode load, in cores, and how long it has been at
    /// that level. Returns true if the decision level changed.
    ///
    /// The caller measures once per interval and passes the interval as `dt`; a
    /// load inside the band resets the timer, so only a *sustained* excursion
    /// steps the policy.
    pub fn observe(&mut self, load_cores: f32, dt: Duration) -> bool {
        self.load = load_cores;
        if self.pinned {
            return false;
        }
        let above = load_cores > self.budget_cores * HIGH;
        let below = load_cores < self.budget_cores * LOW;
        if !above && !below {
            // Inside the band: hold steady and forget how long we have been
            // near the edge, so a load that dips out and back cannot add up.
            self.held = Duration::ZERO;
            return false;
        }
        self.held += dt;
        if self.held < HOLD {
            return false;
        }
        self.held = Duration::ZERO;
        let before = self.pressure;
        if above {
            self.pressure = (self.pressure + 1).min(MAX_PRESSURE);
        } else {
            self.pressure = self.pressure.saturating_sub(1);
        }
        self.pressure != before
    }

    /// What to do with a stream of this class right now.
    ///
    /// The table is the whole product decision, written out rather than
    /// computed: at each level the *least* important class is squeezed first,
    /// and a level never skips a class that outranks one it is still decoding.
    pub fn action(&self, priority: Priority) -> DecodeAction {
        // Rows are pressure 0..=4; columns are Hidden, Visible, Focused.
        const TABLE: [[DecodeAction; 3]; 5] = [
            [DecodeAction::Full, DecodeAction::Full, DecodeAction::Full],
            [
                DecodeAction::Throttle,
                DecodeAction::Full,
                DecodeAction::Full,
            ],
            [
                DecodeAction::Skip,
                DecodeAction::Throttle,
                DecodeAction::Full,
            ],
            [
                DecodeAction::Skip,
                DecodeAction::Skip,
                DecodeAction::Throttle,
            ],
            [DecodeAction::Skip, DecodeAction::Skip, DecodeAction::Skip],
        ];
        TABLE[self.pressure as usize][priority.index()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(policy: &mut LayerPolicy, load: f32, ms: u64) -> bool {
        policy.observe(load, Duration::from_millis(ms))
    }

    #[test]
    fn an_idle_policy_decodes_everything() {
        let p = LayerPolicy::default();
        assert_eq!(p.pressure(), 0);
        for class in [Priority::Hidden, Priority::Visible, Priority::Focused] {
            assert_eq!(p.action(class), DecodeAction::Full);
        }
    }

    #[test]
    fn full_decodes_everything_and_skip_decodes_nothing() {
        // A stream's first unit is a keyframe: the SFU opens a route on one and
        // forwards nothing until it arrives.
        let mut f = DecodeState::default();
        assert!(DecodeAction::Full.decode(true, &mut f));
        assert!(DecodeAction::Full.decode(false, &mut f));

        let mut s = DecodeState::default();
        assert!(!DecodeAction::Skip.decode(true, &mut s));
        assert!(!DecodeAction::Skip.decode(false, &mut s));
    }

    #[test]
    fn throttle_decodes_whole_gops_alternately() {
        let mut s = DecodeState::default();
        let mut decoded = Vec::new();
        // Four GOPs of four units each: a throttled stream keeps the first,
        // drops the second, and never half of either.
        for _ in 0..4 {
            let keep = DecodeAction::Throttle.decode(true, &mut s);
            decoded.push(keep);
            for _ in 1..4 {
                assert_eq!(
                    DecodeAction::Throttle.decode(false, &mut s),
                    keep,
                    "a GOP was decoded only in part"
                );
            }
        }
        assert_eq!(decoded, [true, false, true, false]);
    }

    #[test]
    fn a_stream_that_has_just_dropped_resumes_only_on_a_keyframe() {
        // The property the unit-alternating scheme broke. Mid-GOP the action
        // changes to `Skip` and back: `Full` must not decode a non-keyframe
        // whose reference the skip took with it, and only the next keyframe may
        // start the stream again.
        let mut s = DecodeState::default();
        assert!(DecodeAction::Full.decode(true, &mut s));
        assert!(DecodeAction::Full.decode(false, &mut s));
        assert!(!DecodeAction::Skip.decode(false, &mut s));
        assert!(
            !DecodeAction::Full.decode(false, &mut s),
            "Full resumed on a unit whose reference was dropped"
        );
        assert!(
            DecodeAction::Full.decode(true, &mut s),
            "the keyframe did not resume the stream"
        );
    }

    #[test]
    fn a_sustained_overload_steps_the_policy_up_one_level_at_a_time() {
        let mut p = LayerPolicy::new(1.0);
        // A spike shorter than HOLD does nothing.
        assert!(!tick(&mut p, 2.0, 500));
        assert_eq!(p.pressure(), 0);
        // Sustained over budget: one step per HOLD once it is over.
        assert!(tick(&mut p, 2.0, 1_500));
        assert_eq!(p.pressure(), 1);
        assert_eq!(p.action(Priority::Hidden), DecodeAction::Throttle);
        assert_eq!(p.action(Priority::Focused), DecodeAction::Full);
    }

    #[test]
    fn degradation_is_monotone_and_never_drops_a_more_important_tile_first() {
        let mut p = LayerPolicy::new(1.0);
        let mut order = Vec::new();
        // Drive pressure to the top, recording the class that caps out at each
        // step. Hidden must be squeezed before Visible, and Visible before
        // Focused, at every level.
        for _ in 0..MAX_PRESSURE {
            tick(&mut p, 5.0, 2_000);
            order.push((
                p.action(Priority::Hidden),
                p.action(Priority::Visible),
                p.action(Priority::Focused),
            ));
        }
        let (h, v, f) = order[0];
        assert_eq!(
            (h, v, f),
            (
                DecodeAction::Throttle,
                DecodeAction::Full,
                DecodeAction::Full
            )
        );
        let (h, v, f) = order[1];
        assert_eq!(
            (h, v, f),
            (
                DecodeAction::Skip,
                DecodeAction::Throttle,
                DecodeAction::Full
            )
        );
        let (h, v, f) = order[2];
        assert_eq!(
            (h, v, f),
            (
                DecodeAction::Skip,
                DecodeAction::Skip,
                DecodeAction::Throttle
            )
        );
        let (h, v, f) = order[3];
        assert_eq!(
            (h, v, f),
            (DecodeAction::Skip, DecodeAction::Skip, DecodeAction::Skip)
        );
        // And it stays pinned at the top.
        tick(&mut p, 5.0, 2_000);
        assert_eq!(p.pressure(), MAX_PRESSURE);
    }

    #[test]
    fn a_load_inside_the_band_never_moves_and_forgets_its_history() {
        let mut p = LayerPolicy::new(1.0);
        // 1.0 is the budget: inside the band forever.
        for _ in 0..50 {
            assert!(!tick(&mut p, 1.0, 1_000));
        }
        assert_eq!(p.pressure(), 0);
        // A load that creeps up to the edge and back cannot bank time: the
        // excursion must be continuous for HOLD.
        tick(&mut p, 1.09, 1_900); // just under HIGH
        assert!(!tick(&mut p, 1.09, 1_900)); // would be 3.8 s if it accumulated
        assert_eq!(p.pressure(), 0, "a load inside the band stepped the policy");
    }

    #[test]
    fn a_recovered_load_steps_back_down_with_the_same_hold() {
        let mut p = LayerPolicy::new(1.0);
        tick(&mut p, 5.0, 2_000);
        tick(&mut p, 5.0, 2_000);
        assert_eq!(p.pressure(), 2);
        // Now quiet: it takes a sustained quiet load to come back.
        assert!(!tick(&mut p, 0.1, 1_000));
        assert_eq!(p.pressure(), 2, "recovery was too eager");
        assert!(tick(&mut p, 0.1, 1_500));
        assert_eq!(p.pressure(), 1);
        assert_eq!(p.action(Priority::Focused), DecodeAction::Full);
    }

    #[test]
    fn a_pinned_policy_holds_its_level_against_the_load() {
        // The measurement instrument: a harness that has to measure what
        // `Throttle` does holds the level, and no load moves it.
        let mut p = LayerPolicy::new(1.0);
        p.pin(2);
        assert_eq!(p.pressure(), 2);
        assert_eq!(p.action(Priority::Visible), DecodeAction::Throttle);
        for _ in 0..20 {
            assert!(!tick(&mut p, 9.0, 5_000), "a pinned policy stepped");
        }
        assert_eq!(p.pressure(), 2);
        // The load is still recorded, so the run's snapshot is honest about it.
        assert_eq!(p.load(), 9.0);
    }

    #[test]
    fn the_governor_does_not_flap_on_a_load_that_sits_on_the_budget() {
        // 1.05 is inside the band (below HIGH = 1.10). Alternating just above
        // and just below the budget — the classic flapping input — must leave
        // the pressure where it started.
        let mut p = LayerPolicy::new(1.0);
        for i in 0..40 {
            let load = if i % 2 == 0 { 0.95 } else { 1.05 };
            tick(&mut p, load, 1_000);
        }
        assert_eq!(
            p.pressure(),
            0,
            "the policy oscillated on a load at the budget"
        );
    }
}
