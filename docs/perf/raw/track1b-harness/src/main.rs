//! Held-out set through **sonora 0.3.0**'s APM with the echo canceller as the only
//! configured submodule: NS, AGC2 and the post filter are off, and the AEC default
//! `enforce_high_pass_filtering = true` turns the APM high-pass on, so the chain is
//! high-pass + AEC3 — the same submodule set as the `aec3_rs` bin.
//!
//! Run: `cargo run --release --bin track1b-harness`

use sonora::config::EchoCanceller;
use sonora::{AudioProcessing, Config, StreamConfig};
use track1b_harness::{cases, drive, print_table, score, FRAME, RATE};

fn main() {
    let cfg = Config {
        echo_canceller: Some(EchoCanceller::default()),
        ..Default::default()
    };

    let mut rows = Vec::new();
    for case in cases() {
        let sc = StreamConfig::new(RATE as u32, 1);
        let mut apm = AudioProcessing::builder()
            .config(cfg.clone())
            .capture_config(sc)
            .render_config(sc)
            .build();
        let _ = apm.set_stream_delay_ms(case.delay_ms());

        let out = drive(&case, |render, capture| {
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
        });

        rows.push(score(&case, &out));
    }

    print_table("sonora 0.3.0 / sonora-aec3 (APM, high-pass + AEC3)", &rows);
}
