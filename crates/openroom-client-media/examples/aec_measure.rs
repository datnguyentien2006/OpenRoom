//! Score the echo cancellers on the directive's synthetic path.
//!
//! The M3 decision is made by *measurement*, not by preference: run this, and
//! the numbers go into ADR-0030's amendment and its receipt. One table per
//! background-noise level; each row is one delay in the directive's 50–200 ms
//! range, for the shipped headset-only canceller (the control, which must show
//! ~0 dB) and the pure-Rust NLMS candidate.
//!
//! ```text
//! cargo run -p openroom-client-media --example aec_measure
//! ```
//!
//! Metrics (see `src/aec.rs`): **ERLE** ≥ 20 dB over an echo-only window after
//! convergence, and **near-end preservation** ≥ 20 dB over a double-talk window.
//! The candidate is tuned to `taps = 32`, `mu = 0.1`, double-talk ratio `9`
//! (`Nlms::new`/`with_mu`/`with_double_talk_ratio`); the report states whatever
//! those settings actually measure, pass or fail.

use openroom_client_media::aec::{
    EchoPath, MeasureConfig, Nlms, NoCanceller, measure, speech_like,
};

const RATE: usize = 48_000;
const BLOCK: usize = 960; // 20 ms, the product's Opus frame.
const TAPS: usize = 32;
const MU: f32 = 0.1;
const DT_RATIO: f32 = 9.0;

fn main() {
    let secs = 4usize;
    let n = RATE * secs;
    let reference = speech_like(n, 7);
    let near = speech_like(n, 99);
    let double_talk = n * 2 / 3; // the last third: both ends talking
    let skip = RATE / 2; // ignore the first 0.5 s: score a converged filter

    println!("AEC measurement -- synthetic echo path, {RATE} Hz, block {BLOCK} frames");
    println!("signal {secs} s; echo path = delay + room tail [1,.5,.25,.12,.06,.03], gain 0.50;");
    println!(
        "double-talk from {:.1} s; ERLE scored {:.1}-{:.1} s; preservation over the double-talk span.",
        double_talk as f32 / RATE as f32,
        skip as f32 / RATE as f32,
        double_talk as f32 / RATE as f32
    );
    println!(
        "candidate: NLMS taps {TAPS}, mu {MU}, double-talk ratio {DT_RATIO} (fast attack, 100 ms hangover)."
    );

    for (noise, label) in [(0.002f32, "quiet room"), (0.005f32, "noisier room")] {
        println!();
        println!("== background noise sd {noise} ({label}) ==");
        println!("| delay | headset-only ERLE | NLMS ERLE | NLMS near-preservation |");
        println!("|---|---:|---:|---:|");
        for ms in [50usize, 100, 150, 200] {
            let mut path = EchoPath::room(RATE * ms / 1000, 0.5);
            path.noise = noise;

            let mut none = NoCanceller;
            let s_none = measure(
                &mut none,
                &path,
                &reference,
                &near,
                double_talk..n,
                MeasureConfig::new(BLOCK, skip, 1),
            );

            let mut nlms = Nlms::new(path.delay, TAPS)
                .with_mu(MU)
                .with_double_talk_ratio(DT_RATIO);
            let s = measure(
                &mut nlms,
                &path,
                &reference,
                &near,
                double_talk..n,
                MeasureConfig::new(BLOCK, skip, 1),
            );

            println!(
                "| {} ms | {:.1} dB | {:.1} dB | {:.1} dB |",
                ms, s_none.erle_db, s.erle_db, s.near_preservation_db
            );
        }
    }

    println!();
    println!("Bar (the directive): ERLE >= 20 dB with no near-end damage (preservation >= 20 dB).");
}
