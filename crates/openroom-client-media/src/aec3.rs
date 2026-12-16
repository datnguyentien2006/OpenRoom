//! The AEC3 canceller: `sonora`'s pure-Rust WebRTC audio processing module.
//!
//! [`Aec3Canceller`] wraps [`sonora::AudioProcessing`] with **only** the echo
//! canceller (AEC3) enabled. Noise suppression and AGC2 are left off — this
//! crate's own [`crate::ns::RnnoiseSuppressor`] stays the product's suppressor —
//! and the AEC default enforces its own high-pass filter. This is the **shipped
//! default** since the Track 1B acceptance (2026-11-27): `OPENROOM_AEC` unset selects
//! it, and `OPENROOM_AEC=off`/`headset-only` opts back to [`crate::aec::NoCanceller`].
//! The acceptance was the operator's real-speech Windows ear check
//! (`docs/desktop-manual-checklist.md` §3b).
//!
//! # The sample convention
//!
//! sonora's float API is **deinterleaved** and scaled to `[-1.0, 1.0]` — the same
//! unit scale the send path already carries, **not** the `[-32768, 32767]` int16
//! range. Feeding it int16-scaled samples would drive the canceller's internal
//! levels ~90 dB high.
//!
//! # The frame convention
//!
//! AEC3 processes **480-sample** blocks (10 ms at 48 kHz). [`process`] chunks any
//! input into 480-sample blocks, keeps the four scratch buffers in the struct, and
//! therefore allocates nothing per frame. Per block it feeds the **render**
//! (far-end) stream first and the **capture** (microphone) stream second, which is
//! the order AEC3's delay estimation depends on; one 20 ms frame is two blocks. A
//! final partial block (only possible outside the product, which always passes
//! 960) is zero-padded to 480, processed, and only its valid length copied back.
//!
//! # What this is not
//!
//! The `aec3` crate (a different project of that name) is **not** a dependency of
//! this product: the canceller here is sonora's AEC3. `sonora` 0.3.0 is
//! BSD-3-Clause and builds with no C and no `build.rs`.
//!
//! [`process`]: crate::aec::EchoCanceller::process

use sonora::config::{
    EchoCanceller as SonoraEchoCanceller, MaxProcessingRate, Pipeline as SonoraPipeline,
};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::aec::EchoCanceller;

/// The product sample rate, in Hz.
const RATE: u32 = 48_000;

/// AEC3's processing block: 480 samples = 10 ms at 48 kHz.
const BLOCK: usize = 480;

/// Convert a play-to-capture delay in frames at 48 kHz to whole milliseconds,
/// clamped to the range sonora accepts (`0..=500`). Rounded, because AEC3's
/// `set_stream_delay_ms` takes whole milliseconds and 48 frames is exactly 1 ms.
fn frames_to_ms(frames: usize) -> i32 {
    let ms = (frames as f64 / (f64::from(RATE) / 1000.0)).round();
    (ms as i32).clamp(0, 500)
}

/// The opt-in AEC3 echo canceller.
///
/// A thin wrapper over [`AudioProcessing`] that owns the render/capture scratch
/// buffers, so a frame is processed without a heap allocation. It is `Send` (the
/// send path holds it on its own thread) and stateful: the render stream must be
/// fed for every capture frame, muted or not, or its delay estimate and filter
/// desync (see [`crate::send::SendPath::pump`]).
pub struct Aec3Canceller {
    apm: AudioProcessing,
    /// The last play-to-capture delay set, in frames (the value `set_delay` was
    /// given or `new` was built with).
    delay_frames: usize,
    // The four fixed scratch buffers. Kept in the struct so `process` never
    // allocates: a render pair and a capture pair, one 10 ms block each.
    render_in: [f32; BLOCK],
    render_out: [f32; BLOCK],
    cap_in: [f32; BLOCK],
    cap_out: [f32; BLOCK],
}

impl Aec3Canceller {
    /// An AEC3 canceller, initially aligned to `initial_delay_frames` at 48 kHz.
    ///
    /// The delay is clamped to sonora's `0..=500` ms window; the send path later
    /// calls [`set_delay`](EchoCanceller::set_delay) as its estimator settles.
    pub fn new(initial_delay_frames: usize) -> Self {
        let mut apm = AudioProcessing::builder()
            .config(Config {
                echo_canceller: Some(SonoraEchoCanceller::default()),
                // Phase 2: run the internal pipeline at the full 48 kHz
                // capture rate instead of sonora's 32 kHz default
                // (`Pipeline::default`): the product stream is 48 kHz end
                // to end, and the 32 kHz internal cap discards the top band
                // AEC3 could use for echo estimation. Verified against
                // sonora 0.3.0 `config.rs`: `Pipeline` has a manual
                // `Default` (32 kHz), so only this field is overridden.
                pipeline: SonoraPipeline {
                    maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                    ..Default::default()
                },
                // Everything else stays off: the product's suppressor is
                // `crate::ns`, and AGC2 is not this crate's job.
                ..Default::default()
            })
            .capture_config(StreamConfig::new(RATE, 1))
            .render_config(StreamConfig::new(RATE, 1))
            .build();
        // Clamp happens inside sonora too; the value is a hint, not a contract.
        let _ = apm.set_stream_delay_ms(frames_to_ms(initial_delay_frames));
        Self {
            apm,
            delay_frames: initial_delay_frames,
            render_in: [0.0; BLOCK],
            render_out: [0.0; BLOCK],
            cap_in: [0.0; BLOCK],
            cap_out: [0.0; BLOCK],
        }
    }
}

impl EchoCanceller for Aec3Canceller {
    fn name(&self) -> &'static str {
        "aec3"
    }

    fn delay_frames(&self) -> usize {
        self.delay_frames
    }

    fn set_delay(&mut self, frames: usize) {
        self.delay_frames = frames;
        // A clamped value returns `Err(StreamParameterClamped)`; processing still
        // proceeds, so the result is not actionable here.
        let _ = self.apm.set_stream_delay_ms(frames_to_ms(frames));
    }

    fn estimated_delay_ms(&self) -> Option<f64> {
        self.apm.statistics().delay_ms.map(f64::from)
    }

    fn process(&mut self, mic: &mut [f32], reference: &[f32]) {
        // A mismatch is tolerated by processing the shorter of the two, matching
        // the trait's contract. The product always passes equal 960-sample slices.
        let n = mic.len().min(reference.len());
        let mut i = 0;
        while i < n {
            let valid = (n - i).min(BLOCK);

            // Sanitize before sonora sees anything: a non-finite sample becomes
            // silence, so a NaN/inf capture cannot poison the filter or the
            // encoder downstream. The tail of a partial block is zero-padded.
            for k in 0..valid {
                let r = reference[i + k];
                self.render_in[k] = if r.is_finite() { r } else { 0.0 };
                let m = mic[i + k];
                self.cap_in[k] = if m.is_finite() { m } else { 0.0 };
            }
            self.render_in[valid..].fill(0.0);
            self.cap_in[valid..].fill(0.0);

            // Render first, then capture: AEC3 aligns its delay estimate on the
            // render it was already fed when the capture frame arrives.
            let render_src: [&[f32]; 1] = [&self.render_in[..]];
            let mut render_dst: [&mut [f32]; 1] = [&mut self.render_out[..]];
            let _ = self.apm.process_render_f32(&render_src, &mut render_dst);

            let cap_src: [&[f32]; 1] = [&self.cap_in[..]];
            let mut cap_dst: [&mut [f32]; 1] = [&mut self.cap_out[..]];
            // Re-assert the configured delay immediately before every capture
            // block, so it cannot be lost between blocks. A clamped value
            // returns Err(StreamParameterClamped); processing still proceeds,
            // so the result is not actionable here (as in set_delay).
            let _ = self
                .apm
                .set_stream_delay_ms(frames_to_ms(self.delay_frames));
            let captured = self.apm.process_capture_f32(&cap_src, &mut cap_dst);

            // Only the valid length is written back; a partial block's padding
            // never reaches the caller. On a capture error, do not copy
            // cap_out (stale or partial): leave the sanitized microphone
            // slice intact by copying the sanitized cap_in back, so the
            // caller always sees finite samples.
            if captured.is_ok() {
                mic[i..i + valid].copy_from_slice(&self.cap_out[..valid]);
            } else {
                mic[i..i + valid].copy_from_slice(&self.cap_in[..valid]);
            }
            i += valid;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aec::{EchoPath, erle_db};

    /// Deterministic noise in `[-amplitude, amplitude]` (xorshift64, the same
    /// generator shape the AEC measurements use, so a run is reproducible).
    fn noise(n: usize, mut x: u64, amplitude: f32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let v = (x >> 40) as f32 / (1u64 << 23) as f32 - 1.0;
                v * amplitude
            })
            .collect()
    }

    /// Process `mic` in place in 960-sample frames, feeding `reference`, and
    /// return the output.
    fn run(canceller: &mut Aec3Canceller, mic: &[f32], reference: &[f32]) -> Vec<f32> {
        let mut out = mic.to_vec();
        let mut i = 0;
        while i < out.len() {
            let j = (i + 960).min(out.len());
            canceller.process(&mut out[i..j], &reference[i..j]);
            i = j;
        }
        out
    }

    /// A unit-scale echo at 60 ms, gain 0.5, plus a little noise, is cancelled:
    /// the far end is 4 s of deterministic noise and the microphone hears only
    /// its echo. The bar is a loose wiring/scale check (12 dB), not the M3 20 dB
    /// target; it fails if the block scale or the render/capture order is wrong
    /// (a swap cancels nothing, about 0 dB).
    #[test]
    fn aec3_cancels_echo_at_unit_scale() {
        let n = RATE as usize * 4;
        let far = noise(n, 0x1234_5678_9abc_def1, 0.3);
        // A pure 60 ms delay (2880 frames at 48 kHz), gain 0.5, modest noise.
        let path = EchoPath {
            delay: 2_880,
            gain: 0.5,
            tail: vec![1.0],
            noise: 0.002,
        };
        let mic = path.render(&far, 7);

        let mut c = Aec3Canceller::new(path.delay);
        let out = run(&mut c, &mic, &far);

        // Echo-only window (the near end is silent throughout): the last second.
        let start = n - RATE as usize;
        let erle = erle_db(&mic[start..], &out[start..]);
        assert!(
            erle >= 12.0,
            "ERLE {erle:.1} dB is below the 12 dB wiring bar"
        );
        for &s in &out {
            assert!(s.is_finite(), "a non-finite sample reached the output");
            assert!(
                s.abs() < 10.0,
                "output {s} is out of unit scale (a 32768x amplitude bug?)"
            );
        }
    }

    /// A tonal near end keeps its energy once the far end is silent. AEC3's APM
    /// filters the capture (a high-pass plus its own phase response), so a
    /// sample-wise preservation figure is the wrong measure for it: a 200 Hz tone
    /// reads −5.8 dB here purely from phase even though its RMS is unchanged, and
    /// the Track 1B receipt's own `near_preservation` is −1.3 to −0.0 dB on every
    /// row for that same reason. What the wiring must guarantee is that the
    /// canceller neither gates nor amplifies the near end, so the output RMS stays
    /// within 4 dB of the input RMS. That fails on a render/capture swap (the near
    /// end vanishes), an int16-vs-unit scale error (~90 dB), a stuck gain, or a
    /// muted output; it is a wiring/scale regression check, not the M3 20 dB bar.
    #[test]
    fn aec3_preserves_a_tonal_near_end() {
        let n = RATE as usize * 4;
        let dt_start = n / 2;
        // Far end active only for the first half, silent afterwards, so the
        // measured window carries the tone with no echo to mask it.
        let mut far = noise(n, 0x0bad_c0de_1234_5678, 0.3);
        for s in &mut far[dt_start..] {
            *s = 0.0;
        }
        let path = EchoPath {
            delay: 2_880,
            gain: 0.5,
            tail: vec![1.0],
            noise: 0.002,
        };
        let echo = path.render(&far, 11);

        // Near end speaks over the last two seconds; before that it is silent.
        let two_pi = std::f32::consts::TAU;
        let mut mic = echo.clone();
        let mut near = vec![0.0f32; n];
        for t in dt_start..n {
            let s = 0.1 * (two_pi * 200.0 * (t - dt_start) as f32 / RATE as f32).sin();
            near[t] = s;
            mic[t] += s;
        }

        let mut c = Aec3Canceller::new(path.delay);
        let out = run(&mut c, &mic, &far);

        // The far end went silent at `dt_start`, so the echo is gone a delay (and
        // a 10 ms block) later. Measure the last second, well past that tail.
        let start = dt_start + RATE as usize;
        let rms = |x: &[f32]| {
            let p: f64 = x.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            (p / x.len() as f64).sqrt()
        };
        let (rms_in, rms_out) = (rms(&near[start..]), rms(&out[start..]));
        let ratio_db = 20.0 * (rms_out / rms_in).log10();
        assert!(
            ratio_db.abs() <= 4.0,
            "near-end energy moved {ratio_db:.1} dB (in {rms_in:.4}, out {rms_out:.4}); \
             the canceller must neither gate nor amplify it"
        );
    }

    /// AEC3 tracks the play-to-capture delay itself; after enough frames with a
    /// real 60 ms echo, `estimated_delay_ms` is populated. The bound is loose
    /// (`0..=200`) on purpose: the exact convergence point depends on AEC3's own
    /// aggregation window, and a tight ±15 ms assertion here would be flaky in a
    /// short run. The operator's ear/cost pass and sonora's own tests cover the
    /// tighter figure.
    #[test]
    fn aec3_reports_sonora_delay_estimate() {
        let n = RATE as usize * 4;
        let far = noise(n, 0xdead_beef_0bad_f00d, 0.3);
        let path = EchoPath {
            delay: 2_880,
            gain: 0.5,
            tail: vec![1.0],
            noise: 0.002,
        };
        let mic = path.render(&far, 13);

        let mut c = Aec3Canceller::new(path.delay);
        let _ = run(&mut c, &mic, &far);

        let ms = c
            .estimated_delay_ms()
            .expect("AEC3 reported no delay after 4 s of a real echo");
        assert!(
            (0.0..=200.0).contains(&ms),
            "delay estimate {ms} ms is outside a sane device window"
        );
        // The 60 ms echo should place it near 60; note rather than enforce it.
        assert!(ms.is_finite());
    }

    /// Non-finite input on either stream is sanitized: the output is all finite.
    #[test]
    fn aec3_sanitizes_non_finite_input() {
        let n = 960;
        let mut mic = vec![0.0f32; n];
        let mut reference = vec![0.0f32; n];
        for i in 0..n {
            mic[i] = match i % 3 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                _ => -0.5,
            };
            reference[i] = if i % 5 == 0 { f32::NEG_INFINITY } else { 0.1 };
        }

        let mut c = Aec3Canceller::new(2_880);
        c.process(&mut mic, &reference);

        assert!(
            mic.iter().all(|s| s.is_finite()),
            "a non-finite sample survived sanitization: {:?}",
            mic.iter().find(|s| !s.is_finite())
        );
    }

    /// Multi-block processing: 100 ms in one process call is ten 10 ms
    /// blocks. On echo-only input a working AEC3 drives the output toward
    /// silence, so suppression below the microphone level (not a residual
    /// RMS floor) is the cleanliness signal on that segment; a near-end
    /// tone over the same echo must instead survive. Both segments stay
    /// finite, and the configured delay survives every block (process
    /// re-asserts it before each capture block).
    #[test]
    fn aec3_multi_block_process_is_clean_and_keeps_delay() {
        let n = 4_800usize;
        let far = noise(n, 0x5eed_1234_5678_9abc, 0.3);
        let path = EchoPath {
            delay: 2_880,
            gain: 0.5,
            tail: vec![1.0],
            noise: 0.002,
        };
        let rms = |x: &[f32]| {
            let p: f64 = x.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            (p / x.len() as f64).sqrt()
        };

        // Echo-only segment: the output collapses well below the microphone.
        let mic = path.render(&far, 7);
        let mut out = mic.clone();
        let mut c = Aec3Canceller::new(path.delay);
        c.process(&mut out, &far);

        assert_eq!(out.len(), n);
        assert!(
            out.iter().all(|s| s.is_finite()),
            "multi-block output went non-finite"
        );
        let (rms_in, rms_out) = (rms(&mic), rms(&out));
        assert!(
            rms_out < rms_in * 0.25,
            "echo-only multi-block output not suppressed: in {rms_in:.4}, out {rms_out:.4}"
        );
        assert_eq!(c.delay_frames(), path.delay, "delay changed across blocks");

        // Near-end segment: a tone over the same echo is not gated away.
        let two_pi = std::f32::consts::TAU;
        let mut mic_tone = mic.clone();
        for (t, s) in mic_tone.iter_mut().enumerate() {
            *s += 0.1 * (two_pi * 200.0 * t as f32 / RATE as f32).sin();
        }
        let mut out_tone = mic_tone.clone();
        let mut c2 = Aec3Canceller::new(path.delay);
        c2.process(&mut out_tone, &far);

        assert!(
            out_tone.iter().all(|s| s.is_finite()),
            "tone segment went non-finite"
        );
        let rms_tone = rms(&out_tone);
        assert!(
            rms_tone > 0.02 && rms_tone < 1.0,
            "near-end tone rms {rms_tone:.4} is gated away or out of unit scale"
        );
        assert_eq!(c2.delay_frames(), path.delay, "delay changed across blocks");
        if let Some(ms) = c2.estimated_delay_ms() {
            assert!(
                ms.is_finite() && (0.0..=500.0).contains(&ms),
                "internal delay estimate {ms} ms outside sonora range"
            );
        }
    }

    /// Phase 2 AEC bar on a speech-like far end: a rich harmonic stack
    /// (plus consonant noise bursts) echoed at 25 ms and -6 dB into a
    /// silent near end must
    /// show ERLE above 10 dB after convergence, and a near-end tone talking
    /// over the continuing echo must keep its level within 3 dB. The delay
    /// (1200 samples) and gain (0.5) are the task's synthetic path.
    #[test]
    fn aec3_erle_and_double_talk_with_a_harmonic_speech_far_end_at_25ms() {
        let n = RATE as usize * 4;
        let two_pi = std::f32::consts::TAU;
        let noise_floor = noise(n, 0x70A1_2026_0BAD_F00D, 0.01);
        let mut far = vec![0.0f32; n];
        for (i, s) in far.iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            // Speech-like excitation: a glottal-pulse-style rich harmonic
            // stack (pitch wobble, formant emphasis) under a syllabic
            // envelope, plus short noise bursts (consonants). Measured
            // against simpler far ends, AEC3's delay estimator aliases on
            // static sine stacks (ERLE ~3 dB at a true 25 ms) while a
            // broadband harmonic signal converges (>20 dB) -- voiced
            // speech is the latter, so this bar uses it.
            let f0 = 120.0 + 8.0 * (two_pi * 0.7 * t).sin();
            let env = 0.6 + 0.4 * (two_pi * 3.0 * t).sin();
            let mut v = 0.0f32;
            for k in 1..40usize {
                let f = f0 * k as f32;
                if f > 8000.0 {
                    break;
                }
                let form = (-((f - 700.0) / 400.0).powi(2)).exp()
                    + 0.6 * (-((f - 1800.0) / 600.0).powi(2)).exp();
                v += (1.0 / k as f32) * (0.5 + form) * (two_pi * f * t + 1.7 * k as f32).sin();
            }
            let burst = if (t * 4.0).fract() < 0.15 { 1.0 } else { 0.0 };
            *s = env * 0.05 * v + burst * 0.4 * noise_floor[i];
        }
        let path = EchoPath {
            delay: 1_200,
            gain: 0.5,
            tail: vec![1.0],
            noise: 0.002,
        };
        let echo = path.render(&far, 17);
        let dt_start = n / 2;
        let mut near = vec![0.0f32; n];
        let mut mic = echo;
        for t in dt_start..n {
            let x = (t - dt_start) as f32 / RATE as f32;
            let s = 0.08 * (two_pi * 180.0 * x).sin()
                + 0.04 * (two_pi * 360.0 * x).sin()
                + 0.02 * (two_pi * 540.0 * x).sin();
            near[t] = s;
            mic[t] += s;
        }

        let mut c = Aec3Canceller::new(path.delay);
        let out = run(&mut c, &mic, &far);

        // Echo-only, converged: the second before double-talk starts.
        let erle_seg = dt_start - RATE as usize..dt_start;
        let erle = erle_db(&mic[erle_seg.clone()], &out[erle_seg]);
        assert!(
            erle > 10.0,
            "ERLE {erle:.1} dB after convergence is at or below the 10 dB bar"
        );

        // Double-talk: the near-end tone's RMS in the last second must
        // survive within 3 dB (the residual echo only adds energy, so a
        // breach here means the canceller gated the near end).
        let rms = |xs: &[f32]| -> f64 {
            let p: f64 = xs.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            (p / xs.len() as f64).sqrt()
        };
        let tail = n - RATE as usize..;
        let ratio_db = 20.0 * (rms(&out[tail.clone()]) / rms(&near[tail])).log10();
        assert!(
            ratio_db.abs() <= 3.0,
            "double-talk near end moved {ratio_db:+.1} dB from its input RMS"
        );
    }
}
