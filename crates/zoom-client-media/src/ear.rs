//! The hardware-free half of a speakerphone ear check.
//!
//! An ear check ends in two artifacts: a 16-bit PCM WAV a human plays, and the
//! level of the window each sound came from. Neither needs a device, so both
//! live here and the gate tests them on any machine. The half that does need a
//! device — open the default speaker and microphone, run the product's send
//! path, and drive a guided A/B — is `examples/aec_ear_check.rs`, gated on the
//! `audio-device` feature and run by the operator.
//!
//! This module is the writer side of [`crate::synthetic_send::WavReplay`]'s
//! reader: PCM 16-bit, mono. A unit test parses these bytes back through that
//! reader, so a WAV written here is one the product itself can replay.

use std::io;
use std::path::Path;

/// The send path's rate, and therefore the rate of an ear-check WAV.
pub const EAR_RATE: u32 = 48_000;

/// The fraction of a round that is the echo-only window.
///
/// 47 % of a 15 s round is 7.05 s of "stay silent, measure the speaker's echo";
/// the remaining 53 % is double-talk, where the operator speaks over the same
/// speaker. The split is the same in both rounds, so the two windows compare.
pub const SILENT_FRACTION: f64 = 0.47;

/// One round's timeline, in samples, split into its two measurement windows.
///
/// It is a *plan*: the example drives the cue on the wall clock (a device can
/// stall, and the operator follows a clock, not a buffer), then records the
/// sample index at which it actually said "speak". The plan is what the round
/// aims at and what the analysis falls back to; the measured index is what the
/// report uses when the two disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundTimeline {
    total: usize,
    silent: usize,
}

impl RoundTimeline {
    /// The plan for a round of `seconds` at `rate`. A non-finite or negative
    /// duration is an empty round rather than a panic: the caller validates its
    /// arguments, and a diagnostic must not abort on a typo.
    pub fn new(seconds: f64, rate: u32) -> Self {
        if !seconds.is_finite() || seconds <= 0.0 || rate == 0 {
            return Self {
                total: 0,
                silent: 0,
            };
        }
        let total = (seconds * f64::from(rate)).round() as usize;
        let silent = ((seconds * SILENT_FRACTION) * f64::from(rate)).round() as usize;
        Self {
            total,
            silent: silent.min(total),
        }
    }

    /// The round's whole length in samples.
    pub fn total(&self) -> usize {
        self.total
    }

    /// The echo-only window's length in samples: it starts at sample 0.
    pub fn silent(&self) -> usize {
        self.silent
    }

    /// The double-talk window's length in samples.
    pub fn talk(&self) -> usize {
        self.total - self.silent
    }

    /// The first sample of the double-talk window.
    pub fn talk_start(&self) -> usize {
        self.silent
    }
}

/// One `f32` sample in the WAV's `i16` range: `[-1.0, 1.0]` scaled by 32767,
/// rounded, clipped rather than wrapped, and a non-finite sample is silence.
///
/// Clipping matters: a cast wraps a loud sample to the opposite rail, which is a
/// click; a full-scale edge is not.
pub fn sample_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    let scaled = (f64::from(sample) * 32_767.0).round();
    scaled.clamp(-32_768.0, 32_767.0) as i16
}

/// `samples` (`[-1.0, 1.0]`) as a complete RIFF/WAVE file: PCM 16-bit, mono, at
/// `rate`.
///
/// The header is the canonical 44-byte one — `fmt ` before `data`, no extension
/// chunks — because that is what every player, including Windows Media Player,
/// opens without a converter.
pub fn wav_bytes_16bit(rate: u32, samples: &[f32]) -> Vec<u8> {
    const BITS: u16 = 16;
    const CHANNELS: u16 = 1;
    let block_align = CHANNELS * BITS / 8;
    // The RIFF `data` size is a `u32`, and the RIFF chunk size is `36 + data`;
    // a round is minutes, not gigabytes, but a caller feeding a stream must not
    // produce a header that lies about its length, so the tail past the field's
    // reach is not written. The cap leaves the 36-byte header room and stays
    // even, so `36 + data_len` cannot overflow the field and no sample is
    // half-written.
    let data_len = (samples.len() * 2).min((u32::MAX as usize - 36) & !1) as u32;
    let frames = (data_len / 2) as usize;

    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&BITS.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in &samples[..frames] {
        out.extend_from_slice(&sample_to_i16(s).to_le_bytes());
    }
    out
}

/// [`wav_bytes_16bit`], written to `path`. The directory must exist.
pub fn write_wav_16bit(path: &Path, rate: u32, samples: &[f32]) -> io::Result<()> {
    std::fs::write(path, wav_bytes_16bit(rate, samples))
}

/// A window's RMS level in dBFS: `20 · log10(rms)`, so full scale is `0.0` and
/// a silent window is [`f64::NEG_INFINITY`] (printed as `-inf`).
///
/// An empty window is silence, not an error: the caller prints a `-inf` level
/// and a report says the window carried nothing.
pub fn rms_dbfs(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return f64::NEG_INFINITY;
    }
    let sum: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    if sum.is_nan() || sum <= 0.0 {
        return f64::NEG_INFINITY;
    }
    20.0 * (sum / samples.len() as f64).sqrt().log10()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::AudioCapture;
    use crate::synthetic_send::WavReplay;

    /// The header names exactly the format the player and this crate's reader
    /// expect: PCM, mono, the requested rate, 16-bit, and a `data` size that
    /// matches the samples.
    #[test]
    fn the_header_is_pcm_16_bit_mono_at_the_requested_rate() {
        let samples = vec![0.0f32; 960];
        let bytes = wav_bytes_16bit(EAR_RATE, &samples);
        assert_eq!(bytes.len(), 44 + 2 * samples.len());
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(bytes[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            EAR_RATE
        );
        assert_eq!(
            u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
            96_000
        );
        assert_eq!(u16::from_le_bytes(bytes[32..34].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 16);
        assert_eq!(
            u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
            2 * samples.len() as u32
        );
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            36 + 2 * samples.len() as u32
        );
    }

    /// The writer and the crate's own WAV reader agree: what an ear check writes
    /// is what the product can replay.
    #[test]
    fn a_written_wav_parses_back_through_the_crate_reader() {
        let samples: Vec<f32> = (0..1_000).map(|i| 0.5 * (i as f32 * 0.01).sin()).collect();
        let bytes = wav_bytes_16bit(EAR_RATE, &samples);
        let mut wav = WavReplay::from_bytes(&bytes).expect("the writer's output parses");
        assert_eq!(wav.sample_rate(), EAR_RATE);
        assert_eq!(wav.channels(), 1);
        assert_eq!(wav.frames_left(), Some(samples.len()));

        let mut back = vec![0.0f32; samples.len()];
        assert_eq!(wav.read(&mut back), samples.len());
        // The writer scales by 32767 and the reader divides by 32768, so a
        // round trip keeps the sample to within one quantum plus that ratio.
        for (i, (want, got)) in samples.iter().zip(&back).enumerate() {
            assert!(
                (want - got).abs() <= 2.0 / 32_767.0,
                "sample {i}: wrote {want}, read back {got}"
            );
        }
    }

    /// Out-of-range and non-finite samples clip or fall silent; they never wrap
    /// to the opposite rail.
    #[test]
    fn out_of_range_samples_clip_instead_of_wrapping() {
        assert_eq!(sample_to_i16(0.0), 0);
        assert_eq!(sample_to_i16(1.0), 32_767);
        assert_eq!(sample_to_i16(1.5), 32_767);
        assert_eq!(sample_to_i16(-1.5), -32_768);
        assert_eq!(sample_to_i16(f32::NAN), 0);
        assert_eq!(sample_to_i16(f32::INFINITY), 0);
        assert_eq!(sample_to_i16(f32::NEG_INFINITY), 0);
    }

    /// The 47/53 split covers every sample exactly once, and a 15 s round is the
    /// 7 s of silence and 8 s of speech the cue prints.
    #[test]
    fn the_round_split_covers_the_round_without_overlap() {
        let plan = RoundTimeline::new(15.0, EAR_RATE);
        assert_eq!(plan.total(), 15 * EAR_RATE as usize);
        assert_eq!(plan.silent() + plan.talk(), plan.total());
        assert_eq!(plan.talk_start(), plan.silent());
        // 7.05 s, printed as 7.0 s: the cue is on the wall clock, not a sample.
        assert_eq!(plan.silent(), 338_400);
        assert_eq!(plan.talk(), 381_600);

        let empty = RoundTimeline::new(-1.0, EAR_RATE);
        assert_eq!((empty.total(), empty.silent(), empty.talk()), (0, 0, 0));
    }

    /// The level measure a report quotes: full scale is 0 dBFS, half-amplitude
    /// is −9.03 dBFS, and a silent or empty window is −inf, not a small number
    /// dressed up as a level.
    #[test]
    fn rms_dbfs_reads_full_scale_half_scale_and_silence() {
        assert!((rms_dbfs(&[1.0f32; 100])).abs() < 1e-9);
        let sine: Vec<f32> = (0..48_000).map(|i| 0.5 * (i as f32 * 0.1).sin()).collect();
        assert!((rms_dbfs(&sine) - (-9.03)).abs() < 0.01);
        assert_eq!(rms_dbfs(&[0.0f32; 100]), f64::NEG_INFINITY);
        assert_eq!(rms_dbfs(&[]), f64::NEG_INFINITY);
        assert_eq!(format!("{:.1}", rms_dbfs(&[0.0f32; 4])), "-inf");
    }
}
