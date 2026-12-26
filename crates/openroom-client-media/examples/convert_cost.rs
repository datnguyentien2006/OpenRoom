//! What the naive image path costs before the renderer sees a pixel.
//!
//! The grid hands the renderer RGBA, so every tile is a CPU walk from I420 to
//! RGBA on every frame — 25 × 640×360 pixels at 30 fps. A YUV shader would not
//! do that walk at all, so the size of this number is the upper bound on what a
//! shader could save, and it is the number the image-vs-shader decision needs
//! (docs/perf/desktop-budgets.md, docs/adr/0023).
//!
//! Run it by hand; it is not part of the gate:
//!
//! ```text
//! cargo run --release -p openroom-client-media --example convert_cost
//! ```

use std::time::Instant;

use openroom_client_media::capture::Capture;
use openroom_client_media::frame::{ColorMatrix, Nv12Frame, YuvFrame};
use openroom_client_media::synthetic::SyntheticSource;

/// One tile's picture — the high simulcast layer the grid uses (`grid::TILE_W`
/// and `grid::TILE_H` in the app crate, which cannot be imported from here).
const TILE_W: u32 = 640;
const TILE_H: u32 = 360;

fn main() {
    let mut frame = YuvFrame::black(TILE_W, TILE_H);
    // Something to convert: a gradient, so the loop cannot be optimised into a
    // memset by the compiler.
    for (i, b) in frame.y.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    for b in frame.u.iter_mut().chain(frame.v.iter_mut()) {
        *b = 128;
    }

    let frames = 60;

    // Fresh allocation per tile per frame: what `to_rgba` does today.
    let mut fresh_total = 0.0f64;
    for _ in 0..frames {
        let started = Instant::now();
        for _ in 0..25 {
            std::hint::black_box(frame.to_rgba());
        }
        fresh_total += started.elapsed().as_secs_f64() * 1000.0;
    }
    println!(
        "25 tiles, fresh Vec per tile: {:.2} ms/frame",
        fresh_total / frames as f64
    );

    // Reused buffer: the cheapest a CPU converter can be.
    let mut out = Vec::with_capacity((TILE_W * TILE_H * 4) as usize);
    let mut reuse_total = 0.0f64;
    for _ in 0..frames {
        let started = Instant::now();
        for _ in 0..25 {
            frame.to_rgba_into(&mut out);
            std::hint::black_box(&out);
        }
        reuse_total += started.elapsed().as_secs_f64() * 1000.0;
    }
    println!(
        "25 tiles, reused buffer:      {:.2} ms/frame",
        reuse_total / frames as f64
    );

    // NV12 (the hardware decoder's output shape) into a reused RGBA buffer:
    // the reference path `Nv12Frame::to_rgba_into` measures, with no fresh
    // allocation per tile. The product renderer samples NV12 on the GPU.
    let nv12 = Nv12Frame::black(TILE_W, TILE_H);
    let mut nv12_out = Vec::with_capacity((TILE_W * TILE_H * 4) as usize);
    let mut nv12_total = 0.0f64;
    for _ in 0..frames {
        let started = Instant::now();
        for _ in 0..25 {
            nv12.to_rgba_into(&mut nv12_out, ColorMatrix::default());
            std::hint::black_box(&nv12_out);
        }
        nv12_total += started.elapsed().as_secs_f64() * 1000.0;
    }
    println!(
        "25 tiles, NV12 reused buffer: {:.2} ms/frame",
        nv12_total / frames as f64
    );

    // The grid's other per-frame cost: making the 25 synthetic frames. It is part
    // of the M1 number and part of no real pipeline — a decoder produces frames
    // on a worker and the render loop only consumes them — so the split decides
    // how much of a grid frame the budget is actually measuring.
    let mut sources: Vec<SyntheticSource> = (0..25)
        .map(|i| SyntheticSource::new(TILE_W, TILE_H, 30, i as u32 + 1))
        .collect();
    let mut gen_total = 0.0f64;
    for f in 0..frames {
        let started = Instant::now();
        let now = std::time::Duration::from_secs_f64(f as f64 / 30.0);
        for source in &mut sources {
            std::hint::black_box(source.frame(now));
        }
        gen_total += started.elapsed().as_secs_f64() * 1000.0;
    }
    println!(
        "25 tiles, generate I420:      {:.2} ms/frame",
        gen_total / frames as f64
    );

    // How much data that is, which is the other half of the shader argument:
    // I420 is 1.5 bytes per pixel, RGBA 4.
    let rgba = 25.0 * f64::from(TILE_W * TILE_H * 4) / 1_000_000.0;
    let i420 = 25.0 * f64::from(TILE_W * TILE_H) * 1.5 / 1_000_000.0;
    println!("upload per frame: RGBA {rgba:.1} MB, I420 {i420:.1} MB");

    // Where the time goes: the buffer has to exist before it can be written,
    // and `resize` memsets it. Measuring that alone separates allocation and
    // memory traffic from the colour arithmetic.
    let bytes = (TILE_W * TILE_H * 4) as usize;
    let mut alloc_total = 0.0f64;
    for _ in 0..frames {
        let started = Instant::now();
        for _ in 0..25 {
            let mut buf = Vec::new();
            buf.resize(bytes, 255);
            std::hint::black_box(&buf);
        }
        alloc_total += started.elapsed().as_secs_f64() * 1000.0;
    }
    println!(
        "25 tiles, allocate + memset:  {:.2} ms/frame",
        alloc_total / frames as f64
    );

    // The floor: touch the same bytes with no colour maths at all.
    let mut copy_total = 0.0f64;
    for _ in 0..frames {
        let started = Instant::now();
        for _ in 0..25 {
            let mut buf = Vec::with_capacity(bytes);
            let src = &frame.y;
            for chunk in src.as_chunks::<4>().0 {
                buf.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            std::hint::black_box(&buf);
        }
        copy_total += started.elapsed().as_secs_f64() * 1000.0;
    }
    println!(
        "25 tiles, copy-through floor: {:.2} ms/frame",
        copy_total / frames as f64
    );
}
