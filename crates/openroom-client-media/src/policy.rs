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
//!
//! ## The second axis: render pressure
//!
//! The decode budget bounds one thread's CPU, and a decode decision cannot
//! reduce a rasteriser's bill — ADR-0027 said as much and named the missing
//! piece: *"total-CPU protection, when it is wanted, belongs to a product
//! decision (render less, at 30 fps → 15 fps) rather than to the video layer
//! policy."* [`RenderPolicy`] is that decision. It takes the signals the media
//! policy cannot see — the UI's frame cost (p95 over a window) and the CPU spent
//! outside the media thread — and answers with render actions instead of decode
//! actions: draw a tile at a lower resolution, redraw a non-speaker tile less
//! often, or draw fewer tiles. It is a separate governor because it is measured
//! on a different thread and moves a different lever; it shares the same
//! hysteresis (`HIGH`/`LOW`/`HOLD`) and the same monotone, class-ordered table,
//! so a render squeeze degrades the least important tiles first exactly as a
//! decode squeeze does.
//!
//! Why the worse of the two signals decides, rather than their sum: they measure
//! different costs (a latency and a utilisation), and a window that is slow while
//! the CPU is idle is a renderer problem just as a window whose CPU is saturated
//! is. Taking the maximum of the two normalized loads means either signal alone
//! can raise the pressure and neither can hold it up once both are quiet, which
//! is the same "one band, one timer" rule the decode axis uses.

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

/// The priority classes for a meeting's slots, from the subscriber's layout:
/// `cameras` camera slots first, then one screen slot each. Only the presenter's
/// screen — the **Stage** — keeps the top class; a screen nobody is watching is
/// `Hidden`, the first thing skipped, and every camera is `Visible`, so under
/// pressure the cameras demote before the Stage.
///
/// This is the screen-share ranking kept beside the table it feeds: the product
/// decision ("the Stage outranks the cameras") is one fact here rather than a
/// comment in the media loop, and `the_stage_outranks_every_camera_so_cameras_
/// demote_first` pins it.
pub fn stage_priorities(cameras: usize, screens: usize, stage: Option<usize>) -> Vec<Priority> {
    let mut out: Vec<Priority> = (0..cameras).map(|_| Priority::Visible).collect();
    out.extend((0..screens).map(|_| Priority::Hidden));
    if let Some(slot) = stage
        && let Some(p) = out.get_mut(slot)
    {
        *p = Priority::Focused;
    }
    out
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

impl DecodeState {
    /// Mark the decoder's chain broken without handing it a unit.
    ///
    /// The pipeline uses this when it drops a unit *before* the policy sees it
    /// (a trimmed backlog): the unit the policy would have handed the decoder
    /// was dropped, so the chain it was tracking no longer reaches the decoder.
    /// Clearing it is exactly the rule `decode` applies when *it* drops a unit —
    /// the stream can only resume on a keyframe, never on a non-keyframe whose
    /// reference went with the trimmed unit.
    pub fn break_chain(&mut self) {
        self.chain = false;
    }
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

/// The render budget's per-frame term, in milliseconds: the product's 60 fps
/// frame. A frame cost above this is a render pressure signal.
pub const RENDER_BUDGET_MS: f32 = 16.7;
/// The render budget's CPU term, in cores: how much CPU the app may spend
/// outside the media thread before the render governor acts. It is the product
/// bar's non-media share — the media thread has its own budget (ADR-0027).
pub const RENDER_BUDGET_CORES: f32 = 1.0;

/// One governor axis's hysteresis: a level, a timer, and the band that decides
/// whether a normalized load is high, low or inside. Kept in one place so the
/// decode and render axes cannot drift apart in how they step.
#[derive(Clone, Debug)]
struct Stepper {
    level: u8,
    max: u8,
    /// Time accumulated outside the band, in the current direction.
    held: Duration,
    pinned: bool,
}

impl Stepper {
    fn new(max: u8) -> Self {
        Self {
            level: 0,
            max,
            held: Duration::ZERO,
            pinned: false,
        }
    }

    /// One observation of a *normalized* load (1.0 is the budget). Returns true
    /// if the level changed.
    fn observe(&mut self, load: f32, dt: Duration) -> bool {
        if self.pinned {
            return false;
        }
        let above = load > HIGH;
        let below = load < LOW;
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
        let before = self.level;
        if above {
            self.level = (self.level + 1).min(self.max);
        } else {
            self.level = self.level.saturating_sub(1);
        }
        self.level != before
    }
}

/// The decode governor. Cheap and `Clone` because the app holds one and a
/// snapshot of its decision is published without lending the live one out.
#[derive(Clone, Debug)]
pub struct LayerPolicy {
    /// The decode budget, in cores. The default is the product's: one core.
    budget_cores: f32,
    step: Stepper,
    /// The load last reported, for the snapshot.
    load: f32,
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
            step: Stepper::new(MAX_PRESSURE),
            load: 0.0,
        }
    }

    /// Fix the decision level and stop responding to [`observe`](Self::observe).
    ///
    /// This exists for one purpose: a measurement harness that has to hold the
    /// governor in `Throttle` (or any level) to measure what that state does to
    /// the streams, on a host whose own load would never reach it. It is not
    /// product behaviour and nothing calls it on the product path.
    pub fn pin(&mut self, pressure: u8) {
        self.step.pinned = true;
        self.step.level = pressure.min(MAX_PRESSURE);
    }

    pub fn budget_cores(&self) -> f32 {
        self.budget_cores
    }

    /// How hard the policy is currently squeezing, 0 (nothing) to
    /// [`MAX_PRESSURE`] (everything skipped). A number a stats panel can show.
    pub fn pressure(&self) -> u8 {
        self.step.level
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
        self.step.observe(load_cores / self.budget_cores, dt)
    }

    /// What to do with a stream of this class right now.
    ///
    /// The table is the whole product decision, written out rather than
    /// computed: at each level the *least* important class is squeezed first,
    /// and a level never skips a class that outranks one it is still decoding.
    pub fn action(&self, priority: Priority) -> DecodeAction {
        // Rows are pressure 0..=4; columns are Hidden, Visible, Focused.
        const TABLE: [[DecodeAction; 3]; 5] = [
            // Hidden is never decoded, at any pressure: a tile nobody can see
            // is demoted by the layout (gallery pagination), not by load, so
            // the governor's idle level must not spend a decoder on it.
            [DecodeAction::Skip, DecodeAction::Full, DecodeAction::Full],
            [DecodeAction::Skip, DecodeAction::Full, DecodeAction::Full],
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
        TABLE[self.step.level as usize][priority.index()]
    }
}

/// What to do with one tile's *drawing* for now, under render pressure.
///
/// This is the render-side twin of [`DecodeAction`], and its fields are the
/// three levers the product has when the renderer is the bottleneck: draw fewer
/// tiles, draw each one at a lower resolution, or redraw the less important ones
/// less often.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderAction {
    /// Whether to draw the tile at all. `false` is "show fewer tiles": the cell
    /// is left empty rather than shown badly.
    pub draw: bool,
    /// Draw from a picture `1/scale` of the cell's resolution: 1 is native, 2 is
    /// half on each axis, i.e. a quarter of the texture and the generation cost.
    pub scale: u8,
    /// Redraw once every `redraw_divisor` ticks: 1 every tick. A non-speaker tile
    /// at 2 redraws at half rate and keeps its last picture in between.
    pub redraw_divisor: u8,
}

impl RenderAction {
    /// Everything on, at native resolution.
    pub const FULL: Self = Self {
        draw: true,
        scale: 1,
        redraw_divisor: 1,
    };
    /// Drawn, but redrawn at half rate: the first render step.
    const HALF_RATE: Self = Self {
        draw: true,
        scale: 1,
        redraw_divisor: 2,
    };
    /// Drawn at half resolution and half rate: the second render step.
    const HALF_RES: Self = Self {
        draw: true,
        scale: 2,
        redraw_divisor: 2,
    };
    /// Not drawn: the last render step.
    const NONE: Self = Self {
        draw: false,
        scale: 1,
        redraw_divisor: 1,
    };

    /// Whether this tile is drawn on the tick with the given `phase`. A tile at
    /// a half redraw rate is drawn on every other tick.
    pub fn redraws_on(self, phase: u64) -> bool {
        self.draw && self.redraw_divisor > 0 && phase.is_multiple_of(u64::from(self.redraw_divisor))
    }
}

/// The render governor: what to draw when the *renderer*, not the media thread,
/// is the bottleneck.
///
/// Its inputs are the UI's own frame cost (p95 over a window, in milliseconds)
/// and the CPU spent outside the media thread (in cores), both measured by the
/// app. The worse of the two normalized loads drives the level, so either signal
/// alone can raise the pressure and both must be quiet to release it. The level
/// steps through the same `HIGH`/`LOW`/`HOLD` band and timer the decode policy
/// uses, so a render squeeze cannot flap either.
///
/// It is a separate type from [`LayerPolicy`] because it is measured and applied
/// on a different thread: the media thread owns the decoders and the decode
/// budget, the UI thread owns the frames and the render budget. Both are the
/// same kind of decision — degrade the least important tile first, never
/// promote while a more important one is still worse off — which is why they
/// share [`Stepper`] and the same shape of table.
#[derive(Clone, Debug)]
pub struct RenderPolicy {
    budget_ms: f32,
    budget_cores: f32,
    step: Stepper,
    /// The normalized render load last observed (1.0 is the budget).
    load: f32,
}

impl Default for RenderPolicy {
    fn default() -> Self {
        Self::new(RENDER_BUDGET_MS, RENDER_BUDGET_CORES)
    }
}

impl RenderPolicy {
    /// A policy that acts when a frame costs more than `budget_ms` or the app
    /// spends more than `budget_cores` cores outside the media thread.
    pub fn new(budget_ms: f32, budget_cores: f32) -> Self {
        debug_assert!(
            budget_ms > 0.0 && budget_ms.is_finite(),
            "a frame budget of {budget_ms} ms is not a budget"
        );
        debug_assert!(
            budget_cores > 0.0 && budget_cores.is_finite(),
            "a CPU budget of {budget_cores} cores is not a budget"
        );
        Self {
            budget_ms,
            budget_cores,
            step: Stepper::new(MAX_PRESSURE),
            load: 0.0,
        }
    }

    /// Fix the render level, for a measurement harness (see [`LayerPolicy::pin`]).
    pub fn pin(&mut self, pressure: u8) {
        self.step.pinned = true;
        self.step.level = pressure.min(MAX_PRESSURE);
    }

    /// Whether [`pin`](Self::pin) has fixed the level.
    pub fn is_pinned(&self) -> bool {
        self.step.pinned
    }

    pub fn budget_ms(&self) -> f32 {
        self.budget_ms
    }

    pub fn budget_cores(&self) -> f32 {
        self.budget_cores
    }

    /// How hard the render policy is currently squeezing, 0 (nothing) to
    /// [`MAX_PRESSURE`] (only a throttled speaker tile left).
    pub fn pressure(&self) -> u8 {
        self.step.level
    }

    /// The normalized render load last reported; 1.0 is the budget.
    pub fn load(&self) -> f32 {
        self.load
    }

    /// Report the UI's frame cost (p95 over the window, in ms) and the CPU spent
    /// outside the media thread (in cores), with the interval they cover.
    /// Returns true if the level changed.
    ///
    /// The load is the worse of the two signals: a frame that misses its budget
    /// or a CPU that overruns it, whichever is further past. `dt` is the wall
    /// time since the previous call, so a sustained excursion — and only a
    /// sustained one — steps the level.
    pub fn observe(&mut self, frame_ms: f32, non_media_cores: f32, dt: Duration) -> bool {
        let by_frame = finite(frame_ms) / self.budget_ms;
        let by_cpu = finite(non_media_cores) / self.budget_cores;
        self.load = by_frame.max(by_cpu);
        self.step.observe(self.load, dt)
    }

    /// What to do with a tile of this class right now.
    ///
    /// The same shape as the decode table: rows are pressure 0..=4, columns are
    /// Hidden, Visible, Focused, and the least important class takes each step
    /// first. Hidden is redrawn at half rate, then at half resolution, then not
    /// drawn at all; Visible follows one step behind; the focused tile — the
    /// speaker — is touched last and only ever throttled, never dropped.
    pub fn action(&self, priority: Priority) -> RenderAction {
        const FULL: RenderAction = RenderAction::FULL;
        const HALF_RATE: RenderAction = RenderAction::HALF_RATE;
        const HALF_RES: RenderAction = RenderAction::HALF_RES;
        const NONE: RenderAction = RenderAction::NONE;
        const TABLE: [[RenderAction; 3]; 5] = [
            [FULL, FULL, FULL],
            [HALF_RATE, FULL, FULL],
            [HALF_RES, HALF_RATE, FULL],
            [NONE, HALF_RES, HALF_RATE],
            [NONE, NONE, HALF_RES],
        ];
        TABLE[self.step.level as usize][priority.index()]
    }
}

/// A reported value with a non-finite input turned into 0, so an unmeasurable
/// signal reads as "no pressure" rather than as a NaN that pins the level.
fn finite(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(policy: &mut LayerPolicy, load: f32, ms: u64) -> bool {
        policy.observe(load, Duration::from_millis(ms))
    }

    #[test]
    fn an_idle_policy_skips_hidden_and_decodes_everything_else() {
        // Hidden is skipped even at zero pressure (W2-L13): pagination demotes
        // off-screen tiles by layout, so no decoder time is spent on them
        // however idle the governor is. Visible and Focused still decode.
        let p = LayerPolicy::default();
        assert_eq!(p.pressure(), 0);
        assert_eq!(p.action(Priority::Hidden), DecodeAction::Skip);
        assert_eq!(p.action(Priority::Visible), DecodeAction::Full);
        assert_eq!(p.action(Priority::Focused), DecodeAction::Full);
    }

    #[test]
    fn hidden_skips_at_every_pressure_level() {
        // The W2-L13 contract, driven to each level with the same pin the
        // measurement harness uses: Hidden is Skip at 0, 1, 2, 3 and 4.
        for level in 0..=MAX_PRESSURE {
            let mut p = LayerPolicy::new(1.0);
            p.pin(level);
            assert_eq!(p.pressure(), level);
            assert_eq!(
                p.action(Priority::Hidden),
                DecodeAction::Skip,
                "Hidden decoded at pressure {level}"
            );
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
        assert_eq!(p.action(Priority::Hidden), DecodeAction::Skip);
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
            (DecodeAction::Skip, DecodeAction::Full, DecodeAction::Full)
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
    fn the_stage_outranks_every_camera_so_cameras_demote_first() {
        // Two cameras and two screens; the second publisher is presenting, so
        // slot 3 (2 + 1) is the Stage.
        let prios = stage_priorities(2, 2, Some(3));
        assert_eq!(
            prios,
            vec![
                Priority::Visible,
                Priority::Visible,
                Priority::Hidden,
                Priority::Focused,
            ]
        );
        // Drive to the level where both a camera and the Stage are touched: the
        // camera throttles while the Stage is still full.
        let mut p = LayerPolicy::new(1.0);
        tick(&mut p, 5.0, 2_000);
        tick(&mut p, 5.0, 2_000);
        assert_eq!(p.pressure(), 2);
        assert_eq!(p.action(prios[0]), DecodeAction::Throttle);
        assert_eq!(
            p.action(prios[3]),
            DecodeAction::Full,
            "the Stage demoted before a camera"
        );
        // And a screen nobody is watching is skipped before any camera.
        assert_eq!(p.action(prios[2]), DecodeAction::Skip);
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

    // -- the render axis -----------------------------------------------------

    fn rstep(p: &mut RenderPolicy, frame_ms: f32, cores: f32, ms: u64) -> bool {
        p.observe(frame_ms, cores, Duration::from_millis(ms))
    }

    #[test]
    fn an_idle_render_policy_draws_everything_natively() {
        let p = RenderPolicy::default();
        assert_eq!(p.pressure(), 0);
        for class in [Priority::Hidden, Priority::Visible, Priority::Focused] {
            assert_eq!(p.action(class), RenderAction::FULL);
        }
    }

    #[test]
    fn a_sustained_render_overload_steps_one_level_at_a_time() {
        let mut p = RenderPolicy::default();
        // A spike shorter than HOLD does nothing.
        assert!(!rstep(&mut p, 30.0, 0.0, 500));
        assert_eq!(p.pressure(), 0);
        // Sustained: the hidden class is redrawn at half rate first.
        assert!(rstep(&mut p, 30.0, 0.0, 1_500));
        assert_eq!(p.pressure(), 1);
        assert_eq!(p.action(Priority::Hidden).redraw_divisor, 2);
        assert_eq!(p.action(Priority::Visible), RenderAction::FULL);
        assert_eq!(p.action(Priority::Focused), RenderAction::FULL);
    }

    #[test]
    fn the_worse_of_the_two_render_signals_sets_the_level() {
        // The frame time alone is over budget...
        let mut by_frame = RenderPolicy::default();
        rstep(&mut by_frame, RENDER_BUDGET_MS * 2.0, 0.0, 2_000);
        assert_eq!(by_frame.pressure(), 1);
        // ...and so is the non-media CPU alone, with a comfortable frame time.
        let mut by_cpu = RenderPolicy::default();
        rstep(&mut by_cpu, 1.0, RENDER_BUDGET_CORES * 2.0, 2_000);
        assert_eq!(by_cpu.pressure(), 1);
        // Both quiet releases it, with the same hold.
        assert!(rstep(&mut by_cpu, 1.0, 0.0, 2_000));
        assert_eq!(by_cpu.pressure(), 0);
    }

    #[test]
    fn render_degradation_is_monotone_across_classes() {
        let mut p = RenderPolicy::default();
        let mut order = Vec::new();
        for _ in 0..MAX_PRESSURE {
            rstep(&mut p, 40.0, 4.0, 2_000);
            order.push((
                p.action(Priority::Hidden),
                p.action(Priority::Visible),
                p.action(Priority::Focused),
            ));
        }
        // Hidden takes the first cut, and every class is at least as degraded as
        // the one above it at every level.
        assert_eq!(
            order[0],
            (
                RenderAction::HALF_RATE,
                RenderAction::FULL,
                RenderAction::FULL
            )
        );
        assert_eq!(
            order[1],
            (
                RenderAction::HALF_RES,
                RenderAction::HALF_RATE,
                RenderAction::FULL
            )
        );
        assert_eq!(
            order[2],
            (
                RenderAction::NONE,
                RenderAction::HALF_RES,
                RenderAction::HALF_RATE
            )
        );
        assert_eq!(
            order[3],
            (
                RenderAction::NONE,
                RenderAction::NONE,
                RenderAction::HALF_RES
            )
        );
        // The speaker is never dropped, only ever throttled.
        assert!(p.action(Priority::Focused).draw);
        // And it stays pinned at the top.
        rstep(&mut p, 40.0, 4.0, 2_000);
        assert_eq!(p.pressure(), MAX_PRESSURE);
    }

    #[test]
    fn a_render_load_at_the_budget_does_not_flap() {
        // Alternating just above and just below the frame budget — the classic
        // flapping input — must leave the level where it started.
        let mut p = RenderPolicy::default();
        for i in 0..40 {
            let frame = if i % 2 == 0 { 13.0 } else { 17.0 };
            rstep(&mut p, frame, 0.0, 1_000);
        }
        assert_eq!(
            p.pressure(),
            0,
            "the render policy oscillated at the budget"
        );
        // 17.0 is inside the band (below HIGH = 1.10·16.7): it never even
        // accumulated time.
        assert!(p.load() < HIGH);
    }

    #[test]
    fn a_half_rate_tile_redraws_on_every_other_tick() {
        let drawn: Vec<bool> = (0..6)
            .map(|phase| RenderAction::HALF_RATE.redraws_on(phase))
            .collect();
        assert_eq!(drawn, [true, false, true, false, true, false]);
        // A dropped tile redraws never, whatever the phase.
        assert!(!RenderAction::NONE.redraws_on(0));
        // A full tile redraws every tick.
        assert!((0..3).all(|phase| RenderAction::FULL.redraws_on(phase)));
    }

    #[test]
    fn a_pinned_render_policy_holds_its_level() {
        let mut p = RenderPolicy::default();
        p.pin(3);
        assert_eq!(p.pressure(), 3);
        assert_eq!(p.action(Priority::Hidden), RenderAction::NONE);
        for _ in 0..20 {
            assert!(
                !rstep(&mut p, 100.0, 9.0, 5_000),
                "a pinned render policy stepped"
            );
        }
        assert_eq!(p.pressure(), 3);
        // The load is still recorded, so a run's snapshot is honest about it.
        assert!(p.load() > 1.0);
    }

    #[test]
    fn an_unmeasurable_signal_is_no_pressure_not_a_nan() {
        // The app has no `/proc` on some hosts and reports NaN or a negative;
        // neither may pin the level.
        let mut p = RenderPolicy::default();
        for _ in 0..20 {
            rstep(&mut p, f32::NAN, -1.0, 5_000);
        }
        assert_eq!(p.pressure(), 0);
        assert!(p.load().is_finite());
    }
}
