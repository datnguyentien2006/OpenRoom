//! Held-out set through **aec3 0.4.0**'s linear pipeline with the candidate-grade
//! chain only: high-pass + AEC3 (the HPF is enabled explicitly; the pipeline
//! default is already on), with NS, AGC2 and the post filter off.
//!
//! Run: `cargo run --release --bin aec3_rs`

use aec3::nodes::audio::AudioFormat;
use aec3::pipelines::linear;
use track1b_harness::{cases, drive, print_table, score, FRAME, RATE};

fn main() {
    let format = AudioFormat::ten_ms(RATE as u32, 1);

    let mut rows = Vec::new();
    for case in cases() {
        let mut pipeline = linear::builder(format, format)
            .initial_delay_ms(case.delay_ms())
            .enable_noise_suppression(false)
            .enable_high_pass_filter(true)
            .enable_gain_controller2(false)
            .enable_post_filter(false)
            .build()
            .unwrap();

        let out = drive(&case, |render, capture| {
            pipeline.handle_render_frame(render).unwrap();
            let mut processed = vec![0.0f32; FRAME];
            let produced = pipeline
                .process_capture_frame(capture, &mut processed)
                .unwrap();
            if produced {
                processed
            } else {
                vec![0.0f32; FRAME]
            }
        });

        rows.push(score(&case, &out));
    }

    print_table("aec3 0.4.0 (linear pipeline, high-pass + AEC3)", &rows);
}
