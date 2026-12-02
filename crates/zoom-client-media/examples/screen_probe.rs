//! Pull frames from the primary display through Windows Graphics Capture.
//!
//! This is the device proof for the WGC backend, the screen twin of
//! examples/camera_probe.rs:
//!
//!     cargo run -p zoom-client-media --features screen-wgc --example screen_probe
//!
//! One optional argument, frames (default 60), paced at 30 fps; a second
//! optional argument writes the last frame's luma plane as a binary PGM for an
//! eye check. It prints the monitor size at open, how many pulls returned a
//! frame, and the luma distribution across them - a frozen or protected desktop
//! shows as a flat range or a single value, which is exactly the failure a
//! compile cannot catch. It needs an interactive desktop; in a service session
//! WGC delivers nothing and the probe exits non-zero.

#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
mod real {
    use std::io::Write;
    use std::time::Duration;

    use zoom_client_media::capture::Capture;
    use zoom_client_media::screen_wgc::WgcScreen;

    pub fn run() {
        let frames: u32 = std::env::args()
            .nth(1)
            .and_then(|a| a.parse().ok())
            .unwrap_or(60);
        let dump = std::env::args().nth(2);

        let mut screen = match WgcScreen::open_primary() {
            Ok(screen) => screen,
            Err(e) => {
                eprintln!("screen_probe: could not open the primary display: {e}");
                std::process::exit(1);
            }
        };
        let (w, h) = screen.dimensions();
        println!("capturing the primary display at {w}x{h}");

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
                    last = Some((frame.width, frame.height, frame.y));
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
            eprintln!("warning: no frame was delivered - WGC needs an interactive desktop");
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
             Windows: cargo run -p zoom-client-media --features screen-wgc --example screen_probe"
        );
        std::process::exit(2);
    }
}
