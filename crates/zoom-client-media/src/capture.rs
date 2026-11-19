//! The camera side, as a trait.
//!
//! A capture source produces a [`YuvFrame`] when asked. It does not own a
//! thread, does not call back, and does not know what a tile is: the caller
//! decides when to pull, which is what makes the grid's frame budget measurable
//! (the renderer's clock is the only clock).
//!
//! M3's adapters (v4l2 on Linux, Media Foundation on Windows) implement this;
//! they are `cfg`-gated leaves, and a build with neither still compiles and
//! tests, because [`crate::synthetic::SyntheticSource`] is the source the
//! default build uses.

use std::time::Duration;

use crate::frame::YuvFrame;

/// Something that can produce frames. Called from the thread that owns it — the
/// app's frame clock — so implementations must not block for longer than a
/// frame interval, and must return `None` rather than stall when the device has
/// nothing ready.
pub trait Capture {
    /// The frame for time `now` (monotonic, from the process's own clock).
    /// Returning `None` means "no frame yet"; it is not an error.
    fn frame(&mut self, now: Duration) -> Option<YuvFrame>;

    /// The size this source produces, so a layout can be chosen before the
    /// first frame arrives.
    fn dimensions(&self) -> (u32, u32);

    /// Whether the device is open. A closed device that reports frames is a bug.
    fn is_open(&self) -> bool;
}

/// A source that can be turned on and off, for the pre-join camera toggle.
///
/// Separate from [`Capture`] because not every capture source is switchable
/// (a file replay, a test double) and forcing `set_enabled` on all of them would
/// mean writing methods that lie.
pub trait Switchable {
    fn set_enabled(&mut self, enabled: bool);
}
