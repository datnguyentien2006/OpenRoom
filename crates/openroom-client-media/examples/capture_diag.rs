//! The capture diagnostic: what the microphone actually delivers, stage by stage.
//!
//! This exists because a Windows WASAPI capture can sound wrong in a way no
//! counter in the product reports: the device's ring drops the oldest samples
//! when the reader falls behind (a hole in the audio, counted only by
//! [`CpalCapture::dropped_samples`]), a microphone array can deliver two channels
//! that cancel when averaged, a callback boundary can tear the waveform, and the
//! Opus encoder can be fed a signal that is already damaged. Each has a different
//! fix, so the probe measures all of them on one run of the **same**
//! `CpalCapture` the product opens:
//!
//! - **Stage 1 — raw WASAPI.** Every interleaved `f32` the device hands up, kept
//!   byte-exact, with the ring depth, the drop counter, the callback interval and
//!   frame-count histograms, the wall-clock sample rate, per-channel level/DC/
//!   clipping, L/R correlation (with the lag that maximises it), and the step
//!   magnitude at every callback boundary against the interior distribution.
//! - **Stage 2 — the product downmix.** `(L + R) / 2`, exactly
//!   `resample::append_frame`'s stereo→mono map, written beside the raw
//!   pair so a cancellation is visible as a level drop; its 480- and 960-sample
//!   frame boundaries are checked for the same tears.
//! - **Stage 2b — the startup fade + RNNoise.** The product's send path holds the
//!   first 500 ms silent-then-ramped and then runs the RNNoise suppressor before
//!   the encoder; reproduced here on the mono downmix so stage 3 encodes the
//!   signal the far end actually receives and the SNR/sine comparisons use the
//!   real post-fade, post-NS reference. Runs only on a 48 kHz device (RNNoise is
//!   a 48 kHz model) and writes `stage2b-ns.f32` beside the plain `stage2-mono`.
//! - **Stage 3 — Opus encode → decode.** The same 20 ms framing and the same
//!   `OpusPureEncoder` the send path uses, decoded back with
//!   `OpusPure`; the per-frame encode cost and the round-trip SNR
//!   tell a codec fault from a capture fault.
//!
//! Output lands under `%TEMP%\openroom-audio-diag\<stamp>\` as raw `f32` stage
//! taps (never in the repo), so `scripts/audio-crackle-metric.py <tap> --float32
//! --rate 48000` can score any stage with the calibrated speech metric.
//!
//!     cargo run --release -p openroom-client-media --features audio-device \
//!         --example capture_diag -- 5
//!
//! The argument is seconds (default 5, accepted range 0..=3600). Speak or play
//! speech at the microphone while it runs: the numbers describe whatever the
//! room did.
//!
//! One deliberate difference from the product: stages 2 and 3 run at the
//! **device's** rate. `SendPath::drain_capture` resamples to 48 kHz with
//! `resample::Resampler` before framing, and this probe does
//! not, so on a device that is not already at 48 kHz the 960-sample frame is not
//! 20 ms and the round-trip SNR is not the send signal's. The probe prints the
//! device rate; when it is 48 kHz the resample is an identity and the numbers are
//! the product's. Do not compare a 44.1 kHz run's stage-3 SNR with a 48 kHz one.

use std::io::Write;
use std::time::{Duration, Instant};

use openroom_client_media::audio::{
    AudioDecoder, AudioEncoder, EncodeConfig, MAX_PACKET_BYTES, OPUS_RATE, OpusPure,
    OpusPureEncoder, Pcm,
};
use openroom_client_media::device::CpalCapture;
use openroom_client_media::fade::StartupFade;
use openroom_client_media::ns::{RnnoiseSuppressor, Suppressor};
use openroom_client_media::playback::AudioCapture;

/// The product's send cadence while the microphone is open: one pass every
/// `SEND_TICK` (1 ms) plus the socket wait, so the ring is drained every few
/// milliseconds. Draining at the same cadence is what makes the queue numbers
/// comparable to the meeting's.
const DRAIN_MS: u64 = 2;

fn main() {
    match run(parse_seconds()) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("capture_diag: {e}");
            std::process::exit(1);
        }
    }
}

/// The run length in seconds from argv, defaulting to 5.
///
/// A present but invalid argument is an error rather than a silent default:
/// `inf`/`NaN` and absurdly large values would otherwise reach the drain
/// buffer's capacity arithmetic (`rate * ch * seconds`), where the float→int
/// cast saturates and the multiply overflows into a doomed allocation before
/// a single measurement runs.
fn parse_seconds() -> f64 {
    let arg = match std::env::args().nth(1) {
        Some(a) => a,
        None => return 5.0,
    };
    match arg.parse::<f64>() {
        Ok(v) if v.is_finite() && (0.0..=3600.0).contains(&v) => v,
        _ => {
            eprintln!("capture_diag: seconds must be a finite number in 0..=3600, got {arg:?}");
            std::process::exit(1);
        }
    }
}

fn run(seconds: f64) -> Result<(), String> {
    raise_timer_resolution();
    let mut cap = CpalCapture::open().map_err(|e| e.to_string())?;
    let rate = cap.sample_rate().max(1);
    let ch = cap.channels().max(1) as usize;
    let ring_frames = cap.ring_frames();

    let stamp = stamp();
    let dir = std::env::temp_dir()
        .join("openroom-audio-diag")
        .join(&stamp);
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;

    println!("capture_diag {stamp}");
    println!(
        "device: {rate} Hz, {ch} ch, ring capacity {ring_frames} frames ({:.1} ms)",
        ring_frames as f64 / f64::from(rate) * 1000.0
    );
    println!(
        "backend capture-to-callback delay: mean {:.1} ms, p50 {:.1} ms, p95 {:.1} ms (measured={})",
        cap.capture_delay_us_avg() as f64 / 1000.0,
        cap.capture_delay_us_pct(0.50) as f64 / 1000.0,
        cap.capture_delay_us_pct(0.95) as f64 / 1000.0,
        cap.capture_delay_is_backend()
    );

    // -- stage 1: drain the real ring on the product's cadence ---------------
    let mut buf = vec![0.0f32; rate as usize * ch];
    let mut raw: Vec<f32> =
        Vec::with_capacity(rate as usize * ch * seconds as usize + rate as usize);
    let mut queues_ms: Vec<u32> = Vec::new();
    // One entry per observed callback transition: (interval since the previous
    // transition, frames delivered in it, frame index where the new data starts).
    let mut intervals_us: Vec<f64> = Vec::new();
    let mut frames_per_cb: Vec<u32> = Vec::new();
    let mut boundaries: Vec<usize> = Vec::new();
    let start = Instant::now();
    let callbacks_at_start = cap.callbacks();
    let mut last_callbacks = callbacks_at_start;
    let mut last_frames = 0usize;
    let mut last_instant = start;
    while start.elapsed().as_secs_f64() < seconds {
        let q = cap.queued_frames();
        queues_ms.push(q * 1000 / rate);
        loop {
            let n = cap.read(&mut buf);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if n < buf.len() {
                break;
            }
        }
        let callbacks = cap.callbacks();
        if callbacks != last_callbacks {
            let now = Instant::now();
            let fired = (callbacks - last_callbacks).max(1);
            let frames_now = raw.len() / ch;
            let delivered = frames_now.saturating_sub(last_frames) as u32;
            intervals_us.push(now.duration_since(last_instant).as_secs_f64() * 1e6 / fired as f64);
            frames_per_cb.push(delivered / fired as u32);
            boundaries.push(frames_now);
            last_callbacks = callbacks;
            last_frames = frames_now;
            last_instant = now;
        }
        std::thread::sleep(Duration::from_millis(DRAIN_MS));
    }
    let wall = start.elapsed().as_secs_f64();
    let frames = raw.len() / ch;
    let dropped = cap.dropped_samples();

    // -- ring and cadence ----------------------------------------------------
    queues_ms.sort_unstable();
    let q_mean = if queues_ms.is_empty() {
        0.0
    } else {
        queues_ms.iter().map(|&v| f64::from(v)).sum::<f64>() / queues_ms.len() as f64
    };
    let saturated = queues_ms.iter().filter(|&&v| v >= 160).count();
    let callbacks_total = cap.callbacks().saturating_sub(callbacks_at_start);
    let device_period_ms = if intervals_us.is_empty() {
        0.0
    } else {
        intervals_us.iter().sum::<f64>() / intervals_us.len() as f64 / 1000.0
    };
    println!(
        "drain: {wall:.2}s wall, {frames} frames ({}), {:.1} frames/s = {:.3}% of {rate} (drift {:+.3}%), \
ring dropped {} samples ({:.1} ms)",
        raw.len(),
        frames as f64 / wall,
        frames as f64 / wall / f64::from(rate) * 100.0,
        (frames as f64 / wall / f64::from(rate) - 1.0) * 100.0,
        dropped,
        dropped as f64 / ch as f64 / f64::from(rate) * 1000.0,
    );
    println!(
        "queue: mean {q_mean:.1} ms, p50 {:.0} ms, p95 {:.0} ms, max {:.0} ms; drains at >=160 ms \
(saturated ring): {saturated}/{}",
        pct_u32(&queues_ms, 0.50),
        pct_u32(&queues_ms, 0.95),
        pct_u32(&queues_ms, 1.0),
        queues_ms.len(),
    );
    println!(
        "callbacks: {callbacks_total} ({:.1}/s), interval mean {device_period_ms:.3} ms, \
frames/callback {}..{} (mean {:.1})",
        if wall > 0.0 {
            callbacks_total as f64 / wall
        } else {
            0.0
        },
        frames_per_cb.iter().copied().min().unwrap_or(0),
        frames_per_cb.iter().copied().max().unwrap_or(0),
        if frames_per_cb.is_empty() {
            0.0
        } else {
            frames_per_cb.iter().map(|&v| f64::from(v)).sum::<f64>() / frames_per_cb.len() as f64
        },
    );
    if !intervals_us.is_empty() {
        let mut iv = intervals_us.clone();
        iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "callback interval: min {:.3} p50 {:.3} p95 {:.3} p99 {:.3} max {:.3} ms",
            iv[0] / 1000.0,
            pct_f64(&iv, 0.50) / 1000.0,
            pct_f64(&iv, 0.95) / 1000.0,
            pct_f64(&iv, 0.99) / 1000.0,
            iv[iv.len() - 1] / 1000.0,
        );
        // The modal frame count is what a steady WASAPI stream delivers; a large
        // share of other values means the callback is chunked, not periodic.
        let modal = modal_u32(&frames_per_cb);
        let off = frames_per_cb.iter().filter(|&&v| v != modal).count();
        println!(
            "frames/callback histogram: modal {modal}, {} of {} callbacks differ",
            off,
            frames_per_cb.len()
        );
    }

    // -- stage 1 channel metrics --------------------------------------------
    if ch == 2 {
        let l: Vec<f32> = raw.iter().step_by(2).copied().collect();
        let r: Vec<f32> = raw.iter().skip(1).step_by(2).copied().collect();
        for (name, xs) in [("L", &l), ("R", &r)] {
            let m = channel_stats(xs);
            println!(
                "  {name}: rms {:.4} ({:.1} dBFS) peak {:.4} clip {} dc {:+.5}",
                m.rms,
                if m.rms > 0.0 {
                    20.0 * m.rms.log10()
                } else {
                    -120.0
                },
                m.peak,
                m.clip,
                m.dc,
            );
        }
        let (lag, corr) = best_lag(&l, &r, (rate / 500) as isize); // ±2 ms
        println!(
            "  corr(L,R) at lag 0: {:+.3}; best {:+.3} at {lag:+} samples ({:+.3} ms)",
            pearson(&l, &r),
            corr,
            lag as f64 / f64::from(rate) * 1000.0,
        );
        let mono = downmix(&raw, 2);
        let ml = channel_stats(&l);
        let mr = channel_stats(&r);
        let mm = channel_stats(&mono);
        println!(
            "  downmix (L+R)/2: rms {:.4} vs L {:.4} / R {:.4} ({:+.1} dB against the louder channel)",
            mm.rms,
            ml.rms,
            mr.rms,
            20.0 * (mm.rms / ml.rms.max(mr.rms).max(1e-9)).log10(),
        );
    }

    // -- steady state: per-second RMS over the whole run ---------------------
    // A continuous hiss/buzz would hold the level up even between words; a burst
    // artifact shows as one second far above its neighbours.
    let whole_secs = frames / rate as usize;
    if whole_secs > 0 {
        let mut sec_rms: Vec<f64> = Vec::new();
        for s in 0..whole_secs {
            let a = s * rate as usize;
            let b = (a + rate as usize).min(frames);
            let mut acc = 0.0f64;
            for f in a..b {
                for c in 0..ch {
                    let x = f64::from(raw[f * ch + c]);
                    acc += x * x;
                }
            }
            sec_rms.push((acc / ((b - a) * ch) as f64).sqrt());
        }
        let mn = sec_rms.iter().copied().fold(f64::INFINITY, f64::min);
        let mx = sec_rms.iter().copied().fold(0.0f64, f64::max);
        println!(
            "per-second RMS: {sec_rms:?} (max/min {:.2}x)",
            if mn > 0.0 { mx / mn } else { 0.0 }
        );
    }

    // -- step-discontinuity (tear) check ------------------------------------
    // A continuous microphone stream has ordinary waveform steps; a callback
    // boundary that tears the buffer shows a step far above the interior
    // distribution. Compare the boundary steps against the interior p99.9.
    let (int_p50, int_p999, int_max) = abs_diff_stats(&raw);
    let mut boundary_steps: Vec<f64> = Vec::new();
    for &b in &boundaries {
        let s = b * ch;
        if s > 0 && s < raw.len() {
            boundary_steps.push((raw[s] - raw[s - 1]).abs() as f64);
        }
    }
    boundary_steps.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let tears = boundary_steps.iter().filter(|&&v| v > int_p999).count();
    println!(
        "step: interior |diff| p50 {int_p50:.5} p99.9 {int_p999:.5} max {int_max:.5}; \
boundary max {:.5}, {tears} of {} above interior p99.9",
        boundary_steps.last().copied().unwrap_or(0.0),
        boundary_steps.len(),
    );
    let zeros = longest_zero_run(&raw);
    println!("zero runs: longest exact-0.0 run {zeros} samples (a silent callback shows up here)");

    // -- write the stage taps (never in the repo) ---------------------------
    let raw_path = dir.join("stage1-raw.f32");
    write_f32(&raw_path, &raw)?;
    let mono = downmix(&raw, ch);
    let mono_path = dir.join("stage2-mono.f32");
    write_f32(&mono_path, &mono)?;
    if ch == 2 {
        write_f32(
            &dir.join("stage1-left.f32"),
            &raw.iter().step_by(2).copied().collect::<Vec<_>>(),
        )?;
        write_f32(
            &dir.join("stage1-right.f32"),
            &raw.iter().skip(1).step_by(2).copied().collect::<Vec<_>>(),
        )?;
    }

    // -- stage 2: mono frame boundaries at 480 and 960 ----------------------
    let (m50, m999, mmax) = abs_diff_stats(&mono);
    println!("stage2 mono: |diff| p50 {m50:.5} p99.9 {m999:.5} max {mmax:.5}",);
    for step in [480usize, 960] {
        let steps: Vec<f64> = (step..mono.len())
            .step_by(step)
            .map(|i| (mono[i] - mono[i - 1]).abs() as f64)
            .collect();
        let over = steps.iter().filter(|&&v| v > m999).count();
        let mx = steps.iter().copied().fold(0.0f64, f64::max);
        println!(
            "  boundary every {step}: max step {mx:.5}, {over} of {} above mono p99.9",
            steps.len()
        );
    }

    // -- stage 2b: the startup fade (500 ms) + RNNoise -----------------------
    // The product's send path fades the capture in for 500 ms at startup and
    // then runs the suppressor before the encoder. Reproduced here on `mono`,
    // sample-aligned with it, so stage 3 encodes the signal the far end actually
    // receives and the SNR/sine comparisons use the real post-fade, post-NS
    // reference. RNNoise is a 48 kHz model, so this runs only on a 48 kHz device.
    let mut stage2b = false;
    let mut ns_us_avg = 0.0f64;
    let mut ns_in: Vec<f32> = Vec::new();
    if rate == OPUS_RATE {
        stage2b = true;
        ns_in = mono.clone();
        StartupFade::new().apply(&mut ns_in);
        let mut ns = RnnoiseSuppressor::new();
        let mut ns_us_sum = 0u128;
        let mut ns_chunks = 0usize;
        let mut start = 0usize;
        while start < ns_in.len() {
            let end = (start + 960).min(ns_in.len());
            let t = Instant::now();
            ns.process(&mut ns_in[start..end]);
            ns_us_sum += t.elapsed().as_micros();
            ns_chunks += 1;
            start = end;
        }
        ns_us_avg = if ns_chunks > 0 {
            ns_us_sum as f64 / ns_chunks as f64
        } else {
            0.0
        };
        write_f32(&dir.join("stage2b-ns.f32"), &ns_in)?;
        println!(
            "stage2b: fade(500 ms)+RNNoise over {ns_chunks} x 960-sample frames, \
ns avg {ns_us_avg:.1} us/frame"
        );
        println!(
            "stage2b metrics: pre=mono and post=stage2b-ns are sample-aligned (same length, same time)"
        );

        // pre = `mono`, post = `ns_in`; the two are the same length and the same
        // time, so a window at index i is the same audio in both.
        let win = rate as usize / 10; // 100 ms
        // (i) the first 500 ms: the fade plus the model's warm-up.
        let half = rate as usize / 2;
        if half <= mono.len() {
            let pre = channel_stats(&mono[..half]);
            let post = channel_stats(&ns_in[..half]);
            let att = 20.0 * (post.rms / pre.rms.max(1e-9)).log10();
            println!(
                "stage2b first 500 ms: pre rms {:.5} peak {:.5} -> post rms {:.5} peak {:.5} \
({att:+.1} dB)",
                pre.rms, pre.peak, post.rms, post.peak
            );
        }
        // (ii)+(iii) the 100 ms windows ranked by their pre-RMS: the quietest
        // shows how far the noise floor drops, the loudest how much voice
        // survives.
        let windows = mono.len() / win;
        if windows > 0 {
            let mut ranked: Vec<(usize, f64)> = (0..windows)
                .map(|k| {
                    let a = k * win;
                    (k, rms(&mono[a..a + win]))
                })
                .collect();
            ranked.sort_by(|x, y| x.1.partial_cmp(&y.1).unwrap());
            let picks = [("quietest", ranked[0]), ("loudest", ranked[windows - 1])];
            for (label, (k, pre_rms)) in picks {
                let a = k * win;
                let post_rms = rms(&ns_in[a..a + win]);
                println!(
                    "stage2b {label} 100 ms window #{k}: pre {:.1} dBFS -> post {:.1} dBFS \
(delta {:+.1} dB)",
                    dbfs(pre_rms),
                    dbfs(post_rms),
                    dbfs(post_rms) - dbfs(pre_rms),
                );
            }
        }
    } else {
        println!("stage2b: skipped (device rate {rate} != 48000)");
    }

    // Stage 3 encodes the product's post-fade+NS signal when stage 2b ran
    // (`stage2b-ns.f32`); otherwise it is the plain mono downmix. The speech SNR
    // and the sine self-check both use this as the reference.
    let stage3_src: &[f32] = if stage2b { &ns_in } else { &mono };

    // -- stage 3: the product's Opus encode -> decode -----------------------
    // Exactly the send path's framing and encoder: 20 ms frames, mono, DTX off,
    // FEC on, 32 kbit/s, `Application::Audio`.
    let config = EncodeConfig::default();
    let frame = config.frame_samples;
    let whole = stage3_src.len() / frame;
    let mut encoder = OpusPureEncoder::new(OPUS_RATE, 1, config).map_err(|e| e.to_string())?;
    let mut decoder = OpusPure::new(OPUS_RATE, 1).map_err(|e| e.to_string())?;
    let mut packet = vec![0u8; MAX_PACKET_BYTES];
    let mut decoded = Vec::with_capacity(whole * frame);
    let mut encode_us = 0u128;
    let mut max_packet = 0usize;
    for f in 0..whole {
        let src = &stage3_src[f * frame..(f + 1) * frame];
        let t = Instant::now();
        let n = encoder
            .encode(src, &mut packet)
            .map_err(|e| e.to_string())?;
        encode_us += t.elapsed().as_micros();
        max_packet = max_packet.max(n);
        let mut pcm = Pcm::new(OPUS_RATE, 1);
        decoder
            .decode(&packet[..n], &mut pcm)
            .map_err(|e| e.to_string())?;
        decoded.extend_from_slice(&pcm.samples);
    }
    write_f32(&dir.join("stage3-decoded.f32"), &decoded)?;
    if whole > 0 {
        // Opus has a lookahead (6.5 ms = 312 samples at 48 k), so the decoder's
        // output lags the input by a constant; a raw sample-by-sample SNR is
        // meaningless until that lag is removed. Search it and report the best.
        let (snr, lag) = aligned_snr_db(
            &stage3_src[..whole * frame],
            &decoded[..decoded.len().min(whole * frame + 960)],
            (rate / 50) as usize, // up to 20 ms
        );
        println!(
            "opus: {whole} frames, max packet {max_packet} B, encode {:.1} us/frame ({:.3} ms per 20 ms \
frame), round-trip SNR {snr:.1} dB at lag {lag} samples (decoded {} vs input {} samples)",
            encode_us as f64 / whole as f64,
            encode_us as f64 / whole as f64 / 1000.0,
            decoded.len(),
            whole * frame,
        );
    }

    // -- sanity: the same encoder/decoder on a clean 1 kHz sine -------------
    // If the sine survives with a high SNR, a low speech SNR reflects the
    // content (and the 32 kbit/s budget), not a broken codec path.
    if whole > 0 {
        let sine: Vec<f32> = (0..whole * frame)
            .map(|i| {
                (0.3 * (std::f64::consts::TAU * 1000.0 * i as f64 / f64::from(rate)).sin()) as f32
            })
            .collect();
        for bps in [32_000, 64_000, 96_000] {
            let cfg = EncodeConfig {
                bitrate_bps: bps,
                dtx: config.dtx,
                fec: config.fec,
                frame_samples: config.frame_samples,
            };
            let (snr, lag, rms_in, rms_out) = rt_quality(&sine, cfg)?;
            println!(
                "opus sine self-check @ {bps} bps: 1 kHz @ 0.3, SNR {snr:.1} dB at lag {lag}, \
rms in {rms_in:.4} out {rms_out:.4}"
            );
        }
        // The same sweep on the real speech, so the budget can be judged on the
        // signal the meeting actually carries.
        let speech: Vec<f32> = stage3_src[..whole * frame].to_vec();
        for bps in [32_000, 64_000, 96_000] {
            let cfg = EncodeConfig {
                bitrate_bps: bps,
                dtx: config.dtx,
                fec: config.fec,
                frame_samples: config.frame_samples,
            };
            let (snr, lag, rms_in, rms_out) = rt_quality(&speech, cfg)?;
            println!(
                "opus speech @ {bps} bps: SNR {snr:.1} dB at lag {lag}, rms in {rms_in:.4} out {rms_out:.4}"
            );
        }
    }

    let mut meta = std::fs::File::create(dir.join("meta.txt")).map_err(|e| e.to_string())?;
    writeln!(meta, "stamp={stamp}").ok();
    writeln!(
        meta,
        "rate={rate} ch={ch} ring_frames={ring_frames} block_frames={}",
        cap.block_frames()
    )
    .ok();
    writeln!(
        meta,
        "wall_s={wall:.3} frames={frames} dropped_samples={dropped} zero_run={zeros}"
    )
    .ok();
    writeln!(
        meta,
        "queue_mean_ms={q_mean:.1} queue_p50_ms={} queue_p95_ms={} queue_max_ms={}",
        pct_u32(&queues_ms, 0.50),
        pct_u32(&queues_ms, 0.95),
        pct_u32(&queues_ms, 1.0)
    )
    .ok();
    writeln!(meta, "callbacks={callbacks_total}").ok();
    writeln!(
        meta,
        "stage2b_ns={} ns_us_avg_us={:.1} fadein_ms=500",
        u8::from(stage2b),
        ns_us_avg
    )
    .ok();

    println!("taps: {}", dir.display());
    Ok(())
}

struct Chan {
    rms: f64,
    peak: f32,
    clip: u64,
    dc: f64,
}

fn channel_stats(xs: &[f32]) -> Chan {
    let mut sum = 0.0f64;
    let mut peak = 0.0f32;
    let mut clip = 0u64;
    for &x in xs {
        sum += f64::from(x);
        peak = peak.max(x.abs());
        if x.abs() >= 0.99 {
            clip += 1;
        }
    }
    let n = xs.len().max(1) as f64;
    let dc = sum / n;
    let rms = (xs.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>() / n).sqrt();
    Chan {
        rms,
        peak,
        clip,
        dc,
    }
}

/// Pearson correlation, zero-mean, over the overlap.
fn pearson(a: &[f32], b: &[f32]) -> f64 {
    let n = a.len().min(b.len());
    if n == 0 {
        return 0.0;
    }
    let ma = a[..n].iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;
    let mb = b[..n].iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;
    let (mut num, mut da, mut db) = (0.0f64, 0.0f64, 0.0f64);
    for i in 0..n {
        let x = f64::from(a[i]) - ma;
        let y = f64::from(b[i]) - mb;
        num += x * y;
        da += x * x;
        db += y * y;
    }
    if da <= 0.0 || db <= 0.0 {
        0.0
    } else {
        num / (da.sqrt() * db.sqrt())
    }
}

/// The lag (in samples, `b` shifted against `a`) whose correlation has the
/// largest magnitude, and that correlation. A microphone array whose second
/// channel is a delayed copy of the first shows a large value at a non-zero lag;
/// averaging the two then comb-filters the result.
fn best_lag(a: &[f32], b: &[f32], max_lag: isize) -> (isize, f64) {
    // A very short run (e.g. `capture_diag 0`) can be narrower than the search
    // window, and the slices below would run past the end; clamp to what fits.
    let max_lag = max_lag.min(a.len().min(b.len()) as isize);
    let mut best = (0isize, 0.0f64);
    for lag in -max_lag..=max_lag {
        let (x, y) = if lag >= 0 {
            (
                &a[lag as usize..],
                &b[..b.len().saturating_sub(lag as usize)],
            )
        } else {
            (
                &a[..a.len().saturating_sub((-lag) as usize)],
                &b[(-lag) as usize..],
            )
        };
        let c = pearson(x, y);
        if c.abs() > best.1.abs() {
            best = (lag, c);
        }
    }
    best
}

/// The product's stereo→mono map: the arithmetic mean (see
/// `crate::resample::append_frame`). Mono passes through unchanged.
fn downmix(interleaved: &[f32], ch: usize) -> Vec<f32> {
    if ch != 2 {
        return interleaved.to_vec();
    }
    interleaved
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (pair[0] + pair[1]) * 0.5)
        .collect()
}

/// `(p50, p99.9, max)` of `|x[i] - x[i-1]|` over the whole slice.
fn abs_diff_stats(xs: &[f32]) -> (f64, f64, f64) {
    if xs.len() < 2 {
        return (0.0, 0.0, 0.0);
    }
    let mut d: Vec<f64> = xs.windows(2).map(|w| (w[1] - w[0]).abs() as f64).collect();
    d.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (pct_f64(&d, 0.50), pct_f64(&d, 0.999), d[d.len() - 1])
}

fn longest_zero_run(xs: &[f32]) -> usize {
    let mut best = 0usize;
    let mut run = 0usize;
    for &x in xs {
        if x == 0.0 {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

fn snr_db(reference: &[f32], decoded: &[f32]) -> f64 {
    let n = reference.len().min(decoded.len());
    let mut sig = 0.0f64;
    let mut err = 0.0f64;
    for i in 0..n {
        let r = f64::from(reference[i]);
        let d = f64::from(decoded[i]);
        sig += r * r;
        err += (r - d) * (r - d);
    }
    if err <= 0.0 {
        return 120.0;
    }
    10.0 * (sig / err).log10()
}

/// Best sample-by-sample SNR over a decode lag of `0..=max_lag` samples.
fn aligned_snr_db(reference: &[f32], decoded: &[f32], max_lag: usize) -> (f64, usize) {
    let mut best = (-1.0e9f64, 0usize);
    for lag in 0..=max_lag {
        let avail = decoded.len().saturating_sub(lag);
        let n = reference.len().min(avail);
        // A comparison shorter than 10 ms (480 samples at 48 kHz) says more
        // about the window than about the codec, so the search stops once only
        // a sliver of the decode is left. A short input still scores at lag 0.
        if n < 480 {
            break;
        }
        let snr = snr_db(&reference[..n], &decoded[lag..lag + n]);
        if snr > best.0 {
            best = (snr, lag);
        }
    }
    best
}

/// Encode → decode one mono signal and return `(best SNR, lag, rms in, rms out)`.
fn rt_quality(input: &[f32], config: EncodeConfig) -> Result<(f64, usize, f64, f64), String> {
    let frame = config.frame_samples;
    let whole = input.len() / frame;
    let mut enc = OpusPureEncoder::new(OPUS_RATE, 1, config).map_err(|e| e.to_string())?;
    let mut dec = OpusPure::new(OPUS_RATE, 1).map_err(|e| e.to_string())?;
    let mut pkt = vec![0u8; MAX_PACKET_BYTES];
    let mut out = Vec::with_capacity(whole * frame);
    for f in 0..whole {
        let n = enc
            .encode(&input[f * frame..(f + 1) * frame], &mut pkt)
            .map_err(|e| e.to_string())?;
        let mut pcm = Pcm::new(OPUS_RATE, 1);
        dec.decode(&pkt[..n], &mut pcm).map_err(|e| e.to_string())?;
        out.extend_from_slice(&pcm.samples);
    }
    let (snr, lag) = aligned_snr_db(&input[..whole * frame], &out, (OPUS_RATE as usize) / 50);
    Ok((snr, lag, rms(&input[..whole * frame]), rms(&out)))
}

fn rms(xs: &[f32]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    (xs.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>() / xs.len() as f64).sqrt()
}

/// dBFS of a linear RMS: `20·log10`, floored at −120 for a silent window.
fn dbfs(r: f64) -> f64 {
    if r > 1e-6 { 20.0 * r.log10() } else { -120.0 }
}

fn write_f32(path: &std::path::Path, xs: &[f32]) -> Result<(), String> {
    let mut f =
        std::fs::File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    for x in xs {
        f.write_all(&x.to_le_bytes())
            .map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(())
}

fn pct_f64(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn pct_u32(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn modal_u32(xs: &[u32]) -> u32 {
    let mut v = xs.to_vec();
    v.sort_unstable();
    let mut best = (0u32, 0usize);
    let mut i = 0;
    while i < v.len() {
        let mut j = i + 1;
        while j < v.len() && v[j] == v[i] {
            j += 1;
        }
        if j - i > best.1 {
            best = (v[i], j - i);
        }
        i = j;
    }
    best.0
}

/// The product calls `timeBeginPeriod(1)` from `win_timer.rs` at startup so its
/// 1 ms waits are honoured; the probe needs the same tick for its drain cadence
/// to match the meeting's. Off Windows it is a no-op (sleep is already fine).
#[cfg(windows)]
fn raise_timer_resolution() {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    // SAFETY: `timeBeginPeriod` takes a millisecond period; 1 is the documented
    // minimum and the call has no pointer arguments.
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
fn raise_timer_resolution() {}

/// `YYYYMMDDTHHMMSS` in UTC, from the clock — no dependency.
fn stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let secs = now % 86_400;
    let days = now / 86_400;
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}
