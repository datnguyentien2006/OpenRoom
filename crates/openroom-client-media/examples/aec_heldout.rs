//! AEC **held-out robustness set** — written once, and **not** used to tune the
//! canceller.
//!
//! The gate's `aec_measure` example sweeps the delay over a synthetic path the
//! canceller's parameters were chosen on; this set is the *other* pile. It was
//! written after the canceller's parameters were frozen (`mu` 0.1, `dt_ratio` 9,
//! 32 taps, the fast-attack detector and its hangover) and the results are
//! reported as they fall: a case that fails the bar (`ERLE ≥ 20 dB` **and**
//! near-end preservation `≥ 20 dB`) is a **finding**, not a number to be tuned
//! away. If the canceller is ever retuned, this set is stale by definition: log
//! the retune, then write a *new* held-out set.
//!
//! Run it for the receipt:
//!
//! ```text
//! cargo run --release -p openroom-client-media --example aec_heldout
//! ```
//!
//! Each case aligns the canceller to the **true delay at t = 0** (the value the
//! send path would know when the call starts), never to the delay the estimator
//! would report — so the numbers isolate the *canceller's* robustness, and the
//! estimator's own tracking is tested separately in `crate::aec`'s unit tests.
//!
//! The cases: a delay jump mid-run (+50 and −50 ms); ±100 ppm clock drift between
//! the render and capture clocks; echo tails of 128 ms and 200 ms; a speech-like
//! far end alongside noise; a soft-clipping nonlinearity in the echo path; a gain
//! change; a far-end-silence segment; near-end only; and double-talk at three
//! level ratios.

use openroom_client_media::aec::{
    EchoCanceller, Nlms, NoCanceller, erle_db, near_preservation_db, speech_like,
};

const RATE: usize = 48_000;
const BLOCK: usize = 960;
/// The directive's bar.
const BAR: f32 = 20.0;
/// The canceller's frozen parameters (ADR-0030).
const TAPS: usize = 32;
const MU: f32 = 0.1;
const DT_RATIO: f32 = 9.0;

fn ms(v: usize) -> usize {
    RATE * v / 1000
}

/// The six-tap room tail the gate's measurement uses.
const ROOM6: [f32; 6] = [1.0, 0.5, 0.25, 0.12, 0.06, 0.03];

/// An exponentially-decaying tail of `len` taps with time constant `tau_ms` — the
/// long reverberation the 128 ms and 200 ms cases model.
fn decay_tail(len: usize, tau_ms: f32) -> Vec<f32> {
    (0..len)
        .map(|k| {
            let t_ms = k as f32 * 1000.0 / RATE as f32;
            (-t_ms / tau_ms).exp()
        })
        .collect()
}

/// A deterministic uniform noise source, same shape as `crate::aec`'s.
fn noise(n: usize, seed: u64, sd: f32) -> Vec<f32> {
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

/// Convolve `reference` with `tail` at a **time-varying** delay (frames), scaled
/// by a time-varying gain. `delay_at(t)` and `gain_at(t)` are the path at sample
/// `t`, so a jump, a drift and a gain change are all the same code path.
fn render(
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

/// A soft-clipping nonlinearity, normalized so the peak gain stays near 1: the
/// "cheap speaker" the linear canceller cannot model.
fn soft_clip(x: f32, k: f32) -> f32 {
    (k * x).tanh() / k
}

struct Case {
    name: String,
    reference: Vec<f32>,
    /// What the microphone hears when the near end is silent (echo + noise).
    echo_only: Vec<f32>,
    /// The near end, nonzero only inside `double_talk`.
    near: Vec<f32>,
    double_talk: core::ops::Range<usize>,
    /// Frames ignored before scoring (convergence).
    skip: usize,
    /// The delay the canceller is aligned to.
    delay: usize,
    taps: usize,
    note: String,
}

impl Case {
    fn run(&self) -> Result<Row, String> {
        // mic = echo_only + near (in the double-talk window).
        let mut mic = self.echo_only.clone();
        for t in self.double_talk.clone() {
            if t < mic.len() {
                mic[t] += self.near[t];
            }
        }
        let mut out = mic.clone();
        let mut c = Nlms::new(self.delay, self.taps)
            .with_mu(MU)
            .with_double_talk_ratio(DT_RATIO);
        let mut i = 0;
        while i < out.len() {
            let j = (i + BLOCK).min(out.len());
            c.process(&mut out[i..j], &self.reference[i..j]);
            i = j;
        }

        let erle_end = self.double_talk.start.min(out.len());
        let e_start = self.skip.min(erle_end);
        let erle = if erle_end > e_start {
            Some(erle_db(
                &self.echo_only[e_start..erle_end],
                &out[e_start..erle_end],
            ))
        } else {
            None
        };

        let d_start = self.double_talk.start.max(self.skip).min(out.len());
        let d_end = self.double_talk.end.min(out.len());
        let pres = if d_end > d_start {
            Some(near_preservation_db(
                &self.near[d_start..d_end],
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
        Ok(Row {
            name: self.name.clone(),
            erle,
            pres,
            pass,
            note: self.note.clone(),
        })
    }
}

struct Row {
    name: String,
    erle: Option<f32>,
    pres: Option<f32>,
    pass: bool,
    note: String,
}

/// A scene's reusable pieces.
fn scene(secs: usize, seed: u64, noise_sd: f32, near_sd: f32) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let n = RATE * secs;
    let reference = speech_like(n, seed);
    let noise = noise(n, seed ^ 0x9e37, noise_sd);
    let near = speech_like(n, seed ^ 0x51ed);
    let near: Vec<f32> = near.iter().map(|&x| x * near_sd).collect();
    (reference, noise, near)
}

fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(x, y)| x + y).collect()
}

fn main() {
    let mut rows: Vec<Row> = Vec::new();

    // -- the control: the shape the bar was measured on ----------------------
    {
        let (reference, noise, near) = scene(4, 1, 0.002, 0.3);
        let echo = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        let echo_only = add(&echo, &noise);
        rows.push(
            Case {
                name: "control 60 ms, 6-tap, noise 0.002".into(),
                reference,
                echo_only,
                near,
                double_talk: ms(2600)..ms(4000),
                skip: ms(500),
                delay: ms(60),
                taps: TAPS,
                note: "the bar was cleared here; a regression shows first".into(),
            }
            .run()
            .unwrap(),
        );
    }

    // -- a delay jump mid-run, +50 ms and -50 ms -----------------------------
    for (name, d1, d2) in [
        ("delay jump +50 ms (110->160)", 110usize, 160usize),
        ("delay jump -50 ms (160->110)", 160usize, 110usize),
    ] {
        let (reference, noise, near) = scene(6, 2, 0.002, 0.3);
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
        let echo_only = add(&echo, &noise);
        // Scored on the post-jump echo-only window: the filter is aligned to d1.
        rows.push(
            Case {
                name: name.to_string(),
                reference,
                echo_only,
                near,
                double_talk: ms(5000)..ms(6000),
                skip: ms(4400),
                delay: ms(d1),
                taps: TAPS,
                note: format!("filter fixed at {d1} ms; echo moves to {d2} ms at 3 s"),
            }
            .run()
            .unwrap(),
        );
    }

    // -- +-100 ppm clock drift between render and capture --------------------
    for (name, ppm) in [
        ("clock drift +100 ppm", 100i64),
        ("clock drift -100 ppm", -100i64),
    ] {
        let (reference, noise, near) = scene(20, 3, 0.002, 0.3);
        // The echo's delay walks by ppm * t.
        let d0 = ms(60) as f64;
        let echo = render(
            &reference,
            &ROOM6,
            move |t| (d0 + (t as f64) * (ppm as f64) * 1e-6) as f32,
            |_| 0.5,
        );
        let echo_only = add(&echo, &noise);
        let drift_ms = 20_000f64 * ppm as f64 * 1e-6;
        rows.push(
            Case {
                name: name.to_string(),
                reference,
                echo_only,
                near,
                double_talk: ms(18_000)..ms(20_000),
                skip: ms(1000),
                delay: ms(60),
                taps: TAPS,
                note: format!("{drift_ms:.1} ms of walk over 20 s; filter fixed at 60 ms"),
            }
            .run()
            .unwrap(),
        );
    }

    // -- echo tails of 128 ms and 200 ms, at 32 taps and matched taps --------
    for tail_ms in [128usize, 200] {
        let (reference, noise, near) = scene(4, 4, 0.002, 0.3);
        let tail = decay_tail(ms(tail_ms), 40.0);
        let echo = render(&reference, &tail, |_| ms(60) as f32, |_| 0.5);
        let echo_only = add(&echo, &noise);
        for taps in [TAPS, ms(tail_ms)] {
            rows.push(
                Case {
                    name: format!("tail {tail_ms} ms @ {taps} taps"),
                    reference: reference.clone(),
                    echo_only: echo_only.clone(),
                    near: near.clone(),
                    double_talk: ms(2600)..ms(4000),
                    skip: ms(500),
                    delay: ms(60),
                    taps,
                    note: if taps == TAPS {
                        "the frozen 32-tap config".into()
                    } else {
                        format!("taps widened to the tail ({tail_ms} ms)")
                    },
                }
                .run()
                .unwrap(),
            );
        }
    }

    // -- a soft-clipping nonlinearity in the echo path -----------------------
    {
        let (reference, noise, near) = scene(4, 5, 0.002, 0.3);
        let linear = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        let clipped: Vec<f32> = linear.iter().map(|&x| soft_clip(x, 3.0)).collect();
        let echo_only = add(&clipped, &noise);
        rows.push(
            Case {
                name: "soft clip k=3 in the echo path".into(),
                reference,
                echo_only,
                near,
                double_talk: ms(2600)..ms(4000),
                skip: ms(500),
                delay: ms(60),
                taps: TAPS,
                note: "a linear filter cannot model the harmonics".into(),
            }
            .run()
            .unwrap(),
        );
    }

    // -- a gain change mid-run (+6 dB) ---------------------------------------
    {
        let (reference, noise, near) = scene(4, 6, 0.002, 0.3);
        let echo = render(
            &reference,
            &ROOM6,
            |_| ms(60) as f32,
            |t| if t < ms(1500) { 0.5 } else { 1.0 },
        );
        let echo_only = add(&echo, &noise);
        rows.push(
            Case {
                name: "gain change 0.5 -> 1.0 at 1.5 s".into(),
                reference,
                echo_only,
                near,
                double_talk: ms(2600)..ms(4000),
                skip: ms(500),
                delay: ms(60),
                taps: TAPS,
                note: "+6 dB; NLMS re-adapts the gain".into(),
            }
            .run()
            .unwrap(),
        );
    }

    // -- a far-end-silence segment, then double-talk -------------------------
    {
        let (mut reference, noise, near) = scene(4, 7, 0.002, 0.3);
        for s in reference.iter_mut().take(ms(1800)).skip(ms(1000)) {
            *s = 0.0;
        }
        let echo = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        let echo_only = add(&echo, &noise);
        rows.push(
            Case {
                name: "far-end silence 1.0-1.8 s".into(),
                reference,
                echo_only,
                near,
                double_talk: ms(2600)..ms(4000),
                skip: ms(1900),
                delay: ms(60),
                taps: TAPS,
                note: "ERLE scored after the gap; the gap itself must not inject energy".into(),
            }
            .run()
            .unwrap(),
        );
    }

    // -- near-end only (no far end at all) -----------------------------------
    {
        let (reference, noise, near) = scene(3, 8, 0.002, 0.3);
        let echo = vec![0.0f32; reference.len()];
        let echo_only = add(&echo, &noise);
        rows.push(
            Case {
                name: "near-end only (far end silent)".into(),
                reference,
                echo_only,
                near,
                double_talk: ms(500)..ms(3000),
                skip: ms(500),
                delay: ms(60),
                taps: TAPS,
                note: "ERLE is N/A (no echo); preservation is the metric".into(),
            }
            .run()
            .unwrap(),
        );
    }

    // -- double-talk at several level ratios ---------------------------------
    for db in [0i32, -6, -12] {
        let ratio = 10f32.powf(db as f32 / 20.0);
        let (reference, noise, near) = scene(4, 9, 0.002, 0.3 * ratio);
        let echo = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        let echo_only = add(&echo, &noise);
        rows.push(
            Case {
                name: format!("double-talk {db:+} dB near vs control"),
                reference,
                echo_only,
                near,
                double_talk: ms(2600)..ms(4000),
                skip: ms(500),
                delay: ms(60),
                taps: TAPS,
                note: "preservation over the double-talk window".into(),
            }
            .run()
            .unwrap(),
        );
    }

    // -- the headset-only control, for the record ----------------------------
    {
        let (reference, noise, near) = scene(4, 10, 0.002, 0.3);
        let echo = render(&reference, &ROOM6, |_| ms(60) as f32, |_| 0.5);
        let echo_only = add(&echo, &noise);
        let mut mic = echo_only.clone();
        for t in ms(2600)..ms(4000) {
            mic[t] += near[t];
        }
        let mut c = NoCanceller;
        let mut out = mic.clone();
        let mut i = 0;
        while i < out.len() {
            let j = (i + BLOCK).min(out.len());
            c.process(&mut out[i..j], &reference[i..j]);
            i = j;
        }
        let erle = erle_db(&echo_only[ms(500)..ms(2600)], &out[ms(500)..ms(2600)]);
        let pres = near_preservation_db(&near[ms(2600)..ms(4000)], &out[ms(2600)..ms(4000)]);
        rows.push(Row {
            name: "headset-only control".into(),
            erle: Some(erle),
            pres: Some(pres),
            pass: false,
            note: "removes nothing, by construction (~0 dB ERLE)".into(),
        });
    }

    // -- print, and say which fail the bar ----------------------------------
    println!("AEC held-out robustness set — bar ERLE >= {BAR} dB and preservation >= {BAR} dB");
    println!(
        "Nlms frozen params: taps={TAPS} mu={MU} dt_ratio={DT_RATIO}; aligned to true t=0 delay"
    );
    println!();
    println!(
        "{:<42} {:>10} {:>14} {:>6}",
        "case", "ERLE dB", "preserve dB", "verdict"
    );
    println!("{}", "-".repeat(76));
    let mut failed = Vec::new();
    for r in &rows {
        let e = r
            .erle
            .map(|v| format!("{v:.1}"))
            .unwrap_or_else(|| "n/a".into());
        let p = r
            .pres
            .map(|v| format!("{v:.1}"))
            .unwrap_or_else(|| "n/a".into());
        let v = if r.name.starts_with("headset-only") {
            "control"
        } else if r.pass {
            "PASS"
        } else {
            failed.push(r.name.clone());
            "FAIL"
        };
        println!("{:<42} {:>10} {:>14} {:>6}", r.name, e, p, v);
    }
    println!();
    println!("notes:");
    for r in &rows {
        println!("  {:<42} {}", r.name, r.note);
    }
    println!();
    if failed.is_empty() {
        println!("every case clears the bar");
    } else {
        println!("cases that FAIL the bar ({}):", failed.len());
        for f in &failed {
            println!("  - {f}");
        }
    }
}
