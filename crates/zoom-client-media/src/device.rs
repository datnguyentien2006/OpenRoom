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
//! # The ring, and why the callback does not allocate
//!
//! A device callback runs on the audio thread and must return quickly. It pulls
//! from (or pushes to) a `VecDeque` behind a `Mutex`; the mutex is held for the
//! length of one buffer copy, and the producer/consumer are the two ends of one
//! queue. A production audio path would use a lock-free ring (a mutex can
//! priority-invert against the device thread), and that is recorded here as the
//! known trade rather than hidden: for the mixing this client does, the copy is
//! microseconds and the contention is one thread.
//!
//! The counters the measurement needs live on the shared value too: an
//! **underrun** is one callback that wanted more frames than the ring held (the
//! device played silence early), and a stream **error** is what cpal reports
//! when the backend itself x-runs.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

use crate::playback::{AudioCapture, Playback};

/// Something went wrong opening or driving a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceError(pub String);

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "audio device: {}", self.0)
    }
}

impl std::error::Error for DeviceError {}

/// State shared with a device callback.
struct Shared {
    /// Interleaved `f32`, device format.
    ring: Mutex<VecDeque<f32>>,
    /// Device callbacks that starved (wanted frames the ring did not hold).
    underruns: AtomicU64,
    /// Errors the backend reported (ALSA x-runs and the like).
    errors: AtomicU64,
    /// The most recent input block's RMS, as `f32` bits.
    level_bits: AtomicU32,
}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ring: Mutex::new(VecDeque::new()),
            underruns: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            level_bits: AtomicU32::new(0.0f32.to_bits()),
        })
    }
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
        let shared = Shared::new();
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
}

impl Playback for CpalPlayback {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn write(&mut self, samples: &[f32]) {
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.extend(samples.iter().copied());
        }
    }

    fn queued_frames(&self) -> u32 {
        match self.shared.ring.lock() {
            Ok(ring) => (ring.len() / self.channels as usize) as u32,
            Err(_) => 0,
        }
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
        let shared = Shared::new();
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
        let Ok(mut ring) = self.shared.ring.lock() else {
            return 0;
        };
        let n = ring.len().min(out.len());
        for slot in out.iter_mut().take(n) {
            *slot = ring.pop_front().unwrap_or(0.0);
        }
        n
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.shared.level_bits.load(Ordering::Relaxed))
    }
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
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], _| {
                let mut ring = s.ring.lock().expect("output ring");
                if ring.len() < data.len() {
                    s.underruns.fetch_add(1, Ordering::Relaxed);
                }
                for dst in data.iter_mut() {
                    *dst = T::from_sample(ring.pop_front().unwrap_or(0.0));
                }
            },
            move |e| {
                errs.errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("output stream error: {e}");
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
    device
        .build_input_stream(
            *config,
            move |data: &[T], _| {
                let mut sum = 0.0f64;
                if let Ok(mut ring) = s.ring.lock() {
                    for &sample in data {
                        let v = f32::from_sample(sample);
                        sum += f64::from(v) * f64::from(v);
                        ring.push_back(v);
                    }
                }
                // RMS of this block, so a meter reads the device's level even
                // before anything drains the ring.
                let n = data.len().max(1);
                let rms = (sum / n as f64).sqrt() as f32;
                s.level_bits.store(rms.to_bits(), Ordering::Relaxed);
            },
            move |e| {
                errs.errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("input stream error: {e}");
            },
            None,
        )
        .map_err(|e| DeviceError(format!("build input stream: {e}")))
}
