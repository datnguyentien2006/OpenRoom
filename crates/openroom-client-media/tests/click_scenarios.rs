//! The click scenarios, measured with the calibrated metric (spec 2.2/2.5).
//!
//! Every case here is a virtual-time run of the real signal path the client
//! runs — a tone through [`Mixer`], pulled by a device clock of the stated
//! period, with the device boundary's [`BoundaryConceal`] applied to what the
//! mixer could not supply. Nothing is mocked: `Mixer::mix` is the code that runs
//! in the meeting, and `BoundaryConceal::render` is what the cpal callback calls.
//!
//! The assertion is the operator-facing number, not a proxy. `crackle_events`
//! is the same measurement as `scripts/audio-crackle-metric.py` (`k = 0.8`, a
//! 40 ms local-RMS envelope, a 10 ms refractory), whose calibration on the six
//! labelled ear recordings is in that script's docstring and in
//! `docs/desktop-acceptance.md`. A concealed shortfall must produce **zero**
//! events; the same shortfall filled with zeros must produce some, which is what
//! keeps the zero meaningful.

use openroom_client_media::audio::Pcm;
use openroom_client_media::conceal::BoundaryConceal;
use openroom_client_media::mixer::Mixer;

const RATE: u32 = 48_000;
const CHANNELS: usize = 1;
const PACKET: usize = 960; // 20 ms at 48 kHz
const K: f32 = 0.8;
const ENV_MS: usize = 40;
const REFRACTORY_MS: usize = 10;

/// Tiny local-RMS floor, in full scale (-80 dBFS). A relative test with no floor
/// fires on numerical dust: in a synthetic silence the envelope is 1e-30 and so
/// is every difference, and the ratio is meaningless. Real captures always carry
/// a 16-bit noise floor (~3e-5), which this sits below.
const FLOOR: f32 = 1e-4;

/// The speech-valid crackle metric, exactly as `scripts/audio-crackle-metric.py`
/// computes it: normalized second-difference outliers, one event per 10 ms.
fn crackle_events(x: &[f32], site: &str) -> usize {
    let n = x.len();
    if n < 3 {
        return 0;
    }
    let hop = (RATE as usize * ENV_MS / 1000).max(1);
    let refractory = (RATE as usize * REFRACTORY_MS / 1000).max(1);
    let mut events = 0usize;
    let mut prev1 = x[0];
    let mut prev2 = x[0];
    let mut last: isize = -(refractory as isize);
    let mut i = 0usize;
    while i < n {
        let j = (i + hop).min(n);
        let rms = (x[i..j].iter().map(|v| v * v).sum::<f32>() / (j - i) as f32).sqrt();
        let threshold = (K * rms).max(FLOOR);
        for (t, &v) in x.iter().enumerate().take(j).skip(i) {
            let d = (v - 2.0 * prev1 + prev2).abs();
            if d > threshold && (t as isize - last) >= refractory as isize {
                events += 1;
                last = t as isize;
            }
            prev2 = prev1;
            prev1 = v;
        }
        i = j;
    }
    if events > 0 {
        eprintln!(
            "{site}: {events} click events in {:.1}s ({:.1}/min)",
            n as f64 / RATE as f64,
            events as f64 / (n as f64 / RATE as f64) * 60.0
        );
        if std::env::var("OPENROOM_CLICK_DEBUG").is_ok() {
            let hop = (RATE as usize * ENV_MS / 1000).max(1);
            let refractory = (RATE as usize * REFRACTORY_MS / 1000).max(1);
            let mut prev1 = x[0];
            let mut prev2 = x[0];
            let mut last: isize = -(refractory as isize);
            let mut i = 0usize;
            let mut shown = 0;
            while i < n && shown < 12 {
                let j = (i + hop).min(n);
                let rms = (x[i..j].iter().map(|v| v * v).sum::<f32>() / (j - i) as f32).sqrt();
                let threshold = (K * rms).max(FLOOR);
                for (t, &v) in x.iter().enumerate().take(j).skip(i) {
                    let d = (v - 2.0 * prev1 + prev2).abs();
                    if d > threshold && (t as isize - last) >= refractory as isize {
                        let a = t.saturating_sub(3);
                        let b = (t + 4).min(n);
                        eprintln!(
                            "  event at {t} ({:.4}s) d={d:.4} thr={threshold:.4} samples={:?}",
                            t as f64 / RATE as f64,
                            &x[a..b]
                        );
                        shown += 1;
                        last = t as isize;
                    }
                    prev2 = prev1;
                    prev1 = v;
                }
                i = j;
            }
        }
    }
    events
}

/// What the device does and what the producer does, in virtual time.
#[derive(Clone, Copy)]
struct Sim {
    /// The device's pull period.
    period_ms: f64,
    /// Peak deviation added to each pull period, in milliseconds.
    jitter_ms: f64,
    /// The producer's clock error: 200 ppm fast means it owes 200 ppm more
    /// frames per second than the device consumes.
    drift_ppm: f64,
    /// `(start seconds, length ms)` producer stalls: speech is due but not sent.
    stalls: &'static [(f64, f64)],
    /// `(speech seconds, silence seconds)` talkspurts; `None` is continuous.
    bursts: Option<(f64, f64)>,
    /// Apply the device boundary's concealment, or fill the hole with zeros.
    conceal: bool,
    /// How much audio is queued before the device starts pulling. The client's
    /// pacer keeps a lead (80 ms by default, `OPENROOM_AUDIO_LEAD_MS`); without it the
    /// device starves at every packet boundary and the test would measure the
    /// harness, not the client.
    lead_ms: f64,
    seconds: f64,
}

/// One 20 ms packet of the test tone. Two partials at exactly 300 and 700 Hz, so
/// a 960-sample packet loops without a seam, and a quarter-cycle phase so the
/// packet boundary lands on a peak rather than a zero crossing — an underrun at
/// a zero crossing is inaudible by construction and would make the control weak.
fn tone_at(base: usize, frames: usize) -> Vec<f32> {
    const TAU: f32 = std::f32::consts::TAU;
    let inc1 = TAU * 300.0 / RATE as f32;
    let inc2 = TAU * 700.0 / RATE as f32;
    (0..frames)
        .map(|k| {
            let i = (base + k) as f32;
            let s = (i * inc1 + std::f32::consts::FRAC_PI_2).sin() * 0.30
                + (i * inc2 + std::f32::consts::FRAC_PI_2).sin() * 0.20;
            s * 0.9
        })
        .collect()
}

fn tone_packet(base: u64) -> Pcm {
    let mut pcm = Pcm::new(RATE, CHANNELS as u16);
    pcm.samples.extend(tone_at(base as usize, PACKET));
    pcm
}

/// Run the chain and return what the device played, sample for sample.
fn simulate(cfg: Sim) -> Vec<f32> {
    let mut mix = Mixer::new(RATE, CHANNELS as u16).expect("mixer");
    let mut conceal = BoundaryConceal::new(CHANNELS);
    let mut played: Vec<f32> = Vec::new();
    let mut owed = 0.0f64; // frames the producer has not sent yet
    let mut sent = 0u64; // absolute frame index of the next packet
    let mut t = 0.0f64; // device time, seconds
    let mut pull = 0u64;

    // The lead, exactly as the pacer primes it.
    let lead_packets = (cfg.lead_ms / 20.0).round() as u64;
    for _ in 0..lead_packets {
        mix.push("speaker", &tone_packet(sent)).expect("push");
        sent += PACKET as u64;
    }

    while t < cfg.seconds {
        // A deterministic ±jitter: a triangle wave, so the run is repeatable
        // without a random number generator in the test.
        let phase = (pull % 8) as f64 / 8.0;
        let jitter = (phase * 2.0 - 1.0) * cfg.jitter_ms;
        let period_ms = (cfg.period_ms + jitter).max(1.0);
        let period_s = period_ms / 1000.0;

        // The producer: what it owes by the end of this period, at its clock.
        owed += period_s * RATE as f64 * (1.0 + cfg.drift_ppm * 1e-6);
        let stalled = cfg
            .stalls
            .iter()
            .any(|&(at, len)| t >= at && t < at + len / 1000.0);
        if !stalled {
            while owed >= PACKET as f64 {
                let speech = match cfg.bursts {
                    None => true,
                    Some((on, off)) => {
                        let cycle = on + off;
                        let at = t % cycle;
                        at < on
                    }
                };
                if speech {
                    mix.push("speaker", &tone_packet(sent)).expect("push");
                }
                // During silence the sender sends nothing: the mixer starves,
                // which is the honest model of a talkspurt boundary.
                sent += PACKET as u64;
                owed -= PACKET as f64;
            }
        }

        // The device: one pull, whatever the producer managed.
        let frames = ((period_s * RATE as f64).round() as usize).max(1);
        let mut buf = vec![0.0f32; frames * CHANNELS];
        let before = mix.stats().starved_frames;
        mix.mix(&mut buf).expect("mix");
        let starved = (mix.stats().starved_frames - before) as usize;
        let got = buf.len() - starved;
        if cfg.conceal {
            conceal.render(&mut buf, got, CHANNELS);
        }
        played.extend_from_slice(&buf);

        t += period_s;
        pull += 1;
    }
    played
}

const CONTINUOUS: Sim = Sim {
    period_ms: 20.0,
    jitter_ms: 0.0,
    drift_ppm: 0.0,
    stalls: &[],
    bursts: None,
    conceal: true,
    lead_ms: 80.0,
    seconds: 4.0,
};

/// A clean run is the control: if the metric fired here it would measure the
/// tone, not a click.
#[test]
fn a_clean_run_has_no_click_events() {
    let played = simulate(CONTINUOUS);
    assert_eq!(crackle_events(&played, "clean"), 0);
    assert!(
        played.iter().any(|s| s.abs() > 0.2),
        "the control must actually carry audio"
    );
}

/// 5, 20 and 50 ms holes at the device boundary — the three the spec names,
/// measured where they happen. The concealed buffer has no events; the
/// zero-filled one has them, so the zero is not vacuous.
#[test]
fn device_boundary_holes_of_five_twenty_and_fifty_ms_are_inaudible() {
    let tone: Vec<f32> = tone_packet(0).samples;
    assert!(
        tone.iter().any(|s| s.abs() > 0.2),
        "the tone must be audible"
    );

    for &hole_ms in &[5usize, 20, 50] {
        let hole = RATE as usize * hole_ms / 1000;
        // A hole cannot be longer than the pull that contains it, so the 50 ms
        // case pulls 50 ms at a time (a device period the spec names anyway).
        let frames = PACKET.max(hole);
        let pulls = 2 * RATE as usize / frames;
        let mut bare_events = 0usize;
        // Sweep the hole across the 20 ms period: the concealed case must be
        // silent at every phase, and the zero fill must be measurable at some,
        // which is what keeps the zero from being an accident of the waveform.
        for phase in 0..8usize {
            let tone_start = phase * frames / 8;
            let mut conceal = BoundaryConceal::new(CHANNELS);
            let mut played = Vec::new();
            let mut bare = Vec::new();
            let mut offset = 0usize;
            for pull in 0..pulls {
                let mut buf = vec![0.0f32; frames];
                let got = if pull == pulls / 2 {
                    frames - hole
                } else {
                    frames
                };
                for k in 0..got {
                    buf[k] = tone[(tone_start + offset + k) % tone.len()];
                }
                let mut shaped = buf.clone();
                conceal.render(&mut shaped, got, CHANNELS);
                played.extend_from_slice(&shaped);
                bare.extend_from_slice(&buf);
                offset += got;
            }
            assert_eq!(
                crackle_events(&played, &format!("concealed {hole_ms}ms phase{phase}")),
                0,
                "a {hole_ms} ms hole at phase {phase} must be concealed, not stepped"
            );
            bare_events += crackle_events(&bare, &format!("zero-fill {hole_ms}ms phase{phase}"));
        }
        assert!(
            bare_events > 0,
            "the zero fill must be measurable somewhere in the period, \
             else the metric is blind ({hole_ms} ms)"
        );
    }
}

/// Producer stalls longer than the pacer's lead: 100, 150 and 300 ms, which
/// starve the device for 20, 70 and 220 ms.
#[test]
fn device_underruns_past_the_lead_are_concealed_without_a_click() {
    for &len_ms in &[100.0f64, 150.0, 300.0] {
        let mut cfg = CONTINUOUS;
        // Several stalls, so the zero-fill control does not depend on the tone's
        // phase at one arbitrary instant.
        cfg.stalls = match len_ms as u32 {
            100 => &[(1.0, 100.0), (1.4, 100.0), (1.9, 100.0), (2.3, 100.0)],
            150 => &[(1.0, 150.0), (1.4, 150.0), (1.9, 150.0), (2.3, 150.0)],
            _ => &[(1.0, 300.0), (1.9, 300.0)],
        };
        cfg.conceal = true;
        let concealed = crackle_events(&simulate(cfg), &format!("concealed stall {len_ms}ms"));
        assert_eq!(concealed, 0, "a {len_ms} ms stall must not click");

        cfg.conceal = false;
        let bare = crackle_events(&simulate(cfg), &format!("zero-fill stall {len_ms}ms"));
        assert!(
            bare > 0,
            "the zero fill must be measurable at {len_ms} ms, else the metric is blind"
        );
    }
}

/// The device asks on its own clock: 10, 20 and 40 ms periods, each with jitter,
/// and one short stall in every run.
#[test]
fn device_pull_periods_of_ten_twenty_forty_ms_with_jitter_do_not_click() {
    for &period in &[10.0f64, 20.0, 40.0] {
        let mut cfg = CONTINUOUS;
        cfg.period_ms = period;
        cfg.jitter_ms = period * 0.15;
        cfg.stalls = &[(1.2, 15.0)];
        let played = simulate(cfg);
        assert_eq!(
            crackle_events(&played, &format!("pull {period}ms")),
            0,
            "pull period {period} ms with jitter must not click"
        );
    }
}

/// A talkspurt starts after 300 ms of silence, where the sender stops sending.
#[test]
fn a_talkspurt_starting_after_silence_does_not_click() {
    let mut cfg = CONTINUOUS;
    cfg.bursts = Some((0.4, 0.3));
    cfg.conceal = true;
    assert_eq!(
        crackle_events(&simulate(cfg), "talkspurt"),
        0,
        "the fade-in at a talkspurt start is what makes this zero"
    );

    cfg.conceal = false;
    assert!(
        crackle_events(&simulate(cfg), "talkspurt zero-fill") > 0,
        "without the fade the burst start is a step, and the metric must see it"
    );
}

/// The producer's clock is off by 200 ppm either way; the device keeps pulling.
#[test]
fn two_hundred_ppm_drift_either_way_does_not_click() {
    for &drift in &[-200.0f64, 200.0] {
        let mut cfg = CONTINUOUS;
        cfg.drift_ppm = drift;
        cfg.bursts = Some((0.5, 0.25));
        assert_eq!(
            crackle_events(&simulate(cfg), &format!("drift {drift}ppm")),
            0,
            "{drift} ppm must not click"
        );
    }
}

/// After a producer stall the queued speech arrives at once and the device
/// catches up with a deep queue, which is the catch-up case.
#[test]
fn a_catch_up_after_a_stall_does_not_click() {
    let mut cfg = CONTINUOUS;
    cfg.stalls = &[(1.0, 120.0)];
    assert_eq!(
        crackle_events(&simulate(cfg), "catch-up"),
        0,
        "the burst of late packets must not click when it reaches the device"
    );
}
