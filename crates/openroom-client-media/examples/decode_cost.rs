//! What one decoded frame costs, per simulcast layer and per content.
//!
//! The meeting's CPU budget is "decode 19 streams", and the two numbers it turns
//! on are *how big* a frame is and *how hard* it is to decode. Resolution sets
//! the first; content sets the second, and the shipped fixture is a moving
//! gradient — low entropy, so it decodes optimistically. This measures the
//! client's own decoder (OpenH264, the software path) on a clip index written by
//! `web/e2e/fixtures/make-video.mjs`: one access unit per entry, sliced out of
//! the Annex-B stream by `offset`/`size`.
//!
//! Three questions, one run each:
//!
//!   decode_cost spikes/s6-load/assets/video-q.json       # the low layer
//!   decode_cost spikes/s6-load/assets/video-h.json       # the high layer
//!   decode_cost spikes/s6-load/assets/video-he.json      # high entropy
//!
//! `--streams N` decodes N independent copies of the clip through N decoders
//! (one per participant, as the pipeline holds them), interleaved unit by unit,
//! and `--repeat R` re-runs the whole thing R times. CPU is read from
//! `/proc/self/schedstat` when it exists — the same reading the app's budget
//! probe uses — and falls back to wall time where `/proc` is absent.
//!
//! Run it by hand; it is not part of the gate:
//!
//! ```text
//! cargo run --release -p openroom-client-media --example decode_cost -- <clip.json> [--streams N] [--repeat R]
//! ```

use std::time::Instant;

use openroom_client_media::decode::{OpenH264, VideoDecoder};

/// `se.sum_exec_runtime` from `/proc/self/schedstat`, in nanoseconds. `None` on
/// a host without `/proc`, where the caller reports wall time instead.
fn cpu_ns() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/self/schedstat").ok()?;
    raw.split_whitespace().next()?.parse().ok()
}

struct Clip {
    bytes: Vec<u8>,
    frames: Vec<(usize, usize)>,
    width: u64,
    height: u64,
}

fn load(path: &str) -> Result<Clip, String> {
    let index: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let stream = index["stream"]
        .as_str()
        .ok_or("clip index has no \"stream\"")?;
    let dir = std::path::Path::new(path)
        .parent()
        .ok_or("clip path has no directory")?;
    let bytes = std::fs::read(dir.join(stream)).map_err(|e| format!("{stream}: {e}"))?;
    let mut frames = Vec::new();
    for f in index["frames"]
        .as_array()
        .ok_or("clip index has no \"frames\"")?
    {
        let offset = f["offset"].as_u64().ok_or("frame has no offset")? as usize;
        let size = f["size"].as_u64().ok_or("frame has no size")? as usize;
        frames.push((offset, size));
    }
    if frames.is_empty() {
        return Err(format!("{path}: no frames"));
    }
    Ok(Clip {
        bytes,
        frames,
        width: index["width"].as_u64().unwrap_or(0),
        height: index["height"].as_u64().unwrap_or(0),
    })
}

/// One pass: `streams` decoders interleaved unit by unit over the clip. Returns
/// `(seconds, decoded frames, decode errors)`.
fn once(clip: &Clip, streams: usize) -> (f64, u64, u64) {
    let mut decoders: Vec<OpenH264> = (0..streams)
        .map(|_| OpenH264::new().expect("decoder"))
        .collect();
    let mut decoded = 0u64;
    let mut errors = 0u64;

    let cpu0 = cpu_ns();
    let wall0 = Instant::now();
    for (offset, size) in &clip.frames {
        let au = &clip.bytes[*offset..*offset + *size];
        for dec in decoders.iter_mut() {
            match dec.decode(au) {
                Ok(Some(_)) => decoded += 1,
                Ok(None) => {}
                Err(_) => errors += 1,
            }
        }
    }
    let seconds = match (cpu_ns(), cpu0) {
        (Some(end), Some(start)) => (end - start) as f64 / 1e9,
        _ => wall0.elapsed().as_secs_f64(),
    };
    (seconds, decoded, errors)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first().cloned() else {
        eprintln!("usage: decode_cost <clip.json> [--streams N] [--repeat R]");
        std::process::exit(2);
    };
    let mut streams = 1usize;
    let mut repeat = 3usize;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--streams" => {
                streams = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(1);
                i += 2;
            }
            "--repeat" => {
                repeat = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(3);
                i += 2;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let clip = match load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    // One warm-up pass so the numbers measure decode, not first-call setup.
    let (_, _, _) = once(&clip, streams);

    let mut best_seconds = f64::INFINITY;
    let mut decoded = 0u64;
    let mut errors = 0u64;
    for _ in 0..repeat {
        let (seconds, this_decoded, this_errors) = once(&clip, streams);
        best_seconds = best_seconds.min(seconds);
        decoded = this_decoded;
        errors = this_errors;
    }

    let frames_per_pass = decoded as f64;
    let per_frame_ms = best_seconds * 1000.0 / frames_per_pass;
    let fps = frames_per_pass / best_seconds;
    let bytes = clip
        .frames
        .iter()
        .map(|(_, size)| *size as u64)
        .sum::<u64>();
    let source = if cpu_ns().is_some() {
        "cpu"
    } else {
        "wall (no /proc)"
    };
    println!(
        "{}: {}x{}, {} units, {} KiB, {} stream(s) x {} pass(es)",
        path,
        clip.width,
        clip.height,
        clip.frames.len(),
        bytes / 1024,
        streams,
        repeat,
    );
    // `decoded` is streams x clip frames, so per_frame_ms is the cost of one
    // stream's frame — the number a meeting multiplies by its stream count.
    println!(
        "  {per_frame_ms:.3} ms/frame ({source}), {fps:.1} frames/s aggregate, \
         best {best_seconds:.3} s/pass, {errors} decode errors",
    );
    println!(
        "  19 streams at 30 fps would cost {:.2} cores",
        19.0 * 30.0 * per_frame_ms / 1000.0,
    );
}
