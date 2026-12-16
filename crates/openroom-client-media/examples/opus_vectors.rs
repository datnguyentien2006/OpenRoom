//! The RFC 8251 conformance decode, driven by `scripts/opus-conformance.sh`.
//!
//! The record mode's "offline reference" is this same decoder
//! ([`openroom_client_media::audio::OpusPure`]); comparing a stage tap against it
//! can therefore never expose a *decoder* defect — both sides would be wrong
//! together. The published vectors can: they ship the official reference
//! decodes, and the comparison is the one the Opus sources use themselves
//! (`src/opus_compare.c`, invoked as `tests/run_vectors.sh` does).
//!
//! Input is the `opus_demo` container, which is a sequence of records: a 4-byte
//! big-endian payload length, a 4-byte big-endian encoder final range, then the
//! payload. The 48 kHz output is written as interleaved 16-bit little-endian,
//! the `.sw` shape `opus_compare` reads, once per channel count because
//! `run_vectors.sh` tests each vector decoded both as mono and as stereo.
//!
//! ```text
//! cargo run --release -p openroom-client-media --example opus_vectors -- <vec dir> <out dir>
//! ```

use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use openroom_client_media::audio::{AudioDecoder, OPUS_RATE, OpusPure, Pcm};

/// The payloads of an `opus_demo` container, in order. A trailing record that is
/// short is reported rather than silently dropped, because a truncated vector
/// would look like a decoder failure.
fn payloads(bytes: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        i += 8; // length + the encoder's final range, which a decode does not need
        if i + len > bytes.len() {
            return Err(format!(
                "record {len} bytes at offset {} but only {} remain",
                i,
                bytes.len() - i
            ));
        }
        out.push(&bytes[i..i + len]);
        i += len;
    }
    if i != bytes.len() {
        return Err(format!("{} trailing bytes", bytes.len() - i));
    }
    Ok(out)
}

/// `lrintf(x * 32768)` clamped, the conversion `opus_demo` writes with. f32
/// decoders ring slightly past 1.0, which is exactly what the clamp is for.
fn to_s16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&x| (x * 32768.0).clamp(-32768.0, 32767.0).round() as i16)
        .collect()
}

/// Decode every packet at `channels` and return the interleaved samples plus the
/// count of packets the decoder rejected.
fn decode_all(packets: &[&[u8]], channels: u16) -> Result<(Vec<i16>, usize), String> {
    let mut dec = OpusPure::new(OPUS_RATE, channels)
        .map_err(|e| format!("decoder {OPUS_RATE} Hz/{channels} ch: {e}"))?;
    let mut pcm = Pcm::new(OPUS_RATE, channels);
    let mut out = Vec::new();
    let mut rejected = 0usize;
    for (n, packet) in packets.iter().enumerate() {
        match dec.decode(packet, &mut pcm) {
            Ok(_) => out.extend_from_slice(&to_s16(&pcm.samples)),
            Err(e) => {
                rejected += 1;
                if rejected <= 3 {
                    eprintln!("    packet {n}: {e}");
                }
            }
        }
    }
    Ok((out, rejected))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: opus_vectors <vector dir> <out dir>");
        std::process::exit(2);
    }
    let vec_dir = Path::new(&args[0]);
    let out_dir = Path::new(&args[1]);
    if let Err(e) = fs::create_dir_all(out_dir) {
        eprintln!("{}: {e}", out_dir.display());
        std::process::exit(1);
    }

    let mut bits: Vec<_> = match fs::read_dir(vec_dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "bit"))
            .collect(),
        Err(e) => {
            eprintln!("{}: {e}", vec_dir.display());
            std::process::exit(1);
        }
    };
    if bits.is_empty() {
        eprintln!("{}: no .bit files", vec_dir.display());
        std::process::exit(1);
    }
    bits.sort();

    let mut failures = 0usize;
    for path in &bits {
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let bytes = fs::read(path).unwrap_or_default();
        let packets = match payloads(&bytes) {
            Ok(p) => p,
            Err(e) => {
                println!("{stem}: container: {e}");
                failures += 1;
                continue;
            }
        };
        let mut line = format!("{stem}: {} packets", packets.len());
        for (channels, suffix) in [(1u16, "mono"), (2u16, "stereo")] {
            match decode_all(&packets, channels) {
                Ok((samples, rejected)) => {
                    let file = out_dir.join(format!("{stem}.{suffix}.sw"));
                    let mut w = BufWriter::new(fs::File::create(&file).unwrap());
                    for s in &samples {
                        w.write_all(&s.to_le_bytes()).unwrap();
                    }
                    line.push_str(&format!(
                        " | {suffix}: {} samples, {rejected} rejected",
                        samples.len()
                    ));
                }
                Err(e) => {
                    line.push_str(&format!(" | {suffix}: ERROR {e}"));
                    failures += 1;
                }
            }
        }
        println!("{line}");
    }
    println!(
        "{} vectors, {} container/decode failures",
        bits.len(),
        failures
    );
    if failures > 0 {
        std::process::exit(1);
    }
}
