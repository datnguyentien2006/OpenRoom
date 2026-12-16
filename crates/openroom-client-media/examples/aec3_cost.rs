//! The AEC3 canceller's per-frame cost, for the Track 1B audit receipt.
//!
//! Not part of the gate: a detached measurement the operator runs to know what
//! the `OPENROOM_AEC=aec3` opt-in costs on the send thread. AEC3's lazy initialisation
//! and convergence are allowed to run in an uncounted warm-up; the printed figure
//! is the mean over [`FRAMES`] 20 ms (960-sample) frames, each of which the
//! wrapper splits into two 480-sample blocks. Deterministic noise and a 60 ms
//! echo keep the run reproducible.

use std::hint::black_box;
use std::time::Instant;

use openroom_client_media::aec::EchoCanceller;
use openroom_client_media::aec3::Aec3Canceller;

/// One 20 ms frame at 48 kHz.
const FRAME: usize = 960;
/// Frames processed before timing (initialisation and convergence).
const WARMUP: usize = 100;
/// Frames timed.
const FRAMES: usize = 500;
/// The echo delay, 60 ms at 48 kHz.
const DELAY: usize = 2_880;

/// Deterministic noise in `[-amplitude, amplitude]` (xorshift64).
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

fn main() {
    let total = (WARMUP + FRAMES) * FRAME;
    let far = noise(total, 0x1234_5678_9abc_def1, 0.3);
    let mic_noise = noise(total, 0x0bad_c0de_1234_5678, 0.002);
    let mut mic = vec![0.0f32; total];
    for t in 0..total {
        let echo = if t >= DELAY {
            0.5 * far[t - DELAY]
        } else {
            0.0
        };
        mic[t] = echo + mic_noise[t];
    }

    let mut canceller = Aec3Canceller::new(DELAY);
    for f in 0..WARMUP {
        let i = f * FRAME;
        canceller.process(&mut mic[i..i + FRAME], &far[i..i + FRAME]);
    }

    let mut sum_us = 0u128;
    for f in WARMUP..WARMUP + FRAMES {
        let i = f * FRAME;
        let start = Instant::now();
        canceller.process(&mut mic[i..i + FRAME], &far[i..i + FRAME]);
        sum_us += start.elapsed().as_micros();
    }
    // Keep the processed output observable so the timed loop is not optimised away.
    black_box(&mic);

    let mean_us = sum_us as f64 / FRAMES as f64;
    let total_ms = sum_us as f64 / 1000.0;
    println!(
        "aec3_cost frames={FRAMES} block={FRAME} aec_us_avg={mean_us:.1} total_ms={total_ms:.1}"
    );
}
