//! Pull frames from a real camera and print what came back.
//!
//! This is the tool the manual checklist's camera rows run
//! (`docs/desktop-manual-checklist.md` §1). It exists because the adapters are
//! compile-checked only in CI: nothing here has a camera, so the first time
//! either adapter meets a device it is on the operator's machine, and this is
//! what they run.
//!
//! ```text
//! cargo run -p openroom-client-media --features camera-v4l   --example camera_probe
//! cargo run -p openroom-client-media --features camera-v4l,camera-pipewire --example camera_probe
//! cargo run -p openroom-client-media --features camera-mf    --example camera_probe
//! ```
//!
//! Arguments, all optional: `[width] [height] [frames]`. It opens the first
//! camera, asks for `width × height`, and pulls `frames` frames (default 60,
//! paced at 30 fps), printing the negotiated size, how many pulls returned a
//! frame, and the luma range across them — a blank or frozen camera shows as a
//! flat range, which is exactly the failure a compile cannot catch.
//!
//! It then spends five seconds polling for the device's own cadence and prints
//! the mean frame interval in ms and fps. The fixed 33 ms loop cannot show that
//! rate: a device that delivers every 60 ms is not "half broken", it is 16.67
//! fps, and the pull count alone reads it as 50% success.

#[cfg(any(
    all(target_os = "linux", feature = "camera-v4l"),
    all(target_os = "windows", feature = "camera-mf")
))]
mod real {
    use std::time::Duration;

    use openroom_client_media::capture::Capture;
    #[cfg(all(target_os = "linux", feature = "camera-v4l"))]
    use openroom_client_media::device_select::DeviceSelection;

    /// Open the default camera for this OS. On Linux that is the orchestrator, so
    /// the probe measures the same PipeWire-preferred path the product uses.
    fn open_default(width: u32, height: u32) -> Result<Box<dyn Capture>, String> {
        #[cfg(all(target_os = "windows", feature = "camera-mf"))]
        {
            openroom_client_media::camera_mf::MfCamera::first(width, height)
                .map(|c| Box::new(c) as Box<dyn Capture>)
                .map_err(|e| e.to_string())
        }
        #[cfg(all(target_os = "linux", feature = "camera-v4l"))]
        {
            openroom_client_media::camera_backend::open_selected(
                &DeviceSelection::Default,
                width,
                height,
            )
        }
    }

    pub fn run() {
        let mut args = std::env::args().skip(1);
        let width: u32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(640);
        let height: u32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(360);
        let frames: u32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(60);

        let mut camera = match open_default(width, height) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("camera_probe: could not open a camera: {e}");
                std::process::exit(1);
            }
        };
        let (w, h) = camera.dimensions();
        println!("requested {width}x{height}, negotiated {w}x{h}");

        let interval = Duration::from_millis(33);
        let mut got = 0u32;
        let mut empty = 0u32;
        let (mut lo, mut hi) = (u8::MAX, u8::MIN);
        for i in 0..frames {
            let now = interval * i;
            match camera.frame(now) {
                Some(frame) => {
                    got += 1;
                    // Mean luma as a coarse "is there a picture" probe.
                    let sum: u64 = frame.y.iter().map(|&b| u64::from(b)).sum();
                    let mean = (sum / frame.y.len().max(1) as u64) as u8;
                    lo = lo.min(mean);
                    hi = hi.max(mean);
                }
                None => empty += 1,
            }
            std::thread::sleep(interval);
        }
        println!("pulled {got}/{frames} frames ({empty} empty), mean luma {lo}..{hi}");
        if hi.saturating_sub(lo) <= 1 && got > 1 {
            println!(
                "warning: the picture never changed — a cover over the lens, or a stalled device"
            );
        }

        // Second phase: the device's own cadence. The loop above asks at a fixed
        // 33 ms, so "pulled N of M" is the probe's rate against whatever the
        // device delivers, and a device that delivers every 60 ms reads as ~50%
        // success rather than as 16.67 fps. `frame` never blocks and a `Some` is
        // exactly one delivered sample, so polling faster than the device and
        // timing the arrivals measures the device's interval, not the probe's.
        let window = Duration::from_secs(5);
        let start = std::time::Instant::now();
        let mut arrivals: Vec<Duration> = Vec::new();
        while start.elapsed() < window {
            let at = start.elapsed();
            if camera.frame(at).is_some() {
                arrivals.push(at);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if arrivals.len() < 2 {
            println!(
                "cadence: {} samples in {} s — too few to time",
                arrivals.len(),
                window.as_secs()
            );
        } else {
            let mut gaps: Vec<f64> = arrivals
                .windows(2)
                .map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0)
                .collect();
            gaps.sort_by(|a, b| a.total_cmp(b));
            let span = (*arrivals.last().unwrap() - arrivals[0]).as_secs_f64();
            let mean_ms = span * 1000.0 / gaps.len() as f64;
            println!(
                "cadence: {} samples in {span:.2} s, mean {mean_ms:.2} ms/frame ({:.2} fps), \
                 gap p50 {:.1} ms, min {:.1} ms, max {:.1} ms",
                arrivals.len(),
                1000.0 / mean_ms,
                gaps[gaps.len() / 2],
                gaps[0],
                gaps[gaps.len() - 1],
            );
        }
    }
}

fn main() {
    #[cfg(any(
        all(target_os = "linux", feature = "camera-v4l"),
        all(target_os = "windows", feature = "camera-mf")
    ))]
    real::run();

    #[cfg(not(any(
        all(target_os = "linux", feature = "camera-v4l"),
        all(target_os = "windows", feature = "camera-mf")
    )))]
    {
        eprintln!(
            "camera_probe: no camera backend in this build.\n\
             Linux:   cargo run -p openroom-client-media --features camera-v4l --example camera_probe\n\
             Windows: cargo run -p openroom-client-media --features camera-mf  --example camera_probe"
        );
        std::process::exit(2);
    }
}
