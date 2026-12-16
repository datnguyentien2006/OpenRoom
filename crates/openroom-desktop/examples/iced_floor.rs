//! The toolkit's own memory, with none of the app in it.
//!
//! The idle budget says "iced + wgpu + one window should sit well under 120 MB"
//! (docs/perf/desktop-budgets.md). That is a hypothesis about the toolkit, and
//! the app measured 160 MB — which is either a hypothesis that is wrong or an
//! app that costs 40 MB it should not. This example answers which: it is the
//! smallest iced program that opens a window and draws one line of text, so
//! whatever it holds is the floor the app cannot go below on this machine.
//!
//! Run it by hand; it is not part of the gate:
//!
//! ```text
//! cargo run --release -p openroom-desktop --example iced_floor
//! ```
//!
//! It prints `VmRSS` once after the window has settled and then exits, because a
//! window left open under WSLg holds the terminal.

use std::time::Duration;

fn main() -> iced::Result {
    // The reader thread dies with `process::exit`, which does not run
    // destructors — deliberate: the number wanted is the settled RSS, not a
    // shutdown path.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(10));
        match rss_kb() {
            Some(kb) => println!("iced floor: {kb} kB ({:.1} MB)", kb as f64 / 1024.0),
            None => println!("iced floor: not measurable on this platform"),
        }
        std::process::exit(0);
    });

    iced::application(|| (), update, view)
        .title(|_: &()| String::from("iced floor"))
        .window_size((980.0, 640.0))
        .run()
}

fn update(_state: &mut (), _message: ()) {}

fn view(_state: &()) -> iced::Element<'_, ()> {
    iced::widget::text("one line").into()
}

/// `VmRSS` from `/proc/self/status`, in kB — the same figure the probe reads.
#[cfg(target_os = "linux")]
fn rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn rss_kb() -> Option<u64> {
    None
}
