//! Echo cancellation, behind a trait: the headset-only canceller and the
//! measured pure-Rust candidate.
//!
//! The operator's directive decides echo cancellation **by measurement**: on a
//! synthetic echo path (delay 50–200 ms, gain, noise, a double-talk segment), a
//! candidate is adopted only if it reaches **ERLE ≥ 20 dB** with no damage to
//! near-end speech, **and builds without sudo**.
//!
//! **The pure-Rust [`Nlms`] clears that bar, and is the adopted canceller.** It
//! builds with no system package (the "builds without sudo" half), and across
//! the delay sweep measures ERLE **29–33 dB** with **27–31 dB** near-end
//! preservation at background noise 0.002, and **21–24 dB / 21–24 dB** at the
//! noisier 0.005. Reproduce with
//! `cargo run -p zoom-client-media --example aec_measure`; the numbers and the
//! decision are in ADR-0030 (`docs/adr/0030-m3-codecs-and-send-path-budget.md`).
//!
//! Two limits are recorded, not glossed. The bar was measured on a **synthetic**
//! path — a six-tap room tail and an exactly-known delay — not a real acoustic
//! loop; and this host's only audio venue (WSLg, ~1 s output buffering) cannot
//! represent a real loop, so **device** behaviour stays UNVERIFIED until the
//! manual-checklist row runs (`docs/desktop-manual-checklist.md` §1).
//!
//! - [`EchoCanceller`] — the seam. The send path holds one, whichever it is.
//! - [`Nlms`] — the adopted canceller: a fast-attack double-talk detector over
//!   the residual floor, with a hangover, driving an NLMS filter.
//! - [`NoCanceller`] — headset-only: for a headset, or to turn AEC off. A UI
//!   shows the "echo cancellation off" warning when this is selected.
//!
//! # The metrics, stated
//!
//! - **ERLE** (echo return loss enhancement), in dB:
//!   `10 · log10( Σ echo2 / Σ residual2 )` over an **echo-only** window (the
//!   near end silent), after a convergence prefix. Higher is better; the bar is
//!   ≥ 20 dB.
//! - **Near-end preservation**, in dB:
//!   `10 · log10( Σ near2 / Σ (out − near)2 )` over a **double-talk** window.
//!   Higher is better; the bar is ≥ 20 dB, i.e. everything the canceller adds to
//!   the near-end speech stays 20 dB below that speech. This is the "no damage
//!   to near-end speech" the directive requires, made a number.

use std::collections::VecDeque;

/// What the send path holds: one canceller, whichever it is.
pub trait EchoCanceller: Send {
    /// A short name for a report or a log line.
    fn name(&self) -> &'static str;

    /// The play-to-capture delay the canceller is aligned to, in frames. The
    /// send path reads this from the receive path's measured loop delay rather
    /// than assuming it.
    fn delay_frames(&self) -> usize;

    /// Remove the echo of `reference` from `mic`, in place.
    ///
    /// `reference` is the playback signal at the **same** wall-clock instant as
    /// `mic` (not pre-delayed); the canceller applies its own delay internally.
    /// The two slices are the same length in the product; a mismatch is
    /// tolerated by processing the shorter of the two.
    fn process(&mut self, mic: &mut [f32], reference: &[f32]);
}

/// The shipped default: headset only. Removes nothing.
///
/// It is a *canceller* rather than an `Option<Box<dyn EchoCanceller>>` so the
/// send path has one shape on every machine and the "no echo control" decision
/// is a value the UI can name, not a `None` a reader has to interpret.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoCanceller;

impl EchoCanceller for NoCanceller {
    fn name(&self) -> &'static str {
        "headset-only"
    }

    fn delay_frames(&self) -> usize {
        0
    }

    fn process(&mut self, _mic: &mut [f32], _reference: &[f32]) {}
}

/// A pure-Rust NLMS echo canceller: the measured candidate.
///
/// A single-tap-per-sample adaptive filter of `taps` taps, normalized by the
/// reference block's energy, with a **fast-attack double-talk detector**: a
/// sample whose error (microphone minus echo estimate) jumps above a multiple of
/// the recent residual floor is treated as near-end speech and freezes
/// adaptation *on that sample*, so the near end is never learned into the
/// filter. The floor is the smoothed error power over live samples, so it sits
/// at the cancellation residual on far-end-only and jumps — freezing — the
/// instant the near end speaks, without waiting for an average to move. A
/// normalization floor keeps a quiet reference from blowing the step size up.
///
/// The first [`WARMUP_SAMPLES`] are unconditional, so the filter converges and
/// the floor settles on a far-end-only opening before the detector may freeze.
#[derive(Clone, Debug)]
pub struct Nlms {
    delay: usize,
    w: Vec<f32>,
    /// The reference history, most recent sample at the front.
    hist: VecDeque<f32>,
    scratch: Vec<f32>,
    mu: f32,
    eps: f32,
    /// Freeze a sample whose error power exceeds this multiple of the residual
    /// floor (default 9, about 9.5 dB).
    double_talk_ratio: f32,
    /// Smoothed error power over live (far-end) samples: the residual floor.
    floor: f32,
    /// EMA coefficient for the floor, per sample.
    alpha: f32,
    /// Lower bound on the NLMS normalization power, so a quiet reference cannot
    /// make the step size — and thus a near-end-induced update — explode.
    min_power: f32,
    /// Samples left in the initialization warm-up, during which adaptation is
    /// unconditional (default [`WARMUP_SAMPLES`]).
    warmup_left: usize,
    /// Samples left in the current double-talk hangover. Once the near end is
    /// detected, adaptation stays frozen for a whole window rather than
    /// re-deciding every sample, so the quiet gaps between syllables cannot let
    /// the filter drift onto the near end.
    hold: usize,
    /// Total samples on which adaptation was frozen by the double-talk detector.
    /// A diagnostic for the measurement, not an input.
    frozen: u64,
}

/// Samples of unconditional adaptation at startup — 0.5 s at 48 kHz — so the
/// filter converges and the residual floor settles on a far-end-only opening
/// before the detector may freeze.
pub const WARMUP_SAMPLES: usize = 24_000;

/// Samples of hangover after a double-talk detection — 100 ms at 48 kHz — during
/// which adaptation stays frozen even if the instantaneous error briefly drops
/// back to the residual floor.
pub const HOLD_SAMPLES: usize = 4_800;

impl Nlms {
    /// A canceller aligned to `delay_frames`, with `taps` filter taps.
    pub fn new(delay_frames: usize, taps: usize) -> Self {
        let taps = taps.max(1);
        let delay = delay_frames.min(48_000);
        Self {
            delay,
            w: vec![0.0; taps],
            hist: VecDeque::with_capacity(delay + taps + 8),
            scratch: vec![0.0; taps],
            mu: 0.1,
            eps: 1e-6,
            double_talk_ratio: 9.0,
            floor: 0.0,
            alpha: 0.002,
            min_power: 1e-4,
            warmup_left: WARMUP_SAMPLES,
            hold: 0,
            frozen: 0,
        }
    }

    /// Set the NLMS step size `mu` (default 0.1).
    pub fn with_mu(mut self, mu: f32) -> Self {
        self.mu = mu;
        self
    }

    /// Set the double-talk threshold (default 9): freeze a sample whose error
    /// power exceeds this multiple of the residual floor.
    pub fn with_double_talk_ratio(mut self, ratio: f32) -> Self {
        self.double_talk_ratio = ratio;
        self
    }

    /// Set the EMA coefficient for the residual floor (default 0.002).
    pub fn with_alpha(mut self, alpha: f32) -> Self {
        self.alpha = alpha;
        self
    }

    /// Set the initialization warm-up in samples during which adaptation is
    /// unconditional (default [`WARMUP_SAMPLES`]).
    pub fn with_warmup(mut self, samples: usize) -> Self {
        self.warmup_left = samples;
        self
    }

    /// Samples on which adaptation was frozen by the double-talk detector so
    /// far. Diagnostic, for the measurement.
    pub fn frozen_count(&self) -> u64 {
        self.frozen
    }
}

impl EchoCanceller for Nlms {
    fn name(&self) -> &'static str {
        "nlms"
    }

    fn delay_frames(&self) -> usize {
        self.delay
    }

    fn process(&mut self, mic: &mut [f32], reference: &[f32]) {
        let n = mic.len().min(reference.len());
        let taps = self.w.len();
        let keep = self.delay + taps + 1;
        let a = self.alpha;
        for i in 0..n {
            // The current reference sample enters the history at the front.
            self.hist.push_front(reference[i]);
            if self.hist.len() > keep {
                self.hist.pop_back();
            }

            // The tap vector is what was played `delay` frames ago and before.
            // Read `hist` directly (not through a helper) so the immutable
            // borrow of that field stays disjoint from the mutable borrow of
            // `scratch`.
            let mut power = 0.0f32;
            for (j, slot) in self.scratch.iter_mut().enumerate() {
                let v = self.hist.get(self.delay + j).copied().unwrap_or(0.0);
                *slot = v;
                power += v * v;
            }
            let mut y = 0.0f32;
            for (j, &v) in self.scratch.iter().enumerate() {
                y += self.w[j] * v;
            }

            let m = mic[i];
            let e = m - y;
            let e2 = e * e;

            // Fast-attack double-talk detector with a hangover. A sample whose
            // error power jumps above a multiple of the residual floor is
            // near-end speech; once seen, adaptation stays frozen for a whole
            // `HOLD_SAMPLES` window (re-armed while it keeps being seen) so the
            // quiet gaps between syllables cannot let the filter drift onto the
            // near end. The floor is updated only on live samples, so when the
            // near end stops the floor is still the far-end residual.
            let detected = e2 > self.double_talk_ratio * self.floor + self.eps;
            let freezing = self.warmup_left == 0 && (detected || self.hold > 0);
            if freezing {
                if detected {
                    self.hold = HOLD_SAMPLES;
                } else {
                    self.hold -= 1;
                }
                self.frozen += 1;
            } else {
                self.floor = (1.0 - a) * self.floor + a * e2;
                if self.warmup_left > 0 {
                    self.warmup_left -= 1;
                }
            }

            if !freezing {
                let step = self.mu / (power.max(self.min_power) + self.eps);
                let g = step * e;
                for (j, &v) in self.scratch.iter().enumerate() {
                    self.w[j] += g * v;
                }
            }
            mic[i] = e;
        }
    }
}

// -- the synthetic echo path and its metrics ---------------------------------

/// A synthetic echo path: a pure delay, a short reflection tail, a gain, and
/// additive noise. `delay` is in frames at the sample rate.
#[derive(Clone, Debug)]
pub struct EchoPath {
    pub delay: usize,
    pub gain: f32,
    /// The reflection tail applied after the delay (`tail[0]` is the direct
    /// arrival). A single `[1.0]` is a pure delay+gain.
    pub tail: Vec<f32>,
    /// Standard deviation of the additive noise, absolute (not a ratio).
    pub noise: f32,
}

impl EchoPath {
    /// A direct arrival plus a short room tail and modest noise — the shape the
    /// directive's "delay, gain, noise" describes.
    pub fn room(delay_frames: usize, gain: f32) -> Self {
        Self {
            delay: delay_frames,
            gain,
            tail: vec![1.0, 0.5, 0.25, 0.12, 0.06, 0.03],
            noise: 0.01,
        }
    }

    /// The echo (and noise) the microphone would pick up from `reference`.
    pub fn render(&self, reference: &[f32], seed: u64) -> Vec<f32> {
        let mut out = vec![0.0f32; reference.len()];
        let mut noise = Lcg::new(seed);
        for (t, slot) in out.iter_mut().enumerate() {
            let mut echo = 0.0f32;
            for (k, &h) in self.tail.iter().enumerate() {
                let idx = t as isize - self.delay as isize - k as isize;
                if idx >= 0 {
                    echo += h * reference[idx as usize];
                }
            }
            *slot = self.gain * echo + self.noise * noise.next_signed();
        }
        out
    }
}

/// A speech-like excitation: shaped noise under a slow amplitude envelope, so
/// the reference is not a single tone (which any canceller would trivially fit).
pub fn speech_like(n: usize, seed: u64) -> Vec<f32> {
    let mut rng = Lcg::new(seed);
    let mut out = vec![0.0f32; n];
    let mut lp = 0.0f32;
    for (t, s) in out.iter_mut().enumerate() {
        // A one-pole low-pass of white noise gives a speech-ish spectrum.
        lp = 0.85 * lp + 0.15 * rng.next_signed();
        // Syllable-rate envelope (a few Hz), so the signal is on and off.
        let env = 0.5 + 0.5 * ((t as f32) * 0.0009).sin();
        *s = 0.6 * env * lp;
    }
    out
}

/// ERLE in dB between the echo (mic, echo-only) and the canceller's output.
pub fn erle_db(echo: &[f32], residual: &[f32]) -> f32 {
    let pe: f64 = echo.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let pr: f64 = residual.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    10.0 * (pe / pr.max(1e-300)).log10() as f32
}

/// Near-end preservation in dB: how far the canceller's added distortion sits
/// below the near-end speech (higher is better).
pub fn near_preservation_db(near: &[f32], output: &[f32]) -> f32 {
    let pn: f64 = near.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let pd: f64 = near
        .iter()
        .zip(output)
        .map(|(&s, &o)| {
            let d = f64::from(o) - f64::from(s);
            d * d
        })
        .sum();
    10.0 * (pn / pd.max(1e-300)).log10() as f32
}

/// The result of one measurement run over a synthetic echo path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AecScore {
    /// Echo-return-loss enhancement over the echo-only window, dB.
    pub erle_db: f32,
    /// Near-end preservation over the double-talk window, dB.
    pub near_preservation_db: f32,
}

/// The harness settings for one measurement run: how the signal is blocked,
/// how much of the front is ignored as convergence, and the seed for the path's
/// additive noise. Kept in a struct so the signal (canceller, path, reference,
/// near, double-talk) stays the call and the settings travel beside it.
#[derive(Clone, Copy, Debug)]
pub struct MeasureConfig {
    /// Processing block in frames (the product uses 20 ms = 960 at 48 kHz).
    pub block: usize,
    /// Frames ignored before scoring, so the number describes a converged filter.
    pub skip: usize,
    /// Seed for the echo path's additive noise, for a reproducible run.
    pub seed: u64,
}

impl MeasureConfig {
    /// A config with `block`-frame processing, `skip` frames of convergence
    /// prefix, and noise seed `seed`.
    pub fn new(block: usize, skip: usize, seed: u64) -> Self {
        Self { block, skip, seed }
    }
}

/// Run `canceller` over a synthetic echo path and score it.
///
/// `double_talk` is the frame range during which the near end speaks; ERLE is
/// measured only where the near end is silent, and preservation only where it
/// speaks — each metric asked of the window it is about. `config.block` is the
/// processing block, `config.skip` frames are ignored before scoring so the
/// number describes a converged filter, and `config.seed` seeds the path's noise.
pub fn measure(
    canceller: &mut dyn EchoCanceller,
    path: &EchoPath,
    reference: &[f32],
    near: &[f32],
    double_talk: core::ops::Range<usize>,
    config: MeasureConfig,
) -> AecScore {
    assert_eq!(reference.len(), near.len(), "reference and near must align");
    let echo = path.render(reference, config.seed);

    // The microphone hears the echo always, and the near end during double-talk.
    let mut mic: Vec<f32> = echo.clone();
    for t in double_talk.clone() {
        if t < mic.len() {
            mic[t] += near[t];
        }
    }

    let mut out = mic.clone();
    let mut i = 0;
    while i < reference.len() {
        let j = (i + config.block).min(reference.len());
        canceller.process(&mut out[i..j], &reference[i..j]);
        i = j;
    }

    // ERLE: the echo-only span (after convergence, before double-talk).
    let erle_end = double_talk.start.min(out.len());
    let e_start = config.skip.min(erle_end);
    let erle = if erle_end > e_start {
        erle_db(&echo[e_start..erle_end], &out[e_start..erle_end])
    } else {
        f32::NAN
    };

    // Preservation: the double-talk span (after any partial convergence).
    let d_start = double_talk.start.max(config.skip).min(out.len());
    let d_end = double_talk.end.min(out.len());
    let preservation = if d_end > d_start {
        near_preservation_db(&near[d_start..d_end], &out[d_start..d_end])
    } else {
        f32::NAN
    };

    AecScore {
        erle_db: erle,
        near_preservation_db: preservation,
    }
}

/// A tiny deterministic PRNG, so every measurement here is reproducible (no
/// dependency on the platform's RNG).
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(
            seed.wrapping_mul(2862933555777941757)
                .wrapping_add(3037000493),
        )
    }

    fn next_signed(&mut self) -> f32 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        let v = (x.wrapping_mul(0x2545F4914F6CDD1D) >> 40) as f32 / (1u32 << 24) as f32;
        v * 2.0 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = 48_000;
    const BLOCK: usize = 960;

    /// The measured candidate's settings: the ones `examples/aec_measure.rs`
    /// reports and ADR-0030 records.
    const TAPS: usize = 32;
    const MU: f32 = 0.1;
    const DT_RATIO: f32 = 9.0;

    /// Reference, echo path and near-end signal over `secs`, with double-talk in
    /// the last third.
    fn scene(
        secs: usize,
        delay_frames: usize,
        gain: f32,
        noise: f32,
    ) -> (Vec<f32>, EchoPath, Vec<f32>, usize) {
        let n = RATE * secs;
        let reference = speech_like(n, 7);
        let mut path = EchoPath::room(delay_frames, gain);
        path.noise = noise;
        let near = speech_like(n, 99);
        let double_talk = n * 2 / 3;
        (reference, path, near, double_talk)
    }

    fn candidate(delay: usize) -> Nlms {
        Nlms::new(delay, TAPS)
            .with_mu(MU)
            .with_double_talk_ratio(DT_RATIO)
    }

    #[test]
    fn the_no_canceller_removes_nothing() {
        let (reference, path, near, dt) = scene(1, 4_800, 0.5, 0.002);
        let mut c = NoCanceller;
        let score = measure(
            &mut c,
            &path,
            &reference,
            &near,
            dt..reference.len(),
            MeasureConfig::new(BLOCK, RATE / 2, 1),
        );
        // Nothing is removed, so ERLE is ~0 dB (the echo is still in the output).
        assert!(
            score.erle_db.abs() < 0.5,
            "headset-only should not cancel: {}",
            score.erle_db
        );
    }

    #[test]
    fn nlms_clears_the_bar_on_a_synthetic_path() {
        let (reference, path, near, dt) = scene(4, 4_800, 0.5, 0.002);
        let mut c = candidate(path.delay);
        let score = measure(
            &mut c,
            &path,
            &reference,
            &near,
            dt..reference.len(),
            MeasureConfig::new(BLOCK, RATE / 2, 1),
        );
        assert!(
            score.erle_db >= 20.0,
            "ERLE {} dB is below the 20 dB bar",
            score.erle_db
        );
        assert!(
            score.near_preservation_db >= 20.0,
            "near-end preservation {} dB is below the 20 dB bar",
            score.near_preservation_db
        );
    }

    #[test]
    fn nlms_clears_the_bar_across_the_delay_range() {
        for ms in [50usize, 100, 150, 200] {
            let (reference, path, near, dt) = scene(4, RATE * ms / 1000, 0.5, 0.002);
            let mut c = candidate(path.delay);
            let score = measure(
                &mut c,
                &path,
                &reference,
                &near,
                dt..reference.len(),
                MeasureConfig::new(BLOCK, RATE / 2, 1),
            );
            assert!(
                score.erle_db >= 20.0,
                "{ms} ms: ERLE {} dB < 20",
                score.erle_db
            );
            assert!(
                score.near_preservation_db >= 20.0,
                "{ms} ms: preservation {} dB < 20",
                score.near_preservation_db
            );
        }
    }

    #[test]
    fn nlms_clears_the_bar_at_a_noisier_path_too() {
        // Noise sd 0.005 is the stress case: the additive noise caps ERLE, so the
        // bar is only just met. A regression that weakened the cancellation or
        // let adaptation onto the near end would show here first.
        let (reference, path, near, dt) = scene(4, 4_800, 0.5, 0.005);
        let mut c = candidate(path.delay);
        let score = measure(
            &mut c,
            &path,
            &reference,
            &near,
            dt..reference.len(),
            MeasureConfig::new(BLOCK, RATE / 2, 1),
        );
        assert!(
            score.erle_db >= 20.0,
            "ERLE {} dB is below the 20 dB bar",
            score.erle_db
        );
        assert!(
            score.near_preservation_db >= 20.0,
            "near-end preservation {} dB is below the 20 dB bar",
            score.near_preservation_db
        );
    }

    #[test]
    fn a_misaligned_canceller_does_not_make_the_near_end_worse() {
        // A wrong delay cannot cancel the echo, so the residual echo it leaves
        // is counted by the preservation metric as "not near" — preservation is
        // therefore expected near 0 dB, not ≥ 20. The guard here is against the
        // failure this detector was built to stop: adaptation running onto the
        // near end and *adding* distortion (that measured around −30 dB).
        let (reference, _unused, near, dt) = scene(2, 0, 0.0, 0.002);
        let mut path = EchoPath::room(4_800, 0.5);
        path.noise = 0.002;
        let mut c = candidate(1_200); // deliberately wrong delay
        let score = measure(
            &mut c,
            &path,
            &reference,
            &near,
            dt..reference.len(),
            MeasureConfig::new(BLOCK, RATE / 2, 2),
        );
        assert!(
            score.near_preservation_db >= -3.0,
            "the near end got worse than the uncancelled echo: {} dB",
            score.near_preservation_db
        );
    }

    #[test]
    fn the_detector_freezes_on_near_end_and_not_on_far_end_alone() {
        let (reference, path, near, dt) = scene(3, 4_800, 0.5, 0.002);
        let dt_len = (reference.len() - dt) as u64;

        // With the near end present, the double-talk window is frozen.
        let mut c = candidate(path.delay);
        let _ = measure(
            &mut c,
            &path,
            &reference,
            &near,
            dt..reference.len(),
            MeasureConfig::new(BLOCK, RATE / 2, 1),
        );
        assert!(
            c.frozen_count() >= dt_len * 8 / 10,
            "near end not frozen: {} of {dt_len} samples",
            c.frozen_count()
        );

        // With the near end silent, there is nothing to freeze.
        let silent = vec![0.0f32; reference.len()];
        let mut c2 = candidate(path.delay);
        let _ = measure(
            &mut c2,
            &path,
            &reference,
            &silent,
            dt..reference.len(),
            MeasureConfig::new(BLOCK, RATE / 2, 1),
        );
        assert!(
            c2.frozen_count() <= dt_len / 5,
            "far-end alone froze too much: {} samples",
            c2.frozen_count()
        );
    }
}
