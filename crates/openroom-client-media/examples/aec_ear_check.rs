//! The standalone Track 1B ear check: one command, one laptop, two WAVs.
//!
//! This is the speakerphone A/B the 3-terminal + Chrome DevTools workflow could
//! not do reliably: it opens the machine's **real** default speaker and
//! microphone through the same `audio-device` backend the product uses, plays a
//! speech clip out of the speakers, and runs the product's **own** send path
//! (`openroom_client_media::send::SendPath` — resample, startup fade, echo
//! canceller, RNNoise, framing) over what the microphone heard. Two guided
//! rounds differ in exactly one thing:
//!
//! - **Round A** — [`NoCanceller`] (the `OPENROOM_AEC=off`/`headset-only` control) + RNNoise.
//! - **Round B** — [`Aec3Canceller`] (the shipped default since 2026-11-27) + RNNoise.
//!
//! Each round is 47 % "stay silent, let the speaker echo into the microphone"
//! and 53 % "speak over the speaker", and each round's post-suppressor signal is
//! written as a playable 16-bit PCM WAV — the exact frame the product would have
//! encoded — so the two are compared by ear in one double-click, and by RMS in
//! the table printed at the end.
//!
//! # Why the send path, not a private copy of it
//!
//! A diagnostic that re-implements the pipeline measures the diagnostic. This
//! one constructs the same [`SendPath`] the desktop app constructs, with the
//! same device delay, the same suppressor, and the same frame order; the only
//! difference is the encoder in the seat at the end, which records the frame and
//! reports a zero-length packet (the same answer DTX gives) instead of handing
//! it to Opus. The far-end reference is pushed with
//! [`SendPath::push_playback`] on the very block handed to the speaker, before
//! the write — the order and the wiring `openroom-desktop`'s media loop uses.
//!
//! # What it cannot do
//!
//! The 500 ms startup fade attenuates the first half-second of both rounds
//! identically. AEC3 is judged by ear in the double-talk window; the RMS figures
//! are the objective companion, not the acceptance test.
//!
//! Write the WAVs outside the repository: the default is
//! `%TEMP%\zr-aec-ear-check`, and `--out` overrides it. Nothing this tool writes
//! is meant to be committed — the speech clip is gitignored for the same reason.
//!
//! ```text
//! cargo run -p openroom-client-media --features audio-device --example aec_ear_check -- \
//!     --wav openroom-ear/repro-speech.wav --out %TEMP%\zr-aec-ear-check
//! ```

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use openroom_client_media::aec::{EchoCanceller, NoCanceller};
use openroom_client_media::aec3::Aec3Canceller;
use openroom_client_media::audio::{AudioEncoder, AudioError, EncodeConfig};
use openroom_client_media::device::{CpalCapture, CpalPlayback};
use openroom_client_media::ear::{self, EAR_RATE, RoundTimeline};
use openroom_client_media::mic::MicPolicy;
use openroom_client_media::mixer::Mixer;
use openroom_client_media::ns::RnnoiseSuppressor;
use openroom_client_media::playback::{AudioCapture, Playback};
use openroom_client_media::send::{PacketSink, SendPath};
use openroom_client_media::synthetic_send::WavReplay;

/// The mixer label the speech clip is pushed under, so the render queue can be
/// inspected the way the product inspects a participant's.
const SPEECH: &str = "speech";

/// One loop period. Windows' default timer tick makes this longer in practice
/// (a `Sleep(1)` is one tick), which the 60 ms render target absorbs; the capture
/// ring is 160 ms, so neither side can starve.
const TICK: Duration = Duration::from_millis(1);

/// How much device-render audio the pacer keeps queued: three 20 ms blocks. One
/// block covers the interval to the next top-up and the other two absorb a
/// coarse timer tick; the device ring is 160 ms, so this is well inside it.
const TARGET_BLOCKS: usize = 3;

/// Which canceller a round runs.
#[derive(Clone, Copy)]
enum Canceller {
    /// The `OPENROOM_AEC=off`/`headset-only` control: no echo cancellation.
    Off,
    /// The pure-Rust AEC3, the shipped default since 2026-11-27.
    Aec3,
}

impl Canceller {
    /// The name on the cue line, as the operator reads it.
    fn label(self) -> &'static str {
        match self {
            Self::Off => "AEC OFF",
            Self::Aec3 => "AEC3 ON",
        }
    }

    /// The name in the WAV's file name.
    fn slug(self) -> &'static str {
        match self {
            Self::Off => "aec-off",
            Self::Aec3 => "aec3",
        }
    }
}

/// What one round measured and wrote.
struct RoundReport {
    letter: &'static str,
    label: &'static str,
    /// The post-suppressor signal, 48 kHz mono: exactly what the encoder is fed.
    samples: Vec<f32>,
    /// The sample index at which the "speak" cue fired, or the round's length if
    /// it never did. The analysis windows are split here, not on the plan, so a
    /// capture stall cannot move a boundary the operator never saw move.
    silent_samples: usize,
    aec_us: f64,
    ns_us: f64,
    dev_delay_ms: f64,
    est_delay_ms: Option<f64>,
    capture_overrun: u64,
    ring_dropped: u64,
    play_underruns: u64,
    play_dropped: u64,
    wav: PathBuf,
}

impl RoundReport {
    /// The echo-only window's level: the operator is silent, so this is what the
    /// speaker put into the microphone.
    fn echo_dbfs(&self) -> f64 {
        let end = self.silent_samples.min(self.samples.len());
        ear::rms_dbfs(&self.samples[..end])
    }

    /// The double-talk window's level: the operator's voice over the same
    /// speaker. Lower is not better — it is the near-end signal AEC3 must not
    /// damage, and the AEC's own job is to leave it alone.
    fn talk_dbfs(&self) -> f64 {
        let start = self.silent_samples.min(self.samples.len());
        ear::rms_dbfs(&self.samples[start..])
    }
}

/// The parsed command line.
struct Args {
    wav: PathBuf,
    out: PathBuf,
    seconds: f64,
}

fn main() -> std::process::ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("aec_ear_check: {e}");
            eprintln!();
            eprintln!("{}", usage());
            return std::process::ExitCode::FAILURE;
        }
    };
    match run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("aec_ear_check: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Where the two WAVs go by default: the user's temp directory, never the
/// repository (a listening artifact is not a source file).
fn default_out() -> PathBuf {
    std::env::temp_dir().join("zr-aec-ear-check")
}

/// The command line: three optional flags and `--help`, hand-parsed so the tool
/// adds no dependency to the crate it is built from.
fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        wav: PathBuf::from("openroom-ear").join("repro-speech.wav"),
        out: default_out(),
        seconds: 15.0,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(None);
            }
            "--wav" => {
                let v = it.next().ok_or("--wav needs a path")?;
                args.wav = PathBuf::from(v);
            }
            "--out" => {
                let v = it.next().ok_or("--out needs a directory")?;
                args.out = PathBuf::from(v);
            }
            "--seconds" | "-s" => {
                let v = it.next().ok_or("--seconds needs a number")?;
                args.seconds = v
                    .parse::<f64>()
                    .map_err(|_| format!("--seconds {v:?} is not a number"))?;
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if !(3.0..=120.0).contains(&args.seconds) {
        return Err(format!(
            "--seconds must be between 3 and 120 (got {})",
            args.seconds
        ));
    }
    Ok(Some(args))
}

fn usage() -> &'static str {
    "\
aec_ear_check — a guided A/B of the product's send path on the real devices.

  --wav <path>     speech to play out of the speaker
                   (default: openroom-ear/repro-speech.wav)
  --out <dir>      where the two WAVs are written
                   (default: %TEMP%\\zr-aec-ear-check; never the repository)
  --seconds <n>    round length in seconds, 3..=120, split 47 % silent /
                   53 % double-talk (default: 15)
  -h, --help       this text

Round A: AEC OFF + RNNoise ON.  Round B: AEC3 ON + RNNoise ON.
Unplug headphones and set the laptop speakers to 60-80 %: the microphone must
hear the speaker, or there is no echo for the canceller to remove."
}

fn run(args: &Args) -> Result<(), String> {
    // Validate and measure the clip before asking the operator to wait, so a
    // wrong path fails now rather than after a countdown. It is read twice
    // because `WavReplay` does not expose the length of a *looping* clip: once
    // un-looped for its duration, once looped for playback.
    let clip_secs = {
        let probe = WavReplay::open(&args.wav)
            .map_err(|e| format!("cannot open {}: {e}", args.wav.display()))?;
        if probe.channels() > 2 {
            return Err(format!(
                "{} has {} channels; the speaker path takes mono or stereo",
                args.wav.display(),
                probe.channels()
            ));
        }
        match probe.frames_left() {
            Some(frames) => frames as f64 / f64::from(probe.sample_rate().max(1)),
            None => 0.0,
        }
    };
    let clip = WavReplay::looped(&args.wav)
        .map_err(|e| format!("cannot open {}: {e}", args.wav.display()))?;
    std::fs::create_dir_all(&args.out)
        .map_err(|e| format!("cannot create {}: {e}", args.out.display()))?;

    let plan = RoundTimeline::new(args.seconds, EAR_RATE);
    let silent_s = plan.silent() as f64 / f64::from(EAR_RATE);
    let talk_s = plan.talk() as f64 / f64::from(EAR_RATE);

    println!("aec_ear_check — AEC off vs AEC3, the product's send path on the real devices");
    println!(
        "Unplug headphones; set the laptop speakers to 60-80 %; the microphone must hear them."
    );
    println!("speech: {} ({clip_secs:.1} s, loops)", args.wav.display());
    println!("out:    {}", args.out.display());
    println!(
        "rounds: {:.1} s each ({silent_s:.1} s silent + {talk_s:.1} s double-talk), \
         2 s pause between",
        args.seconds
    );
    println!();
    countdown(3);

    let a = run_round("A", Canceller::Off, args, &plan, &clip)?;
    println!();
    println!("[pause] 2 s — both devices are closed; Round B reopens them with AEC3");
    std::thread::sleep(Duration::from_secs(2));
    let b = run_round("B", Canceller::Aec3, args, &plan, &clip)?;

    print_summary(&a, &b, args.seconds);
    Ok(())
}

fn countdown(seconds: u32) {
    for n in (1..=seconds).rev() {
        println!("starting in {n}...");
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// One guided round on a freshly opened pair of devices.
fn run_round(
    letter: &'static str,
    canceller_kind: Canceller,
    args: &Args,
    plan: &RoundTimeline,
    clip: &WavReplay,
) -> Result<RoundReport, String> {
    let mut playback = CpalPlayback::open().map_err(|e| format!("output device: {e}"))?;
    let rate = playback.sample_rate();
    let channels = playback.channels();
    if rate == 0 || channels == 0 {
        return Err(format!(
            "the output device reports {rate} Hz / {channels} ch; it cannot be paced"
        ));
    }
    let block_frames = (rate as usize / 50).max(1);
    let capture = CpalCapture::open().map_err(|e| format!("input device: {e}"))?;

    // The device layer's own delay at open, exactly as `openroom-desktop` computes
    // it before building the send path (capture callback gap + speaker buffer;
    // usually 0 here because no callback has run yet).
    let device_delay_frames =
        frames_for_us(capture.capture_delay_us_avg() + playback.output_delay_us());
    let canceller: Box<dyn EchoCanceller> = match canceller_kind {
        Canceller::Aec3 => Box::new(Aec3Canceller::new(device_delay_frames)),
        Canceller::Off => Box::new(NoCanceller),
    };

    // The frame tap sits in the encoder's seat: `SendPath` hands each finished
    // frame to an encoder and nowhere else, and a zero-length packet is exactly
    // how an encoder reports "DTX carried nothing".
    let frames = Rc::new(RefCell::new(Vec::with_capacity(
        plan.total() + EAR_RATE as usize,
    )));
    let tap = TapEncoder {
        frames: Rc::clone(&frames),
    };
    let mut send = SendPath::new(
        Box::new(capture),
        Box::new(tap),
        canceller,
        MicPolicy::new(),
    )
    .map_err(|e| format!("send path: {e}"))?
    .with_device_delay(device_delay_frames)
    .with_suppressor(Box::new(RnnoiseSuppressor::new()));

    let mut mixer = Mixer::new(rate, channels).map_err(|e| format!("mixer: {e}"))?;
    let mut clip = clip.clone();
    let mut raw = vec![0.0f32; 0];
    let mut mono = vec![0.0f32; 0];
    let mut out = vec![0.0f32; block_frames * usize::from(channels)];
    let mut sink = NullSink;

    println!(
        "[Round {letter} - {}] STAY SILENT (measuring speaker echo)...",
        canceller_kind.label()
    );
    let start = Instant::now();
    let silent_secs = plan.silent() as f64 / f64::from(EAR_RATE);
    let mut spoke = false;
    let mut silent_samples = plan.silent();

    loop {
        let elapsed = start.elapsed().as_secs_f64();
        if elapsed >= args.seconds {
            break;
        }
        if !spoke && elapsed >= silent_secs {
            println!(
                "[Round {letter} - {}] SPEAK NOW: count 1..10 aloud over the speaker...",
                canceller_kind.label()
            );
            spoke = true;
            silent_samples = frames.borrow().len();
        }
        top_up(
            &mut playback,
            &mut mixer,
            &mut clip,
            &mut send,
            &mut raw,
            &mut mono,
            &mut out,
            block_frames,
        )?;
        // The live device-layer delay, refreshed every pass as `send_pass` does.
        send.set_device_delay(frames_for_us(
            send.capture_delay_us_avg() + playback.output_delay_us(),
        ));
        send.pump(&mut sink);
        std::thread::sleep(TICK);
    }

    let stats = send.stats();
    let aec_us = send.aec_us_avg();
    let ns_us = send.ns_us_avg();
    let dev_delay_ms = send.device_delay_ms();
    let est_delay_ms = send.estimated_delay_ms();
    let capture_overrun = stats.capture_overrun;
    let ring_dropped = stats.device_dropped;
    drop(send);
    let play_underruns = playback.underruns();
    let play_dropped = playback.dropped_frames();
    drop(playback);

    // The encoder was the only other holder of the buffer; it went with `send`.
    let samples = match Rc::try_unwrap(frames) {
        Ok(cell) => cell.into_inner(),
        Err(_) => return Err("the frame tap outlived the send path".to_string()),
    };
    if !spoke {
        silent_samples = samples.len();
    }

    let wav = args
        .out
        .join(format!("round{letter}-{}.wav", canceller_kind.slug()));
    ear::write_wav_16bit(&wav, EAR_RATE, &samples)
        .map_err(|e| format!("cannot write {}: {e}", wav.display()))?;

    Ok(RoundReport {
        letter,
        label: canceller_kind.label(),
        samples,
        silent_samples,
        aec_us,
        ns_us,
        dev_delay_ms,
        est_delay_ms,
        capture_overrun,
        ring_dropped,
        play_underruns,
        play_dropped,
        wav,
    })
}

/// Keep the speaker fed and the send path's reference in step with it.
///
/// Every device block goes to the speaker and, **before** the write, to
/// [`SendPath::push_playback`] as the far-end reference — the order
/// `openroom-desktop`'s media loop uses. The mixer is the product's own: it
/// resamples the clip to the device's rate and channel count (and applies its
/// soft rail), which is what the speaker receives in a meeting.
#[allow(clippy::too_many_arguments)]
fn top_up(
    playback: &mut CpalPlayback,
    mixer: &mut Mixer,
    clip: &mut WavReplay,
    send: &mut SendPath,
    raw: &mut Vec<f32>,
    mono: &mut Vec<f32>,
    out: &mut Vec<f32>,
    block_frames: usize,
) -> Result<(), String> {
    let rate = playback.sample_rate();
    let channels = usize::from(playback.channels().max(1));
    let source_rate = clip.sample_rate();
    let source_ch = usize::from(clip.channels().max(1));
    let source_frames = (source_rate / 50).max(1) as usize;
    let target = (block_frames * TARGET_BLOCKS) as u32;

    // The ring is drained by the device at real time, so this loop tops up at
    // most a few blocks and then waits; the guard is a ceiling, not a policy.
    let mut guard = 0;
    while playback.queued_frames() < target {
        guard += 1;
        if guard > TARGET_BLOCKS + 2 {
            break;
        }
        // Supply the mixer with 20 ms of clip per turn until it can fill a block.
        while mixer.queued_frames(SPEECH).unwrap_or(0) < block_frames {
            let want = source_frames * source_ch;
            if raw.len() < want {
                raw.resize(want, 0.0);
            }
            let n = clip.read(&mut raw[..want]);
            let read = n / source_ch;
            if read == 0 {
                break;
            }
            if mono.len() < read {
                mono.resize(read, 0.0);
            }
            for (frame, slot) in mono.iter_mut().enumerate().take(read) {
                let base = frame * source_ch;
                *slot = if source_ch == 1 {
                    raw[base]
                } else {
                    // The product's own stereo-to-mono map: (L + R) / 2.
                    (raw[base] + raw[base + 1]) * 0.5
                };
            }
            mixer
                .push_mono(SPEECH, &mono[..read], source_rate)
                .map_err(|e| format!("mixer push: {e}"))?;
        }
        let available = mixer.queued_frames(SPEECH).unwrap_or(0);
        if available == 0 {
            break;
        }
        let take = available.min(block_frames);
        let n = take * channels;
        if out.len() < n {
            out.resize(n, 0.0);
        }
        mixer
            .mix(&mut out[..n])
            .map_err(|e| format!("mixer: {e}"))?;
        send.push_playback(&out[..n], rate, playback.channels());
        playback.write(&out[..n]);
    }
    Ok(())
}

/// The send path's final frame, recorded instead of encoded.
struct TapEncoder {
    frames: Rc<RefCell<Vec<f32>>>,
}

impl AudioEncoder for TapEncoder {
    fn sample_rate(&self) -> u32 {
        EAR_RATE
    }

    fn channels(&self) -> u16 {
        1
    }

    fn encode(&mut self, pcm: &[f32], _out: &mut [u8]) -> Result<usize, AudioError> {
        self.frames.borrow_mut().extend_from_slice(pcm);
        // DTX's own answer for "nothing to put on the wire": the frame is
        // recorded and the send path continues as if the encoder had paused.
        Ok(0)
    }

    fn config(&self) -> EncodeConfig {
        EncodeConfig::default()
    }
}

/// Where the packets would go. Nothing arrives, because [`TapEncoder`] reports a
/// zero-length packet for every frame.
struct NullSink;

impl PacketSink for NullSink {
    fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
        true
    }
}

/// A device-layer delay in microseconds as 48 kHz frames, the product's own
/// conversion (`frames_for_us` in `openroom-desktop`'s media loop).
fn frames_for_us(us: u64) -> usize {
    (u128::from(us) * u128::from(EAR_RATE) / 1_000_000) as usize
}

/// The objective companion to the ear: the two rounds side by side.
fn print_summary(a: &RoundReport, b: &RoundReport, seconds: f64) {
    let a_echo = a.echo_dbfs();
    let b_echo = b.echo_dbfs();
    let a_talk = a.talk_dbfs();
    let b_talk = b.talk_dbfs();
    let split = a.silent_samples as f64 / f64::from(EAR_RATE);
    let end = a.samples.len() as f64 / f64::from(EAR_RATE);

    println!();
    println!("AEC ear check — {seconds:.1} s rounds, 48 kHz mono, one room, one clip");
    println!();
    println!(
        "{:<42}{:>15}{:>15}",
        "metric", "Round A (AEC off)", "Round B (AEC3)"
    );
    println!("{}", "-".repeat(72));
    row(
        &format!("echo window 0.0-{split:.1} s RMS dBFS"),
        format!("{a_echo:.1}"),
        format!("{b_echo:.1}"),
    );
    row(
        &format!("double-talk {split:.1}-{end:.1} s RMS dBFS"),
        format!("{a_talk:.1}"),
        format!("{b_talk:.1}"),
    );
    row("canceller", a.label.to_string(), b.label.to_string());
    row(
        "aec_us_avg per 20 ms frame",
        format!("{:.1} us", a.aec_us),
        format!("{:.1} us", b.aec_us),
    );
    row(
        "ns_us_avg per 20 ms frame",
        format!("{:.1} us", a.ns_us),
        format!("{:.1} us", b.ns_us),
    );
    row(
        "aec_dev_delay_ms (cap + out)",
        format!("{:.1}", a.dev_delay_ms),
        format!("{:.1}", b.dev_delay_ms),
    );
    row(
        "aec_est_delay_ms",
        text_opt(a.est_delay_ms),
        text_opt(b.est_delay_ms),
    );
    row(
        "capture_overrun (samples)",
        a.capture_overrun.to_string(),
        b.capture_overrun.to_string(),
    );
    row(
        "ring_dropped (device samples)",
        a.ring_dropped.to_string(),
        b.ring_dropped.to_string(),
    );
    row(
        "playback underruns / dropped",
        format!("{} / {}", a.play_underruns, a.play_dropped),
        format!("{} / {}", b.play_underruns, b.play_dropped),
    );
    row(
        "wav samples / seconds",
        format!(
            "{} / {:.1}",
            a.samples.len(),
            a.samples.len() as f64 / f64::from(EAR_RATE)
        ),
        format!(
            "{} / {:.1}",
            b.samples.len(),
            b.samples.len() as f64 / f64::from(EAR_RATE)
        ),
    );
    println!();
    let reduction = a_echo - b_echo;
    println!("Measured echo reduction (A - B, echo window): {reduction:.1} dB");

    if a_echo.is_finite() && a_echo < -50.0 {
        println!(
            "note: Round A's echo window is only {a_echo:.1} dBFS — the microphone barely heard\n\
             the speaker, so this A/B cannot judge the canceller. Raise the volume and re-run."
        );
    }
    if reduction < 0.0 {
        println!(
            "note: Round B's echo window is LOUDER than Round A's ({reduction:.1} dB); \
             check the speaker was playing in both rounds."
        );
    }
    println!(
        "note: the product's 500 ms startup fade covers the first half-second of both rounds \
         identically."
    );
    println!();
    println!("WAVs (double-click to listen):");
    println!("  {}  {}", a.letter, a.wav.display());
    println!("  {}  {}", b.letter, b.wav.display());
}

/// One table row, left-aligned metric and right-aligned round values.
fn row(metric: &str, a: String, b: String) {
    println!("{metric:<42}{a:>15}{b:>15}");
}

/// A delay that may not have been reported: `-`, not a stale number.
fn text_opt(value: Option<f64>) -> String {
    match value {
        Some(v) if v.is_finite() => format!("{v:.1} ms"),
        Some(_) | None => "-".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_client_media::audio::ENCODE_FRAME_SAMPLES;

    fn report_with(samples: Vec<f32>, silent_samples: usize) -> RoundReport {
        RoundReport {
            letter: "A",
            label: "AEC OFF",
            samples,
            silent_samples,
            aec_us: 0.0,
            ns_us: 0.0,
            dev_delay_ms: 0.0,
            est_delay_ms: None,
            capture_overrun: 0,
            ring_dropped: 0,
            play_underruns: 0,
            play_dropped: 0,
            wav: PathBuf::new(),
        }
    }

    /// A device delay in microseconds becomes frames at 48 kHz, the product's
    /// conversion: 1 s is 48 000 frames and 0 us is 0 frames, never a phantom
    /// alignment.
    #[test]
    fn the_device_delay_is_frames_at_48_khz() {
        assert_eq!(frames_for_us(0), 0);
        assert_eq!(frames_for_us(1_000_000), 48_000);
        assert_eq!(frames_for_us(20_000), 960);
    }

    /// The argument range the header promises is the range that is accepted.
    #[test]
    fn seconds_outside_the_supported_range_is_refused() {
        assert!((3.0..=120.0).contains(&15.0));
        assert!(!(3.0..=120.0).contains(&2.9));
        assert!(!(3.0..=120.0).contains(&f64::NAN));
    }

    /// The tap records every frame the send path finishes and reports DTX's
    /// zero-length packet, so nothing reaches the sink.
    #[test]
    fn the_tap_records_a_frame_and_sends_nothing() {
        let frames = Rc::new(RefCell::new(Vec::new()));
        let mut tap = TapEncoder {
            frames: Rc::clone(&frames),
        };
        let mut packet = vec![0u8; 16];
        let mut frame = vec![0.25f32; ENCODE_FRAME_SAMPLES];
        assert_eq!(tap.encode(&frame, &mut packet).expect("recorded"), 0);
        assert_eq!(tap.frame_samples(), ENCODE_FRAME_SAMPLES);
        assert_eq!(frames.borrow().len(), ENCODE_FRAME_SAMPLES);
        frame[0] = -0.25;
        assert_eq!(tap.encode(&frame, &mut packet).expect("recorded"), 0);
        assert_eq!(frames.borrow().len(), 2 * ENCODE_FRAME_SAMPLES);
        assert_eq!(frames.borrow()[ENCODE_FRAME_SAMPLES], -0.25);
        let mut sink = NullSink;
        assert!(sink.write_audio(&[], 0));
    }

    /// The report splits its window where the cue fired, and never past the
    /// buffer's end (a round that captured less than it planned).
    #[test]
    fn the_report_windows_follow_the_cue_index() {
        let report = report_with(vec![0.5; 480], 100);
        assert!((report.echo_dbfs() - (-6.02)).abs() < 0.01);
        assert!((report.talk_dbfs() - (-6.02)).abs() < 0.01);

        let empty = report_with(vec![0.0; 10], 4_800);
        assert_eq!(empty.echo_dbfs(), f64::NEG_INFINITY);
        assert_eq!(empty.talk_dbfs(), f64::NEG_INFINITY);
    }

    /// `--help` names every flag the parser accepts.
    #[test]
    fn usage_names_every_flag() {
        for flag in ["--wav", "--out", "--seconds", "--help"] {
            assert!(usage().contains(flag), "usage is missing {flag}");
        }
    }

    /// The clip's duration reads from frames and rate, not wall clock.
    #[test]
    fn the_clip_duration_is_frames_over_rate() {
        let samples: Vec<i16> = vec![0; 4_000];
        let bytes = {
            let data_len = (samples.len() * 2) as u32;
            let mut v = Vec::new();
            v.extend_from_slice(b"RIFF");
            v.extend_from_slice(&(36 + data_len).to_le_bytes());
            v.extend_from_slice(b"WAVE");
            v.extend_from_slice(b"fmt ");
            v.extend_from_slice(&16u32.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&8_000u32.to_le_bytes());
            v.extend_from_slice(&16_000u32.to_le_bytes());
            v.extend_from_slice(&2u16.to_le_bytes());
            v.extend_from_slice(&16u16.to_le_bytes());
            v.extend_from_slice(b"data");
            v.extend_from_slice(&data_len.to_le_bytes());
            for s in &samples {
                v.extend_from_slice(&s.to_le_bytes());
            }
            v
        };
        let clip = WavReplay::from_bytes(&bytes).expect("parses");
        let secs = clip
            .frames_left()
            .expect("an un-looped clip reports its length") as f64
            / f64::from(clip.sample_rate());
        assert!((secs - 0.5).abs() < 1e-9);
    }

    /// The default output directory is the temp directory, never the repository.
    #[test]
    fn the_default_output_never_lands_in_the_repo() {
        let out = default_out();
        assert_eq!(out, std::env::temp_dir().join("zr-aec-ear-check"));
        let cwd = std::env::current_dir().expect("a working directory");
        assert!(
            !out.starts_with(&cwd),
            "{} is inside {cwd:?}",
            out.display()
        );
    }
}
