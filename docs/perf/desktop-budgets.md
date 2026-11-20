# Desktop client — budgets and how they are measured

**Status:** budgets agreed (operator, 2026-11-20); **M1 and M2 measured**
2026-11-20. One target is missed — idle RSS; the frame budget is met in most runs
but not in all. The 20-participant meeting CPU bar is missed on the software
renderer this host defaults to and **met on its hardware path** — 28.9 % against
82 %, the two measured back to back at `6d409f6`. Nothing in this file has been
relaxed;
[`desktop-architecture.md`](../desktop-architecture.md) §4 is where the
milestone's verdict lives, and a miss stays a miss until the operator says
otherwise.

**Later the same day:** ADR-0024's shader landed and the grid was re-measured on
it — **3.19–3.68 ms p95 with 0.00 % of frames over**, and grid RSS down to
173 MiB from 460–542. The frame miss is closed by a code change, not by a
relaxed budget. Idle RSS did not move (129.2 MiB): its cause is the driver, not
the grid. The M1 rows below stand as what the image path measured; the shader's
runs are in [After ADR-0024](#after-adr-0024-the-shader-measured).

**M2 measured:** the live meeting — 19 publishers and one client receiver —
reads **98.5–109.0 % of one core in five of six 120 s runs** (55.9 % once, the
first 19-publisher run) on the software renderer, against the 0.82-core bar taken
from [`client-load.md`](client-load.md). The same client, same load, on this
host's **hardware** renderer reads **28.9–30.5 %** — inside the bar. The bar was
itself taken on hardware graphics (`client-load.md`: ANGLE/D3D11 over an Intel
UHD, "graphics stack confirmed hardware"), so the two are comparable and the
software figure is the rasteriser's bill, not the receive path's. The runs are in
[M2 results: the live meeting](#m2-results-the-live-meeting).

**Then measured, and the miss attributed:** the probe splits a window's CPU by
thread, and four 120 s runs agree to within a point — **79 % of it is the
software rasteriser** (16 llvmpipe threads), **14 % the media thread** that
decodes 19 video and 19 audio streams and mixes them, 4 % iced's loop, 2.5 %
unnamed iced/wgpu threads. The miss is therefore the **software** renderer, not
the receive path — and on the hardware renderer that 79 % term leaves the total
entirely ([the pair](#the-same-client-on-the-hardware-renderer-inside-the-bar)). See
[Where the CPU goes](#where-the-cpu-goes-the-process-split-by-thread).

**And the governor fixed:** it was reading the whole process's CPU against a
1-core budget, so the rasteriser spent 0.84 of that core and the policy demoted
every tile to `Throttle`, decoding ~14 frames a second per slot *and* producing
1 162–1 222 decode errors. [ADR-0027](../adr/0027-decode-budget-is-the-media-thread.md)
points it at the media thread's own CPU: `pressure` is now 0, all 20 tiles are
`Full`, decode is 28 frames a second per slot with **zero** errors, and the
pipeline costs 0.26 of its 1.0-core budget. The process total rose to 119.2–120.0 %
— a taller rasteriser bill, and on the hardware renderer the same client reads
28.9 % ([the pair](#the-same-client-on-the-hardware-renderer-inside-the-bar)):
[the runs](#the-governors-input-is-the-media-thread).

**And the hardware path found:** the miss is closable on a real renderer, and
this host has one. WSLg ships a D3D12 runtime (`/dev/dxg`) and Mesa ships a D3D12
gallium driver; under `WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12` a **windowed** client
enumerates and draws on `D3D12 (Intel(R) UHD Graphics)`. There is still no
hardware *decode* (no `/dev/dri` render node for VA-API) and no `dzn` ICD, so
wgpu's default Vulkan path stays lavapipe — which is why this host's *default*
renderer is software, and why the miss appeared at all. See
[The hardware renderer this host has](#the-hardware-renderer-this-host-has-and-the-two-ways-in).

**Machine:** WSL2 Ubuntu 24.04 on Windows 11, i7-13620H (16 vCPU), 10 GB RAM,
WSLg `wayland-0`, Intel UHD graphics. The host has **two renderers**: a
**software** one, which is wgpu's default here (Vulkan on lavapipe; GL on
llvmpipe when Zink cannot find a hardware Vulkan device to build on), and a
**hardware** one reachable through Mesa's D3D12 gallium driver
(`WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12`), which draws on the UHD through
`/dev/dxg`. Every run names the renderer it used in the probe's `machine` field
(`wsl2-lavapipe` or `wsl2-d3d12`), so a hardware number cannot wear a software
label or the reverse. Both routes are measured, not assumed — see
[the hardware renderer this host has](#the-hardware-renderer-this-host-has-and-the-two-ways-in).
Release profile, `lto = "thin"`, `codegen-units = 1`.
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
| 20-participant meeting CPU | ≤ Chrome baseline at the same load when hardware decode is used | - | M2; the bar is `client-load.md`'s 0.82 cores | **software: 98.5–109.0 % of one core in five of six 120 s runs (one 55.9 %) — a miss against 82 %; hardware: 28.9–30.5 % — inside the bar** |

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

One thing the software renderer cannot show. Lavapipe executes the fragment
shader on the CPU as well, so the frame is not free — it is paid for differently.
The old cost scaled with the *source* resolution: every source pixel, every
frame, on one thread. The new cost scales with the pixels that actually reach the
display — the window, not the source — and llvmpipe spreads those over its worker
threads. That is why the win is 4× here and why the ADR's prediction of "~2 ms" is
1–2 ms low: the rasteriser it left out is still CPU work on this renderer. On the
hardware renderer the grid's *frame time* is the same (~3.1 ms p95, 0 % over on
both), but the rasteriser's CPU and memory are not — grid RSS is 124.8 vs
179.4 MiB, and in the live meeting the process falls from 118 % to 29 % of a core
([below](#the-same-client-on-the-hardware-renderer-inside-the-bar)). The frame
budget does not see the difference here; the CPU budget does.

The pixel path is checked twice in the gate, because a shader that compiles and
draws the wrong thing must not reach a screen: once against the CPU reference as
float arithmetic (`the_shader_matches_the_cpu_reference`), and once by drawing a
tile into an off-screen texture and reading the bytes back, in both a plain and
an sRGB target (`the_shader_draws_the_picture_the_cpu_reference_would`). The
second test skips itself, loudly, on a machine with no wgpu adapter.

## M2 results: the live meeting

M2's gate is the one number M1 could not take: a real meeting. The load is the
product's own — 19 publisher streams into one room, one desktop client
subscribing to all of them — because a synthetic grid cannot show what the
receive path costs.

The harness is [`scripts/desktop-meeting-run.sh`](../../scripts/desktop-meeting-run.sh),
reached through the same entry point (`scripts/desktop-budget.ps1 -Screen meeting`).
It brings the whole stack up on loopback: `zoomd` from a generated anonymous
config, 19 `spikes/s6-load` publishers replaying the committed encoded fixtures
(`video-q`/`video-h`/`audio.opus` — the same ones `client-load.md` used), and the
desktop client, told to join that room (`ZR_ROOM`) and measure itself
(`ZR_BUDGET_SCREEN=meeting`). The client is a receiver only; the room's host is
the harness's own, seated at creation. The window does not open until the media
thread reports its first snapshot (`Screen::meeting` waits for media), so it
covers a live subscription and not a seat warming up. The client subscribes at
the shipped SFU policy (`top_h = 6`): 6 streams at 640×360, 13 at 320×180, plus
19 audio — the same mix the browser baseline received.

Six 120 s runs, one at a time, commit `6d22e66+dirty`:

| Raw file (`desktop-budget-2026-11-20T...`) | Startup | RSS (max) | p95 | Over 16.7 | CPU | governor `load` | `pressure` | video frames decoded | Verdict |
|---|---|---|---|---|---|---|---|---|---|
| `15-31-29` | 52.3 ms | 338.8 MiB | 1.87 ms | 0.00 % | **55.94 %** | 0.16 | 0 | 45 087 | ok |
| `15-39-43` | 140.9 ms | 320.7 MiB | 1.95 ms | 0.06 % | **98.51 %** | 0.98 | 3 | 3 906 | **MISS** |
| `15-41-58` | 52.7 ms | 326.6 MiB | 2.38 ms | 0.00 % | **109.00 %** | 1.18 | 4 | 12 612 | **MISS** |
| `15-44-18` | 54.8 ms | 325.6 MiB | 2.39 ms | 0.00 % | **107.54 %** | 0.93 | 4 | 5 621 | **MISS** |
| `15-46-57` | 163.3 ms | 323.1 MiB | 2.45 ms | 0.03 % | **107.09 %** | 1.11 | 4 | 9 510 | **MISS** |
| `15-49-10` | 72.0 ms | 322.3 MiB | 2.20 ms | 0.00 % | **102.45 %** | 0.91 | 4 | 4 854 | **MISS** |

RSS is `rss_kb.meeting_max`; the meeting screen holds decoded pictures and the
mixer's buffers, so it sits well above the grid's 173 MiB. It is reported and not
budgeted: this file sets no memory target for a live meeting, and inventing one
from these numbers would be a number without a reason. The frame number is the
client's own present clock (~30 fps, 3 615–3 619 frames), and it is comfortably
inside the budget — the meeting screen draws its 19 real tiles for about what the
grid spends on 25 synthetic ones (1.9–2.5 ms against 3.2–3.7 ms), because the
shader's cost scales with the window, not the source.

### The verdict on the software renderer: a miss, and it is the rasteriser

Five of the six runs sit in a tight band at **98.5–109.0 % of one core**; the
budget is 82 %. The bar is [`client-load.md`](client-load.md)'s 0.819 cores for a
20-participant meeting in Chrome — measured on an **Intel UHD with hardware
decode** (ANGLE/D3D11, its graphics stack confirmed hardware). These six runs
rasterised on **lavapipe** — wgpu's default Vulkan backend here has no hardware
device (`dzn` is absent) — and this host has no hardware decode path at all:
`hardware_share` is **0.0** in every run and the hardware counters are all zero.
So every pixel and every macroblock in them is CPU work the browser gave to the
UHD and its compositor. The next section runs the same client, on the same UHD,
and gets a different answer.

That the miss is real is not the same as the Rust client being worse than the
browser, and this file does not say which it is:

- `client-load.md`'s own honesty list draws the line: "If a machine falls back to
  software decode, its total is higher — 0.82 cores is this hardware's number, and
  a floor for weaker ones." No software-decode browser number exists in this repo,
  so there is nothing to compare the client against on equal footing.
- The budget row's own target is conditioned on hardware decode ("at the same
  load when hardware decode is used"). That premise is false on this machine, so
  the target is decided here the way the idle-RSS target was: reported against
  the number it misses rather than quietly restated.
- The two are not even the same workload. The browser baseline includes the
  client's own fake-camera capture and encode (`client-load.md` counts
  `video capture` and part of the renderer) and renders a 1280×720 self-preview;
  the native client measured here is a **receiver only**. So the native run is
  the cheaper job, and the gap against the bar is if anything understated.

What the runs establish, and what M2 contributes, is the number itself: **decoding
19 H.264 streams and 19 Opus streams in software, and rasterising 19 tiles on the
CPU, costs ~1.0–1.1 cores of one i7-13620H vCPU, with the governor held near its
ceiling.** The `pressure` column is the decode-budget governor working as
designed — it climbed to 3–4 (its 0–4 range) in the five high-CPU runs, demoting
the least-important tiles instead of dropping a participant, and the `load` it
reacted to agrees with the probe's independently measured `cpu_pct.meeting`
(0.98 vs 98.5 %, 1.18 vs 109 %), which is the point of keeping both.

### The same client on the hardware renderer: inside the bar

The bar conditions its number on hardware graphics, and this host turns out to
have a hardware renderer — the section after this is how. Running the identical
meeting, same commit, same 19 publishers, same 120 s window, one after the other,
on each of the two renderers:

| Raw file (`desktop-budget-2026-11-20T...`) | `machine` | renderer | `cpu_pct.meeting` (bar 82 %) | `zr-media` | `llvmpipe` | video frames / errors | p95 / over | RSS max |
|---|---|---|---|---|---|---|---|---|
| `22-03-03` | `wsl2-d3d12` | **hardware** (GL → Mesa D3D12 → Intel UHD) | **28.91 %** *ok* | 24.47 % | — | 67 655 / 0 | 2.25 ms / 0.11 % | 284.4 MiB |
| `22-05-21` | `wsl2-lavapipe` | software (Vulkan → lavapipe) | **118.11 %** *MISS* | 26.72 % | 83.98 % | 67 739 / 0 | 2.07 ms / 0.00 % | 346.0 MiB |

Each setting was run twice; the hardware pair read 28.91 % and 30.5 %, the
software pair 118.11 % and 119.2–120.0 % (the table uses the archived run of
each). Three things fall out of the pair:

- **The whole ~89-point gap is the rasteriser.** `zr-media` — the one thread that
  pumps the socket, decodes 19 H.264 and 19 Opus streams and mixes them — is
  24.5 % on hardware and 26.7 % on software: the same work, within noise. The
  hardware run has **no `llvmpipe` thread at all**; the software run has 16 of
  them spending 84 % of a core. The receive path did not change; the painter did.
- **On hardware the meeting is inside the bar, and still decoding in software.**
  28.9 % against 82 %, with `hardware_share` **0.0** in both columns — this host
  has no VA-API device, so the client decodes in software on *both* renderers.
  The browser's 0.819 cores came from hardware graphics *and* hardware decode;
  the client beats that number on hardware graphics alone, with the decode it
  cannot accelerate still on the CPU. The comparison is therefore, if anything,
  conservative for the client.
- **Memory and startup track the renderer too.** RSS drops 346 → 284 MiB
  (lavapipe keeps a 16-thread pool and a JIT), while startup *rises* 60.8 →
  463.8 ms on the first D3D12 launch — the D3D12 driver's cold init is inside the
  `iced_init_to_first_frame` stamp. Neither is judged by a live meeting's budget
  row; both are reported for the record.

The corrected verdict: **the M2 miss is a software-renderer miss.** The bar is met
on the hardware path this host can reach, and the software number measures the
cost of the renderer, not a defect in the receive path — which is what the
per-thread split already said, and this pair now shows directly.

### The hardware renderer this host has, and the two ways in

The pair above rests on one claim: the same host has a hardware renderer, and a
*windowed* client can use it. That claim was verified rather than assumed, because
WSLg ships a D3D12 runtime and Mesa ships a D3D12 driver, so the UHD the browser
used is reachable from inside WSL too. Three things had to line up, and one of them
was wrong in an earlier revision of this file:

- **D3D12 is present.** `/dev/dxg` exists, Microsoft's runtime is installed
  (`/usr/lib/wsl/lib/libd3d12core.so`), and Mesa 25.2.8 ships `d3d12_dri.so`.
- **Vulkan is lavapipe, and that is expected.** `mesa-vulkan-drivers` ships no
  `dzn` ICD (`libvulkan_dzn.so`, `dzn_icd.json`), so `VK_ICD_FILENAMES` has no
  real device to select and wgpu's Vulkan backend is lavapipe by construction.
  This is the whole of the "wgpu sees no GPU while Chromium saw one" puzzle: the
  S7 probe read its hardware adapter through **Windows Chrome** — `probe.mjs`
  drives the installed Chrome on the Windows side, outside WSL, on the Windows
  driver stack — so nothing WSL's Vulkan loader could see was ever involved.
- **The selector is `GALLIUM_DRIVER=d3d12`, not `MESA_LOADER_DRIVER_OVERRIDE`.**
  The probe `crates/zoom-desktop/examples/adapters.rs` calls wgpu's own
  `enumerate_adapters`; run under WSL it reports:

  | `WGPU_BACKEND=gl` plus | adapter wgpu enumerates |
  |---|---|
  | *(nothing)* | `llvmpipe (LLVM 20.1.2, 256 bits)` — `Cpu` |
  | `MESA_LOADER_DRIVER_OVERRIDE=d3d12` | `llvmpipe` — `Cpu` (does **not** reach hardware) |
  | `GALLIUM_DRIVER=d3d12` | **`D3D12 (Intel(R) UHD Graphics)` — `IntegratedGpu`** |

- **A window really does render on it.** Under `GALLIUM_DRIVER=d3d12` the running
  client has **zero `llvmpipe` threads**, exactly one open `/dev/dxg` file
  descriptor and `libdxcore.so` (the D3D12 adapter bridge) mapped; under
  `WGPU_BACKEND=vulkan` it has 16 `llvmpipe` threads, no `/dev/dxg` handle and
  `libvulkan_lvp.so`. The window draws the full 25-tile grid — the same screen the
  meeting runs use — the grid probe reads p95 3.1 ms, and the tile shader's pixel
  comparison against the CPU reference (`the_shader_matches_the_cpu_reference`)
  passes on the hardware adapter exactly as it does on lavapipe.
- **Hardware decode is still absent.** VA-API needs a `/dev/dri` render node and
  this host has none — `card0` is a WSLg `faux_driver` — so `hardware_share` is
  0.0 because there is no device to call, not because the code declines to. This
  is the one part of the browser's advantage the client does not yet share.

The earlier "ruled out" revision was wrong on one point: it used
`MESA_LOADER_DRIVER_OVERRIDE=d3d12`, saw llvmpipe, and concluded that "a window
does not get it". The correct selector is `GALLIUM_DRIVER=d3d12`, and the
`wsl2-d3d12` label the old text distrusted is a label the run now corroborates —
through the probe's `machine` field and the absence of `llvmpipe` threads. The
harness names the renderer; the run proves the name.

The command, for the record — and it is now a switch on the harness,
`.\scripts\desktop-budget.ps1 -Screen meeting -Peers 19 -Renderer hw`:

```bash
WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12 ZR_BUDGET_MACHINE=wsl2-d3d12 \
  bash scripts/desktop-meeting-run.sh run <probe> 260 <commit> 19 120
```

### The one run that does not fit, reported as such

`15-31-29` reads 55.9 % while the other five read 98.5–109.0 %, and it is the
run that decoded the most: **45 087** video frames against 3 906–12 612, over
eleven times the smallest run's work at half its CPU. It is also the one run where
the governor stayed at `pressure = 0` (it saw 0.16 cores) and where the two CPU
readings disagree (0.16 vs 0.56). The two are not the same measurement: `load` is
the governor's **last half-second sample** (`LayerPolicy::observe` stores the
interval's measurement as `self.load`), while `cpu_pct.meeting` is the **mean over
the whole window**. A window that is busy early and quiet in its final half-second
reads high in one and low in the other, and neither number is wrong. The section
below is the breakdown that says which thread spent the window; the run itself
predates it, so nothing here attributes that run's 55.9 % after the fact. What
stands is the caveat the grid section already carries: this machine runs on 8
physical cores shared with a Windows host it cannot see or quiet, and a run
measures the moment as much as the code. The miss stands on the five that agree.

### Where the CPU goes: the process split by thread

The open question above is *which* thread spends the meeting's CPU. The probe now
answers it: it reads `/proc/self/task/*/stat` (`utime + stime`) when the window
opens and again when it closes, groups the threads by name and publishes the
result as `cpu_threads`. Two 120 s runs, one at a time, at the same load as the
table above, commit `9f9c83d+dirty` (the probe change is in that binary):

| Raw file (`desktop-budget-2026-11-20T…`) | `cpu_pct.meeting` | `llvmpipe` (16 threads) | `zr-media` | `main` (iced) | unnamed iced/wgpu (33) | `other` |
|---|---|---|---|---|---|---|
| `17-18-16` | 105.64 % | **83.49** (79.0 %) | 14.93 (14.1 %) | 4.18 | 2.54 | 0.21 |
| `17-20-33` | 105.92 % | **83.73** (79.1 %) | 14.91 (14.1 %) | 4.17 | 2.59 | 0.22 |

Two more runs at the same settings were not archived and read the same shape —
105.39 % with 84.69 llvmpipe / 13.31 media, and 105.48 % with 83.16 / 14.91 — so
the split is stable across four windows. The rows plus `other` equal
`cpu_pct.meeting` to within 0.01 point in every one of them, which is what makes
the rest of this section readable:

- **Four fifths of a meeting's CPU on this host is the software rasteriser.** 16
  llvmpipe threads spend 83.2–84.7 % of one core painting the window. The frame
  cost agrees: 1.97–2.03 ms p95, 0 % over budget, ~30 presents a second. This is
  the term the M1 section predicted ("the rasteriser it left out is still CPU
  work on this machine") and it is not a media cost at all. On a hardware GPU
  this term is what the 0.82-core browser baseline gave to the UHD and its
  compositor.
- **Decode and the mix are one seventh.** `zr-media` — the thread that pumps the
  session, decodes 19 H.264 and 19 Opus streams and runs the mixer — is
  13.3–14.9 %. That is the number the milestone's "CPU against `client-load.md`"
  is really about, and it is the smallest large cost in the window.
- **iced's event loop is 4 %** (`main`) and the threads that never call
  `set_name` — 33 of them, inheriting the binary's `comm` — are 2.5 % together.
  Nothing else is above 0.2 %.
- **The two readings that disagreed measure different intervals**, which is the
  mechanism behind the 0.16 vs 0.56 spread: in these four runs the governor's
  final sample read 0.945, 0.96, 1.0 and 1.256 cores against window means of
  105.4–105.9 %. The two agree when the closing half-second is typical of the
  window and disagree when it is not, which is what a last-sample measure does.
  That is a difference of measurement, not of code, and it is why the probe
  reports both.

One consequence was worth naming, and the operator has since decided it.
**The governor's input was the whole process's CPU** (`media.rs` read
`/proc/self/stat`) against a one-core budget, so on this host the rasteriser
spent ~0.84 of that core before the first frame was decoded: `pressure` sat at 2,
every tile was throttled, and decode was held to ~14 frames a second per slot
while the screen presented 30 fps at 2 ms. The policy was throttling the thing it
*could* throttle rather than the thing that cost.
[ADR-0027](../adr/0027-decode-budget-is-the-media-thread.md) changes the input to
the media thread's own CPU, which is what the budget's name always said it was:
[the runs below](#the-governors-input-is-the-media-thread) are that change
measured.

### The governor's input is the media thread

The policy now reads `/proc/thread-self/stat` — the calling thread's `utime +
stime` — so the 1-core budget is one core of *pipeline*: pump, decoders, mixer.
The process-wide number keeps its own meaning as a measurement rather than a
control input: `cpu_pct.meeting` is still the process's CPU over the window, and
the 0.82-core bar is still judged against it.

Two 120 s runs on each side of the change, 19 publishers, one at a time, commit
`8337b1b+dirty`:

| | `17-18-16`, `17-20-33` (process CPU) | `17-29-11`, `17-31-31` (media thread) |
|---|---|---|
| `pressure` / tile action | 2 / all 20 `Throttle` | **0 / all 20 `Full`** |
| governor `load_cores` | 1.0, 1.256 | 0.25, 0.458 (budget 1.0) |
| `zr-media` (probe) | 14.91, 14.93 % | 26.38, 26.87 % |
| video frames decoded | 35 021, 34 693 (≈14 fps/slot) | **67 696, 67 684 (≈28 fps/slot)** |
| decode errors / keyframe requests | 1 162, 1 222 | **0, 0** |
| `llvmpipe` | 83.73, 83.49 % | 85.15, 85.52 % |
| `cpu_pct.meeting` | 105.92, 105.64 % | 119.20, 120.00 % |
| frame p95 / over budget | 2.03, 1.97 ms / 0 % | 2.22, 2.14 ms / 0 % |
| RSS max | 307.4, 328.4 MiB | 335.3, 337.5 MiB |

Three things in that table are the point:

- **The budget reads inside itself once it measures the right thread.** Full
  decode costs 0.26 of the 1-core budget, so `pressure` stays at 0 and no tile is
  demoted. The governor's 0.25–0.46 and the probe's independent 26.4–26.9 % are
  the same quantity by two paths — the claim ADR-0027 makes testable.
- **The client decodes twice the video, and the decode is clean.** 28 frames a
  second per slot against 14, and **zero** decode errors: the old throttling
  dropped units mid-GOP, lost the reference chain and asked the publisher for
  1 162–1 222 keyframes to repair streams it had damaged itself.
- **The process total rises ~14 points, and the rasteriser is the whole of it.**
  119.2–120.0 % against the 82 % bar, with `llvmpipe` at 85 % of the total — and on
  the hardware renderer the same client reads 28.9 %
  ([the pair](#the-same-client-on-the-hardware-renderer-inside-the-bar)). The
  software figure is a rasteriser bill; the pipeline's own share is the 0.26-core
  term above. Nothing here relaxes a budget.

**And the throttle itself fixed, then measured.** The 1 162–1 222 errors above were
the visible cost of `Throttle` halving on the *access unit*: dropping every other
unit severs H.264's reference chain, so the decoder refuses the orphans and the
client asks the publisher to repair a stream it tore. ADR-0027 made this host's
`pressure` 0, so no tile throttles in the runs above and that symptom does not
appear — but the defect stayed latent for any host that really runs out of its
core, which is exactly where a governor earns its keep.
[ADR-0028](../adr/0028-throttling-drops-whole-gops.md) makes `Throttle` drop
**whole GOPs**, chosen once at each keyframe, so a policy drop can never produce a
decoder refusal. It is proved twice, because the schedule is not the claim:

- **Deterministically** (`crates/zoom-client-media/tests/throttle.rs`, in the
  gate): a real clip with P-frames driven through **40** decoders under
  `Throttle` produces **0 decode errors** and exactly half the frames, and a
  stream that drops resumes at the next IDR — one GOP, 1.0 s at 30 fps — never
  before. The same file runs the unit-alternating scheme over the same clip and
  asserts it *does* tear.
- **Live, forced into `Throttle`.** The governor is pinned at level 2 for the
  run (`ZR_GOVERNOR_PIN=2`, a measurement knob on the media thread that the
  product never sets), so every visible tile throttles on a host whose own load
  would not. 40 publishers, 60 s,
  `desktop-budget-throttle-2026-11-20T22-49-55.json`:

  | | forced `Throttle` (40 publishers) |
  |---|---|
  | `pressure` / governor `load_cores` | 2 (pinned) / 0.35 (budget 1.0) |
  | video units / frames / **errors** | 35 981 / 35 981 / **0** |
  | **keyframe requests** / gaps | **0** / 0 |
  | frame p95 / over budget | 3.16 ms / 0 % |

  A throttled stream decoded at ~15 fps/slot (half of 30 — whole GOPs kept and
  whole GOPs frozen), and **not one** unit was refused: the errors that made the
  old scheme a repair loop are gone, not hidden.

## Probe contract

The app writes one JSON object when `ZR_BUDGET_PROBE` names a path:

```json
{
  "commit": "fa79b9f", "profile": "release",
  "startup_ms": {"process_to_iced_init": 0, "iced_init_to_first_frame": 0, "total": 0},
  "rss_kb": {"welcome_max": 0},
  "cpu_pct": {"welcome_idle": 0.0},
  "cpu_threads": {"window_s": 30, "other_pct": 0.0, "threads": [{"name": "main", "threads": 1, "pct": 0.0}]},
  "frames": {"count": 0, "p95_ms": 0.0, "over_budget": 0, "window_s": 60},
  "screen": "welcome|share|prejoin|grid|meeting",
  "machine": "...", "tiles": 25, "window_s": 60
}
```

`cpu_threads` is the same window split by thread: `/proc/self/task/*/stat`
(`utime + stime`) read at both ends of the window, grouped by `comm`, sorted by
share descending. Instance suffixes are folded so identical workers share a row
(`llvmpipe-0`…`llvmpipe-15` → `llvmpipe`, `threads: 16`) and a group of one keeps
its own name; the thread that called `main` is labelled `main` rather than the
binary's name, and threads that never set one inherit the binary's `comm`. The
rows plus `other_pct` are the window's CPU, so a thread that exited mid-window
lands in `other` instead of vanishing. It is published for the screens that
report a window CPU (`welcome`, `meeting`) and is absent, not empty, on a host
without `/proc`.

A `meeting` run adds one key, `media` — the media thread's last `Stats`
snapshot — and does not open its window until that snapshot first arrives:

```json
"media": {
  "slots": 20, "connected": true, "budget_cores": 1.0, "load_cores": 1.06, "pressure": 4,
  "decode": {"video": {"software": {...}, "hardware": {...}}, "audio": {...},
             "gaps": 0, "keyframe_requests": 0, "hardware_share": 0.0},
  "mix": {"frames_mixed": 0, "starved_frames": 0, "dropped_frames": 0, "clipped_samples": 0},
  "per_slot": [{"label": "…", "action": "Decode", "priority": "Focused", "offered": 0, "skipped": 0}]
}
```

`decode` is the `DecodeReport`'s own JSON — the software/hardware split the
milestone's gate names — `mix` is the mixer's counters and `per_slot` the
governor's per-tile decision. `media` is absent, not empty, when the media thread
never reported, so a missing measurement cannot read as a measurement of
nothing.

`rss_kb` is keyed by the screen that was measured, because a share run's RSS is
not a welcome run's and a report that conflated them could cite the wrong one.
`scripts/desktop-budget.ps1` runs the binary, waits for the probe file, prints
metric / budget / measured / verdict and exits non-zero on a miss; the file that
lands in `docs/perf/raw/` carries the commit, so a number in a report can be
traced to a run and to the code in it.

## How a run is made comparable

Six things were learned the hard way and are now part of the harness, because a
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
5. **In a meeting run, the publishers join first.** The subscriber's `wanted`
   list is drawn from the room roster, so a client that joined before the
   publishers would offer against an empty room and measure nothing. The meeting
   runner sleeps after starting the publishers and before starting the client.
6. **The renderer is named by the run, not asserted by the harness.** The default
   here is software (Vulkan → lavapipe); the hardware path is
   `WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12`, and the caller names it with
   `ZR_BUDGET_MACHINE`. The name travels in the probe's `machine` field and the
   run corroborates it — a hardware run has no `llvmpipe` thread and one
   `/dev/dxg` handle — so a number cannot be quoted under the wrong renderer. A
   label the run cannot corroborate is worse than no label.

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
  only externally measured bar with the same load. Its limit is stated in the bar
  itself: it holds only where the client decodes like Chrome did, i.e. in
  hardware. M2 first measured the native client where it could not honour that
  premise — software graphics *and* software decode, 118 % of a core, a miss —
  then re-measured it on this host's hardware renderer, where the graphics term
  matches the bar's even though the decode still does not: 28.9 %, inside the bar.
  Both numbers are reported; neither relaxes the bar.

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
6. Rendering here has two paths, and a number has to say which. The default is
   software (Vulkan → lavapipe): a frame number from it is a CPU rasteriser's
   number and a memory number includes the driver's compiler. The hardware path
   (`WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12`) draws on the Intel UHD through
   `/dev/dxg`; the probe's `machine` field names the renderer and the run proves
   it (no `llvmpipe` threads, one `/dev/dxg` handle). Hardware *decode* is still
   absent (no `/dev/dri`), so a claim about hardware decode still has to be
   measured where a VA-API device exists.