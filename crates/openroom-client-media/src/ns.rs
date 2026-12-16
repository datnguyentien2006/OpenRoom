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
            input: [0.0; DenoiseState::FRAME_SIZE],
            output: [0.0; DenoiseState::FRAME_SIZE],
            primed: false,
        }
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

            // The model's first output frame contains fade-in artifacts (its docs
            // say to discard it), so the first block keeps its input; every later
            // block is the denoised output.
            if self.primed {
                for (i, s) in chunk.iter_mut().enumerate() {
                    *s = (self.output[i] / 32768.0).clamp(-1.0, 1.0);
                }
            }
            self.primed = true;
        }
    }

    fn reset(&mut self) {
        // A fresh `DenoiseState` is the only way to clear the recurrent model's
        // history; re-creating it is cheaper than threading a reset through it.
        self.state = DenoiseState::new();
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
            assert!(
                gap_db <= -15.0,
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
}
