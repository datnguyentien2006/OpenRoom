//! Spot probes behind the receipt's "why preservation reads ~0 dB" reading.
//!
//! Not part of the held-out set. One scene, two engines, three near ends, each
//! run with the far end present and silent: the point is to separate *echo
//! cancellation* from *near-end suppression*.
//!
//! The column is **attenuation**, `20*log10(RMS(mic)/RMS(out))` over the
//! 0.5-3.0 s window — 0 dB means the near end came through untouched. It is
//! *not* the held-out set's `near_preservation_db`
//! (`10*log10(Pnear/P(out-near))`), so do not compare the numbers to the 20 dB
//! bar directly.
//!
//! If the near end is attenuated only when the far end is active, the cause is the
//! far-end-dependent suppressor, not a static filter. The same near end with a
//! silent far end is the control: it must pass through.
//!
//! Run: `cargo run --release --bin spot`

use aec3::nodes::audio::AudioFormat;
use aec3::pipelines::linear;
use sonora::config::EchoCanceller;
use sonora::{AudioProcessing, Config, StreamConfig};
use track1b_harness::{drive_raw, ms, rms, speech_like, FRAME, RATE};

/// A gated, harmonic "speech": three low harmonics plus two higher formants,
/// syllabic on/off. Not real speech; a stand-in with a pitch.
fn harmonic_speech(n: usize, f0: f32) -> Vec<f32> {
    let mut out = vec![0.0f32; n];
    for (t, v) in out.iter_mut().enumerate() {
        let ts = t as f32 / RATE as f32;
        let syll = ((ts * 4.0 * std::f32::consts::PI).sin() * 0.5 + 0.5).powf(2.0);
        let gate = if (ts * 2.2).fract() < 0.72 { 1.0 } else { 0.0 };
        let ph = 2.0 * std::f32::consts::PI * f0 * ts;
        let tone = 0.6 * ph.sin()
            + 0.3 * (2.0 * ph).sin()
            + 0.2 * (3.0 * ph).sin()
            + 0.15 * (8.0 * ph).sin()
            + 0.1 * (13.0 * ph).sin();
        *v = 0.09 * syll * gate * tone;
    }
    out
}

fn sonora_run(reference: &[f32], mic: &[f32]) -> Vec<f32> {
    let cfg = Config {
        echo_canceller: Some(EchoCanceller::default()),
        ..Default::default()
    };
    let sc = StreamConfig::new(RATE as u32, 1);
    let mut apm = AudioProcessing::builder()
        .config(cfg)
        .capture_config(sc)
        .render_config(sc)
        .build();
    let _ = apm.set_stream_delay_ms(60);
    drive_raw(reference, mic, |render, capture| {
        let mut rdest = vec![0.0f32; FRAME];
        let mut cdest = vec![0.0f32; FRAME];
        {
            let src = [render];
            let mut dst = [&mut rdest[..]];
            apm.process_render_f32(&src, &mut dst).unwrap();
        }
        {
            let src = [capture];
            let mut dst = [&mut cdest[..]];
            apm.process_capture_f32(&src, &mut dst).unwrap();
        }
        cdest
    })
}

fn aec3_run(reference: &[f32], mic: &[f32]) -> Vec<f32> {
    let format = AudioFormat::ten_ms(RATE as u32, 1);
    let mut pipeline = linear::builder(format, format)
        .initial_delay_ms(60)
        .enable_noise_suppression(false)
        .enable_high_pass_filter(true)
        .enable_gain_controller2(false)
        .enable_post_filter(false)
        .build()
        .unwrap();
    drive_raw(reference, mic, |render, capture| {
        pipeline.handle_render_frame(render).unwrap();
        let mut processed = vec![0.0f32; FRAME];
        if pipeline
            .process_capture_frame(capture, &mut processed)
            .unwrap()
        {
            processed
        } else {
            vec![0.0f32; FRAME]
        }
    })
}

fn attenuation_db(mic: &[f32], out: &[f32]) -> f32 {
    let a = ms(500);
    let b = ms(3000);
    20.0 * (rms(&mic[a..b]) / rms(&out[a..b]).max(1e-30)).log10()
}

fn probe(
    engine: &str,
    run: fn(&[f32], &[f32]) -> Vec<f32>,
    label: &str,
    reference: &[f32],
    near: &[f32],
) {
    let noise = speech_like(near.len(), 77);
    let mic: Vec<f32> = near.iter().zip(&noise).map(|(a, b)| a + b * 0.01).collect();
    let out = run(reference, &mic);
    // Same window as `attenuation_db`, so the printed columns reproduce atten_db.
    let (a, b) = (ms(500), ms(3000));
    println!(
        "[{engine:<6}] {label:<34} mic_rms={:.5} out_rms={:.5} atten_db={:>5.1}",
        rms(&mic[a..b]),
        rms(&out[a..b]),
        attenuation_db(&mic, &out)
    );
}

fn main() {
    let n = RATE * 3;
    let reference = speech_like(n, 8);
    let shaped: Vec<f32> = speech_like(n, 8 ^ 0x51ed)
        .iter()
        .map(|&x| x * 0.3)
        .collect();
    let harm140 = harmonic_speech(n, 140.0);
    let harm190 = harmonic_speech(n, 190.0);
    let silence = vec![0.0f32; n];

    for (engine, run) in [
        ("sonora", sonora_run as fn(&[f32], &[f32]) -> Vec<f32>),
        ("aec3", aec3_run as fn(&[f32], &[f32]) -> Vec<f32>),
    ] {
        println!("== {engine}: near-end attenuation over 0.5-3.0 s (20*log10 RMS(mic)/RMS(out)), far end present vs silent ==");
        probe(
            engine,
            run,
            "shaped near, render present",
            &reference,
            &shaped,
        );
        probe(engine, run, "shaped near, render silent", &silence, &shaped);
        probe(
            engine,
            run,
            "harmonic 140 Hz near, render present",
            &reference,
            &harm140,
        );
        probe(
            engine,
            run,
            "harmonic 140 Hz near, render silent",
            &silence,
            &harm140,
        );
        probe(
            engine,
            run,
            "harmonic 190 Hz near, render present",
            &reference,
            &harm190,
        );
        probe(
            engine,
            run,
            "harmonic 190 Hz near, render silent",
            &silence,
            &harm190,
        );
        println!();
    }
}
