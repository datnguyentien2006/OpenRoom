//! The speaker side, as a trait.
//!
//! Playback is where the product's audio policy lands (M2): a mixer that takes
//! one decoded Opus stream per remote participant, minus the echo canceller's
//! reference, out to one device. The trait here is only the seam: the app hands
//! the implementation rendered PCM and asks for a buffer size, and never learns
//! which API is behind it.
//!
//! The policy itself is [`crate::mixer`] — the sum, the bounds and the rail —
//! because that is the part that has to be right on every machine and is
//! testable on none of them. This module is the device: the part that is
//! different on every machine.
//!
//! # Where the device is
//!
//! [`NullDevice`] is what the audio thread runs on a machine with no card, so
//! the mixer and the thread have a valid sink even when nobody can hear them.
//! On a machine with a card, [`crate::device::CpalPlayback`] implements this
//! trait with cpal's ALSA host (M2 item 2) — behind the `audio-device` feature,
//! because on Linux cpal needs `libasound2-dev` at build time and the headless
//! build machines this project measures on do not have it. The seam is the
//! trait, so the choice is a `cfg` at one call site, not a rewrite.
//! [ADR-0026](../../docs/adr/0026-audio-out-mixer-now-device-later.md) records
//! the options and the choice.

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

    /// The backend's mean output-buffer delay in microseconds, `0` when it
    /// reports none. It is the device layer's own answer to "how long after a
    /// sample is written does the speaker play it" — the render half of the
    /// play-to-capture delay an echo canceller has to be aligned to. `0` on a
    /// sink with no callback ([`NullDevice`]).
    fn output_delay_us(&self) -> u64 {
        0
    }

    /// Whether the backend has reported this device gone or the route moved.
    /// Once true, the caller reopens its selection (re-resolving the OS default
    /// on every open) rather than keep writing a handle that still names the old
    /// device. `false` for a sink with no real device ([`NullDevice`]).
    fn device_lost(&self) -> bool {
        false
    }

    /// Frames the device had to discard because the producer outran it. Zero on
    /// a sink that stores nothing; a rising number on a real device means the
    /// pacer is not keeping up with the format it was built for.
    fn dropped_frames(&self) -> u64 {
        0
    }

    /// Device callbacks that starved: the ring did not hold the frames the
    /// callback asked for, so it played silence early. This is the **device
    /// xrun**, distinct from a jitter-buffer underrun
    /// ([`crate::jitter::JitterStats::underruns`], a play-out the queue could
    /// not fill). The two are the split the measurement needs: a path underrun
    /// says the held delay was too small, an xrun says the ring was drained
    /// faster than the producer filled it. Zero on a sink with no callback.
    fn underruns(&self) -> u64 {
        0
    }

    /// Errors the backend itself reported — ALSA faults and the like, the
    /// device's own account of a fault below this crate. Zero on a sink with no
    /// backend. Not the same as [`underruns`](Self::underruns): a backend can
    /// x-run without the ring having starved, and the ring can starve on a
    /// backend that never reports one. Recovered xruns are
    /// [`recovered_xruns`](Self::recovered_xruns), not errors.
    fn errors(&self) -> u64 {
        0
    }

    /// Backend xruns the backend recovered from on its own (cpal's ALSA host
    /// `prepare()`s and resumes the stream). Kept out of
    /// [`errors`](Self::errors) so a clean run's report does not count a
    /// recovered xrun as a fault.
    fn recovered_xruns(&self) -> u64 {
        0
    }

    /// Backend position queries that failed transiently while the stream kept
    /// running (the pulse ALSA shim's `snd_pcm_avail_delay` EIO on WSLg). Also
    /// kept out of [`errors`](Self::errors): the sink is re-negotiating, the
    /// callbacks resume, and nothing was lost. A run reports it separately so
    /// the event stays visible instead of being silently swallowed.
    fn backend_stalls(&self) -> u64 {
        0
    }
}

/// One device's input, the mirror of [`Playback`]: the microphone side.
///
/// The trait is the seam the same way `Playback`'s is — the app reads samples
/// and a level, and never learns which API is behind it. `M3`'s echo canceller
/// will consume the same `read`/`level` pair; the level is the number a
/// pre-join meter draws.
pub trait AudioCapture {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;

    /// Drain up to `out.len()` interleaved samples; returns how many were
    /// written. Fewer than `out.len()` means the device had nothing ready,
    /// which is not an error.
    fn read(&mut self, out: &mut [f32]) -> usize;

    /// The most recent block's RMS level in `0.0..=1.0`, for a meter. `0.0`
    /// before any block has arrived.
    fn level(&self) -> f32;

    /// Whether the backend has reported this device gone or the route moved.
    /// Once true, the caller reopens its selection rather than drain a handle
    /// that will never fill again — reopening re-resolves the OS default live.
    /// `false` for a source with no real device behind it.
    fn device_lost(&self) -> bool {
        false
    }

    /// Frames waiting in the device's ring right now, `0` when the source has
    /// no ring (a synthetic generator, a null device). The send path reads it
    /// to report the only capture-side queue it can see.
    fn queued_frames(&self) -> u32 {
        0
    }

    /// Frames in the most recent device callback (the period), `0` when the
    /// source is not a real device. It is the floor under the capture queue:
    /// even an empty ring has samples up to one period old.
    fn block_frames(&self) -> u32 {
        0
    }

    /// The backend's mean capture-to-callback delay in microseconds, `0` when it
    /// reports none. The device layer's own answer to "how long was this sample
    /// in the backend's buffer before the app saw it".
    fn capture_delay_us_avg(&self) -> u64 {
        0
    }

    /// The same delay at percentile `p` in `0.0..=1.0`, microseconds, `0` when
    /// the backend reports none.
    fn capture_delay_us_pct(&self, _p: f64) -> u64 {
        0
    }

    /// Whether [`capture_delay_us_avg`](Self::capture_delay_us_avg) is the
    /// backend's own measurement (`true`) or a period-based floor the source
    /// derived because the backend reports no capture instant (`false`).
    ///
    /// Defaults to `false` for a source that reports no delay at all, so a
    /// report cannot mistake a device period for a backend reading.
    fn capture_delay_is_backend(&self) -> bool {
        false
    }

    /// Samples the device's own ring discarded because the reader fell behind,
    /// since open. `0` for a source with no bounded device ring.
    ///
    /// This is *not* the same number as the send path's `capture_overrun`, which
    /// counts the app-side mono queue. The device ring is the queue below it,
    /// and when it fills it drops the oldest samples silently: the audio simply
    /// has a hole. A reader that only watches the app queue can see
    /// `capture_overrun=0` while the device throws audio away every period.
    fn dropped_samples(&self) -> u64 {
        0
    }
}

/// A device that is never heard.
///
/// It accepts whatever it is given and plays it nowhere. Two situations need
/// exactly that and nothing more:
///
/// - **A machine with no sound card** — this project's CI and this operator's
///   WSL — where the audio thread must still run so the mixer's bounds, levels
///   and stats behave under real timing rather than under a test double's
///   fiction.
/// - **A participant with audio off**, where decoding into a sink that discards
///   is cheaper than growing an `Option<Box<dyn Playback>>` at every call site.
///
/// `queued_frames` is always zero because nothing is ever pending: the write is
/// instantaneous. A caller that paces itself off this number would spin, so the
/// audio thread paces itself off a clock — which is the right thing to do
/// anyway, because a device's buffer depth is not a clock either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NullDevice {
    sample_rate: u32,
    channels: u16,
}

impl NullDevice {
    /// The rate and width a mixer should be built for. `None` is
    /// [`NullDevice::default`]: 48 kHz stereo, which is what every Opus stream
    /// in this product decodes to and what a speaker has.
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        debug_assert!(sample_rate > 0, "a device with no sample rate is a bug");
        debug_assert!(
            channels == 1 || channels == 2,
            "a device with {channels} channels is not a speaker"
        );
        Self {
            sample_rate,
            channels,
        }
    }
}

impl Default for NullDevice {
    fn default() -> Self {
        Self::new(48_000, 2)
    }
}

impl Playback for NullDevice {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn write(&mut self, _samples: &[f32]) {}

    fn queued_frames(&self) -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_null_device_reports_the_format_it_was_built_with() {
        let d = NullDevice::new(44_100, 1);
        assert_eq!(d.sample_rate(), 44_100);
        assert_eq!(d.channels(), 1);
        // And the default is the format every Opus stream decodes to.
        let d = NullDevice::default();
        assert_eq!((d.sample_rate(), d.channels()), (48_000, 2));
    }

    #[test]
    fn the_null_device_accepts_any_buffer_and_holds_nothing() {
        let mut d = NullDevice::default();
        d.write(&[]);
        d.write(&[0.0; 960 * 2]);
        // Nothing is pending because nothing is stored: the mixer must not read
        // this as "keep ahead by four buffers".
        assert_eq!(d.queued_frames(), 0);
    }

    #[test]
    fn the_null_device_is_usable_where_the_trait_is_all_that_is_known() {
        // The point of the type: it satisfies the trait, so the audio thread can
        // hold a `Box<dyn Playback>` on a machine with no card without a `cfg`
        // at the call site.
        let mut sink: Box<dyn Playback> = Box::new(NullDevice::default());
        sink.write(&[0.5; 32]);
        assert_eq!(sink.sample_rate(), 48_000);
    }
}
