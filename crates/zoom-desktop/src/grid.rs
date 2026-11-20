//! The 25-tile grid: 25 synthetic sources, one frame clock, one handle per tile.
//!
//! This is the component the M1 budget is about. It is deliberately the *naïve*
//! image path — decode to I420, convert to RGBA on the CPU, hand the renderer a
//! fresh [`image::Handle`] per tile per frame — because that is the baseline a
//! video shader would have to beat, and the milestone's decision is taken from
//! the measurement rather than from taste.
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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::Subscription;
use iced::futures::Stream;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use iced::widget::image;
use zoom_client_media::frame::YuvFrame;
use zoom_client_media::frame_interval;
use zoom_client_media::synthetic::SyntheticSource;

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
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    handles: Vec<image::Handle>,
    /// Reused across tiles inside one frame; taken (moved into the handle) for
    /// each tile, so the allocation the renderer needs is the only one made.
    rgba: Vec<u8>,
    frame: YuvFrame,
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
        let sources = (0..TILES)
            .map(|i| SyntheticSource::new(TILE_W, TILE_H, fps, i as u32 + 1))
            .collect();

        let mut grid = Self {
            sources,
            handles: Vec::with_capacity(TILES),
            rgba: Vec::new(),
            frame: YuvFrame::black(TILE_W, TILE_H),
            index: 0,
            ticker: None,
            recent_ms: VecDeque::with_capacity(120),
            generated: 0,
        };
        grid.draw_once();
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
        self.handles.clear();
    }

    pub fn ticker(&self) -> Option<&Ticker> {
        self.ticker.as_ref()
    }

    pub fn handles(&self) -> &[image::Handle] {
        &self.handles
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
    pub fn tick(&mut self) -> f32 {
        let started = Instant::now();
        self.index = self.index.wrapping_add(1);

        for (tile, source) in self.sources.iter().enumerate() {
            source.frame_at_into(self.index, &mut self.frame);
            self.frame.to_rgba_into(&mut self.rgba);
            let pixels = std::mem::take(&mut self.rgba);
            self.handles[tile] = image::Handle::from_rgba(TILE_W, TILE_H, pixels);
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
    fn draw_once(&mut self) {
        self.handles.clear();
        for source in &self.sources {
            source.frame_at_into(0, &mut self.frame);
            self.frame.to_rgba_into(&mut self.rgba);
            let pixels = std::mem::take(&mut self.rgba);
            self.handles
                .push(image::Handle::from_rgba(TILE_W, TILE_H, pixels));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_grid_has_one_picture_per_tile() {
        let grid = Grid::new(30);
        assert_eq!(grid.handles().len(), TILES);
        assert_eq!(grid.generated(), 0);
        assert!(grid.ticker().is_none(), "the clock waits for the screen");
    }

    #[test]
    fn a_tick_still_has_one_picture_per_tile() {
        let mut grid = Grid::new(30);
        let first = grid.handles()[0].id();
        grid.tick();
        assert_eq!(grid.handles().len(), TILES);
        assert_eq!(grid.generated(), 1);
        // A new picture is a new handle: the renderer must upload, not reuse.
        assert_ne!(grid.handles()[0].id(), first);
    }

    #[test]
    fn the_generation_cost_is_recorded_and_bounded() {
        let mut grid = Grid::new(30);
        let ms = grid.tick();
        assert!(ms.is_finite() && ms >= 0.0);
        assert!(grid.recent_mean_ms() > 0.0);
    }

    #[test]
    fn tiles_get_different_pictures() {
        let mut grid = Grid::new(30);
        grid.tick();
        let ids: std::collections::BTreeSet<_> = grid
            .handles()
            .iter()
            .map(|h| format!("{:?}", h.id()))
            .collect();
        assert_eq!(ids.len(), TILES, "tiles share a texture");
    }
}
