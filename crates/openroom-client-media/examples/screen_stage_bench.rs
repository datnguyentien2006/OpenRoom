//! Per-stage cost of the shipped WGC screen path, measured on a live display.
//!
//! The converter and encoder have their own benches; what none of them measure
//! is the real chain the desktop client runs every frame: the WGC pull, the
//! D3D11 staging copy + map, BGRA -> I420, a stand-in for the desktop Stage
//! preview publish, and the OpenH264 screen encode. The example runs the
//! shipped WgcScreen and OpenH264Encoder::screen_encoder capture/convert/encode
//! calls plus the preview stand-in, paced at the share's frame rate. It prints
//! p50/p95/max for the copy+map, convert, publish and encode stages, the whole
//! per-frame total (which includes the WGC pull), and the frames that overran
//! the interval.
//!
//! It needs an interactive desktop (WGC delivers nothing in a service session)
//! and the screen backend:
//!
//!   cargo run --release -p openroom-client-media --features screen-wgc --example screen_stage_bench --target x86_64-pc-windows-msvc -- 60 24
//!
//! It is a manual probe, not part of the gate: no assertions, and the numbers
//! are the machine's, not a claim about every machine.

#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
mod real {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use openroom_client_media::capture::Capture;
    use openroom_client_media::encode::{
        OpenH264Encoder, SCREEN_1080P, SCREEN_1080P_BPS, VideoEncoder,
    };
    use openroom_client_media::screen::fit_even;
    use openroom_client_media::screen_wgc::WgcScreen;

    struct Stats {
        samples: Vec<f64>,
    }

    impl Stats {
        fn new() -> Self {
            Self {
                samples: Vec::new(),
            }
        }
        fn push(&mut self, d: Duration) {
            self.samples.push(d.as_secs_f64() * 1e3);
        }
        fn mean(&self) -> f64 {
            if self.samples.is_empty() {
                0.0
            } else {
                self.samples.iter().sum::<f64>() / self.samples.len() as f64
            }
        }
        fn percentile(&self, p: f64) -> f64 {
            if self.samples.is_empty() {
                return 0.0;
            }
            let mut v = self.samples.clone();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let rank = (p * v.len() as f64).ceil() as usize;
            v[rank.saturating_sub(1).min(v.len() - 1)]
        }
        fn max(&self) -> f64 {
            self.samples.iter().copied().fold(0.0, f64::max)
        }
    }

    pub fn run() {
        let seconds: f64 = std::env::args()
            .nth(1)
            .and_then(|a| a.parse().ok())
            .unwrap_or(60.0);
        let fps: u32 = std::env::args()
            .nth(2)
            .and_then(|a| a.parse().ok())
            .unwrap_or(24);
        if !seconds.is_finite() || seconds <= 0.0 {
            eprintln!(
                "screen_stage_bench: seconds must be a positive finite number, got {seconds}"
            );
            std::process::exit(2);
        }
        // `screen_encoder` clamps the rate to >= 1; without the same clamp here
        // `1.0 / fps` is infinite and `Duration::from_secs_f64` panics.
        let fps = fps.max(1);

        let mut source = match WgcScreen::open_primary() {
            Ok(source) => source,
            Err(e) => {
                eprintln!("screen_stage_bench: could not open the primary display: {e}");
                std::process::exit(1);
            }
        };
        let (src_w, src_h) = source.dimensions();
        let (w, h) = fit_even(src_w, src_h, SCREEN_1080P.0, SCREEN_1080P.1);
        source.set_target_size(w, h);
        let bps = SCREEN_1080P_BPS;
        let mut encoder = match OpenH264Encoder::screen_encoder(w, h, fps, bps) {
            Ok(encoder) => encoder,
            Err(e) => {
                eprintln!("screen_stage_bench: could not build the screen encoder: {e}");
                std::process::exit(1);
            }
        };
        // A stand-in for the desktop's `PreviewSlot` (this crate cannot depend
        // on `openroom-desktop`): a bare `Arc<YuvFrame>` in the same lock-and-store
        // shape measures the same publish cost.
        let preview: Arc<Mutex<Option<Arc<openroom_client_media::frame::YuvFrame>>>> =
            Arc::new(Mutex::new(None));

        println!(
            "screen_stage_bench: live WGC per-stage cost (os={} arch={} profile={} parallelism={})",
            std::env::consts::OS,
            std::env::consts::ARCH,
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(0),
        );
        println!(
            "display: {}x{} -> encode {}x{} at {} fps, target {} bps, {} s",
            src_w, src_h, w, h, fps, bps, seconds
        );

        let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
        let mut frame_ms = Stats::new();
        let mut copy_ms = Stats::new();
        let mut convert_ms = Stats::new();
        let mut publish_ms = Stats::new();
        let mut encode_ms = Stats::new();
        let mut total_ms = Stats::new();

        let mut pulled: u32 = 0;
        let mut empty: u32 = 0;
        let mut encoded: u32 = 0;
        let mut skipped: u32 = 0;
        let mut keyframes: u32 = 0;
        let mut key_bytes: u64 = 0;
        let mut delta_bytes: u64 = 0;
        let mut over_budget: u32 = 0;
        let mut ticks: u64 = 0;

        let started = Instant::now();
        let mut next = Instant::now();
        while started.elapsed().as_secs_f64() < seconds {
            let tick = Instant::now();
            ticks += 1;
            match source.frame(started.elapsed()) {
                Some(frame) => {
                    pulled += 1;
                    let (copy, convert) = source.last_stage_costs();
                    copy_ms.push(copy);
                    convert_ms.push(convert);
                    frame_ms.push(tick.elapsed());

                    let publish_started = Instant::now();
                    let frame = Arc::new(frame);
                    if let Ok(mut slot) = preview.lock() {
                        *slot = Some(Arc::clone(&frame));
                    }
                    publish_ms.push(publish_started.elapsed());

                    let encode_started = Instant::now();
                    let result = encoder.encode(&frame, false);
                    encode_ms.push(encode_started.elapsed());
                    match result {
                        Ok(Some(unit)) => {
                            encoded += 1;
                            if unit.keyframe {
                                keyframes += 1;
                                key_bytes += unit.bytes.len() as u64;
                            } else {
                                delta_bytes += unit.bytes.len() as u64;
                            }
                        }
                        Ok(None) => skipped += 1,
                        Err(e) => {
                            eprintln!("screen_stage_bench: encode failed: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                None => empty += 1,
            }
            let total = tick.elapsed();
            total_ms.push(total);
            if total > interval {
                over_budget += 1;
            }
            let (deadline, wait) = pace(next, Instant::now(), interval);
            next = deadline;
            if let Some(wait) = wait {
                std::thread::sleep(wait);
            }
        }
        let wall = started.elapsed().as_secs_f64();

        let media_s = f64::from(encoded) / f64::from(fps);
        let kbps = if media_s > 0.0 {
            (key_bytes + delta_bytes) as f64 * 8.0 / media_s / 1000.0
        } else {
            0.0
        };
        let delta_count = encoded.saturating_sub(keyframes).max(1);

        println!("ticks: {ticks}");
        println!("pulled: {pulled} ({empty} empty)");
        println!("encoded: {encoded} (skipped {skipped}, {keyframes} keyframes)");
        println!("pulled_fps_wall: {:.1}", pulled as f64 / wall);
        println!("encoded_fps_wall: {:.1}", encoded as f64 / wall);
        println!("over_interval_frames: {over_budget}/{ticks}");
        println!(
            "frame_total_ms: p50 {:.2} p95 {:.2} max {:.2} avg {:.2}",
            frame_ms.percentile(0.50),
            frame_ms.percentile(0.95),
            frame_ms.max(),
            frame_ms.mean()
        );
        println!(
            "d3d11_copy_map_ms: p50 {:.2} p95 {:.2} max {:.2} avg {:.2}",
            copy_ms.percentile(0.50),
            copy_ms.percentile(0.95),
            copy_ms.max(),
            copy_ms.mean()
        );
        println!(
            "bgra_to_i420_ms: p50 {:.2} p95 {:.2} max {:.2} avg {:.2}",
            convert_ms.percentile(0.50),
            convert_ms.percentile(0.95),
            convert_ms.max(),
            convert_ms.mean()
        );
        println!(
            "preview_publish_ms: p50 {:.3} p95 {:.3} max {:.3} avg {:.3}",
            publish_ms.percentile(0.50),
            publish_ms.percentile(0.95),
            publish_ms.max(),
            publish_ms.mean()
        );
        println!(
            "encode_ms: p50 {:.2} p95 {:.2} max {:.2} avg {:.2}",
            encode_ms.percentile(0.50),
            encode_ms.percentile(0.95),
            encode_ms.max(),
            encode_ms.mean()
        );
        println!(
            "tick_total_ms: p50 {:.2} p95 {:.2} max {:.2} avg {:.2}",
            total_ms.percentile(0.50),
            total_ms.percentile(0.95),
            total_ms.max(),
            total_ms.mean()
        );
        println!("achieved_bitrate_kbps: {kbps:.0}");
        println!(
            "keyframe_kb_avg: {:.1}",
            if keyframes > 0 {
                key_bytes as f64 / f64::from(keyframes) / 1024.0
            } else {
                0.0
            }
        );
        println!(
            "delta_kb_avg: {:.1}",
            delta_bytes as f64 / f64::from(delta_count) / 1024.0
        );
        let ok = pulled > 0 && encoded > 0;
        println!("pipeline_ok: {ok}");
        if !ok {
            // No frame pulled or none encoded: a service session, a static
            // desktop WGC never delivered, or an over-short window. Not a pass.
            std::process::exit(1);
        }
    }

    fn pace(next: Instant, now: Instant, interval: Duration) -> (Instant, Option<Duration>) {
        let target = next + interval;
        if target > now {
            (target, Some(target - now))
        } else if now.duration_since(target) > interval {
            (now, None)
        } else {
            (target, None)
        }
    }
}

fn main() {
    #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
    real::run();

    #[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
    {
        eprintln!(
            "screen_stage_bench: needs the Windows screen backend.\n\
             Windows: cargo run --release -p openroom-client-media --features screen-wgc \
             --example screen_stage_bench --target x86_64-pc-windows-msvc -- 60 24"
        );
        std::process::exit(2);
    }
}
