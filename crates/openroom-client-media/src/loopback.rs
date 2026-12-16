//! System-audio loopback: the "share system audio" capture half that is not
//! Windows-specific.
//!
//! Sharing system audio means the caller hears what this machine is *playing*,
//! not what its microphone hears. That is a second capture source — the OS's
//! speaker output — mixed back into the mic frame before the frame is encoded,
//! so a screen share can carry a video's sound as well as the presenter's voice.
//! The device end (WASAPI, behind [`crate::loopback_win`]) lives in platform
//! code; this module is everything around it that can be reasoned about and
//! tested on any host:
//!
//! - A bounded **lock-free SPSC ring** ([`LoopbackRing`]): the capture thread
//!   is a real-time callback that must never block and never allocate, and the
//!   send thread drains it at 48 kHz mono. Two threads, one writer and one
//!   reader, a power-of-two buffer, and relaxed slots with release/acquire
//!   head/tail — no mutex, no allocation on either side. When the reader falls
//!   behind, [`LoopbackProducer::push`] overwrites the **oldest** unread
//!   samples: stale audio is worthless, and a bounded ring keeps a stalled
//!   consumer from turning into seconds of delay.
//! - A **post-mic mixer** ([`LoopbackMix`]): the loopback is summed into the
//!   frame in place, after the microphone has been captured, so a muted mic
//!   silences the voice without muting the shared audio. The mix gain ramps in
//!   and out over [`FADE_SAMPLES`], because a hard start or stop in the middle
//!   of a waveform is a click.
//! - A **soft limiter** ([`soft_limit`]): two hot sources summed can exceed full
//!   scale, and a hard clamp sprays broadband harmonics. The limiter is exactly
//!   transparent below [`SOFT_KNEE`] and bends asymptotically above it, so the
//!   result is always in `[-1.0, 1.0]` without a corner.
//! - A **channel downmix** ([`downmix_to_mono`]): whatever the capture device
//!   delivers is averaged to the mono 48 kHz the rest of the send path speaks.
//!
//! The platform seam is one function, [`spawn_capture`], provided by the
//! Windows backend when the feature is on and stubbed to an error everywhere
//! else, which is what makes [`Loopback::start`] a plain `Err` — not a panic —
//! on a host that cannot capture system audio.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::thread::JoinHandle;

/// Ring capacity in mono 48 kHz samples (~341 ms); a power of two.
pub const RING_CAPACITY: usize = 16_384;

/// Samples over which the loopback gain ramps in and out (10 ms at 48 kHz).
pub const FADE_SAMPLES: usize = 480;

/// Below this magnitude [`soft_limit`] is exactly transparent.
pub const SOFT_KNEE: f32 = 0.8;

/// The largest `f32` below 1.0, so no limited sample can ever reach the rail.
const BELOW_ONE: f32 = f32::from_bits(0x3F7F_FFFF);

/// Whether this build and OS can capture system audio: Windows with the
/// `audio-device` feature, or x86_64 Linux with the `audio-pipewire` feature —
/// the configurations that link a backend.
pub const SUPPORTED: bool = cfg!(any(
    all(windows, feature = "audio-device"),
    all(
        target_os = "linux",
        target_arch = "x86_64",
        feature = "audio-pipewire"
    ),
));

/// A transparent-below-the-knee soft limiter: identity for `|x| <= SOFT_KNEE`,
/// a smooth curve asymptoting to 1.0 above it, so the result is always in
/// `[-1.0, 1.0]` and never hard-clips. `NaN` maps to `0.0`; an infinite
/// magnitude is treated as a little below full scale. Non-finite input therefore
/// never produces a non-finite output.
pub fn soft_limit(x: f32) -> f32 {
    if x.is_nan() {
        return 0.0;
    }
    let a = x.abs();
    if a <= SOFT_KNEE {
        return x;
    }
    // A rational shoulder rather than a hard clamp: `1 - 1/(1+over)` rises from
    // 0 with unit slope at the knee and approaches 1.0 as `over` grows, so the
    // curve is C1-continuous at the knee and has no corner to spray harmonics.
    // Writing it this way (rather than `over/(1+over)`) also keeps an infinite
    // input finite: `1.0 / (1.0 + inf) == 0.0`, where `inf / inf` would be NaN.
    let over = (a - SOFT_KNEE) / (1.0 - SOFT_KNEE);
    let shaped = SOFT_KNEE + (1.0 - SOFT_KNEE) * (1.0 - 1.0 / (1.0 + over));
    shaped.min(BELOW_ONE).copysign(x)
}

/// Average `interleaved` (`channels` interleaved) down to mono, appending one
/// mono sample per frame to `out`. `channels == 0` is a no-op. A trailing
/// partial frame (a slice that is not a whole number of frames) is ignored.
pub fn downmix_to_mono(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    if channels == 0 {
        return;
    }
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().sum();
        out.push(sum / channels as f32);
    }
}

/// The device's negotiated sample type, reduced to what the mono-48 kHz ring
/// can be fed.
///
/// It lives here, not in the Windows backend, because the choice is pure
/// arithmetic over format tags: keeping it in the ungated module lets the gate
/// host — which has no WASAPI — unit-test it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleKind {
    /// 32-bit IEEE float, as `WAVE_FORMAT_IEEE_FLOAT` or the EXTENSIBLE subtype.
    F32,
    /// Signed 16-bit linear PCM.
    I16,
}

/// The `WAVE_FORMAT_*` tags and the `KSDATAFORMAT_SUBTYPE_*` GUIDs (as `u128`)
/// that [`classify`] compares against.
///
/// They are written here rather than imported from `windows` so the classifier
/// is pure and needs no Windows feature: `windows` 0.62 keeps
/// `WAVE_FORMAT_PCM` under `Win32_Media_Audio` but puts
/// `WAVE_FORMAT_IEEE_FLOAT`/`WAVE_FORMAT_EXTENSIBLE` under
/// `Win32_Media_Multimedia`/`Win32_Media_KernelStreaming` and the subtype
/// GUIDs under `Win32_Media_Multimedia`, features this crate does not enable.
const WAVE_FORMAT_PCM: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
pub(crate) const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: u128 = 0x0000_0003_0000_0010_8000_00aa_0038_9b71;
const KSDATAFORMAT_SUBTYPE_PCM: u128 = 0x0000_0001_0000_0010_8000_00aa_0038_9b71;

/// Map a `WAVEFORMATEX` tag (and, for EXTENSIBLE, its SubFormat GUID as a
/// `u128`) to a [`SampleKind`], or `None` for a format the capture path cannot
/// convert.
///
/// `WAVE_FORMAT_PCM`, `WAVE_FORMAT_IEEE_FLOAT` and `WAVE_FORMAT_EXTENSIBLE`
/// are the only tags WASAPI mixes in shared mode; the bits-per-sample check
/// keeps a 24-bit or 32-bit PCM stream from being misread as something it is
/// not.
pub fn classify(tag: u16, bits: u16, subformat: Option<u128>) -> Option<SampleKind> {
    match tag {
        WAVE_FORMAT_IEEE_FLOAT if bits == 32 => Some(SampleKind::F32),
        WAVE_FORMAT_PCM if bits == 16 => Some(SampleKind::I16),
        WAVE_FORMAT_EXTENSIBLE => match subformat {
            Some(g) if g == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 => Some(SampleKind::F32),
            Some(g) if g == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 => Some(SampleKind::I16),
            _ => None,
        },
        _ => None,
    }
}

/// One signed 16-bit PCM sample as `f32` in `[-1.0, 1.0)`.
pub fn pcm16_to_f32(sample: i16) -> f32 {
    sample as f32 / 32768.0
}

/// The backing store both ends of the ring share.
struct Shared {
    /// One slot per sample, storing `f32::to_bits`. Power-of-two length.
    data: Vec<AtomicU32>,
    /// `data.len() - 1`: the index mask that turns a monotonic index into a slot.
    mask: usize,
    /// The producer's write index. Monotonic (wrapping) `usize`; the consumer
    /// observes it with `Acquire`.
    head: AtomicUsize,
    /// The consumer's read index. Monotonic (wrapping) `usize`; the producer
    /// never reads it, so an overwrite ring needs no full check.
    tail: AtomicUsize,
}

impl Shared {
    /// The ring is at most this many samples behind: the buffer length.
    fn capacity(&self) -> usize {
        self.data.len()
    }
}

/// The shared SPSC buffer. Built once, then split.
pub struct LoopbackRing {
    shared: Arc<Shared>,
}

impl LoopbackRing {
    /// Round `capacity` up to a power of two and build the ring. A request of
    /// zero becomes one slot; any other request is rounded up, so the mask
    /// `len - 1` is always valid.
    pub fn new(capacity: usize) -> Self {
        let len = capacity.max(1).next_power_of_two();
        let data = (0..len).map(|_| AtomicU32::new(0)).collect();
        Self {
            shared: Arc::new(Shared {
                data,
                mask: len - 1,
                head: AtomicUsize::new(0),
                tail: AtomicUsize::new(0),
            }),
        }
    }

    /// Split into the one producer and the one consumer. The two ends share the
    /// buffer through an `Arc`; dropping both frees it.
    pub fn split(self) -> (LoopbackProducer, LoopbackConsumer) {
        (
            LoopbackProducer {
                shared: Arc::clone(&self.shared),
            },
            LoopbackConsumer {
                shared: self.shared,
            },
        )
    }
}

/// The capture thread's end. `push` overwrites the oldest unread samples when
/// the ring is full (drop-oldest) and never blocks; it returns how many samples
/// were written.
pub struct LoopbackProducer {
    shared: Arc<Shared>,
}

impl LoopbackProducer {
    /// Append `samples` to the ring, overwriting the oldest unread samples if
    /// the ring cannot hold them all. Never blocks and never allocates; returns
    /// the number of samples written (always `samples.len()`).
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let mask = self.shared.mask;
        for &sample in samples {
            let head = self.shared.head.load(Ordering::Relaxed);
            self.shared.data[head & mask].store(sample.to_bits(), Ordering::Relaxed);
            // Release: the slot store above must be visible to a consumer that
            // observes this index.
            self.shared
                .head
                .store(head.wrapping_add(1), Ordering::Release);
        }
        samples.len()
    }
}

/// The send thread's end.
pub struct LoopbackConsumer {
    shared: Arc<Shared>,
}

impl LoopbackConsumer {
    /// The oldest unread sample, or `None` if the ring is empty.
    pub fn pop(&mut self) -> Option<f32> {
        let cap = self.shared.capacity();
        let head = self.shared.head.load(Ordering::Acquire);
        let mut tail = self.shared.tail.load(Ordering::Relaxed);
        // The producer may have lapped us and overwritten samples we never read;
        // clamp forward to the oldest sample still intact.
        if head.wrapping_sub(tail) > cap {
            tail = head.wrapping_sub(cap);
        }
        if head == tail {
            return None;
        }
        let bits = self.shared.data[tail & self.shared.mask].load(Ordering::Relaxed);
        self.shared
            .tail
            .store(tail.wrapping_add(1), Ordering::Release);
        Some(f32::from_bits(bits))
    }

    /// How many samples are readable right now, clamped to the capacity.
    pub fn available(&self) -> usize {
        let cap = self.shared.capacity();
        let head = self.shared.head.load(Ordering::Acquire);
        let tail = self.shared.tail.load(Ordering::Relaxed);
        let queued = head.wrapping_sub(tail);
        if queued > cap { cap } else { queued }
    }

    /// Discard every buffered sample: the consumer jumps to the producer's
    /// current position.
    pub fn clear(&mut self) {
        let head = self.shared.head.load(Ordering::Acquire);
        self.shared.tail.store(head, Ordering::Release);
    }
}

/// The send path's handle to one running capture.
pub struct LoopbackMix {
    /// The drain end of the capture ring.
    ring: LoopbackConsumer,
    /// The current mix gain, in `0.0..=1.0`, ramped by [`LoopbackMix::mix_into`].
    gain: f32,
}

impl LoopbackMix {
    /// A mix starting at zero gain, so the loopback fades in on the first frame
    /// the caller allows rather than starting mid-waveform.
    pub fn new(ring: LoopbackConsumer) -> Self {
        Self { ring, gain: 0.0 }
    }

    /// Mix `frame.len()` loopback samples into `frame` in place, ramping the mix
    /// gain toward 1.0 when `allowed` and toward 0.0 when not (over
    /// [`FADE_SAMPLES`], in steps of `1/FADE_SAMPLES`). Returns whether it
    /// contributed: true while `allowed`, or while a fade-out is still above
    /// zero. When it contributes it soft-limits the whole frame
    /// (`frame[i] = soft_limit(frame[i] + loopback)`); when it does not
    /// contribute it drains any remaining ring samples and leaves `frame`
    /// untouched, so no trailing audio leaks after a stop.
    pub fn mix_into(&mut self, frame: &mut [f32], allowed: bool) -> bool {
        // It contributes while sharing is allowed, and keeps contributing
        // through a fade-out until the gain has actually reached silence.
        if !allowed && self.gain <= 0.0 {
            // Drained and silent: throw away whatever the capture left behind so
            // a later start does not begin with stale audio.
            self.ring.clear();
            return false;
        }
        let step = 1.0 / FADE_SAMPLES as f32;
        let target = if allowed { 1.0 } else { 0.0 };
        for sample in frame.iter_mut() {
            if self.gain < target {
                self.gain = (self.gain + step).min(target);
            } else if self.gain > target {
                self.gain = (self.gain - step).max(target);
            }
            let loopback = self.ring.pop().unwrap_or(0.0) * self.gain;
            *sample = soft_limit(*sample + loopback);
        }
        true
    }

    /// The current mix gain in `0.0..=1.0`.
    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// Drop every buffered sample.
    pub fn clear(&mut self) {
        self.ring.clear();
    }
}

/// A running capture thread and the flag that stops it.
struct Running {
    /// Set to `true` to ask the capture thread to exit.
    stop: Arc<AtomicBool>,
    /// The capture thread. Joined on [`Loopback::stop`].
    worker: JoinHandle<()>,
}

/// Owns the WASAPI capture thread for a system-audio share.
#[derive(Default)]
pub struct Loopback {
    running: Option<Running>,
}

impl Loopback {
    /// A stopped loopback with no capture thread.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether this build + OS can capture system audio.
    pub fn supported() -> bool {
        SUPPORTED
    }

    /// Whether a capture thread is currently running.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Whether the capture thread is still alive. A backend that could not open
    /// the device exits its thread on its own; the handle is still held, so this
    /// is the honest "is it capturing" question `is_running` alone cannot
    /// answer.
    pub fn is_alive(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| !running.worker.is_finished())
    }

    /// Start a capture; the returned consumer goes into the send path. Errors if
    /// a capture is already running, or if this platform has no backend.
    pub fn start(&mut self) -> Result<LoopbackMix, String> {
        if self.running.is_some() {
            return Err("system audio capture is already running".to_string());
        }
        let (producer, consumer) = LoopbackRing::new(RING_CAPACITY).split();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = spawn_capture(producer, Arc::clone(&stop))?;
        self.running = Some(Running { stop, worker });
        Ok(LoopbackMix::new(consumer))
    }

    /// Stop the capture and join its thread. Safe to call when nothing is
    /// running: it is then a no-op.
    pub fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            // Release: the capture thread observes this with an acquire and
            // exits promptly — its pump polls the flag every 10 ms and its
            // device-activation wait is sliced the same way — so the join
            // below is short.
            running.stop.store(true, Ordering::Release);
            let _ = running.worker.join();
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start the platform capture thread, which reads the system output into
/// `producer` until `stop` is set. Provided by the Windows backend when the
/// feature is on.
#[cfg(all(windows, feature = "audio-device"))]
pub(crate) use crate::loopback_win::spawn_capture;

/// The Linux PipeWire system-audio backend, when built on x86_64 Linux with the
/// `audio-pipewire` feature.
#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "audio-pipewire"
))]
pub(crate) use crate::loopback_pipewire::spawn_capture;

/// The fallback on every host with no system-audio backend: there is nothing to
/// capture with, so starting is a plain error rather than a panic.
#[cfg(not(any(
    all(windows, feature = "audio-device"),
    all(
        target_os = "linux",
        target_arch = "x86_64",
        feature = "audio-pipewire"
    )
)))]
pub(crate) fn spawn_capture(
    _producer: LoopbackProducer,
    _stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, String> {
    Err("system audio sharing is not available on this platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_limit_is_identity_at_the_knee() {
        assert_eq!(soft_limit(0.0), 0.0);
        assert_eq!(soft_limit(SOFT_KNEE), SOFT_KNEE);
        assert_eq!(soft_limit(-SOFT_KNEE), -SOFT_KNEE);
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.5), -0.5);
    }

    #[test]
    fn soft_limit_bends_without_railing() {
        for x in [1.0f32, 2.0, 10.0, 1.0e30] {
            let y = soft_limit(x);
            assert!(y > SOFT_KNEE && y < 1.0, "{x} -> {y}");
            let n = soft_limit(-x);
            assert!(n < -SOFT_KNEE && n > -1.0, "{} -> {n}", -x);
        }
    }

    #[test]
    fn soft_limit_handles_non_finite_input() {
        assert_eq!(soft_limit(f32::NAN), 0.0);
        let inf = soft_limit(f32::INFINITY);
        assert!(inf > 0.0 && inf < 1.0, "{inf}");
        let neg_inf = soft_limit(f32::NEG_INFINITY);
        assert!(neg_inf < 0.0 && neg_inf > -1.0, "{neg_inf}");
    }

    #[test]
    fn soft_limit_is_monotonic() {
        let mut prev = soft_limit(-2.0);
        for i in 0..=4000 {
            let x = -2.0 + i as f32 * 0.001;
            let y = soft_limit(x);
            assert!(y >= prev, "{x}: {y} < {prev}");
            prev = y;
        }
    }

    #[test]
    fn ring_round_trips_in_order() {
        let (mut producer, mut consumer) = LoopbackRing::new(256).split();
        let samples: Vec<f32> = (0..100).map(|i| i as f32).collect();
        assert_eq!(producer.push(&samples), 100);
        assert_eq!(consumer.available(), 100);
        for expected in samples {
            assert_eq!(consumer.pop(), Some(expected));
        }
        assert_eq!(consumer.pop(), None);
        assert_eq!(consumer.available(), 0);
    }

    #[test]
    fn ring_overrun_drops_the_oldest() {
        let (mut producer, mut consumer) = LoopbackRing::new(8).split();
        let samples: Vec<f32> = (0..20).map(|i| i as f32).collect();
        assert_eq!(producer.push(&samples), 20);
        assert_eq!(consumer.available(), 8);
        for expected in (12..20).map(|i| i as f32) {
            assert_eq!(consumer.pop(), Some(expected));
        }
        assert_eq!(consumer.pop(), None);
    }

    #[test]
    fn ring_clear_empties() {
        let (mut producer, mut consumer) = LoopbackRing::new(16).split();
        producer.push(&[1.0, 2.0, 3.0]);
        assert_eq!(consumer.available(), 3);
        consumer.clear();
        assert_eq!(consumer.available(), 0);
        assert_eq!(consumer.pop(), None);
    }

    #[test]
    fn downmix_averages_channels() {
        let mut stereo = Vec::new();
        downmix_to_mono(&[1.0, 0.0, 0.0, 1.0], 2, &mut stereo);
        assert_eq!(stereo, vec![0.5, 0.5]);

        let mut six = Vec::new();
        downmix_to_mono(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 6, &mut six);
        assert_eq!(six, vec![3.5]);

        let mut none = Vec::new();
        downmix_to_mono(&[1.0, 2.0], 0, &mut none);
        assert!(none.is_empty());
        downmix_to_mono(&[], 2, &mut none);
        assert!(none.is_empty());
        // A trailing partial frame is ignored, not averaged as if it were whole.
        downmix_to_mono(&[1.0, 1.0, 9.0], 2, &mut none);
        assert_eq!(none, vec![1.0]);
    }

    #[test]
    fn classify_accepts_the_common_mix_formats() {
        assert_eq!(
            classify(WAVE_FORMAT_IEEE_FLOAT, 32, None),
            Some(SampleKind::F32)
        );
        assert_eq!(classify(WAVE_FORMAT_PCM, 16, None), Some(SampleKind::I16));
        assert_eq!(
            classify(
                WAVE_FORMAT_EXTENSIBLE,
                32,
                Some(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT)
            ),
            Some(SampleKind::F32)
        );
        assert_eq!(
            classify(WAVE_FORMAT_EXTENSIBLE, 16, Some(KSDATAFORMAT_SUBTYPE_PCM)),
            Some(SampleKind::I16)
        );
    }

    #[test]
    fn classify_rejects_unknown_or_mismatched_formats() {
        // A tag known but paired with the wrong sample width.
        assert_eq!(classify(WAVE_FORMAT_PCM, 32, None), None);
        assert_eq!(classify(WAVE_FORMAT_IEEE_FLOAT, 16, None), None);
        // EXTENSIBLE without its SubFormat, or with an unsupported width.
        assert_eq!(classify(WAVE_FORMAT_EXTENSIBLE, 32, None), None);
        assert_eq!(
            classify(WAVE_FORMAT_EXTENSIBLE, 24, Some(KSDATAFORMAT_SUBTYPE_PCM)),
            None
        );
        // A tag this path does not know at all.
        assert_eq!(classify(0x0006, 16, None), None);
    }

    #[test]
    fn pcm16_scales_to_full_scale() {
        assert_eq!(pcm16_to_f32(0), 0.0);
        assert!((pcm16_to_f32(32767) - 0.999_969_7).abs() < 1e-6);
        assert_eq!(pcm16_to_f32(-32768), -1.0);
    }

    #[test]
    fn mix_fades_in_over_fade_samples() {
        let (mut producer, consumer) = LoopbackRing::new(RING_CAPACITY).split();
        producer.push(&vec![0.5f32; FADE_SAMPLES]);
        let mut mix = LoopbackMix::new(consumer);
        let mut frame = vec![0.0f32; FADE_SAMPLES];
        assert!(mix.mix_into(&mut frame, true));
        assert!(
            frame[0].abs() < 0.05,
            "first sample {} not near zero",
            frame[0]
        );
        for w in frame.windows(2) {
            assert!(w[1] >= w[0], "not monotonic: {} then {}", w[0], w[1]);
        }
        let last = *frame.last().unwrap();
        assert!((last - soft_limit(0.5)).abs() < 1e-3, "last {last}");
        assert!((last - 0.5).abs() < 1e-3);
    }

    #[test]
    fn mix_is_independent_of_a_muted_mic() {
        let step = 1.0 / FADE_SAMPLES as f32;

        // A silent mic frame must still carry the loopback: the mic mute does
        // not mute the shared audio.
        let (mut producer, consumer) = LoopbackRing::new(RING_CAPACITY).split();
        producer.push(&vec![0.4f32; FADE_SAMPLES]);
        let mut mix = LoopbackMix::new(consumer);
        let mut frame = vec![0.0f32; FADE_SAMPLES];
        mix.mix_into(&mut frame, true);
        let mut gain = 0.0f32;
        for (i, sample) in frame.iter().enumerate() {
            gain = (gain + step).min(1.0);
            let expected = soft_limit(0.4 * gain);
            assert!(
                (sample - expected).abs() < 1e-6,
                "sample {i}: {sample} != {expected}"
            );
            assert!(
                *sample > 0.0,
                "sample {i} silent: the mic mute muted the loopback"
            );
        }

        // Mic and loopback together sum, then go through the limiter, so the
        // result stays in range.
        let (mut producer, consumer) = LoopbackRing::new(RING_CAPACITY).split();
        producer.push(&vec![0.3f32; FADE_SAMPLES]);
        let mut mix = LoopbackMix::new(consumer);
        let mut frame = vec![0.3f32; FADE_SAMPLES];
        mix.mix_into(&mut frame, true);
        let mut gain = 0.0f32;
        for (i, sample) in frame.iter().enumerate() {
            gain = (gain + step).min(1.0);
            let expected = soft_limit(0.3 * gain + 0.3);
            assert!(
                (sample - expected).abs() < 1e-6,
                "sample {i}: {sample} != {expected}"
            );
            assert!(*sample >= -1.0 && *sample <= 1.0);
        }
    }

    #[test]
    fn mix_fades_out_and_drains() {
        let (mut producer, consumer) = LoopbackRing::new(RING_CAPACITY).split();
        producer.push(&vec![0.5f32; RING_CAPACITY]);
        let mut mix = LoopbackMix::new(consumer);
        let mut frame = vec![0.0f32; FADE_SAMPLES];
        // Fade fully in while keeping the ring fed, so there is real audio left
        // to drain when the stop arrives.
        for _ in 0..4 {
            producer.push(&vec![0.5f32; FADE_SAMPLES]);
            assert!(mix.mix_into(&mut frame, true));
        }
        assert!(
            mix.gain() >= 1.0 - 1e-3,
            "gain did not reach unity: {}",
            mix.gain()
        );
        assert!(mix.ring.available() > 0, "nothing left to drain");

        // Stop: drive frames until mix_into reports it no longer contributes.
        let mut last = vec![0.0f32; FADE_SAMPLES];
        let mut contributed = true;
        let mut frames = 0;
        while contributed {
            for sample in last.iter_mut() {
                *sample = 0.0;
            }
            contributed = mix.mix_into(&mut last, false);
            frames += 1;
            assert!(frames <= 8, "fade-out did not terminate");
        }
        assert_eq!(mix.gain(), 0.0);
        assert!(
            last.iter().all(|s| *s == 0.0),
            "the final frame was touched"
        );
        assert_eq!(mix.ring.available(), 0);
    }

    #[test]
    fn supported_matches_the_platform() {
        let expected = cfg!(any(
            all(windows, feature = "audio-device"),
            all(
                target_os = "linux",
                target_arch = "x86_64",
                feature = "audio-pipewire"
            ),
        ));
        assert_eq!(Loopback::supported(), expected);
        assert_eq!(SUPPORTED, expected);
    }

    // Only where no backend is linked: on Windows+`audio-device` the WASAPI
    // capture is the backend, and on x86_64 Linux+`audio-pipewire` the PipeWire
    // one is, so neither may assert that `start` fails.
    #[cfg(not(any(
        all(windows, feature = "audio-device"),
        all(
            target_os = "linux",
            target_arch = "x86_64",
            feature = "audio-pipewire"
        )
    )))]
    #[test]
    fn start_is_unavailable_without_a_backend() {
        let mut loopback = Loopback::new();
        assert!(!loopback.is_running());
        assert!(loopback.start().is_err());
        // A failed start leaves nothing running, and stop is still a safe no-op.
        assert!(!loopback.is_running());
        loopback.stop();
    }
}
