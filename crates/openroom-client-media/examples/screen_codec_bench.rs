//! Screen-share encode/decode benchmark on deterministic crisp text.
//!
//! The screen tier's claim is *sharpness*: a shared desktop's text must still
//! read after H.264. The camera encoder's own measurements use a smooth moving
//! gradient, which is exactly the content a screen encoder is not for. This
//! example encodes the hard content instead — a light field of near-black glyphs
//! on a fixed cell grid, scrolled a few rows a frame — at both screen tiers, and
//! decodes every access unit back through the client's own decoder.
//!
//! It prints a stable, machine-readable block per tier plus a venue header, so
//! one run pastes into a receipt:
//!
//! ```text
//! cargo run --release -p openroom-client-media --example screen_codec_bench
//! ```
//!
//! It is a manual probe, not part of the gate: it has no assertions, and it
//! builds and runs the real `OpenH264Encoder::screen_encoder` and
//! `decode::OpenH264`, so its numbers are the shipped codecs', measured.
//!
//! Determinism: the source is a pure function of the frame index, the frame
//! count is fixed, and every figure is printed to a fixed precision. Only the
//! millisecond timings vary between runs, and those are the measurement.

use std::time::Instant;

use openroom_client_media::decode::{OpenH264, VideoDecoder};
use openroom_client_media::encode::{
    OpenH264Encoder, SCREEN_720P, SCREEN_720P_BPS, SCREEN_1080P, SCREEN_1080P_BPS,
    SCREEN_FPS_DEFAULT, VideoEncoder,
};
use openroom_client_media::frame::YuvFrame;

/// Four 5×7 letters as bitmaps, bit 4 the leftmost pixel — sharp, known edges
/// rather than a font crate. Same table the integration test uses.
const GLYPHS: [[u8; 7]; 4] = [
    // A
    [
        0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
    ],
    // C
    [
        0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111,
    ],
    // E
    [
        0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
    ],
    // R
    [
        0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
    ],
];

/// Glyph ink and paper, near the ends of limited range.
const INK: u8 = 16;
const PAPER: u8 = 235;

/// A 5×7 glyph inset in a 12×16 cell, so glyphs sit on a grid with gaps.
const CELL_W: usize = 12;
const CELL_H: usize = 16;
const GLYPH_W: usize = 5;
const GLYPH_H: usize = 7;

/// Rows the picture scrolls per frame.
const SCROLL_STEP: u32 = 3;

/// Frames encoded per tier.
const FRAMES: u32 = 180;

/// A deterministic crisp-text picture, shifted down by `scroll` rows. Pure.
fn crisp_text(width: u32, height: u32, scroll: u32) -> YuvFrame {
    let mut frame = YuvFrame::black(width, height);
    frame.y.fill(PAPER);

    let w = width as usize;
    let scroll = scroll as usize % CELL_H;
    for (y, row) in frame.y.chunks_mut(w).enumerate() {
        let glyph_row = (y + scroll) % CELL_H;
        if glyph_row >= GLYPH_H {
            continue;
        }
        for (x, pixel) in row.iter_mut().enumerate() {
            let gx = x % CELL_W;
            if gx >= GLYPH_W {
                continue;
            }
            let glyph = &GLYPHS[(x / CELL_W) % GLYPHS.len()];
            if (glyph[glyph_row] >> (GLYPH_W - 1 - gx)) & 1 == 1 {
                *pixel = INK;
            }
        }
    }
    frame
}

struct Tier {
    label: &'static str,
    size: (u32, u32),
    bitrate_bps: u32,
    fps: u32,
}

fn main() {
    let parallelism = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    // `TARGET` is set for build scripts, not for the crate itself, so it is
    // usually absent here and the architecture is the honest fallback.
    // `option_env!` rather than `env!`: a missing `TARGET` must not break the
    // build, and `env!` on an unset variable does.
    let triple = option_env!("TARGET").unwrap_or(std::env::consts::ARCH);

    println!("screen_codec_bench: screen-share H.264 encode/decode (Cisco OpenH264)");
    println!(
        "venue: os={} arch={} triple={} profile={} parallelism={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        triple,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        parallelism,
    );

    let tiers = [
        Tier {
            label: "1080p",
            size: SCREEN_1080P,
            bitrate_bps: SCREEN_1080P_BPS,
            fps: SCREEN_FPS_DEFAULT,
        },
        Tier {
            label: "720p",
            size: SCREEN_720P,
            bitrate_bps: SCREEN_720P_BPS,
            fps: SCREEN_FPS_DEFAULT,
        },
    ];
    for tier in &tiers {
        run(tier);
    }
}

fn run(tier: &Tier) {
    let (width, height) = tier.size;
    let mut encoder = OpenH264Encoder::screen_encoder(width, height, tier.fps, tier.bitrate_bps)
        .expect("screen encoder");
    let mut decoder = OpenH264::new().expect("decoder");

    let mut encode_ms: Vec<f64> = Vec::with_capacity(FRAMES as usize);
    let mut decode_ms: Vec<f64> = Vec::with_capacity(FRAMES as usize);
    let mut bytes_total: u64 = 0;
    let mut produced: u32 = 0;
    let mut skipped: u32 = 0;
    let mut decoded: u32 = 0;
    let mut dims_preserved = true;
    let mut opening_idr = false;
    let mut first_produced = true;
    let mut mse_sum = 0.0_f64;
    let mut mse_n: u64 = 0;

    // A PLI arrives mid-call; the layer forces the next picture to an IDR. Do it
    // at the midpoint and report that it came out as one.
    let key_index = FRAMES / 2;
    let mut key_frame = key_index;
    let mut key_idr = false;

    let started = Instant::now();
    for i in 0..FRAMES {
        let source = crisp_text(width, height, i * SCROLL_STEP);
        let force = i == key_index;

        let t0 = Instant::now();
        let encoded = encoder.encode(&source, force).expect("screen encode");
        encode_ms.push(t0.elapsed().as_secs_f64() * 1e3);

        let Some(access_unit) = encoded else {
            skipped += 1;
            continue;
        };
        produced += 1;
        bytes_total += access_unit.bytes.len() as u64;
        if first_produced {
            opening_idr = access_unit.keyframe;
            first_produced = false;
        }
        if force {
            key_frame = i;
            key_idr = access_unit.keyframe;
        }

        let t1 = Instant::now();
        let picture = decoder.decode(&access_unit.bytes).expect("decode");
        decode_ms.push(t1.elapsed().as_secs_f64() * 1e3);

        let Some(picture) = picture else { continue };
        decoded += 1;
        if (picture.width, picture.height) != (width, height) {
            dims_preserved = false;
        }
        for (&a, &b) in source.y.iter().zip(picture.y.iter()) {
            let d = f64::from(a) - f64::from(b);
            mse_sum += d * d;
        }
        mse_n += source.y.len() as u64;
    }
    let wall_s = started.elapsed().as_secs_f64();

    // PSNR of the decoded luma against the source luma, peak 255.
    let psnr_db = if mse_n == 0 {
        f64::NAN
    } else {
        let mse = mse_sum / mse_n as f64;
        if mse <= 0.0 {
            f64::INFINITY
        } else {
            10.0 * (255.0 * 255.0 / mse).log10()
        }
    };

    // Sustained rate over the wall clock this tier actually took.
    let sustained_fps = if wall_s > 0.0 {
        f64::from(produced) / wall_s
    } else {
        0.0
    };

    // Achieved bitrate over the tier's nominal media duration, which is what the
    // target bitrate is stated against.
    let media_s = f64::from(FRAMES) / f64::from(tier.fps);
    let achieved_kbps = if media_s > 0.0 {
        bytes_total as f64 * 8.0 / media_s / 1000.0
    } else {
        0.0
    };

    println!();
    println!("tier {} {}x{}:", tier.label, width, height);
    println!("  fps: {}", tier.fps);
    println!("  target_bitrate_bps: {}", tier.bitrate_bps);
    println!("  frames_requested: {FRAMES}");
    println!("  frames_encoded: {produced}");
    println!("  frames_skipped: {skipped}");
    println!("  frames_decoded: {decoded}");
    println!("  dims_preserved: {dims_preserved}");
    println!("  psnr_y_db: {psnr_db:.2}");
    println!("  encode_ms_per_frame_avg: {:.3}", mean(&encode_ms));
    println!(
        "  encode_ms_per_frame_p95: {:.3}",
        percentile(&encode_ms, 0.95)
    );
    println!("  decode_ms_per_frame_avg: {:.3}", mean(&decode_ms));
    println!(
        "  decode_ms_per_frame_p95: {:.3}",
        percentile(&decode_ms, 0.95)
    );
    println!("  sustained_fps_wall: {sustained_fps:.1}");
    println!("  run_wall_s: {wall_s:.3}");
    println!("  achieved_bitrate_kbps: {achieved_kbps:.0}");
    println!("  opening_idr: {opening_idr}");
    println!("  pli_keyframe_recovery: frame={key_frame} idr={key_idr}");
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

/// The `p`-quantile (nearest-rank) of `values`. `p` in `0.0..=1.0`.
fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = (p * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}
