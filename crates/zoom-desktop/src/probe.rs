//! The budget probe: what the app measures about itself, and when it stops.
//!
//! Contract (docs/perf/desktop-budgets.md §Probe contract): when
//! `ZR_BUDGET_PROBE` names a path, the app writes one JSON object there and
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
//!   window, as a percentage of one core.
//!
//! On a non-Linux host `/proc` does not exist. The frame and CPU numbers are
//! then omitted from the JSON, which the script reports as MISSING — the honest
//! outcome, rather than a zero that looks like a pass.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// How long the idle screens are watched.
const IDLE_WINDOW_S: f32 = 30.0;
/// How long the grid is watched. The budget's "60 s of synthetic frames".
const GRID_WINDOW_S: f32 = 60.0;
/// The budget's per-frame limit, in milliseconds.
const FRAME_BUDGET_MS: f32 = 16.7;

/// Which screen the run is measuring. Passed in as `ZR_BUDGET_SCREEN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Welcome,
    Share,
    Prejoin,
    Grid,
}

impl Screen {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "welcome" => Some(Self::Welcome),
            "share" => Some(Self::Share),
            "prejoin" => Some(Self::Prejoin),
            "grid" => Some(Self::Grid),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Welcome => "welcome",
            Self::Share => "share",
            Self::Prejoin => "prejoin",
            Self::Grid => "grid",
        }
    }

    /// Whether the run has a frame clock and therefore per-frame numbers.
    pub fn has_frames(self) -> bool {
        matches!(self, Self::Grid)
    }

    fn window_s(self) -> f32 {
        if self.has_frames() {
            GRID_WINDOW_S
        } else {
            IDLE_WINDOW_S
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
    rss_max_kb: u64,
    /// Set when `/proc` is not readable, so the writer can omit the numbers
    /// instead of writing zeros.
    cpu_available: bool,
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
    /// Start a probe when `ZR_BUDGET_PROBE` names a path.
    ///
    /// The sampler thread is started here and owns the exit: it waits for the
    /// window, writes the JSON, and calls `process::exit(0)`. Measurement mode
    /// is allowed to end the process — nothing else in the app does.
    pub fn from_env(process_start: Instant, iced_init: Instant) -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("ZR_BUDGET_PROBE")?);
        let screen = std::env::var("ZR_BUDGET_SCREEN")
            .ok()
            .and_then(|raw| Screen::parse(&raw))
            .unwrap_or(Screen::Welcome);
        let window_s = std::env::var("ZR_BUDGET_SECONDS")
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
            commit: std::env::var("ZR_BUDGET_COMMIT").unwrap_or_else(|_| "unknown".into()),
            machine: std::env::var("ZR_BUDGET_MACHINE")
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

        let Some(cpu) = cpu_ns() else {
            return;
        };
        if let Some(previous) = shared.last_cpu_ns {
            let delta = cpu.saturating_sub(previous) as f32 / 1_000_000.0;
            shared.frame_cpu_ms.push(delta);
        }
        shared.last_cpu_ns = Some(cpu);
    }

    /// Stamp a presented frame. Called from `update` on `Message::Presented`.
    pub fn presented(&self, at: Instant) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };

        if shared.first_frame_ms.is_none() {
            shared.first_frame_ms =
                Some(at.duration_since(self.process_start).as_secs_f64() * 1000.0);
            shared.window_started = Some(Instant::now());
            shared.cpu_ticks_at_start = cpu_ticks();
            // Start the per-frame CPU clock at the first frame, so the first
            // tick's delta is a frame's work rather than the startup's.
            shared.last_cpu_ns = cpu_ns();
        }
    }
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
    if meta.screen == Screen::Welcome
        && let (Some(start_ticks), Some(started)) = (state.cpu_ticks_at_start, state.window_started)
    {
        let elapsed = started.elapsed().as_secs_f64();
        if let Some(end_ticks) = cpu_ticks() {
            // USER_HZ is 100 on every Linux this runs on; reading the file's own
            // value would need `sysconf`, i.e. a libc call this crate does not
            // make. The constant is stated here rather than assumed silently.
            let ticks = end_ticks.saturating_sub(start_ticks) as f64;
            let pct = (ticks / 100.0) / elapsed * 100.0;
            cpu.insert("welcome_idle".into(), round(pct as f32).into());
        }
    }

    serde_json::json!({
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
fn cpu_ns() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/self/schedstat").ok()?;
    parse_schedstat(&raw)
}

fn parse_schedstat(raw: &str) -> Option<u64> {
    raw.split_whitespace().next()?.parse().ok()
}

/// `utime + stime` from `/proc/self/stat`, in clock ticks.
fn cpu_ticks() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/self/stat").ok()?;
    parse_stat_ticks(&raw)
}

/// The stat file's second field is `(comm)` and may contain spaces and parens,
/// so the fields are counted from the *last* `)`, not from the start.
fn parse_stat_ticks(raw: &str) -> Option<u64> {
    let close = raw.rfind(')')?;
    let rest = &raw[close + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After `)`: state is field 3, so utime (14) and stime (15) are at 11 and 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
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
    fn the_welcome_window_is_the_idle_one() {
        assert_eq!(Screen::Welcome.window_s(), IDLE_WINDOW_S);
        assert_eq!(Screen::Grid.window_s(), GRID_WINDOW_S);
        assert!(!Screen::Prejoin.has_frames());
        assert!(Screen::Grid.has_frames());
        assert_eq!(Screen::parse("grid"), Some(Screen::Grid));
        assert_eq!(Screen::parse("nope"), None);
    }

    #[test]
    fn schedstat_is_read_from_its_first_field() {
        assert_eq!(parse_schedstat("123456789 42 7\n"), Some(123_456_789));
        assert_eq!(parse_schedstat(""), None);
    }

    #[test]
    fn stat_ticks_are_counted_after_the_command_name() {
        // A comm with spaces and parentheses is legal and would shift every
        // field if the parser counted from the left.
        let raw = "1234 (zoom (desk) top) S 1 2 3 4 5 6 7 8 9 10 111 222 13 14";
        assert_eq!(parse_stat_ticks(raw), Some(333));
        assert_eq!(parse_stat_ticks("garbage"), None);
    }

    #[test]
    fn rss_comes_from_vmrss() {
        let raw = "Name:\tzoom-desktop\nVmPeak:\t 900000 kB\nVmRSS:\t  123456 kB\n";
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
