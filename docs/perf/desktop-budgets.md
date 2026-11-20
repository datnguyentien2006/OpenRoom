# Desktop client — budgets and how they are measured

**Status:** budgets agreed (operator, 2026-11-20); **M1 measured** 2026-11-20.
One target missed — idle RSS, with the cause measured and named — and the frame
budget met in most runs but not in all. Nothing in this file has been relaxed;
[`desktop-architecture.md`](../desktop-architecture.md) §4 is where the
milestone's verdict lives, and a miss stays a miss until the operator says
otherwise.

**Later the same day:** ADR-0024's shader landed and the grid was re-measured on
it — **3.19–3.68 ms p95 with 0.00 % of frames over**, and grid RSS down to
173 MiB from 460–542. The frame miss is closed by a code change, not by a
relaxed budget. Idle RSS did not move (129.2 MiB): its cause is the driver, not
the grid. The M1 rows below stand as what the image path measured; the shader's
runs are in [After ADR-0024](#after-adr-0024-the-shader-measured).

**Machine:** WSL2 Ubuntu 24.04 on Windows 11, i7-13620H (16 vCPU), 10 GB RAM,
WSLg `wayland-0`, **no GPU for wgpu**: Vulkan is lavapipe (LLVM JIT) and GL is
Zink, so every pixel in this file was rasterised on the CPU. Release profile,
`lto = "thin"`, `codegen-units = 1`.
**Units:** sizes are MiB, because the probe reads `VmRSS` in KiB and dividing
by 1024 is the whole conversion. The budgets were agreed as "120 MB" and "200
MB"; they are enforced at 122 880 and 204 800 KiB, so the target is read as
MiB. Where this file quotes the original wording it keeps "MB".
**Script:** [`../../scripts/desktop-budget.ps1`](../../scripts/desktop-budget.ps1).

## The budgets

| Metric | Target | Hard limit | M1 measured (image path) | After ADR-0024 (shader) |
|---|---|---|---|---|
| Cold start → first frame | ≤ 1 s | 2 s | 62 ms warm, 283 ms on the first run after a build | 56.6–66.1 ms on the grid; 133.1 ms on the first welcome run after the build |
| Idle RSS, welcome screen | ≤ 120 MiB | 200 MiB | **127.3–129.7 MiB — over target, under the hard limit** | 129.2 MiB — unchanged, the driver's floor |
| Idle CPU, nothing changing | ~0 | 0.5 % of one core | 0.10–0.26 % | 0.39 % (one run) |
| Installer size | ≤ 30 MiB | — | M5; the release binary alone is 15.4 MiB | M5; not measured |
| 25 tiles at 30 fps, per-frame time | p95 ≤ 16.7 ms | 1 % of frames over 16.7 ms | 12.3–14.3 ms in five of six 60 s runs (two exactly on the 1 % line); **17.9 ms with 26 % over in one, and 17.0 ms with 6.4 % over a 250 s run** | **3.19–3.68 ms, 0.00 % over (two 60 s runs)** |
| 20-participant meeting CPU | ≤ Chrome baseline at the same load when hardware decode is used | — | M2; the bar is `client-load.md`'s 0.82 cores | M2; not measured |

How each is taken: startup is stamped inside the process at `main`, at iced's
boot and at the first presented frame; idle RSS is `VmRSS` sampled through the
idle window with the maximum kept; idle CPU is `utime + stime` over the same
window; the frame number is the process's CPU time at each grid frame-clock
tick, so it covers update, view, layout, the colour work (the CPU conversion in
M1, the fragment shader after ADR-0024), the uploads and the present, but not a
vsync wait.

## M1 results — the runs

Eight runs, one at a time, `WGPU_BACKEND=vulkan` pinned, on commit `fa79b9f`:

| Raw file (`docs/perf/raw/desktop-budget-2026-11-20T…`) | Screen | Startup | RSS | p95 | Over 16.7 ms | Verdict |
|---|---|---|---|---|---|---|
| `09-09-19` | welcome | 283.1 ms | 129.7 MiB | — | — | RSS over target |
| `09-09-51` | welcome | 62.3 ms | 127.4 MiB | — | — | RSS over target |
| `09-10-51` | grid | 69.3 ms | 537.6 MiB | 12.73 ms | 0.66 % | ok |
| `09-11-51` | grid | 71.3 ms | 541.9 MiB | **17.94 ms** | **26.36 %** | **MISS** |
| `09-12-51` | grid | 70.2 ms | 478.7 MiB | 13.65 ms | 1.00 % | ok (at the limit) |
| `09-13-50` | grid | 75.4 ms | 460.4 MiB | 12.32 ms | 0.17 % | ok |
| `09-14-50` | grid | 68.3 ms | 486.6 MiB | 12.56 ms | 0.17 % | ok |
| `09-15-50` | grid | 74.4 ms | 489.3 MiB | 14.29 ms | 1.00 % | ok (at the limit) |
| `09-23-25` | grid, 250 s | 327.4 ms | 372.2 MiB | **17.00 ms** | **6.41 %** | **MISS** |

## What the numbers say

### Startup: 62 ms warm, 283 ms on the first run after a build

The spread is page-cache, not code: the first launch after `cargo build` reads
a 15 MiB binary off the Windows filesystem through WSL's file layer, and the
warm runs are 60–75 ms. Both are far inside the 1 s target, so the budget is
satisfied by the worst number, not the best one.

### Idle RSS: the target was set for a machine with a GPU

127.4 and 129.7 MiB against a 120 MiB target and a 200 MiB hard limit. The miss
is not the app's, and that was measured rather than assumed:

| Run | Window | RSS |
|---|---|---|
| `examples/iced_floor` — iced, one line of text, no app code | 10 s | **150.6 MiB** (3 runs, ±0.2) |
| same, `WGPU_BACKEND=vulkan` pinned | 10 s | **123.6 MiB** |
| `zoom-desktop` on welcome | 30 s | 127.4–129.7 MiB |

So the toolkit and a window cost more than the whole budget before the app
draws anything, and the app adds ~4–6 MiB on top (signalling thread, i18n
catalogues, fonts, the probe). Where the floor goes, per `smaps` of the bare
window:

| Mapping | RSS |
|---|---|
| `libLLVM.so.20.1` (llvmpipe's shader JIT) | 58.9 MiB |
| `libgallium-25.2.8` | 10.1 MiB |
| the app binary | 9.9 MiB |
| `libvulkan_lvp.so` (lavapipe) | 7.3 MiB |
| `mesa-shared` + other Vulkan ICDs probed at start | 12.9 MiB |
| anonymous: heap, stack, driver buffers | 34.0 MiB |

Two readings follow, and both are in ADR-0024 and the architecture plan: the
budget's "iced + wgpu + one window should sit well under 120 MB" was a
hypothesis about a GPU-resident renderer, and on this machine it is false by
30 MiB — the driver's compiler alone is half the budget. On a machine with a
real Vulkan device the floor is the 123.6 MiB figure and the app lands just over
target rather than well over. Relaxing the target is the operator's call; it is
not relaxed here.

### Grid: usually inside, sometimes not, and the spread is not explained

Five of the six 60 s runs put p95 at 12.3–14.3 ms with 0.17–1.0 % of frames
over — two of them exactly on the 1 % line, which is worth noticing rather than
counting as comfortable. The sixth is 17.9 ms with 26 % of frames over, and the
250 s run is 17.0 ms with 6.4 % over: same binary, same commit, same command,
minutes apart. So the slow mode is real, it outlasts a minute, and it is not
noise around an otherwise tight distribution.

What it is not:

- **Not host CPU load**, at least not as visible here. Three more runs sampled
  system-wide busy from `/proc/stat` around the probe (in WSL2 that is all 16
  logical CPUs, host included): the busy figure was within half a point across
  a fast run and a slow one, so the machine was not busier when the frames were
  slow.
- **Not the frame queue.** The slowest 60 s run has the highest RSS (541.9 MiB),
  which suggested one, but the slow 250 s run has the lowest of the day
  (372.2 MiB) and a later 16.0 ms run sat at 400 MiB beside a 13.0 ms run at
  533 MiB. The correlation reverses; it was a coincidence in one run and this
  file does not get to keep it.
- **Not the harness.** Generating the 25 synthetic frames is 0.28 ms of the
  frame; the app is conversion-bound (below).

What is established: the frame is 85 % colour conversion, so per-frame CPU time
tracks the core's effective throughput, and the same code on the same commit
produces 12.3 and 18.0 ms at different moments. The remaining candidates are the
CPU's effective speed under SMT (16 vCPUs on 8 physical cores, shared with a
Windows host that does not report its own work to Linux) and llvmpipe's JIT work
for pipeline states first used in a run. This file does not distinguish them,
and a mechanism invented to fill the gap would be worse than the gap.

The honest verdict: **the frame budget is met in most runs and missed in some,
on a machine that cannot promise a quiet core.** The milestone's stop rule says
a miss is reported with the number, which is what this section is. Removing the
conversion from the CPU is ADR-0024's shader, scheduled for M2 before decode;
that would leave ~2 ms of frame, and a 50 % slower core would still be inside
the budget. It is not done in M1, whose job was to measure this path. It was
done immediately after M1, before any decoder, and is measured below; this
paragraph stands as what the image path did.

The cost split behind that claim, `examples/convert_cost.rs`, measured the same
day:

| Per frame, 25 tiles at 640×360 | Cost |
|---|---|
| I420 → RGBA (the path the renderer takes) | **10.5–11.5 ms** |
| allocating and memsetting the 25 RGBA buffers | 2.3–2.6 ms (inside the above) |
| generating the 25 synthetic I420 frames | 0.28 ms |
| everything else (upload, present) | ~1 ms |

### Grid RSS: a plateau, not a leak

460–542 MiB across the six 60 s runs, 372 MiB in the 250 s run, and 403–519 MiB
across four 250 s runs earlier that day — the longer window is not the higher
number, so it is not a leak. 25 tiles of RGBA at 30 fps is 23 MB a frame, so a
cache holding a dozen frames or so explains the whole figure, and it stops
there. It is not in the budget table and is reported because a
multi-hundred-MiB number in a native app should never be discovered later.

### After ADR-0024: the shader, measured

ADR-0024's decision was that M2's first change, before any decoder lands, is a
`shader::Program` that uploads the decoder's three I420 planes and does the
colour matrix in the fragment shader. It landed the same day — `tile.rs` — and
the grid was re-measured on it: same machine, same command, one run at a time.

| Raw file (`desktop-budget-2026-11-20T...`) | Screen | Startup | RSS | p95 | Over 16.7 ms | Verdict |
|---|---|---|---|---|---|---|
| `10-20-12` | welcome | 133.1 ms | 129.2 MiB | — | — | RSS over target |
| `10-21-13` | grid | 66.1 ms | 173.2 MiB | 3.68 ms | 0.00 % | ok |
| `10-22-14` | grid | 56.6 ms | 173.1 MiB | 3.19 ms | 0.00 % | ok |

The welcome run is the 30 s window; the two grid runs are 60 s and 1 803 / 1 802
frames (30.05 fps: one present per tick, so the count is not the 60 Hz redraw
being counted twice). Against the image path's 12.3–17.9 ms and 460–542 MiB.

What changed, and what it means:

- **The conversion is gone.** 25 tiles × 640×360 was 5.8 M pixels of scalar
  integer maths a frame — 10.5–11.5 ms, 88 % of the frame. The fragment shader
  does the same matrix, three texture samples per *displayed* pixel.
- **The upload is 8.6 MB a frame, not 23.0.** Three `R8Unorm` planes, each
  written straight from the decoder's `Vec<u8>` — no repacking, no RGBA buffer
  to allocate or memset.
- **The RGBA cache is why RSS fell 3×.** 460–542 MiB was `iced`'s image cache
  holding a dozen or so 23 MB frames; with no `image` widget there is no cache,
  and the grid sits at 173 MiB. This is the "plateau, not a leak" section above,
  resolved by removing the thing that plateaued.

One thing this machine cannot show. Lavapipe executes the fragment shader on the
CPU as well, so the frame is not free — it is paid for differently. The old cost
scaled with the *source* resolution: every source pixel, every frame, on one
thread. The new cost scales with the pixels that actually reach the display — the
window, not the source — and llvmpipe spreads those over its worker threads. That
is why the win is 4× here and why the ADR's prediction of "~2 ms" is 1–2 ms low:
the rasteriser it left out is still CPU work on this machine. On a real GPU that
term approaches zero, so this figure is a floor for the improvement and not a
ceiling; the M2 gate still has to be measured where the renderer is real.

The pixel path is checked twice in the gate, because a shader that compiles and
draws the wrong thing must not reach a screen: once against the CPU reference as
float arithmetic (`the_shader_matches_the_cpu_reference`), and once by drawing a
tile into an off-screen texture and reading the bytes back, in both a plain and
an sRGB target (`the_shader_draws_the_picture_the_cpu_reference_would`). The
second test skips itself, loudly, on a machine with no wgpu adapter.

## Probe contract

The app writes one JSON object when `ZR_BUDGET_PROBE` names a path:

```json
{
  "commit": "fa79b9f", "profile": "release",
  "startup_ms": {"process_to_iced_init": 0, "iced_init_to_first_frame": 0, "total": 0},
  "rss_kb": {"welcome_max": 0},
  "cpu_pct": {"welcome_idle": 0.0},
  "frames": {"count": 0, "p95_ms": 0.0, "over_budget": 0, "window_s": 60},
  "screen": "welcome|share|prejoin|grid",
  "machine": "...", "tiles": 25
}
```

`rss_kb` is keyed by the screen that was measured, because a share run's RSS is
not a welcome run's and a report that conflated them could cite the wrong one.
`scripts/desktop-budget.ps1` runs the binary, waits for the probe file, prints
metric / budget / measured / verdict and exits non-zero on a miss; the file that
lands in `docs/perf/raw/` carries the commit, so a number in a report can be
traced to a run and to the code in it.

## How a run is made comparable

Four things were learned the hard way and are now part of the harness, because a
budget number without them is a number about the machine of the moment:

1. **One run at a time.** A `cargo build` beside a grid run moved its p95 from
   12.2 to 18.7 ms. The scripts do not guard against this; the person running
   them does.
2. **The renderer is pinned.** `WGPU_BACKEND` defaults to `vulkan` in
   `desktop-budget-run.sh`. Left to its own choice, wgpu's pick on this machine
   spent unbounded time failing over: two runs in four never presented a first
   frame inside 120 s.
3. **`+dirty` means the binary.** The commit label is `<sha>` or `<sha>+dirty`,
   and dirty is computed from `crates/`, `Cargo.toml` and `Cargo.lock` only —
   a whole-tree check marked every run after the first one dirty, because the
   first one's own raw JSON lands in the tree.
4. **The commit crosses as an argument, not an environment variable.** WSL2
   hands only `WSLENV`'s list of Windows variables to the Linux process, so
   `ZR_BUDGET_COMMIT` exported in PowerShell never arrived and every raw file
   said `"commit": "unknown"`.

## Why these numbers

- **1 s to first frame** is the difference a native app is supposed to buy over a
  browser tab; 2 s is where a user notices.
- **120 MB idle** is a *ceiling with headroom*: iced + wgpu + one window should sit
  well under it. The web client at 20 participants holds ~60 MB of JS heap and a
  multi-hundred-MB browser process tree; the desktop app is one process. M1
  measured the hypothesis and found it wrong on a machine with no GPU — see
  above — which is why the number is reported against the target it misses
  rather than quietly restated.
- **16.7 ms p95 at 25 tiles** is 60 fps with no dropped frame. The grid is the
  place where a retained-mode toolkit would struggle; iced's Model-Update-View
  does not, and M1 found that the cost that was there was our own colour
  conversion, not the toolkit. ADR-0024 moved that conversion into a shader; the
  grid now sits at 3.2–3.7 ms, and the toolkit's own share is what is left.
- **Chrome parity** keeps the two clients honest against each other; it is the
  only externally measured bar with the same load.

## M0 status — the instrument exists, the numbers do not

Kept for the record: in M0 the build and the window were verified and **every
number in the table above was unmeasured**. The startup probe did not exist yet,
so "it opens under WSLg" was the whole claim.

## Honesty rules for this file

1. A budget without a run behind it reads "not measured", never "ok".
2. Measurements state the commit, the machine and the command.
3. A miss is reported with the number and the cause; the budget is not relaxed
   without the operator saying so.
4. Startup on WSLg includes WSL's own overhead when measured from Windows
   (`wsl.exe` launch); the probe's `process_to_first_frame` is measured *inside*
   the process, and both numbers are reported.
5. A run measures the app only if nothing else is running. A number taken beside
   a build is not a measurement, and the harness cannot detect the mistake for
   you.
6. Rendering here is software. A frame number from this machine is a CPU
   rasteriser's number and a memory number includes the driver's compiler; any
   claim about GPU behaviour has to be measured where a GPU exists.