//! The OpenRoom desktop application.
//!
//! iced's Model-Update-View: [`app::App`] is the model, [`app::update`] the only
//! place it changes, [`app::view`] a pure function of it. This file is the shell
//! — it names the modules and hands iced the four functions — so the wiring is
//! visible in one screen instead of spread through the app.
//!
//! The modules, and why each exists:
//!
//! - [`affinity`] — keeps this window out of the desktop it captures.
//! - [`app`] — the model, the messages, the one `update`.
//! - [`screens`] — welcome, share, pre-join, meeting; pure functions of the model.
//! - [`net`] — the signalling worker thread and the channel it answers on.
//! - [`media`] — the meeting's media thread: subscribe, decode, mix, publish.
//! - [`files_worker`] — the file-transfer worker thread: hash an offer, serve
//!   its chunks, and write a download's `.part` to disk before renaming it in.
//! - [`file_dialog_win`] — the native Attach-file picker and Show-in-folder.
//! - [`camera`] — the meeting's camera: one supervisor on its own thread, with
//!   release-on-off and a bounded shutdown, and the source policy around it.
//! - [`signal`] — the abrupt-exit paths (Ctrl-C, window close) that must still
//!   close the camera, bounded.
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
//! - [`win_timer`] — the Windows 1 ms timer resolution the media loops need
//!   (a no-op elsewhere).
//! - [`uitest`] (tests only) — each screen rendered headlessly by `iced_test`.
//!
//! The app holds no credential of its own: a join attempt lives in
//! [`openroom_client_core::join::JoinPhase`], and the token inside it is a `Secret`
//! that cannot be printed. Nothing here writes to disk.

mod affinity;
mod app;
mod breakout_ui;
mod camera;
#[cfg(test)]
mod e2e;
mod file_dialog_win;
mod files_worker;
mod gpu;
mod grid;
mod i18n;
#[cfg(test)]
mod kpi_tests;
mod link;
mod lobby;
mod logging;
mod media;
mod net;
mod net_quality;
mod pen;
mod probe;
mod procstat;
mod reconnect;
mod screen;
mod screen_overlay_win;
mod screens;
mod settings;
mod signal;
mod stage_backdrop;
mod stream_once;
mod style;
mod theme;
mod tile;
mod timer;
mod ui;
#[cfg(test)]
mod uitest;
mod video;
mod whiteboard;
mod win_timer;

/// The product's typeface, embedded at build time (the OFL license sits
/// beside the files in `assets/fonts`).
const INTER_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf");
const INTER_BOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-Bold.ttf");

use std::time::Instant;

use app::App;

fn main() -> iced::Result {
    // `--version`/`-V` reports the commit this binary was built from (`OPENROOM_GIT_SHA`,
    // stamped by build.rs) plus which media backends were compiled in, and exits
    // before the window subsystem or any device is touched. `binary-sha.sh`
    // reads both: a stale binary, and a feature-stripped one, are the same hazard
    // — the browser tier boots this binary as a publisher with the real
    // microphone (`OPENROOM_PUBLISH=mic`), which a build without `audio-device` cannot
    // do, so the gate must fail it here rather than open a dock with no mic.
    // It also states the camera and screen backends, so a binary built without
    // the capture feature the operator needs is visible before a meeting starts.
    let args: Vec<String> = std::env::args().collect();
    if matches!(args.get(1).map(String::as_str), Some("--version" | "-V")) {
        // A compile-time fact of *this* binary: `cfg!` reads the `audio-device`
        // feature Cargo.toml forwards to `openroom-client-media`. The Linux full
        // build also carries `audio-pipewire` (the system-audio loopback), so
        // every compiled audio backend is listed - a packaging checker asserts
        // the loopback is present, and the first entry stays `audio-device` so
        // the gate's `[audio: audio-device,` match is unchanged.
        let audio = match (
            cfg!(feature = "audio-device"),
            cfg!(feature = "audio-pipewire"),
        ) {
            (true, true) => "audio-device,audio-pipewire",
            (true, false) => "audio-device",
            (false, true) => "audio-pipewire",
            (false, false) => "none",
        };
        // `camera-pipewire` implies `camera-v4l` (the V4L2 fallback), so a Linux
        // full build compiles both; list every compiled half so a checker can
        // see the fallback is present. Windows has the single Media Foundation
        // backend, and a partial Linux build still names just what it has.
        let camera = if cfg!(feature = "camera-mf") {
            "camera-mf"
        } else if cfg!(feature = "camera-v4l") && cfg!(feature = "camera-pipewire") {
            "camera-v4l,camera-pipewire"
        } else if cfg!(feature = "camera-pipewire") {
            "camera-pipewire"
        } else if cfg!(feature = "camera-v4l") {
            "camera-v4l"
        } else {
            "none"
        };
        // The display backend is a feature of openroom-client-media, which this crate
        // forwards as its own `screen-wgc`/`screen-portal`; the media crate exports
        // the compile-time fact so this binary can state it. A build with neither
        // captures no screen.
        let screen = if openroom_client_media::screen_source::SCREEN_WGC {
            "screen-wgc"
        } else if openroom_client_media::screen_source::SCREEN_PORTAL {
            "screen-portal"
        } else {
            "none"
        };
        println!(
            "openroom-desktop {} (git {}) [audio: {}, camera: {}, screen: {}]",
            env!("CARGO_PKG_VERSION"),
            env!("OPENROOM_GIT_SHA"),
            audio,
            camera,
            screen
        );
        std::process::exit(0);
    }

    // `PULSE_LATENCY_MSEC` is deliberately *not* set here. An earlier revision
    // set it to 10 ms on the strength of one probe sample; a re-measurement (8 s
    // windows, two reps per config) shows it is inert for capture on this host —
    // the ALSA `pulse` plugin grants the same 320-frame period and the
    // capture-to-callback delay stays in the same bimodal band (p50 2.4–68 ms)
    // with or without it (§"the PulseAudio knob" in docs/perf/send-latency.md).
    // On playback the accepted ear round is `unset` (the cleanest sound), so a
    // default here would only risk the crackle it did not ask for.

    // The process's one subscriber, first thing: every `tracing::` call below is
    // silent without it, and the audio-path line is what a latency defect leaves
    // behind. Idempotent, so a test that installed one first is not replaced.
    logging::init();

    // Pick the GPU backend before iced builds its event loop and enumerates
    // adapters. An explicit `WGPU_BACKEND` is honoured as-is; otherwise Windows
    // renders through DX12. The host's Vulkan default ended a Share click in a
    // hang that 2A-2.4B traced to a media-thread driver fault, and the DX12 run
    // shared a screen cleanly for six minutes.
    gpu::apply_default_backend();

    // Raise Windows' 15.6 ms timer tick to 1 ms before any media loop starts, so
    // the audio send loop's 1 ms wake and the camera's 5 ms poll are honoured.
    // Process-wide and idempotent; a no-op off Windows.
    win_timer::ensure();

    // The probe's startup number is the process's own, so the clock starts here
    // and not in `wsl.exe`. On a normal launch this `Instant` is simply unused.
    let process_start = Instant::now();

    // Arm the exit guard before the window: a Ctrl-C during the meeting must
    // close the camera the way a leave does, and the arm has to be in place
    // before the media thread that it stops can exist.
    signal::install_exit_guard();

    let result = iced::application(move || App::new(process_start), app::update, app::view)
        .title(|state: &App| state.title())
        .theme(|state: &App| state.theme())
        .subscription(app::subscription)
        // Inter, the product's typeface, embedded rather than assumed: the
        // web client ships the same face, and a host without it installed
        // still renders the design's typography.
        .font(INTER_REGULAR)
        .font(INTER_SEMIBOLD)
        .font(INTER_BOLD)
        .default_font(iced::Font::with_name("Inter"))
        // A lobby-sized window: the welcome cards and their Create & Share /
        // Join buttons fit at 100% without stretching, and the minimum keeps
        // them reachable (the welcome body also scrolls) on a small panel or
        // at 150% DPI.
        .window(iced::window::Settings {
            size: iced::Size::new(1180.0, 820.0),
            min_size: Some(iced::Size::new(760.0, 520.0)),
            ..iced::window::Settings::default()
        })
        .centered()
        // MSAAx4 is off by default (the live A/B/C proof at 789f327 showed
        // smooth playback and fullscreen with it both on and off); only an
        // explicit `OPENROOM_MSAA=4`/`1`/`on`/`true` enables it (see `gpu::msaa`).
        .antialiasing(gpu::msaa(std::env::var("OPENROOM_MSAA").ok().as_deref()))
        // The app handles the close request itself (`Message::CloseRequested`)
        // so leaving — and the bounded camera shutdown that goes with it — runs
        // on the way out rather than being skipped by iced's default immediate
        // exit. `exit_on_close_request(false)` hands the request to `update`.
        .exit_on_close_request(false)
        .run();
    // Row50 s5-opus20 ended silently with no shutdown/panic trace - the
    // process simply stopped logging. Reaching here means iced's loop has
    // ended (the `CloseRequested` arm in `app::update` asked it to exit, or
    // iced finished on its own), so say so: paired with that arm's entry
    // line it records a graceful exit, and an `Err` is the one place an
    // iced startup/loop failure is reported instead of vanishing into the
    // return value below. `run()` returns `iced::Result` (iced 0.14:
    // `Result<(), Error>`, `Error` via `thiserror`), verified in the
    // vendored source. A panic on the thread running `run()` unwinds past
    // this line, so the panic hook `logging::init` installs is the trace for
    // that path; a panic on another thread (e.g. the media worker) unwinds
    // only that thread and `run()` can still return here - the hook's line
    // is what distinguishes that case.
    match &result {
        Ok(()) => tracing::info!("iced application exited (normal termination)"),
        Err(error) => tracing::error!(error = %error, "iced application exited with an error"),
    }
    result
}
