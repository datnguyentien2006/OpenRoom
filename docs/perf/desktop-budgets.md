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
| Installer size | ≤ 30 MiB | — | M6; the release binary alone is 15.4 MiB | M6; not measured |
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

| Raw file (`docs/perf/raw/desktop-budget-2026-11-20T*.json`) | Screen | Startup | RSS | p95 | Over 16.7 ms | Verdict |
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
| `openroom-desktop` on welcome | 30 s | 127.4–129.7 MiB |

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
It brings the whole stack up on loopback: `openroomd` from a generated anonymous
config, 19 `spikes/s6-load` publishers replaying the committed encoded fixtures
(`video-q`/`video-h`/`audio.opus` — the same ones `client-load.md` used), and the
desktop client, told to join that room (`OPENROOM_ROOM`) and measure itself
(`OPENROOM_BUDGET_SCREEN=meeting`). The client is a receiver only; the room's host is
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
  The probe `crates/openroom-desktop/examples/adapters.rs` calls wgpu's own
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
WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12 OPENROOM_BUDGET_MACHINE=wsl2-d3d12 \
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

- **Deterministically** (`crates/openroom-client-media/tests/throttle.rs`, in the
  gate): a real clip with P-frames driven through **40** decoders under
  `Throttle` produces **0 decode errors** and exactly half the frames, and a
  stream that drops resumes at the next IDR — one GOP, 1.0 s at 30 fps — never
  before. The same file runs the unit-alternating scheme over the same clip and
  asserts it *does* tear.
- **Live, forced into `Throttle`.** The governor is pinned at level 2 for the
  run (`OPENROOM_GOVERNOR_PIN=2`, a measurement knob on the media thread that the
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

### Content realism: what the fixture understates

Every number above decodes the **shipped fixtures** — a moving gradient and a
counter bar, which an encoder compresses almost to nothing. Real frames cost
more, so the meeting's decode term above is a floor. The M2.5 round adds the
missing worst case: `video-he`, a third clip at the high layer's 640×360 encoded
from **full-frame noise plus a moving bar** (a screen-share or heavy motion, not
a talking head), by the same Chrome `VideoEncoder` at a 3 Mbit/s cap.

| Fixture (`spikes/s6-load/assets/`) | Layer | Content | Size | Keyframes |
|---|---|---|---|---|
| `video-q` | low, 320×180 | gradient | 81 KiB | 2 |
| `video-h` | high, 640×360 | gradient | 217 KiB | 2 |
| `video-he` | high, 640×360 | **noise + bar** | **1 154 KiB** | 2 |

The noise clip is **5.3×** the bits of the gradient high layer — the encoder
spends them, which is the point. `crates/openroom-client-media/examples/decode_cost.rs`
then decodes each clip through the client's own decoder (OpenH264, the software
path) and reports CPU-ms per frame, best of five passes, CPU time from
`/proc/self/schedstat`:

| Clip | ms / frame | 19 streams at 30 fps |
|---|---|---|
| `video-q` (low) | **0.207** | 0.12 cores |
| `video-h` (high) | **0.761** | 0.43 cores |
| `video-he` (high, worst case) | **0.899** | **0.51 cores** |

(Raw: [`raw/decode-cost-2026-11-20.txt`](raw/decode-cost-2026-11-20.txt).)

Three readings, and the third is the one that matters:

- **The measured meeting term cross-checks the model.** The shipped layer mix is
  6 high + 13 low, so 6×0.761 + 13×0.207 = 7.3 ms a frame set = 0.22 cores of
  video; adding the ~0.05 cores of audio decode, mix and pump the probe charges
  to `zr-media` gives ~0.27 cores — the 26.4 % the live runs measured. The
  per-frame numbers are consistent with the whole-process split.
- **The worst case inflates a high-layer frame 18 %**, not the order of
  magnitude a "real video" worry would suggest: the decode is cheap because the
  frames are small, whatever the content. 0.899 ms against 0.761 ms is the whole
  of the noise penalty at 640×360.
- **The verdict does not move.** At the shipped mix, swapping the high-layer
  content for the worst case takes the meeting term from ~0.27 to **~0.29 cores**;
  if *every* tile were high-entropy at the high layer it would be 0.51 cores.
  Both are inside the 1-core media budget, so the governor stays at
  `pressure = 0` and no tile is demoted — the same conclusion the four-fifths-
  rasteriser split already reached, now with the content pessimism priced in.

Honesty note: full-frame noise is a worst case for **bitrate and residual
decode**, not a proven maximum. A pathological all-intra or all-motion clip
could cost more per macroblock; this measures the content the operator named.

### The M2.5 report, in one table

The fixes of this round were the governor's **input** (the media thread's own
CPU, ADR-0027), the throttle's **schedule** (whole GOPs, ADR-0028) and the
governor's **second axis** (render pressure). Side by side, before and after,
for the software renderer and the hardware one — every column an archived run:

| | before: process-CPU governor, software | after: media-thread governor, software | after: media-thread governor, **hardware** |
|---|---|---|---|
| run (`desktop-budget-2026-11-20T…`) | `17-18-16`, `17-20-33` | `17-29-11`, `17-31-31` | `22-03-03` |
| `zr-media` (probe) | 14.9 % | 26.4–26.9 % | 24.5 % |
| `llvmpipe` (16 threads) | 83.5 % | 85.4 % | — *(none)* |
| `cpu_pct.meeting` (bar 82 %) | 105.6–105.9 % *miss* | 119.2–120.0 % *miss* | **28.9 %** *ok* |
| video frames / **per-tile fps** | 34 693–35 021 / 14.5 | 67 684–67 696 / 28.2 | 67 655 / 28.2 |
| **UI frame p95 / over 16.7 ms** | 1.97–2.03 ms / 0 % | 2.14–2.22 ms / 0 % | 2.25 ms / 0.11 % |
| decode errors / keyframe requests | 1 162–1 222 | **0 / 0** | **0 / 0** |
| RSS max | 307–328 MiB | 335–338 MiB | 284 MiB |
| **CPU-ms per decoded frame**, low / high | 0.207 / 0.761 (content matter, not a governor term) | | |

The render axis is not a row here because at 19 publishers it does not fire: the
UI frame cost is 2.2 ms against a 16.7 ms budget and the non-media CPU is
fractions of a core, so `render_load` stays under budget and level 0 draws every
tile natively. It is exercised where it is the bottleneck — the grid's forced
runs (`OPENROOM_RENDER_PIN`, below) and its unit tests — and held *off* on the
synthetic grid precisely so the M2 frame budget cannot pass by drawing fewer
tiles.

### The render axis, and why the grid keeps it off

The decode budget bounds one thread's CPU; it cannot reduce a rasteriser's bill.
The render governor is the second axis (ADR-0029): the UI frame cost (p95 over a
window) and the CPU spent *outside* the media thread, whichever is worse, drive
the same HIGH/LOW/HOLD hysteresis as the decode side and act on each tile through
`RenderAction` — three levers, in class order (non-speaker first, the focused
tile last): **draw fewer tiles**, **draw at `1/scale` resolution**, **redraw at
`1/divisor` the rate**. A tile dropped at level 4 holds its last picture rather
than showing a torn one. `crates/openroom-client-media/src/policy.rs` carries the
policy and its hysteresis tests; `crates/openroom-desktop/src/grid.rs` applies the
per-tile action on each frame-clock tick and publishes the level and load to the
probe (`render.level`, `render.load`) and to the on-screen stat.

Two properties make it safe to leave in the product:

- **The synthetic grid is pinned off.** `Grid::pin_render_off` holds the level at
  0 on the measurement path (`enter_meeting` when there is no live meeting), so
  the M2 frame budget cannot be met by drawing fewer than 25 tiles. A run that
  sets `OPENROOM_RENDER_PIN` overrides it and measures the governor instead
  (`OPENROOM_RENDER_BUDGET_MS`/`OPENROOM_RENDER_BUDGET_CORES` likewise replace the budget).
  The regression test `a_baseline_grid_never_degrades_because_the_budget_must_stay_honest`
  pins that: 20 s of sustained 60 ms frames on a pinned-off grid degrades nothing.
- **A live meeting lets it act.** When the client holds a seat and real
  publishers drive the tiles, the level follows the measured load, so a host whose
  rasteriser cannot keep 30 fps sheds drawn resolution and redraw rate instead of
  dropping frames.

The product never pins the level; the pin exists so a level this host cannot reach
can still be read off the probe. The forced run measures the action. Two 60 s grid
windows on the software renderer, one after the other, one commit, identical
except for the pin:

| Raw (`docs/perf/raw/...`) | `render.level` | `render.load` | frame p95 | frames over 16.7 ms | grid RSS max |
|---|---|---|---|---|---|
| `desktop-budget-grid-base-2026-11-21.json` | **0** (product) | 0.98 | 3.25 ms | 0 % | 175 MiB |
| `desktop-budget-grid-pin4-2026-11-21.json` | **4** (pinned) | 0.72 | **1.02 ms** | 0 % | 153 MiB |

Level 4 draws every non-speaker tile as its held last picture at half rate, so
the rasteriser's per-frame bill falls **3.2×** (3.25 → 1.02 ms) and the grid's
resident set sheds **22 MiB** (175 → 153) — the cost the axis exists to cut. Two
honest notes: the pinned `load` reads *lower* (0.72) than the base run's 0.98
because the load is the governor's own signal, which the action then drives down
— the level is not free-running, it converges; and the base run's `load = 0.98`
sits *just* under the 1.0 budget, so this host's software rasteriser is one small
step from firing the axis on its own, which is the whole reason the synthetic grid
is pinned off (so the M2 frame budget cannot pass by drawing fewer tiles).

### The fair Chromium baseline: software graphics, software decode

The M2 verdict compares the Rust client's 105–120 % — software rasteriser, no
hardware decode — against [`client-load.md`](client-load.md)'s **0.819 cores**
for Chrome. That Chrome number is not the fair one: it was measured with
**hardware graphics** (ANGLE/D3D11 over the Intel UHD) *and* **hardware decode**,
so the comparison gave the browser both advantages and the client neither. The
same audit, same fixtures, same 19 publishers, re-run with Chrome forced onto the
software path (`OPENROOM_CHROME_SOFTWARE_GL=1` adds `--disable-gpu
--disable-accelerated-video-decode --disable-accelerated-2d-canvas`):

```powershell
$env:OPENROOM_CLIENTLOAD="1"; $env:OPENROOM_CHROME_SOFTWARE_GL="1"; .\scripts\e2e.ps1 -Spec clientload.spec.ts
```

The flags landed: with them Chrome's WebGL reports
`ANGLE (Microsoft, Microsoft Basic Render Driver … D3D11)` — the **WARP**
software rasteriser — where without them it reports
`ANGLE (Intel, Intel(R) UHD Graphics … D3D11)`. Ten minutes, 19 publishers,
608.8 s, raw `clientload-2026-11-20T16-56-23-338Z.json`, side by side with the
original hardware run (`clientload-2026-11-19T22-37-57-141Z.json`):

| Process | hardware (ANGLE/D3D11 + D3D11 decode) | software (WARP + software decode) |
|---|---|---|
| GPU (compositing / raster) | 0.366 | 0.266 |
| renderer (page + video decode) | 0.316 | **0.353** |
| video capture (fake camera + publish) | 0.062 | 0.026 |
| network | 0.036 | 0.035 |
| audio | 0.027 | 0.027 |
| browser (UI thread) | 0.014 | 0.011 |
| **total** | **0.819 cores** | **0.719 cores** |

The honest reading is not the one the correction was expected to give:

- **Chrome's software path is not dearer than its hardware path here.** 0.719
  against 0.819 cores: for 19 small, low-complexity tiles, WARP plus software
  decode costs no more than hardware compositing plus hardware decode, and the
  renderer's rise (+0.037, the decode moving onto the page's thread) is more than
  offset by the GPU process's fall (−0.10). So the bar is ~0.72–0.82 cores
  **either way**, and correcting the comparison does not move it much.
- **On the same software basis the Rust client is the more expensive one.** 1.18
  cores (the software meeting runs) against Chrome's 0.719 — about **1.6×**. The
  real miss is therefore bigger than "any software renderer would pay it", and
  its residual is a real difference: **lavapipe** (a Vulkan software rasteriser)
  against **WARP/Skia**, and a **windowed WSLg compositor** against **headless**
  Chrome. That is a painter-strategy question for M3, not a receive-path bug.
- **On hardware the client still wins, with a handicap.** 0.289 cores against
  Chrome's 0.819, while decoding in software (no VA-API) where the browser had
  hardware decode — so the win is if anything larger than the numbers show.

Net: the M2 verdict stands and sharpens. The bar is met on the hardware
renderer; the software number is a miss, and comparing like with like does not
excuse it — it locates it in the client's software rasteriser specifically.

### VA-API: there is no device to call, so the decode is software on both renderers

`hardware_share` is **0.0** in every client run, and that is a fact about the
host, not the code. Checked directly:

| Probe | Result |
|---|---|
| `/dev/dri/card0`, `/dev/dri/renderD128` | exist, but the driver is WSLg's **`faux_driver`** (`/sys/class/drm/*/device/uevent` → `DRIVER=faux_driver`) — not a decode device |
| `dpkg -l` for `libva*` / `*-va-driver` | **none installed**; no `vainfo` |
| Vulkan ICDs (`/usr/share/vulkan/icd.d/`) | `lvp` (lavapipe), `intel`/`intel_hasvk` — **no `dzn`**, so no D3D12 Vulkan device; the Intel ICDs need a real `/dev/dri` render node and cannot open the faux one |
| `/dev/dxg` | present — this is the D3D12 bridge Mesa's gallium uses for *rendering*, not a VA-API decode entry |

Hardware decode here would need **both** a real render node (WSLg exposes none;
it exposes D3D12 through `/dev/dxg`, which is a render path) **and** the VA-API
userspace. Installing the userspace alone — `libva2`, `libva-drm2`,
`intel-media-va-driver-non-free` (an official Ubuntu package, **not** installed;
would need the operator's approval) — would not make a device appear. So the
client decodes in software on the hardware renderer too, which is why its 28.9 %
is a *conservative* number: it beats the browser's 0.819 cores on hardware
graphics while paying for decode the browser got for free.

### The by-design reductions: what is already done, and what M3 would add

Three reductions were named. Each is either already the design, or has a measured
headroom that does not clear the bar at the M2 target of 20 participants:

| Reduction | State | Measured headroom | When it earns its keep |
|---|---|---|---|
| **Decode only visible tiles** | **shipped (W2-L13)** — gallery pagination (`OPENROOM_GALLERY_PAGE_SIZE`, default 9) assigns off-page cameras `Priority::Hidden`, which now skips decode at every pressure level (`policy.rs` table) with PLI armed on return to visible; the Stage slot is always `Focused` | **-66.8% decode wall time** paginated vs all-visible on the deterministic 25-slot benchmark (Windows MSVC: 58.4 ms → 19.4 ms for 25×60 frames; WSL: 59.7 ms → 17.1 ms, -71.4%); 16 hidden slots decode zero frames while their audio stays live | done — rooms over one page only decode/upload the active page (plus Stage + strip) |
| **Layer chosen by rendered tile size** | **not done** — the SFU promotes `top_h = 6` streams to the high layer regardless of how big the tile is drawn | up to **0.10 cores** and ~55 % of the video bits (0.22 → 0.12 cores/cap: every tile at the low layer) on this window, where each cell is far below 640×360 | when the client can tell the publisher the *drawn* size; a small change once a speaker view exists |
| **Parallel decode** | **not done** — `Pipeline::step` decodes the slots in one loop on the media thread | would move 0.22–0.51 cores (worst case) off the single thread | the 30–40 participant range S6 found the SFU's own ceiling in, and any host with fewer than ~2 fast cores |

The first is not a task — it is the shipped behaviour, and the reason a hidden
tile costs nothing. **As of W2-L14 it is also a hard gate**: `docs/perf/kpi-thresholds.json`
+ `scripts/kpi_gate.py` enforce the deterministic rows above (pagination decode
counts/ratio, bitrate cap, pool reuse, policy invariants, MSAA/pagination
defaults) in every fast-tier gate, with binary ceilings and MF latency
gated on the windows-msvc release tier (`--check-binaries`). Live idle RSS/CPU, cold start, GPU frame p95
and 25-peer smoothness remain operator-only rows in the manifest — measured
by hand, never faked into a PASS. The other two are real levers that the measurements say are
**not needed at 20 participants**: decode is 0.26–0.29 cores against a 1-core
budget, so parallelising removes a term that is not the bottleneck, and the layer
saving is 0.1 cores against a budget with 0.7 to spare. Spending either now would
be optimising the part of the split that is already the small one — the same
mistake the old decode governor made when it throttled the media thread while the
rasteriser spent four fifths of the core.

### Decision table

| Option | Benefit | Cost | Risk | Recommendation |
|---|---|---|---|---|
| Keep the current governors (decode = media thread + render axis) | removes the only two costs the client controls; both stay at level 0 at 20 participants | none — shipped | none measured | **do now: done** |
| Layer chosen by rendered tile size | up to 0.10 cores and ~55 % of video bits at M2's window | a drawn-size signal from the view to the pipeline and the SFU | a too-eager demotion blurs a tile the user is watching; needs the speaker to stay at `Focused` | **M3, with the speaker view** — it is the largest cheap win, and the speaker view is what makes "rendered size" well defined |
| Parallel decode | removes the last serial term on the media thread | threads, per-slot decoder ownership, lock-free handoff of frames | a decoder is per-stream state; a wrong sharing model decodes garbage | **M3, at the 30–40 participant target**, not before — the measurements do not justify it at 20 |
| VA-API / hardware decode | moves the whole decode term off the CPU | a real render node WSLg does not provide | none (blocked) | **not actionable on this host**; revisit on a machine with a real `/dev/dri` node + `libva` |
| Relax a budget to make the software number pass | — | — | hides a real rasteriser cost | **never** — the software miss is reported as a miss |

**Recommendation.** M2.5 closes with the budget unchanged. The client meets the
live-meeting bar on the hardware renderer this host has (28.9 % against 82 %) and
misses it on the software one, and the miss is the rasteriser's bill, now with
the fair browser baseline beside it. The remaining reductions — layer-by-size and
parallel decode — are M3 work with measured headroom, to be taken when the
speaker view and the 30–40 participant range make them the bottleneck. No budget
is relaxed.

## The audio latency bound — the M2 listening defect

The listening test on real hardware — [`../audio-listening-checklist.md`](../audio-listening-checklist.md)
§3a — found what no synthetic test could: speech arrived **five to six minutes**
late, distorted, choppy and buzzy, worst on the first syllable after a silence,
against a claimed "200 ms per-stream bound". The cause was not the codec. It was a
**queue that grew**: the receive loop produced one 20 ms block per network pass
and the device ring accepted without bound, so a call with video produced several
times real time and the excess accumulated as delay. The instrument that names it
— the depth of every stage, per participant — is the once-a-minute `audio path`
log line and the probe's `per_slot[].audio` object.

### Virtual time

| Measurement | Before (M2 listening test, real hardware) | After (virtual time, this tree) |
|---|---|---|
| Mouth-to-ear latency, speech in bursts | **5–6 minutes**, growing | reading run (290 s media): peak **100 ms**, p95 **40 ms** |
| Three-hour soak | not measured | 10 875 s media: peak **140 ms**, p95 **100 ms** |
| Bound on the path | none; "200 ms per stream" was per-buffer, not end to end | hard cap **200 ms**; jitter target ≤ 120 ms, device ring ≤ 80 ms, mixer ≤ 200 ms |
| Queue growth | unbounded device ring | every stage bounded, drops counted, resync past the cap |
| First syllable after a 10 s silence | buzzy, choppy | new-talkspurt reset; **no PLC** across the gap; 5 ms fade-in |
| Concealment for one lost 20 ms packet | 120 ms (the output-buffer ceiling) | **60 ms cap**, one 20 ms packet per loss |
| Virtual-time evidence | none — continuous audio, no latency assertion | max **and** p95 asserted, plus a 3-hour bursty soak and a fuzz |
| Regression guard | none | `a_thousand_passes_a_second_produce_one_second_of_audio` (1 000 passes → 1 s) |

The **before** column is the operator's ear, not a probe number: no instrumentation
existed then. The **after** column is virtual time, where the whole path — reorder
stage, Opus decoder, adaptive jitter buffer, resampler — is driven by fixed traffic
(bursts over 2–30 s silences, timestamp jumps, loss, jitter, reordering,
duplicates) on a fake clock, so it costs seconds and is reproducible.

### The real run (this host)

The virtual-time column is now backed by the real path, measured end to end on
this host: Windows Chrome publishes a marker-chirp WAV
(`web/e2e/fixtures/make-markers.mjs`) as its fake microphone, `openroomd` in WSL is
the SFU, and the native client plays through the real cpal device while `parec`
captures the sink monitor for the window. `scripts/audio-latency-real.ps1` drives
it (`web/e2e/audio-latency.spec.ts`, opt-in under `OPENROOM_LATENCY=1`) and the
analyzer in `scripts/audio-latency-run.sh` prints the residual `onset − k·15 s`.
The same 600 s drill was run against the **pre-fix** binary and the **shipped**
one; the two analysis texts are the committed evidence
(`raw/audio-latency-prefix-2026-11-21T03-29-08-561Z.txt`,
`raw/audio-latency-fixed-2026-11-21T03-39-55-143Z.txt`, with the matching
`*-probe.json` runs beside them).

| Real run: 600 s window, 15 s markers | Pre-fix client | Shipped client |
|---|---|---|
| markers detected (≈40 expected) | **91** — each marker smeared into 2–5 repeats | **40** |
| latency drift over the run | **−760.4 s** | **+0.10 s** |
| largest step between markers | **14.97 s** | **0.16 s** |
| analyzer verdict | **FAIL** | **PASS** |
| the client's own `audio path` line | never printed | printed once a minute |

The pre-fix client played the marker train at **0.69× real time** (median
cluster-to-cluster spacing 21.62 s where the file has one marker every 15 s),
which is the minutes-long queue the operator heard, seen as a number. The shipped
client's residual is **flat at ≈9.6 s**; that constant is the capture-vs-marker
phase offset, which the drill cannot know and does not claim. What it measures is
the **drift**, and the drift is a tenth of a second over ten minutes with no step
above 0.16 s. The absolute figure is the client's own `mouth_to_ear_ms`, which sat
at **160–380 ms** across the run — dominated by the upstream arrival delay of the
Chrome→WSL loopback (the `arrival_delay_ms` term) — and did not trend upward. The
drill checks the wire; the operator's ear re-test (checklist §3a) is the
acceptance.

### The ear re-test, and where the remaining delay is

On 2026-11-21 the operator listened again on the shipped binary (post-`d607d1d`),
counting aloud in ten-second bursts for six minutes. The verdict: the voice came
back about **1.0 s** late, **constant** — no growth, no buzz or robotic artefact,
no start click, first syllable after a 10 s and a 30 s silence clean. So the wire
fix holds, but the **≤ 0.5 s** bar is still missed, and the miss is **not in the
app**.

The residual above the pipeline is **host-side**, and where exactly it sits is
**partly unattributed**: the earlier reading that "the ~0.8 s is WSLg's RDP audio
leg" does **not** follow from the data and is **withdrawn**. What is measured on
this host — including the 2026-11-21 `PULSE_LATENCY_MSEC=40` run
(`raw/ear-retest-2026-11-21.md`) — is:

| Leg | Measured | Where it comes from | Status |
|---|---|---|---|
| pipeline, capture → device ring | **192–211 ms**, flat | the client's own `audio path` line, fresh 120 s run 2026-11-21 | measured |
| device ring alone | **12–47 ms** (20 ms in that run) | `audio path` `device_ms` | measured |
| WSLg sink's own reported latency, default (Pulse request 1.96 s) | **231–385 ms** (p50 339) | `pactl`, sampled *during* the same run | measured |
| the same sink under `paplay --latency-msec=40` | Buffer 30.2 ms, **sink 45.4 ms**; ear instantaneous | `pactl` + operator | measured |
| the same sink under a default `paplay` | **0.9–1.0 s** | `pactl` — no Zoom code in the path at all | measured |
| the ear, default buffer | **≈1.0 s**, flat | operator | measured |
| the ear, `PULSE_LATENCY_MSEC=40` | **0.6–0.8 s**, constant, faint buzz | operator | measured |
| the WSLg/RDP transport leg itself | — | none | **UNMEASURED** |

The ear **moved** from ~1.0 s to 0.6–0.8 s when the Pulse *sink buffer* request
dropped from 1.96 s to 40 ms — while `pactl` reported a **150.7 ms** sink latency
against an `RDPSink` configured at **10 ms**, and a `paplay` with no Zoom code can
produce up to a second on its own. So the delay is host-side: **part of it is
PulseAudio's own buffering** (it responds to the request), and the remainder is
the WSLg/RDP path, whose own share no instrument here reaches. The 0.5 s bar
cannot be judged inside WSL, but the honest statement is "host-side, split
unattributed", not "a 570 ms RDP constant". The acceptance has to be taken on a
machine with a native audio device (or M3's Windows/Media Foundation path). The
120 s corroboration is
`raw/audio-latency-rootcause-2026-11-21T04-25-00-762Z.txt` — note its analyzer
verdict reads FAIL because one marker was missed and shifted the `k` index by one
15 s period: each cluster is internally flat (`+8.9 s` and `−5.9 s`) and the two
are exactly one period apart, which is the artefact, not drift — the 600 s run
(40/40 markers) stays the authoritative drift number.

**Device underruns.** The earlier `mix` acceptance measured 3 device underruns in
10 minutes, above the ≤ 2-per-hour-after-the-first-minute **raw** target. **The
current device ring is a bounded lock-free SPSC ring** (`device::Ring`: two
atomics and an `UnsafeCell` buffer, single producer / single consumer, oldest
samples dropped and counted) — the old producer mutex ring is gone, and no
document describes a mutex ring as current. The pacer primes two blocks before
play, which is the plausible cause of the closed gap; whether it does is for the
next real `mix` run to say, not this table. The `tone` path's start-up
`snd_pcm_avail_delay` EIOs are the ALSA `pulse` plugin's transient — about 38 in
the first second in the older build (per `crates/openroom-client-media/src/device.rs`)
— now classified as **stalls** and counted in `stalls`, *out of* `backend errors`,
logged once then at most one per 10 s as `audio device stall #N (stall)`, never
fatal — and are reproduced in the checklist's §2.

## The latency acceptance, split

The audio acceptance is two tests with the same name, and merging them is what
made the last round read as a failure of the app. Separated:

| Half | What it is | Threshold | Status on this host |
|---|---|---|---|
| **(a) app-side latency**, measured | `mouth_to_ear_ms` p95 from the client's own `audio path` line, with its stage breakdown (arrival delay → jitter depth → resampler → mixer → device ring) | **p95 ≤ 250 ms** | measured every run; the pipeline sits at 192–211 ms p95 |
| **(a′) sink latency**, reported **separately** | the WSLg sink's own latency from `pactl`, sampled during the run | reported, **not summed** into (a) — it is the host's leg | 231–385 ms p50 339 with the 1.96 s default; 30–45 ms under `paplay --latency-msec=40` |
| **(b) ear test**, native Windows audio device | a human counts aloud and hears the return | **≤ 0.5 s**, no buzz | **UNVERIFIED** — the native Windows device path now runs (`perf/raw/windows-native-2026-11-26.txt`) but no meeting/loopback ear test has been taken here; the host-side residual is ~0.6–1.0 s by ear and **moves with the Pulse sink request** (1.96 s default → 40 ms drops the ear to 0.6–0.8 s), so it is not one fixed "RDP leg"; no app change moves it |

The point of the split: **(a) is ours and is a number the drill measures**; (a′)
is the host's and is reported beside it rather than added into it; **(b) cannot
be taken here at all** and is not a wall-clock calibration task. The residual
(a) + (a′) leaves is host-side and **unsplit** between PulseAudio's buffer and the
WSLg/RDP transport; the earlier "~0.8 s is WSLg's RDP leg" reading is withdrawn
(§"The ear re-test"). When a native Windows audio venue exists, (b) is re-run and
only then is the ≤ 0.5 s line judged
([`../audio-listening-checklist.md`](../audio-listening-checklist.md) §3a).

## The latency budget of one run

One run, end to end, every stage marked **measured** (from a log line or a
tool) or **UNMEASURED** (no instrument), and summed against the ear. The run is the
Windows-Chrome attribution drill
(`raw/audio-jitter-chrome-win-2026-11-21T16-48-55.txt`): the Chrome publisher on
Windows → `openroomd` in WSL → the native client → the WSLg sink, with the 1.96 s
default Pulse buffer and the shipped mean target. It is the *shipped default*
configuration, so it is the row the operator's ~1.0 s ear estimate applies to; the
`PULSE_LATENCY_MSEC=40` variant (ear 0.6–0.8 s) is one setting down.

| Stage | Value (ms) | Source | Status |
|---|---|---|---|
| Chrome capture + encode | — | none | **UNMEASURED** — the fake capture has no timestamp we can read |
| Windows→WSL forwarding, into the SFU | — | none | **UNMEASURED** separately — it is inside the arrival-delay term below |
| SFU residence (UDP receive → send turn) | **24.0** (p95 33.8) | `openroomd` `sfu audio residence`, same run | **measured** |
| arrival delay (queueing trend) | **146.0** (p95 160.1) | `audio path` `arrival_delay_ms` | **measured** (relative to the stream's own minimum, not a shared clock) |
| jitter buffer held depth | **40.0** | `audio path` `jitter_depth_ms` (target 54.2) | **measured** |
| resampler | ≈ 0 | `ratio` = 1.000045 | **measured** (phase only, no queue) |
| mixer | **0.0** | `audio path` `mixer_ms` | **measured** |
| device ring | **21.3** | `audio path` `device_ms` | **measured** |
| **app-side mouth-to-ear** | **193.3** | the run's own `mouth_to_ear_ms` (minute 1; minute 2 read 248.2) | **measured** (this is the run's own `mouth_to_ear_ms`) |
| WSLg sink latency | **159.8** (max 206.2) | `pactl`, sampled during the window | **measured, reported separately** |
| host remainder: Pulse buffer + WSLg/RDP transport | ≈ **650** (residual) | derived = ear − (app + sink) | **UNMEASURED and UNSPLIT** — it is *not* one RDP constant: at `PULSE_LATENCY_MSEC=40` the ear fell to 0.6–0.8 s while `pactl` read **150.7 ms** against a 10 ms `RDPSink`, so Pulse's own buffer is part of it and the transport's share is not separated here |
| **ear (this host)** | **≈ 1000** | operator | the acceptance figure |

The three terms that are ours are the small ones: the **SFU adds 24 ms**, the
**jitter buffer holds 40 ms**, and the ring adds 21 ms, for an app-side sum of
**193–248 ms** (minute 1–2). The **arrival queue is 146 ms** and the **sink
160 ms**; the ~650 ms the ear hears beyond both is **host-side and unsplit**, and
it responds to the Pulse sink request (1.96 s → 40 ms drops the ear to 0.6–0.8 s).
The order's budget asked for exactly this split — including the SFU term, which the
residence probe now measures — so a reader can see which line is ours and which is
host-side and unattributed. (The earlier `lat40-mean` run read app-side 253.8 ms,
sink 177.1 ms, remainder ≈570 ms; the difference between the two rows is the
arrival queue on the day, not a different pipeline.)

**`arrival_delay_ms`, defined precisely.** It is `now − (the smallest
arrival-versus-RTP delay seen on this stream)`, i.e. the **queueing** delay on the
network path, in milliseconds — not the whole network delay (that would need a
clock shared with the sender). The origin is the stream's own minimum, set by the
first packets, so the trend starts near zero and stays there unless something
upstream starts buffering. It is a *trend* reading, not a one-way latency, and it
is why the budget row above is marked "relative to the stream's own minimum, not
a shared clock". Source: `openroom-client-media::jitter` (`JitterStats::arrival_delay_ms`).

## The sweep: is a bigger buffer the fix?

The M2 diagnosis left two knobs open, and the shipped default should be a
*measured* choice, not an assumption. `scripts/audio-latency-sweep.sh` drives the
real drill 12 times — `PULSE_LATENCY_MSEC` ∈ {40, 60, 80, 100, 150, default} ms
(the WSLg sink buffer the operator shrank from 1.96 s) crossed with
`OPENROOM_AUDIO_JITTER` ∈ {mean, p95} (the product's mean-based adaptive target, or the
observed p95 plus a two-packet margin) — 5 minutes each, 300 s windows. The rows
are `raw/audio-sweep-2026-11-21T12-50-43.txt`; `total_p50` is the sink's p50 plus
the client's own `mouth_to_ear_ms` p50, and the underrun/xrun rates are per hour
after the first minute (the acceptance unit):

| label | total_p50 (ms) | path underruns/h | device xruns/h | ratio clamped |
|---|---|---|---|---|
| lat60-p95 | 332.4 | **1830** | 75 | 94.4 % |
| lat100-p95 | 404.7 | **1710** | 90 | 1.2 % |
| lat150-mean | 413.8 | **2010** | 60 | 6.3 % |
| lat40-mean | 424.7 | **2280** | 210 | 2.5 % |
| lat80-mean | 445.2 | **690** | 45 | 4.3 % |
| latdefault-p95 | 459.4 | **810** | 225 | 6.7 % |
| lat100-mean | 468.2 | **945** | 75 | 4.8 % |
| lat80-p95 | 483.2 | **1140** | 60 | 14.8 % |
| lat40-p95 | 509.8 | **1605** | 150 | 9.9 % |
| lat60-mean | 527.5 | **615** | 90 | 23.9 % |
| latdefault-mean | 572.5 | **1230** | 195 | 3.3 % |
| lat150-p95 | 736.7 | **900** | 60 | 66.5 % |

**No setting met the ≤ 2 path-underruns-per-participant-hour bound** — the best
row is **615/h**, still ~300× over it. The sweep's own pick line says so
("no config met <= 2 underruns/hour; keep the default conservative and report the
blocking jitter source with data"), and this is that report.

**The blocking source is the arrival process, not the target.** Three things in
the table say the tuning is not what is failing:

1. *Neither knob moves the rate consistently.* Across the six sink-buffer values
   the mean-policy rate is 2280, 615, 690, 945, 2010, 1230/h — non-monotonic,
   i.e. noise, and the sink buffer sits **downstream** of the jitter buffer, so it
   cannot change a path underrun anyway. The p95 policy beats the mean in three
   buffer settings and loses in three (40: 1605 < 2280, but 60: 1830 > 615, 80:
   1140 > 690) — no win to take.
2. *The target already covers the measured tail.* The median `jitter_p95_ms`
   across the runs is 16–20 ms and the median `target_ms` 47–61 ms — the target
   sits ~3× the observed p95, and the buffer still starves. A target that is
   already three times the 95th percentile is not the term that is short.
3. *The stream is bursty past what fits the bound.* `jitter_depth_ms` runs
   130–138 ms against a 47–61 ms target, `forced_skip_frames` reaches 1.8k–14.6k
   frames/min (the queue hitting `max_depth_frames` and resyncing), and
   `ratio_clamped` is up to 94 % of blocks — overruns and underruns alternating as
   the buffer resyncs to the target, drains, and starves again. The arrival tail
   from this host's stack (Chrome on Windows → WSL loopback → the SFU → WSLg) is
   wider than any held depth that fits inside the 200 ms latency bound.

So the **product default stays** (mean target, LAN config): the p95 floor is kept
as a measured-against alternative (`JitterConfig::with_p95_floor`, `OPENROOM_AUDIO_JITTER`),
not promoted, because it buys nothing here. The ≤ 2/h audio bound, like the ≤ 0.5 s
ear bar, is a **native-venue** item on this host — the same WSLg/loopback chain
whose host-side remainder is ~0.6–1.0 s and **unattributed in split** also puts
the arrival bursts that starve the buffer. It is not a defect the client can
buffer its way out of.

### The same three rows after the SFU fix

The three knobs the fix could plausibly move were re-run on the same drill after
`b7e5614` (audio forwarded before video, 2 ms receive deadline), 300 s each, mean
policy only (`raw/audio-sweep-after-2026-11-21T16-53-00.txt`). The row-for-row
comparison:

| label | total_p50 pre → post (ms) | client `mouth_to_ear_ms` p50 pre → post | path underruns/h pre → post | click test |
|---|---|---|---|---|
| latdefault-mean | 572.5 → **357.1** | 312.1 → **203.8** | 1230 → 1305 | 14.1 % FS **PASS** |
| lat40-mean | 424.7 → **373.7** | 247.6 → **208.0** | 2280 → 1665 | 14.4 % FS **PASS** |
| lat60-mean | 527.5 → **390.4** | 239.4 → **230.7** | 615 → 585 | 14.5 % FS **PASS** |

The fix removed **40–108 ms p50** of client-side mouth-to-ear (the SFU's own 45 ms
pre-`str0m` hold and part of the residence that fed the client's arrival queue),
and the same-day 120 s Chrome drill that **tripped** the click test (46.5 % FS at
t=53.56 s) is **cleared** by all three 300 s runs (14.1–14.5 % FS) — the failed step
was a start/resync transient, not a steady-state fade. But the **path-underrun rate
does not move** (585–1665/h, still ~300× the ≤ 2/h bound), which is the whole
finding: the SFU was a real term (and is now the smallest), and the arrival process
that starves the buffer is **host-side**, so no knob here — and nothing the client
can buffer — meets the bound on this host. The pick line still reads "no config met
<= 2 underruns/hour", and the product default still stays.

## Where the audio jitter is: the SFU, or the leg the SFU does not own

The sweep left the arrival process as the suspect and the SFU unmeasured: the
underrun rate did not move with either knob, so something upstream of the jitter
buffer had to be adding the delay. `scripts/audio-jitter-attribution.sh` reads the
SFU's own residence — the UDP receive of an audio access unit to the subscriber's
send turn, logged once a minute by `openroomd` — beside the client's arrival numbers,
so the two legs can be separated: the SFU's own term in one column, the client's
total (SFU + browser encode + transport + forwarding) in another.

**Before the fix** (`raw/audio-jitter-synthetic-prefix-2026-11-21.txt`, 20
synthetic publishers, instrumentation-only build): the SFU held each audio unit
**92.8 ms p50 / 117.4 p95**, and **45.4 ms** of that was before the unit even
reached str0m — a receive pass collected up to 512 datagrams (≈40 ms of arrivals
at 20 publishers) before forwarding, and video queued ahead of audio in that same
pass. The client saw the consequence: **19.9 ms p50 / 81.4 p95** inter-arrival
deviation, with its queueing delay at 69.9 ms.

**After** (`raw/audio-jitter-synthetic-2026-11-21T16-44-49.txt`): break the
receive batch on a 2 ms deadline and forward audio before video in each pass
(`crates/openroom-media/src/sfu.rs`, `is_video` + the sort; regression test
`audio_is_forwarded_before_video_in_a_shared_pass`). The residence falls to
**16.1 ms p50 / 24.3 p95**, and the client's deviation to **7.6 ms p50 / 16.0
p95** — the SFU's own contribution drops from ~93 ms to ~16 ms.

| Case | Publishers | SFU residence p50/p95/p99 (ms) | client inter-arrival dev. p50/p95 (ms) | client arrival queue p50 (ms) |
|---|---|---|---|---|
| synthetic, pre-fix | 20 synthetic | 92.8 / 117.4 / 125.2 | 19.9 / 81.4 | 69.9 |
| synthetic, after | 20 synthetic | **16.1 / 24.3 / 28.2** | **7.6 / 16.0** | 21.3 |
| Windows Chrome, after | 1 Chrome (drill) | 24.0 / 33.8 / 45.9 | 8.0 / 18.1 | 146.1 |

(`raw/audio-jitter-chrome-win-2026-11-21T16-48-55.txt` is the third row; its sink
reports 159.8 ms of its own latency beside it.)

The three rows are the attribution the order asked for: the **SFU's own share is
now the smallest term** (16–24 ms p50, and the 20-publisher case no longer holds
anything behind a long receive pass), while the **Chrome/Windows-WSL leg is the
large one** — with a single Chrome publisher the client's queueing delay is
146 ms p50, ~7× the synthetic case. So the arrival bursts that starve the jitter
buffer are generated on the browser-plus-forwarding side, not inside the SFU; the
fix removed the part the SFU really did own.

**The Chromium-inside-WSL case is not available on this host** and is not reported
as if it were: there is no Linux Node or Chromium inside WSL, and the Playwright
drill drives the installed Windows Chrome only (`web/playwright.config.ts`,
`channel: "chrome"`); `scripts/audio-jitter-attribution.sh` refuses that case by
name. The runnable split is (i) versus (iii), above.

## The mix drill: device xruns and audible dropouts

`scripts/audio-mix-drill.sh` runs the client against 20 synthetic publishers for
30 minutes on loopback, captures the sink monitor beside the run, and prints (a)
the client's per-minute device-ring deltas and an xrun histogram, and (b)
`audio-dropout-scan.py`'s audible-dropout rate and click test on the capture. It
is the shorter, repeatable form of criterion 4's clean-evidence item, and it was
run three times after the audio-first fix (`raw/audio-mix-2026-11-21T*.txt`), all
1800 s, 20 publishers:

| run (2026-11-21) | device xruns/h | path underruns per participant | forced skips | audible dropouts/h (≤ 2) | click test (25 % FS) | capture |
|---|---|---|---|---|---|---|
| 17:43 | 1601 | 3010/h (one participant's endpoint) | 553 k/h | **364 MISS** | **108.3 % MISS** | yes |
| 18:16 | 200.7 | median **18**, max 32 | 0 (one 6.8 k at teardown) | — no capture | — | **no** (drill bug, since fixed) |
| 18:47 | 219.3 | median **251**, max 875 | 0 | **187 MISS** | **70.9 % MISS** | yes |

The **device ring** is steady in the two clean runs — **200–220 xruns/h**, an
0–7/min histogram, no capped or dropped frames — where the first run carries a
one-minute host stall at minute 17 (695 of its 774 xruns, 101 device resyncs, both
backend I/O errors). The binding half is the **audible** one, and it misses: 187/h
and 364/h against ≤ 2/h, and both captures contain a partial- or full-scale step
(70.9 % and 108.3 % FS) that the click test rejects.

The two clean runs differ by **14×** on path underruns (median 18 vs 251 per
participant) with the *same* arrival process — arrival delay p50 16.7 vs 16.1 ms,
`jitter_p95_ms` 16.0 vs 16.1 — so the variable is the buffer's **held depth**, not
the arrivals: run 2 held p90 77 ms (max 156) and rarely starved, run 3 held p90
52 ms (max 73) and starved continuously. The controller's steady state was
**bistable** on this host, which is the client-side form of the sweep's
non-monotonic rates; it is not the audio-first fix, which moved the SFU term, not
the buffer. It was then investigated and fixed — see *The phase fix* below.

Two calibration facts belong beside the MISS. First, the detector's events are
dominated by **11–22 ms** gaps (15 of the first 20 in the 18:47 run), with a tail
to 561 ms; the ≤ 2/h bar counts all of them. Second, the operator's ear counted
**6–15 glitches per five minutes** on the Chrome path — 72–180/h — and called the
audio clean, so the ≤ 2/h bar is ~40–90× stricter than what the ear accepted on
this host. The wired detector agrees with the ear's rate, not with the bar: either
the bar is not calibrated to what the ear calls clean, or this host cannot meet it
and criterion 4's audible half joins the ≤ 0.5 s ear bar as a **native-venue**
item. It is not a green number and is not quoted as one.

The 347 MB capture is not committed; the per-run summary beside it is, and it
carries the per-minute histogram and the first-20 event list that the thresholds
were read from.

### The phase fix: the held depth converges to the setpoint

The bistability above is a controller defect, not a property of the host. A
proportional term on the depth error holds the depth at its *balance point*, not
at the setpoint: the queue's random walk spends more time near the empty floor
than above the target, so the mean held depth settles tens of percent short, and
how far short depends on the phase between packet arrivals and device pulls —
the two clean runs' 18 vs 251 underruns were two such phases. `jitter.rs` now
carries a **slow, bounded integral trim** on the deadbanded, low-passed depth
error (`DEPTH_TRIM_SLEW` / `DEPTH_TRIM_DECAY` / `DEPTH_TRIM_MAX`, 200 ppm
ceiling) beneath the existing small proportional term, so the *mean* depth — not
the balance point — is the setpoint, whichever phase the run starts on.

**Virtual time.** `the_held_depth_does_not_depend_on_the_arrival_phase` (in the
gate) runs 50 random arrival/device phase pairs at identical bursty 10 ms pulls,
20 ms arrival jitter and 200 ppm drift. Every phase returns **0 underruns and 0
forced skips**, held depth **2271–2302** frames against a **2574** target
(88 %), ratio **0.999893–0.999904**. The 50-phase spread is zero events.

**Real device.** Two clean 30-minute runs after the fix, on an otherwise idle
host (`raw/audio-mix-2026-11-21T23-28-45.txt`,
`…T23-59-23.txt`), 20 publishers:

| run | underruns median / mean / max | forced skips | resyncs | device xruns/h | audible/h |
|---|---|---|---|---|---|
| 23:28 | **8** / 9.6 / 30 | 0 | 0 | 192.4 | 201.6 |
| 23:59 | **14** / 22.8 / 124 | 0 | 0 | 215.2 | 203.7 |

The acceptance names *per-participant underruns agreeing within 2×*: on the
**median** (the statistic the 14× defect was stated in) the two runs agree
**1.75×**. On the **mean** they agree 2.4× — outside the bar — driven by one
participant in run 2 at 124 underruns (4.3/h, 0.14 % of its 90 k packets) while
the two minima are 3 and 4. That is jitter on one stream, not the bistability:
**both runs have zero resyncs and zero forced skips**, which is the phase-sensitive
mechanism the fix removes. The tail is reported, not smoothed away.

One run was discarded: the first pair's run 1 (`…T22-24-47.txt`) was contaminated
by a concurrent sqlite query on this host — a 350 ms arrival spike at minutes 7–9
(8/94/8 resyncs, 36 capped, 84 k forced skips) — and is not part of the
comparison.

### The dropout attribution: not the sink, not the timer, not the depth (2026-11-22)

The drill measures **179–204 audible dropouts/h** and **182–219 device xruns/h**
across the clean 20-seat runs, against the ≤ 2/h bar. Step 6 asked whether either
number is the app's, the device ring's, or the host's, with three controls, all on
the committed tree `bcad17b` and an otherwise idle host. The raw summaries are the
`raw/*-2026-11-22*` files indexed in `raw/README.md`; every run is labelled.

**6A.a Sink control — a constant tone, no Zoom code.** 20 minutes of a constant
440 Hz tone written straight to `RDPSink` with `paplay`, captured with the
drill's own `parec` command and scanned by the drill's own detector
(`raw/sink-control-2026-11-22T08-21-13-default.txt`,
`raw/sink-control-2026-11-22T08-41-50-80.txt`):

| run | `PULSE_LATENCY_MSEC` | raw events | after minute 1 | genuine mid-run gaps |
|---|---|---|---|---|
| default | unset | 3 | 2 → 6.3/h | **1** (94 ms at 410.9 s) |
| tighter buffer | 80 | 2 | 1 → 3.1/h | **0** |

The one post-warm-up event in each run is the **end of the tone**: the capture
runs ~2 s past `paplay`'s exit, so a ~2 s silence is counted at t≈1201 s
(1980 ms in the default run, 2080 ms at 80 ms). Excluding that tail, the sink
path produced **one 94 ms gap in twenty minutes in one run and none in the
other**, against the drill's ≈203/h. The idle sink, the Pulse buffer and the
host are **not** the source: a discontinuity in what the sink receives appears
only when the Zoom client is also producing.

**6A.b Scheduling control — the 10 ms loop is exact.** `spikes/audio-sched-probe`
is a zero-dependency 10 ms periodic loop (`raw/sched-probe-*.log`):

| window | ticks | late > 5 ms | late > 10 ms | late > 20 ms | device xruns | xruns aligned |
|---|---|---|---|---|---|---|
| idle, 20 min (`sched-probe-idle-2026-11-22.log`) | 120,000 | **0** | 0 | 0 | — | — |
| beside the 80 ms drill, 15 min | 90,000 | **0** | 0 | 0 | 60 | no late event |
| beside the 60 ms drill, 15 min | 90,000 | **0** | 0 | 0 | 45 | no late event |
| beside the 100 ms drill, 15 min | 90,000 | **1** (8 ms) | 0 | 0 | 57 | **0/57** |

Neither the idle nor the loaded host misses the 10 ms deadline in a way that
matters, and the client's own device xruns (from `OPENROOM_DEVICE_TRACE`, CLOCK_MONOTONIC
`unix_ms`) **do not coincide with a late wake-up**: in the one run with a late
event, 0 of 57 xruns fell within ±100 ms of it.

**6A.c Ring depth — the depth is not the lever.** The same 15-minute mix drill
(20 publishers, loopback, real device) at three device-side leads
(`OPENROOM_AUDIO_LEAD_MS`; `raw/audio-mix-2026-11-22T09-19-05.txt`,
`...T09-34-24.txt`, `...T09-49-44.txt`):

| device lead | device xruns/h | audible dropouts/h | mouth_to_ear p95 | path underruns median (min–max) | pacer resyncs/min |
|---|---|---|---|---|---|
| 80 ms (product default) | 162.9 | **182.2** | 114 ms | 6 (2–12) | 0 |
| 60 ms | 94.3 | **144.1** | 136 ms | 10 (4–23) | 29–258 |
| 100 ms | 175.7 | **173.7** | 120 ms | 6 (2–13) | 0 |

The worst case and the best are **1.26×** apart: no depth removes the dropouts.
60 ms also makes the pacer **thrash** — 29–258 resyncs a minute (median ≈ 150,
12 of the 14 measured minutes at or above 117), because its cap
is one block above the two-block prefill, so the deadline is always behind and is
reset instead of met — so it is not a candidate whatever its rate. `mouth_to_ear
p95` is the p95 across the 20 participants of the last minute's `audio path`
line; it is **not** monotonic in the lead, because the run-to-run jitter-buffer
depth dominates a 20 ms device-ring change.

**Real-time scheduling is not available without root:** `rtkit-daemon` is absent,
`chrt -f 90 true` fails with `EPERM`, `ulimit -r` is 0, and the client runs
`SCHED_OTHER`. Reported, not worked around (no sudo).

**6A.d Where the monitor sits.** `pactl info` → `Server String:
unix:/mnt/wslg/PulseServer`, `Default Sink: RDPSink`; `pactl list short sinks` →
`RDPSink module-rdp-sink.c s16le 2ch 44100Hz`; `pactl list sinks` →
`Monitor Source: RDPSink.monitor` (`raw/audio-sink-info-2026-11-22.txt`). The
monitor is a Pulse source over the **sink**, created by `module-rdp-sink`, the
side that forwards to the WSLg/RDP transport. So a gap in the monitor means the
samples **that reached the sink** were already discontinuous. A gap there can be
caused by (a) the process writing to the sink, (b) an ALSA/Pulse plugin
underrun, or (c) the sink module failing to drain; it **cannot** be caused by the
RDP transport or the Windows receiver, both of which are downstream. The sink
control (6A.a) rules out (c) at idle.

**6A.e The per-participant tail.** The clean pair's run 2 carried one seat at 124
underruns (median 14). In the three fresh 15-minute runs that tail **does not
reproduce**: lead 80 → 2–12, lead 60 → 4–23, lead 100 → 2–13 (per-participant
lists in each `raw/audio-mix-2026-11-22T09-*` summary). All three have **0
resyncs on the path**, so the tail is jitter on an individual stream, not the
phase-sensitive mechanism the fix removed. The large `forced_skip_frames` in the
80 ms run is a **start-up** artefact: it is constant from minute 1 to minute 15
(median 4948, max 7367) while `concealed_frames` and `path_underruns` keep
growing — the client skips forward once to reach live when it joins a room that
already has 20 publishers.

**6A.f Calibration against the ear (n = 3).** The three labelled recordings the
operator made (`openroom-ear/ear-2026-11-22T05-50-19` default/clean, `...T06-05-12`
40 ms buzzy, `...T06-11-24` 60 ms buzzy; the raw captures stay outside the repo)
do **not** separate under the detector: **13,797 / 13,955 / 14,267** events an
hour, with click steps 74.3 / 27.8 / 21.8 % FS. The detector fires on ordinary
speech transitions, so it is not a speech-valid meter and the "≤ 2 audible
dropouts/hour" bound is **withdrawn as a speech bound** (reported for continuous
tone mixes only; see `desktop-acceptance.md` §3a). **The confound was real:**
`PULSE_LATENCY_MSEC=40 bash scripts/audio-capture-listen.sh` exported the
variable into the script's own environment, so `parec` — launched bare at line 88
— **inherited it**, even though the script only env-prefixes the client (lines
97–99). The recorder's own buffer was shortened too, and the earlier "`parec`
launched bare ⇒ the recorder was not overrunning" reading is **wrong**;
`audio-capture-listen.sh` now forces `env -u PULSE_LATENCY_MSEC` on the recorder
so a repeat of the 40 ms capture measures the client's buffer alone.

**What separates clean from buzzy (the drill's pacer counters).** The ear-run
client counters were not preserved (`/tmp/openroom-mix-client-*.log` is gone), so the
substituting counters come from the 15-minute drill — the **same pacer code
path**. **`resyncs`/min and `capped`/min** are 0 on the clean runs (device lead 80
and 100 ms, and the shipped default) against **29–258 resyncs/min, 10–127
capped/min at a 60 ms lead**: a margin above **29×**, and each resync is a phase
discontinuity, i.e. a click. Sources:
`raw/audio-mix-2026-11-22T09-19-05.txt` (80 ms, 0 resyncs),
`…T09-34-24.txt` (60 ms, 117–258/min), `…T09-49-44.txt` (100 ms, 0 resyncs).

**6A.g The closure round (2026-11-22): the control falsified, and the fix
validated.**

*The apples-to-apples control falsified its own premise.* Playing the **same**
20-publisher tone mix through RDPSink (`paplay` → monitor → `parec`, no Zoom code)
reads **38.3/h** — but the **same render scanned offline** reads **34.3/h**, and
they are the **same 8 events**, 2.0 s apart to the millisecond (the script's own
`sleep 2` before `paplay`). The sink path adds exactly two artifacts and nothing
else: one **end-of-playback gap** (t = 902 s, the monitor still capturing after
`paplay` returned) and one **start click** (49.7 % FS at t = 2.0 s, the `paplay`
open transient). So the detector reads **≈34/h on this 20-tone mix by itself** —
its `--selftest` negative control used to be a *short* render (0 events) that did
not see the mix's slow deep envelope nulls; it now asserts only the mix's
step/click test and reports the gap count over a 90 s render, so the floor is
measured rather than hidden. Any 20-tone-mix
number carries a **≈34/h false-positive floor**, and the constant-tone control
(≈0/h, 6A.a) still stands: **the sink path is clean.** Source:
`raw/sink-mix-control-2026-11-22.txt`.

*The pacer fix holds on the real device.* With the deadline parked at `now` when
the ring has no whole block of room (`pacing.rs`; virtual-time regression
`a_device_whose_period_is_not_a_block_does_not_thrash_the_pacer`: ≤ 1 resync/min
over 30 virtual minutes at 10/20/22/25/40 ms pull periods, with jitter and ±200
ppm), the 15-minute drill on the real sink shows **0 resyncs and 0 capped in every
minute at both 40 and 60 ms** — matching the clean default — against **29–258
resyncs/min at 60 ms before the fix** (6A.f). Sources:
`raw/audio-mix-2026-11-22T13-54-36.txt` (40 ms: 0 resyncs, 21 xruns/h, 144.0/h
detector), `raw/audio-mix-2026-11-22T14-10-03.txt` (60 ms: 0 resyncs, 8 xruns/h,
101.7/h detector).

**6A.h Decision.**

| Question | Answer | Evidence |
|---|---|---|
| Is the idle sink/host the cause? | **No** | 6A.a: ≈0 gaps/h with no Zoom code vs ≈203/h with it |
| Is the 10 ms timer the cause? | **No** | 6A.b: 0–1 late wake-ups in 390,000 ticks; 0/57 xruns aligned |
| Does the device ring depth fix it? | **No** | 6A.c: 144–182/h at 60/80/100 ms; 60 ms also thrashes |
| Is real-time scheduling the missing piece? | **Unavailable** | no rtkit, `EPERM`, `ulimit -r` 0 |
| Does the detector's rate match the ear? | **No — it over-reports** | n = 3: ≈14 k/h on a recording the ear calls clean |
| Do the pacer counters separate clean from buzzy? | **Yes** | drill 80/100 ms: **0 resyncs/min**; 60 ms: **29–258/min** — the substitute for the lost ear-run client logs |
| Does the mix control attribute the ≈203/h? | **No — it falsifies the control** | 6A.g: offline render **34/h** ≈ through-sink **38/h**, the same 8 events; the sink adds only 2 playback artifacts, so any 20-tone-mix number has a ≈34/h floor |
| Is the pacer thrash fixed at small device buffers? | **Yes** | 6A.g: real sink 40/60 ms: **0 resyncs, 0 capped/min** (was 29–258 at 60 ms); the virtual-time test is ≤ 1/min |

**Decision: STOP the audio work.** The dropouts are 144–182/h at every depth,
absent with no Zoom process, and not explained by the timer; the mix control
(6A.g) shows a **≈34/h** share of that is the detector on the mix signal, so the
residual is recorded, not resolved. The app-side figure stays clean
(mouth_to_ear p95 114–136 ms against the 250 ms budget). Audio dropouts are
recorded as an **OPEN host-or-app item** with the measurements above; the work is
not looped further inside this time-box. The **"≤ 2/h" number is withdrawn as a
speech bound** (the detector is a continuous-tone instrument — §6A.f,
`desktop-acceptance.md` §3a). The **pacer thrash is fixed** (6A.g), and the
**default Pulse buffer is kept until the operator's ear re-test** (the pre-fix
ear: default clean, 40/60 ms heavy buzz — but that test's recorder inherited
`PULSE_LATENCY_MSEC`, so it is re-owed with `audio-capture-listen.sh` fixed;
commands in §"Ear re-test", below).

## Ear re-test (the commands, owed to the operator)

The pacer now shows **0 resyncs at 40 and 60 ms on the real sink** (6A.g), so the
ear result is re-owed with the confound fixed (`parec` no longer inherits
`PULSE_LATENCY_MSEC`). The default stays until this run returns.

```
# 1. On Windows: bring up the server and the web shell, and print the URL.
.\scripts\e2e.ps1 -Serve
# 2. In Chrome: register, join a meeting, allow the microphone, copy the room id.
# 3. In WSL, one line per run, speaking 10 s bursts with 10 s silences:
OPENROOM_ROOM=<room-id> bash scripts/audio-capture-listen.sh                     # default
OPENROOM_ROOM=<room-id> PULSE_LATENCY_MSEC=40 bash scripts/audio-capture-listen.sh
OPENROOM_ROOM=<room-id> PULSE_LATENCY_MSEC=60 bash scripts/audio-capture-listen.sh
```

Listen on the Windows output device while each run plays (the client is the
native `openroom-desktop` receiver on the sink monitor). The verdict — default clean
vs 40/60 ms buzzy — sets whether the default moves.

## Probe contract

The app writes one JSON object when `OPENROOM_BUDGET_PROBE` names a path:

```json
{
  "commit": "fa79b9f", "profile": "release",
  "startup_ms": {"process_to_iced_init": 0, "iced_init_to_first_frame": 0, "total": 0},
  "rss_kb": {"welcome_max": 0},
  "cpu_pct": {"welcome_idle": 0.0},
  "cpu_threads": {"window_s": 30, "other_pct": 0.0, "threads": [{"name": "main", "threads": 1, "pct": 0.0}]},
  "frames": {"count": 0, "p95_ms": 0.0, "over_budget": 0, "window_s": 60},
  "render": {"level": 0, "load": 0.0},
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

`render` is the render governor's decision on a screen with a frame clock:
`level` is the pressure (0 nothing … 4 only a throttled speaker tile) and `load`
the normalized signal that drove it (1.0 is the budget). It is absent on the idle
welcome screen, which has no frames, rather than reported as a zero that would
read as "a quiet renderer". The level is applied per tile through
`RenderAction` — fewer tiles, lower drawn resolution, lower redraw rate (ADR-0029).

`frame_gaps` is the pacing record, written on a `meeting` run from the 60 Hz
present tick: the gaps between successive **new** pictures of the Stage. A
generation that has not advanced is the same picture, so a still share adds no
sample and cannot read as smooth by standing still; a freeze is one long gap.
`p50_ms` is the cadence the viewer actually saw, `p95_ms`/`p99_ms`/`max_ms` the
tail, and `stalls_100_ms` / `stalls_250_ms` count gaps at or past those
thresholds — the numbers an average frame rate hides. It is absent, not zero,
whenever no new screen picture was seen in the window — no meeting, no share, or
a share that produced fewer than two pictures — so a missing pacing record cannot
read as a perfect one.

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

Each `per_slot` entry carries the participant's whole audio path under `audio`
(once its first packet has arrived): `jitter_frames` and `target_frames` are the
held **depths**, `ratio`/`ratio_clamped` the resampler's drift trim, and
`path_underruns` is the participant's own jitter-buffer underrun — reported apart
from the pipeline-level `device_underruns` (the client log's `xruns=` field),
which is the speaker's ring starving; the two name different stages. `arrival_delay_ms` is **not** an absolute network
delay: it is measured **relative to the smallest `arrival − media` delay seen on
that stream**, so it starts near zero and grows only when something upstream
begins queueing; it needs no clock shared with the sender, and neither it nor the
`jitter_*_ms` deviation is the module depth (`jitter_frames`), which is what is
*queued now*.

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
   `OPENROOM_BUDGET_COMMIT` exported in PowerShell never arrived and every raw file
   said `"commit": "unknown"`.
5. **In a meeting run, the publishers join first.** The subscriber's `wanted`
   list is drawn from the room roster, so a client that joined before the
   publishers would offer against an empty room and measure nothing. The meeting
   runner sleeps after starting the publishers and before starting the client.
6. **The renderer is named by the run, not asserted by the harness.** The default
   here is software (Vulkan → lavapipe); the hardware path is
   `WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12`, and the caller names it with
   `OPENROOM_BUDGET_MACHINE`. The name travels in the probe's `machine` field and the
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