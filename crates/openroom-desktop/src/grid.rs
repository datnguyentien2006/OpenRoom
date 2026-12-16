//! The 25-tile grid: 25 synthetic sources, one frame clock, one tile per cell.
//!
//! This is the component the M2 budget is about. M1 fed it the naïve path — I420
//! converted to RGBA on the CPU and uploaded through `image` handles — and
//! measured 10.5–11.5 ms of a 16.7 ms frame spent on the conversion alone
//! (ADR-0024). The tile module now hands the renderer the decoder's own planes
//! and lets the fragment shader do the matrix; what is left here is the source,
//! the clock, and the numbers the probe reads.
//!
//! Two clocks, on purpose:
//!
//! - the **frame clock** is a plain OS thread at the tile rate, not a 60 Hz
//!   `window::frames()` subscription: iced wakes on a message, and a tick that
//!   arrives at 30 Hz is 25 generations per second instead of 60;
//! - **presentation** is observed separately (`window::frames`), so the probe can
//!   count what actually reached the screen and how much CPU each frame cost.
//!
//! When the last screen leaves, the ticker is dropped, its thread's send fails,
//! and the thread exits. There is no "stop" message to forget to send.
//!
//! The tick is also where the **render governor** acts. The media thread's decode
//! budget cannot reduce a rasteriser's bill (ADR-0027 said so), so render
//! pressure is a second axis: the app measures the UI's frame cost and the CPU
//! spent outside the media thread, hands them to [`Grid::observe_render`], and
//! the grid applies the resulting render action per tile — draw it at a lower
//! resolution, redraw the non-speaker tiles less often, or drop the least
//! important ones. The decision itself is pure logic in
//! `openroom_client_media::policy::RenderPolicy`; this module only carries it out.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use iced::Subscription;
use iced::futures::Stream;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use openroom_client_media::frame::YuvFrame;
use openroom_client_media::frame_interval;
use openroom_client_media::policy::{Priority, RenderAction, RenderPolicy};
use openroom_client_media::synthetic::SyntheticSource;

use crate::tile::Tile;

/// Re-exported so the app's model can name the frame rate without reaching past
/// this module into the media crate: `Meeting` holds an `Fps`, and the screens
/// import it from here.
pub use openroom_client_media::Fps;

/// Tiles in the grid. The product's cap (ADR-0020) and the budget's load.
pub const TILES: usize = 25;
/// One tile's picture. 640×360 is the high simulcast layer.
pub const TILE_W: u32 = 640;
pub const TILE_H: u32 = 360;

/// The grid's frame clock: a thread that ticks `fps` times a second.
///
/// Fixed-rate against an absolute start, so a slow tick does not push the next
/// one back (the frame index stays in step with wall time, which is what a
/// codec's timestamps will be).
#[derive(Clone)]
pub struct Ticker {
    id: u64,
    interval: Duration,
    receiver: Arc<Mutex<Option<UnboundedReceiver<Instant>>>>,
}

impl std::fmt::Debug for Ticker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticker")
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

impl std::hash::Hash for Ticker {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Ticker {
    pub fn start(fps: Fps) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let interval = frame_interval(fps);
        let (tx, rx) = iced::futures::channel::mpsc::unbounded::<Instant>();

        let started = std::thread::Builder::new()
            .name(format!("zr-tick-{id}"))
            .spawn(move || pace(interval, tx));

        // A ticker that cannot start is not a reason to lose the window: the
        // grid then shows its first frame and the probe reports no frames,
        // which is a miss with a cause rather than a crash.
        if let Err(error) = started {
            tracing::error!("frame clock did not start: {error}");
        }

        Self {
            id,
            interval,
            receiver: Arc::new(Mutex::new(Some(rx))),
        }
    }

    pub fn subscription(&self) -> Subscription<Instant> {
        Subscription::run_with(self.clone(), listen)
    }
}

fn listen(ticker: &Ticker) -> impl Stream<Item = Instant> + use<> {
    crate::stream_once::take_or_spent(ticker.receiver.lock().expect("ticker receiver lock").take())
}

fn pace(interval: Duration, tx: UnboundedSender<Instant>) {
    let start = Instant::now();
    let mut n: u32 = 0;
    loop {
        n = n.wrapping_add(1);
        let due = start + interval * n;
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        if tx.unbounded_send(Instant::now()).is_err() {
            return; // the subscription is gone
        }
    }
}

/// The grid's state. Everything the probe needs to know is reachable from here.
pub struct Grid {
    /// One source per tile at the native size (`TILE_W`×`TILE_H`), and one at
    /// half, so a render step that lowers a tile's drawn resolution generates it
    /// at the lower size instead of downscaling on the CPU.
    sources: Vec<SyntheticSource>,
    half: Vec<SyntheticSource>,
    /// One frame per tile, shared with the renderer rather than copied into it.
    ///
    /// The frame is the size the tile is currently drawn at (`TILE_W/scale`), so
    /// a tile at half resolution owns a quarter-size picture — that is exactly
    /// what "lower the drawn resolution" costs and saves.
    frames: Vec<Arc<YuvFrame>>,
    /// The scale each tile's `frames` entry is at (1 = native, 2 = half).
    scales: Vec<u8>,
    /// Stable per-tile identity, unique across grids: the shader pipeline keys
    /// its textures on it, so two meetings cannot share a texture slot.
    ids: Vec<u64>,
    /// Each tile's class for the render table: the focused tile is the speaker,
    /// the rest are visible. One focused slot for now — M3's speaker view is what
    /// changes it — but the governor is built on the same `Priority` the decode
    /// policy uses.
    priorities: Vec<Priority>,
    /// The render governor: the worse of the UI's frame cost and the non-media
    /// CPU, with hysteresis, decides how much of each tile is drawn.
    render: RenderPolicy,
    index: u64,
    ticker: Option<Ticker>,
    /// The last few generation costs, for the on-screen number. A rolling
    /// window because a mean over the whole meeting hides a stall.
    recent_ms: VecDeque<f32>,
    /// Frames generated since the grid opened.
    generated: u64,
    /// Whether each tile is drawn. A tile the render governor dropped is not in
    /// [`Grid::tiles`] and leaves its cell empty.
    drawn: Vec<bool>,
    /// Each tile's picture counter, advanced only when its frame is regenerated.
    /// A tile drawn at half rate keeps its generation between redraws, so the
    /// renderer skips the upload rather than repeating it.
    generations: Vec<u64>,
}

impl Grid {
    pub fn new(fps: Fps) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);

        let sources = (0..TILES)
            .map(|i| SyntheticSource::new(TILE_W, TILE_H, fps, i as u32 + 1))
            .collect();
        let half = (0..TILES)
            .map(|i| SyntheticSource::new(TILE_W / 2, TILE_H / 2, fps, i as u32 + 1))
            .collect();
        let ids = (0..TILES)
            .map(|_| NEXT.fetch_add(1, Ordering::Relaxed))
            .collect();

        let mut grid = Self {
            sources,
            half,
            frames: (0..TILES)
                .map(|_| Arc::new(YuvFrame::black(TILE_W, TILE_H)))
                .collect(),
            scales: vec![1; TILES],
            ids,
            priorities: vec![Priority::Visible; TILES],
            render: RenderPolicy::default(),
            index: 0,
            ticker: None,
            recent_ms: VecDeque::with_capacity(120),
            generated: 0,
            drawn: vec![true; TILES],
            generations: vec![0; TILES],
        };
        grid.set_focus(Some(0));
        grid.apply_render_env();
        grid.first_picture();
        grid
    }

    /// Apply a measurement run's render budget and pinned level from the
    /// environment, if any.
    ///
    /// This mirrors `OPENROOM_GOVERNOR_PIN` on the decode side: `OPENROOM_RENDER_PIN` holds
    /// the render governor at a level this host may never reach on its own, and
    /// `OPENROOM_RENDER_BUDGET_MS`/`OPENROOM_RENDER_BUDGET_CORES` replace the product budget,
    /// so a render squeeze can be measured directly rather than waited for. In a
    /// normal launch none of these are set and the product budget applies.
    fn apply_render_env(&mut self) {
        use openroom_client_media::policy::{RENDER_BUDGET_CORES, RENDER_BUDGET_MS};
        let pin = std::env::var("OPENROOM_RENDER_PIN")
            .ok()
            .and_then(|v| v.parse().ok());
        let ms = std::env::var("OPENROOM_RENDER_BUDGET_MS")
            .ok()
            .and_then(|v| v.parse().ok());
        let cores = std::env::var("OPENROOM_RENDER_BUDGET_CORES")
            .ok()
            .and_then(|v| v.parse().ok());
        if pin.is_none() && ms.is_none() && cores.is_none() {
            return;
        }
        self.configure_render(
            ms.unwrap_or(RENDER_BUDGET_MS),
            cores.unwrap_or(RENDER_BUDGET_CORES),
            pin,
        );
        if let Some(level) = pin {
            tracing::warn!(
                level,
                "render governor pinned by OPENROOM_RENDER_PIN (measurement)"
            );
        }
    }

    /// Open the frame clock. Idempotent: entering the meeting twice does not
    /// start two threads.
    pub fn open(&mut self, fps: Fps) {
        if self.ticker.is_none() {
            self.ticker = Some(Ticker::start(fps));
        }
    }

    /// Close the frame clock and forget the frames. Called when the meeting
    /// screen goes away, so an idle welcome screen holds no textures.
    pub fn close(&mut self) {
        self.ticker = None;
        self.frames.clear();
    }

    pub fn ticker(&self) -> Option<&Ticker> {
        self.ticker.as_ref()
    }

    /// Name the tile the user is looking at — the speaker, for the render table.
    /// `None` leaves every tile visible. A stand-in until M3's speaker view picks
    /// the real one; the first tile is the probe and the measurement's focus.
    pub fn set_focus(&mut self, focus: Option<usize>) {
        for (i, priority) in self.priorities.iter_mut().enumerate() {
            *priority = if Some(i) == focus {
                Priority::Focused
            } else {
                Priority::Visible
            };
        }
    }

    /// Report the UI's frame cost (p95 over the window, in ms) and the CPU spent
    /// outside the media thread (in cores), with the interval they cover, and
    /// step the render governor. Returns true if the level changed.
    pub fn observe_render(&mut self, frame_ms: f32, non_media_cores: f32, dt: Duration) -> bool {
        self.render.observe(frame_ms, non_media_cores, dt)
    }

    /// How hard the render governor is squeezing, 0 (nothing) to 4 (only a
    /// throttled speaker tile left).
    pub fn render_pressure(&self) -> u8 {
        self.render.pressure()
    }

    /// The normalized render load last reported; 1.0 is the budget. The probe
    /// records it so a run's JSON says whether the renderer was under pressure.
    pub fn render_load(&self) -> f32 {
        self.render.load()
    }

    /// The render decision for tile `index`, clamped to the last tile so a live
    /// meeting with more slots than the grid has cannot index past the table.
    pub fn render_action(&self, index: usize) -> RenderAction {
        let i = index.min(TILES - 1);
        self.render.action(self.priorities[i])
    }

    /// Replace the render budget and focus, for a measurement run. The product
    /// uses [`RenderPolicy::default`].
    pub fn configure_render(&mut self, budget_ms: f32, budget_cores: f32, pin: Option<u8>) {
        self.render = RenderPolicy::new(budget_ms, budget_cores);
        if let Some(level) = pin {
            self.render.pin(level);
        }
    }

    /// Hold the render governor at level 0 and stop it responding.
    ///
    /// The synthetic grid is the renderer's 25-tile throughput baseline: the M2
    /// frame budget asks whether 25 tiles fit in a frame, so the governor must
    /// not meet that budget by drawing fewer. Only a run that set
    /// `OPENROOM_RENDER_PIN` overrides this — then the level was chosen deliberately,
    /// to measure the governor rather than the baseline.
    pub fn pin_render_off(&mut self) {
        if !self.render.is_pinned() {
            self.render.pin(0);
        }
    }

    /// The tiles to draw, one per drawn cell. Built per frame on purpose: 25
    /// structs holding an `Arc` clone is cheaper than the bookkeeping a stable
    /// vector would need to stay in step with the model.
    pub fn tiles(&self) -> Vec<Tile> {
        self.ids
            .iter()
            .zip(&self.frames)
            .zip(&self.generations)
            .enumerate()
            .filter(|(i, _)| self.drawn[*i])
            .map(|(_, ((&id, frame), &generation))| Tile::new(id, generation, frame.clone()))
            .collect()
    }

    pub fn generated(&self) -> u64 {
        self.generated
    }

    /// Mean generation cost over the last second or so, for the on-screen stat.
    pub fn recent_mean_ms(&self) -> f32 {
        if self.recent_ms.is_empty() {
            return 0.0;
        }
        self.recent_ms.iter().sum::<f32>() / self.recent_ms.len() as f32
    }

    /// Advance the drawn, due tiles to their next frame and return what it cost.
    ///
    /// The render governor decides, per tile, whether it is drawn at all, whether
    /// this tick redraws it, and at what resolution it is generated. A tile that
    /// is not due keeps its picture *and its generation*, so the renderer skips
    /// the upload — the saving is real, not a repeated upload of the same frame.
    pub fn tick(&mut self) -> f32 {
        let started = Instant::now();
        self.index = self.index.wrapping_add(1);

        for i in 0..TILES {
            let action = self.render.action(self.priorities[i]);
            self.drawn[i] = action.draw;
            if !action.redraws_on(self.index) {
                continue;
            }
            let scale = action.scale.max(1);
            let (width, height) = (TILE_W / u32::from(scale), TILE_H / u32::from(scale));
            if self.scales[i] != scale || self.frames[i].width != width {
                self.frames[i] = Arc::new(YuvFrame::black(width, height));
                self.scales[i] = scale;
            }

            let target = match Arc::get_mut(&mut self.frames[i]) {
                Some(unique) => unique,
                None => {
                    self.frames[i] = Arc::new(YuvFrame::black(width, height));
                    Arc::get_mut(&mut self.frames[i]).expect("a frame created here is unique")
                }
            };
            let source = if scale == 1 {
                &self.sources[i]
            } else {
                &self.half[i]
            };
            source.frame_at_into(self.index, target);
            self.generations[i] = self.generations[i].wrapping_add(1);
        }

        let ms = started.elapsed().as_secs_f32() * 1000.0;
        self.generated = self.generated.wrapping_add(1);
        if self.recent_ms.len() == self.recent_ms.capacity() {
            self.recent_ms.pop_front();
        }
        self.recent_ms.push_back(ms);
        ms
    }

    /// The very first picture, so the grid is not 25 empty boxes before the
    /// first tick.
    fn first_picture(&mut self) {
        for i in 0..TILES {
            *self.frames.get_mut(i).expect("one frame per tile") =
                Arc::new(YuvFrame::black(TILE_W, TILE_H));
            if let Some(target) = Arc::get_mut(&mut self.frames[i]) {
                self.sources[i].frame_at_into(0, target);
            }
        }
    }
}

/// How often the render governor is fed. A second is short enough to react to a
/// rasteriser that has become the bottleneck and long enough that the p95 is
/// over many frames rather than one.
const RENDER_SAMPLE_EVERY: Duration = Duration::from_millis(1_000);

/// The UI-side measurement the render governor runs on.
///
/// Two signals, both read here rather than in the policy (which is pure):
///
/// - **the frame cost** is the reading thread's own CPU, `se.sum_exec_runtime`
///   from `/proc/self/schedstat`, in milliseconds, sampled at every frame-clock
///   tick. This is the same quantity the budget probe calls per-frame CPU; the
///   window's p95 is the "frame time" the governor turns on.
/// - **the process CPU rate** is `utime + stime` from `/proc/self/stat` over the
///   interval, in cores. The caller subtracts the media thread's own budget
///   (ADR-0027) to get the non-media share, so the same CPU is never charged
///   twice.
///
/// On a host without `/proc` both reads are `None`, the window stays empty, and
/// the governor never steps — the honest behaviour, not a zero that looks like a
/// quiet machine.
pub struct RenderSignal {
    /// The frame costs since the window began, for the p95.
    window: VecDeque<f32>,
    last_frame_ns: Option<u64>,
    last_sample: Instant,
    last_process_ticks: Option<u64>,
}

impl Default for RenderSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderSignal {
    pub fn new() -> Self {
        Self {
            window: VecDeque::with_capacity(120),
            last_frame_ns: None,
            last_sample: Instant::now(),
            last_process_ticks: crate::procstat::ticks("/proc/self/stat"),
        }
    }

    /// Stamp one frame-clock tick: the CPU the frame that tick caused.
    pub fn ticked(&mut self) {
        let Some(ns) = crate::procstat::schedstat_ns("/proc/self/schedstat") else {
            return;
        };
        if let Some(previous) = self.last_frame_ns {
            let ms = ns.saturating_sub(previous) as f32 / 1_000_000.0;
            if self.window.len() == self.window.capacity() {
                self.window.pop_front();
            }
            self.window.push_back(ms);
        }
        self.last_frame_ns = Some(ns);
    }

    /// Once per [`RENDER_SAMPLE_EVERY`], the frame-time p95 over the window and
    /// the non-media CPU over the interval, with the interval it covered.
    /// `None` until the interval is up or before any frame was sampled.
    ///
    /// `media_cores` is the decode governor's own measurement of the media
    /// thread (ADR-0027); it is subtracted, because a CPU already charged to the
    /// media budget must not also read as render pressure.
    pub fn due(&mut self, now: Instant, media_cores: f32) -> Option<(f32, f32, Duration)> {
        let dt = now.duration_since(self.last_sample);
        if dt < RENDER_SAMPLE_EVERY || self.window.is_empty() {
            return None;
        }
        self.last_sample = now;

        let frame_ms = p95(&mut self.window);
        let cores = match (
            crate::procstat::ticks("/proc/self/stat"),
            self.last_process_ticks,
        ) {
            (Some(now_ticks), Some(previous)) if dt.as_secs_f32() > 0.0 => {
                (now_ticks.saturating_sub(previous)) as f32 / 100.0 / dt.as_secs_f32()
            }
            _ => 0.0,
        };
        self.last_process_ticks = crate::procstat::ticks("/proc/self/stat");
        Some((frame_ms, (cores - media_cores).max(0.0), dt))
    }
}

/// The nearest-rank 95th percentile of a window, in place-sorted scratch. Empty
/// is zero — the honest "no measurement" rather than a NaN.
fn p95(window: &mut VecDeque<f32>) -> f32 {
    if window.is_empty() {
        return 0.0;
    }
    let mut values: Vec<f32> = window.iter().copied().collect();
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = (values.len() as f32 * 0.95).ceil() as usize;
    values[rank.saturating_sub(1).min(values.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_grid_has_one_picture_per_tile() {
        let grid = Grid::new(30);
        assert_eq!(grid.tiles().len(), TILES);
        assert_eq!(grid.generated(), 0);
        assert!(grid.ticker().is_none(), "the clock waits for the screen");
    }

    #[test]
    fn a_tick_still_has_one_picture_per_tile() {
        let mut grid = Grid::new(30);
        let first = grid.tiles()[0].generation();
        grid.tick();
        assert_eq!(grid.tiles().len(), TILES);
        assert_eq!(grid.generated(), 1);
        // A new picture is a new generation: the renderer must upload, not
        // reuse what is in the texture.
        assert_ne!(grid.tiles()[0].generation(), first);
    }

    #[test]
    fn the_generation_cost_is_recorded_and_bounded() {
        let mut grid = Grid::new(30);
        let ms = grid.tick();
        assert!(ms.is_finite() && ms >= 0.0);
        assert!(grid.recent_mean_ms() > 0.0);
    }

    #[test]
    fn tiles_get_different_pictures_and_stable_identity() {
        let mut grid = Grid::new(30);
        grid.tick();
        let tiles = grid.tiles();
        let ids: std::collections::BTreeSet<_> = tiles.iter().map(Tile::id).collect();
        assert_eq!(ids.len(), TILES, "tiles share a texture slot");

        // The id is what the pipeline keys textures on: it must survive a tick,
        // or every frame would allocate 25 new texture sets.
        let after = grid.tiles();
        for (before, after) in tiles.iter().zip(&after) {
            assert_eq!(before.id(), after.id());
        }
    }

    #[test]
    fn a_tick_does_not_write_into_a_frame_the_renderer_holds() {
        let mut grid = Grid::new(30);
        // A primitive alive across a tick is exactly the renderer's situation.
        let held = grid.tiles()[0].clone();
        let snapshot = held.frame().clone();
        grid.tick();

        assert_eq!(
            held.frame(),
            &snapshot,
            "the frame the renderer holds was overwritten in place"
        );
        assert!(
            !std::ptr::eq(held.frame(), grid.tiles()[0].frame()),
            "the grid kept decoding into the buffer it had already handed out"
        );
    }

    #[test]
    fn a_render_squeeze_redraws_a_non_speaker_tile_at_half_rate() {
        let mut grid = Grid::new(30);
        grid.set_focus(Some(0));
        // Level 2: the visible tiles are redrawn at half rate, the speaker is not.
        grid.configure_render(16.7, 1.0, Some(2));

        let mut visible = Vec::new();
        let mut focused = Vec::new();
        for _ in 0..4 {
            grid.tick();
            visible.push(grid.tiles()[1].generation());
            focused.push(grid.tiles()[0].generation());
        }
        // The visible tile redrew on phases 2 and 4: two advances in four ticks.
        assert_eq!(visible[3] - visible[0], 2, "{visible:?}");
        // The focused tile redrew on every tick.
        assert_eq!(focused, [1, 2, 3, 4], "{focused:?}");
    }

    #[test]
    fn a_deep_render_squeeze_shows_fewer_tiles_at_lower_resolution() {
        let mut grid = Grid::new(30);
        grid.set_focus(Some(0));
        // Level 4: the visible tiles are dropped, the speaker is at half
        // resolution — a quarter-size picture, redrawn every other tick.
        grid.configure_render(16.7, 1.0, Some(4));
        grid.tick();
        grid.tick();

        let tiles = grid.tiles();
        assert_eq!(tiles.len(), 1, "only the speaker is drawn");
        assert_eq!(
            (tiles[0].frame().width(), tiles[0].frame().height()),
            (TILE_W / 2, TILE_H / 2),
            "the drawn resolution did not fall"
        );
    }

    #[test]
    fn a_sustained_render_overload_drops_tiles_only_after_the_hold() {
        let mut grid = Grid::new(30);
        grid.set_focus(Some(0));
        // A spike shorter than HOLD does nothing.
        grid.observe_render(60.0, 6.0, Duration::from_millis(500));
        assert_eq!(grid.render_pressure(), 0);
        assert_eq!(grid.tiles().len(), TILES);
        // Sustained, it steps — and at level 1 the tiles are only half-rate.
        grid.observe_render(60.0, 6.0, Duration::from_millis(1_500));
        assert_eq!(grid.render_pressure(), 1);
        assert_eq!(grid.tiles().len(), TILES);
        // It keeps stepping until only the speaker is left, and never before a
        // tick applies the decision.
        for _ in 0..3 {
            grid.observe_render(60.0, 6.0, Duration::from_millis(2_000));
        }
        assert_eq!(grid.render_pressure(), 4);
        grid.tick();
        assert_eq!(grid.tiles().len(), 1, "the squeeze did not drop tiles");
    }

    #[test]
    fn a_baseline_grid_never_degrades_because_the_budget_must_stay_honest() {
        // The synthetic grid is the renderer's throughput baseline, so a
        // sustained overload must not drop a tile — otherwise the frame budget
        // would pass by drawing fewer. The governor acts only on a live meeting.
        let mut grid = Grid::new(30);
        grid.pin_render_off();
        for _ in 0..20 {
            grid.observe_render(60.0, 6.0, Duration::from_millis(2_000));
        }
        assert_eq!(grid.render_pressure(), 0);
        grid.tick();
        assert_eq!(grid.tiles().len(), TILES, "the baseline grid degraded");
    }

    #[test]
    fn a_quiet_render_load_releases_the_squeeze() {
        let mut grid = Grid::new(30);
        grid.set_focus(Some(0));
        // A sustained overload drives the level to 3 (the speaker is still drawn,
        // throttled).
        for _ in 0..3 {
            grid.observe_render(60.0, 6.0, Duration::from_millis(2_000));
        }
        assert_eq!(grid.render_pressure(), 3);
        grid.tick();
        assert_eq!(grid.tiles().len(), TILES, "level 3 still draws every tile");
        // Now quiet for the hold: the level steps back down.
        assert!(grid.observe_render(1.0, 0.0, Duration::from_millis(2_000)));
        assert_eq!(grid.render_pressure(), 2);
    }
}
