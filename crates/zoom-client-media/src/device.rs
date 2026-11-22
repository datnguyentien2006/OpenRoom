//! Real audio devices behind the playback and capture seams (M2 item 2).
//!
//! This module is the cpal backend: the same traits the rest of the crate
//! already talks to ([`crate::playback::Playback`] and
//! [`crate::playback::AudioCapture`]), implemented with the machine's actual
//! sound system. It is compiled only with the `audio-device` feature, because
//! on Linux cpal needs `libasound2-dev` and `pkg-config` at build time and the
//! headless machines this project measures on do not have them.
//!
//! On this operator's WSL box there is no ALSA sound *card*; audio reaches the
//! Windows host through WSLg's PulseAudio server, and the `pulse` ALSA plugin
//! (`libasound2-plugins`) bridges cpal's ALSA host to it. That bridge is a
//! user-level `~/.asoundrc`, not a system change — see `docs/system-changes.md`.
//!
//! # The ring: bounded, lock-free, single producer and single consumer
//!
//! A device callback runs on the audio thread and must return quickly. The
//! media thread is the only producer and the callback the only consumer, which
//! is exactly the shape a single-producer/single-consumer ring is for: two
//! atomics for ownership, no lock to priority-invert against the device thread,
//! and no allocation in either direction.
//!
//! The ring is **bounded** and drops its oldest samples rather than growing. An
//! unbounded ring fed by a network loop is the M2 defect: the loop wrote a
//! block per datagram, the callback consumed one per period, and the difference
//! accumulated into minutes of delay. The producer is now paced
//! ([`crate::pacing::AudioPacer`]) and the ring is the backstop, with the drop
//! counted so a full ring is a measurement rather than a silence.
//!
//! The counters the measurement needs live on the shared value: an
//! **underrun** is one callback that wanted more frames than the ring held (the
//! device played silence early), a **stream error** is what cpal reports when
//! the backend itself x-runs, and **dropped** frames are the ones the producer
//! could not fit.
//!
//! # The start-up I/O errors on WSLg
//!
//! `tone` mode used to print about 38 `snd_pcm_avail_delay` I/O errors in the
//! first second and none afterwards. That is the pulse ALSA plugin's start-up
//! transient: the stream is started by cpal and the plugin polls the sink
//! before PulseAudio has moved it to RUNNING, so the first few polls return
//! `EIO` and ALSA's recover path re-arms the stream. It is not a mixer or ring
//! fault — `mix` mode, whose first write is delayed by generating twenty
//! streams, shows none — and it is handled here as what it is: counted, logged
//! once per [`ERROR_LOG_EVERY`], never fatal. `docs/audio-listening-checklist.md`
//! §2 records the reproduction.

use std::cell::UnsafeCell;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

use crate::playback::{AudioCapture, Playback};

/// The ring's depth in device blocks. Four blocks is the pacer's cap (80 ms at
/// 20 ms); eight is twice that, so the policy stops production before the ring
/// has to discard.
const RING_BLOCKS: usize = 8;

/// The fade applied when the device starts, or after a callback starved. A step
/// from silence to a non-zero sample is the click at the start of playback.
const FADE_FRAMES: usize = 240; // 5 ms at 48 kHz

/// How often a backend error may be logged. The first one is always logged; the
/// rest are counted and summarised at this interval.
const ERROR_LOG_EVERY: Duration = Duration::from_secs(10);

/// Something went wrong opening or driving a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceError(pub String);

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "audio device: {}", self.0)
    }
}

impl std::error::Error for DeviceError {}

/// One producer, one consumer, no lock.
///
/// `head` is where the producer writes next, `tail` where the consumer reads
/// next; both are free-running counters, masked into `buf`. The producer
/// publishes with a release store on `head`, the consumer consumes with a
/// release store on `tail`, and each side reads the other with acquire — the
/// standard SPSC argument. The buffer is `UnsafeCell` because the two sides
/// write and read disjoint slots by construction; it is never aliased.
struct Ring {
    buf: Box<[UnsafeCell<f32>]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

// SAFETY: the ring is single-producer/single-consumer. The producer writes only
// slots from `head` forward that the consumer has not published as read; the
// consumer reads only slots before `head` that the producer has published. The
// two never touch the same slot concurrently.
unsafe impl Sync for Ring {}

impl Ring {
    fn with_capacity(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(2);
        Self {
            buf: (0..cap).map(|_| UnsafeCell::new(0.0)).collect(),
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn len(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        head.wrapping_sub(tail).min(self.mask + 1)
    }

    /// Append `data`, discarding the oldest samples if it does not fit.
    ///
    /// Discarding the oldest rather than refusing the newest is deliberate: the
    /// device is playing from the front, so the newest samples are the ones
    /// closest to live. A full ring therefore shortens the delay instead of
    /// extending the silence.
    fn push(&self, data: &[f32]) {
        let cap = self.mask + 1;
        let head = self.head.load(Ordering::Relaxed);
        let mut tail = self.tail.load(Ordering::Acquire);
        let mut used = head.wrapping_sub(tail).min(cap);
        let drop = data.len().saturating_sub(cap - used);
        if drop > 0 {
            // The consumer may advance `tail` concurrently; a CAS loop keeps the
            // discard exact without a lock.
            let mut remaining = drop;
            while remaining > 0 {
                let current = tail;
                let visible = head.wrapping_sub(current).min(cap);
                let step = remaining.min(visible);
                if step == 0 {
                    break;
                }
                match self.tail.compare_exchange_weak(
                    current,
                    current.wrapping_add(step),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        self.dropped.fetch_add(step as u64, Ordering::Relaxed);
                        tail = current.wrapping_add(step);
                        remaining -= step;
                    }
                    Err(now) => tail = now,
                }
            }
            used = head.wrapping_sub(tail).min(cap);
        }
        let write = data.len().min(cap - used);
        for (i, &sample) in data[..write].iter().enumerate() {
            // SAFETY: `head..head+write` is past every published sample and
            // within the capacity we just proved free.
            unsafe {
                *self.buf[head.wrapping_add(i) & self.mask].get() = sample;
            }
        }
        self.head.store(head.wrapping_add(write), Ordering::Release);
        if write < data.len() {
            self.dropped
                .fetch_add((data.len() - write) as u64, Ordering::Relaxed);
        }
    }

    /// Copy up to `out.len()` samples out, zero-filling the rest. Returns how
    /// many were real.
    fn pop_into(&self, out: &mut [f32]) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Relaxed);
        let available = head.wrapping_sub(tail).min(self.mask + 1);
        let n = available.min(out.len());
        for (i, slot) in out.iter_mut().take(n).enumerate() {
            // SAFETY: every slot before `head` was written before the release
            // store that published it, and the consumer owns it until `tail`
            // moves past it.
            *slot = unsafe { *self.buf[tail.wrapping_add(i) & self.mask].get() };
        }
        if n < out.len() {
            out[n..].fill(0.0);
        }
        // Only the consumer moves `tail` normally, but the producer also moves
        // it forward when it discards a stale block. If that happened while we
        // were copying, `tail` is already ahead and must not be moved back:
        // leave it, and the block we just read is simply a stale one.
        let _ = self.tail.compare_exchange(
            tail,
            tail.wrapping_add(n),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        n
    }
}

/// State shared with a device callback.
struct Shared {
    /// Interleaved `f32`, device format, bounded (see [`Ring`]).
    ring: Ring,
    /// Device callbacks that starved (wanted frames the ring did not hold).
    underruns: AtomicU64,
    /// Errors the backend reported (ALSA x-runs and the like).
    errors: AtomicU64,
    /// The most recent input block's RMS, as `f32` bits.
    level_bits: AtomicU32,
    /// When this device was opened, for the error log's rate limit.
    birth: Instant,
    /// Milliseconds since `birth` at the last logged error, `u64::MAX` for none.
    last_error_log_ms: AtomicU64,
    /// Log every ring underrun with its timestamp. Measurement only
    /// (`ZR_DEVICE_TRACE=1`), for aligning underruns with a scheduling probe.
    trace: bool,
}

impl Shared {
    fn new(ring_samples: usize) -> Arc<Self> {
        // Read once, at open: the audio callback must not call `getenv`.
        let trace = std::env::var("ZR_DEVICE_TRACE").is_ok_and(|v| v == "1");
        Arc::new(Self {
            ring: Ring::with_capacity(ring_samples),
            underruns: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            level_bits: AtomicU32::new(0.0f32.to_bits()),
            birth: Instant::now(),
            last_error_log_ms: AtomicU64::new(u64::MAX),
            trace,
        })
    }

    /// Count one backend error, and log it at most once per [`ERROR_LOG_EVERY`].
    fn note_error(&self, message: &str) {
        let count = self.errors.fetch_add(1, Ordering::Relaxed) + 1;
        let now = self.birth.elapsed().as_millis() as u64;
        let last = self.last_error_log_ms.load(Ordering::Relaxed);
        let due = match last {
            u64::MAX => true,
            last if now.saturating_sub(last) >= ERROR_LOG_EVERY.as_millis() as u64 => true,
            _ => false,
        };
        if due
            && self
                .last_error_log_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            eprintln!("audio device error #{count} (non-fatal): {message}");
        }
    }
}

/// The ring size a device needs: [`RING_BLOCKS`] periods at its own format,
/// rounded up to a power of two by [`Ring::with_capacity`].
fn ring_samples(rate: u32, channels: u16) -> usize {
    let period = (rate / 50) as usize; // 20 ms
    period * usize::from(channels) * RING_BLOCKS
}

/// A live output device, implementing [`Playback`].
pub struct CpalPlayback {
    /// Kept alive for the life of the value: dropping the stream stops audio.
    _stream: cpal::Stream,
    rate: u32,
    channels: u16,
    shared: Arc<Shared>,
}

impl CpalPlayback {
    /// Open the default output device at its own default configuration.
    ///
    /// The device's rate and width are the mixer's target format: opening at
    /// the device's native config is what avoids a second resample downstream.
    pub fn open() -> Result<Self, DeviceError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| DeviceError("no default output device".into()))?;
        let supported = device
            .default_output_config()
            .map_err(|e| DeviceError(format!("default output config: {e}")))?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.config();
        let shared = Shared::new(ring_samples(config.sample_rate, config.channels));
        let stream = build_output(&device, &config, format, shared.clone())?;
        stream
            .play()
            .map_err(|e| DeviceError(format!("play: {e}")))?;
        Ok(Self {
            _stream: stream,
            rate: config.sample_rate,
            channels: config.channels,
            shared,
        })
    }

    /// The device name and format, for a report.
    pub fn describe() -> Result<String, DeviceError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| DeviceError("no default output device".into()))?;
        let name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "<unnamed>".into());
        let supported = device
            .default_output_config()
            .map_err(|e| DeviceError(format!("default output config: {e}")))?;
        Ok(format!(
            "{name}: {} Hz, {} ch, {:?}",
            supported.sample_rate(),
            supported.channels(),
            supported.sample_format()
        ))
    }

    /// Device callbacks that starved.
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    /// Errors the backend reported.
    pub fn errors(&self) -> u64 {
        self.shared.errors.load(Ordering::Relaxed)
    }

    /// Samples the ring discarded because the producer outran the device.
    pub fn dropped_frames(&self) -> u64 {
        let dropped = self.shared.ring.dropped.load(Ordering::Relaxed);
        dropped / u64::from(self.channels.max(1))
    }

    /// The ring's capacity in frames.
    pub fn capacity_frames(&self) -> u32 {
        ((self.shared.ring.mask + 1) / usize::from(self.channels.max(1))) as u32
    }
}

impl Playback for CpalPlayback {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn write(&mut self, samples: &[f32]) {
        self.shared.ring.push(samples);
    }

    fn queued_frames(&self) -> u32 {
        (self.shared.ring.len() / usize::from(self.channels.max(1))) as u32
    }

    fn dropped_frames(&self) -> u64 {
        self.dropped_frames()
    }

    fn underruns(&self) -> u64 {
        self.underruns()
    }

    fn errors(&self) -> u64 {
        self.errors()
    }
}

/// A live input device, implementing [`AudioCapture`].
pub struct CpalCapture {
    _stream: cpal::Stream,
    rate: u32,
    channels: u16,
    shared: Arc<Shared>,
}

impl CpalCapture {
    /// Open the default input device at its own default configuration.
    pub fn open() -> Result<Self, DeviceError> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| DeviceError("no default input device".into()))?;
        let supported = device
            .default_input_config()
            .map_err(|e| DeviceError(format!("default input config: {e}")))?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.config();
        // The capture side has no producer paced against it yet; the ring is
        // bounded so a stalled reader drops old audio instead of accumulating
        // it. AEC (M3) will be the reader that keeps up.
        let shared = Shared::new(ring_samples(config.sample_rate, config.channels));
        let stream = build_input(&device, &config, format, shared.clone())?;
        stream
            .play()
            .map_err(|e| DeviceError(format!("play: {e}")))?;
        Ok(Self {
            _stream: stream,
            rate: config.sample_rate,
            channels: config.channels,
            shared,
        })
    }

    /// The device name and format, for a report.
    pub fn describe() -> Result<String, DeviceError> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| DeviceError("no default input device".into()))?;
        let name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "<unnamed>".into());
        let supported = device
            .default_input_config()
            .map_err(|e| DeviceError(format!("default input config: {e}")))?;
        Ok(format!(
            "{name}: {} Hz, {} ch, {:?}",
            supported.sample_rate(),
            supported.channels(),
            supported.sample_format()
        ))
    }
}

impl AudioCapture for CpalCapture {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        self.shared.ring.pop_into(out)
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.shared.level_bits.load(Ordering::Relaxed))
    }
}

/// The capture side's samples, appended by the callback and drained by `read`.
///
/// It is the same bounded ring as playback's, but with the roles reversed: the
/// device is the producer and the consumer is the app's `read`. A block the app
/// did not drain in time is dropped at the oldest end and counted, so a stalled
/// reader cannot grow the microphone's latency either.
fn push_capture(shared: &Shared, samples: &[f32]) {
    shared.ring.push(samples);
}

// -- stream builders, generic over the device's sample format -----------------

fn build_output(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, DeviceError> {
    match format {
        SampleFormat::F32 => output_typed::<f32>(device, config, shared),
        SampleFormat::I16 => output_typed::<i16>(device, config, shared),
        SampleFormat::U16 => output_typed::<u16>(device, config, shared),
        SampleFormat::I32 => output_typed::<i32>(device, config, shared),
        other => Err(DeviceError(format!(
            "unsupported output sample format {other:?}"
        ))),
    }
}

fn output_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, DeviceError>
where
    T: SizedSample + FromSample<f32>,
{
    let s = Arc::clone(&shared);
    let errs = Arc::clone(&shared);
    let channels = usize::from(config.channels);
    let fade_step = 1.0 / FADE_FRAMES as f32;
    // Reused across callbacks: the audio thread must not allocate once the
    // stream is running, and cpal hands us a buffer of varying length.
    let mut scratch: Vec<f32> = Vec::new();
    let mut ramp = 0.0f32;
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], _| {
                if scratch.len() < data.len() {
                    scratch.resize(data.len(), 0.0);
                }
                let got = s.ring.pop_into(&mut scratch[..data.len()]);
                if got < data.len() {
                    // The device wanted more than was queued: it played silence
                    // early and the next real sample is a step. Start the ramp
                    // again rather than clicking.
                    let n = s.underruns.fetch_add(1, Ordering::Relaxed) + 1;
                    if s.trace {
                        let unix_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        eprintln!(
                            "audio device underrun #{n} unix_ms={unix_ms} \
since_open_ms={}",
                            s.birth.elapsed().as_millis()
                        );
                    }
                    ramp = 0.0;
                }
                for (frame, slot) in data.chunks_mut(channels).enumerate() {
                    let gain = if ramp < 1.0 {
                        let at = ramp;
                        ramp = (ramp + fade_step).min(1.0);
                        at
                    } else {
                        1.0
                    };
                    for (c, out) in slot.iter_mut().enumerate() {
                        *out = T::from_sample(scratch[frame * channels + c] * gain);
                    }
                }
            },
            move |e| {
                errs.note_error(&e.to_string());
            },
            None,
        )
        .map_err(|e| DeviceError(format!("build output stream: {e}")))
}

fn build_input(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, DeviceError> {
    match format {
        SampleFormat::F32 => input_typed::<f32>(device, config, shared),
        SampleFormat::I16 => input_typed::<i16>(device, config, shared),
        SampleFormat::U16 => input_typed::<u16>(device, config, shared),
        SampleFormat::I32 => input_typed::<i32>(device, config, shared),
        other => Err(DeviceError(format!(
            "unsupported input sample format {other:?}"
        ))),
    }
}

fn input_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, DeviceError>
where
    T: SizedSample + Sample,
    f32: FromSample<T>,
{
    let s = Arc::clone(&shared);
    let errs = Arc::clone(&shared);
    let mut block: Vec<f32> = Vec::new();
    device
        .build_input_stream(
            *config,
            move |data: &[T], _| {
                block.clear();
                block.reserve(data.len());
                let mut sum = 0.0f64;
                for &sample in data {
                    let v = f32::from_sample(sample);
                    sum += f64::from(v) * f64::from(v);
                    block.push(v);
                }
                push_capture(&s, &block);
                // RMS of this block, so a meter reads the device's level even
                // before anything drains the ring.
                let n = data.len().max(1);
                let rms = (sum / n as f64).sqrt() as f32;
                s.level_bits.store(rms.to_bits(), Ordering::Relaxed);
            },
            move |e| {
                errs.note_error(&e.to_string());
            },
            None,
        )
        .map_err(|e| DeviceError(format!("build input stream: {e}")))
}
