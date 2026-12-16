//! Noise suppression behind a trait: off, or the pure-Rust RNNoise port.
//!
//! [`Suppressor`] is the send path's last DSP stage before the encoder: after
//! [`crate::aec`] has removed the far end's echo from the frame, the suppressor
//! attenuates the stationary noise left in it, and the frame is then encoded. It
//! sits **after** the echo canceller and **before** the recorder tap and the
//! encoder in [`crate::send::SendPath::pump`], so the packet and the tap both
//! carry the suppressed signal.
//!
//! [`RnnoiseSuppressor`] wraps [`nnnoiseless::DenoiseState`], a **Rust port** of
//! Xiph's RNNoise with no C/C++ build, no `build.rs`, no `cc` and no system
//! package to find at build time. It is not unsafe-free: the crate has one
//! compiled `unsafe` block in its RNN byte handling and a feature-gated C-API
//! `unsafe` (`capi`) this workspace never enables. Nothing added here is
//! `unsafe`.
//!
//! [`NoSuppressor`] is the library default: a *suppressor*, not an `Option`, so
//! the send path has one shape on every machine and "suppression off" is a value
//! a report can name rather than a `None` a reader has to interpret. The desktop
//! app replaces it with [`RnnoiseSuppressor`] at build time unless the operator
//! sets `OPENROOM_NS=off`, so the shipped meeting is suppressed, the bare library is
//! not.

use nnnoiseless::DenoiseState;

/// What the send path holds: one suppressor, whichever it is.
pub trait Suppressor: Send {
    /// A short name for a report or a log line.
    fn name(&self) -> &'static str;

    /// Attenuate the noise in `frame`, in place. The frame is mono at the
    /// product's 48 kHz, in `[-1.0, 1.0]`.
    fn process(&mut self, frame: &mut [f32]);

    /// Discard carried state. The default is a no-op, which is right for a
    /// stateless suppressor; a stateful one (RNNoise's recurrent model) overrides
    /// it so a new call does not inherit the last one's history.
    fn reset(&mut self) {}
}

/// The library default: suppresses nothing.
///
/// It is a *suppressor* rather than an `Option<Box<dyn Suppressor>>` so the send
/// path has one shape on every machine and the "no suppression" decision is a
/// value the UI can name, not a `None` a reader has to interpret.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoSuppressor;

impl Suppressor for NoSuppressor {
    fn name(&self) -> &'static str {
        "off"
    }

    fn process(&mut self, _frame: &mut [f32]) {}
}

/// Default wet fraction for [`RnnoiseSuppressor`]: 0.8 of the model's
/// per-block gain, 0.2 of unity gain (see the blend note in `process`).
///
/// The blend is applied in the gain domain, not samplewise: the model's
/// output frame is delayed one frame (480 samples) relative to its input
/// — measured, corr 0.98 at lag 480 — so a waveform mix combs against the
/// dry signal (a 150 Hz fundamental sits half a period out per frame and
/// cancels). Deriving a broadband gain per block from the wet/dry RMS
/// ratio and applying it to the dry signal keeps the model's suppression
/// decision (gaps fall, speech passes at ~unity gain) with no comb and
/// no extra latency. At the default, a fully suppressed gap (wet gain
/// near 0) still falls by about -14 dB, and speech (wet gain near 1)
/// is untouched.
pub const RNNOISE_WET_DEFAULT: f32 = 0.8;

/// The RNNoise suppressor: the pure-Rust port of Xiph's RNNoise.
///
/// [`DenoiseState`] is a recurrent model that processes **480-sample** frames
/// (10 ms at 48 kHz) and whose output depends on every frame before it, so the
/// state is kept between calls. [`process`](Suppressor::process) chunks any input
/// length into 480-sample blocks, so the send path's 20 ms (960) and 10 ms (480)
/// framings both work. The scratch buffers are fields, so `process` never
/// allocates — the send path calls it on the media thread.
pub struct RnnoiseSuppressor {
    state: Box<DenoiseState<'static>>,
    /// Previous block's dry samples (zero-padded to a full model frame):
    /// the block the model's current output actually denoises.
    prev_dry: [f32; DenoiseState::FRAME_SIZE],
    /// Wet (denoised) fraction of the output mix, `0.0..=1.0`; see
    /// [`RNNOISE_WET_DEFAULT`]. Applied after the model's first (discarded)
    /// frame, so the priming pass-through is unaffected.
    wet: f32,
    /// Input to one `process_frame`, scaled to the i16 range the model expects.
    /// Fixed size, reused every block.
    input: [f32; DenoiseState::FRAME_SIZE],
    /// Output of one `process_frame`, in the model's i16 range.
    output: [f32; DenoiseState::FRAME_SIZE],
    /// Whether at least one 480-sample block has been processed. The model's
    /// first output frame carries fade-in artifacts, so the first block's *input*
    /// is passed through instead of its output (see `process`).
    primed: bool,
}

impl RnnoiseSuppressor {
    /// A suppressor with RNNoise's built-in model.
    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
            prev_dry: [0.0; DenoiseState::FRAME_SIZE],
            wet: RNNOISE_WET_DEFAULT,
            input: [0.0; DenoiseState::FRAME_SIZE],
            output: [0.0; DenoiseState::FRAME_SIZE],
            primed: false,
        }
    }

    /// Set the wet fraction (clamped to `0.0..=1.0`); `1.0` is the model's
    /// full output, `0.0` is a stateful pass-through that still tracks the
    /// model. The default is [`RNNOISE_WET_DEFAULT`].
    pub fn with_wet(mut self, wet: f32) -> Self {
        self.wet = wet.clamp(0.0, 1.0);
        self
    }

    /// The wet fraction currently mixed.
    pub fn wet(&self) -> f32 {
        self.wet
    }
}

impl Default for RnnoiseSuppressor {
    fn default() -> Self {
        Self::new()
    }
}

impl Suppressor for RnnoiseSuppressor {
    fn name(&self) -> &'static str {
        "rnnoise"
    }

    fn process(&mut self, frame: &mut [f32]) {
        for chunk in frame.chunks_mut(DenoiseState::FRAME_SIZE) {
            let n = chunk.len();
            // Sanitize into the model's range: a non-finite sample becomes
            // silence, and the scale is i16 PCM (`[-32768.0, 32767.0]`), not
            // `[-1.0, 1.0]` — feeding the model a `[-1, 1]` signal makes it read
            // near-silence and suppress the whole frame.
            for (i, s) in chunk.iter_mut().enumerate() {
                let v = if s.is_finite() { *s } else { 0.0 };
                *s = v.clamp(-1.0, 1.0);
                self.input[i] = (*s * 32768.0).clamp(-32768.0, 32767.0);
            }
            // A final block shorter than 480 is zero-padded; the model reads 480
            // samples and only the real length is copied back below.
            self.input[n..].fill(0.0);

            self.state.process_frame(&mut self.output, &self.input);

            // The model's output for a block emerges one block later (its
            // inherent 480-sample delay, measured corr 0.98 at lag 480), so
            // the gain pairing must cross blocks: output[k] is the denoised
            // version of the PREVIOUS block, held in prev_dry. When primed,
            // this chunk becomes prev_dry scaled by output[k]'s wet/dry RMS
            // gain over prev_dry, mixed toward unity by the wet fraction -
            // each block is scaled by its own model's gain, aligned, so a
            // speech onset after a suppressed gap keeps its level instead
            // of inheriting the gap gain. The first block passes through
            // (the model's fade-in frame is discarded, as before). The
            // emitted stream is the input delayed one block: the same
            // delay full-wet model output always carried, now made
            // explicit instead of misaligned.
            let mut dry_piece = [0.0f32; DenoiseState::FRAME_SIZE];
            dry_piece[..n].copy_from_slice(chunk);
            if self.primed {
                let wet = f64::from(self.wet);
                let mut dry_ss = 0.0f64;
                let mut wet_ss = 0.0f64;
                for i in 0..n {
                    let d = f64::from(self.prev_dry[i]);
                    let w = f64::from((self.output[i] / 32768.0).clamp(-1.0, 1.0));
                    dry_ss += d * d;
                    wet_ss += w * w;
                }
                let wet_gain = if dry_ss > 1e-12 {
                    (wet_ss / dry_ss).sqrt()
                } else {
                    1.0
                };
                let gain = ((1.0 - wet) + wet * wet_gain).clamp(0.0, 1.25) as f32;
                for (i, s) in chunk.iter_mut().enumerate() {
                    *s = (self.prev_dry[i] * gain).clamp(-1.0, 1.0);
                }
            }
            self.prev_dry = dry_piece;
            self.primed = true;
        }
    }

    fn reset(&mut self) {
        // A fresh `DenoiseState` is the only way to clear the recurrent model's
        // history; re-creating it is cheaper than threading a reset through it.
        self.state = DenoiseState::new();
        self.prev_dry.fill(0.0);
        self.primed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic xorshift PRNG, so the noise test reproduces run to run.
    struct XorShift(u64);

    impl XorShift {
        fn new(seed: u64) -> Self {
            Self(seed | 1)
        }

        /// Uniform in about `[-1, 1)`.
        fn next(&mut self) -> f32 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            (x >> 40) as f32 / (1u32 << 23) as f32 - 1.0
        }
    }

    fn rms(xs: &[f32]) -> f64 {
        if xs.is_empty() {
            return 0.0;
        }
        (xs.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>() / xs.len() as f64).sqrt()
    }

    /// A voiced signal: a ~150 Hz fundamental with harmonics under a ~4 Hz
    /// amplitude envelope, so the model has a speech-like signal to keep.
    fn voiced(t: f64) -> f64 {
        let env = 0.5 + 0.5 * (std::f64::consts::TAU * 3.0 * t).sin();
        let mut v = (std::f64::consts::TAU * 150.0 * t).sin();
        v += 0.5 * (std::f64::consts::TAU * 300.0 * t).sin();
        v += 0.3 * (std::f64::consts::TAU * 450.0 * t).sin();
        0.1 * env * v
    }

    /// Four seconds of the shape the suppressor exists for: speech for the first
    /// 600 ms of each second, and room noise alone for the last 400 ms. The gaps
    /// are what a listener hears as hiss between phrases, so they are the thing a
    /// suppressor must lower; the speech is what it must leave alone.
    fn speech_and_noise(seed: u64) -> Vec<f32> {
        let mut rng = XorShift::new(seed);
        (0..4 * 48_000)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                let phase = t - t.floor();
                let noise = 0.02 * rng.next();
                if phase < 0.6 {
                    (voiced(t) as f32) + noise
                } else {
                    noise
                }
            })
            .collect()
    }

    #[test]
    fn rnnoise_suppresses_the_noise_between_speech_and_keeps_the_speech() {
        // The property the operator's hiss needs, and the guard against a missing
        // `* 32768`: a `[-1, 1]` signal reads as near-silence to the model and is
        // suppressed away, so a voiced input that comes back far below its level
        // means the scale is wrong. The first second is skipped: the model needs
        // speech before it can tell noise from it.
        let rate = 48_000usize;
        let mut signal = speech_and_noise(0x5DEE_CE66_D1CE_4E5B);
        let input = signal.clone();

        let mut ns = RnnoiseSuppressor::new();
        for chunk in signal.chunks_mut(960) {
            ns.process(chunk);
        }

        for sec in 1..4 {
            let a = sec * rate;
            let speech = a..a + rate * 6 / 10;
            let gap = a + rate * 6 / 10..a + rate;
            let speech_db =
                20.0 * (rms(&signal[speech.clone()]) / rms(&input[speech]).max(1e-12)).log10();
            let gap_db = 20.0 * (rms(&signal[gap.clone()]) / rms(&input[gap]).max(1e-12)).log10();
            // With the default 0.8 gain-domain blend the unity fraction (0.2) floors
            // the gap attenuation near -14 dB even if the model gain were
            // silent, so the bar is -8 dB (was -15 dB at full wet): still a
            // clear suppression of the between-phrase hiss, now bounded by
            // the blend rather than by the model alone.
            assert!(
                gap_db <= -8.0,
                "second {sec}: the noise gap fell only {gap_db:.1} dB"
            );
            assert!(
                speech_db.abs() <= 3.0,
                "second {sec}: the speech moved {speech_db:+.1} dB"
            );
        }
    }

    #[test]
    fn the_first_block_passes_through_and_later_blocks_are_denoised() {
        // The model's first output frame carries fade-in artifacts, so the first
        // 480-sample block must come back as its input; a later block must differ
        // (it is the model's output, not a pass-through).
        let mut ns = RnnoiseSuppressor::new();
        let mut frame: Vec<f32> = (0..1440)
            .map(|i| ((i as f64 * 0.05).sin() * 0.3) as f32)
            .collect();
        let before = frame.clone();
        ns.process(&mut frame);
        assert_eq!(&frame[..480], &before[..480], "the first block was altered");
        assert_ne!(
            &frame[480..960],
            &before[480..960],
            "the second block was a pass-through too"
        );
    }

    #[test]
    fn the_output_is_finite_and_in_range() {
        let mut ns = RnnoiseSuppressor::new();
        // A non-finite sample, an out-of-range sample, and a short (non-480)
        // frame: none may escape as NaN, infinity, or a magnitude above 1.
        let mut frame = vec![0.1f32; 700];
        frame[0] = f32::NAN;
        frame[1] = f32::INFINITY;
        frame[2] = 5.0;
        frame[3] = -5.0;
        ns.process(&mut frame);
        assert_eq!(frame.len(), 700);
        assert!(frame.iter().all(|s| s.is_finite()), "non-finite in output");
        assert!(
            frame.iter().all(|s| (-1.0..=1.0).contains(s)),
            "a sample left the [-1, 1] range"
        );
    }

    #[test]
    fn the_names_and_defaults_are_stable() {
        assert_eq!(NoSuppressor.name(), "off");
        assert_eq!(RnnoiseSuppressor::new().name(), "rnnoise");
        assert_eq!(RnnoiseSuppressor::default().name(), "rnnoise");
    }

    #[test]
    fn the_default_wet_fraction_is_point_eight_and_clamped() {
        assert_eq!(RNNOISE_WET_DEFAULT, 0.8);
        assert_eq!(RnnoiseSuppressor::new().wet(), 0.8);
        assert_eq!(RnnoiseSuppressor::new().with_wet(1.0).wet(), 1.0);
        assert_eq!(RnnoiseSuppressor::new().with_wet(2.0).wet(), 1.0);
        assert_eq!(RnnoiseSuppressor::new().with_wet(-1.0).wet(), 0.0);
    }

    fn run(suppressor: &mut RnnoiseSuppressor, signal: &[f32]) -> Vec<f32> {
        let mut out = signal.to_vec();
        for chunk in out.chunks_mut(960) {
            suppressor.process(chunk);
        }
        out
    }

    #[test]
    fn the_blend_attenuates_gaps_vs_dry_but_less_than_full_wet() {
        // Speech-and-noise fixture: in the between-phrase gaps the blended
        // output must sit well below the dry input (the model's gain is
        // applied), above the full-wet output (the unity-gain fraction is
        // really mixed in), and the full-wet run must suppress below both.
        let rate = 48_000usize;
        let input = speech_and_noise(0x5DEE_CE66_D1CE_4E5B);
        let blended = run(&mut RnnoiseSuppressor::new(), &input);
        let full = run(&mut RnnoiseSuppressor::new().with_wet(1.0), &input);
        let mut gap_in = Vec::new();
        let mut gap_blend = Vec::new();
        let mut gap_full = Vec::new();
        for sec in 1..4 {
            let a = sec * rate + rate * 6 / 10;
            gap_in.extend_from_slice(&input[a..a + rate * 4 / 10]);
            gap_blend.extend_from_slice(&blended[a..a + rate * 4 / 10]);
            gap_full.extend_from_slice(&full[a..a + rate * 4 / 10]);
        }
        let in_rms = rms(&gap_in);
        let blend_ratio = rms(&gap_blend) / in_rms;
        let full_ratio = rms(&gap_full) / in_rms;
        assert!(
            blend_ratio < 0.6,
            "blended gap ratio {blend_ratio:.3} is not attenuated vs dry"
        );
        assert!(
            blend_ratio > full_ratio + 0.05,
            "blended gap ratio {blend_ratio:.3} reached the full-wet floor {full_ratio:.3}; the unity mix is missing"
        );
        assert!(
            full_ratio < 0.4,
            "full-wet gap ratio {full_ratio:.3} did not suppress as the model promises"
        );
    }

    #[test]
    fn the_blend_preserves_speech_level() {
        // Speech-plus-noise: the blended speech level stays within 3 dB of
        // the dry level (the model's gain on voiced material is near unity,
        // and the blend only pulls it closer), while the full-wet run is
        // allowed its wider swing.
        let rate = 48_000usize;
        let input = speech_and_noise(0x5DEE_CE66_D1CE_4E5B);
        let blended = run(&mut RnnoiseSuppressor::new(), &input);
        let mut speech_in: Vec<f32> = Vec::new();
        let mut speech_blend: Vec<f32> = Vec::new();
        for sec in 1..4 {
            let a = sec * rate;
            let seg = a..a + rate * 6 / 10;
            speech_in.extend_from_slice(&input[seg.clone()]);
            speech_blend.extend_from_slice(&blended[seg]);
        }
        let level_db = 20.0 * (rms(&speech_blend) / rms(&speech_in).max(1e-12)).log10();
        assert!(
            level_db.abs() <= 3.0,
            "blended speech level moved {level_db:+.1} dB from dry"
        );
    }

    #[test]
    fn the_blend_keeps_the_first_speech_block_after_a_gap_at_level() {
        // The gain pairing crosses blocks (output[k] denoises dry[k-1]):
        // the first post-gap speech block must be scaled by its OWN model
        // gain (near unity for voiced material), not by the preceding
        // gap's suppressed gain. The emitted stream is delayed one block,
        // so the aligned pair is output[48480..48960] vs input[48000..].
        let input = speech_and_noise(0x5DEE_CE66_D1CE_4E5B);
        let blended = run(&mut RnnoiseSuppressor::new(), &input);
        let out_rms = rms(&blended[48_480..48_960]);
        let in_rms = rms(&input[48_000..48_480]);
        let db = 20.0 * (out_rms / in_rms.max(1e-12)).log10();
        assert!(
            db > -6.0,
            "first post-gap speech block moved {db:+.1} dB (onset chop)"
        );
    }
}
