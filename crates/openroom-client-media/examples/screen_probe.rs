//! Pull frames from a display or a window through Windows Graphics Capture.
//!
//! This is the device proof for the WGC backend, the screen twin of
//! examples/camera_probe.rs:
//!
//!     cargo run -p openroom-client-media --features screen-wgc --example screen_probe
//!     cargo run -p openroom-client-media --features screen-wgc --example screen_probe -- --list
//!     cargo run -p openroom-client-media --features screen-wgc --example screen_probe -- --window 0x1A2B [frames] [dump.pgm]
//!
//! `--list` prints the same rows the share picker offers - the index, the
//! `CaptureTarget` a share would open, and the label - and exits without
//! capturing, which is how a window row's handle is discovered on a real
//! desktop. `--window` captures that window instead of the primary display.
//!
//! Otherwise the first argument is a frame count (default 60), paced at 30 fps,
//! and the second writes the last frame's luma plane as a binary PGM for an eye
//! check. It prints the target's size at open, how many pulls returned a frame,
//! and the luma distribution across them - a frozen or protected desktop shows
//! as a flat range or a single value, which is exactly the failure a compile
//! cannot catch. It needs an interactive desktop; in a service session WGC
//! delivers nothing and the probe exits non-zero.

#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
mod real {
    use std::io::Write;
    use std::time::Duration;

    use openroom_client_media::capture::Capture;
    use openroom_client_media::screen_source::{CaptureTarget, ScreenSource};
    use openroom_client_media::screen_wgc::WgcScreen;

    /// A handle as the picker prints it (`0x…`) or as a plain decimal.
    fn parse_handle(raw: &str) -> Option<u64> {
        match raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
            Some(hex) => u64::from_str_radix(hex, 16).ok(),
            None => raw.parse().ok(),
        }
    }

    pub fn run() {
        let mut argv: Vec<String> = std::env::args().skip(1).collect();

        // `--list` answers "what can I share" with no capture at all: the
        // enumeration is the backend's own, so the rows are the picker's rows.
        if argv.iter().any(|arg| arg == "--list") {
            let rows = ScreenSource::targets();
            println!("{} shareable target(s)", rows.len());
            for (index, (target, label)) in rows.iter().enumerate() {
                println!("{index:>2}  {target:<20}  {label:?}");
            }
            return;
        }

        // `--window <hwnd>` selects a window; the remaining arguments keep
        // their meaning, so a window probe takes the same frame count and dump
        // path as a display probe.
        let mut target = CaptureTarget::Primary;
        if let Some(pos) = argv.iter().position(|arg| arg == "--window") {
            let raw = match argv.get(pos + 1) {
                Some(raw) => raw.clone(),
                None => {
                    eprintln!("screen_probe: --window needs an HWND (decimal or 0x-prefixed)");
                    std::process::exit(2);
                }
            };
            match parse_handle(&raw) {
                Some(handle) => {
                    target = CaptureTarget::Window {
                        hwnd: handle,
                        process_name: String::new(),
                        class_name: String::new(),
                        minimized: false,
                        width: 0,
                        height: 0,
                    }
                }
                None => {
                    eprintln!(
                        "screen_probe: --window needs an HWND (decimal or 0x-prefixed), got {raw:?}"
                    );
                    std::process::exit(2);
                }
            }
            let end = (pos + 1).min(argv.len() - 1);
            argv.drain(pos..=end);
        }

        let frames: u32 = argv.first().and_then(|a| a.parse().ok()).unwrap_or(60);
        let dump = argv.get(1).cloned();

        let mut screen = match WgcScreen::open_target(target.clone()) {
            Ok(screen) => screen,
            Err(e) => {
                eprintln!("screen_probe: could not open {target}: {e}");
                std::process::exit(1);
            }
        };
        let (w, h) = screen.dimensions();
        println!("capturing {target} at {w}x{h}");

        let interval = Duration::from_millis(33);
        let mut got = 0u32;
        let mut empty = 0u32;
        let (mut lo, mut hi) = (u8::MAX, u8::MIN);
        let (mut plo, mut phi) = (u8::MAX, u8::MIN);
        let mut hist = [0u64; 256];
        // The dump carries the frame's own dimensions: the first frame can be a
        // size other than the item's, and a PGM header must match its payload.
        let mut last: Option<(u32, u32, Vec<u8>)> = None;
        for i in 0..frames {
            match screen.frame(interval * i) {
                Some(frame) => {
                    got += 1;
                    let sum: u64 = frame.y.iter().map(|&b| u64::from(b)).sum();
                    let mean = (sum / frame.y.len().max(1) as u64) as u8;
                    lo = lo.min(mean);
                    hi = hi.max(mean);
                    for &b in &frame.y {
                        plo = plo.min(b);
                        phi = phi.max(b);
                        hist[b as usize] += 1;
                    }
                    last = Some((frame.width, frame.height, frame.y.clone()));
                }
                None => empty += 1,
            }
            std::thread::sleep(interval);
        }
        let distinct = hist.iter().filter(|&&count| count > 0).count();
        println!(
            "pulled {got}/{frames} frames ({empty} empty), mean luma {lo}..{hi}, \
             pixels {plo}..{phi}, {distinct} luma values"
        );
        if let (Some(path), Some((fw, fh, y))) = (dump, last) {
            match std::fs::File::create(&path).and_then(|mut f| {
                write!(f, "P5\n{fw} {fh}\n255\n")?;
                f.write_all(&y)
            }) {
                Ok(()) => println!("wrote the last luma plane to {path}"),
                Err(e) => eprintln!("screen_probe: could not write {path}: {e}"),
            }
        }
        if got == 0 {
            eprintln!(
                "warning: no frame was delivered - WGC needs an interactive desktop, \
                 and a minimized window delivers none"
            );
            std::process::exit(1);
        }
    }
}

fn main() {
    #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
    real::run();

    #[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
    {
        eprintln!(
            "screen_probe: no screen backend in this build.\n\
             Windows: cargo run -p openroom-client-media --features screen-wgc --example screen_probe"
        );
        std::process::exit(2);
    }
}
