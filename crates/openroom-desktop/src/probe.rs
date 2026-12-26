//! The budget probe: what the app measures about itself, and when it stops.
//!
//! Contract (docs/perf/desktop-budgets.md §Probe contract): when
//! `OPENROOM_BUDGET_PROBE` names a path, the app writes one JSON object there and
//! exits. `scripts/desktop-budget.ps1` reads that file, compares it against the
//! table and exits non-zero on a miss. A probe that never lands is a failure,
//! so nothing here is allowed to fail silently.
//!
//! Three numbers need explaining, because a number without a definition is a
//! claim:
//!
//! - **startup** is stamped three times, all inside the process: at `main`, at
//!   iced's boot (the model is built), and at the first *presented* frame
//!   (`window::Event::RedrawRequested`, which iced emits after presenting).
//!   Starting the clock at `main` rather than at `wsl.exe` keeps WSL's own
//!   process spawn out of a number that is supposed to be about the app.
//! - **per-frame CPU** is the process's CPU time in nanoseconds, read from
//!   `/proc/self/schedstat` (field 1, `se.sum_exec_runtime`) at every grid
//!   frame-clock tick; a frame's cost is the delta since the previous tick. That
//!   covers update, view, layout, the conversion, the texture uploads and the
//!   present that the frame needed. It is not wall time, so a vsync wait is not
//!   charged to the frame. It is sampled at the tick, not at
//!   `RedrawRequested`: a `window::frames` subscription is fed by redraws and
//!   its message causes another redraw, so a 30 fps grid presents ~56 times a
//!   second — the same CPU over twice the frames measures half the cost.
//! - **idle CPU** is `utime + stime` from `/proc/self/stat` over the idle
//!   window, as a percentage of one core. A live-meeting run reports the same
//!   measurement over its own window under the `meeting` key.
//! - **the meeting's media** is the media thread's [`Stats`] — the decode
//!   report, the mixer's counters, the governor's load and pressure — as of the
//!   last snapshot before the window closed. A window that opens on the first
//!   presented frame would spend most of itself on the empty grid: for a meeting
//!   run the clock starts when the first snapshot lands, i.e. when the session
//!   is connected and the pipeline is running.
//! - **per-thread CPU** is `/proc/self/task/*/stat` (`utime + stime`) read once
//!   when the window opens and once when it closes, grouped by thread name. The
//!   window CPU says how much the process spent; this says which thread spent
//!   it — measured here, four fifths of a meeting's CPU is the software
//!   rasteriser and one seventh the media thread. It also cross-checks the
//!   governor: since ADR-0027 its `load_cores` is the media thread's own CPU, so
//!   it should sit near this report's `zr-media` row rather than near
//!   `cpu_pct.meeting`, and a report where it does not is a measurement to look
//!   at, not a budget to relax.
//!
//! On a non-Linux host `/proc` does not exist. The frame and CPU numbers are
//! then omitted from the JSON, which the script reports as MISSING — the honest
//! outcome, rather than a zero that looks like a pass.
//!
//! # Which starved: two counters, two stages
//!
//! The report carries **two** starvation counters and they are not
//! interchangeable:
//!
//! - `per_slot[..].audio.path_underruns` is a **path** underrun: one play-out on
//!   that participant's jitter buffer that the held queue could not fill. Its
//!   companion is `target_frames` and the jitter distribution
//!   (`jitter_p50_ms`/`jitter_p95_ms`/`jitter_p99_ms`); the acceptance question
//!   is whether the target sits below the p95, i.e. the tail it has to ride out.
//! - `audio.device_underruns` is a **device xrun**: one speaker callback that
//!   asked for frames the ring did not hold, so the device played silence early.
//!   `audio.device_errors` is the backend's own fault report (ALSA x-runs and
//!   the like), `audio.device_recoveries` the xruns it recovered from, and
//!   `audio.device_stalls` the transient position-query failures the stream
//!   survived (the WSLg pulse shim's `avail_delay` EIO), which are not faults.
//!   `audio.device_dropped_frames` is the ring discarding because
//!   the producer outran the device. None of these is a path underrun.
//!
//! The per-minute audio line (`media::log_audio`) prints both, so a run that
//! starves says which stage starved.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use openroom_client_media::pipeline::{AudioView, SlotView, Stats};

/// How long the idle screens are watched.
const IDLE_WINDOW_S: f32 = 30.0;
/// How long the grid is watched. The budget's "60 s of synthetic frames".
const GRID_WINDOW_S: f32 = 60.0;
/// How long a live meeting is watched. Longer than the grid's window because
/// the streams arrive a few seconds after the window opens and a meeting has to
/// settle before its CPU is a steady-state number.
const MEETING_WINDOW_S: f32 = 120.0;
/// The budget's per-frame limit, in milliseconds.
const FRAME_BUDGET_MS: f32 = 16.7;

/// Which screen the run is measuring. Passed in as `OPENROOM_BUDGET_SCREEN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Welcome,
    Share,
    Prejoin,
    Grid,
    /// A real meeting: the app joined a room (`OPENROOM_ROOM`) and is decoding the
    /// people in it. The window opens when the session connects, not at the
    /// first frame — see [`Screen::waits_for_media`].
    Meeting,
}

impl Screen {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "welcome" => Some(Self::Welcome),
            "share" => Some(Self::Share),
            "prejoin" => Some(Self::Prejoin),
            "grid" => Some(Self::Grid),
            "meeting" => Some(Self::Meeting),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Welcome => "welcome",
            Self::Share => "share",
            Self::Prejoin => "prejoin",
            Self::Grid => "grid",
            Self::Meeting => "meeting",
        }
    }

    /// Whether the run has a frame clock and therefore per-frame numbers.
    pub fn has_frames(self) -> bool {
        matches!(self, Self::Grid | Self::Meeting)
    }

    /// Whether the measurement window opens only once media is live.
    ///
    /// The idle screens and the synthetic grid start their window at the first
    /// presented frame: what they measure is on screen from the start. A real
    /// meeting is different — the first frame is an empty grid, and the streams
    /// under test arrive seconds later, once ICE and DTLS are up. Measuring from
    /// the first frame would spend most of the window on an idle app.
    pub fn waits_for_media(self) -> bool {
        matches!(self, Self::Meeting)
    }

    /// The `cpu_pct` key this screen reports, or `None` for a screen that does
    /// not report a window CPU.
    fn cpu_key(self) -> Option<&'static str> {
        match self {
            Self::Welcome => Some("welcome_idle"),
            Self::Meeting => Some("meeting"),
            Self::Share | Self::Prejoin | Self::Grid => None,
        }
    }

    fn window_s(self) -> f32 {
        match self {
            Self::Meeting => MEETING_WINDOW_S,
            _ if self.has_frames() => GRID_WINDOW_S,
            _ => IDLE_WINDOW_S,
        }
    }
}

#[derive(Default)]
struct Shared {
    first_frame_ms: Option<f64>,
    window_started: Option<Instant>,
    /// The presented frames' CPU deltas, in milliseconds.
    frame_cpu_ms: Vec<f32>,
    last_cpu_ns: Option<u64>,
    cpu_ticks_at_start: Option<u64>,
    /// Every live thread's CPU at the window's start, so the report can name
    /// the threads the window's CPU went to.
    threads_at_start: Option<BTreeMap<u32, ThreadCpu>>,
    rss_max_kb: u64,
    /// Set when `/proc` is not readable, so the writer can omit the numbers
    /// instead of writing zeros.
    cpu_available: bool,
    /// Whether the media thread has reported anything yet, and its latest
    /// snapshot. Only a meeting run sets these.
    media_live: bool,
    media: Option<serde_json::Value>,
    /// The render governor's latest level and load, pushed by the app on each
    /// frame tick. Only a screen with frames sets them.
    render_level: u8,
    render_load: f32,
    /// The last screen-slot picture generation the tick loop saw, and when it
    /// first saw it. A generation that has not advanced is the same picture: no
    /// new sample, and therefore no claim of smoothness from a still frame.
    screen_generation: Option<u64>,
    screen_last_at: Option<Instant>,
    /// Which Stage slot the two fields above belong to. A presenter change or a
    /// new share switches the slot, and generations of two slots are not
    /// comparable, so the switch must start a fresh baseline rather than be
    /// billed as a gap.
    screen_slot: Option<usize>,
    /// Wall-clock gaps between successive new screen pictures, in milliseconds.
    /// This is the frame-pacing measurement: a `Presented` clock would describe
    /// the UI's redraws, not whether a new picture arrived, and the Step 6
    /// freezes were frames that never arrived at all.
    screen_gaps_ms: Vec<f32>,
    /// Wall-clock gaps between successive `Message::Tick` receipts, independent
    /// of whether a new picture arrived. A gap here is the present clock not
    /// running; a `screen_gaps_ms` gap with a clean `tick_gaps_ms` is the media
    /// side not publishing. Read together they say which side of the buffer a
    /// stall lives on, which an inter-picture gap alone cannot.
    tick_gaps_ms: Vec<f32>,
    last_tick_at: Option<Instant>,
    /// When the current tick started. `frame_seen` runs at the end of the same
    /// tick, so the difference bills the handler's own work — our code, plus the
    /// grid only on a screen that still draws it — separately from time the
    /// thread spent away from `update`.
    tick_started_at: Option<Instant>,
    tick_work_ms: Vec<f32>,
}

/// The probe, held by the app. `None` in every normal run.
///
/// The window length is not stored here: the sampling thread owns it (it is the
/// thread that decides when to write), and this half only stamps presented
/// frames, so a second copy would be state that no one reads.
pub struct Probe {
    screen: Screen,
    /// `main`'s start, so the startup numbers are the process's own.
    process_start: Instant,
    shared: Arc<Mutex<Shared>>,
}

/// What the sampling thread needs to write the report. Owned by the thread, so
/// the app's `Probe` stays small.
struct Sampler {
    screen: Screen,
    window_s: f32,
    shared: Arc<Mutex<Shared>>,
    iced_init_ms: f64,
    commit: String,
    machine: String,
    tiles: usize,
    path: PathBuf,
}

impl Probe {
    /// Start a probe when `OPENROOM_BUDGET_PROBE` names a path.
    ///
    /// The sampler thread is started here and owns the exit: it waits for the
    /// window, writes the JSON, and calls `process::exit(0)`. Measurement mode
    /// is allowed to end the process — nothing else in the app does.
    pub fn from_env(process_start: Instant, iced_init: Instant) -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("OPENROOM_BUDGET_PROBE")?);
        let screen = std::env::var("OPENROOM_BUDGET_SCREEN")
            .ok()
            .and_then(|raw| Screen::parse(&raw))
            .unwrap_or(Screen::Welcome);
        let window_s = std::env::var("OPENROOM_BUDGET_SECONDS")
            .ok()
            .and_then(|raw| raw.parse::<f32>().ok())
            .filter(|s| *s > 0.0)
            .unwrap_or_else(|| screen.window_s());

        let cpu_available = cpu_ns().is_some();
        let shared = Arc::new(Mutex::new(Shared {
            cpu_available,
            ..Shared::default()
        }));

        let meta = Sampler {
            screen,
            window_s,
            shared: Arc::clone(&shared),
            iced_init_ms: iced_init.duration_since(process_start).as_secs_f64() * 1000.0,
            commit: std::env::var("OPENROOM_BUDGET_COMMIT").unwrap_or_else(|_| "unknown".into()),
            machine: std::env::var("OPENROOM_BUDGET_MACHINE")
                .unwrap_or_else(|_| format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)),
            tiles: crate::grid::TILES,
            path,
        };

        std::thread::Builder::new()
            .name("zr-probe".into())
            .spawn(move || sample(meta))
            .expect("the probe thread could not be started");

        Some(Self {
            screen,
            process_start,
            shared,
        })
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// Whether the app should still listen for presented frames.
    ///
    /// One frame is all the probe needs: the one that ends the startup clock.
    /// Listening past it would turn the probe into a busy loop — a `Presented`
    /// message makes iced draw again, which presents another frame, which sends
    /// another message — and the numbers would then describe the probe rather
    /// than the app. Per-frame cost comes from [`ticked`](Self::ticked) instead.
    pub fn wants_frame_events(&self) -> bool {
        self.shared
            .lock()
            .map(|shared| shared.first_frame_ms.is_none())
            .unwrap_or(false)
    }

    /// Stamp one frame-clock tick: the CPU cost of the frame that tick caused.
    ///
    /// Sampling here rather than on presented frames is deliberate. A
    /// `window::frames` subscription is fed by `RedrawRequested`, and the
    /// message it publishes makes iced redraw again, so a grid measured that way
    /// presents about twice per tick (56/s for a 30 fps grid). Dividing the same
    /// CPU by twice the frames halves the per-frame number. At the tick
    /// boundary the delta covers exactly one frame's conversion, upload and
    /// present, and it cannot be inflated by listening.
    pub fn ticked(&self) {
        if !self.screen.has_frames() {
            return;
        }
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };

        // The tick clock runs before the CPU reading: on a host without `/proc`
        // the frame-time signal is absent, but the present clock is exactly what
        // the gap analysis needs.
        let now = Instant::now();
        if let Some(previous) = shared.last_tick_at {
            shared
                .tick_gaps_ms
                .push((now.duration_since(previous).as_secs_f64() * 1000.0) as f32);
        }
        shared.last_tick_at = Some(now);
        shared.tick_started_at = Some(now);

        let Some(cpu) = cpu_ns() else {
            return;
        };
        if let Some(previous) = shared.last_cpu_ns {
            let delta = cpu.saturating_sub(previous) as f32 / 1_000_000.0;
            shared.frame_cpu_ms.push(delta);
        }
        shared.last_cpu_ns = Some(cpu);
    }

    /// Record the render governor's latest level and load. Called on each frame
    /// tick, so a run's report says whether the renderer was under pressure.
    pub fn render(&self, level: u8, load: f32) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        shared.render_level = level;
        shared.render_load = load;
    }

    /// Stamp a presented frame. Called from `update` on `Message::Presented`.
    ///
    /// The first presented frame ends the startup clock. It also opens the
    /// measurement window for the screens that are measurable from the start; a
    /// meeting run waits for [`media_live`](Self::media_live) instead, because
    /// its first frame is an empty grid.
    pub fn presented(&self, at: Instant) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };

        if shared.first_frame_ms.is_none() {
            shared.first_frame_ms =
                Some(at.duration_since(self.process_start).as_secs_f64() * 1000.0);
            self.start_window(&mut shared);
        }
    }

    /// Record the Stage's current picture: which slot, and its generation.
    ///
    /// The gap is measured between changes of the generation — i.e. between new
    /// pictures — not between redraws of the same picture. A freeze shows up as
    /// one long gap, which is the number the quarterly-average FPS hid in Step
    /// 6. Called only from a meeting tick with a probe present.
    ///
    /// `None` means the Stage has no picture at all (a share that stopped or has
    /// not started): the baseline is dropped, so a re-share, a late start or a
    /// presenter switch cannot be billed as one enormous stall. A picture on a
    /// different slot than before starts a fresh baseline for the same reason —
    /// the generations of two slots are not comparable.
    pub fn frame_seen(&self, picture: Option<(usize, u64)>) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        // Close out the tick this call ends: the handler's own cost, which is
        // what our code (and, until Step 6C, the invisible grid) added to the
        // clock, as opposed to the time the thread was not in `update` at all.
        if let Some(started) = shared.tick_started_at.take() {
            shared
                .tick_work_ms
                .push((Instant::now().duration_since(started).as_secs_f64() * 1000.0) as f32);
        }
        let Some((slot, generation)) = picture else {
            shared.screen_slot = None;
            shared.screen_generation = None;
            shared.screen_last_at = None;
            return;
        };
        if shared.screen_slot != Some(slot) {
            // A new Stage slot (or the first picture of the run): start the
            // baseline here instead of measuring across the switch.
            shared.screen_slot = Some(slot);
            shared.screen_generation = Some(generation);
            shared.screen_last_at = Some(Instant::now());
            return;
        }
        if shared.screen_generation == Some(generation) {
            return;
        }
        let now = Instant::now();
        if let Some(previous) = shared.screen_last_at {
            shared
                .screen_gaps_ms
                .push((now.duration_since(previous).as_secs_f64() * 1000.0) as f32);
        }
        shared.screen_generation = Some(generation);
        shared.screen_last_at = Some(now);
    }

    /// Record a media snapshot; the first one opens a meeting run's window.
    ///
    /// Called for every [`Stats`] the media thread publishes, so the last one
    /// before the window closes is what the report carries. A snapshot means
    /// the session is connected and the pipeline is stepping — the point at
    /// which a meeting is doing the work the run is about, rather than waiting
    /// for ICE.
    pub fn media_live(&self, stats: &Stats) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        shared.media = Some(media_json(stats));
        shared.media_live = true;
        self.start_window(&mut shared);
    }

    /// Open the measurement window, once, when this screen is ready for it.
    ///
    /// Idle and synthetic-grid runs are ready at the first presented frame; a
    /// meeting run is ready only once media is live. Either way the startup
    /// clock has to have started, so the report's window is a real interval.
    fn start_window(&self, shared: &mut Shared) {
        let ready = !self.screen.waits_for_media() || shared.media_live;
        if ready && shared.first_frame_ms.is_some() && shared.window_started.is_none() {
            shared.window_started = Some(Instant::now());
            shared.cpu_ticks_at_start = process_cpu_ticks();
            shared.threads_at_start = thread_cpu();
            // The pacing window opens with the measurement window: a gap is
            // only meaningful between two new pictures inside the same window.
            shared.screen_generation = None;
            shared.screen_last_at = None;
            shared.screen_slot = None;
            shared.screen_gaps_ms.clear();
            // Start the tick clocks with the window too: a tick that ran while
            // the join was still settling is not a sample of this run, and
            // carrying it would publish a count that does not fit the window
            // the report names.
            shared.tick_gaps_ms.clear();
            shared.tick_work_ms.clear();
            shared.last_tick_at = None;
            shared.tick_started_at = None;
            // And the per-frame CPU clock: its deltas are labelled with the same
            // window, so a join-time frame's cost is dropped with it and the
            // baseline restarts, leaving the first delta a frame's work rather
            // than the startup's.
            shared.frame_cpu_ms.clear();
            shared.last_cpu_ns = cpu_ns();
        }
    }
}

/// The media thread's snapshot, as the shape it is published in.
///
/// The decode report brings its own [`to_json`](openroom_client_media::report::DecodeReport::to_json)
/// because those numbers are its meaning; the mixer and the governor are
/// hand-shaped here so a renamed field is a deliberate change to the published
/// contract rather than a side effect of a rename.
fn media_json(stats: &Stats) -> serde_json::Value {
    serde_json::json!({
        "slots": stats.slots.len(),
        "connected": stats.connected,
        "budget_cores": f64::from(stats.budget_cores),
        "load_cores": f64::from(stats.load_cores),
        "pressure": stats.pressure,
        "decode": stats.report.to_json(),
        "mix": {
            "frames_mixed": stats.mix.frames_mixed,
            "starved_frames": stats.mix.starved_frames,
            "dropped_frames": stats.mix.dropped_frames,
            "clipped_samples": stats.mix.clipped_samples,
        },
        // The audio clock and the device ring: the two stages every participant
        // shares, as opposed to their own jitter and mixer queues below.
        "audio": {
            "device_queued_frames": stats.device_queued_frames,
            // The device's own health: callbacks that starved (device xruns),
            // backend errors, and ring frames the producer could not fit. Kept
            // apart from `per_slot[..].audio.path_underruns`, which is the jitter
            // buffer's: an xrun is the ring draining faster than the pacer
            // filled it, an underrun is the held jitter delay being too small.
            "device_underruns": stats.device_underruns,
            "device_errors": stats.device_errors,
            "device_recoveries": stats.device_recoveries,
            "device_stalls": stats.device_stalls,
            "device_dropped_frames": stats.device_dropped_frames,
            "pacer": {
                "blocks": stats.pacer.blocks,
                "catchups": stats.pacer.catchups,
                "resyncs": stats.pacer.resyncs,
                "capped": stats.pacer.capped,
            },
        },
        "per_slot": stats.slots.iter().map(slot_json).collect::<Vec<_>>(),
    })
}

/// One participant's row: the policy counters and, once its first packet has
/// arrived, every queue on its audio path.
fn slot_json(slot: &SlotView) -> serde_json::Value {
    serde_json::json!({
        "label": slot.label,
        "action": format!("{:?}", slot.action),
        "priority": format!("{:?}", slot.priority),
        "offered": slot.offered,
        "pictures": slot.pictures,
        "skipped": slot.skipped,
        "skipped_gops": slot.skipped_gops,
        "frozen_frames": slot.frozen_frames,
        "pre_idr_dropped": slot.pre_idr_dropped,
        "convert_ms_avg": slot.convert_ms_avg,
        // Every queue between the wire and the speaker, plus the counters that
        // say whether one of them is growing. Absent until the first audio
        // packet, rather than a row of zeros that reads like a measured silence.
        "audio": slot.audio.as_ref().map(audio_json),
    })
}

/// The audio path of one participant: network → depacketiser → decoder → jitter
/// buffer → resampler → mixer, with the depth (or the ratio, for the resampler)
/// of each stage and the counters that say whether any of them is growing.
fn audio_json(a: &AudioView) -> serde_json::Value {
    serde_json::json!({
        "packets": a.packets,
        "plc_frames": a.plc_frames,
        "plc_bursts": a.plc_bursts,
        "talkspurts": a.talkspurts,
        "resets": a.resets,
        "reorder_packets": a.reorder_packets,
        "reorder_flushes": a.reorder_flushes,
        "duplicates": a.duplicates,
        "jitter_frames": a.jitter_frames,
        "target_frames": a.target_frames,
        "mixer_frames": a.mixer_frames,
        // **Relative**, not absolute: now minus the smallest `arrival − media`
        // delay this stream has ever seen, so the first packets set the origin
        // near zero and the number reads as the *queueing* delay that has built
        // up on the path since then, in ms. It is not the whole network delay
        // (that would need a clock shared with the sender) and it is not a wall
        // clock — it cannot be added to `mouth_to_ear_ms`.
        "arrival_delay_ms": a.jitter.arrival_delay_ms,
        "peak_arrival_delay_ms": a.jitter.peak_arrival_delay_ms,
        // The inter-arrival deviation's distribution: the mean sizes the target
        // under the default policy, the p95 is what the target must cover to
        // avoid starving. `jitter_frames` above is the current *depth*, not the
        // jitter; the two are different quantities.
        "jitter_mean_ms": a.jitter.jitter_mean_ms,
        "jitter_p50_ms": a.jitter.jitter_p50_ms,
        "jitter_p95_ms": a.jitter.jitter_p95_ms,
        "jitter_p99_ms": a.jitter.jitter_p99_ms,
        "ratio": a.jitter.ratio,
        "ratio_clamped": a.jitter.ratio_clamped,
        "jitter_resyncs": a.jitter.resyncs,
        // **Path underrun**: a play-out this participant's jitter buffer could
        // not fill. The mean/p95 comparison to `target_frames` is the question
        // this counter answers. Distinct from the pipeline-level `device_xruns`
        // (a speaker callback that starved), which is under `audio` above.
        "path_underruns": a.jitter.underruns,
        "forced_skip_frames": a.jitter.forced_skip_frames,
        "concealed_frames": a.jitter.concealed_frames,
        "lost_packets": a.jitter.lost_packets,
        "late_packets": a.jitter.late_packets,
        "jitter_duplicates": a.jitter.duplicates,
        "peak_depth_frames": a.jitter.peak_depth_frames,
        "mouth_to_ear_ms": a.mouth_to_ear_ms,
    })
}

// -- sampling thread ----------------------------------------------------------

fn sample(meta: Sampler) -> ! {
    // Idle screens get a slow tick on purpose: the object under test is a
    // process that should be using no CPU at all, and sampling it ten times a
    // second costs about 0.4 % of a core — most of the 0.5 % budget. The grid
    // keeps the fast tick because its RSS peak is what is being looked for.
    let tick = if meta.screen.has_frames() {
        std::time::Duration::from_millis(100)
    } else {
        std::time::Duration::from_millis(1000)
    };
    loop {
        std::thread::sleep(tick);

        let Ok(mut state) = meta.shared.lock() else {
            continue;
        };
        state.rss_max_kb = state.rss_max_kb.max(rss_kb().unwrap_or(0));

        let elapsed = state
            .window_started
            .map(|started| started.elapsed().as_secs_f32())
            .unwrap_or(0.0);

        if elapsed >= meta.window_s && state.first_frame_ms.is_some() {
            let json = report(&meta, &state);
            drop(state);
            write_and_exit(&meta.path, &json);
        }
    }
}

fn report(meta: &Sampler, state: &Shared) -> serde_json::Value {
    let mut frames = serde_json::Map::new();
    if meta.screen.has_frames() && state.cpu_available && !state.frame_cpu_ms.is_empty() {
        let mut costs = state.frame_cpu_ms.clone();
        frames.insert("count".into(), costs.len().into());
        frames.insert("p95_ms".into(), round(percentile(&mut costs, 0.95)).into());
        frames.insert(
            "over_budget".into(),
            round(over_budget_share(&costs, FRAME_BUDGET_MS)).into(),
        );
        frames.insert("window_s".into(), round(meta.window_s).into());
    }

    let first = state.first_frame_ms;

    let mut rss = serde_json::Map::new();
    // The key names the screen that was measured; a share run's RSS is not a
    // welcome run's RSS, and a report that conflated them could cite the wrong
    // one.
    rss.insert(
        format!("{}_max", meta.screen.name()),
        state.rss_max_kb.into(),
    );

    let mut cpu = serde_json::Map::new();
    let mut cpu_threads = serde_json::Map::new();
    if let Some(key) = meta.screen.cpu_key()
        && let (Some(start_ticks), Some(started)) = (state.cpu_ticks_at_start, state.window_started)
    {
        let elapsed = started.elapsed().as_secs_f64();
        if elapsed > 0.0
            && let Some(end_ticks) = process_cpu_ticks()
        {
            // USER_HZ is 100 on every Linux this runs on; reading the file's own
            // value would need `sysconf`, i.e. a libc call this crate does not
            // make. The constant is stated here rather than assumed silently.
            let ticks = end_ticks.saturating_sub(start_ticks);
            let pct = (ticks as f64 / 100.0) / elapsed * 100.0;
            cpu.insert(key.into(), round(pct as f32).into());

            // The same window, split by thread. A thread that exited mid-window
            // cannot be matched to its start row, so its ticks land in `other`
            // rather than vanishing: the rows plus `other` are the window CPU.
            if let (Some(start), Some(end)) = (state.threads_at_start.as_ref(), thread_cpu()) {
                let (rows, other) = thread_rows(start, &end, ticks, elapsed);
                let list: Vec<serde_json::Value> = rows
                    .into_iter()
                    .map(|(name, count, pct)| {
                        serde_json::json!({
                            "name": name,
                            "threads": count,
                            "pct": round(pct as f32),
                        })
                    })
                    .collect();
                cpu_threads.insert("window_s".into(), round(meta.window_s).into());
                cpu_threads.insert("threads".into(), list.into());
                cpu_threads.insert("other_pct".into(), round(other as f32).into());
            }
        }
    }

    let mut report = serde_json::json!({
        "commit": meta.commit,
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "startup_ms": {
            "process_to_iced_init": round(meta.iced_init_ms as f32),
            "iced_init_to_first_frame": match first {
                Some(total) => round((total - meta.iced_init_ms) as f32),
                None => 0.0,
            },
            "total": match first {
                Some(total) => round(total as f32),
                None => 0.0,
            },
        },
        "rss_kb": rss,
        "cpu_pct": cpu,
        "frames": frames,
        "screen": meta.screen.name(),
        "machine": meta.machine,
        "tiles": meta.tiles,
        "window_s": round(meta.window_s),
    });
    // Which threads spent the window's CPU. Absent on a host without `/proc`
    // and for a screen with no window CPU, rather than present and empty.
    if !cpu_threads.is_empty()
        && let Some(object) = report.as_object_mut()
    {
        object.insert("cpu_threads".into(), cpu_threads.into());
    }
    // A meeting run publishes what the pipeline did. Absent (rather than an
    // empty object) when the media thread never reported, so a missing
    // measurement cannot read as a measurement of nothing.
    if let Some(media) = &state.media
        && let Some(object) = report.as_object_mut()
    {
        object.insert("media".into(), media.clone());
    }
    // The render governor's decision, when a screen with frames drove one. An
    // idle screen has no frame clock and therefore no render pressure to report.
    if meta.screen.has_frames()
        && let Some(object) = report.as_object_mut()
    {
        object.insert(
            "render".into(),
            serde_json::json!({
                "level": state.render_level,
                "load": round(state.render_load),
            }),
        );
    }
    // The frame-pacing record: how long the operator waited between two new
    // pictures of the share. Stalls are the metric the average FPS hid — Step 6
    // averaged 53.3 fps through 500-1000 ms freezes.
    if !state.screen_gaps_ms.is_empty()
        && let Some(object) = report.as_object_mut()
    {
        object.insert("frame_gaps".into(), gap_summary(&state.screen_gaps_ms));
    }
    // The same summary for the present clock itself, and for the handler's own
    // work. Together with `frame_gaps` these separate "the UI thread stopped
    // running" from "the media thread stopped publishing" from "our own tick
    // body got slow" — the three causes an inter-picture gap alone conflates.
    if !state.tick_gaps_ms.is_empty()
        && let Some(object) = report.as_object_mut()
    {
        object.insert("tick_gaps".into(), gap_summary(&state.tick_gaps_ms));
    }
    if !state.tick_work_ms.is_empty()
        && let Some(object) = report.as_object_mut()
    {
        object.insert("tick_work".into(), gap_summary(&state.tick_work_ms));
    }
    report
}

/// The pacing summary of inter-picture gaps: percentiles, worst case, and the
/// stall counts that a mean would hide.
///
/// `gaps` are milliseconds between successive new screen pictures. `p50_ms` is
/// the cadence the viewer actually saw; `stalls_100_ms` / `stalls_250_ms` count
/// gaps at or past those thresholds, which no average can express. `report()`
/// only inserts this summary when at least one gap was seen, so an empty `gaps`
/// never reaches the published probe — the zero shape below is defensive and is
/// pinned by the test, not a state the JSON reports.
fn gap_summary(gaps: &[f32]) -> serde_json::Value {
    let mut sorted = gaps.to_vec();
    // `max` before the percentile calls (which sort in place), so the worst gap
    // never depends on the order the percentiles happen to run in.
    let max = sorted.iter().copied().fold(0.0_f32, f32::max);
    serde_json::json!({
        "count": sorted.len(),
        "p50_ms": round(percentile(&mut sorted, 0.50)),
        "p95_ms": round(percentile(&mut sorted, 0.95)),
        "p99_ms": round(percentile(&mut sorted, 0.99)),
        "max_ms": round(max),
        "stalls_100_ms": gaps.iter().filter(|g| **g >= 100.0).count(),
        "stalls_250_ms": gaps.iter().filter(|g| **g >= 250.0).count(),
    })
}

fn write_and_exit(path: &std::path::Path, json: &serde_json::Value) -> ! {
    let rendered = serde_json::to_string_pretty(json).unwrap_or_else(|_| json.to_string());
    let result = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .and_then(|mut file| {
            file.write_all(rendered.as_bytes())
                .and_then(|()| file.flush())
        });

    match result {
        Ok(()) => {
            eprintln!("probe: wrote {}", path.display());
            // `process::exit` runs no destructors and does not return through
            // the media thread's tail, so the record-mode finalizer has to run
            // here. It is a no-op unless `OPENROOM_RECORD` was on.
            crate::media::finish_record_on_exit();
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("probe: cannot write {}: {error}", path.display());
            std::process::exit(2);
        }
    }
}

// -- the measurements ---------------------------------------------------------

/// `se.sum_exec_runtime` from `/proc/self/schedstat`, in nanoseconds.
///
/// One reader for the file, in [`crate::procstat`]; the probe and the render
/// governor must agree on what "the frame's CPU" is.
fn cpu_ns() -> Option<u64> {
    crate::procstat::schedstat_ns("/proc/self/schedstat")
}

/// `utime + stime` for the whole process, in clock ticks.
fn process_cpu_ticks() -> Option<u64> {
    crate::procstat::ticks("/proc/self/stat")
}

/// One live thread's CPU, as `/proc/self/task` reports it.
struct ThreadCpu {
    /// `comm`, or `main` for the thread that called `main`. Linux truncates
    /// `comm` to 15 bytes, so this is a label, not a unique key.
    name: String,
    /// `utime + stime`, in clock ticks.
    ticks: u64,
}

/// Every live thread's CPU. `None` when `/proc/self/task` is unreadable, which
/// is what a non-Linux host looks like here.
fn thread_cpu() -> Option<BTreeMap<u32, ThreadCpu>> {
    let pid = std::process::id();
    let mut threads = BTreeMap::new();
    for entry in std::fs::read_dir("/proc/self/task").ok()? {
        let Ok(entry) = entry else { continue };
        let Some(tid) = entry
            .file_name()
            .to_str()
            .and_then(|raw| raw.parse::<u32>().ok())
        else {
            continue;
        };
        // A thread can exit between `readdir` and the reads below. That is a
        // thread that is no longer running, not an error: it simply has no row.
        let Ok(stat) = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")) else {
            continue;
        };
        let Some(ticks) = crate::procstat::parse_stat_ticks(&stat) else {
            continue;
        };
        let name = if tid == pid {
            // The main thread's `comm` is the process name, i.e. the binary's:
            // `main` is the label that reads correctly next to the workers.
            "main".to_string()
        } else {
            std::fs::read_to_string(format!("/proc/self/task/{tid}/comm"))
                .map(|raw| raw.trim().to_string())
                .unwrap_or_default()
        };
        let name = if name.is_empty() {
            format!("tid-{tid}")
        } else {
            name
        };
        threads.insert(tid, ThreadCpu { name, ticks });
    }
    Some(threads)
}

/// The name with its instance suffix removed, so identical workers read as one
/// row: `llvmpipe-0` → `llvmpipe`, `zr-tick-12` → `zr-tick`, `worker3` →
/// `worker`. A name with no digits is its own group.
fn fold_instance(name: &str) -> &str {
    let without_digits = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if without_digits.len() == name.len() {
        return name;
    }
    let folded = without_digits.strip_suffix('-').unwrap_or(without_digits);
    if folded.is_empty() { name } else { folded }
}

/// The window's CPU by thread: `(name, thread count, pct)` sorted by `pct`
/// descending, plus the share no live thread accounts for.
///
/// `process_ticks` is the process's own delta over the same window, so
/// `sum(rows) + other` is that window's CPU. A thread that exited mid-window
/// has no end row and its ticks land in `other`; so does any tick the two scans
/// disagree about. Reporting the pair together is what keeps the rows from
/// looking like the whole process when they are not.
fn thread_rows(
    start: &BTreeMap<u32, ThreadCpu>,
    end: &BTreeMap<u32, ThreadCpu>,
    process_ticks: u64,
    elapsed_s: f64,
) -> (Vec<(String, usize, f64)>, f64) {
    let mut groups: BTreeMap<String, Vec<(String, f64)>> = BTreeMap::new();
    let mut accounted: u64 = 0;
    for (tid, after) in end {
        // A thread born during the window has no start row; its whole CPU was
        // spent inside the window, so counting from zero is correct.
        let before = start.get(tid).map_or(0, |row| row.ticks);
        let delta = after.ticks.saturating_sub(before);
        accounted += delta;
        let pct = (delta as f64 / 100.0) / elapsed_s * 100.0;
        groups
            .entry(fold_instance(&after.name).to_string())
            .or_default()
            .push((after.name.clone(), pct));
    }

    let mut rows: Vec<(String, usize, f64)> = groups
        .into_iter()
        .map(|(folded, members)| {
            // A single thread keeps its own name: `worker0` reads better than
            // `worker` when there is only one of them.
            let label = if members.len() == 1 {
                members[0].0.clone()
            } else {
                folded
            };
            let pct = members.iter().map(|(_, pct)| pct).sum();
            (label, members.len(), pct)
        })
        .collect();
    // Equal shares fall back to the map's name order, so two runs of the same
    // build do not swap rows.
    rows.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));

    let other_ticks = process_ticks.saturating_sub(accounted);
    let other = (other_ticks as f64 / 100.0) / elapsed_s * 100.0;
    (rows, other)
}

fn rss_kb() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_rss_kb(&raw)
}

fn parse_rss_kb(raw: &str) -> Option<u64> {
    raw.lines()
        .find(|line| line.starts_with("VmRSS:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// Nearest-rank percentile. `values` is sorted in place.
fn percentile(values: &mut [f32], p: f32) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = ((values.len() as f32) * p).ceil() as usize;
    let index = rank.saturating_sub(1).min(values.len() - 1);
    values[index]
}

/// Percentage of frames whose cost is over the budget. The script's
/// `frames.over_budget` is a share, not a count.
fn over_budget_share(values: &[f32], budget_ms: f32) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let over = values.iter().filter(|v| **v > budget_ms).count();
    over as f32 * 100.0 / values.len() as f32
}

fn round(value: f32) -> f64 {
    (f64::from(value) * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_summary_reports_stalls_a_mean_would_hide() {
        // The Step 6 shape: mostly 33 ms with a 500 ms freeze and a 120 ms dip.
        // The mean sits near 40 ms and calls it fine; the percentiles and stall
        // counts are what the operator actually felt.
        let gaps = [33.0_f32, 33.0, 33.0, 500.0, 33.0, 120.0, 33.0];
        let summary = gap_summary(&gaps);
        assert_eq!(summary["count"], 7);
        assert_eq!(summary["p50_ms"], 33.0);
        assert_eq!(summary["max_ms"], 500.0);
        assert_eq!(summary["stalls_100_ms"], 2);
        assert_eq!(summary["stalls_250_ms"], 1);

        // A steady 30 fps cadence has no stalls and a worst case at its cadence.
        let steady = [33.3_f32; 30];
        let summary = gap_summary(&steady);
        assert_eq!(summary["stalls_100_ms"], 0);
        assert_eq!(summary["stalls_250_ms"], 0);
        assert_eq!(summary["max_ms"], 33.3);

        // Defensive: `report()` omits `frame_gaps` when nothing was measured, so
        // `gap_summary(&[])` never reaches the JSON — but it must not invent a
        // perfect score if it ever does.
        let summary = gap_summary(&[]);
        assert_eq!(summary["count"], 0);
        assert_eq!(summary["stalls_250_ms"], 0);
    }

    #[test]
    fn a_stopped_share_or_a_new_slot_starts_a_fresh_gap_baseline() {
        // The gap is between new pictures of the same picture stream. A share
        // that stops (`None`) or a presenter change (a different Stage slot) must
        // rebase instead of billing the whole dead interval as one enormous
        // stall — otherwise the probe's own evidence for the freeze fix carries
        // a false 20 000 ms gap after every Share-Stop and re-share.
        let probe = Probe {
            screen: Screen::Meeting,
            process_start: Instant::now(),
            shared: Arc::new(Mutex::new(Shared::default())),
        };
        probe.frame_seen(Some((0, 1)));
        // The same picture again: no sample, and no claim of smoothness from a
        // still frame.
        probe.frame_seen(Some((0, 1)));
        // A new picture on the same slot: exactly one gap.
        probe.frame_seen(Some((0, 2)));
        // The share stops, then a picture arrives on the same slot: the dead
        // interval is not a gap.
        probe.frame_seen(None);
        probe.frame_seen(Some((0, 3)));
        // A different slot: its generations are not comparable, so no gap.
        probe.frame_seen(Some((1, 1)));
        let shared = probe.shared.lock().expect("probe lock");
        assert_eq!(
            shared.screen_gaps_ms.len(),
            1,
            "only a new picture on the same slot is a gap: {:?}",
            shared.screen_gaps_ms
        );
        assert_eq!(shared.screen_slot, Some(1), "the slot switched");
        assert_eq!(shared.screen_generation, Some(1));
    }

    #[test]
    fn the_tick_clock_and_the_handler_body_are_reported_apart_from_the_pictures() {
        // A meeting run measures three intervals: between pictures
        // (`frame_gaps`), between ticks (`tick_gaps`) and inside the handler
        // between the two (`tick_work`). Step 6C needed exactly this split to
        // tell "the UI thread stopped running" from "the pictures stopped
        // arriving", which an inter-picture gap alone conflates.
        let probe = Probe {
            screen: Screen::Meeting,
            process_start: Instant::now(),
            shared: Arc::new(Mutex::new(Shared::default())),
        };
        // Three ticks, a new picture on the last: two tick gaps and three
        // handler samples, but one picture gap — the clocks are independent.
        probe.ticked();
        probe.frame_seen(Some((0, 1)));
        probe.ticked();
        probe.frame_seen(Some((0, 1)));
        probe.ticked();
        probe.frame_seen(Some((0, 2)));

        let meta = Sampler {
            screen: Screen::Meeting,
            window_s: MEETING_WINDOW_S,
            shared: probe.shared.clone(),
            iced_init_ms: 0.0,
            commit: "test".into(),
            machine: "test".into(),
            tiles: 25,
            path: PathBuf::from("unused"),
        };
        let state = {
            let s = probe.shared.lock().expect("probe lock");
            Shared {
                screen_gaps_ms: s.screen_gaps_ms.clone(),
                tick_gaps_ms: s.tick_gaps_ms.clone(),
                tick_work_ms: s.tick_work_ms.clone(),
                ..Shared::default()
            }
        };
        let j = report(&meta, &state);
        assert_eq!(j["frame_gaps"]["count"], 1, "only a new picture is a gap");
        assert_eq!(j["tick_gaps"]["count"], 2, "every tick but the first");
        assert_eq!(j["tick_work"]["count"], 3, "every tick closes its own work");

        // An idle screen has no frame clock, so there is no tick to report:
        // absent rather than a zero that reads like a present clock that never
        // missed a beat.
        let idle = Sampler {
            screen: Screen::Welcome,
            window_s: IDLE_WINDOW_S,
            shared: probe.shared.clone(),
            iced_init_ms: 0.0,
            commit: "test".into(),
            machine: "test".into(),
            tiles: 25,
            path: PathBuf::from("unused"),
        };
        let j = report(&idle, &Shared::default());
        assert!(j.get("tick_gaps").is_none());
        assert!(j.get("tick_work").is_none());
        assert!(j.get("frame_gaps").is_none());
    }

    #[test]
    fn the_tick_clocks_open_with_the_window_they_are_labelled_with() {
        // A meeting probe starts counting at `enter_meeting`, but its window
        // opens later: at the first presented frame and the first live media
        // snapshot. A tick from the join is not a sample of the run, and
        // carrying it publishes a count that does not fit `window_s` — the
        // first run of this clock reported 3640 tick gaps for a 60 s window at
        // 60 Hz. Opening the window drops them, exactly as it drops the picture
        // gaps.
        let probe = Probe {
            screen: Screen::Meeting,
            process_start: Instant::now(),
            shared: Arc::new(Mutex::new(Shared::default())),
        };
        probe.ticked();
        probe.frame_seen(Some((0, 1)));
        probe.ticked();
        probe.frame_seen(Some((0, 1)));

        // Not ready: a meeting waits for live media, so nothing is cleared yet.
        {
            let mut s = probe.shared.lock().expect("probe lock");
            // Product code pushes a frame-CPU delta only where `/proc` is
            // readable, and the first tick only sets the baseline, so on Linux
            // the vector already holds one entry at this point and on Windows
            // none; seed one more so the assertion below tests what
            // `start_window` does to the vector rather than a length that is
            // host-dependent. Compare against the seeded length, not a
            // constant, so an unopened window clearing the vector still fails.
            let seeded = s.frame_cpu_ms.len() + 1;
            s.frame_cpu_ms.push(1.0);
            probe.start_window(&mut s);
            assert!(s.window_started.is_none());
            assert_eq!(s.tick_gaps_ms.len(), 1, "an unopened window clears nothing");
            assert_eq!(s.tick_work_ms.len(), 2);
            assert_eq!(
                s.frame_cpu_ms.len(),
                seeded,
                "an unopened window does not clear frame costs"
            );
        }

        // Ready: the window opens and the pre-window ticks go with it.
        {
            let mut s = probe.shared.lock().expect("probe lock");
            s.first_frame_ms = Some(0.0);
            s.media_live = true;
            probe.start_window(&mut s);
            assert!(s.window_started.is_some(), "the window opened");
            assert!(
                s.tick_gaps_ms.is_empty(),
                "pre-window tick gaps are dropped"
            );
            assert!(s.tick_work_ms.is_empty(), "pre-window work is dropped");
            assert!(s.last_tick_at.is_none(), "the gap baseline restarts");
            assert!(s.tick_started_at.is_none(), "no half-open tick survives");
            assert!(
                s.frame_cpu_ms.is_empty(),
                "pre-window frame costs are dropped"
            );
        }
    }

    #[test]
    fn the_welcome_window_is_the_idle_one() {
        assert_eq!(Screen::Welcome.window_s(), IDLE_WINDOW_S);
        assert_eq!(Screen::Grid.window_s(), GRID_WINDOW_S);
        assert!(!Screen::Prejoin.has_frames());
        assert!(Screen::Grid.has_frames());
        assert_eq!(Screen::parse("grid"), Some(Screen::Grid));
        assert_eq!(Screen::parse("nope"), None);
    }

    #[test]
    fn a_meeting_run_measures_frames_and_waits_for_media() {
        assert_eq!(Screen::parse("meeting"), Some(Screen::Meeting));
        assert!(Screen::Meeting.has_frames());
        assert_eq!(Screen::Meeting.window_s(), MEETING_WINDOW_S);
        // The window opens on the first snapshot, not the first frame...
        assert!(Screen::Meeting.waits_for_media());
        // ...and it reports the window's CPU under its own key.
        assert_eq!(Screen::Meeting.cpu_key(), Some("meeting"));
        // The others do not wait: what they measure is on screen immediately.
        assert!(!Screen::Grid.waits_for_media());
        assert!(!Screen::Welcome.waits_for_media());
    }

    #[test]
    fn only_the_screens_with_a_window_report_its_cpu() {
        assert_eq!(Screen::Welcome.cpu_key(), Some("welcome_idle"));
        assert_eq!(Screen::Share.cpu_key(), None);
        assert_eq!(Screen::Prejoin.cpu_key(), None);
        assert_eq!(Screen::Grid.cpu_key(), None);
    }

    #[test]
    fn the_media_snapshot_names_the_report_and_the_governor() {
        // A hand-built `Stats` with one decoded video frame, so the published
        // shape is the one the report's own `to_json` produces, not a copy.
        use openroom_client_media::policy::{DecodeAction, Priority};
        use openroom_client_media::report::DecodeReport;
        let stats = Stats {
            report: DecodeReport::default(),
            mix: openroom_client_media::mixer::MixStats {
                frames_mixed: 960,
                starved_frames: 40,
                dropped_frames: 0,
                clipped_samples: 2,
            },
            pacer: openroom_client_media::pacing::PaceStats {
                blocks: 50,
                catchups: 1,
                resyncs: 0,
                capped: 0,
            },
            device_queued_frames: 1_920,
            device_underruns: 7,
            device_errors: 2,
            device_recoveries: 5,
            device_stalls: 9,
            device_dropped_frames: 0,
            budget_cores: 1.0,
            load_cores: 0.5,
            pressure: 1,
            connected: true,
            slots: vec![SlotView {
                label: "p1".into(),
                priority: Priority::Visible,
                action: DecodeAction::Full,
                offered: 10,
                pictures: 8,
                skipped: 3,
                skipped_gops: 1,
                frozen_frames: 2,
                hidden_decode_skipped: 0,
                decode_ms_avg: 0.0,
                decode_ms_max: 0.0,
                pre_idr_dropped: 0,
                convert_ms_avg: 0.0,
                errors: 0,
                backlog: 0,
                backlog_max: 0,
                backend: "none",
                mft_name: None,
                audio: None,
            }],
        };
        let j = media_json(&stats);
        assert_eq!(j["slots"], 1);
        assert_eq!(j["load_cores"], 0.5);
        assert_eq!(j["pressure"], 1);
        assert_eq!(j["mix"]["frames_mixed"], 960);
        assert_eq!(j["audio"]["device_queued_frames"], 1_920);
        assert_eq!(j["audio"]["device_underruns"], 7);
        assert_eq!(j["audio"]["device_errors"], 2);
        assert_eq!(j["audio"]["device_recoveries"], 5);
        assert_eq!(j["audio"]["device_dropped_frames"], 0);
        assert_eq!(j["audio"]["pacer"]["blocks"], 50);
        assert_eq!(j["decode"]["hardware_share"], 0.0);
        assert_eq!(j["per_slot"][0]["label"], "p1");
        assert_eq!(j["per_slot"][0]["skipped_gops"], 1);
        assert_eq!(j["per_slot"][0]["frozen_frames"], 2);
        assert_eq!(j["per_slot"][0]["pre_idr_dropped"], 0);
        assert_eq!(j["per_slot"][0]["convert_ms_avg"], 0.0);
        // No audio arrived for this slot, so the audio measurement is absent
        // rather than a zero-filled row that would read as a measured silence.
        assert!(j["per_slot"][0]["audio"].is_null());
    }

    /// The audio path names every queue the operator asked to see, so a defect
    /// that takes minutes to become audible leaves a series of numbers rather
    /// than one symptom.
    #[test]
    fn the_audio_path_names_every_queue_and_its_counters() {
        use openroom_client_media::jitter::JitterStats;
        use openroom_client_media::pipeline::AudioView;
        let a = AudioView {
            packets: 1_000,
            plc_frames: 960,
            plc_bursts: 1,
            talkspurts: 4,
            resets: 4,
            jitter_frames: 1_920,
            target_frames: 2_400,
            mixer_frames: 960,
            reorder_packets: 1,
            reorder_flushes: 2,
            duplicates: 3,
            jitter: JitterStats {
                underruns: 0,
                forced_skip_frames: 0,
                concealed_frames: 960,
                lost_packets: 1,
                late_packets: 0,
                duplicates: 3,
                resyncs: 0,
                talkspurts: 4,
                stale_frames: 480,
                peak_depth_frames: 2_400,
                ratio: 1.000_2,
                ratio_clamped: 0,
                arrival_delay_ms: 8.0,
                peak_arrival_delay_ms: 12.0,
                jitter_mean_ms: 9.0,
                jitter_p50_ms: 6.0,
                jitter_p95_ms: 20.0,
                jitter_p99_ms: 137.0,
            },
            mouth_to_ear_ms: 62.0,
        };
        let j = audio_json(&a);
        // The network trend, and its peak: the stage no buffer of ours bounds.
        assert_eq!(j["arrival_delay_ms"], 8.0);
        assert_eq!(j["peak_arrival_delay_ms"], 12.0);
        // The jitter distribution: the mean sizes the target, the tail is what
        // the target has to ride out.
        assert_eq!(j["jitter_p50_ms"], 6.0);
        assert_eq!(j["jitter_p95_ms"], 20.0);
        assert_eq!(j["jitter_p99_ms"], 137.0);
        assert_eq!(j["jitter_mean_ms"], 9.0);
        // The reorder stage, the jitter buffer and the mixer: three depths.
        assert_eq!(j["reorder_packets"], 1);
        assert_eq!(j["jitter_frames"], 1_920);
        assert_eq!(j["target_frames"], 2_400);
        assert_eq!(j["mixer_frames"], 960);
        // The resampler has a ratio rather than a depth, and the estimate.
        assert_eq!(j["ratio"], 1.000_2);
        assert_eq!(j["mouth_to_ear_ms"], 62.0);
        // The two duplicate counters are distinct fields, not one key written
        // twice: the reorder stage's stragglers and the jitter buffer's.
        assert_eq!(j["duplicates"], 3);
        assert_eq!(j["jitter_duplicates"], 3);
    }

    #[test]
    fn a_frame_screen_reports_the_render_governor_and_an_idle_one_does_not() {
        let meta = Sampler {
            screen: Screen::Grid,
            window_s: GRID_WINDOW_S,
            shared: Arc::new(Mutex::new(Shared::default())),
            iced_init_ms: 0.0,
            commit: "test".into(),
            machine: "test".into(),
            tiles: 25,
            path: PathBuf::from("unused"),
        };
        let state = Shared {
            render_level: 2,
            render_load: 1.5,
            ..Shared::default()
        };
        let j = report(&meta, &state);
        assert_eq!(j["render"]["level"], 2);
        assert_eq!(j["render"]["load"], 1.5);

        // A welcome run has no frame clock, so there is no render governor to
        // report — absent rather than a zero that reads like a quiet renderer.
        let idle = Sampler {
            screen: Screen::Welcome,
            ..meta
        };
        let j = report(&idle, &state);
        assert!(j.get("render").is_none());
    }

    #[test]
    fn an_instance_suffix_is_folded_but_a_bare_name_is_not() {
        assert_eq!(fold_instance("llvmpipe-0"), "llvmpipe");
        assert_eq!(fold_instance("zr-tick-12"), "zr-tick");
        assert_eq!(fold_instance("worker3"), "worker");
        assert_eq!(fold_instance("zr-media"), "zr-media");
        assert_eq!(fold_instance("main"), "main");
        // A name that is only digits has no stem to fold to, so it stays.
        assert_eq!(fold_instance("42"), "42");
    }

    #[test]
    fn the_thread_rows_add_up_to_the_process_cpu() {
        let mut start = BTreeMap::new();
        let mut end = BTreeMap::new();
        // Four render workers at 25 ticks each, plus the media thread at 10.
        for tid in 1..=4u32 {
            start.insert(
                tid,
                ThreadCpu {
                    name: format!("llvmpipe-{tid}"),
                    ticks: 100,
                },
            );
            end.insert(
                tid,
                ThreadCpu {
                    name: format!("llvmpipe-{tid}"),
                    ticks: 125,
                },
            );
        }
        start.insert(
            9,
            ThreadCpu {
                name: "zr-media".into(),
                ticks: 500,
            },
        );
        end.insert(
            9,
            ThreadCpu {
                name: "zr-media".into(),
                ticks: 510,
            },
        );

        // 120 ticks over two seconds: 60 % of one core, of which the rows
        // account for 55 and `other` for the remaining 5.
        let (rows, other) = thread_rows(&start, &end, 120, 2.0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "llvmpipe");
        assert_eq!(rows[0].1, 4, "four workers are one row");
        assert!((rows[0].2 - 50.0).abs() < 1e-9);
        assert_eq!(rows[1].0, "zr-media");
        assert_eq!(rows[1].1, 1, "a lone thread keeps its own name");
        assert!((rows[1].2 - 5.0).abs() < 1e-9);
        assert!((other - 5.0).abs() < 1e-9);
        let total: f64 = rows.iter().map(|row| row.2).sum::<f64>() + other;
        assert!(
            (total - 60.0).abs() < 1e-9,
            "rows + other is the window CPU"
        );
    }

    #[test]
    fn an_exited_thread_lands_in_other_instead_of_vanishing() {
        // A thread that was running at the start is gone by the end, so there
        // is no end row to attribute its ticks to; the process still spent them.
        let mut start = BTreeMap::new();
        start.insert(
            3,
            ThreadCpu {
                name: "zr-room".into(),
                ticks: 1_000,
            },
        );
        let (rows, other) = thread_rows(&start, &BTreeMap::new(), 50, 2.0);
        assert!(rows.is_empty());
        assert!((other - 25.0).abs() < 1e-9);
    }

    #[test]
    fn a_thread_born_inside_the_window_counts_from_zero() {
        let mut end = BTreeMap::new();
        end.insert(
            7,
            ThreadCpu {
                name: "zr-delay-1".into(),
                ticks: 40,
            },
        );
        let (rows, other) = thread_rows(&BTreeMap::new(), &end, 40, 2.0);
        assert_eq!(rows.len(), 1);
        assert!((rows[0].2 - 20.0).abs() < 1e-9);
        assert!(other.abs() < 1e-9);
    }

    #[test]
    fn rss_comes_from_vmrss() {
        let raw = "Name:\topenroom-desktop\nVmPeak:\t 900000 kB\nVmRSS:\t  123456 kB\n";
        assert_eq!(parse_rss_kb(raw), Some(123_456));
        assert_eq!(parse_rss_kb("Name:\tz\n"), None);
    }

    #[test]
    fn the_nearest_rank_percentile_is_the_one_the_report_names() {
        let mut values: Vec<f32> = (1..=100).map(|v| v as f32).collect();
        assert_eq!(percentile(&mut values, 0.95), 95.0);
        let mut one = vec![7.0];
        assert_eq!(percentile(&mut one, 0.95), 7.0);
        let mut empty: Vec<f32> = Vec::new();
        assert_eq!(percentile(&mut empty, 0.95), 0.0);
    }

    #[test]
    fn the_over_budget_share_is_a_percentage_of_frames() {
        // Three of the four frames are over 16.7 ms: the two 17.0s and the 20.0.
        let values = vec![10.0, 17.0, 17.0, 20.0];
        assert_eq!(over_budget_share(&values, FRAME_BUDGET_MS), 75.0);
        assert_eq!(over_budget_share(&[], FRAME_BUDGET_MS), 0.0);
        // Exactly at the budget is not over it: the budget is "≤ 16.7".
        assert_eq!(over_budget_share(&[16.7], FRAME_BUDGET_MS), 0.0);
    }
}
