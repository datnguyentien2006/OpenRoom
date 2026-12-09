//! Animated frames with no camera, no file and no codec.
//!
//! The 25-tile grid is measured in M1 before any media path exists, and a
//! measurement fed by a real decoder would answer the wrong question: is a slow
//! frame the renderer or the codec? This source answers the renderer's question
//! only. It generates I420 directly — the same format a decoder produces — so
//! the grid's upload and conversion cost is the real one.
//!
//! It is deterministic: a frame is a pure function of its index, so a snapshot
//! test can compare bytes, and two runs of the same 60-second window are
//! comparable. `seed` varies the tint and the phase, so 25 tiles are
//! distinguishable in a screenshot instead of 25 identical panels.

use std::time::Duration;

use crate::capture::{Capture, Switchable};
use crate::frame::YuvFrame;
use crate::{Fps, frame_interval};

/// What each generated frame contains. Kept small and readable: a gradient, a
/// bar that sweeps, and a block that crosses — enough that a stalled or
/// duplicated frame is visible on screen, which is the failure a synthetic
/// source exists to make obvious.
#[derive(Clone, Copy, Debug)]
pub struct SyntheticSource {
    width: u32,
    height: u32,
    fps: Fps,
    seed: u32,
    open: bool,
    /// The index of the last frame handed out, so a caller that pulls faster
    /// than the frame rate gets nothing rather than duplicates.
    last: Option<u64>,
}

impl SyntheticSource {
    pub fn new(width: u32, height: u32, fps: Fps, seed: u32) -> Self {
        assert!(fps > 0, "fps must be positive");
        Self {
            width,
            height,
            fps,
            seed,
            open: true,
            last: None,
        }
    }

    /// 640×360 at 30 fps, the size the product's high simulcast layer uses.
    pub fn hd(seed: u32) -> Self {
        Self::new(640, 360, 30, seed)
    }

    /// The frame for a given index. Pure: same index, same bytes.
    pub fn frame_at(&self, index: u64) -> YuvFrame {
        let mut frame = YuvFrame::black(self.width, self.height);
        self.frame_at_into(index, &mut frame);
        frame
    }

    /// [`frame_at`](Self::frame_at), writing into a frame the caller already
    /// owns.
    ///
    /// The grid holds 25 frames and regenerates them 30 times a second. A
    /// generator that allocates 75 planes per tick and writes every pixel with
    /// a division in it would be the slowest thing on the screen, and the
    /// renderer's budget would be measured through it. So the rows are filled
    /// with `fill` (a memset) and only the moving bar and block are written
    /// per pixel — the same picture, at a cost that disappears next to a
    /// texture upload.
    pub fn frame_at_into(&self, index: u64, frame: &mut YuvFrame) {
        assert_eq!(
            (frame.width, frame.height),
            (self.width, self.height),
            "frame_at_into needs a frame of the source's size"
        );
        let w = self.width as usize;
        let h = self.height as usize;
        let i = index as usize;

        // Luma: a vertical gradient that drifts with the index, a bright bar
        // that sweeps left to right, and a block that moves diagonally.
        let drift = (i * 3) % 120;
        for row in 0..h {
            let base = ((row * 100 / h) + drift) % 110 + 24;
            frame.y[row * w..(row + 1) * w].fill(base as u8);
        }

        let bar_x = (i * 11) % w;
        let bar_w = (w / 20).max(4);
        let bar_end = (bar_x + bar_w).min(w);
        for row in 0..h {
            frame.y[row * w + bar_x..row * w + bar_end].fill(235);
        }

        let (bx, by) = ((i * 7) % w, (i * 5) % h);
        let block = (w / 12).max(8);
        for row in by..(by + block).min(h) {
            frame.y[row * w + bx..row * w + (bx + block).min(w)].fill(32);
        }

        // Chroma: a constant tint per source, so 25 tiles are 25 colours.
        let seed = self.seed;
        let u = (128 + (seed % 5) * 12) as u8;
        let v = (128 + (seed % 7) * 9) as u8;
        frame.u.fill(u);
        frame.v.fill(v);
    }
}

impl Capture for SyntheticSource {
    fn frame(&mut self, now: Duration) -> Option<YuvFrame> {
        if !self.open {
            return None;
        }
        let index = (now.as_nanos() / frame_interval(self.fps).as_nanos()) as u64;
        if self.last.is_some_and(|last| index <= last) {
            return None;
        }
        self.last = Some(index);
        Some(self.frame_at(index))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl Switchable for SyntheticSource {
    fn set_enabled(&mut self, enabled: bool) {
        self.open = enabled;
        if !enabled {
            self.last = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_the_requested_size_and_format() {
        let f = SyntheticSource::hd(1).frame_at(0);
        assert_eq!((f.width, f.height), (640, 360));
        assert_eq!(f.y.len(), 640 * 360);
        assert_eq!(f.u.len(), 640 * 360 / 4);
    }

    #[test]
    fn the_same_index_is_the_same_bytes() {
        let src = SyntheticSource::hd(3);
        assert_eq!(src.frame_at(42), src.frame_at(42));
    }

    #[test]
    fn writing_into_an_owned_frame_rewrites_every_plane() {
        let src = SyntheticSource::hd(2);
        let mut frame = YuvFrame::black(640, 360);
        // Dirty every byte, so a generator that skipped a row would show up.
        frame.y.fill(0xAA);
        frame.u.fill(0xAA);
        frame.v.fill(0xAA);
        src.frame_at_into(7, &mut frame);
        assert_eq!(frame, src.frame_at(7));
    }

    #[test]
    fn consecutive_frames_differ() {
        let src = SyntheticSource::hd(3);
        assert_ne!(src.frame_at(0), src.frame_at(1));
        // A 30-frame step must differ everywhere, not just subtly: animation
        // that is invisible on screen is a measurement that cannot detect a
        // frozen renderer.
        assert_ne!(src.frame_at(0).y, src.frame_at(30).y);
    }

    #[test]
    fn seeds_tint_tiles_differently() {
        let a = SyntheticSource::hd(0).frame_at(0);
        let b = SyntheticSource::hd(1).frame_at(0);
        assert_ne!(a.u, b.u, "two tiles should not be the same colour");
    }

    #[test]
    fn pulling_faster_than_the_rate_yields_nothing() {
        let mut src = SyntheticSource::new(64, 36, 30, 0);
        assert!(src.frame(Duration::ZERO).is_some());
        // A second pull inside the same 1/30 s is not a new frame.
        assert!(src.frame(Duration::from_millis(5)).is_none());
        assert!(src.frame(Duration::from_millis(34)).is_some());
    }

    #[test]
    fn a_closed_source_produces_nothing() {
        let mut src = SyntheticSource::hd(0);
        src.set_enabled(false);
        assert!(!src.is_open());
        assert!(src.frame(Duration::from_millis(100)).is_none());
        src.set_enabled(true);
        assert!(src.frame(Duration::from_millis(200)).is_some());
    }

    #[test]
    fn thirty_frames_in_a_second_are_thirty_distinct_pictures() {
        // The grid's budget is "25 tiles at 30 fps"; this pins the source's side
        // of that contract.
        let mut src = SyntheticSource::hd(0);
        let mut seen = Vec::new();
        for n in 0..30u64 {
            let t = frame_interval(30) * n as u32 + frame_interval(30) / 2;
            seen.push(src.frame(t).expect("one frame per interval").y.clone());
        }
        let mut unique = seen.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 30, "frames repeat inside one second");
    }
}
