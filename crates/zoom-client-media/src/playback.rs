//! The speaker side, as a trait.
//!
//! Playback is where the product's audio policy lands (M2): a mixer that takes
//! one decoded Opus stream per remote participant, minus the echo canceller's
//! reference, out to one device. The trait here is only the seam: the app hands
//! the implementation rendered PCM and asks for a buffer size, and never learns
//! which API is behind it.

/// One device's output. Sample rate and channel count are the implementation's
/// choice, reported so the mixer can resample once instead of per frame.
pub trait Playback {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;

    /// Submit interleaved `f32` samples for playback. Must not block for
    /// longer than filling the device buffer costs; the caller runs this on its
    /// own thread.
    fn write(&mut self, samples: &[f32]);

    /// Frames submitted but not yet heard, in device callback units. The mixer
    /// uses it to decide whether to drop or pad.
    fn queued_frames(&self) -> u32;
}
