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

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use iced::Subscription;
use iced::futures::Stream;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use zoom_client_media::frame::YuvFrame;
use zoom_client_media::frame_interval;
use zoom_client_media::synthetic::SyntheticSource;

use crate::tile::Tile;

/// Re-exported so the app's model can name the frame rate without reaching past
/// this module into the media crate: `Meeting` holds an `Fps`, and the screens
/// import it from here.
pub use zoom_client_media::Fps;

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
    sources: Vec<SyntheticSource>,
    /// One frame per tile, shared with the renderer rather than copied into it.
    ///
    /// The source decodes in place: while the renderer still holds the previous
    /// frame (it does, for as long as a primitive is alive), the `Arc` is not
    /// unique, so the tick allocates a fresh frame instead of writing into one
    /// the GPU has been handed. In the steady state the refcount is back to one
    /// between ticks and no allocation happens at all.
    frames: Vec<Arc<YuvFrame>>,
    /// Stable per-tile identity, unique across grids: the shader pipeline keys
    /// its textures on it, so two meetings cannot share a texture slot.
    ids: Vec<u64>,
    index: u64,
    ticker: Option<Ticker>,
    /// The last few generation costs, for the on-screen number. A rolling
    /// window because a mean over the whole meeting hides a stall.
    recent_ms: VecDeque<f32>,
    /// Frames generated since the grid opened.
    generated: u64,
}

impl Grid {
    pub fn new(fps: Fps) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);

        let sources = (0..TILES)
            .map(|i| SyntheticSource::new(TILE_W, TILE_H, fps, i as u32 + 1))
            .collect();
        let ids = (0..TILES)
            .map(|_| NEXT.fetch_add(1, Ordering::Relaxed))
            .collect();

        let mut grid = Self {
            sources,
            frames: (0..TILES)
                .map(|_| Arc::new(YuvFrame::black(TILE_W, TILE_H)))
                .collect(),
            ids,
            index: 0,
            ticker: None,
            recent_ms: VecDeque::with_capacity(120),
            generated: 0,
        };
        grid.first_picture();
        grid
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

    /// The tiles to draw, one per cell. Built per frame on purpose: 25 structs
    /// holding an `Arc` clone is cheaper than the bookkeeping a stable vector
    /// would need to stay in step with the model.
    pub fn tiles(&self) -> Vec<Tile> {
        self.ids
            .iter()
            .zip(&self.frames)
            .map(|(&id, frame)| Tile::new(id, self.index, frame.clone()))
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

    /// Advance every tile to frame `index + 1` and return what it cost.
    ///
    /// This is now the cost of *generating* the source frame: the conversion
    /// that used to be here is the GPU's job (ADR-0024), and the probe's
    /// per-presented-frame CPU is what measures the whole path.
    pub fn tick(&mut self) -> f32 {
        let started = Instant::now();
        self.index = self.index.wrapping_add(1);

        for (source, frame) in self.sources.iter().zip(self.frames.iter_mut()) {
            let target = match Arc::get_mut(frame) {
                Some(unique) => unique,
                None => {
                    *frame = Arc::new(YuvFrame::black(TILE_W, TILE_H));
                    Arc::get_mut(frame).expect("a frame created here is unique")
                }
            };
            source.frame_at_into(self.index, target);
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
        for (source, frame) in self.sources.iter().zip(self.frames.iter_mut()) {
            *frame = Arc::new(YuvFrame::black(TILE_W, TILE_H));
            if let Some(target) = Arc::get_mut(frame) {
                source.frame_at_into(0, target);
            }
        }
    }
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
}
