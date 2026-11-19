# Desktop client — budgets and how they are measured

**Status:** budgets agreed (operator, 2026-11-20); measurements land with the app
in M1. Nothing in this file is a result yet — the "measured" column stays empty
until a run fills it, and a miss is reported as a miss.
**Machine:** WSL2 Ubuntu 24.04 on Windows 11, i7-13620H (16 vCPU), 10 GB RAM,
WSLg `wayland-0`, Intel UHD graphics via `dzn`/Dozen. Release profile,
`lto = "thin"`, `codegen-units = 1`.
**Script:** [`../../scripts/desktop-budget.ps1`](../../scripts/desktop-budget.ps1).

## The budgets

| Metric | Target | Hard limit | How it is measured |
|---|---|---|---|
| Cold start → first frame | ≤ 1 s | 2 s | `ZR_BUDGET_PROBE=1` run: the app stamps `Instant` at process start (`main`), at iced init, and at the first `window::Event::RedrawRequested` after the first draw; the probe JSON records the deltas |
| Idle RSS, welcome screen | ≤ 120 MB | 200 MB | `VmRSS` of the process after 30 s idle, sampled 5× and taking the max |
| Idle CPU, nothing changing | ~0 | 0.5 % of one core | `/proc/<pid>/stat` deltas over 30 s with no input |
| Installer size | ≤ 30 MB | — | M5: installer artefact on disk, codecs excluded |
| 25 tiles at 30 fps, per-frame time | p95 ≤ 16.7 ms | 1 % of frames over 16.7 ms across 60 s | the grid probe: 60 s of synthetic frames, per-frame CPU timestamps, p95 and over-budget share computed by the script |
| 20-participant meeting CPU | ≤ Chrome baseline at the same load when hardware decode is used | — | M2: same room, same 19 publisher streams, compare against `client-load.md`'s 0.82 cores |

The Chrome baseline is a measurement, not a target: 0.819 cores / 612 s, 83 %
of it decode + composite ([`client-load.md`](client-load.md)). Matching it is the
bar; beating it needs hardware decode.

## Probe contract

The app writes one JSON object when `ZR_BUDGET_PROBE` names a path:

```json
{
  "commit": "…", "profile": "release",
  "startup_ms": {"process_to_iced_init": 0, "iced_init_to_first_frame": 0, "total": 0},
  "rss_kb": {"welcome_max": 0, "grid_max": 0},
  "cpu_pct": {"welcome_idle": 0.0},
  "frames": {"count": 0, "p95_ms": 0.0, "over_budget": 0, "window_s": 60},
  "screen": "welcome|share|prejoin|grid",
  "machine": "…", "tiles": 25
}
```

`scripts/desktop-budget.ps1` runs the binary, waits for the probe file, prints a
table of metric / budget / measured / verdict, and exits non-zero on a miss. It
records the commit and the machine into `docs/perf/raw/desktop-budget-<stamp>.json`
so a number in a report can be traced to a run.

## Why these numbers

- **1 s to first frame** is the difference a native app is supposed to buy over a
  browser tab; 2 s is where a user notices.
- **120 MB idle** is a *ceiling with headroom*: iced + wgpu + one window should sit
  well under it. The web client at 20 participants holds ~60 MB of JS heap and a
  multi-hundred-MB browser process tree; the desktop app is one process.
- **16.7 ms p95 at 25 tiles** is 60 fps with no dropped frame. The grid is the
  place where a retained-mode toolkit would struggle; a Model-Update-View with
  image handles may not, which is exactly what M1 measures before any codec
  exists.
- **Chrome parity** keeps the two clients honest against each other; it is the
  only externally measured bar with the same load.

## M0 status — the instrument exists, the numbers do not

Recorded so nobody reads this file as a result:

- **Build:** `cargo build --release -p zoom-desktop` succeeds on this machine
  with no `-dev` packages (78 s, whole iced tree from scratch). The binary links
  only `libc`/`libm`/`libgcc`; Wayland, X11, xkbcommon and the GL/Vulkan loaders
  are `dlopen`ed at runtime (`docs/desktop-rust-inventory.md`).
- **Run:** the release binary opens a window under WSLg and its event loop is
  still alive after 5 s. That is "it starts", not "it draws in ≤ 1 s" — the
  startup probe is not written yet, so **every number in the table above is
  still unmeasured**.
- **Artefact size:** the release binary is **17 MB** against the ≤ 30 MB
  installer budget. Informative, not a verdict: an installer adds what a binary
  does not.

## Honesty rules for this file

1. A budget without a run behind it reads "not measured", never "ok".
2. Measurements state the commit, the machine and the command.
3. A miss is reported with the number and the cause; the budget is not relaxed
   without the operator saying so.
4. Startup on WSLg includes WSL's own overhead when measured from Windows
   (`wsl.exe` launch); the probe's `process_to_first_frame` is measured *inside*
   the process, and both numbers are reported.