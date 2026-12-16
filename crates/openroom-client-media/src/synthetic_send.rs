//! The send path's synthetic sources: a camera and a microphone with no device.
//!
//! M2 proved the *receive* path against real media; M3 has to prove the *send*
//! path, and a send path is only as testable as its source. A real camera and a
//! real microphone cannot run in the gate, and a replay of a codec's own output
//! would make the encoder's test circular (the source would already be the
//! encoder's opinion). So the sources here generate the picture and the tone
//! the gate needs, from first principles:
//!
//! - [`CounterSource`] — animated video with a **visible frame counter**, so a
//!   receiver can confirm which frame it is showing and that the order held.
//!   The counter is drawn in the luma plane and is a pure function of the frame
//!   index, so the source stays deterministic (same index, same bytes).
//! - [`ToneCapture`] — a generated sine, the audio twin of the counter: a known
//!   frequency with no device and no file, so a receiver's `totalAudioEnergy`
//!   can be checked against something whose level is known.
//! - [`WavReplay`] — a WAV file replayed as if it were a microphone, for
//!   repeatable speech runs. The file is read at runtime and is **never
//!   committed** (voice stays local, `openroom-ear/` is gitignored), so the tests here
//!   build their own WAV in memory rather than shipping one.
//! - [`Paced`] — the wall clock, wrapped around any of the above. A generator
//!   can produce a second of audio instantly; a sound card cannot, and a send
//!   path that drained an unbounded generator would flood the socket with a
//!   backlog the SFU then relays long after it was due.
//!
//! All of them implement the same seams the real devices do — [`Capture`] and
//! [`AudioCapture`] — so the code above them does not know whether it is talking
//! to a camera or to a counter.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::capture::{Capture, Switchable};
use crate::frame::YuvFrame;
use crate::playback::AudioCapture;
use crate::synthetic::SyntheticSource;
use crate::{Fps, frame_interval};

// -- video: the frame counter ------------------------------------------------

/// A 3×5 bitmap for each decimal digit, as five rows of three bits (bit 2 is
/// the leftmost pixel). A five-row font is the smallest that stays readable at
/// the scale a 360p frame affords, and it is a constant table rather than a
/// crate: a font dependency for ten glyphs would be a worse trade than the
/// twenty bytes here.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111], // 0
    [0b010, 0b110, 0b010, 0b010, 0b111], // 1
    [0b111, 0b001, 0b111, 0b100, 0b111], // 2
    [0b111, 0b001, 0b111, 0b001, 0b111], // 3
    [0b101, 0b101, 0b111, 0b001, 0b001], // 4
    [0b111, 0b100, 0b111, 0b001, 0b111], // 5
    [0b111, 0b100, 0b111, 0b101, 0b111], // 6
    [0b111, 0b001, 0b010, 0b010, 0b010], // 7
    [0b111, 0b101, 0b111, 0b101, 0b111], // 8
    [0b111, 0b101, 0b111, 0b001, 0b111], // 9
];

/// The luma of a counter pixel and of the box behind it. Near-black and
/// near-white, the extremes of limited range, so the digits survive any
/// encoder: a mid-grey box would be washed out by an encoder that cares more
/// about motion than about contrast.
const COUNTER_INK: u8 = 235;
const COUNTER_BOX: u8 = 16;

/// Draw `index` in decimal at the top-left of `frame`, scaled by `scale`.
///
/// Pure: the same frame and index give the same bytes. The scale is chosen from
/// the frame's height in [`CounterSource`]; this function takes it directly so a
/// test can pin the geometry on a small frame.
pub fn draw_counter(frame: &mut YuvFrame, index: u64, scale: u32) {
    let s = scale.max(1) as usize;
    let (gw, gh, gap, margin) = (3 * s, 5 * s, s, s);
    let text = index.to_string();

    // A dark box first, so the digits read whatever the picture does underneath.
    let box_w = text.len() * gw + text.len().saturating_sub(1) * gap + 2 * margin;
    let box_h = gh + 2 * margin;
    fill_rect(frame, 0, 0, box_w, box_h, COUNTER_BOX);

    let mut pen_x = margin;
    for ch in text.bytes() {
        let digit = (ch - b'0') as usize;
        let rows = DIGITS[digit];
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..3usize {
                if bits & (1 << (2 - col)) != 0 {
                    fill_rect(frame, pen_x + col * s, margin + row * s, s, s, COUNTER_INK);
                }
            }
        }
        pen_x += gw + gap;
    }
}

/// Fill a `w * h` rectangle of the luma plane, clipped to the frame.
fn fill_rect(frame: &mut YuvFrame, x: usize, y: usize, w: usize, h: usize, value: u8) {
    let fw = frame.width as usize;
    let fh = frame.height as usize;
    let x1 = (x + w).min(fw);
    let y1 = (y + h).min(fh);
    for row in y.min(fh)..y1 {
        let start = row * fw + x.min(fw);
        let end = row * fw + x1;
        frame.y[start..end].fill(value);
    }
}

/// Animated video with a visible frame counter.
///
/// It wraps [`SyntheticSource`] for the picture (so its animation is the one the
/// grid already measures) and overlays the index, which is what a receiver
/// reads to verify frames and order. [`SyntheticSource`] is left untouched: the
/// grid's M1/M2 budget baselines were taken on its exact bytes, and a source
/// this crate measures against must not change under them.
#[derive(Clone, Debug)]
pub struct CounterSource {
    picture: SyntheticSource,
    fps: Fps,
    scale: u32,
    last: Option<u64>,
}

impl CounterSource {
    pub fn new(width: u32, height: u32, fps: Fps, seed: u32) -> Self {
        // 360p gets a scale-6 counter (a 90×42 px box); a smaller frame gets a
        // smaller one, floored at 1 so the digits never vanish.
        let scale = (height / 60).max(1);
        Self {
            picture: SyntheticSource::new(width, height, fps, seed),
            fps,
            scale,
            last: None,
        }
    }

    /// 640×360 at 30 fps — the product's high simulcast layer.
    pub fn hd(seed: u32) -> Self {
        Self::new(640, 360, 30, seed)
    }

    /// 320×180 at 30 fps — the low layer.
    pub fn qvga(seed: u32) -> Self {
        Self::new(320, 180, 30, seed)
    }

    /// The frame for a given index, counter included. Pure.
    pub fn frame_at(&self, index: u64) -> YuvFrame {
        let mut frame = self.picture.frame_at(index);
        draw_counter(&mut frame, index, self.scale);
        frame
    }
}

impl Capture for CounterSource {
    fn frame(&mut self, now: Duration) -> Option<YuvFrame> {
        if !self.picture.is_open() {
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
        self.picture.dimensions()
    }

    fn is_open(&self) -> bool {
        self.picture.is_open()
    }
}

impl Switchable for CounterSource {
    fn set_enabled(&mut self, enabled: bool) {
        self.picture.set_enabled(enabled);
        if !enabled {
            self.last = None;
        }
    }
}

// -- audio: a generated tone ------------------------------------------------

/// A sine the microphone seam can play back with no device and no file.
///
/// Its frequency and amplitude are known, so a receiver's inbound energy is
/// checked against something rather than against "more than zero". It is the
/// audio twin of [`CounterSource`]: deterministic in time, so two runs of the
/// same window are comparable.
#[derive(Clone, Debug)]
pub struct ToneCapture {
    sample_rate: u32,
    channels: u16,
    freq: f32,
    amplitude: f32,
    /// Frames generated since the start, for the phase. A counter, not a wall
    /// clock: the tone's phase is a function of how much has been produced, so
    /// a slow reader cannot stretch or compress it.
    frame: u64,
}

impl ToneCapture {
    pub fn new(sample_rate: u32, channels: u16, freq: f32, amplitude: f32) -> Self {
        assert!(sample_rate > 0, "a tone needs a sample rate");
        assert!(channels > 0, "a tone needs at least one channel");
        Self {
            sample_rate,
            channels,
            freq,
            amplitude: amplitude.clamp(0.0, 1.0),
            frame: 0,
        }
    }

    /// 440 Hz mono at 48 kHz, the product's rate and a tone a speaker renders
    /// cleanly — the default a send-path test reaches for.
    pub fn a440() -> Self {
        Self::new(48_000, 1, 440.0, 0.2)
    }

    pub fn freq(&self) -> f32 {
        self.freq
    }

    pub fn amplitude(&self) -> f32 {
        self.amplitude
    }
}

impl AudioCapture for ToneCapture {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        let channels = self.channels as usize;
        let rate = f64::from(self.sample_rate);
        let omega = 2.0 * std::f64::consts::PI * f64::from(self.freq) / rate;
        for (i, slot) in out.iter_mut().enumerate() {
            let frame = self.frame + (i / channels) as u64;
            *slot = ((omega * frame as f64).sin() as f32) * self.amplitude;
        }
        // Advance by whole frames, so the phase stays continuous when a caller
        // hands a buffer that is not a whole number of frames.
        self.frame += (out.len() / channels) as u64;
        out.len()
    }

    fn level(&self) -> f32 {
        // A sine of amplitude A has RMS A/√2; reporting the peak here would
        // overstate a steady tone by 3 dB against every other block measure.
        self.amplitude * std::f32::consts::FRAC_1_SQRT_2
    }
}

// -- audio: real-time pacing ------------------------------------------------

/// A synthetic source that yields only the audio real time has produced.
///
/// [`ToneCapture`] and [`WavReplay`] can hand over a whole second the instant
/// they are asked. A sound card cannot, and a send path that drained such a
/// source at full speed would push a backlog into the socket that the SFU then
/// relays long after it was due — audio that arrives at the receiver late and
/// all at once. This wrapper keeps the generator on the wall clock, so a paced
/// tone leaves the machine at the rate a live microphone would.
#[derive(Debug)]
pub struct Paced<C> {
    inner: C,
    /// Unread audio, in interleaved samples (channels included).
    budget: f64,
    last: Instant,
}

impl<C: AudioCapture> Paced<C> {
    pub fn new(inner: C) -> Self {
        Self {
            inner,
            budget: 0.0,
            last: Instant::now(),
        }
    }

    /// The wrapped source, for a report.
    pub fn inner(&self) -> &C {
        &self.inner
    }
}

impl<C: AudioCapture> AudioCapture for Paced<C> {
    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.budget +=
            elapsed * f64::from(self.inner.sample_rate()) * f64::from(self.inner.channels());
        let n = (self.budget as usize).min(out.len());
        if n == 0 {
            return 0;
        }
        let got = self.inner.read(&mut out[..n]);
        self.budget -= got as f64;
        got
    }

    fn level(&self) -> f32 {
        self.inner.level()
    }
}

// -- audio: a WAV replay -----------------------------------------------------

/// Why a WAV could not be read.
#[derive(Debug)]
pub enum WavError {
    /// The file is not readable.
    Io(io::Error),
    /// The bytes are not a RIFF/WAVE file, or a chunk is malformed.
    Format(String),
    /// A recognised but unsupported sample format.
    Unsupported(String),
}

impl std::fmt::Display for WavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "reading WAV: {e}"),
            Self::Format(m) => write!(f, "malformed WAV: {m}"),
            Self::Unsupported(m) => write!(f, "unsupported WAV: {m}"),
        }
    }
}

impl std::error::Error for WavError {}

impl From<io::Error> for WavError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// A WAV file replayed as if it were a microphone.
///
/// The samples are decoded to interleaved `f32` once, at open, so `read` is a
/// copy with no per-sample work — the same shape the real capture seam has.
/// Speech for these runs is **local and gitignored**; nothing here writes a
/// file, and the tests build their own WAV in memory so no voice is committed.
#[derive(Clone, Debug)]
pub struct WavReplay {
    samples: Vec<f32>,
    channels: u16,
    sample_rate: u32,
    pos: usize,
    looped: bool,
    last_level: f32,
}

impl WavReplay {
    /// Open a WAV file and decode it. Does not loop.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WavError> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes)
    }

    /// [`open`](Self::open), looping at the end — the shape a short clip needs
    /// to fill a long run.
    pub fn looped(path: impl AsRef<Path>) -> Result<Self, WavError> {
        let mut wav = Self::open(path)?;
        wav.looped = true;
        Ok(wav)
    }

    /// Parse WAV bytes. Supports PCM 16-bit, 8-bit unsigned, and 32-bit float
    /// (the three a recorder or `sox` produces); anything else is refused by
    /// name rather than silently misread.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WavError> {
        if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err(WavError::Format("not a RIFF/WAVE file".into()));
        }
        let mut fmt: Option<(u16, u16, u32, u16)> = None; // format, channels, rate, bits
        let mut data: Option<&[u8]> = None;
        let mut off = 12usize;
        while off + 8 <= bytes.len() {
            let id = &bytes[off..off + 4];
            let size = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()) as usize;
            let body_start = off + 8;
            let body_end = body_start.saturating_add(size).min(bytes.len());
            match id {
                b"fmt " => {
                    if body_end - body_start < 16 {
                        return Err(WavError::Format("short fmt chunk".into()));
                    }
                    let b = &bytes[body_start..body_end];
                    let format = u16::from_le_bytes(b[0..2].try_into().unwrap());
                    let channels = u16::from_le_bytes(b[2..4].try_into().unwrap());
                    let rate = u32::from_le_bytes(b[4..8].try_into().unwrap());
                    let bits = u16::from_le_bytes(b[14..16].try_into().unwrap());
                    fmt = Some((format, channels, rate, bits));
                }
                b"data" => data = Some(&bytes[body_start..body_end]),
                _ => {}
            }
            // Chunks are word-aligned: an odd size carries a pad byte.
            off = body_start + size + (size & 1);
        }
        let (format, channels, sample_rate, bits) =
            fmt.ok_or_else(|| WavError::Format("no fmt chunk".into()))?;
        let data = data.ok_or_else(|| WavError::Format("no data chunk".into()))?;
        if channels == 0 {
            return Err(WavError::Format("zero channels".into()));
        }
        if sample_rate == 0 {
            return Err(WavError::Format("zero sample rate".into()));
        }

        let samples = match (format, bits) {
            (1, 16) => data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| f32::from(i16::from_le_bytes(*c)) / 32_768.0)
                .collect(),
            (1, 8) => data
                .iter()
                .map(|&b| (f32::from(b) - 128.0) / 128.0)
                .collect(),
            (3, 32) => data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect(),
            (1, b) => {
                return Err(WavError::Unsupported(format!("PCM {b}-bit")));
            }
            (f_, b) => {
                return Err(WavError::Unsupported(format!("format {f_}, {b}-bit")));
            }
        };

        Ok(Self {
            samples,
            channels,
            sample_rate,
            pos: 0,
            looped: false,
            last_level: 0.0,
        })
    }

    /// Frames remaining before the clip runs out; `None` when looping.
    pub fn frames_left(&self) -> Option<usize> {
        if self.looped {
            None
        } else {
            let ch = self.channels as usize;
            Some((self.samples.len().saturating_sub(self.pos)) / ch.max(1))
        }
    }
}

impl AudioCapture for WavReplay {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        if self.samples.is_empty() {
            out.fill(0.0);
            self.last_level = 0.0;
            return 0;
        }
        let mut written = 0;
        while written < out.len() {
            let take = (self.samples.len() - self.pos).min(out.len() - written);
            out[written..written + take].copy_from_slice(&self.samples[self.pos..self.pos + take]);
            self.pos += take;
            written += take;
            if self.pos >= self.samples.len() {
                if self.looped {
                    self.pos = 0;
                } else {
                    break;
                }
            }
        }
        // A clip that ran out mid-buffer is silence for the rest, not stale
        // samples: returning the true count lets the caller pace correctly.
        out[written..].fill(0.0);

        let mut sum = 0.0f64;
        for &s in &out[..written] {
            sum += f64::from(s) * f64::from(s);
        }
        self.last_level = (sum / written.max(1) as f64).sqrt() as f32;
        written
    }

    fn level(&self) -> f32 {
        self.last_level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counter_marks_frames_differently() {
        let src = CounterSource::hd(0);
        let a = src.frame_at(0);
        let b = src.frame_at(1);
        // The counter region must differ between consecutive frames, or a
        // receiver cannot tell which frame is on screen.
        assert_ne!(a.y[..200], b.y[..200]);
        // And the same index is the same bytes: the source stays deterministic.
        assert_eq!(a, src.frame_at(0));
    }

    #[test]
    fn the_counter_is_legible_against_the_picture() {
        let mut f = YuvFrame::black(640, 360);
        // A mid-grey picture, distinct from both the box and the ink, so the
        // test can tell a drawn box from a drawn digit.
        f.y.fill(100);
        draw_counter(&mut f, 7, 6);
        // The box corner is the box colour, not the picture behind it.
        assert_eq!(f.y[0], COUNTER_BOX);
        // Somewhere in the box there is ink (the digits, which start one scale
        // below the top edge).
        let box_h = 5 * 6 + 2 * 6;
        let ink = f.y[..640 * box_h]
            .iter()
            .filter(|&&b| b == COUNTER_INK)
            .count();
        assert!(ink > 0, "no digit pixels drawn");
    }

    #[test]
    fn a_larger_index_draws_more_digits() {
        // 12 has two digits where 9 has one, so the box is wider: this pins that
        // the whole index is drawn, not a single digit.
        let mut one = YuvFrame::black(400, 200);
        let mut two = YuvFrame::black(400, 200);
        one.y.fill(100);
        two.y.fill(100);
        draw_counter(&mut one, 9, 4);
        draw_counter(&mut two, 12, 4);
        // Row 0 is all box; its width is exactly where the box ends.
        let box_w = |f: &YuvFrame| f.y[..400].iter().filter(|&&b| b != 100).count();
        assert!(box_w(&two) > box_w(&one));
    }

    #[test]
    fn counter_source_yields_one_frame_per_interval_and_no_duplicates() {
        let mut src = CounterSource::new(64, 36, 30, 1);
        assert!(src.frame(Duration::ZERO).is_some());
        assert!(src.frame(Duration::from_millis(5)).is_none());
        assert!(src.frame(Duration::from_millis(34)).is_some());
        assert_eq!(src.dimensions(), (64, 36));
    }

    #[test]
    fn a_closed_counter_source_produces_nothing() {
        let mut src = CounterSource::hd(0);
        src.set_enabled(false);
        assert!(!src.is_open());
        assert!(src.frame(Duration::from_millis(100)).is_none());
        src.set_enabled(true);
        assert!(src.frame(Duration::from_millis(200)).is_some());
    }

    #[test]
    fn a_tone_fills_the_buffer_and_reports_its_rms() {
        let mut tone = ToneCapture::a440();
        assert_eq!(tone.sample_rate(), 48_000);
        assert_eq!(tone.channels(), 1);
        let mut buf = vec![0.0f32; 480];
        let n = tone.read(&mut buf);
        assert_eq!(n, 480);
        assert!(buf.iter().any(|&s| s.abs() > 0.01), "tone is silent");
        // RMS of a 0.2-amplitude sine is 0.2/√2 ≈ 0.1414.
        let expect = 0.2 * std::f32::consts::FRAC_1_SQRT_2;
        assert!((tone.level() - expect).abs() < 1e-6, "{}", tone.level());
        // The measured RMS of one block agrees with the reported level.
        let sum: f32 = buf.iter().map(|s| s * s).sum();
        let rms = (sum / 480.0).sqrt();
        assert!((rms - expect).abs() < 0.02, "block rms {rms}");
    }

    #[test]
    fn a_tone_is_continuous_across_reads() {
        // The phase must not restart at each `read`, or the tone clicks.
        let mut whole = ToneCapture::new(48_000, 1, 440.0, 0.2);
        let mut piecewise = ToneCapture::new(48_000, 1, 440.0, 0.2);
        let mut a = vec![0.0f32; 960];
        whole.read(&mut a);
        let mut b = vec![0.0f32; 480];
        let mut c = vec![0.0f32; 480];
        piecewise.read(&mut b);
        piecewise.read(&mut c);
        assert_eq!(b, a[..480]);
        assert_eq!(c, a[480..]);
    }

    #[test]
    fn a_paced_source_yields_only_what_the_wall_clock_allows() {
        let mut paced = Paced::new(ToneCapture::a440());
        let mut buf = vec![0.0f32; 48_000];
        // A fresh pacer has banked no time, so it cannot hand over a second of
        // audio it was never asked to wait for.
        let first = paced.read(&mut buf);
        assert!(
            first < buf.len(),
            "a fresh paced source produced a whole second: {first}"
        );
        std::thread::sleep(Duration::from_millis(50));
        let n = paced.read(&mut buf);
        assert!(n > 0, "50 ms of audio was due but the pacer yielded none");
        assert!(n <= buf.len());
    }

    /// A minimal 16-bit PCM WAV, mono, from raw samples — what the tests replay
    /// instead of committing a voice recording.
    fn wav_i16(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let bits = 16u16;
        let block_align = channels * bits / 8;
        let data_len = (samples.len() * 2) as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes()); // PCM
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
        v.extend_from_slice(&block_align.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    #[test]
    fn a_wav_round_trips_through_the_parser_and_the_seam() {
        let samples: Vec<i16> = (0..8).map(|i| (i * 1000) as i16).collect();
        let bytes = wav_i16(8_000, 1, &samples);
        let mut wav = WavReplay::from_bytes(&bytes).expect("parse");
        assert_eq!(wav.sample_rate(), 8_000);
        assert_eq!(wav.channels(), 1);
        assert_eq!(wav.frames_left(), Some(8));

        let mut out = vec![0.0f32; 4];
        assert_eq!(wav.read(&mut out), 4);
        assert!((out[1] - 1000.0 / 32_768.0).abs() < 1e-6);
        assert_eq!(wav.frames_left(), Some(4));
        // A short read past the end returns only the real frames, then silence.
        let mut tail = vec![0.0f32; 8];
        let n = wav.read(&mut tail);
        assert_eq!(n, 4, "only four frames remained");
        assert_eq!(wav.frames_left(), Some(0));
        assert!(tail[4..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_looped_wav_never_runs_out() {
        let bytes = wav_i16(8_000, 1, &[100, -100, 200, -200]);
        let mut wav = WavReplay::from_bytes(&bytes).unwrap();
        wav.looped = true;
        assert_eq!(wav.frames_left(), None);
        let mut out = vec![0.0f32; 10];
        assert_eq!(wav.read(&mut out), 10);
        // Two and a half loops: the values repeat from the top.
        assert!((out[4] - out[0]).abs() < 1e-6);
    }

    #[test]
    fn a_non_wav_is_refused_by_name() {
        let err = WavReplay::from_bytes(b"not a wav at all").unwrap_err();
        assert!(matches!(err, WavError::Format(_)));
        // A WAV header with no data chunk is malformed, not silent.
        let mut bytes = wav_i16(8_000, 1, &[1, 2, 3]);
        bytes.truncate(12); // keep RIFF/WAVE, drop the chunks
        assert!(matches!(
            WavReplay::from_bytes(&bytes),
            Err(WavError::Format(_))
        ));
    }

    #[test]
    fn the_synthetic_sources_share_the_device_seams() {
        // The point of the abstractions: the code above does not know whether it
        // holds a device or a generator.
        let mut video: Box<dyn Capture> = Box::new(CounterSource::hd(0));
        assert!(video.frame(Duration::ZERO).is_some());
        let mut audio: Box<dyn AudioCapture> = Box::new(ToneCapture::a440());
        let mut buf = [0.0f32; 64];
        assert_eq!(audio.read(&mut buf), 64);
    }
}
