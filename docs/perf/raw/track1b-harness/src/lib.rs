//! Shared signals, cases and scoring for the Track 1B AEC harness.
//!
//! The cases are a **port** of `crates/zoom-client-media/examples/aec_heldout.rs`
//! (the receipt `docs/perf/raw/m3-aec-heldout-2026-11-23.txt`): the same six-tap
//! room, the same `speech_like` reference, the same near end, the same windows and
//! the same bar (`ERLE >= 20 dB` **and** near-end preservation `>= 20 dB`). Keeping
//! them identical in signal, timing and windows is the point: the candidate numbers
//! are only comparable to the frozen `Nlms` receipt if the input is the same.
//!
//! Three differences, all forced by AEC3 and stated in the receipt:
//!   * AEC3 has a fixed filter length, so the "32 taps vs matched taps" pair
//!     collapses to one row per tail. There is no tap count to widen.
//!   * `NoCanceller` is not run (it is the crate's baseline, already in the M3
//!     receipt); these bins measure candidate cancellers.
//!   * The reference drives 960-sample (20 ms) blocks; the APM and the AEC3 nodes
//!     take 480-sample (10 ms) frames, so [`FRAME`] is 480 here. Signals, windows
//!     and the bar are unchanged; the block size is not.
//!
//! Research only: this crate is detached from the Zoom-Rust workspace.

use std::ops::Range;

pub const RATE: usize = 48_000;
/// 10 ms at 48 kHz: one frame for both sonora's APM and aec3's nodes.
pub const FRAME: usize = 480;
/// The M3 bar, both halves.
pub const BAR: f32 = 20.0;

/// The six-tap room tail the gate's measurement uses.
pub const ROOM6: [f32; 6] = [1.0, 0.5, 0.25, 0.12, 0.06, 0.03];

pub fn ms(v: usize) -> usize {
    RATE * v / 1000
}

/// An exponentially-decaying tail of `len` taps with time constant `tau_ms`.
pub fn decay_tail(len: usize, tau_ms: f32) -> Vec<f32> {
    (0..len)
        .map(|k| {
            let t_ms = k as f32 * 1000.0 / RATE as f32;
            (-t_ms / tau_ms).exp()
        })
        .collect()
}

/// Deterministic uniform noise, identical to `crate::aec`'s generator.
pub fn noise(n: usize, seed: u64, sd: f32) -> Vec<f32> {
    let mut s = seed
        .wrapping_mul(2862933555777941757)
        .wrapping_add(3037000493);
    (0..n)
        .map(|_| {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            let v = (s.wrapping_mul(0x2545F4914F6CDD1D) >> 40) as f32 / (1u32 << 24) as f32;
            (v * 2.0 - 1.0) * sd
        })
        .collect()
}

/// Convolve `reference` with `tail` at a time-varying delay and gain.
pub fn render(
    reference: &[f32],
    tail: &[f32],
    delay_at: impl Fn(usize) -> f32,
    gain_at: impl Fn(usize) -> f32,
) -> Vec<f32> {
    let n = reference.len();
    let mut out = vec![0.0f32; n];
    for (t, slot) in out.iter_mut().enumerate() {
        let d = delay_at(t).round() as isize;
        let mut e = 0.0f32;
        for (k, &h) in tail.iter().enumerate() {
            let idx = t as isize - d - k as isize;
            if idx >= 0 {
                e += h * reference[idx as usize];
            }
        }
        *slot = gain_at(t) * e;
    }
    out
}

/// A soft-clipping nonlinearity, normalized so the peak gain stays near 1.
pub fn soft_clip(x: f32, k: f32) -> f32 {
    (k * x).tanh() / k
}

/// The crate's speech-like excitation: shaped noise under a slow envelope.
pub fn speech_like(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed
        .wrapping_mul(2862933555777941757)
        .wrapping_add(3037000493);
    let mut out = vec![0.0f32; n];
    let mut lp = 0.0f32;
    for (t, v) in out.iter_mut().enumerate() {
        s ^= s >> 12;
        s ^= s << 25;
        s ^= s >> 27;
        let r = (s.wrapping_mul(0x2545F4914F6CDD1D) >> 40) as f32 / (1u32 << 24) as f32;
        let r = r * 2.0 - 1.0;
        lp = 0.85 * lp + 0.15 * r;
        let env = 0.5 + 0.5 * ((t as f32) * 0.0009).sin();
        *v = 0.6 * env * lp;
    }
    out
}

/// ERLE in dB between the echo-only microphone signal and the output.
pub fn erle_db(echo: &[f32], residual: &[f32]) -> f32 {
    let pe: f64 = echo.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let pr: f64 = residual.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    10.0 * (pe / pr.max(1e-300)).log10() as f32
}

/// Near-end preservation in dB: the near end's power over the output's distance
/// from it, so a silent output scores 0 dB and a perfect copy scores +inf.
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

/// A deterministic scene: `(reference, noise, near)`.
pub fn scene(
    secs: usize,
    seed: u64,
    noise_sd: f32,
    near_sd: f32,
) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let n = RATE * secs;
    let reference = speech_like(n, seed);
    let nz = noise(n, seed ^ 0x9e37, noise_sd);
    let near: Vec<f32> = speech_like(n, seed ^ 0x51ed)
        .iter()
        .map(|&x| x * near_sd)
        .collect();
    (reference, nz, near)
}

pub fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(x, y)| x + y).collect()
}

pub fn rms(v: &[f32]) -> f32 {
    let p: f64 = v.iter().map(|&x| (x as f64) * (x as f64)).sum();
    (p / (v.len().max(1) as f64)).sqrt() as f32
}

pub struct Case {
    pub name: String,
    pub reference: Vec<f32>,
    /// What the microphone hears when the near end is silent (echo + noise).
    pub echo_only: Vec<f32>,
    /// The near end, nonzero only inside `double_talk`.
    pub near: Vec<f32>,
    pub double_talk: Range<usize>,
    /// Samples ignored before scoring (convergence).
    pub skip: usize,
    /// The delay the canceller is aligned to, in samples.
    pub delay: usize,
    pub note: String,
}

impl Case {
    /// The delay the canceller is told, in integer milliseconds.
    pub fn delay_ms(&self) -> i32 {
        (self.delay * 1000 / RATE) as i32
    }

    /// The microphone signal: echo + noise, plus the near end during double-talk.
    pub fn mic(&self) -> Vec<f32> {
        let mut mic = self.echo_only.clone();
        for t in self.double_talk.clone() {
            if t < mic.len() {
                mic[t] += self.near[t];
            }
        }
        mic
    }
}

pub struct Row {
    pub name: String,
    pub erle: Option<f32>,
    pub pres: Option<f32>,
    pub pass: bool,
    pub note: String,
    pub dt_out_rms: f32,
    pub dt_near_rms: f32,
    pub dt_mic_rms: f32,
}

/// Run frames of `reference` / `mic` through `process`, one `FRAME` at a time.
/// `process` gets the render and capture frame and returns the capture output.
pub fn drive_raw<F>(reference: &[f32], mic: &[f32], mut process: F) -> Vec<f32>
where
    F: FnMut(&[f32], &[f32]) -> Vec<f32>,
{
    let mut out = Vec::with_capacity(mic.len());
    let mut i = 0;
    while i < mic.len() {
        let j = (i + FRAME).min(mic.len());
        let n = j - i;
        let mut rbuf = [0.0f32; FRAME];
        let mut cbuf = [0.0f32; FRAME];
        rbuf[..n].copy_from_slice(&reference[i..j]);
        cbuf[..n].copy_from_slice(&mic[i..j]);
        let produced = process(&rbuf, &cbuf);
        out.extend_from_slice(&produced[..n]);
        i = j;
    }
    out
}

/// Drive a [`Case`] through `process` with its own microphone mix.
pub fn drive<F>(case: &Case, process: F) -> Vec<f32>
where
    F: FnMut(&[f32], &[f32]) -> Vec<f32>,
{
    let mic = case.mic();
    drive_raw(&case.reference, &mic, process)
}

/// Score one run the same way `aec_heldout.rs` does.
pub fn score(case: &Case, out: &[f32]) -> Row {
    let mic = case.mic();
    let erle_end = case.double_talk.start.min(out.len());
    let e_start = case.skip.min(erle_end);
    let erle = if erle_end > e_start {
        Some(erle_db(
            &case.echo_only[e_start..erle_end],
            &out[e_start..erle_end],
        ))
    } else {
        None
    };

    let d_start = case.double_talk.start.max(case.skip).min(out.len());
    let d_end = case.double_talk.end.min(out.len());
    let pres = if d_end > d_start {
        Some(near_preservation_db(
            &case.near[d_start..d_end],
            &out[d_start..d_end],
        ))
    } else {
        None
    };

    let pass = match (erle, pres) {
        (Some(e), Some(p)) => e >= BAR && p >= BAR,
        (Some(e), None) => e >= BAR,
        (None, Some(p)) => p >= BAR,
        (None, None) => false,
    };

    Row {
        name: case.name.clone(),
        erle,
        pres,
        pass,
        note: case.note.clone(),
        dt_out_rms: rms(&out[d_start..d_end]),
        dt_near_rms: rms(&case.near[d_start..d_end]),
        dt_mic_rms: rms(&mic[d_start..d_end]),
    }
}

/// The held-out set: `aec_heldout.rs` with the tap pair collapsed, the
/// `NoCanceller` row omitted and the block size driven at 10 ms (see the module doc).
pub fn cases() -> Vec<Case> {
    let mut cases = Vec::new();

    {
        let (reference, nz, near) = scene(4, 1, 0.002, 0.3);
        let echo = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        cases.push(Case {
            name: "control 60 ms, 6-tap, noise 0.002".into(),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(2600)..ms(4000),
            skip: ms(500),
            delay: ms(60),
            note: "the bar was cleared here for Nlms; a regression shows first".into(),
        });
    }
    for (name, d1, d2) in [
        ("delay jump +50 ms (110->160)", 110usize, 160usize),
        ("delay jump -50 ms (160->110)", 160usize, 110usize),
    ] {
        let (reference, nz, near) = scene(6, 2, 0.002, 0.3);
        let mid = ms(3000);
        let echo = render(
            &reference,
            &ROOM6,
            move |t| {
                if t < mid {
                    ms(d1) as f32
                } else {
                    ms(d2) as f32
                }
            },
            |_| 0.5,
        );
        cases.push(Case {
            name: name.to_string(),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(5000)..ms(6000),
            skip: ms(4400),
            delay: ms(d1),
            note: format!("filter fixed at {d1} ms; echo moves to {d2} ms at 3 s"),
        });
    }
    for (name, ppm) in [
        ("clock drift +100 ppm", 100i64),
        ("clock drift -100 ppm", -100i64),
    ] {
        let (reference, nz, near) = scene(20, 3, 0.002, 0.3);
        let d0 = ms(60) as f64;
        let echo = render(
            &reference,
            &ROOM6,
            move |t| (d0 + (t as f64) * (ppm as f64) * 1e-6) as f32,
            |_| 0.5,
        );
        let drift_ms = 20_000f64 * ppm as f64 * 1e-6;
        cases.push(Case {
            name: name.to_string(),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(18_000)..ms(20_000),
            skip: ms(1000),
            delay: ms(60),
            note: format!("{drift_ms:.1} ms of walk over 20 s; filter fixed at 60 ms"),
        });
    }
    for tail_ms in [128usize, 200] {
        let (reference, nz, near) = scene(4, 4, 0.002, 0.3);
        let tail = decay_tail(ms(tail_ms), 40.0);
        let echo = render(&reference, &tail, |_| ms(60) as f32, |_| 0.5);
        cases.push(Case {
            name: format!("tail {tail_ms} ms"),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(2600)..ms(4000),
            skip: ms(500),
            delay: ms(60),
            note: "AEC3 fixed filter length".into(),
        });
    }
    {
        let (reference, nz, near) = scene(4, 5, 0.002, 0.3);
        let linear = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        let clipped: Vec<f32> = linear.iter().map(|&x| soft_clip(x, 3.0)).collect();
        cases.push(Case {
            name: "soft clip k=3 in the echo path".into(),
            reference,
            echo_only: add(&clipped, &nz),
            near,
            double_talk: ms(2600)..ms(4000),
            skip: ms(500),
            delay: ms(60),
            note: "NLMS cannot model the harmonics; AEC3 has a residual suppressor".into(),
        });
    }
    {
        let (reference, nz, near) = scene(4, 6, 0.002, 0.3);
        let echo = render(
            &reference,
            &ROOM6,
            |_| ms(60) as f32,
            |t| if t < ms(1500) { 0.5 } else { 1.0 },
        );
        cases.push(Case {
            name: "gain change 0.5 -> 1.0 at 1.5 s".into(),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(2600)..ms(4000),
            skip: ms(500),
            delay: ms(60),
            note: "+6 dB; the canceller must re-adapt".into(),
        });
    }
    {
        let (mut reference, nz, near) = scene(4, 7, 0.002, 0.3);
        for s in reference.iter_mut().take(ms(1800)).skip(ms(1000)) {
            *s = 0.0;
        }
        let echo = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        cases.push(Case {
            name: "far-end silence 1.0-1.8 s".into(),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(2600)..ms(4000),
            skip: ms(1900),
            delay: ms(60),
            note: "ERLE scored after the gap; the gap itself must not inject energy".into(),
        });
    }
    {
        let (reference, nz, near) = scene(3, 8, 0.002, 0.3);
        let echo = vec![0.0f32; reference.len()];
        cases.push(Case {
            name: "near-end only (far end silent)".into(),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(500)..ms(3000),
            skip: ms(500),
            delay: ms(60),
            note: "ERLE is N/A (no echo); preservation is the metric".into(),
        });
    }
    for db in [0i32, -6, -12] {
        let ratio = 10f32.powf(db as f32 / 20.0);
        let (reference, nz, near) = scene(4, 9, 0.002, 0.3 * ratio);
        let echo = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        cases.push(Case {
            name: format!("double-talk {db:+} dB near vs control"),
            reference,
            echo_only: add(&echo, &nz),
            near,
            double_talk: ms(2600)..ms(4000),
            skip: ms(500),
            delay: ms(60),
            note: "preservation over the double-talk window".into(),
        });
    }

    cases
}

/// Print the held-out table in the M3 receipt's layout.
pub fn print_table(engine: &str, rows: &[Row]) {
    println!("AEC held-out robustness set - {engine}");
    println!("bar ERLE >= {BAR} dB and preservation >= {BAR} dB; 48 kHz mono, 10 ms frames");
    println!();
    println!(
        "{:<42} {:>10} {:>14} {:>6}",
        "case", "ERLE dB", "preserve dB", "verdict"
    );
    println!("{}", "-".repeat(76));
    let mut failed = 0usize;
    for r in rows {
        let e = r
            .erle
            .map(|v| format!("{v:.1}"))
            .unwrap_or_else(|| "n/a".into());
        let p = r
            .pres
            .map(|v| format!("{v:.1}"))
            .unwrap_or_else(|| "n/a".into());
        let v = if r.pass {
            "PASS"
        } else {
            failed += 1;
            "FAIL"
        };
        println!("{:<42} {:>10} {:>14} {:>6}", r.name, e, p, v);
    }
    println!();
    println!(
        "{:<42} {:>10} {:>10} {:>10}",
        "case", "out_rms", "near_rms", "mic_rms"
    );
    for r in rows {
        println!(
            "{:<42} {:>10.5} {:>10.5} {:>10.5}",
            r.name, r.dt_out_rms, r.dt_near_rms, r.dt_mic_rms
        );
    }
    println!();
    println!("rows: {}   failed: {}", rows.len(), failed);
    println!();
    for r in rows {
        println!("note: {:<42} {}", r.name, r.note);
    }
}
