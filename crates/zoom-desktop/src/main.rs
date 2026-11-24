//! The Zoom Rust desktop application.
//!
//! iced's Model-Update-View: [`app::App`] is the model, [`app::update`] the only
//! place it changes, [`app::view`] a pure function of it. This file is the shell
//! — it names the modules and hands iced the four functions — so the wiring is
//! visible in one screen instead of spread through the app.
//!
//! The modules, and why each exists:
//!
//! - [`app`] — the model, the messages, the one `update`.
//! - [`screens`] — welcome, share, pre-join, meeting; pure functions of the model.
//! - [`net`] — the signalling worker thread and the channel it answers on.
//! - [`media`] — the meeting's media thread: subscribe, decode, mix, publish.
//! - [`grid`] — the 25-tile grid and its frame clock.
//! - [`tile`] — one tile on the GPU: three I420 planes and a shader (ADR-0024).
//! - [`theme`], [`style`] — the design tokens and the widget styles that spend them.
//! - [`i18n`] — every sentence, in Vietnamese and English.
//! - [`link`] — the invitation link's fragment format, shared with the web client.
//! - [`probe`] — the self-measurement a budget run turns on.
//! - [`procstat`] — CPU ticks from `/proc`, for the governor and the probe.
//! - [`logging`] — the process's one `tracing` subscriber: stderr and a bounded,
//!   rotated file, with every line redacted of SDP credentials and tokens.
//! - [`timer`], [`stream_once`] — the two small pieces the subscriptions need.
//! - [`uitest`] (tests only) — each screen rendered headlessly by `iced_test`.
//!
//! The app holds no credential of its own: a join attempt lives in
//! [`zoom_client_core::join::JoinPhase`], and the token inside it is a `Secret`
//! that cannot be printed. Nothing here writes to disk.

mod app;
#[cfg(test)]
mod e2e;
mod grid;
mod i18n;
mod link;
mod logging;
mod media;
mod net;
mod probe;
mod procstat;
mod screens;
mod stream_once;
mod style;
mod theme;
mod tile;
mod timer;
#[cfg(test)]
mod uitest;

use std::time::Instant;

use app::App;

fn main() -> iced::Result {
    // `--version`/`-V` reports the commit this binary was built from (`ZR_GIT_SHA`,
    // stamped by build.rs) and exits before the window subsystem or any device is
    // touched, so it answers on a headless host and `scripts/binary-sha.sh` can
    // prove a stale release binary stale instead of trusting the file on disk.
    let args: Vec<String> = std::env::args().collect();
    if matches!(args.get(1).map(String::as_str), Some("--version" | "-V")) {
        println!(
            "zoom-desktop {} (git {})",
            env!("CARGO_PKG_VERSION"),
            env!("ZR_GIT_SHA")
        );
        std::process::exit(0);
    }

    // The PulseAudio stream latency, before any thread or device exists. cpal
    // reaches the WSLg source through the ALSA `pulse` plugin, which sizes its
    // stream buffer from `PULSE_LATENCY_MSEC`; the capture probe measured the
    // backend's capture-to-callback delay fall from ~13 ms to ~1 ms at 10 ms
    // (docs/perf/send-latency.md §"the capture knob"), with the playback probe's
    // underruns unchanged. An operator value wins, so the knob stays overridable.
    if std::env::var_os("PULSE_LATENCY_MSEC").is_none() {
        // SAFETY: the first statement of a single-threaded `main`, before
        // `logging::init` or iced start any thread, so nothing can read the
        // environment concurrently with this write.
        unsafe { std::env::set_var("PULSE_LATENCY_MSEC", "10") };
    }

    // The process's one subscriber, first thing: every `tracing::` call below is
    // silent without it, and the audio-path line is what a latency defect leaves
    // behind. Idempotent, so a test that installed one first is not replaced.
    logging::init();

    // The probe's startup number is the process's own, so the clock starts here
    // and not in `wsl.exe`. On a normal launch this `Instant` is simply unused.
    let process_start = Instant::now();

    iced::application(move || App::new(process_start), app::update, app::view)
        .title(|state: &App| state.title())
        .theme(|state: &App| state.theme())
        .subscription(app::subscription)
        .window_size((980.0, 640.0))
        .centered()
        .antialiasing(true)
        .run()
}
