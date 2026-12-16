//! Echo cancellation, behind a trait: the `NoCanceller` control, the measured
//! pure-Rust candidate, and the AEC3 default (in [`crate::aec3`]).
//!
//! The operator's directive decides echo cancellation **by measurement**: on a
//! synthetic echo path (delay 50–200 ms, gain, noise, a double-talk segment), a
//! candidate is adopted only if it reaches **ERLE ≥ 20 dB** with no damage to
//! near-end speech, **and builds without sudo**.
//!
//! **The pure-Rust [`Nlms`] clears that bar on the synthetic path and is offered
//! as an *opt-in, experimental* canceller.** The shipped default is the AEC3 in
//! [`crate::aec3`] (Track 1B acceptance, 2026-11-27); [`NoCanceller`] is the
//! explicit `OPENROOM_AEC=off`/`headset-only` opt-out, which the UI shows with a visible
//! "echo cancellation off" warning. `Nlms` builds with no system package (the
//! "builds without sudo" half),
//! and across the delay sweep measures ERLE **29–33 dB** with **27–31 dB** near-end
//! preservation at background noise 0.002, and **21–24 dB / 21–24 dB** at the
//! noisier 0.005. Reproduce with
//! `cargo run -p openroom-client-media --example aec_measure`; the numbers and the
//! decision are in ADR-0030 (`docs/adr/0030-m3-codecs-and-send-path-budget.md`).
//!
//! Three limits are recorded, not glossed. The bar was measured on a **synthetic**
//! path — a six-tap room tail and an exactly-known delay — not a real acoustic
//! loop; this host's only audio venue (WSLg, ~1 s output buffering) cannot
//! represent a real loop, so **`Nlms` is UNVERIFIED on real acoustics** and no UI
//! text, README or doc claims echo *is* cancelled for it until the
//! manual-checklist row runs (`docs/desktop-manual-checklist.md` §3); and the
//! canceller must be aligned to the **play-to-capture delay of the device**, which
//! [`DelayEstimator`] estimates from the signals rather than assuming (see below).
//!
//! - [`EchoCanceller`] — the seam. The send path holds one, whichever it is.
//! - [`Nlms`] — the opt-in, experimental canceller: a fast-attack double-talk
//!   detector over the residual floor, with a hangover, driving an NLMS filter.
//! - [`NoCanceller`] — headset-only: the explicit `OPENROOM_AEC=off`/`headset-only`
//!   opt-out, for a headset or to turn AEC off. The UI shows the "echo
//!   cancellation off" warning when this is selected.
//! - [`DelayEstimator`] — the play-to-capture delay, found by bounded
//!   cross-correlation of the far-end reference against the capture and tracked
//!   while it runs; the delay the canceller needs is a *device* quantity, not
//!   `mouth_to_ear_ms`.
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

    /// The play-to-capture delay the canceller is aligned to, in frames.
    ///
    /// This is a **device-layer** quantity — the delay from writing a reference
    /// sample to the device until its echo appears in the capture (device render
    /// delay + capture delay + the acoustic path). It is estimated from the
    /// signals by [`DelayEstimator`], **not** taken from the receive path's
    /// `mouth_to_ear_ms`, which is the network/jitter/device latency of other
    /// people's speech and a different quantity.
    fn delay_frames(&self) -> usize;

    /// Remove the echo of `reference` from `mic`, in place.
    ///
    /// `reference` is the playback signal at the **same** wall-clock instant as
    /// `mic` (not pre-delayed); the canceller applies its own delay internally.
    /// The two slices are the same length in the product; a mismatch is
    /// tolerated by processing the shorter of the two.
    fn process(&mut self, mic: &mut [f32], reference: &[f32]);

    /// Re-align the filter to a newly estimated play-to-capture delay, in frames.
    ///
    /// The send path calls this when [`DelayEstimator`] settles on a new value,
    /// so a canceller that wants the live estimate — the opt-in `Nlms` — gets it.
    /// The shipped [`NoCanceller`] ignores it, which is the default behaviour.
    fn set_delay(&mut self, _frames: usize) {}

    /// The canceller's **own** internal play-to-capture delay estimate, in
    /// milliseconds, when it tracks one.
    ///
    /// AEC3 estimates the delay itself, so [`crate::aec3::Aec3Canceller`] reports
    /// its value here and the send path prefers it over [`DelayEstimator`]. A
    /// canceller without an internal estimate — [`NoCanceller`], [`Nlms`] — keeps
    /// the default `None`, and the send path falls back to the signal estimator.
    fn estimated_delay_ms(&self) -> Option<f64> {
        None
    }
}

/// The explicit `OPENROOM_AEC=off`/`headset-only` opt-out: headset only, removes
/// nothing.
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
/// Adaptation is unconditional until the detector arms: at warm-up expiry, or
/// earlier once SETTLE_SAMPLES live far-end samples have settled the residual
/// floor, whichever comes first. Warm-up is spent only on samples carrying
/// far-end energy, so initial silence cannot burn it; the settle arm exists
/// so a misaligned filter cannot adapt unboundedly -- learning a large
/// spurious filter during a long warm-up -- before double-talk arrives.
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
    /// Live far-end samples so far: samples on which the floor was updated
    /// with active reference energy. Counts only in the non-freezing branch,
    /// so frozen samples never inflate it. Reset by a significant realign.
    live_active: u64,
    /// Whether the double-talk detector has armed on floor-settle evidence
    /// (see SETTLE_SAMPLES), even though warm-up may not have expired yet.
    /// Latched once set; reset by a significant realign.
    detector_armed: bool,
}

/// Samples of unconditional adaptation at startup — 0.5 s at 48 kHz — so the
/// filter converges and the residual floor settles on a far-end-only opening
/// before the detector may freeze.
pub const WARMUP_SAMPLES: usize = 24_000;

/// Live far-end samples (see live_active) after which the residual floor is
/// taken as settled and the double-talk detector arms even if warm-up has not
/// expired yet -- half the warm-up. The floor EMA (alpha 0.002, about a
/// 500-sample time constant) has then had roughly 24 time constants of live
/// samples to settle, and the filter has had 0.25 s of live far-end
/// adaptation. Arming here bounds the damage a misaligned filter can do
/// while adapting unconditionally on echo alone: its taps are uncorrelated
/// with the true echo, so every unfrozen sample is a random-walk step with
/// no restoring force, and a long warm-up can leave a large spurious filter
/// in place before double-talk ever arrives.
pub const SETTLE_SAMPLES: usize = WARMUP_SAMPLES / 2;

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
            live_active: 0,
            detector_armed: false,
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

    /// Re-align the filter to a new play-to-capture delay, in frames.
    ///
    /// The send path's [`DelayEstimator`] is the live source of this number; the
    /// experimental `Nlms` is the only canceller that uses it. The history keeps
    /// what it has and refills at the new index. A shift beyond the tap span
    /// cannot be absorbed that way: the filter, double-talk hold and residual
    /// floor reset and the full warm-up re-arms, so it reconverges at the new
    /// alignment instead of cancelling the wrong samples.
    pub fn realign(&mut self, delay_frames: usize) {
        let delay = delay_frames.min(48_000);
        if delay != self.delay {
            // A shift beyond the tap span cannot be absorbed by the existing
            // filter: its taps were learned for the old alignment and would
            // cancel the wrong samples at the new one. Reset the filter, the
            // double-talk state and the residual floor, and re-arm the full
            // warm-up so it reconverges unconditionally at the new delay.
            // A shift within the tap span keeps the filter (see the doc above).
            let significant = delay.abs_diff(self.delay) > self.w.len();
            self.delay = delay;
            self.hist.reserve(self.delay + self.w.len() + 8);
            if significant {
                self.w.fill(0.0);
                self.hold = 0;
                self.floor = 0.0;
                self.warmup_left = WARMUP_SAMPLES;
                self.live_active = 0;
                self.detector_armed = false;
            }
        }
        // Keep only the newest samples the new alignment can address, so a
        // shrunk delay does not leave stale history beyond the new window.
        let keep = self.delay + self.w.len() + 1;
        while self.hist.len() > keep {
            self.hist.pop_back();
        }
    }
}

impl EchoCanceller for Nlms {
    fn name(&self) -> &'static str {
        "nlms"
    }

    fn delay_frames(&self) -> usize {
        self.delay
    }

    fn set_delay(&mut self, frames: usize) {
        self.realign(frames);
    }

    fn process(&mut self, mic: &mut [f32], reference: &[f32]) {
        let n = mic.len().min(reference.len());
        let taps = self.w.len();
        let keep = self.delay + taps + 1;
        let a = self.alpha;
        for i in 0..n {
            // Sanitize before anything touches the filter: a non-finite
            // reference sample becomes silence, so NaN/Inf can never enter
            // hist, power, the floor or w (where it would poison every later
            // output sample).
            let r = if reference[i].is_finite() {
                reference[i]
            } else {
                0.0
            };
            // The current reference sample enters the history at the front.
            self.hist.push_front(r);
            while self.hist.len() > keep {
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

            let m = if mic[i].is_finite() { mic[i] } else { 0.0 };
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
            // Armed at warm-up expiry, or earlier on settle evidence (see the
            // live_active count in the else branch below): once enough live
            // far-end samples have settled the floor, the detector may freeze
            // even while warm-up remains, so a misaligned filter cannot keep
            // random-walking on echo alone until double-talk arrives.
            let freezing =
                (self.warmup_left == 0 || self.detector_armed) && (detected || self.hold > 0);
            if freezing {
                if detected {
                    self.hold = HOLD_SAMPLES;
                } else {
                    self.hold -= 1;
                }
                // Slow ceiling recovery, so a pure-echo path change cannot
                // freeze adaptation forever: while frozen, the floor leaks
                // upward toward the observed error at 1e-6 per sample (about
                // a 21 s time constant at 48 kHz, far slower than syllable
                // scale, so ordinary double-talk stays frozen). Sustained
                // echo well above the old floor eventually raises the
                // threshold past e2, the detector releases, and the normal
                // floor update takes over. Gated on active reference energy:
                // with a silent far end there is no echo to relearn, and
                // leaking toward near-end-only error would blind the detector.
                if power > self.min_power && e2 > self.floor {
                    self.floor = (1.0 - 1e-6) * self.floor + 1e-6 * e2;
                }
                self.frozen += 1;
            } else {
                self.floor = (1.0 - a) * self.floor + a * e2;
                // Warm-up is spent only on samples carrying far-end energy.
                // Burning it in initial silence would leave the detector armed
                // against the first real echo, whose error then reads as
                // double-talk against a silent floor and freezes adaptation.
                // The same condition counts live samples for the settle arm:
                // enough of them mean the floor above was updated on live
                // far-end and has settled, so freezing is safe from here on
                // even if warm-up has not expired (see SETTLE_SAMPLES).
                if power > self.min_power {
                    self.live_active += 1;
                    if self.live_active >= SETTLE_SAMPLES as u64 {
                        self.detector_armed = true;
                    }
                    if self.warmup_left > 0 {
                        self.warmup_left -= 1;
                    }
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

// -- the play-to-capture delay, estimated from the signals -------------------

/// Estimates the **play-to-capture delay** by cross-correlating the far-end
/// reference against the microphone capture.
///
/// # Which delay this is, and which it is not
///
/// The number the canceller needs is the delay from **writing a reference sample
/// to the device** to **reading its echo back from the capture**: the device's
/// render (output) delay, plus its capture (input) delay, plus the acoustic
/// (room) path. That is a **device-layer** quantity.
///
/// It is *not* `crate::pipeline::AudioStats::mouth_to_ear_ms`. That is the
/// network + jitter + device latency of *other people's* speech travelling to
/// this client's speaker — a different quantity from the one the canceller's
/// filter is valid over. Feeding it to [`Nlms::new`] would align the filter to a
/// number the hardware is not keeping.
///
/// # The estimator
///
/// A normalized cross-correlation `Σ ref[t−L]·mic[t] / √(Σ ref² · Σ mic²)` over a
/// **bounded** lag window `[min_frames, max_frames]`, decimated by `decim` to keep
/// the wide windows a real device needs affordable, and smoothed by an exponential
/// moving average (`alpha`) so the peak can **move** when the delay changes while
/// the call is running instead of freezing on the first lag it locked.
///
/// The device layer *also* reports the delay from cpal's stream timestamp (and, on
/// Linux, ALSA/Pulse's delay query) where it is available; this signal-based
/// estimator is the cross-check that does not depend on the device reporting
/// honestly, and is the source used when there is no device (the gate's synthetic
/// path).
///
/// # The window on this host
///
/// The directive's synthetic sweep is 50–200 ms, which is what a sane device
/// needs. **WSLg's Windows leg adds ~1 s of output buffering** outside this
/// process (the receive path's note in `docs/m3-plan.md`), so an estimator asked
/// to cover it needs a window out to ~1000 ms — but an AEC measured through that
/// buffer is measuring the RDP leg, not the product's device path, and stays
/// **unrepresentative** there. The window is configurable for exactly that reason,
/// not because a ~1 s device delay is ever a target.
#[derive(Clone, Debug)]
pub struct DelayEstimator {
    min: usize,
    max: usize,
    decim: usize,
    /// `min / decim`, rounded up: the first decimated lag searched.
    min_lag: usize,
    /// Number of decimated lags searched.
    lags: usize,
    /// The decimated reference history, newest sample at the front.
    hist: VecDeque<f32>,
    /// Per-lag normalized correlation (EMA).
    corr: Vec<f32>,
    /// Per-lag reference power (EMA), the correlation's normalizer.
    pow: Vec<f32>,
    /// Microphone power (EMA).
    mic_pow: f32,
    alpha: f32,
    /// Decimation accumulator and its fill.
    ref_acc: f32,
    mic_acc: f32,
    acc_n: usize,
    /// The last lag that cleared `min_peak`, in frames.
    best: Option<usize>,
    /// The current peak normalized correlation, `0.0..=1.0`.
    peak: f32,
    /// Below this peak the estimate is not trusted (the far end is probably
    /// silent, so there is nothing to correlate against).
    min_peak: f32,
}

impl DelayEstimator {
    /// An estimator over `[min_frames, max_frames]`, decimation 8 (a 6 kHz search
    /// at 48 kHz — 0.17 ms resolution, well inside an NLMS tail).
    pub fn new(min_frames: usize, max_frames: usize) -> Self {
        Self::with_decim(min_frames, max_frames, 8)
    }

    /// An estimator over `[min_frames, max_frames]` with an explicit decimation.
    pub fn with_decim(min_frames: usize, max_frames: usize, decim: usize) -> Self {
        let decim = decim.max(1);
        let min = min_frames;
        let max = max_frames.max(min + decim);
        let min_lag = min.div_ceil(decim);
        let max_lag = max / decim;
        let lags = max_lag.saturating_sub(min_lag) + 1;
        Self {
            min,
            max,
            decim,
            min_lag,
            lags,
            hist: VecDeque::with_capacity(max_lag + 2),
            corr: vec![0.0; lags],
            pow: vec![0.0; lags],
            mic_pow: 0.0,
            // 1/3000 at the 6 kHz default: about a 0.5 s time constant, so a
            // delay jump re-locks in half a second or so.
            alpha: 1.0 / 3_000.0,
            ref_acc: 0.0,
            mic_acc: 0.0,
            acc_n: 0,
            best: None,
            peak: 0.0,
            min_peak: 0.1,
        }
    }

    /// Set the EMA coefficient for tracking (default `1/3000`).
    pub fn with_alpha(mut self, alpha: f32) -> Self {
        self.alpha = alpha.clamp(1e-6, 1.0);
        self
    }

    /// Set the peak below which the estimate is not trusted (default `0.1`).
    pub fn with_min_peak(mut self, min_peak: f32) -> Self {
        self.min_peak = min_peak;
        self
    }

    /// The lower and upper delay bounds, in frames.
    pub fn window(&self) -> (usize, usize) {
        (self.min, self.max)
    }

    /// Feed one aligned block of reference (what was played) and capture (what the
    /// microphone returned). The two slices are decimated with the same phase, so
    /// a caller may push any block size.
    pub fn push(&mut self, reference: &[f32], capture: &[f32]) {
        let n = reference.len().min(capture.len());
        let d = self.decim as f32;
        for i in 0..n {
            // Sanitize before accumulating: one NaN would poison the EMA
            // correlation state for every later block.
            let r = if reference[i].is_finite() {
                reference[i]
            } else {
                0.0
            };
            let m = if capture[i].is_finite() {
                capture[i]
            } else {
                0.0
            };
            self.ref_acc += r;
            self.mic_acc += m;
            self.acc_n += 1;
            if self.acc_n == self.decim {
                let r = self.ref_acc / d;
                let m = self.mic_acc / d;
                self.ref_acc = 0.0;
                self.mic_acc = 0.0;
                self.acc_n = 0;
                self.step(r, m);
            }
        }
        // Peak search once per pushed block, not per decimated sample (see
        // refresh_peak).
        self.refresh_peak();
    }

    /// One decimated sample: correlate the reference history against the
    /// capture sample. The peak is re-found once per push() block, in
    /// refresh_peak, not here.
    fn step(&mut self, r: f32, m: f32) {
        let r = if r.is_finite() { r } else { 0.0 };
        let m = if m.is_finite() { m } else { 0.0 };
        self.hist.push_front(r);
        let keep = self.max / self.decim + 1;
        while self.hist.len() > keep {
            self.hist.pop_back();
        }

        let a = self.alpha;
        self.mic_pow = (1.0 - a) * self.mic_pow + a * m * m;
        for j in 0..self.lags {
            let r = self.hist.get(self.min_lag + j).copied().unwrap_or(0.0);
            self.corr[j] = (1.0 - a) * self.corr[j] + a * r * m;
            self.pow[j] = (1.0 - a) * self.pow[j] + a * r * r;
        }
    }

    /// Re-find the peak lag from the EMA state. Run once per push() block
    /// (block rate), not per decimated sample: the search is O(lags) with a
    /// sqrt per lag, and the EMA state moves negligibly between decimated
    /// samples, so searching per sample at 6 kHz bought nothing. The
    /// normalized score is in [-1, 1] by Cauchy-Schwarz and its magnitude is
    /// compared, so a phase-inverted echo path (true-lag correlation near
    /// -1) still locks instead of losing to noise lags.
    fn refresh_peak(&mut self) {
        let mic = self.mic_pow.max(1e-12);
        let mut best_j = 0usize;
        let mut best_score = -1.0f32;
        for j in 0..self.lags {
            let denom = (self.pow[j] * mic).sqrt().max(1e-12);
            let mag = (self.corr[j] / denom).abs();
            if mag > best_score {
                best_score = mag;
                best_j = j;
            }
        }
        self.peak = best_score;
        if best_score >= self.min_peak {
            self.best = Some((self.min_lag + best_j) * self.decim);
        }
    }

    /// The estimated play-to-capture delay in frames, if a lag has cleared the
    /// confidence floor. `None` means "no far end to correlate against" (silence
    /// or near-end only) and the caller should hold its previous value.
    pub fn delay_frames(&self) -> Option<usize> {
        self.best
    }

    /// The current peak normalized correlation (`0.0..=1.0`); a diagnostic.
    pub fn peak(&self) -> f32 {
        self.peak
    }

    /// The estimated delay in milliseconds at `rate` Hz, if there is one.
    pub fn delay_ms(&self, rate: usize) -> Option<f32> {
        self.best.map(|d| d as f32 * 1000.0 / rate.max(1) as f32)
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

    /// Run an NLMS canceller over a whole buffer in 20 ms blocks.
    fn run_blocks(c: &mut Nlms, out: &mut [f32], reference: &[f32]) {
        let mut i = 0;
        while i < out.len() {
            let j = (i + BLOCK).min(out.len());
            c.process(&mut out[i..j], &reference[i..j]);
            i = j;
        }
    }

    /// Push `ref`/`cap` to an estimator in 20 ms blocks, then read the delay.
    fn estimate(est: &mut DelayEstimator, reference: &[f32], capture: &[f32]) -> Option<usize> {
        let mut i = 0;
        while i < reference.len() {
            let j = (i + BLOCK).min(reference.len());
            est.push(&reference[i..j], &capture[i..j]);
            i = j;
        }
        est.delay_frames()
    }

    #[test]
    fn the_estimator_finds_a_known_delay() {
        // The device+room delay the canceller must be aligned to, as a signal.
        for ms in [50usize, 120, 200] {
            let delay = RATE * ms / 1000;
            let n = RATE * 3;
            let reference = speech_like(n, 11);
            let mut path = EchoPath::room(delay, 0.5);
            path.noise = 0.001;
            let capture = path.render(&reference, 5);
            let mut est = DelayEstimator::new(0, RATE / 2);
            let got = estimate(&mut est, &reference, &capture)
                .unwrap_or_else(|| panic!("{ms} ms: no delay found (peak {})", est.peak()));
            // Within one decimation step (8 frames) of the true delay.
            assert!(
                got.abs_diff(delay) <= 8,
                "{ms} ms: estimated {got} frames ({} ms)",
                got as f32 * 1000.0 / RATE as f32
            );
        }
    }

    #[test]
    fn the_estimator_tracks_a_delay_jump() {
        // The directive's ±50 ms jump, mid-run: the estimator must re-lock.
        let n = RATE * 6;
        let reference = speech_like(n, 13);
        let (d1, d2) = (RATE * 60 / 1000, RATE * 140 / 1000);
        let mid = n / 2;
        let tail = [1.0f32, 0.5, 0.25, 0.12, 0.06, 0.03];

        // An echo of `reference` at delay `d`, gain 0.5, no noise.
        let echo_at = |d: usize| -> Vec<f32> {
            let mut out = vec![0.0f32; n];
            for (t, slot) in out.iter_mut().enumerate() {
                let mut e = 0.0f32;
                for (k, &h) in tail.iter().enumerate() {
                    let idx = t as isize - d as isize - k as isize;
                    if idx >= 0 {
                        e += h * reference[idx as usize];
                    }
                }
                *slot = 0.5 * e;
            }
            out
        };
        let mut capture = echo_at(d1);
        let late = echo_at(d2);
        capture[mid..].copy_from_slice(&late[mid..]);

        let mut est = DelayEstimator::new(0, RATE / 2);
        let got = estimate(&mut est, &reference, &capture)
            .unwrap_or_else(|| panic!("no delay found (peak {})", est.peak()));
        assert!(
            got.abs_diff(d2) <= 24,
            "did not track the jump: got {got}, want ~{d2}"
        );
    }

    #[test]
    fn the_estimator_reports_nothing_when_the_far_end_is_silent() {
        // Near-end only: nothing to correlate against, so no confident delay.
        let n = RATE * 3;
        let reference = vec![0.0f32; n];
        let near = speech_like(n, 17);
        let mut est = DelayEstimator::new(0, RATE / 2);
        let got = estimate(&mut est, &reference, &near);
        assert!(
            got.is_none(),
            "a silent far end produced a delay: {got:?} (peak {})",
            est.peak()
        );
    }

    #[test]
    fn warmup_is_not_burned_by_initial_silence() {
        // 1 s of silence (twice the warm-up), then 3 s of far-end plus echo.
        // If warm-up burned in silence, the detector would read the first real
        // echo as double-talk against a silent floor and stay frozen.
        let silence = RATE;
        let active = RATE * 3;
        let n = silence + active;
        let mut reference = vec![0.0f32; n];
        reference[silence..].copy_from_slice(&speech_like(active, 7));
        let mut path = EchoPath::room(4_800, 0.5);
        path.noise = 0.002;
        let echo = path.render(&reference, 1);
        let mut out = echo.clone();
        let mut c = candidate(path.delay);
        run_blocks(&mut c, &mut out, &reference);
        let start = n - RATE;
        let erle = erle_db(&echo[start..], &out[start..]);
        assert!(
            erle >= 20.0,
            "after initial silence ERLE {erle:.1} dB did not converge"
        );
    }

    #[test]
    fn a_large_realign_resets_and_reconverges() {
        let n = RATE * 5;
        let switch = RATE * 3;
        let reference = speech_like(n, 7);
        let (d1, d2) = (9_600usize, 4_800usize);
        let mut p1 = EchoPath::room(d1, 0.5);
        p1.noise = 0.002;
        let mut p2 = EchoPath::room(d2, 0.5);
        p2.noise = 0.002;
        let echo1 = p1.render(&reference, 1);
        let echo2 = p2.render(&reference, 1);
        let mut mic = echo1.clone();
        mic[switch..].copy_from_slice(&echo2[switch..]);
        let mut out = mic.clone();
        let mut c = candidate(d1);
        run_blocks(&mut c, &mut out[..switch], &reference[..switch]);
        c.realign(d2);
        // The shift exceeds the tap span: filter, hold and floor reset, the
        // full warm-up re-arms, and history fits the new window.
        assert!(c.w.iter().all(|&v| v == 0.0), "weights not reset");
        assert_eq!(c.hold, 0);
        assert_eq!(c.floor, 0.0);
        assert_eq!(c.warmup_left, WARMUP_SAMPLES);
        assert_eq!(c.live_active, 0, "settle count not reset by realign");
        assert!(!c.detector_armed, "detector not disarmed by realign");
        assert!(
            c.hist.len() <= d2 + TAPS + 1,
            "hist {} exceeds keep {}",
            c.hist.len(),
            d2 + TAPS + 1
        );
        run_blocks(&mut c, &mut out[switch..], &reference[switch..]);
        let start = n - RATE;
        let erle = erle_db(&echo2[start..], &out[start..]);
        assert!(
            erle >= 20.0,
            "after realign ERLE {erle:.1} dB did not reconverge"
        );
    }

    #[test]
    fn non_finite_input_is_sanitized_before_the_filter() {
        let n = RATE / 2;
        let mut reference = speech_like(n, 7);
        let mut mic = speech_like(n, 99);
        for i in (0..n).step_by(3) {
            reference[i] = f32::NAN;
        }
        for i in (0..n).step_by(5) {
            mic[i] = f32::INFINITY;
        }
        for i in (0..n).step_by(7) {
            mic[i] = f32::NEG_INFINITY;
        }
        let mut out = mic.clone();
        let mut c = candidate(4_800);
        run_blocks(&mut c, &mut out, &reference);
        assert!(
            out.iter().all(|s| s.is_finite()),
            "a non-finite sample reached the output"
        );
        assert!(
            c.w.iter().all(|v| v.is_finite()),
            "a non-finite weight reached the filter"
        );
        assert!(c.floor.is_finite(), "the residual floor went non-finite");

        let mut est = DelayEstimator::new(0, RATE / 2);
        est.push(&reference, &mic);
        assert!(est.peak().is_finite(), "the estimator peak went non-finite");
    }

    #[test]
    fn the_estimator_finds_a_phase_inverted_echo() {
        let delay = RATE * 120 / 1000;
        let n = RATE * 3;
        let reference = speech_like(n, 11);
        let mut capture = vec![0.0f32; n];
        for t in delay..n {
            capture[t] = -0.8 * reference[t - delay];
        }
        let mut est = DelayEstimator::new(0, RATE / 2);
        let got = estimate(&mut est, &reference, &capture)
            .unwrap_or_else(|| panic!("no delay found (peak {})", est.peak()));
        assert_eq!(got, delay, "phase-inverted echo locked the wrong lag");
        assert!(
            est.peak() > 0.5,
            "phase-inverted peak {} is not a magnitude near 1",
            est.peak()
        );
    }

    #[test]
    fn the_no_canceller_has_no_delay() {
        assert_eq!(NoCanceller.delay_frames(), 0);
    }
}
