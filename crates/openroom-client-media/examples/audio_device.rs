//! The audio device drill (M2 item 2): play a tone, mix 20 streams, read the mic.
//!
//! This is the measurement, not the product path. It opens the machine's real
//! output/input device through the cpal backend ([`openroom_client_media::device`]),
//! drives the mixer at the device's own format, and reports the numbers the
//! acceptance asks for: device underruns (x-runs), the mixer's own starved and
//! dropped frames, the output latency the ring holds, and the process CPU the
//! window cost.
//!
//!     cargo run -p openroom-client-media --features audio-device --release \
//!         --example audio_device -- caps
//!     ... -- tone 1
//!     ... -- mix 10
//!     ... -- mic 5
//!     ... -- capture 10
//!
//! Built only with `--features audio-device` (declared `required-features`): on
//! a machine without `libasound2-dev` the crate still builds without it, which
//! is the point of the feature.
//!
//! # Buffer depth, and why the loop tops up rather than pushing a fixed block
//!
//! The producer here is a plain sleeping thread, and a sleep is always at least
//! as long as it was asked for. A loop that pushes exactly one tick and then
//! sleeps one tick therefore drains the ring by the overshoot on every tick,
//! and the device underruns at the end of the run — an artefact of the harness,
//! not of the mixer. So each tick reads what the ring still holds
//! ([`Playback::queued_frames`]) and pushes only the shortfall up to a target
//! depth of one tick plus headroom. The ring then sits at the target after every
//! push, and the target is the output latency the report quotes: inside the
//! mixer's own bound ([`MAX_QUEUED_MS`]), and deep enough that a late wake-up is
//! absorbed rather than heard.
//!
//! The 20 streams are synthetic — a distinct sine per participant — because the
//! question is whether the *device* keeps up with a 20-way mix, not whether the
//! network delivers it. The tones are summed by the same [`mixer`] the meeting
//! screen uses.

use std::time::{Duration, Instant};

use openroom_client_media::audio::Pcm;
use openroom_client_media::device::{CpalCapture, CpalPlayback};
use openroom_client_media::mixer::{MAX_QUEUED_MS, Mixer};
use openroom_client_media::playback::{AudioCapture, Playback};

const MIX_STREAMS: usize = 20;
/// How often the producer wakes. Also the ring's target depth's base.
const TICK_MS: u64 = 100;
/// The product's media-loop cadence: the send path drains the capture ring once
/// per pass (`PUMP_WAIT` in `crates/openroom-desktop/src/media.rs`, 5 ms), so the
/// capture probe drains on the same clock rather than inventing one.
const DRAIN_MS: u64 = 5;
/// Ring depth kept *above* one tick, so a wake-up that is late by up to this
/// much does not starve the device. Total target depth is `TICK_MS + HEADROOM_MS`
/// ms, which is the output latency reported — and stays inside `MAX_QUEUED_MS`.
const HEADROOM_MS: u64 = 60;
/// The rate the synthetic streams are generated at; the mixer resamples to the
/// device's rate, which is what a real Opus stream does too.
const SOURCE_RATE: u32 = 48_000;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("caps");
    let rc = match mode {
        "caps" => caps(),
        "tone" => tone(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1.0)),
        "mix" => mix(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10.0)),
        "mic" => mic(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(5.0)),
        "capture" => capture(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10.0)),
        other => {
            eprintln!(
                "unknown mode {other:?}; use: caps | tone [s] | mix [min] | mic [s] | capture [s]"
            );
            2
        }
    };
    std::process::exit(rc);
}

fn caps() -> i32 {
    match CpalPlayback::describe() {
        Ok(s) => println!("output: {s}"),
        Err(e) => {
            println!("output: none ({e})");
            return 1;
        }
    }
    match CpalCapture::describe() {
        Ok(s) => println!("input:  {s}"),
        Err(e) => println!("input:  none ({e})"),
    }
    0
}

/// The ring depth, in frames, both loops keep: one tick plus headroom.
fn target_frames(rate: u32) -> usize {
    (rate as u64 * (TICK_MS + HEADROOM_MS) / 1000) as usize
}

/// Play a steady tone for `seconds`, pacing one tick at a time, and report the
/// device's underruns. A 440 Hz tone is what the e2e audio gate uses, so a
/// human listening knows exactly what they should hear.
fn tone(seconds: f64) -> i32 {
    let mut out = match CpalPlayback::open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let rate = out.sample_rate();
    let ch = out.channels() as usize;
    let target = target_frames(rate);
    println!(
        "playback: {rate} Hz, {ch} ch; buffer target {:.0} ms; playing {seconds:.0}s of 440 Hz",
        target as f64 / f64::from(rate) * 1000.0,
    );
    let mut phase = 0.0f64;
    let mut peak_frames = 0usize;
    let mut peak_delay_ms = 0.0f64;
    let start = Instant::now();
    while start.elapsed().as_secs_f64() < seconds {
        let need = target.saturating_sub(out.queued_frames() as usize);
        if need > 0 {
            let mut block = vec![0.0f32; need * ch];
            fill_sine(&mut block, ch, 440.0, rate, &mut phase);
            out.write(&block);
        }
        peak_frames = peak_frames.max(out.queued_frames() as usize);
        peak_delay_ms = peak_delay_ms.max(out.output_delay_us() as f64 / 1000.0);
        std::thread::sleep(Duration::from_millis(TICK_MS));
    }
    println!(
        "tone done: device underruns {}, backend errors {}, recovered xruns {}, stalls {}, \
output delay {:.1} ms (peak {:.1} ms), peak buffer {:.1} ms ({} frames), queued after {} frames",
        out.underruns(),
        out.errors(),
        out.recovered_xruns(),
        out.backend_stalls(),
        out.output_delay_us() as f64 / 1000.0,
        peak_delay_ms,
        peak_frames as f64 / f64::from(rate) * 1000.0,
        peak_frames,
        out.queued_frames()
    );
    0
}

/// The acceptance run: mix 20 synthetic streams and play them for `minutes`.
fn mix(minutes: f64) -> i32 {
    let mut out = match CpalPlayback::open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let rate = out.sample_rate();
    let ch = out.channels() as usize;
    let target = target_frames(rate);
    let mut mixer = match Mixer::new(rate, ch as u16) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("mixer: {e}");
            return 1;
        }
    };

    // One phase per synthetic participant, so each stream is continuous across
    // ticks. A distinct frequency per stream keeps the sum from being a single
    // tone that happens to be loud.
    let mut phases = [0.0f64; MIX_STREAMS];
    let freqs: Vec<f64> = (0..MIX_STREAMS).map(|i| 200.0 + 40.0 * i as f64).collect();
    let mut pcm = Pcm::new(SOURCE_RATE, 1);
    let labels: Vec<String> = (0..MIX_STREAMS).map(|i| format!("s{i}")).collect();

    let cpu_start = process_cpu_secs();
    let wall_start = Instant::now();
    let mut peak_frames = 0usize;
    let mut ticks = 0u64;

    // One gain per participant, as the product has (a volume slider or an
    // auto-level). Twenty streams at their natural level sum to well past the
    // rail and the mixer clamps the sum — which is audible clipping, and a
    // worse listening test than the drill needs. With the equal-gain mix the
    // sum stays under the rail, so `clipped` reads zero and means something if
    // it ever does not.
    let gain = 1.0 / MIX_STREAMS as f32;

    println!(
        "mix: {MIX_STREAMS} streams -> {rate} Hz, {ch} ch, {minutes:.0} min \
         (buffer target {:.0} ms, mixer bound {MAX_QUEUED_MS} ms, per-stream gain {gain:.3})",
        target as f64 / f64::from(rate) * 1000.0,
    );
    while wall_start.elapsed().as_secs_f64() < minutes * 60.0 {
        let need = target.saturating_sub(out.queued_frames() as usize);
        if need > 0 {
            // Frames to generate per stream so the resampler fills `need` device
            // frames; identical rates make this exactly `need`.
            let src_frames =
                (need as u64 * u64::from(SOURCE_RATE) / u64::from(rate)).max(1) as usize;
            pcm.samples.resize(src_frames, 0.0);
            for i in 0..MIX_STREAMS {
                fill_sine(&mut pcm.samples, 1, freqs[i], SOURCE_RATE, &mut phases[i]);
                let _ = mixer.push(&labels[i], &pcm);
                mixer.set_gain(&labels[i], gain);
            }
            let mut block = vec![0.0f32; need * ch];
            let _ = mixer.mix(&mut block);
            out.write(&block);
        }
        peak_frames = peak_frames.max(out.queued_frames() as usize);
        ticks += 1;
        std::thread::sleep(Duration::from_millis(TICK_MS));
    }

    let wall = wall_start.elapsed().as_secs_f64();
    let cpu = process_cpu_secs() - cpu_start;
    let stats = mixer.stats();
    println!(
        "mix done: {ticks} ticks over {wall:.1}s wall; device underruns {}, \
         backend errors {}",
        out.underruns(),
        out.errors()
    );
    println!(
        "mixer: {} frames mixed, {} starved, {} dropped, {} clipped",
        stats.frames_mixed, stats.starved_frames, stats.dropped_frames, stats.clipped_samples
    );
    println!(
        "output latency: peak {:.1} ms ({} frames ring depth / device rate)",
        peak_frames as f64 / f64::from(rate) * 1000.0,
        peak_frames
    );
    println!(
        "cpu: {cpu:.2}s over {wall:.1}s wall = {:.2} of one core",
        cpu / wall
    );
    0
}

/// Read the microphone for `seconds` and print a level meter: the RMS the device
/// reported, sampled, so a human can speak and watch it move. This is the "does
/// the mic work" check, and it needs no network.
fn mic(seconds: f64) -> i32 {
    let mut cap = match CpalCapture::open() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let rate = cap.sample_rate();
    let ch = cap.channels() as usize;
    println!("capture: {rate} Hz, {ch} ch; reading {seconds:.0}s");
    let block = (rate as u64 * TICK_MS / 1000) as usize * ch;
    let mut buf = vec![0.0f32; block];
    let start = Instant::now();
    let mut peak = 0.0f32;
    let mut blocks = 0;
    while start.elapsed().as_secs_f64() < seconds {
        let n = cap.read(&mut buf);
        let rms = (buf[..n].iter().map(|s| s * s).sum::<f32>() / n.max(1) as f32).sqrt();
        peak = peak.max(rms);
        // A coarse meter, one line every 10 ticks so the log stays readable.
        blocks += 1;
        if blocks % 10 == 0 {
            let width = (rms * 400.0).min(40.0) as usize;
            println!("  level {rms:>5.3} [{}]", "#".repeat(width));
        }
        std::thread::sleep(Duration::from_millis(TICK_MS));
    }
    println!(
        "mic done: peak block RMS {peak:.3}, last device level {:.3}",
        cap.level()
    );
    0
}

/// The capture timing probe for the send-path latency work: open the machine's
/// real input through the same cpal/ALSA path the product uses, drain it on the
/// product's own cadence, and report the two capture-side terms the per-hop
/// latency table needs — the device period (the floor under the queue) and the
/// ring depth seen at each drain. `OPENROOM_CAPTURE_PERIOD_MS` pins the ALSA buffer
/// exactly as the product reads it, so this is the before/after knob measured
/// directly, with no browser in the loop.
fn capture(seconds: f64) -> i32 {
    let mut cap = match CpalCapture::open() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let rate = cap.sample_rate().max(1);
    let ch = cap.channels() as usize;
    println!(
        "capture: {rate} Hz, {ch} ch; draining for {seconds:.0}s on a {DRAIN_MS} ms cadence \
         (OPENROOM_CAPTURE_PERIOD_MS={})",
        std::env::var("OPENROOM_CAPTURE_PERIOD_MS").unwrap_or_else(|_| "default=10".into())
    );
    // Drain fully each pass, as the product's `drain_capture` does: it loops
    // until the device returns less than a whole read. A probe that read one
    // fixed block per pass would leave the ring saturated and report the ring
    // capacity as the queue, which is an artefact of the probe, not the path.
    let mut buf = vec![0.0f32; rate as usize * ch];
    let start = Instant::now();
    let mut drains = 0u64;
    let mut frames_read = 0u64;
    let mut q_sum = 0u64;
    let mut q_max = 0u32;
    let mut period = cap.block_frames();
    while start.elapsed().as_secs_f64() < seconds {
        let q = cap.queued_frames();
        q_sum += u64::from(q);
        q_max = q_max.max(q);
        loop {
            let n = cap.read(&mut buf);
            frames_read += (n / ch) as u64;
            if n < buf.len() {
                break;
            }
        }
        drains += 1;
        // The period can settle on the first callbacks; keep the largest seen.
        period = period.max(cap.block_frames());
        std::thread::sleep(Duration::from_millis(DRAIN_MS));
    }
    let to_ms = |f: f64| f / f64::from(rate) * 1000.0;
    println!(
        "capture done: {drains} drains, {frames_read} frames read; device period {period} frames \
         ({:.1} ms); queue mean {:.1} ms, max {} frames ({:.1} ms); backend capture-to-callback \
         delay mean {:.1} ms, p50 {:.1} ms, p95 {:.1} ms",
        to_ms(f64::from(period)),
        to_ms(q_sum as f64 / drains.max(1) as f64),
        q_max,
        to_ms(f64::from(q_max)),
        cap.capture_delay_us_avg() as f64 / 1000.0,
        cap.capture_delay_us_pct(0.50) as f64 / 1000.0,
        cap.capture_delay_us_pct(0.95) as f64 / 1000.0,
    );
    0
}

/// Fill interleaved `block` with `freq` Hz, continuing from `phase`.
fn fill_sine(block: &mut [f32], ch: usize, freq: f64, rate: u32, phase: &mut f64) {
    let step = std::f64::consts::TAU * freq / f64::from(rate);
    for frame in block.chunks_mut(ch) {
        let v = (0.2 * phase.sin()) as f32;
        for s in frame.iter_mut() {
            *s = v;
        }
        *phase += step;
        if *phase > std::f64::consts::TAU {
            *phase -= std::f64::consts::TAU;
        }
    }
}

/// The calling process's CPU time (utime + stime) in seconds, from
/// `/proc/self/stat`. Zero where `/proc` does not exist.
fn process_cpu_secs() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
        return 0.0;
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the comm field, fields[0] is state; utime is field 14, stime 15,
    // i.e. indices 11 and 12 here.
    let utime: f64 = fields.get(11).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let stime: f64 = fields.get(12).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    (utime + stime) / 100.0
}
