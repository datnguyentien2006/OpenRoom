# Raw series

The `*.jsonl` files here are evidence, not results. Each row is one sample from
`s6-load` (`t_s`, `rss_kb`, `cpu_s`, `media_cpu_s`, and the SFU's counters),
appended as the run took it. `clientload-*.json` is the other shape: one JSON
object summarizing one run of the browser audit, because that run samples the
browser rather than appending samples of its own.

| File | What it is |
|---|---|
| `clientload-2026-11-19T22-37-57-141Z.json` | **The client-load result.** 19 real publisher streams into one real Chrome for 612 s: 0.819 cores across the browser's processes, of which our own script is 0.069 s (0.014 %). Analysis: [`../client-load.md`](../client-load.md). |
| `clientload-2026-11-20T16-56-23-338Z.json` | **The fair Chromium baseline (M2.5).** The same audit with Chrome forced onto the software path (`ZR_CHROME_SOFTWARE_GL=1` → `--disable-gpu --disable-accelerated-video-decode`): **0.719 cores** for 608.8 s — not dearer than the hardware 0.819, so the browser's software client costs the same and the Rust client's software miss is a real one. Analysis: [`../desktop-budgets.md`](../desktop-budgets.md#the-fair-chromium-baseline-software-graphics-software-decode). |
| `clientload-2026-11-23T05-21-06-971Z.json`, `clientload-2026-11-23T05-42-06-027Z.json` | **Two re-runs under mirrored networking (the LAN trial), 605 s each, 20 tiles.** They read **1.029** and **0.974** browser cores — main-thread script share 1.4–1.5 %, unchanged — consistently above the two 11-19/11-20 baselines' **0.819** / **0.719**. The movers are the renderer (230–245 s vs 193 s) and the GPU (293–310 s vs 224 s). The two agree, so it is not one-sample noise, but the tree differs from the baselines by more than one variable (installed Chrome moved 157 → 158, and the media path is now mirrored), so the cause is **not attributed**; a mirrored-vs-plain A/B would need the operator to toggle `.wslconfig`. |
| `soak-4h-2026-11-19.jsonl` | **The 4-hour soak. This is the result.** 239 samples at 60 s, 20 participants, SFU on cpu 0 and the generator on 1–15. RSS fills to ≈406 MB by minute 60 and is flat after (+0.1 MB/h over the last two hours, R² 0.01). Analysis: [`../soak-2026-11-19.md`](../soak-2026-11-19.md). Started with `-Force` (28 Node processes were running), which is recorded in its `meta.json` and only weakens the CPU comparison, not the memory series. |
| `soak-4h-aborted-103min.jsonl` | **Aborted. 103 minutes. NOT a result.** The earlier 4-hour attempt was stopped on purpose so the machine could be shut down; 104 samples at 60 s. Kept because it is the series that first showed the trend sitting on the leak-suspect line (+3.2 MB/h, R² 0.75) instead of the +9.3 MB/h the 30-minute run suggested. Do not quote it as a 4-hour soak. |
| `soak-smoke-2min-2026-11-19.jsonl` | **Not a result.** The 2-minute run that exercised `scripts/soak.ps1` and `scripts/soak-analyze.ps1` end to end. |
| `s6-load-rerun-2026-11-21-{20,30,40}.json` | **The capacity re-run after `b7e5614`** (audio forwarded before video, ~2 ms time-bounded receive batch). 180 s each, SFU on cpu 0 and generator on 1–15. Media thread **0.253 / 0.568 / 0.999** cores at 20/30/40, 32,055 / 67,591 / 100,030 pps out, 0 gaps, 0 errors: nothing moved beyond noise (§9 of [`../s6-load.md`](../s6-load.md#9-re-run-after-the-audio-first-loop-change-2026-11-21)). |

A series is only a result when it is at least 2 hours, has no time jump, and has
been through `scripts/soak-analyze.ps1`. The analysis is written next to the
other perf docs as `docs/perf/soak-<date>.md`; this directory only holds the raw
input so the fit can be re-run.

## Desktop budget runs (M1)

`desktop-budget-*.json` is one budget-probe run each: the app measures itself
(startup stamps, `VmRSS`, idle CPU, per-frame CPU at the grid's frame clock) and
the script that ran it compared the numbers against
[`../desktop-budgets.md`](../desktop-budgets.md). The table in that file says
which run is which; this is the index.

| File | What it is |
|---|---|
| `desktop-budget-2026-11-20T09-09-19.json` | welcome, 30 s idle, first launch after a build: 283 ms startup, 129.7 MiB. The RSS miss. |
| `desktop-budget-2026-11-20T09-09-51.json` | welcome, warm: 62 ms startup, 127.4 MiB, 0.10 % idle CPU. |
| `desktop-budget-2026-11-20T09-10-51.json` | grid, 60 s: p95 12.73 ms, 0.66 % over, 537.6 MiB. |
| `desktop-budget-2026-11-20T09-11-51.json` | grid, 60 s: p95 17.94 ms, 26.4 % over — **the miss**. |
| `desktop-budget-2026-11-20T09-12-51.json` | grid, 60 s: p95 13.65 ms, exactly 1.00 % over. |
| `desktop-budget-2026-11-20T09-13-50.json` | grid, 60 s: p95 12.32 ms, 0.17 % over, 460.4 MiB. |
| `desktop-budget-2026-11-20T09-14-50.json` | grid, 60 s: p95 12.56 ms, 0.17 % over. |
| `desktop-budget-2026-11-20T09-15-50.json` | grid, 60 s: p95 14.29 ms, exactly 1.00 % over. |
| `desktop-budget-2026-11-20T09-23-25.json` | grid, 250 s: p95 17.00 ms, 6.4 % over, 372 MiB — the slow mode is not a 60 s artefact, and it is not the highest-RSS run either. |

Every one of those names commit `fa79b9f` and `WGPU_BACKEND=vulkan`: the harness
pins the renderer and passes the commit through as an argument, because this
machine's default pick is flaky and WSL does not cross arbitrary environment
variables. The reasons are in `docs/perf/desktop-budgets.md` §"How a run is made
comparable".

## Desktop budget runs (M2): the renderer pair

Two `desktop-budget-*.json` files are a matched pair: the same 19-publisher
meeting, same commit (`6d409f6`), 120 s, run once on each of this host's two
renderers. They are the evidence for the corrected M2 verdict — the miss is the
*software* renderer's, and the hardware renderer is inside the bar.

| File | Renderer (probe `machine`) | `cpu_pct.meeting` (bar 82 %) |
|---|---|---|
| `desktop-budget-2026-11-20T22-03-03.json` | hardware: `WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12` (`wsl2-d3d12`) | **28.91 %** — ok |
| `desktop-budget-2026-11-20T22-05-21.json` | software: `WGPU_BACKEND=vulkan` (`wsl2-lavapipe`) | **118.11 %** — MISS |

The hardware file has no `llvmpipe` thread at all; the software file spends
83.98 % of a core in 16 of them. Both have `hardware_share` 0.0 — the decode is
software on both, because this host has no VA-API device. Analysis:
[`../desktop-budgets.md`](../desktop-budgets.md#the-same-client-on-the-hardware-renderer-inside-the-bar).

## Desktop budget runs (M2): the forced-`Throttle` run

`desktop-budget-throttle-2026-11-20T22-49-55.json` is a 40-publisher, 60 s
meeting with the governor pinned at level 2 (`ZR_GOVERNOR_PIN=2`; the probe
`machine` reads `wsl2-lavapipe+pin2`), so every visible tile throttles on a host
whose own load would not. It is the evidence that ADR-0028's whole-GOP throttle
does not damage streams: **video 35 981 units / 35 981 frames / 0 errors,
0 keyframe requests, 0 gaps**, where the old unit-alternating scheme produced
1 162–1 222 errors and the same number of keyframe requests. Analysis:
[`../desktop-budgets.md`](../desktop-budgets.md#the-governors-input-is-the-media-thread).

## Desktop budget runs (M2.5): the forced render-pin grid pair

Two `grid` runs are a matched pair on the *synthetic* grid (25 tiles, no live
meeting), same commit, 60 s, software renderer (`WGPU_BACKEND=vulkan`,
`wsl2-lavapipe`), one after the other. They measure the render governor's action
(ADR-0029): the base run leaves the level at the product 0, the pinned run holds
it at 4 so every non-speaker tile is drawn as its held last picture at half rate.

| File | `render.level` | `render.load` | frame p95 | over 16.7 ms | grid RSS max |
|---|---|---|---|---|---|
| `desktop-budget-grid-base-2026-11-21.json` | 0 (product) | 0.98 | 3.25 ms | 0 % | 175 MiB |
| `desktop-budget-grid-pin4-2026-11-21.json` | 4 (`ZR_RENDER_PIN=4`) | 0.72 | **1.02 ms** | 0 % | 153 MiB |

Level 4 cuts the grid's frame cost **3.2×** and sheds 22 MiB. The base run's
`load = 0.98` is one small step under the 1.0 budget — this host's software
rasteriser is close to firing the axis on its own, which is why the synthetic grid
is pinned off in the product. Analysis:
[`../desktop-budgets.md`](../desktop-budgets.md#the-render-axis-and-why-the-grid-keeps-it-off).

## Decode cost per frame (M2.5): `decode-cost-2026-11-20.txt`

`decode-cost-2026-11-20.txt` is the output of
`crates/openroom-client-media/examples/decode_cost.rs` — the client's own decoder
(OpenH264) on the three fixture clips, CPU time from `/proc/self/schedstat`, best
of five passes. It is the per-frame decode number the meeting's whole-process
split is made of, and it prices the high-entropy worst case: **0.207 ms/frame**
at the low layer, **0.761** at the gradient high layer, **0.899** at the
noise high layer (`video-he`, new this round). Analysis:
[`../desktop-budgets.md`](../desktop-budgets.md#content-realism-what-the-fixture-understates).

## The real mouth-to-ear latency runs (M2): `audio-latency-*`

`audio-latency-<label>-<time>.txt` is one run of
`scripts/audio-latency-real.ps1`: Windows Chrome publishing a marker train as its
fake microphone, `zoomd` in WSL as the SFU, the chosen native binary playing
through the real cpal device, the sink monitor captured, and the analyzer's
residual `onset − k·15 s` printed. The `.txt` is the analysis plus the client's own
log lines; the matching `*-probe.json` is that client's budget probe. The drill
measures **drift**, not absolute mouth-to-ear — the residual's constant is the
capture-vs-marker phase offset, which the run cannot know.

| File | What it is |
|---|---|
| `audio-latency-prefix-2026-11-21T03-29-08-561Z.txt` | **The failure, 600 s.** The pre-fix binary: 91 marker onsets where ~40 were sent (each smeared into 2–5 repeats), **−760.4 s** of drift, a 14.97 s step, **FAIL**. This is the M2 listening defect as a number. |
| `audio-latency-fixed-2026-11-21T03-39-55-143Z.txt` | **The fix, 600 s. This is the result.** The shipped binary: 40 onsets, **+0.10 s** of drift, largest step 0.16 s, **PASS**. |
| `audio-latency-prefix130-2026-11-21T03-18-36-401Z.txt` | **Not a result.** A 130 s smoke of the same failure while the harness was being wired; superseded by the 600 s pair. |
| `audio-latency-smoke5-2026-11-21T03-14-44-890Z.txt` | **Not a result.** A 130 s smoke of the shipped binary, run while the drill was being brought up. |
| `audio-latency-rootcause-2026-11-21T04-25-00-762Z.txt` | **The host-leg root cause, 120 s.** A fresh shipped run whose analyzer verdict reads **FAIL as an artefact**: one marker was missed, shifting the `k` index by one 15 s period (the two clusters are internally flat at `+8.9 s` and `−5.9 s`, exactly one period apart). Its value is the client's own lines — `mouth_to_ear_ms` 192–211 ms, `device_ms` 20 ms. The 600 s pair stays the drift result. Analysis: [`../desktop-budgets.md`](../desktop-budgets.md#the-ear-re-test-and-where-the-remaining-delay-is). |
| `audio-latency-lat40-mean-2026-11-21T09-58-19-991Z.txt` | **A post-fix sweep cell, 300 s.** After `b7e5614`: 0 markers missed, drift **+0.060 s**, click **14.4 % FS**, **PASS**. Row in `audio-sweep-after-2026-11-21T16-53-00.txt`. |
| `audio-latency-lat60-mean-2026-11-21T10-03-41-485Z.txt` | **A post-fix sweep cell, 300 s.** Drift **+0.050 s**, click **14.5 % FS**, **PASS**. |
| `audio-latency-latdefault-mean-2026-11-21T10-09-00-427Z.txt` | **A post-fix sweep cell, 300 s.** The shipped default: drift **+0.040 s**, click **14.1 % FS**, **PASS**; it is the budget run in [`../desktop-budgets.md`](../desktop-budgets.md) §"The latency budget of one run". |
| `audio-latency-lan-trial-2026-11-23T05-31-40-008Z.txt` | **A re-run under mirrored networking (the LAN trial), 600 s.** The shipped binary on the mirrored path (page on `localhost`, media advertised at the shared LAN address `172.20.10.3`): 40 onsets, **0 missed**, drift **+0.130 s**, largest step **0.030 s**, click **14.8 % FS**, **PASS**. Its probe (`audio-latency-lan-trial-probe.json`) reads `mouth_to_ear_ms` **190.1**, 0 video/audio decode errors, 0 gaps. The LAN networking change does not regress the audio path. |

Analysis: [`../desktop-budgets.md`](../desktop-budgets.md#the-real-run-this-host)
and [`../m2-closure.md`](../m2-closure.md) §3.

## The click round (2026-11-22): `ear-results-*`, `audio-clickfix-*`, `audio-latency-{clickfix,baseline,fixed40,baseline40}-*`

The operator's crackle round. The six labelled ear captures gave the metric its
calibration ([`../audio-listening-checklist.md`](../audio-listening-checklist.md)
§3d); the fixes in `crates/openroom-client-media` are proven by virtual-time tests —
the seven cross-stage scenarios in `tests/click_scenarios.rs`, the per-mechanism
unit tests in `src/conceal.rs`, `src/jitter.rs` and `src/mixer.rs`, and the
callback's dither and whole-frame chunk arithmetic in `src/callback.rs` — and
these runs put the same speech through the **real** path to check it is not
grossly clicking. The WAVs stay in `zr-ear/` (gitignored).

| File | What it is |
|---|---|
| `ear-results-2026-11-22.md` | **The six labelled ear results** (operator, by ear) and the calibrated metric on them: T1 default 15,133 events (clean), T1 40/60 ms 21,170/20,985; T2 default 10,709 (loudest), 40/60 ms 5,609/3,666. Orderings hold at 1.39× and 1.53×. |
| `audio-clickfix-2026-11-22.md` | **The click-round write-up.** The four live runs below, the counters, and the honest reading: the defect did not reproduce on this host; the metric does not separate the two builds; the literal bound (fixed default ≤ T1 clean default) is met 3.7× but is confounded by the smoother replayed input. |
| `audio-latency-clickfix-*.txt` | Fixed build, shipped default: peak step **6.3 % FS**, click test PASS, 0 resyncs. |
| `audio-latency-clickfix2-*.txt` | Fixed build, shipped default, second run: peak step **6.3 % FS**, PASS — the reproducibility repeat. |
| `audio-latency-baseline-*.txt` | `HEAD` (`3edae3b`, no fixes) built in a worktree, shipped default: peak step 6.2 % FS, PASS. |
| `audio-latency-fixed40-*.txt` | Fixed build, `PULSE_LATENCY_MSEC=40`: peak step 15.6 % FS, PASS. This is where the realtime line first appears: `policy 0 priority 0 (realtime refused with errno 1)`. |
| `audio-latency-baseline40-*.txt` | Baseline build, `PULSE_LATENCY_MSEC=40`: peak step 6.2 % FS, PASS. |

The `verdict: FAIL` line inside each of the five is the **marker-train** verdict;
a speech file carries no marker train, so it is not a crackle verdict. The
crackle numbers are the `click test` line and the write-up's table — the Test-1
defect was a 74.3 % FS step, which none of these reached.

## The sweep rows (M2): `audio-sweep-*`

`audio-sweep-<stamp>.txt` is one full sweep of `scripts/audio-latency-sweep.sh`: the
header, one row per (sink buffer × jitter policy) cell, and the script's pick line.
These rows are the source of [`../desktop-budgets.md`](../desktop-budgets.md) §"The
sweep" and §"The same three rows after the SFU fix"; each cell's own analysis is the
`audio-latency-<label>-<time>.txt` beside it.

| File | What it is |
|---|---|
| `audio-sweep-2026-11-21T12-50-43.txt` | **The 12-run sweep.** 6 sink buffers × 2 jitter policies, 300 s each, pre-fix. **No cell met ≤ 2 underruns/h** (best 615/h, ~300× over). |
| `audio-sweep-after-2026-11-21T16-53-00.txt` | **The post-fix re-run.** The same three rows, after `b7e5614`: mouth-to-ear falls 40–108 ms p50 and all three clear the click test, but the underrun rate does not move. |

## Where the audio jitter is (M2): `audio-jitter-*`

`audio-jitter-<case>-<stamp>.txt` is one run of `scripts/audio-jitter-attribution.sh`:
the SFU's own residence (UDP receive → subscriber send turn, logged once a minute by
`zoomd`) beside the client's arrival numbers, so the SFU's term and the leg it does
not own are read together. Analysis:
[`../desktop-budgets.md`](../desktop-budgets.md#where-the-audio-jitter-is-the-sfu-or-the-leg-the-sfu-does-not-own).

| File | What it is |
|---|---|
| `audio-jitter-synthetic-prefix-2026-11-21.txt` | **The before.** 20 synthetic publishers on an instrumentation-only build: SFU residence **92.8 ms p50**, of which 45.4 ms is before `str0m`. |
| `audio-jitter-synthetic-2026-11-21T16-44-49.txt` | **The after.** The same case once audio is forwarded before video: residence **16.1 ms p50**, client inter-arrival deviation 7.6 ms p50. |
| `audio-jitter-chrome-win-2026-11-21T16-48-55.txt` | **The browser leg.** One Windows-Chrome publisher: SFU residence 24.0 ms p50, the client's arrival queue **146 ms p50** — the large term is the browser-plus-forwarding leg, not the SFU. |

## The audio mix drill (M2): `audio-mix-*`

`audio-mix-<stamp>.txt` is one run of `scripts/audio-mix-drill.sh` (20 synthetic
publishers, 30 minutes, loopback): the client's once-a-minute device counters as a
per-minute table and xrun histogram, then `scripts/audio-dropout-scan.py`'s
audible-dropout rate and click test on the sink-monitor capture taken beside it.
Analysis: [`../desktop-budgets.md`](../desktop-budgets.md#the-mix-drill-device-xruns-and-audible-dropouts).

| File | What it is |
|---|---|
| `audio-mix-2026-11-21T17-43-27.txt` | **MISS.** device xruns 1601/h (a one-minute host stall holds 695 of them), audible dropouts 364/h, click 108.3 % FS. |
| `audio-mix-2026-11-21T18-16-04.txt` | **No capture** (the drill started `parec` before its log dir existed; fixed in `65422d4`). Device xruns 200.7/h, path underruns median 18 per participant — the healthy mode. |
| `audio-mix-2026-11-21T18-47-48.txt` | **MISS, clean capture.** Device xruns 219.3/h but a shallow buffer (held p90 52 ms) starves: audible dropouts 187/h, click 70.9 % FS. The other side of the bistable buffer. |
| `audio-mix-2026-11-21T22-24-47.txt` | **Discarded — contaminated.** A concurrent `python3`+sqlite query on this host produced a 350 ms arrival spike at minutes 7–9: 8/94/8 resyncs, 36 capped, 47/46/54 xruns, 84 k forced skips. Not a clean run; run 1 of the first pair. |
| `audio-mix-2026-11-21T22-55-13.txt` | First pair, run 2 — clean (0 resyncs, 0 forced skips). Analysed before the per-participant fix, so its `path underruns -31` line is the old meaningless aggregate; the device histogram and audible scan are valid. |
| `audio-mix-2026-11-21T23-28-45.txt` | **Clean pair, run 1** (idle host). Per-participant underruns **median 8** (3–30), 0 forced skips, 0 resyncs, 192.4 device xruns/h, 201.6 audible/h. |
| `audio-mix-2026-11-21T23-59-23.txt` | **Clean pair, run 2** (idle host). Per-participant underruns **median 14** (4–124), 0 forced skips, 0 resyncs, 215.2 device xruns/h, 203.7 audible/h. The two medians agree 1.75×; the tails do not (see `desktop-budgets.md`). |

## The dropout controls (2026-11-22): `sink-control-*`, `sched-probe-*`

Three controls for the attribution in
[`../desktop-budgets.md`](../desktop-budgets.md#the-dropout-attribution-not-the-sink-not-the-timer-not-the-depth-2026-11-22):
the sink with no Zoom code in the path, and a zero-dependency 10 ms periodic loop
(`spikes/audio-sched-probe`) on the idle and the loaded host. Its logs record the
tick count and the lateness histogram once a minute; the `beside-*` logs ran
concurrently with the matching ring-depth drill.

| File | What it is |
|---|---|
| `sink-control-2026-11-22T08-21-13-default.txt` | **Sink control, default buffer.** 20 min of a constant 440 Hz tone straight into `RDPSink` via `paplay`, no Zoom code. 2 post-warm-up events = 6.3/h, one of which is the end-of-tone tail at t≈1201 s: **one genuine 94 ms gap** (t=410.9 s). |
| `sink-control-2026-11-22T08-41-50-80.txt` | **Sink control, `PULSE_LATENCY_MSEC=80`.** 1 post-warm-up event = 3.1/h, and it is the end-of-tone tail: **0 genuine mid-run gaps**. |
| `audio-sink-info-2026-11-22.txt` | `pactl info` / `list short sinks` / `list sinks`: server `unix:/mnt/wslg/PulseServer`, default sink `RDPSink` (`module-rdp-sink.c`), monitor source `RDPSink.monitor` — i.e. the monitor is over the **sink**, upstream of the RDP transport. |
| `sched-probe-idle-2026-11-22.log` | **Idle, 20 min:** 120,000 ticks, **0 late > 5 ms**. |
| `sched-probe-beside-lead-80-2026-11-22.log` | Beside the 80 ms drill, 15 min: 90,000 ticks, 0 late. |
| `sched-probe-beside-lead-60-2026-11-22.log` | Beside the 60 ms drill, 15 min: 90,000 ticks, 0 late. |
| `sched-probe-beside-lead-100-2026-11-22.log` | Beside the 100 ms drill, 15 min: 90,000 ticks, **1 late (8 ms)**, and 0 of that run's 57 device xruns fell within ±100 ms of it. |

## The ring-depth runs (2026-11-22): `audio-mix-2026-11-22T09-*`

The same 15-minute mix drill as the `audio-mix-*` rows above, at three device-side
leads (`ZR_AUDIO_LEAD_MS`), each with the scheduling probe beside it. Analysis:
[`../desktop-budgets.md`](../desktop-budgets.md#the-dropout-attribution-not-the-sink-not-the-timer-not-the-depth-2026-11-22).

| File | Lead | Device xruns/h | Audible dropouts/h | Path underruns median (min–max) | Pacer resyncs/min |
|---|---|---|---|---|---|
| `audio-mix-2026-11-22T09-19-05.txt` | 80 ms (default) | 162.9 | **182.2** | 6 (2–12) | 0 |
| `audio-mix-2026-11-22T09-34-24.txt` | 60 ms | 94.3 | **144.1** | 10 (4–23) | 29–258 |
| `audio-mix-2026-11-22T09-49-44.txt` | 100 ms | 175.7 | **173.7** | 6 (2–13) | 0 |

60 ms is not a candidate despite the lower rate: its cap is one block above the
two-block prefill, so the pacer resets its deadline instead of meeting it
(29–258 resyncs a minute).

## Server robustness (2026-11-22): `churn-30min-*`, `rss-{1,2}room-*`

The §4.2 churn and rooms runs of
[`../s6-load.md`](../s6-load.md#42-membership-churn-and-two-rooms-in-one-process-2026-11-22),
both sides pinned (`--sfu-cpu 0 --gen-cpus 1-15`). `.json` is the summary, `.jsonl`
the once-a-10-s sampler series (`t_s`, `rss_kb`, `cpu_s`, `media_cpu_s`, the SFU's
counters); `.load` is the host's `/proc/loadavg` at the start.

| File | What it is |
|---|---|
| `churn-30min-2026-11-22T09-51-11.json` (+`.jsonl`, `.load`) | **30 min at 20 seats, churn every 20 s:** 60 relabels + 29 publisher reconnects, **1326 sessions created and 1326 closed**, stale routes 0 in all 179 samples, RSS plateau 520 MB (last-half −38.0 MB/h, R² 0.55), 0.524 media-thread cores, 387.6 Mbps. No leak; the leg-level delivery ratios are undefined under churn (§4.2). |
| `rss-1room-2026-11-22T10-21-14.json` (+`.jsonl`) | **10 min, 20 peers, 1 room** (380 receiver-streams): 0.245 media-thread cores, 162.5 Mbps, RSS 213 MB at minute 10. |
| `rss-2room-2026-11-22T10-31-18.json` (+`.jsonl`) | **10 min, 20 peers × 2 rooms** (40 peers, 760 receiver-streams): 0.409 media-thread cores, 284.5 Mbps, RSS 397 MB at minute 10. |

## Opus conformance (2026-11-23): `opus-conformance-2026-11-23.txt`

`scripts/opus-conformance.sh` is the one check the record mode cannot make. The
record mode's "offline reference" *is* the client's decoder, so comparing a stage
tap against it can never expose a decoder defect — both sides would be wrong
together. The published RFC 8251 vectors ship the official reference decodes, and
the script compares against them with the Opus sources' own `src/opus_compare.c`,
decoding each vector both mono and stereo exactly as `tests/run_vectors.sh` does.
Not a gate step: it needs the network and ~75 MB, and installs nothing (the
download is a temp dir, checked against Xiph's `SHA256SUMS.txt`).

| File | What it is |
|---|---|
| `opus-conformance-2026-11-23.txt` | **The decoder conformance. PASS — 12/12 vectors, mono and stereo (24/24 passes).** Archive sha256 matches Xiph's published sum; **0 packets rejected** in every vector; `opus_compare` quality 96.2–100.0. It is the evidence behind [ADR-0025](../../adr/0025-opus-in-rust-not-libopus.md)'s "Opus in Rust": the decoder is proven against the format's own reference, not merely self-consistent. |

## M3 send-path encode cost (2026-11-23): `m3-encode-cost-2026-11-23.txt`

The output of a throwaway crate (`~`, read-only against the repo) that encodes
both simulcast layers with **OpenH264 built from source** — the encoder
[ADR-0030](../../adr/0030-m3-codecs-and-send-path-budget.md) selects — at 30 fps,
CPU time from `/proc/self/schedstat`. It arms the directive's stop rule (encode
alone must stay under **0.5 core**) with a measured number before any send-path
code is written.

| File | What it is |
|---|---|
| `m3-encode-cost-2026-11-23.txt` | q (320×180) + h (640×360) at 30 fps: **0.020 core** on a moving camera-like source, **0.034 core** on independent full-frame noise (the worst case). Both are ~1/15th of the 0.5-core stop line, so the stop rule does not fire. Build cost: nothing installed. Analysis: [ADR-0030](../../adr/0030-m3-codecs-and-send-path-budget.md). |

## M3 v4l2 ABI (2026-11-23): `m3-v4l2-abi-2026-11-23.txt`

The Linux camera adapter speaks the V4L2 kernel UAPI through `libc` rather than
through a binding crate, because `nokhwa`/`v4l` reach `v4l2-sys-mit`, whose
`build.rs` runs `bindgen` and needs `libclang-dev` — a package this host has no
sudo to install (`docs/desktop-rust-inventory.md`, M3 pre-flight). Hand-written
FFI's failure mode is a struct layout the kernel disagrees with and nobody
notices, so the layouts are **measured**, not transcribed: this is the output of
a C prober compiled against the machine's own `<linux/videodev2.h>`, and
`crates/openroom-client-media/src/camera_v4l.rs` asserts every size, every offset it
reads and every ioctl request number it derives, at compile time — a drift is a
build error.

Since W2-L7 (2026-12-08) the Linux camera path has a second adapter beside this
kernel-node one: the `dlopen`-bound PipeWire 0.3 client
(`crates/openroom-client-media/src/camera_pipewire.rs`), which the orchestrator
`crates/openroom-client-media/src/camera_backend.rs` prefers when the client library
and the daemon socket are present and falls back from to this V4L2 adapter
otherwise. It resolves `libpipewire-0.3.so.0` at run time, so it needs no `-dev`
package and adds no crate either.

| File | What it is |
|---|---|
| `m3-v4l2-abi-2026-11-23.txt` | WSL2 kernel 6.18.58.1, gcc 13, `videodev2.h` 100866 bytes. `v4l2_capability` 104, `v4l2_pix_format` 48, `v4l2_format` 208, `v4l2_requestbuffers` 20, `v4l2_buffer` 88 (align 8), `timeval` 16; `VIDIOC_QUERYCAP` `0x80685600` … `VIDIOC_STREAMOFF` `0x40045613`, with the `_IOC` encoding decomposed field by field so a computed request can be checked, not just matched as a hex literal. |
| `w2-l9-linux-audio-2026-12-09.txt` | The W2-L9 Linux audio-parity pass: a native PipeWire system-audio loopback (`loopback_pipewire.rs`) that feeds the existing mono-48-kHz share-audio mixer, its SPA pod builder/parser and PCM decoder (the ungated `spa_audio.rs`), and an ALSA device filter (`audio_linux.rs`), behind the off-by-default `audio-pipewire` feature. Measured on WSL Ubuntu-24.04: unsafe inventory **348 in 23 files**; the audio gate green (`fmt`, `clippy --workspace -D warnings`, `clippy -p zoom-client-media --features audio-pipewire -D warnings`, `cargo test -p zoom-client-media --features audio-pipewire`, `clippy -p zoom-client-media -p zoom-desktop --features audio-device,audio-pipewire -D warnings`, and the same set on native Windows MSVC: `cargo test -p zoom-client-media --lib` 365 passed / 0 failed, 373 passed / 0 failed with `audio-device,camera-mf,screen-wgc`). The PipeWire capture path is **UNVERIFIED** - this venue has no PipeWire daemon and no audio device. |
| `w2-l8-linux-screen-2026-12-08.txt` | The W2-L8 Linux screen pass: the XDG Desktop Portal `ScreenCast` client over a hand-rolled D-Bus socket (`screen_dbus.rs`, `screen_portal.rs`) and a `dlopen`-bound PipeWire screen leaf (`screen_pipewire.rs`) with a pure chooser (`screen_backend.rs`), behind the off-by-default `screen-portal` feature. Measured on WSL Ubuntu-24.04: unsafe inventory **294 in 22 files**; the screen-feature gate green (`fmt`, `clippy --workspace -D warnings`, `clippy -p zoom-client-media --features screen-portal -D warnings`, `cargo test -p zoom-client-media --features screen-portal` 383 passed / 0 failed, `cargo test -p zoom-desktop --features screen-portal` 338 passed, `cargo deny`, `cargo audit`). The portal handshake and the PipeWire stream are **UNVERIFIED** - this venue has no portal, no compositor and no daemon. |
| `w2-l7-linux-camera-2026-12-08.txt` | The W2-L7 Linux camera pass: the `dlopen` PipeWire client and the PipeWire-preferred orchestrator (`camera_pipewire.rs`, `camera_backend.rs`) beside the V4L2 adapter, and the V4L2 hardening (metadata-node exclusion, mode scoring, EINTR retry, NV12). Measured on WSL Ubuntu-24.04: unsafe inventory **212 in 18 files**; the camera-feature gate green (`fmt`, `clippy -D warnings`, `cargo test` 364 passed / 0 failed, `cargo deny`, `cargo audit`). The PipeWire capture path is **UNVERIFIED** — this venue has no camera and no daemon. |

## Native Linux packaging (W2-L10): `wave2-l10-linux-packaging-2026-12-09.txt`

`scripts/package-linux.sh` builds the Linux distribution artifacts (`.deb`,
portable `.tar.gz`, `AppDir`, an optional AppImage, and `SHA256SUMS`) for a
full-feature Linux `zoom-desktop`, and `scripts/verify-linux-package.sh`
extracts and checks them. The `.deb`'s `Depends` is derived from the binary's
own `readelf -d` DT_NEEDED - so PipeWire and the portal stay in `Recommends`
because they are `dlopen`ed (D-Bus is likewise `dlopen`ed and appears in
neither field) - and the verifier asserts no hard
`DT_NEEDED` on `libpipewire`/`libdbus`, that every hard-linked soname is
covered by `Depends`, the exact commit and all five Linux feature tags from the
extracted `--version`. `SOURCE_DATE_EPOCH` is pinned to the commit time, so
two runs over one binary are byte-identical. Built and verified in WSL2
(Ubuntu-24.04); installing via `apt install` on a native desktop is UNVERIFIED.

| File | What it is |
|---|---|
| `wave2-l10-linux-packaging-2026-12-09.txt` | **The W2-L10 Linux packaging pass.** `zoom-desktop --release` with `audio-device,audio-pipewire,camera-v4l,camera-pipewire,screen-portal` packs into `zoom-desktop_0.1.0_amd64.deb` (7.6 MB), `zoom-desktop-0.1.0-linux-x86_64.tar.gz` (9.7 MB) and a `zoom-desktop.AppDir`; `Depends: libc6, libssl3, libasound2, libstdc++6, libgcc-s1`, `Recommends: libpipewire-0.3-0, xdg-desktop-portal`; the packaged `--version` stamps the clean HEAD and all five feature tags, and `readelf -d` shows no hard `libpipewire`/`libdbus`. Four deterministic negative proofs (a one-byte .deb corruption, a stripped `Exec=`, a synthetic `libpipewire` DT_NEEDED, a `.deb` whose `Depends` omits a hard-linked library) each fail the verifier, and two packaging runs over one binary are byte-identical. The live `apt install`/launcher integration is **UNVERIFIED** - this venue has no native desktop. |

## GPU frame shapes, a frame-buffer pool, MSAA off and redraw pacing (W2-L11): `wave2-l11-gpu-frame-2026-12-09.txt`

The renderer accepts a picture as planar I420, semi-planar NV12, or an
already-packed RGBA/BGRA frame, uploading each as its own plane layout
(`R8Unorm` luma + `Rg8Unorm` interleaved chroma for NV12; one `Rgba8Unorm`
texture for packed) so a producer that already holds one of those shapes skips a
CPU conversion. The Rec.601/709, limited/full colour matrix is a per-frame
uniform fed from the media crate's `ColorMatrix`, and a slot is rebuilt when a
picture's size or format changes. A bounded frame-buffer pool
(`crates/openroom-client-media/src/pool.rs`, 8 free buffers per plane size,
`ZR_FRAME_POOL_CAP` overrides) recycles plane `Vec`s across the camera, decoder,
screen and scale paths. MSAA is off by default (`ZR_MSAA=4` opts in; FIX-L7's
default-on was reversed by FIX-L8 on live A/B/C proof), and the per-vsync `frames()`
subscription is demand-driven for a still windowed Stage, continuous while a
live meeting has publishers/presenter (FIX-L6 supersedes the fullscreen half:
in a live meeting fullscreen keeps the per-vsync pump).

| File | What it is |
|---|---|
| `wave2-l11-gpu-frame-2026-12-09.txt` | **The W2-L11 GPU frame pass.** Native Windows MSVC 1.100.0: `cargo check --workspace --all-targets --target x86_64-pc-windows-msvc` rc=0, `fmt --check` rc=0, `clippy -p zoom-client-media -p zoom-desktop --all-targets -D warnings` rc=0 (and the feature-gated `--features screen-wgc`/`camera-mf` clippy rc=0), `cargo test -p zoom-client-media --lib` **381 passed / 0 failed**, `cargo test -p zoom-desktop -- --test-threads=1` **350 passed / 0 failed**. The default-thread desktop run ends 347/3 on the recorded Windows-only parallel flake (ledger F2 + two screen wall-clock deadlines), which pass alone and pass as a whole suite single-threaded and are not in a file this pass touches. The NV12 and packed shader branches are **UNVERIFIED live** - no producer emits those shapes to the tile yet - so they are proven by tests; the MSAA default (off; FIX-L7's on reversed by FIX-L8) and redraw pacing are manual rows 32-33 of `docs/desktop-manual-checklist.md`. |

## Smooth playback restored after W2-L11 (FIX-L6): `fix-l6-smooth-playback-2026-12-09.txt`

The W2-L11 demand-driven redraw marked a new picture presented on the grid tick,
before iced re-evaluated the subscription, so the per-vsync `frames()` pump was
starved and only mouse-move/drag/resize woke it; removing the fullscreen term also
dropped the pump that re-presents until a DX12 fullscreen present composes. FIX-L6
seeds the baseline on the first tick only, advances it on `Presented`, and restores
the fullscreen pump gated on a live meeting. The pool audit ruled out pacing change
in the media crate and instead fixed a per-hit plane zero-fill, miss allocation
under the pool lock, stranded truncated buffers, and a pooled-Clone panic.

| File | What it is |
|---|---|
| `fix-l6-smooth-playback-2026-12-09.txt` | **The FIX-L6 smooth-playback pass.** Native Windows MSVC 1.100.0: `fmt --check` rc=0, `clippy -p zoom-client-media -p zoom-desktop --all-targets -D warnings` rc=0, `cargo test -p zoom-client-media --lib` **385 passed / 0 failed**, `cargo test -p zoom-desktop -- --test-threads=1` **353 passed / 0 failed** (default threads also 353/0 this run). Negative proofs executed: reverting the Tick/fullscreen fixes fails the new desktop tests (tick-advance, deleted seed, removed fullscreen term); reverting the pool/clone fixes fails the truncated-release test and panics the pooled-clone test. Live smoothness (fullscreen, mouse-move/drag, YouTube share, Chrome camera fps/PLI) is **UNVERIFIED** here — manual row 32 on the rebuilt binary. |

## Display smoothness after FIX-L6 (FIX-L7): `fix-l7-display-smooth-2026-12-09.txt`

Windowed playback still dropped frames because `Presented` disarmed the
`frames()` pump after one frame (every new frame waited for the next Tick and
paid a duplicate present), and Fullscreen still froze because W2-L11's
MSAA-off default changed the DX12 surface composition path — the only
surface-affecting delta since smooth-at-98b. FIX-L7 keeps the pump armed
continuously while a live meeting has publishers/presenter (quiet when idle,
alone, synthetic or in the lobby) and restored MSAAx4 on by default at that
time (reversed by FIX-L8 on live proof). zoom-desktop display loop only; the
media crate is untouched (FIX-L8).

| File | What it is |
|---|---|
| `fix-l7-display-smooth-2026-12-09.txt` | **The FIX-L7 display-smoothness pass.** Native Windows MSVC 1.100.0: `fmt --check` rc=0, `clippy -p zoom-client-media -p zoom-desktop --all-targets -D warnings` rc=0, `cargo test -p zoom-desktop -- --test-threads=1` **356 passed / 0 failed**. Negative proofs executed: removing the continuity term fails the presenting/thirty-frame tests; restoring off-by-default MSAA fails `msaa_is_on_unless_explicitly_disabled`. Live windowed drops and fullscreen composition are **UNVERIFIED** here — manual rows 32-33 on the rebuilt binary. |

## Screen-share send smoothness + MSAA None default (FIX-L8): `fix-l8-screen-send-2026-12-10.txt`

The screen encoder ran RC_BITRATE_MODE with frame skipping off, so OpenH264
ignored its bitrate target entirely (82478 kbps measured at 720p against a
1750 kbps tier) and a YouTube window flooded the shared socket, PLI-storming
every viewer. FIX-L8 turns skip on for the screen profile (bounded-bytes test
replaces the old never-drops pin), caps the send box at 720p30 with tier
bitrates, recreates the encoder on fitted-size changes, debounces screen PLIs
(300 ms), drains WGC to the latest frame, coalesces pool recreates with a
3-strike failure cap, makes the BGRA fit one-pass, and adds a 10 s
`screen send` telemetry line. MSAA defaults to None again on live A/B/C proof
(display paths from FIX-L7 are permanently locked and untouched).

| File | What it is |
|---|---|
| `fix-l8-screen-send-2026-12-10.txt` | **The FIX-L8 screen-send pass.** Native Windows MSVC 1.100.0: `fmt --check` rc=0, `clippy -p zoom-client-media -p zoom-desktop --all-targets -D warnings` rc=0, `cargo test -p zoom-client-media --lib` **387 passed / 0 failed**, `cargo test -p zoom-desktop -- --test-threads=1` **359 passed / 0 failed**. Negative proofs: skip-off spent 82478 kbps at 720p; recreate-off failed decoded segment size (1280x720 vs 960x720); default-on MSAA failed its test. Live send smoothness is **UNVERIFIED** here — manual rows 21-27/32-33 on the rebuilt binary. |

## Hardware H.264 encode/decode (W2-L12): `wave2-l12-hw-codec-2026-12-10.txt`

CPU OpenH264 screen encode cost 54-89 ms/frame at 720p30 full-motion. W2-L12 adds
an Auto orchestrator (`ZR_HW_VIDEO` policy) over a Windows Media Foundation
hardware encoder (NVENC/QSV/AMF via MFTEnumEx, async-unlock + callback-event pump,
isolated D3D11 device manager, SPS/PPS-on-IDR Annex-B normalization, zero
B-frames, low-latency CBR) with transparent OpenH264 fallback, an opt-in MF
decoder (the sync decoder MFT blocks in ProcessOutput on this host, proven by a
bounded-timeout live test, so decode stays OpenH264 by default), and a Linux
VA-API dlopen probe with zero hard DT_NEEDED (encode stays OpenH264 there this
turn). Display paths are permanently locked and untouched.

| File | What it is |
|---|---|
| `wave2-l12-hw-codec-2026-12-10.txt` | **The W2-L12 hardware codec pass.** Live on this host (RTX 4050 + Intel UHD): Intel QSV encoder activated, mf_hw encode_ms_avg=41.0 ms (incl. pump waits, debug profile) vs openh264 431.5 ms over the same 720p30 frames, OpenH264 cross-decode PASS within <=2-per-segment slack (dims asserted), MF decode blocked-timeout (opt-in only). Native Windows MSVC 1.100.0: `fmt --check` rc=0, full-feature clippy rc=0, `cargo test -p zoom-client-media --lib` **400 passed / 0 failed**, `cargo test -p zoom-desktop -- --test-threads=1` **359 passed / 0 failed**. Live share smoothness is **UNVERIFIED** here — manual rows 21-27 on the rebuilt binary (watch `backend=`). |

## FIX-L12 remote-share receive (T1) & WGC resize framing (T3): `fix-l12-2026-12-11.txt`

Live manual testing on W2-L12 (`d355fde`) found zoom-desktop rendering zero
frames for a Chrome WebRTC screen share (T1) and a WGC window share pinned at
676x720 after shrink/minimize/restore/expand (T3), while mf-hw encode itself
was clean (3.49-5.37 ms, dropped=0). T1: no default-path diff line silences
frames (receive diff is the AutoH264Decoder swap; unset `ZR_HW_DECODE` is plain
OpenH264) — the silencer is the new MF decode path when selected: unbounded
blocking/`Ok(None)`-forever with no log, plus a policy-Skip/SFU-gate branch with
only a one-shot keyframe ask. T3: a latent target latch in `screen_wgc.rs` —
readback fits to the stored target and `dimensions()` hides native size, so
after a pool recreate at a larger size frames keep arriving at the stale
target and the encoder never recreates. Fixes: bounded MF-decode watchdog
worker with logged OpenH264 fallback, decoder drain/stream-change retry,
policy-refused resync, presenter no-picture re-ask + warn, one-line target
clear at pool settle, and a target re-assert in the desktop loop. The MF
encoder and all 19 locked paths are untouched.

| File | What it is |
|---|---|
| `fix-l12-2026-12-11.txt` | **The FIX-L12 regression pass.** Native Windows MSVC 1.100.0 pre-commit: `fmt --check` rc=0, full-feature clippy rc=0, T1 watchdog test PASS (negative: 5 s wait -> "decode blocked for 5.0116551s" FAIL), T3 minimize-gap regression PASS (negative: clear-off -> runs stuck at shrink size FAIL), `hw_codec::`+`pipeline::` subsets rc=0, `screen::tests::` 25/25. Test totals by --list: media --lib **401**, desktop **360** (full-feature 410/361). Gate + full suites run post-commit on the stamped HEAD (`gate-latest.txt`). Live T1/T3 re-test is **UNVERIFIED** — checklist rows 34-35 on the rebuilt binary. |

## W2-L13 gallery pagination + Priority::Hidden decode demotion: `wave2-l13-gallery-pagination-2026-12-11.txt`

Large rooms decoded every tile because `Priority::Hidden` only skipped
under governor pressure (pressure 0 = Full) and the UI never hid anyone:
every tile stayed visible. W2-L13 paginates the desktop gallery (default
9/page, `ZR_GALLERY_PAGE_SIZE` clamped 4..=25, Prev/Next + Page X/Y only
when >1 page, PageUp/PageDown, auto-clamp on shrink), syncs the visible set
to the pipeline write-only-on-change, makes `Hidden` skip decode at every
pressure without PLI-storming (counted as `hidden_decode_skipped`, exempt
from frozen accounting), and arms a throttled PLI on `Hidden -> Visible`.
Audio is never demoted; the Stage slot stays `Focused`. Rooms of <=9 tiles
render byte-identically (no pager chrome) and FIX-L7 frame demand is
untouched. Measured 25-slot decode benchmark: 58.4 ms → 19.4 ms paginated
(MSVC, -66.8%), 59.7 → 17.1 ms on WSL (-71.4%).

| File | What it is |
|---|---|
| `wave2-l13-gallery-pagination-2026-12-11.txt` | **The W2-L13 pagination pass.** Pre-commit MSVC: `fmt --check` rc=0, full-feature clippy rc=0; policy/transition/benchmark tests PASS (bench above); loopback receive test PASS (hidden skips, zero PLI growth while hidden, unhide resumes); desktop gallery/sync/key tests PASS; `screen::tests::` 25/25. Negatives: hidden-branch off -> PLI-storm assert FAIL; transition Arm off -> FAIL; clamp off -> FAIL. Totals by --list: media --lib **405** default / 414 full-feature (+1 receive integration), desktop **369** / 370. Unsafe recount unchanged 462/25. Gate + full suites post-commit on stamped HEAD. Live 25-peer check **UNVERIFIED** — checklist row 36. |

## W2-L14 hard KPI gates (Group C closure): `wave2-l14-kpi-gates-2026-12-11.txt`

Group C budgets become enforceable: `docs/perf/kpi-thresholds.json` is the
single source of truth (18 rules + 5 operator-only rows never faked),
Rust probes in `crates/openroom-client-media/tests/kpi_gate.rs` and
`crates/openroom-desktop/src/kpi_tests.rs` emit `KPI_METRIC` lines, and
`scripts/kpi_gate.py` (stdlib only, wired as the `kpi` step in gate.sh/
gate.ps1 after test-accounts) exits non-zero on any missing/invalid/
breaching KPI. Structural/ratio rules are strict in both profiles;
wall-time rules are profile-split so debug never false-fails. Zero
production runtime code changed (29 locked paths untouched).

| File | What it is |
|---|---|
| `wave2-l14-kpi-gates-2026-12-11.txt` | **The W2-L14 KPI-gate pass.** Pre-commit: WSL runner PASS (13 rules, 27.0 s, wall -62.8% that run); MSVC debug probes PASS (pagination 64.0% decoded / 67.8% wall, bitrate ratio 2.265, pool 100%/0 allocs, nv12 2.74 ms debug, MF debug avg 14.86 ms buffered 0); 3 negative proofs rc=1 (pagination breach, 1.0 MB binary ceiling, bitrate 47.0 + missing metric) -> restored rc=0. Totals by --list: media --lib **405**/414, desktop **372**/373 (+6 media integration tests, +3 desktop kpi_tests). Post-commit gate (14 steps) + windows-msvc release KPI run on stamped HEAD. Operator-only rows stay UNVERIFIED (checklist row 37). |

## W2-L15 in-app settings UI + persistent config + live hot-swap: `wave2-l15-settings-ui-2026-12-12.txt`

Environment-variable-only tuning becomes a Settings panel reachable from
both Lobby and Meeting: camera/mic/speaker selectors with refresh, live
mic meter (existing atomic tap), Test Speaker tone, RNNoise + AEC3
toggles, and an Auto/GPU/CPU hardware-video selector with env-override
badging. Preferences persist atomically to the per-user config dir
(`ZR_SETTINGS_PATH` override for tests) with env > file > default
precedence resolved once at startup. Hot-swap is crash-free by design:
DSP toggles are desktop wrappers checked per audio frame (AEC rebuilt
fresh on re-enable, suppressor reset), device switches reuse the existing
lobby/meeting seams, and a screen-encode policy flip recreates the
encoder at the current size with a forced IDR. Camera simulcast stays
OpenH264 (W2-L12 decision, labelled in UI); decode stays env-only at
pipeline build — the settings choice reaches only the screen encoder this
turn (no camera/decode hot-swap claimed). Esc closes Settings before
fullscreen (FIX-L7 lines untouched).

| File | What it is |
|---|---|
| `wave2-l15-settings-ui-2026-12-12.txt` | **The W2-L15 settings pass.** Pre-commit MSVC: `fmt --check` rc=0, full-feature clippy rc=0; settings persistence/precedence, DSP wrapper, policy-flip IDR, Esc/guard tests PASS; negatives FAIL→PASS restored (env precedence off, Esc arm off, swap block off). Totals by --list: media --lib **405**/414, desktop **391**/392. Unsafe recount unchanged 462/25. HW codec carries only the audit-proven explicit-policy accessor; 25 locked paths untouched. Gate + windows KPI run post-commit on stamped HEAD. Live operator rows **UNVERIFIED** — checklist row 38. |

## W2-L16 network resilience: ICE restart / auto-reconnect & quality indicator: `wave2-l16-reconnect-quality-2026-12-12.txt`

Every mid-meeting failure used to be terminal (pipeline/publisher/seat
death broke the loop straight to Failed/Lobby). W2-L16 adds a pure
reconnect state machine (Tier-1 fresh-offer subscriber rebuild on ICE
disconnect debounce, Tier-2 full seat+subscriber+publisher rebuild (camera video feed does
not resume on Tier 2 — rebuilt publisher carries none; Tier 1 unaffected)
under 1s->15s exponential backoff with ±20% jitter and a ~75s budget, sticky
cancel on Leave, terminal Failed stays on the meeting screen with
Retry/Leave), a hysteresis network-quality estimator sampled at ~1 Hz
from existing pipeline counters, and a header quality chip. The single
server change is a 2-line `drop_role` eviction in zoom-http's offer
handler so rejoins leave no ghost peers; zoomd/zoom-media untouched.
In-place str0m ICE restart and RTT/loss stats are deferred (locked
Pipeline passthrough) and documented as such. FIX-L7 untouched.

| File | What it is |
|---|---|
| `wave2-l16-reconnect-quality-2026-12-12.txt` | **The W2-L16 resilience pass.** Pre-commit MSVC+WSL: SM/estimator unit suites PASS (backoff cap/jitter bounds, hysteresis, cancel stickiness, budget exhaustion), loopback drop-and-rejoin PASS on both OSes (media resumes, subscribers==1 no ghosts), app chip/retry tests PASS, screen::tests:: 26/26. Negatives executed: cap-off/streak-1/cancel-off toggles FAIL→restored. clippy/fmt rc=0. Totals by --list: media --lib **405**/414 (+1 receive integration), desktop **411**/412. Unsafe recount unchanged 462/25. Gate + windows KPI run post-commit on stamped HEAD. Live network rows **UNVERIFIED** — checklist row 39. |

## W2-FnF-1 Escape never leaves a (fullscreen) meeting; 3-tier Esc cascade: `wave2-fnf1-esc-3tier-2026-12-12.txt`

Esc in a meeting used to be destructive: the sole Esc path
(`app.rs:1464->1098->2285->2310->on_escape`) called `leave_meeting()`
unconditionally in the windowed Meeting arm, and `share_picker_open` was
missing from the ladder entirely. W2-FnF-1 adds a pure `escape_action`
helper (enum `EscapeAction` `app.rs:2441`, fn `app.rs:2452`;
`on_escape` `app.rs:2496` executes it) with precedence
settings > devices > share_picker > remove_pending > panel >
Meeting(fullscreen ? ExitFullscreen : NoOp) / Prejoin|Share -> GoBack /
Welcome -> NoOp. The Meeting `leave_meeting()` fallback is deleted
(`leave_meeting` unchanged; dock Leave still uses it) — Esc never leaves
a meeting. `crates/openroom-desktop/src/app.rs` only. FIX-L7 untouched.

| File | What it is |
|---|---|
| `wave2-fnf1-esc-3tier-2026-12-12.txt` | **The W2-FnF-1 Esc pass.** Pre-commit MSVC+WSL: escap filter 12/12 PASS on both OSes; renamed/inverted legacy test now asserts windowed Esc is a no-op; 6 new tests (settings/share-picker/remove-disarm/cascade/lobby-precedence). Negative proof executed (Tier-3 executor reverted -> `left: Welcome / right: Meeting`, NEG_RC=101) and restored PASS. fmt/clippy rc=0. Totals by --list: desktop **418** default / **419** full-feature (WSL default 415, platform-gated); full-feature suite 419/419 rc=0 pre-commit. Unsafe recount unchanged 462/25. Live Windows 11 double-Esc rows **UNVERIFIED** — checklist row 40. |

## W2-FnF-2 AEC3/RNNoise hot-swap telemetry, device-switch logs, Test Speaker liveness and env badges: `wave2-fnf2-audio-hotswap-2026-12-12.txt`

Audit verdict (b): the per-frame atomic bypass already worked — the DSP was really off — but `ToggleCanceller::name` (`media.rs:1088`) and `ToggleSuppressor::name` (`media.rs:1168`) returned frozen labels, so the periodic `audio send` log printed `canceller=aec3 ns=rnnoise` regardless of the toggle: telemetry lying, DSP bypassed. W2-FnF-2 makes both `name()`s return `off` when disabled, adds one INFO `audio dsp toggled aec3=<bool> rnnoise=<bool>` per live flip (`app.rs:1862` / `app.rs:1891`), INFO `speaker test started`/`finished` in `play_test_tone` (`media.rs:5191` / `media.rs:5215`) with the in-meeting failure now WARN `speaker test failed` (`app.rs:1171`), INFO `audio mic switched` / `audio speaker switched` on accepted switches (`media.rs:425` / `media.rs:3821`), and `ZR_AEC`/`ZR_NS` env badges in Settings for non-blank env (`screens/settings.rs:128-141`, helpers `media.rs:1014` / `media.rs:1022`). No genuine DSP defect was proven: the AEC3 far-end is the meeting mix only (`media.rs:4163` / `media.rs:4171`), so Chrome on open speakers is an external unfed loop, expected to echo. Device switch was already live in-meeting at `cb681fd`; FnF-2 adds logs only there. `crates/openroom-desktop/src/media.rs`, `app.rs`, `screens/settings.rs`, `i18n.rs` only; the media crate is untouched.

| File | What it is |
|---|---|
| `wave2-fnf2-audio-hotswap-2026-12-12.txt` | **The W2-FnF-2 audio hot-swap pass.** Pre-commit MSVC targeted 6/6 (2 extended toggle tests, independence, `set_ns`/`set_aec`, existing `set_aec`, meeting speaker routing); regressions escap 12 + guards 2 + catalog 2 = 16/16 MSVC; WSL targeted 17/17; desktop full run 422/422 rc=0 pre-commit (MSVC `--list` 421 default / 422 full-feature, WSL default 418). Negative proof executed (reverting only the two `name()` guards -> 3 FAILs, `left:"fake" right:"off"`, NEG_RC=101) and restored PASS. fmt/clippy rc=0; unsafe recount unchanged 462/25. Live in-meeting hot-swap/Test Speaker/echo rows **UNVERIFIED** — checklist row 41. |

## W2-FnF-3 Tier-2 camera publisher reattach: retained receiver slot and PLI re-offer: `wave2-fnf3-tier2-camera-2026-12-12.txt`

Premise correction: there is no supervisor-to-publisher channel. The camera supervisor is pull/latest-slot (worker fn `crates/openroom-client-media/src/camera_supervisor.rs:498`); the VideoSend encoder (`crates/openroom-desktop/src/video.rs:283`) pulls, encodes and try_sends into ONE sync_channel cap 8 created at `media.rs:3524` (`VIDEO_QUEUE_CAP` at `crates/openroom-desktop/src/video.rs:52`). The receiver was moved into the first publisher and destroyed on publisher death (`media.rs:4043` drops the publisher before the Tier-2 block), disconnecting the encoder sender and killing the encoder thread, while the supervisor/MF device kept running. W2-FnF-3 retains the receiver in a media-loop slot (`VideoRxSlot` type `media.rs:1327`, declaration `media.rs:3518`, store `media.rs:3537`): `AudioSend::start` (`media.rs:1342`), `send_worker` (`media.rs:1781`) and `send_pass` (`media.rs:1580`) take slot clones, and `drain_video_slot` (`media.rs:1547`) lock-borrows the receiver only around the bounded drain, poison-recovering. Join-before-attach is preserved by the untouched `publisher = None;` lines (`media.rs:4043` and `media.rs:4648`). The PLI Arc is retained (`media.rs:3563`); Tier-2 re-offers it (`media.rs:4658`) even when the camera is OFF (OFF is preserved by the supervisor/encoder; the m-line persists for a later toggle-on), and on a successful start with video offered (`media.rs:4672`) it sets both layer bits after start when the camera is enabled (`media.rs:4676`, `media.rs:4680`) for a fresh both-layer IDR and logs `tier2 reconnect camera publisher reattached enabled=<bool>` (`media.rs:4683`) exactly once (no line when no camera/video at join). `crates/openroom-desktop/src/media.rs` only (434+/27-); `video.rs`, `reconnect.rs` and `app.rs` untouched, locks DIFF_LINES=0. Tier-1 untouched (locked-crate loopback; the Tier-1 block at `media.rs:4732` references neither publisher nor slot).

| File | What it is |
|---|---|
| `wave2-fnf3-tier2-camera-2026-12-12.txt` | **The W2-FnF-3 Tier-2 camera pass.** Pre-commit MSVC targeted 4/4; regressions escap 12 + dsp 3 + set_aec/set_ns + meeting_speaker + guards 2 = 20/20; WSL targeted bridge 2 + escap 12 = 14/14 (2 new bridge tests: rebind-twice with frozen counts and unchanged opens, and OFF-attach/no-send then resume with opens +1 only on toggle-on; 2 updated send_pass ordering tests). MSVC --list desktop 423 default / 424 full-feature (+2 vs FnF-2 421/422), WSL default list 420; fmt/clippy rc=0; unsafe recount unchanged 462/25. Flake disclosure: the first full MSVC full-feature run pre-commit was 421 passed, 3 failed (hung-camera 60 ms bound measured 69-91 ms, intermittent PASS-then-FAIL isolated and videos None so the slot lock is never taken; 2 screen MF NVIDIA MFT 0xC00D36B2 PASS isolated) — no clean 424/424 pre-commit is claimed; the post-commit Step D rerun is the final count in the turn report. Negative proof executed (drain borrow-to-take toggle -> consumer 1 never received both layers at `media.rs:7594`, NEG_RC=101) and restored PASS. Live Windows 11 webcam Tier-2 row **UNVERIFIED** — checklist row 42. |

## W2-FnF-3b Tier-2 seat rejoin after a stale credential (HTTP 401 unknown participant credential): `wave2-fnf3b-tier2-rejoin-2026-12-12.txt`

Bug chain: the server evicts the seat on WS drop (no grace) and consumes the ticket, so the old credential becomes unknown; Tier-2 reopen then failed forever with HTTP 401 unknown participant credential (the old block flattened SeatError::Refused{status,reason} via to_string at old `media.rs:4611`) until the reconnect budget ended in reconnect_failed. W2-FnF-3b is client-only (ALL server crates and the media crate DIFF_LINES=0 vs 1baf6fc, primary verified): `media::Start` gains `display_name`+`passcode` (`media.rs:712-713`, retained beside token_plain, never logged; prod fill `app.rs:687-691` role-matched) plus `camera_source_override`/`publish_override` seams (`media.rs:732/736`, None in prod at `app.rs:700-701` so env behaviour is unchanged; the seams exist so E2E needs no env/unsafe). Helper `reopen_seat_with_rejoin` (`media.rs:3368`, gate `stale_rejoin_enabled` `media.rs:842`, `ZR_STALE_REJOIN=off/none/0` disables, default on): plain `Seat::open` first (unchanged-id fast path), and only Refused{401 + unknown participant credential} spends one `Api::join` presenting the OLD token (load-bearing for ADR-0017: the tombstone is per-credential-digest, so presenting it makes a kick stay a kick; discarding it would mint a new person). Error map, Tier-2 commit ordering (roster read before commit, publishers/names recomputed excl. new me, sub_rebuild/sub_pending rewritten, was_self_presenter captured pre-swap), the one INFO mint line (`media.rs:4854`, ids only), `Event::Reseated` (`media.rs:2746`) and the `app.rs:2070` arm (Seated follows the fresh credential as Guest), plus the ADR-0017 kick matrix (401 unknown -> rejoin; 403 removed -> TerminalRemoved never retried via `removed_terminal` break, return `media.rs:5160`; 403 locked/wrong-pass -> Terminal through the budget; 410/409/404 -> Terminal) and decisions D1 (creator rejoins as Guest, server-locked, accepted), D2 (locked via budget) and D3 (passcode retained, never logged) are in the receipt. The FnF-3 camera attach/PLI bits/log are unchanged and now reachable live because the seat itself can reopen.

| File | What it is |
|---|---|
| `wave2-fnf3b-tier2-rejoin-2026-12-12.txt` | **The W2-FnF-3b Tier-2 seat-rejoin pass.** Real-`zoomd` E2E via the in-crate `e2e.rs` harness (no tests dir, no `zoom-http` dep): 6 new `tier2_rejoin_*` tests (`e2e.rs:1018/1090/1132/1191/1334/1421`) — helper eviction->401->fresh-id mint twice with single-entry roster, gate-off StaleCredential401, helper kick TerminalRemoved, proxy-sever thread-level camera resume over 2 cycles with a fresh observer decoding through the real SFU, camera-OFF reseat (0 pictures), and thread-level kick -> Event::Removed with no reseat. Evidence (primary-measured): 6/6 PASS MSVC (28.85 s) + 6/6 WSL (13.54 s); regressions escap 12 + bridge 2 + dsp 3 + guards 2 + reseat-restore 20/20 MSVC; counts MSVC --list 429 default / 430 full-feature, WSL default 426 (+6 vs FnF-3); fmt/clippy full-feature rc=0; unsafe recount 462/25 identical (no unsafe added). Negative proof executed (`ZR_STALE_REJOIN=0` -> `tier2_rejoin_resumes_camera_end_to_end` panicked at `e2e.rs:759` no reseat within 20 s, NEG_RC=101; restored PASS). Skipped asserts disclosed in the receipt (opens/queue_dropped counters in T2 not asserted; layout contains-new/excludes-stale). Locks: diff = media.rs, app.rs, e2e.rs, screens/mod.rs, screens/meeting.rs, uitest.rs (Start literals mechanical only); all server crates + media crate DIFF_LINES=0 vs 1baf6fc. Live Windows 11 Relay + Chrome + physical webcam retest **UNVERIFIED** — checklist row 42 (updated). |

## W2-FnF-4 real RTT and windowed loss into the network-quality chip: `wave2-fnf4-net-quality-2026-12-13.txt`

The desktop chip previously showed the W2-L16 quality word only, with no RTT or loss anywhere. W2-FnF-4 feeds the estimator real str0m transport stats: publisher-leg RTT (PeerStats TWCC preferred, MediaEgressStats RR fallback; subscriber-leg RTT is structurally None in str0m 0.15 — TWCC-tx empty on a recvonly leg and DLRR never answered — and no ICE/STUN RTT exists), windowed loss fractions max-combined across legs (subscriber ingress TWCC with per-mid media-max fallback, publisher egress TWCC/RR; no packets_lost deltas, the 24-bit signed/clamp trap), and the unchanged legacy gaps/errors/jitter-p95 axis. Conditional unlock used in 2 files only: `session.rs:210` TransportStats with the builder flag at `session.rs:318`, the PeerStats and MediaIngressStats arms in on_rtc, and `transport_stats_handle` at `session.rs:429`; the `publish.rs:115` mirror with `transport_stats_handle` at `publish.rs:305` and `set_transport_stats_handle` at `publish.rs:313`. `pipeline.rs` stays untouched (the handle is captured pre-move in `install_receive`, `InstalledReceive` at `media.rs:3203`). Classifier: Weak splits into stored Fair/Poor at `net_quality.rs:43`, raw tier is the worst axis (RTT <150 / [150,300) / >=300 ms; loss <2 / [2,5) / >=5%; legacy gaps/errors/jitter unchanged), None metrics reproduce exact legacy behaviour, and a generalised candidate+3-streak hysteresis (single spike never flips, candidate switch restarts the streak, direct Good-to-Poor allowed) replaces the old streaks; Reconnecting still wins over Disconnected. The feeder polls both leg caches at 1 Hz (`combined_transport_metrics` at `media.rs:3302`, gate `net_stats_enabled_from` at `media.rs:857`, `ZR_NET_STATS=off/none/0` disables at one site), emits `Event::NetQuality` every sample (variant at `media.rs:2756`, INFO `network_quality_changed` on transitions only), and the app stores `net_rtt_ms` at `app.rs:191` / `net_loss_pct` at `app.rs:194`. The badge renders the i18n word plus `metrics_suffix` at `meeting.rs:389` (loss <0.5 omitted, RTT <0.5 ms reads `<1 ms`, None renders a plain word, never a fake 0); Reconnecting/Disconnected stay plain. Receipt carries the threshold table, the +12 test arithmetic (net_quality +9, media +2, e2e +1), and the gate-off negative proof.

| File | What it is |
|---|---|
| `wave2-fnf4-net-quality-2026-12-13.txt` | **The W2-FnF-4 net-quality pass.** Real-`zoomd` loopback `network_quality_loopback_reports_real_rtt` at `e2e.rs:1480` (Tone + Synthetic host, raw guest seat for the deferred pipeline): any real RTT sample under a sub-second bound within PATIENCE (tier not asserted in loopback; TWCC includes scheduling delay; gate-run flakes disclosed in receipt) - empirical proof of the SFU TWCC/RR path. Evidence (primary-measured): MSVC targeted units+e2e 28 tests PASS incl. loopback and e2e tier2 suite 7/7; regressions 23/23; WSL targeted 20/20; counts MSVC --list 441 default / 442 full-feature, WSL default 438 (+12 vs FnF-3b 429/430/426: net_quality 17 vs 8 at HEAD, media 60 vs 58, e2e 10 vs 9; the app chain test was extended in place, 95 vs 95); fmt/clippy rc=0; unsafe 462/25 identical. Negative proof (`ZR_NET_STATS=off` -> loopback panicked at `e2e.rs:1528` no real RTT sample within PATIENCE, NEG_RC=101; restored PASS rc=0) plus the gate unit test at `media.rs:8333`. Locks: diff = session.rs, publish.rs (conditional unlock, additive stats only), net_quality.rs, media.rs, app.rs, screens/meeting.rs, i18n.rs, e2e.rs; all other locked paths DIFF_LINES=0 vs c61c51b (pipeline.rs/send.rs/codecs/video.rs/camera.rs/reconnect.rs and the FnF-1/FIX-L7/W2-L15 app ranges untouched). Live Windows 11 visual badge + real degraded-network Relay **UNVERIFIED** — checklist row 43. |


## W2-FnF-5 F key fullscreen toggle during WGC share: wave2-fnf5-wgc-share-2026-12-13.txt

RECORDED-DEFECT honesty: no FnF-5 requirement existed in docs before this pass (the ledger carried only "FnF-5..FnF-7 untouched" notes, and checklist row 35 F/Esc are keys in CHROME on the shared window, not zoom-desktop); the FnF-5 expectation was brief-supplied, and this pass adds the ledger entry and checklist row 44. Root cause (i) PROVEN: F was unbound (on_key_pressed had no Character arm; fullscreen toggled only via the Stage-bar button or Esc-exit). (iii) Esc/share already worked via the FnF-1 ladder, and (v) no WGC stall path exists statically (capture dims come from the WGC item, the encoder box from the source; the fullscreen arm touches flag/fit/set_mode only). (iv) External/OS fullscreen desync is latent with statically unprovable reachability, so no resync code this pass (one-press lag heals via Esc/button; the row 44 live probe decides any future unlock). Fix is app.rs only: pure fullscreen_toggle_action at crates/openroom-desktop/src/app.rs:2594 (Toggle only for Meeting plus live plus no settings/devices/picker/panel/remove), is_fullscreen_toggle_key at crates/openroom-desktop/src/app.rs:2437 for "f"/"F", the F arm at crates/openroom-desktop/src/app.rs:2402 before Space with no ctrl/alt/logo (Shift fine, arrives as "F"), auto-repeat ignored in on_key at crates/openroom-desktop/src/app.rs:2355 via the iced repeat flag (no debounce state), and dispatch on_fullscreen_toggle_key at crates/openroom-desktop/src/app.rs:2624 reusing meeting::on_stage SetFullscreen at crates/openroom-desktop/src/app.rs:2641 with INFO "fullscreen toggled via key on={}" at crates/openroom-desktop/src/app.rs:2642 only on an actual toggle. Typing safety is double-layer: a focused text field consumes keys before listen() per crates/openroom-desktop/src/app.rs:1483, plus the helper panel guard (no focus-state signal exists in the app).

| File | What it is |
|---|---|
| wave2-fnf5-wgc-share-2026-12-13.txt | **The W2-FnF-5 F-key pass.** 6 new tests (precedence table at crates/openroom-desktop/src/app.rs:4833, cycles at crates/openroom-desktop/src/app.rs:4889, refusals incl. panel Chat+People at crates/openroom-desktop/src/app.rs:4926, share preservation at crates/openroom-desktop/src/app.rs:4993, modifiers at crates/openroom-desktop/src/app.rs:5085, auto-repeat at crates/openroom-desktop/src/app.rs:5130). Evidence (primary-measured): MSVC targeted 18/18 (6 new + 12 escap-filter incl. link), WSL 18/18; FnF-1 12 untouched PASS; counts MSVC --list 447 default / 448 full-feature, WSL default 444 (+6 vs FnF-4 441/442/438); fmt/clippy rc=0; unsafe 462/25 identical. Negative proof: removing ONLY the helper !panel_open tier made the refusals test panic at crates/openroom-desktop/src/app.rs:4961:9 "F toggled under the chat panel" NEG_RC=101 (final-tree press at crates/openroom-desktop/src/app.rs:4960, assert at crates/openroom-desktop/src/app.rs:4961); restored PASS rc=0. Locks: source diff app.rs only; meeting.rs/screen.rs/media.rs/screen_wgc.rs/window_list/tile/grid/e2e.rs/i18n.rs diff 0; all FnF-5 locked paths DIFF_LINES=0 vs 222f518. Live Windows 11 physical WGC F/Esc visual test **UNVERIFIED** - checklist row 44. |

## W2-FnF-6 NVIDIA MF encoder isolation, MF decode picturing, decode telemetry: `wave2-fnf6-mf-decode-nvidia-mft-2026-12-13.txt`

NVIDIA 0xC00D36B2 is isolated to activation: both MF_TRANSFORM_ASYNC_UNLOCK calls are now step()-wrapped (`crates/openroom-client-media/src/codec_mf.rs:712`, `crates/openroom-client-media/src/codec_mf.rs:731`; HRESULT surfaced by step name, never rejects alone) and on this host they succeed (no failure logs), yet step("ActivateObject") at `crates/openroom-client-media/src/codec_mf.rs:720` still returns 0xC00D36B2 - including with a pre-created NVIDIA-adapter DXGI device manager tried during diagnosis (per-vendor cache, VendorId 0x10DE, created before the configure attempt for NVIDIA-named candidates; that experiment is not retained in the final tree). HARDWARE enumeration is proven present (`crates/openroom-client-media/src/codec_mf.rs:278`) and COM apartment handling was already in place, so the verdict is a driver-level activation rejection in this hybrid process context, not unlock/flags/COM. Shipped resolution: clean fallthrough to Intel QSV (selected, working), the rejection step-named with its HRESULT at `crates/openroom-client-media/src/codec_mf.rs:1464`, the candidate cache (`crates/openroom-client-media/src/codec_mf.rs:568`) preventing retry storms, and the selected friendly name stored and exposed (`crates/openroom-client-media/src/codec_mf.rs:1503`, threaded at `crates/openroom-client-media/src/hw_codec.rs:420`, printed with mft= at `crates/openroom-desktop/src/screen.rs:421`). MF decode, previously opt-in ZR_HW_DECODE=1 and never pictured (sync ProcessOutput block), is fixed by: sync-reporting diagnosis (no MF_TRANSFORM_ASYNC locked or unlocked; NOTACCEPTING was renegotiation, not lock) plus the event-generator cast probe (`crates/openroom-client-media/src/codec_mf.rs:1758`, `crates/openroom-client-media/src/codec_mf.rs:747`) with a feeds-first sync pump that defers the first drain (`crates/openroom-client-media/src/codec_mf.rs:2349`); unconditional BEGIN_STREAMING+START_OF_STREAM (`crates/openroom-client-media/src/codec_mf.rs:801`); keeping the probed preference-size output type (a sizeless type is refused at SetOutputType, `crates/openroom-client-media/src/codec_mf.rs:1802`) and adopting the post-SPS NV12 type on stream change (`crates/openroom-client-media/src/codec_mf.rs:2285`); the MF_MT_MINIMUM_DISPLAY_APERTURE blob crop with packed-u64 fallback (`crates/openroom-client-media/src/codec_mf.rs:1859`, 1088 coded -> 1080 display); AVLowLatencyMode=true via ICodecAPI before the output type (`crates/openroom-client-media/src/codec_mf.rs:1810`) with the VT_UI4 retry (`crates/openroom-client-media/src/codec_mf.rs:880`); and no SET_D3D_MANAGER attach for the decoder (`crates/openroom-client-media/src/codec_mf.rs:1764`). Result on this host (primary-measured): pictures at 640x360/1280x720/1920x1080 exact, dynamic resolution on one instance, corrupt-NAL recovery; still opt-in ZR_HW_DECODE=1 with OpenH264 fallback. Telemetry: SlotView gains decode_ms_avg/max, errors, backlog/backlog_max, backend, mft_name (`crates/openroom-client-media/src/pipeline.rs:466` through `crates/openroom-client-media/src/pipeline.rs:472`), emitted on change at `crates/openroom-desktop/src/media.rs:4888` and ~10s at `crates/openroom-desktop/src/media.rs:4918`. Pacing NOT changed this turn (10ms budget + FIFO backlog 60 unchanged by design; telemetry now exposes the magnitudes).

| File | What it is |
|---|---|
| `wave2-fnf6-mf-decode-nvidia-mft-2026-12-13.txt` | **The W2-FnF-6 MF pass.** 6 new tests (codec_mf HW exact-dims at `crates/openroom-client-media/src/codec_mf.rs:2897`, dynamic-resolution at `crates/openroom-client-media/src/codec_mf.rs:2931`, corrupt-NAL recovery at `crates/openroom-client-media/src/codec_mf.rs:2980`, candidate-selection at `crates/openroom-client-media/src/codec_mf.rs:3014`; hw_codec policy/name units at `crates/openroom-client-media/src/hw_codec.rs:1545` and `crates/openroom-client-media/src/hw_codec.rs:1556`). Evidence (primary-measured): MSVC mf_ filter 7/7, desktop screen/quality_sample spot 27/27, WSL hw_codec+pipeline subset 16/16; counts MSVC --list media ff 420 (414+6), desktop 447/448 unchanged, WSL media default 407 (405+2), desktop WSL 444 unchanged. Negative proof: aperture early-return None toggle -> exact-dims test panicked "decoded dims must be exact at 640x360 left: (640, 368) right: (640, 360)" NEG_RC=101 (final-tree assert at `crates/openroom-client-media/src/codec_mf.rs:2914`, message at `crates/openroom-client-media/src/codec_mf.rs:2917`); restored PASS rc=0. Unsafe recount (measured vs cd65a0f): codec_mf.rs 95 -> 100 words, other changed files flat, repo 462/25 -> 467/25. Encode figures are debug-profile test figures only (mf_hw ~11.7-13.1ms/90 calls vs openh264 ~104-111ms/60); fmt/clippy rc=0; WSL desktop quality_sample 1/1. probe.rs carries only the mechanical SlotView literal fields (disclosed deviation). Locks: session/publish untouched; all other locked paths DIFF_LINES=0 vs cd65a0f (primary verified). Live Chrome smoothness + decode receive lines **UNVERIFIED** - checklist row 45. |

## W2-FnF-7 ZR_HW_VIDEO=0 software fallback, MF logs to tracing, FnF-4b smoothed display RTT: `wave2-fnf7-sw-fallback-rtt-smooth-2026-12-14.txt`

`ZR_HW_VIDEO=0` now beats `ZR_HW_DECODE=1`: the pure gate `decode_mf_allowed` (`crates/openroom-client-media/src/hw_codec.rs:159`) makes `new_with_hw_policy` (`crates/openroom-client-media/src/hw_codec.rs:941`) skip the MF worker with one `reason = "env_disabled"` INFO line, and the encoder side names its `SoftwareOnly` choice the same way (`crates/openroom-client-media/src/hw_codec.rs:578`, plus the screen-share arm that never reaches it at `crates/openroom-desktop/src/screen.rs:346`); every production `eprintln!` in `hw_codec.rs`/`codec_mf.rs` became `tracing`. FnF-4b smooths the displayed RTT through `Estimator::display_rtt_ms` (`crates/openroom-desktop/src/net_quality.rs:157`) with an EWMA + deadband, feeding the single chip emission at `crates/openroom-desktop/src/media.rs:4793` while the tier stays on the raw sample.

| File | What it is |
|---|---|
| `wave2-fnf7-sw-fallback-rtt-smooth-2026-12-14.txt` | **The W2-FnF-7 + FnF-4b pass.** New units `decode_mf_is_gated_by_both_the_optin_and_the_video_policy` / `software_only_overrides_the_decode_optin_without_probing_mf` / `software_only_screen_encoder_resolves_to_openh264` at `crates/openroom-client-media/src/hw_codec.rs:1581` / `:1593` / `:1606`, and `display_rtt_seeds_from_the_first_finite_sample` / `display_rtt_smooths_a_jittery_1hz_sequence_and_bounds_the_step` / `display_rtt_follows_a_sustained_degradation_and_tier_still_flips_poor` / `display_rtt_ignores_none_nan_and_nonpositive_samples` / `display_rtt_holds_a_sub_deadband_drift_until_it_matters` at `crates/openroom-desktop/src/net_quality.rs:561` / `:570` / `:602` / `:620` / `:643`. The receipt carries the measured test counts, the two mandatory negative proofs (verbatim FAIL rc=101 -> restore PASS rc=0) and the Dual-QA verdicts; the `unsafe` recount is unchanged at 467/25 (zero new `unsafe`). Locks: `crates/openroom-client-media/src/hw_codec.rs`, `crates/openroom-client-media/src/codec_mf.rs` (eprintln -> tracing only; FnF-6 logic untouched), `crates/openroom-client-media/Cargo.toml`, `crates/openroom-desktop/src/net_quality.rs`, `crates/openroom-desktop/src/media.rs` (one emission site), `crates/openroom-desktop/src/screen.rs` (the `SoftwareOnly` arm's one INFO line) - all other locked paths DIFF_LINES=0. Live Windows 11 software-fallback sessions and the smoothed-RTT badge **UNVERIFIED** - checklist row 46. |

## W2-FnF-7b screen-share overhaul: tiered encode ceilings, software-screen encoder configuration, capture-health banner, self-capture exclusion: `wave2-fnf7b-screen-overhaul-2026-12-14.txt`

Tiered ceilings at one clamp site - `box_max` (`crates/openroom-desktop/src/screen.rs:68`: mf-hw earns SCREEN_1080P at `:70`, software is capped at SCREEN_720P at `:71`) consumed only by `encode_box_for` (`crates/openroom-desktop/src/screen.rs:191`), with `ZR_SCREEN_MAX_HEIGHT` (`parse_screen_max_height` at `crates/openroom-desktop/src/screen.rs:609`) able only to lower the box. The software screen encoder now runs `CameraVideoRealTime`/`Medium`/scene-detect-off (`crates/openroom-client-media/src/encode.rs:322`, `screen_threads` clamped 2..=4 at `:372`) over a band-parallel BGRA-to-I420 fit (`crates/openroom-client-media/src/screen.rs:300`); a probed capture-health banner (`capture_health_banner` at `crates/openroom-desktop/src/screens/meeting.rs:162`) reports a shared window minimized or fully covered, and `ZR_SHARE_EXCLUDE_SELF=0` (`crates/openroom-desktop/src/affinity.rs:23`) re-enables the hall of mirrors as the negative check.

| File | What it is |
|---|---|
| `wave2-fnf7b-screen-overhaul-2026-12-14.txt` | **The W2-FnF-7b screen-share overhaul.** Headline probe figures (worst-case random-block-motion source, post-impl clamp 2..4, three runs): conv_avg=3.383/3.366/4.736, enc_avg=15.777/14.780/14.872, enc_max=46.677/46.673/44.664, skips=37, idrs=1 - honestly, the max straddles the 45 ms target within run noise, avg <= 20 ms is met, and the 200-343 ms operator spikes are eliminated class-wide (baseline V1 enc_max=170.760, idrs=15). Evidence: media lib 424/0, desktop 471/0, clippy clean, checkpoints A 30/30, B probe+lib, C 471/0; both negative proofs verbatim rc=101 -> restore PASS (SW-cap revert at `crates/openroom-desktop/src/screen.rs:2770`, any-overlap coverage at `crates/openroom-desktop/src/screen.rs:2901`); unsafe recount 467/25 -> 479/26. QA: zr-qa-code PASS r1, zr-qa-audit PASS r2 after 2 r1 fixes, defects=0. Locks: exactly 8 tracked source files; camera/SFU/web and all FnF-8 scope untouched. All live items **UNVERIFIED** - checklist row 47. |

## W2-FnF-7c screen picker completion, browser-tab shares, share-start auto-restore, WDA readback, software-skip trial reverted on KPI evidence, dwell-bound governor: `wave2-fnf7c-screen-picker-tabs-2026-12-14.txt`

The picker now lists every window - minimized ones kept and pill-tagged (`rejection_rule` at `crates/openroom-client-media/src/window_list.rs:110`, the zero-area guard at `:116` requiring `!is_minimized`), every rejection counted per enumeration and logged once (`window_targets` at `crates/openroom-client-media/src/screen_wgc.rs:192`, INFO at `:206`). Browser tabs come from the new `crates/openroom-client-media/src/window_tabs.rs` (`BrowserTabInfo` at `:39`, `enumerate_browser_tabs` at `:138`, `activate_browser_tab` at `:169`, budgets at `:210`-`:218`) into a Browser Tabs picker section (`share_picker` at `crates/openroom-desktop/src/screens/meeting.rs:2284`, tabs at `:2344`, Active pill at `:2369`, Windows at `:2383` with the Minimized pill at `:2400`); a tab pick activates that tab (runtime id, then index, then title) and shares its window. Share start auto-restores this window from OS Maximized and fullscreen (`start_share` at `crates/openroom-desktop/src/app.rs:2208` -> `self_maximized_task` at `:2381` -> `on_self_maximized` at `:2304` -> `foreground_task` at `:2341` -> `begin_capture` at `:2233`), the WDA exclusion logs its real readback (`apply` at `crates/openroom-desktop/src/affinity.rs:118`, readback INFO at `:155`), the software screen encoder's skip-off trial was reverted on KPI evidence (`.skip_frames(true)` restored at `crates/openroom-client-media/src/encode.rs:359`, `SCREEN_720P_SW_BPS` = 2_500_000 at `:149` - fewer skips than 1.75M; the desktop governor paces submission smoothly), and the cadence governor is dwell-bound (`ScreenGovernor` at `crates/openroom-desktop/src/screen.rs:1465`, alpha 0.15 at `:1396`, warm-up 3 at `:1401`, dwell 2.5 s at `:1406`).

| File | What it is |
|---|---|
| `wave2-fnf7c-screen-picker-tabs-2026-12-14.txt` | **The W2-FnF-7c pass.** Headline probe figures (synthetic 32px-block worst case, 90 frames): skip-on t1750 avg14.11 max44.47 skips58 kbps2047, t2500 avg17.38 max45.58 skips44 kbps2585; skip-off (MEASURED HISTORY, superseded-by-KPI - not shipped) avg37.15/36.65 max45.36/44.70 skips0 kbps6169/6205 - honestly, skip-off spend is content-driven (~6.2 Mbps synthetic, RC target soft) at ~37 ms encode average, but gate attempt 1 on the skip-off build FAILED rc=1 (`kpi_screen_720p_bitrate_cap_ratio` ratio 63.6373, 111365.4 kbps vs 1750 tier, `kpi_gate.rs:291`; FIX-L8 already documented the <=3x hard ceiling) -> skip restored, KPI re-measured PASS ratio 2.2872 (4002.6 vs 1750). Skip-off trialled, reverted on KPI 63.6x evidence; SW tier 2.5M + governor. Evidence: desktop 474/0 unchanged, media bitrate test restored to HEAD form (`the_screen_profile_bounds_its_bitrate_on_full_motion`, noise content, ≤3× tier asserts) PASS targeted (full suite at the gate; counts as before), window_tabs 3/0, governor 7 tests; NEG1 dwell=0 verbatim rc=101 -> restore PASS (`crates/openroom-desktop/src/screen.rs:3324`), NEG2 superseded by the KPI gate evidence above (former never_skips :681 record reverted, not shipped); unsafe recount 479/26 -> 514/27 unchanged by this correction. QA: zr-qa-code PASS r2 after r1 FAIL (3 defects), zr-qa-audit PASS r2 after r1 FAIL (1 minor SAFETY defect), defects=0. Locks: 15 files, desktop `media.rs` exactly 2 mechanical `.clone()` lines (disclosed), forbidden DIFF_LINES=0, `hw_codec.rs` untouched, all FnF-8 scope untouched. All live items **UNVERIFIED** - checklist row 47 (rewritten; the FnF-7b occlusion-banner check removed by operator ruling; deviation: skip-off reverted on KPI contract, not shipped). |

## W2-FnF-7d zero-leak browser tab-lock / privacy pause + log cleanup: `wave2-fnf7d-tab-lock-2026-12-15.txt`

A browser-tab share is now held to its picked tab and can never leak a same-window tab switch (WGC captures the HWND, not the tab, so this needs its own guard). The new `crates/openroom-client-media/src/tab_lock.rs` carries a pure `TabLockStateMachine` (`crates/openroom-client-media/src/tab_lock.rs:116`, matrix at `:171`-`:185`), a lock-free `TabLockShared` (`:341`) and `start_tab_lock` (`:559`, INFO `tab-lock initialized` at `:567`); its guard thread (`run_guard` at `:1086`) runs COM MTA (`CoInitializeEx` at `:677`), pid-scoped `SetWinEventHook` (`:1126`, `:1145`) and a `MsgWaitForMultipleObjectsEx` pump (`:778`), probing with one cache request (`:927`) read back through `FindAllBuildCache` on the BFS-located TabControl (`:1009`). Identity/env live in `crates/openroom-client-media/src/window_tabs.rs` (`TabLockMode` at `:193`, `TabLockIdentity` at `:209`, `normalize_tab_name` at `:258`, `parse_tab_lock_enabled` at `:336` - off only on `0`/`false`/`no`/`off`). The desktop hot path is a fail-closed gate (`tab_gate_decision` at `crates/openroom-desktop/src/screen.rs:880`, armed BrowserTab-only at `:1008`, consulted at `:1265`) with an 850 ms last-verified-frame keepalive + PLI debounce (`TAB_LOCK_KEEPALIVE` at `:1713`), paused health priority (`classify_capture_health` paused branch at `:385`), a paused dock sentence with Return (`crates/openroom-desktop/src/screens/meeting.rs:1703`, `share_status_action` at `:2222`) and the affinity/auto-restore log fixes (`crates/openroom-desktop/src/affinity.rs:187`, `auto_restore_logged_at_info` at `crates/openroom-desktop/src/app.rs:2309`). Window/Monitor shares never engage the lock.

| File | What it is |
|---|---|
| `wave2-fnf7d-tab-lock-2026-12-15.txt` | **The W2-FnF-7d pass.** Zero-leak BrowserTab-only lock: guard thread COM MTA + pid-scoped hooks + MsgWait pump + cache-request probe, pure machine matrix, hot-path gate fail-closed, 850 ms keepalive + PLI debounce. Evidence: media lib (features audio-device,camera-mf,screen-wgc, MSVC) 454 passed 0 failed, desktop (--test-threads=1) 480/0, stub builds media tab_lock 22/0 + window_tabs 7/0 default-features, desktop no-feature check rc=0, fmt rc=0, clippy --all-targets both crates rc=0; NEG1 paused branch disabled -> classifier rc=101 (`paused outranks covered by others`) -> restored byte-identical (hash match) PASS, NEG2 `"0"` spelling removed -> parse rc=101 -> restored byte-identical (hash match) PASS (first restore re-run hit a stale test binary via preserved mtime; after touch PASS 6/0); unsafe recount 514/27 -> 569/28, forbidden paths DIFF_LINES=0 vs af8afdc. QA: code r1 FAIL (6 defects) -> fixes -> code r2 PASS, audit r1 PASS, audit r2 PASS (unsafe recount reproduced), defects=0 both. All live items **UNVERIFIED** - checklist row 48 (deviations recorded in the receipt section 5; no full-gate PASS claim is made here - the gate runs after these docs and the primary appends its line). |
## W2-FnF-7e ALT+TAB transitions never drop the share + tab-close ends cleanly: `wave2-fnf7e-alt-tab-tabclose-fixes-2026-12-15.txt`

An ALT+TAB fullscreen toggle no longer ends a live WGC share and a Ctrl+W tab close now ends it cleanly. On the WGC side a spurious Closed, three failed pool recreates, five failed readbacks and odd-height frames all shed the capture bundle instead of the share: ActiveCapture (crates/openroom-client-media/src/screen_wgc.rs:563, Drop at :581) is dropped and rebuilt by try_reattach (:842, GetDeviceRemovedReason at :849, INFO wgc capture recovered via re-attach at :878) under the pure budget in the new crates/openroom-client-media/src/wgc_reattach.rs (reattach_backoff at :26, reattach_exhausted at :40), while frame (crates/openroom-client-media/src/screen_wgc.rs:1071) latches genuine window death at entry (reason=hwnd_destroyed at :1084) and is_open (:1321) deliberately excludes the Closed flag; readback converts floored through bgra_to_i420_fit (:1040, defined at crates/openroom-client-media/src/screen.rs:195) so a 1920x1079 frame streams instead of failing. On the tab-lock side the first TargetMissing now drops Active to PendingVerify instead of leaking (crates/openroom-client-media/src/tab_lock.rs:272, arm at :284), cadence helpers (needs_fast_periodic_probe at :173, periodic_probe_interval at :184) feed the periodic gate (:1400), the raced-positive TOCTOU is eliminated (epoch_before/title_before at :1413, re-signal at :1425, note_active(title_before) at :1452), the BFS budget returns transient (budget_exhausted at :1079), and TabStripHidden is fullscreen-gated (is_window_fullscreen at :998 over rect_covers_monitor at :117). Desktop is untouched: frame None with is_open true freezes the presenter (crates/openroom-desktop/src/screen.rs:1096, :1540), PendingVerify drops silently (tab_gate_decision at :880) and TabClosed ends cleanly (:886, :1285).

| File | What it is |
|---|---|
| `wave2-fnf7e-alt-tab-tabclose-fixes-2026-12-15.txt` | **The W2-FnF-7e pass.** ALT+TAB-proof WGC shares (budgeted re-attach, entry destroyed-latch, floored odd-dim conversion, Closed/recreate/readback recovery with logging) plus a fail-closed tab-close (first miss to PendingVerify, race-eliminated guard, fullscreen-gated hidden-strip, TargetMissing INFO log). Evidence: media lib (features audio-device,camera-mf,screen-wgc, MSVC) 461 passed 0 failed, stub builds tab_lock 26/0 + wgc_reattach 3/0 default-features, fmt rc=0, clippy --all-targets -D warnings rc=0 both feature sets; NEG1 fail-closed arm disabled -> target_missing_fails_closed rc=101 -> restored byte-identical (hash match) PASS, NEG2 reattach_exhausted threshold 12 -> 99 -> wgc_reattach rc=101 -> restored byte-identical (hash match) PASS; unsafe recount 569/28 -> 578/28, forbidden paths DIFF_LINES=0 vs 163c543 (4 files: lib.rs +1 mod line, screen_wgc.rs, tab_lock.rs, NEW wgc_reattach.rs). QA: code r1 FAIL (2 defects: destroyed-latch unreachable, missing SAFETY comment) -> entry-latch fix + SAFETY -> code r2 PASS, audit r1 PASS (unsafe recount reproduced), defects=0. All live items **UNVERIFIED** - checklist row 49 (deviations recorded in the receipt section 7; no full-gate PASS claim is made here - the gate runs after these docs and the primary appends its line). |
| `wave2-master-remediation-2026-12-15.txt` | **The W2 master audit remediation pass.** 19 files over b205a8b (13 media + 6 desktop): AEC/AEC3 hardening, opus-pure FEC root-cause fix (packet_loss_perc - Audio does not gate decide_fec, Voip switch secondary), Linux ALSA monitor/playback-name rules, strided camera conversions (packed YUYV, PipeWire multi-plane + kept-alive properties, V4L2 OwnedFd/BufferGuard, supervisor wake edge-detection with pending-at-entry recheck), MF codec pump tokens + stream-change retry + arm_lock/flush teardown (decoder attach_dxgi_manager premise corrected, left unchanged), desktop join/share-start sequence guards, conditional grid-close teardown (Grid::tick indexes frames), session env overrides; gpu/main checked already safe, unmoved. Evidence: WSL media full lib pre-fix 499 passed/1 failed (send loopback DC seed, seed -> 440 Hz tone standalone PASS), targeted post-fix 37/37, desktop WSL 481 passed pre-fix (join_card filled-heading contract), e2e 10/10 PASS with zoomd built, MSVC media check PASS, desktop --tests PASS, clippy --tests -D warnings PASS, cargo check --workspace --all-targets (WSL) PASS, fmt --check PASS; 44 new tests (aec 4, aec3 1, audio 4, audio_linux 3, camera 3, backend 1, pipewire 2, supervisor 5, v4l 4, codec 1, desktop app 15, desktop camera 1); unsafe recount 578/28 (b205a8b) -> 598/28 (+20/0), hw_codec.rs DIFF_LINES=0. QA: code r1 FAIL (1 major v4l YUYV stride + 2 minor) -> fixes -> r2 PASS, audit r1 FAIL (2 minor) -> fixes -> r2 PASS, defects=0. All live items **UNVERIFIED** - checklist row 50 (no full-gate PASS claim is made here - the gate runs after these docs and the primary appends its line). |
| `wave2-dot3-row50-fixes-2026-12-15.txt` | **The W2 dot3 Row50 fixes pass.** Silent-exit attribution (panic hook in `logging::init`, CloseRequested INFO at entry, post-`run()` INFO/ERROR; the Row50 exit itself stays recorded unexplained - graceful vs abrupt indistinguishable on that evidence), MF first-frame `E_UNEXPECTED` bounded as a startup transient (`TRANSIENT_EXPIRY_LIMIT=3` escalates to `Err` so the AutoH264Encoder software fallback engages; NVIDIA `0xC00D36B2` rejection stays the shipped clean fallthrough to Intel QSV; `pump_sync` unchanged), and the str0m clock prime on the SFU + both client paths (94x per-join `Time went backwards` warns gone by construction; defensive `monotonic_next` clamp in `poll_all`, wiring gap accepted). Evidence: layering 4/4, WSL zoom-media monotonic+anchor 2/2, desktop logging panic x3 + close-arm capture 1/1 (+ negative proof FAIL -> restored SHA-256 identical), client-media session 6/6, MSVC transient classification + strikes PASS, MSVC desktop --tests check PASS, clippy -D warnings PASS (pre-round-2-fix gate run, superseded); 8 new/extended tests (logging 3, app close-arm 1, sfu 2, codec transient 1 + strikes 1); unsafe recount 598/28 (5e85539) -> 599/28 (+1 codec_mf optimistic-retry block), hw_codec.rs DIFF_LINES=0. QA: code r1 FAIL (1 major unbounded-transient fallback defeat + 1 minor close-arm pin) -> r2 PASS, audit r1 FAIL (6 minor) -> r2 FAIL (1 minor sfu note overclaim) -> r3 PASS, defects=0. All live items **UNVERIFIED** - checklist row 51 (no full-gate PASS claim is made here - the gate runs after these docs and the primary appends its line). |
## M3 echo-canceller measurement (2026-11-23): `m3-aec-2026-11-23.txt`

The directive chooses echo cancellation **by measurement** on a synthetic echo path
(delay 50–200 ms, gain, noise): ERLE ≥ 20 dB with no near-end damage, or a
headset-only fallback. This is the run that decides it
(`cargo run -p zoom-client-media --example aec_measure`), scored by
`crates/openroom-client-media/src/aec.rs`. The candidate is the pure-Rust
`crate::aec::Nlms`; the headset-only `NoCanceller` is the control (0.0 dB) and the
shipped default.

| File | What it is |
|---|---|
| `m3-aec-2026-11-23.txt` | 4 s, 48 kHz, 20 ms blocks; path = delay + tail `[1,.5,.25,.12,.06,.03]`, gain 0.50, additive noise at sd 0.002 and 0.005; double-talk in the last third. NLMS **ERLE 29–33 dB / preservation 27–31 dB** at sd 0.002 and **21–24 dB / 21–24 dB** at sd 0.005 across 50/100/150/200 ms; both bars (≥ 20 dB) cleared on the **synthetic** path, so the canceller is **experimental and library-side** (no product switch) — at this point the shipped default was `NoCanceller`, headset-only (AEC3 is the default since the Track 1B acceptance, 2026-11-27) — and no package is needed. Analysis: [ADR-0030](../../adr/0030-m3-codecs-and-send-path-budget.md). |

## M3 echo-canceller HELD-OUT robustness set (2026-11-23): `m3-aec-heldout-2026-11-23.txt`

The pile the canceller was **not** tuned on (`cargo run --release -p
zoom-client-media --example aec_heldout`), written once after the parameters were
frozen. Each case aligns the canceller to the true delay at t = 0, so the numbers
isolate the canceller; the delay estimator's tracking is tested separately in
`src/aec.rs`. A case that fails the bar is a **finding**.

| File | What it is |
|---|---|
| `m3-aec-heldout-2026-11-23.txt` | 16 rows. The frozen `Nlms` (32 taps, mu 0.1, dt_ratio 9) **clears the bar only on the control (32.0 / 22.2 dB), near-end-only (preservation 22.2) and the 0 dB double-talk (29.7 / 20.1)**. It **fails** every perturbation: a ±50 ms delay jump (−2.8/−3.1 dB ERLE, the filter is fixed at the old delay); ±100 ppm drift over 20 s (≈2 ms of walk, −2.8/−2.1 dB — outside the 0.67 ms tap window); a 128/200 ms tail at 32 taps (≈0 dB, and preservation −45 dB) and even at matched taps; a soft-clip nonlinearity (ERLE 25, preservation 16.3); a +6 dB gain change (6.9 dB); and double-talk at −6/−12 dB (preservation 14.1/8.1). These are the reasons `Nlms` is **experimental and library-side** (no product switch); at this point the default stayed headset-only (AEC3 is the default since the Track 1B acceptance, 2026-11-27). Analysis: [ADR-0030](../../adr/0030-m3-codecs-and-send-path-budget.md). |

## Track 1B AEC candidates on the held-out set (2026-11-27): `track1b-aec-candidates-2026-11-27.txt`

The held-out set above, ported to the two pure-Rust AEC3 candidates the research
found. The harness is a detached research crate (`docs/perf/raw/track1b-harness/`
— its own `[workspace]`, not a product dependency; `gate.ps1` does not build it).
`sonora` 0.3.0 runs the APM with high-pass + AEC3 as the only enabled submodules;
`aec3` 0.4.0 runs its linear pipeline with the high-pass node + AEC3 node (both
with NS, AGC2 and the post filter off).

| File | What it is |
|---|---|
| `track1b-aec-candidates-2026-11-27.txt` | 14 rows each (the tap-widening pair collapses — AEC3 has a fixed filter length). Both candidates run high-pass + AEC3 and **cancel echo**: `sonora` clears the ERLE half on 11 of the 13 rows that carry an echo (21.6–67.1 dB); `aec3` clears it on 6 (control 33.2, both tails, delay −50 ms, gain change, far-end silence) and misses several by a hair (19.2–19.5 dB), where the frozen `Nlms` fails every perturbation. Both **fail the preservation half on every row** (sonora −1.3 to −0.0 dB; aec3 down to −22.2 dB; bar +20 dB) — but that is the set, not the canceller: the AEC3 residual-echo suppressor removes the *synthetic* near end when the far end is active (spot probes: attenuation 0.7/0.3 dB with the far end silent, 17.8/17.9 dB with it present), while `Nlms` — which has no suppressor — preserves it (22.2 dB on the control); aec3's drift and 200 ms-tail rows instead keep residual echo. **So the held-out set cannot gate an AEC3-class candidate**; the pending gate is a real-speech Windows loop. `sonora` is the stronger candidate (higher ERLE on 12 of the 13 scored rows — `aec3` wins only the control, 33.2 vs 21.6 dB — and at least as much preservation on every row). Nothing is adopted at this point; the default stays `NoCanceller` until the real-speech ear check below. Analysis: [ADR-0030](../../adr/0030-m3-codecs-and-send-path-budget.md). |

## Track 1B AEC3 opt-in wiring audit (2026-11-27): `track1b-sonora-audit-2026-11-27.txt`

The `ZR_AEC=aec3` opt-in, measured on the gate venue (WSL, where `gate.ps1` runs).
The canceller is `openroom_client_media::aec3::Aec3Canceller` over `sonora` 0.3.0
(AEC3 only; NS and AGC2 off), chosen once in `crates/openroom-desktop/src/media.rs`;
at this point the shipped default was still `NoCanceller` (AEC3 was promoted after
the ear check below). The run covers the per-frame cost, the
zero-allocation claim, the dependency closure and `unsafe` count, and the targeted
crate checks.

| File | What it is |
|---|---|
| `track1b-sonora-audit-2026-11-27.txt` | `aec_us_avg=119.0` µs per 20 ms frame (0.60 % of one send-thread core) in a release WSL build; the AEC3 wrapper allocates **0** times over 4 s of steady-state processing. `sonora` 0.3.0 is BSD-3-Clause, pure Rust, no `build.rs`/`cc`/`bindgen`/package, a **22-crate** normal closure; `unsafe` lines / `unsafe fn` across it: sonora 18/4, sonora-aec3 25/11, sonora-agc2 0/0, sonora-common-audio 0/0, sonora-ns 0/0, sonora-simd 136/42, sonora-fft 42/12, 0 added in `aec3.rs`. Targeted checks: fmt rc 0; `zoom-client-media` lib **244 / 0**, `aec3_no_alloc` **1 / 0**, clippy rc 0; `zoom-desktop` (`audio-device`) **118 / 0**, clippy rc 0. **Not claimed:** a Windows-native cost (host `dlltool` limitation) and any real-acoustics behaviour — the gate is the operator's real-speech Windows ear check. Analysis: [ADR-0030](../../adr/0030-m3-codecs-and-send-path-budget.md). |

## Track 1B standalone speakerphone A/B harness (2026-11-27): `track1b-ear-check-harness-2026-11-27.txt`

The 3-terminal + Chrome DevTools speakerphone workflow was too error-prone to
repeat, so the media crate now carries a one-command diagnostic,
`examples/aec_ear_check.rs` (behind `audio-device`), that runs the product's own
`SendPath` on the real default WASAPI speaker and microphone. It plays the
speech clip out of the speaker, pushes each rendered block as the canceller's
far-end reference exactly as `zoom-desktop` does, processes the microphone in
the Track 1A+1B order (startup fade, canceller, RNNoise), and writes each
round's post-suppressor signal as a playable 48 kHz mono 16-bit WAV. Round A is
`NoCanceller` (the `ZR_AEC=off`/`headset-only` control), Round B
`Aec3Canceller` (the shipped default since the acceptance below); each round is
47 % silent (echo window) / 53 % double-talk.

| File | What it is |
|---|---|
| `track1b-ear-check-harness-2026-11-27.txt` | Build and gate evidence for the tool, **not** an acoustic result. WSL `cargo test --workspace` **595 passed / 0 failed**, clippy and fmt rc 0, `claims-check` rc 0; MSVC clippy rc 0 and the example's own **7 / 7** tests; `sensitive-scan` clean. The MSVC release pre-build is `aec_ear_check.exe`, **2,429,440 bytes**, SHA-256 `6022925F...562222B8` (full hash in the receipt). The hardware round had **not** been run when this receipt was written, so rows 9–11 of [`../../desktop-manual-checklist.md`](../../desktop-manual-checklist.md) stayed **UNVERIFIED**; the operator then ran it (acceptance receipt above), which promoted AEC3 to the default. |

## Track 1B AEC3 acoustic acceptance on Windows MSVC (2026-11-27): `track1b-aec3-ear-check-2026-11-27.txt`

The operator ran the standalone `aec_ear_check.exe` (built at `7dc7e7d`) on
Windows 11 with headphones unplugged and speakers at 90-100 %, over a loud
speech clip boosted x10.00 so Round A carried real acoustic echo. Round A
(`NoCanceller` + RNNoise) vs Round B (AEC3 + RNNoise), 15 s rounds:

| File | What it is |
|---|---|
| `track1b-aec3-ear-check-2026-11-27.txt` | **ACCEPTED.** Echo window 0-7 s: Round A `-27.2 dBFS` (audible echo) vs Round B `-48.4 dBFS`, **measured echo reduction `21.3 dB`**; double-talk 7-15 s natural in both (`-27.1` / `-29.5 dBFS`). MSVC release cost `aec_us_avg=172.1 us` (~0.86 % of one core), `ns_us_avg=117.5 us`, combined `289.6 us` / 20 ms frame (1.45 %); `capture_overrun=0`, `ring_dropped=0`. **Consequence:** AEC3 (`sonora` 0.3.0) is now the shipped default (`ZR_AEC` unset); `off`/`headset-only` opt out. **Not claimed:** a 2-device live WebRTC speakerphone call (one machine, the product's own send path only). |

## M3 OpenH264 MSVC build probe (2026-11-25): `msvc-openh264-probe-2026-11-25.txt`

The native Windows port needs `openh264-sys2` to build Cisco's C++ under MSVC. This
is a throwaway, dependency-only crate (no product crate) built for
`x86_64-pc-windows-msvc` under `vcvars64` — the measured answer to "what has to be
installed": `cl.exe`/`link.exe` (VS 2022 Build Tools, `system-changes.md` row 16)
and the Windows SDK (row 17), and nothing else. The crate's assembly step uses the
vendored `nasm_rs`, not a system `nasm`, and no `pkg-config` or `-dev` package is
involved.

| File | What it is |
|---|---|
| `msvc-openh264-probe-2026-11-25.txt` | **The build, green.** `openh264-sys2` 0.9.10 compiles from source and links; `cargo build --target x86_64-pc-windows-msvc` finished **rc 0** (cargo 1m 20s, 86.5 s wall) with `BUILD_EXIT=0`. Host-prep rows: [`../system-changes.md`](../system-changes.md) 15–19; the Windows-side dependency table is [`../desktop-rust-inventory.md`](../desktop-rust-inventory.md). |

## M3 send-path latency (2026-11-24): `send-latency-*`

`send-latency-<label>-<stamp>.txt` is one run of `scripts\e2e.ps1 -SendLatency`
(opt-in `ZR_SEND_LATENCY=1`, ~78 s): the real release `zoom-desktop` publishing the
real WSLg microphone through `zoomd` to a real Chrome, with each hop read on the
side that owns it — the client's `audio send` line (granted capture period,
backend capture-to-callback delay as mean **and** p50/p95, frame age, Opus
encode), `zoomd`'s
`sfu audio residence` line, Chrome's `inbound-rtp` jitter-buffer quotient, and
`pactl`'s `RDPSource` line. Analysis: [`../send-latency.md`](../send-latency.md).

| File | What it is |
|---|---|
| `send-latency-before-2026-11-24T06-43-42-381Z.txt` | **The legacy capture buffer** (`ZR_CAPTURE_PERIOD_MS=0`, `BufferSize::Default`): granted period 10.7 ms, backend capture-to-callback delay **27.3 ms**, frame age 19.0 ms; SFU residence p50 27.8 ms, Chrome playout 88.9 ms. Sum of measured hops **≈ 173 ms**. |
| `send-latency-after-2026-11-24T06-45-29-570Z.txt` | **The shipped default** (10 ms period): granted 6.7 ms, backend delay **23.3 ms** — the only field that moved — frame age 19.0 ms; SFU 27.8 ms, Chrome 90.3 ms. Sum **≈ 171 ms**, `capture_overrun` 0. |
| `send-latency-after-l2b-2026-11-24T12-08-22-470Z.txt` | **First after-L2b run.** The SFU forwards audio in the same poll pass: residence p50 **0.026 ms** (was 27.8), and with the arrivals no longer batched Chrome's buffer falls to 47.2 ms. Capture queue 9.7 ms (5 ms pump cadence), `rtp_dropped` 0 (was 5), `capture_overrun` 0. Sum **≈ 102 ms**. |
| `send-latency-legacy-2026-11-24T12-14-45-175Z.txt` | **The legacy capture buffer re-run on the L2b code** (`ZR_CAPTURE_PERIOD_MS=0`): granted 10.7 ms, capture queue 10.2 ms against 9.7 ms at the shipped 10 ms. Once the pump cadence is 5 ms the capture-period knob alone is inside run-to-run noise; SFU 0.033 ms, Chrome 50.6 ms, sum **≈ 108 ms**. |
| `send-latency-playout30-2026-11-24T12-19-11-132Z.txt` | **Negative result.** The SFU announced a **30 ms** playout-delay cap instead of 60 ms on forwarded audio; Chrome's `jitterBufferDelay/emitted` read **47.0 ms**, the same as 47.2 ms under 60 ms, so our cap does not bind below Chrome's own floor. The cap is back at 60 ms. |
| `send-latency-after-l2b-final-2026-11-24T12-43-13-417Z.txt` | **The final shipped default**, the first receipt to carry `dev_delay_p50_ms`/`dev_delay_p95_ms`. SFU residence p50 **0.035 ms** (p95 0.089, max 0.292), Chrome **37.8 ms**, `rtp_dropped` 0, `capture_overrun` 0. Sum of measured hops **≈ 99 ms**. |
| `send-latency-after-L2c-20ms-2026-11-24T14-35-06-716Z.txt` | **L2c, shipped 20 ms framing, after the audio-first loop change.** Chrome playout fell to **25.9 ms**; capture queue 9.8/46 ms, frame age 19.4/64 ms, SFU p50 0.040 ms, `rtp_dropped`/`capture_overrun` 0. The high `dev_delay_p50` (57.9 ms) is a sample of the bimodal RDPSource, not a regression. |
| `send-latency-after-L2c-10ms-2026-11-24T14-36-49-093Z.txt` | **L2c, opt-in 10 ms framing (run 1).** Frame age halves to 9.7 ms (max 26.7), but Chrome's playout buffer grows to **152.9 ms** — a net loss. |
| `send-latency-after-L2c-10ms-run2-2026-11-24T14-38-42-177Z.txt` | **L2c, opt-in 10 ms framing (run 2, reproducibility).** Chrome playout **247.9 ms**; `rtp_dropped`/`capture_overrun` still 0. The 10 ms regression is reproducible, so 20 ms stays the default. |
| `send-latency-after-thread-isolation-2026-11-24T16-43-45-162Z.txt` | **After the audio send thread split (Step 4 safety), run 1.** `capture_overrun` 0, `encode_errors` 0, `rtp_dropped` 0; capture queue 8.7/33 ms, frame age **19.6/29.0 ms** (max was 64 ms on L2c), encode 127 µs; SFU residence p50 0.034 ms, Chrome playout **46.9 ms**. The first run to carry `aec_dev_delay_ms=0.0` / `aec_est_delay_ms=183.5` from the F2 wiring. |
| `send-latency-after-thread-isolation-run2-2026-11-24T16-45-45-174Z.txt` | **Run 2 (reproducibility).** Same code: capture queue 8.6/33 ms, frame age 19.6/32.5 ms, `rtp_dropped`/`capture_overrun` 0, SFU p50 0.030 ms, Chrome playout **30.2 ms**. Against L2c's 25.9 ms the two runs bracket it; Chrome's buffer has read 26–248 ms across ten runs on this host, so neither is a regression. |
| `send-latency-under-video-2026-11-25T04-37-04-837Z.txt` | **Step 4e: audio under live video simulcast (`ZR_CAMERA=synthetic`).** Audio does not regress — capture queue 8.5/33 ms, frame age 20.9/43.2 ms, encode 0.32 ms, SFU p50 0.052 ms, Chrome playout 38.1 ms (sum ≈ 95 ms), and `capture_overrun`/`rtp_dropped`/`encode_errors` all **0**. Video: `q` encode 1.82 ms, `h` 4.13 ms, 33.33 ms budget, governor `full` (EMA 4.89 ms), 28 frames dropped from the bounded queue; client **2.455 cores**, **224.9 MiB** RSS; `aec_dev_delay_ms` now non-zero (480.3 ms) from the F2 fix. The 1610.7 ms `pli_to_keyframe_ms_max` is the startup first-picture PLI, not the steady-state switch (that bound is the `-Native` case). |
| `send-latency-before-video-55ba0d0-2026-11-25T14-40-09-923Z.txt` | **Defect 1 "before" — the clean `55ba0d0` release, unbounded video drain (`ZR_CAMERA=synthetic`).** Capture queue 8.3/**26** ms, frame age 20.5/**32.4** ms, encode 255 μs; Chrome playout 31.4 ms with **1** concealment event (120 samples, none silent) and `insertedSamplesForDeceleration` 490; `q`/`h` encode 0.80/2.07 ms, `queue_dropped` 16; 1.399 cores, 221.1 MiB. Pre-dates the `pli_ignored`/`pli_pending` counters. |
| `send-latency-after-video-58cdc09-2026-11-25T15-03-38-805Z.txt` | **Defect 1 "after", run 1 — `58cdc09`, drain bounded to two access units per pass.** Capture queue 8.4/**33** ms, frame age 20.5/**36.7** ms, encode 151 μs; Chrome playout 30.1 ms with **0** concealment events (0 samples) and `insertedSamplesForDeceleration` 528; `q`/`h` 0.77/2.00 ms, `queue_dropped` 16; 1.359 cores, 220.5 MiB. First send line to decompose `aec_dev_delay_ms` into `aec_cap_delay_ms` 24.7 + `aec_out_delay_ms` 301.0. |
| `send-latency-after-video-58cdc09-run2-2026-11-25T15-05-53-850Z.txt` | **Defect 1 "after", run 2 (reproducibility).** Capture queue 8.4/**33** ms, frame age 20.5/**33.0** ms, encode 115 μs; Chrome playout 16.1 ms with **1** concealment event (120 samples) and `insertedSamplesForDeceleration` 120; `q`/`h` 0.83/2.10 ms, `queue_dropped` 16; 1.499 cores, 220.3 MiB. |

**What the defect-1 pair does and does not show.** The manual check on `55ba0d0`
saw `capture_queue_ms_max` double to **66 ms** with audible crackle; neither
machine run here reproduces 66 ms — the three read 26 / 33 / 33 ms — and the
receiver's Chrome side concealed **1 event in 78 s** on the before run, **0** on
after-run 1 and **1** on after-run 2. A single concealment event per 78 s (≈ 2.5 ms
of audio) is inside this host's run-to-run noise and appears on either binary, so
the pair does **not** discriminate the fix; what it shows is that the bounded
drain regresses nothing (`capture_overrun`/`rtp_dropped`/`encode_errors` 0, hops
inside the no-video band). The deterministic evidence for the bound is the unit
test `a_video_burst_cannot_lengthen_an_audio_pass`, not these runs.

The ear round's 600–800 ms is the whole acoustic loop; the hops above sum to
**≈ 99 ms** on the final L2b run (the four after-L2b runs land in 99–108 ms). L2c
then audited the capture leg directly: `pactl` shows the `RDPSource` grants a
constant 10 ms `Source Latency` to cpal's ALSA→Pulse shim and to a direct `parec`
alike, the shim adds only ~0.19 ms, and `libpulse-dev` (which a direct-libpulse
path would need) is not installed. The 10 ms Opus framing, measured on the real
path, halves our own frame age but makes Chrome buffer 153–248 ms, so it is **not**
shipped. The rest — the Windows microphone → WSLg **RDP** input transport and the
Chrome → Windows speaker output — is **UNMEASURED**: no probe inside WSL can
timestamp either end, and the earlier "≈ 430–630 ms RDP" / "500–700 ms" figures
were arithmetic on the operator's ear estimate, which the analysis now states as
such. The operator's same-machine Chrome-to-Chrome control (~200–300 ms, no WSLg
microphone) against the native path (~0.5–0.7 s) is the evidence that the extra
time is in that unmeasured WSLg/RDP capture leg.

## Step 4 defect triage (2026-11-25): `step4-defect3-sink-latency-2026-11-25.txt`

`step4-defect3-sink-latency-2026-11-25.txt` is not a send-latency run but the raw
`pactl` and `tone` output behind Defect 3's `aec_dev_delay_ms ≈ 800 ms`: the WSLg
`RDPSink` buffered 578 692 µs then 582 301 µs five seconds later while the
client's own ring held 26 915 µs, so the reported delay is the sink's, not the
app's. A rebuilt `tone` run then read `backend errors 0 … stalls 27`, proving the
`snd_pcm_avail_delay` EIO is classified as a stall rather than a fault.

## Windows native bring-up (2026-11-26): `windows-native-2026-11-26.txt`

The first `cfg(windows)` product binary of this repository built and run on real
Windows under MSVC, instead of `cargo check`ed for the GNU target from WSL. Not a
benchmark: the raw commands and their literal output behind the status changes in
[`../desktop-manual-checklist.md`](../desktop-manual-checklist.md) §4.

| File | What it is |
|---|---|
| `windows-native-2026-11-26.txt` | **The bring-up, on `b9083dd`** (working tree with this pass's uncommitted Windows-port changes). `zoom-desktop.exe` (16.0 MB, both Windows features) builds under `vcvars64` and runs `--version`; the `audio_device` example opens the machine's real WASAPI devices at their own `48000 Hz, 2 ch, F32`, plays a tone with **0 underruns / 0 stalls / ~30.5–30.6 ms output delay** across two runs, and reads the microphone; and `camera_probe` opens a real camera through the **asynchronous** MF reader — negotiated **YUY2** at every size, `12–13/60` frames at VGA rising to a device-limited ~8 fps, picture a near-flat gray. The device path is proven; a joined meeting and a moving scene are not, and no NV12 device ran. |

## Windows loopback SFU flake (2026-11-26): `windows-loopback-dtls-2026-11-26.txt`

The diagnosis of the intermittent failure of `zoom-client-media`'s loopback SFU
suite (`tests/receive.rs`, six tests, single-threaded) on native Windows under MSVC,
found while the native port was being brought up. Not a benchmark. Headline: a
20-run A/B on one idle host gives **14/20 failing runs on `str0m-wincrypto`
against 5/20 on `str0m-rust-crypto`**, so the Windows provider is worse without
being the whole story — `rust-crypto` still fails a quarter of the runs. One captured
failure reaches ICE **Completed** and never DTLS-`Connected`, and the provider source
explains it: `str0m-wincrypto`'s handshake match has a fatal catch-all (any status
but `SEC_E_OK` / `SEC_I_*` sets a **permanent** `Failed`), and its `handle_timeout`
is a no-op, so a wedged handshake never retransmits or recovers. The receipt also
fixes a real leak (the SFU media thread never observed channel disconnection) and
records the **372-vs-400** byte video mode as diagnosed-in-rate but not explained.

## Windows native audio round (2026-11-26): `windows-native-audio-{2026-11-26,verify-2026-11-26,verify-final-2026-11-26,1a-after-20261126T172617}.txt`, `send-latency-native-*`

The diagnosis of a live meeting's continuous "xè xè" buzz and felt delay while the
native `zoom-desktop.exe` owned the real WASAPI microphone, and the change it
calls for. Not a benchmark. Headline: a local probe
(`crates/openroom-client-media/examples/capture_diag.rs`) on the product's own
`CpalCapture` drains the device ring on cadence with **0 dropped samples** and a
backlog never past **10 ms**, so the register/queue/downmix/Opus path is not the
fault; and the native in-meeting 1B run proves the meeting's
`capture_queue_ms_max=170` is **pre-connect startup** — the connected-only peak is
**20–30 ms** — so the send loop, not the device, lost a whole ring period.

| File | What it is |
|---|---|
| `windows-native-audio-2026-11-26.txt` | **The diagnosis, the change, and the 1B before/after.** The probe's literal 8 s output (stamp `20261126T162211`), what it rules out, the MMCSS "Pro Audio" registration the send thread gains (plus the startup-vs-runtime backlog split), and §5's native 1B A/B table. States plainly what is **not** proven: the harness reads clean in **both** trees, so the buzz is not shown fixed live and the delay is not shown to be a native regression. |
| `windows-native-audio-verify-2026-11-26.txt` | **This pass's clippy and test output, literal**, on `be37b58` + the pass's changes: `cargo clippy --all-targets -- -D warnings` for `zoom-client-media` and `zoom-desktop`, and `cargo test` for `zoom-media`, `zoom-client-media` and `zoom-desktop`, plus the F2 20-run A/B appendix. Each command's rc and counts are in the file. |
| `windows-native-audio-verify-final-2026-11-26.txt` | **The final clippy and test output, literal**, on the post-QA-fix tree: `cargo fmt --all -- --check` rc 0, clippy `-D warnings` rc 0 for both crates, and `cargo test` 12/12, **227/227**, **115/115**. |
| `windows-native-audio-1a-after-20261126T172617.txt` | **Phase 1A AFTER**, the same probe re-run on the post-fix build (stamp `20261126T172617`): full literal stdout, ring **0** drops, queue peak **10 ms**, **0** boundary tears at 480/960, encoder `195.5 μs/frame` this run (the earlier run measured 74.9). |
| `send-latency-native-before-2026-11-26T17-07-11-305Z.txt` | **The 1B BEFORE**, 130 s, pre-fix tree (changes stashed): the native client's `audio send` lines (no `capture_queue_ms_max_connected`/`dev_dropped` yet) and Chrome's playout deltas. |
| `send-latency-native-after-long-2026-11-26T16-58-16-819Z.txt` | **The 1B AFTER**, 130 s, with the MMCSS send loop: `capture_queue_ms_max=170` since open vs `capture_queue_ms_max_connected=20/30`, `dev_dropped=179456` flat across both minute lines, and Chrome's playout deltas. The 78 s first run is `send-latency-native-after-2026-11-26T16-53-54-423Z.txt`. |
| `send-latency-native-after2-2026-11-26T17-29-42-607Z.txt` | **The 1B AFTER re-run** on the post-fix build, 130 s: `capture_queue_ms_max=170` since open vs `capture_queue_ms_max_connected=30`, `dev_dropped=185216` flat across both minute lines, `encode_us_avg` 815.1/741.7 μs (the earlier "halving" did not reproduce), Chrome `concealmentEvents=0`, `packetsLost=0`. |
| `windows-native-audio-ns-2026-11-27.txt` | **Track 1A on the device**: `capture_diag 12` on the release build at `97dcb6d` + the NS/fade changes, real WASAPI mic, silent room. New `stage2b` (fade 500 ms + RNNoise): first 500 ms **-18.0 dB**, loudest 100 ms window **-43.3 dB** (pre -44.9 dBFS), RNNoise **702.7 μs/frame**, ring drops **0**. Silent-room measurement: it shows the noise floor, not voice, and is not an ear test. |

## Native consent gate on the packet probe (2026-11-28): `native-consent-probe-2026-11-28.txt`

The consent round-trip's own measurement probe. The full gate at `2f3353c` was
19/20, red only at `e2e-native`, where the two consent tests timed out at their
baseline "the tone is audible" -- not because the audio was gone (the client sent
`muted=0`, 2301 packets; `zoomd` logged `audio gate muted=false`) but because
`toneRms` read the decoded remote PCM through Web Audio, and this venue's analyser
returns digital silence (the sibling tone test logs `RMS 0.0000` on every poll and
defers to `getStats` for that reason). The cases now read the gate from `getStats`
`packetsReceived` growth (1.2 s window; `>10` = arriving, `<=3` = gated); the
roster assertions (`mic_muted` / `host_muted`) are unchanged.

| File | What it is |
|---|---|
| `native-consent-probe-2026-11-28.txt` | Two literal `-Native` runs on `2f3353c` + the fix: the tone test (its `getStats` energy/packets grow while its `waveform` probe reads `RMS 0.0000`), and the consent re-run (**2 passed**, allow + strict). States plainly what is **not** claimed: no acoustic result (packets, not PCM), and the committed `2f3353c` gate is red only at `e2e-native`. |

## Track 2A-1 screen-share codec (2026-11-28): `track2a1-screen-codec-2026-11-28.txt`

The screen-share encoder against the client's own decoder, on the content a camera
profile is worst at: razor-sharp near-black glyphs on a light grid, scrolled a few
rows a frame. `crates/openroom-client-media/examples/screen_codec_bench.rs` encodes both
screen tiers with `OpenH264Encoder::screen_encoder` (Cisco OpenH264,
`ScreenContentRealTime`, complexity High at 720p / Medium at 1080p, frame-skip off,
AdaptiveQuant/BackgroundDetection off, scene-cut detection on) and decodes every
access unit with `decode::OpenH264`; the receipt is a fresh `--release` run.
It is a probe, not a gate: the deterministic assertions live in
`tests/screen_codec.rs` (3 tests), this file is the measured numbers.

| File | What it is |
|---|---|
| `track2a1-screen-codec-2026-11-28.txt` | Tier numbers on this WSL2 host (x86_64, 16 threads): **1080p** 1920×1080 @3 Mbps / 24 fps — **180/180** frames encoded (**0** rate-skipped), **PSNR-Y 31.37 dB**, encode **24.7 ms/frame avg / 28.6 ms p95**, decode 2.3 / 2.6 ms, **34.1 fps wall**, **2374 kbps** achieved; **720p** 1280×720 @1.75 Mbps — 180/180 encoded, **35.68 dB**, encode **14.4 / 19.9 ms**, decode 1.1 / 1.5 ms, **60.7 fps wall**, 1194 kbps. `dims_preserved: true` on both, opening frame an IDR, forced mid-run keyframe recovered as an IDR at frame 90. **Changed from 2A-1b:** frame-skip is off, so neither tier drops a picture now (was 62/180 at 1080p, 50/180 at 720p — a visible stall mid-scroll); the thorough search lifts 720p by **+3.3 dB**, while 1080p stays on the real-time search (the thorough search left too little headroom under the 24 fps frame interval at 1080p) so its PSNR is 0.8 dB lower because the same bit budget now covers every frame instead of two thirds. Achieved bitrates (1.2–2.4 Mbps) sit inside the 1.5–4.0 Mbps budget. OpenH264 logs one informational note, `bEnableFrameSkip = 0, bitrate can't be controlled ... without enabling skip frame`, which is the price of never dropping a frame; the AdaptiveQuant/BackgroundDetection screen-content warnings are gone. **Not measured:** any display-capture path (the bench uses synthetic text) and any subjective sharpness — PSNR on synthetic text is a proxy, not the operator's eye. |

## Track 2A-1c gate (2026-11-28): `track2a1-gate-2026-11-28.txt`

The literal verification output the ledger's screen-share section cites, so its
`rc`/count figures have a receipt path. Same working tree as the screen-share
client halves (web capture + Stage, desktop receiver + Stage, the `app.rs` wiring
and the 2A-1c encoder revision), on top of `a9f2920`. Host: WSL2 (Linux,
`rustc 1.100.0`).

| File | What it is |
|---|---|
| `track2a1-gate-2026-11-28.txt` | `cargo fmt --all -- --check` → `fmt_rc=0`; `cargo clippy --workspace --all-targets -- -D warnings` → `clippy_rc=0`; `cargo test --workspace` → `test_rc=0` and **646 passed / 0 failed** in **both** `ZR_AUTH_MODE=anonymous` and `accounts`; plus the Windows MSVC-target clippy (`+1.100.0-x86_64-pc-windows-msvc --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings` under `vcvars64`) → `msvc_clippy_rc=0`. |


## Publisher bitrate: WSL NAT hop vs native loopback (2026-11-29): `bwe-native-ab-2026-11-29.txt`

The falsifier for the ~114 kbps `availableOutgoingBitrate` pin that
`.opencode/zr-cua-loop/iter-6/diag-media.md` records as Finding 5.1, and for the
low-resolution Stage frame in `iter-6/diag-visual.md` defect 1. One publisher, two
servers, the same 30 s sampling: the estimate medians at **114,400 bit/s** across
the WSL2 NAT hop and at **5.6-5.8 Mbit/s** on native loopback (three runs), with the
subscriber's screen decoding 320x180 versus the canvas's own 960x540. It is the
harness path, not `crates/` and not Chrome's controller. The native arm needed a
temporary `rust-crypto` provider because `wincrypto` cannot complete DTLS as the SFU
on Windows (8/8 attempts); that switch is reverted before any commit.

| File | What it is |
|---|---|
| `bwe-native-ab-2026-11-29.txt` | The A/B. WSL arm: `availableOutgoingBitrate` min = median **114,400** (max 187,646; exactly 114,400 on 19/30 samples, 28/30 inside 114-125 kbps), `ql=bandwidth` throughout, `q`/screen at `targetBitrate` 30,000 on 28/30 and `h` `null`, subscriber screen 320x180. Native arm (`rc1`/`rc2`/`rc3`, loopback): medians **5,740,571 / 5,750,666 / 5,613,538**, `ql=none` on 86/90 encoding-samples (the screen layer is `bandwidth` during the 4-sample ramp; q 187k, h 700k, screen 3.0 Mbps otherwise), subscriber screen 960x540 for 26/30 samples. ~50x. Records the `str0m-wincrypto` DTLS blocker (8/8 attempts reached ICE Completed, never `Event::MediaAdded`) and that the wedge bites when the native build is the DTLS **responder**, not the initiator. |

## Native SFU HD screen and survival across a late join (2026-11-30): `native-hd-survival-2026-11-30.txt`

The end-to-end confirmation that the native SFU can carry an HD screen. The
2026-11-29 record's "reverted before any commit" note no longer holds:
`crates/openroom-media/Cargo.toml` now ships str0m's `aws-lc-rs` on `cfg(windows)`
(ADR-0023 amendment, 2026-11-30); the `rust-crypto` switch the A/B used was the
first candidate but is dropped for RUSTSEC-2026-0387 (`crypto-bigint 0.5.5`). One
native `zoomd.exe` serves a 1280x720 screen from a browser `WebHost` to a
subscribe-only browser `WebViewer` and to the real native `zoom-desktop.exe`; the
viewer's screen is sampled through a third peer joining, leaving, and a
stop/re-share.

| File | What it is |
|---|---|
| `native-hd-survival-2026-11-30.txt` | Blocker 1: publisher `availableOutgoingBitrate` **6,366,000** bit/s (peak and median), screen encoding `targetBitrate` **3,000,000** (the pinned `f7f67dc` ceiling; `ql=bandwidth` on 20/20 is the ceiling, not the path), browser viewer decoded **1280x720 @ 20.1 fps**, native StageView **1280x720**, 674 pictures / 34 s = **19.8 fps**, screen slot `frozen_frames 0`. Blocker 2: viewer screen tile present at every sample (`w>=640`) across join (30 s), leave (6 s) and re-share (6 s) - **0 frozen seconds**; the only negative frame deltas are the subscriber rebuild's stats-counter resets (2 during join, 1 at leave). That is decode continuity, not stage visibility; the stage-tile layer (exactly one `.tile.screen`, the visible one decoded) is a separate assertion added to the same late-join test on 2026-11-30 after an empty placeholder tile was found covering the share. §2 is the `rust-crypto` measurement; the shipped `aws-lc-rs` build carries the same path, re-proven 7/7 by `web/e2e/screen.spec.ts` on the native server. Also records the `-NativeServer` venue fix: a loopback-only SDP answer left every Chrome client `Checking -> Disconnected`, so it now advertises the LAN address first and loopback second. |

## Step 2: an HD screen share beside two cameras on the native server (2026-11-30): `step2-hd-screen-2026-11-30.txt`

The Step 2 shape on the native `zoomd.exe`: a browser shares a 1920x1080 desktop
beside two 1280x720 browser cameras, and the real `zoom-desktop.exe` subscribes
with `ZR_CAMERA=fault:always` (camera `Lost -> Paused`, `frames=0`). Five arms
separate three causes. `before`: 184/764 screen units decoded = **4.6 fps**,
75.8% skipped, 218 frozen, 155 keyframe requests, native mostly 640x360. `after`
(the SFU holds every camera at the low layer while a share is delivered and adds
`screen_bps` to the subscriber budget) = **11.7 fps**, 45.0% skipped, floor
640x360. `varB` (add `maintain-resolution`, no cap) holds 1920x1080 but runs
**6.4 fps**, 78.4% skipped, 390 frozen: full resolution converts the 3 Mbit/s
ceiling into missing frames. `final` (a 1280x720 cap plus `maintain-resolution`)
holds 1280x720 at both ends for the whole window and still runs **10.6 fps**.
`final2` (`MAX_VIDEO_UNITS_PER_STEP` 1 -> 2) = **29.1 fps**, 5 units skipped
(0.4%), **0 frozen**, **4 keyframe requests** in 40 s, 1280x720 on host, viewer
and native, `ql=none` on 50/55 samples. The same window decoded both 320x180
camera slots at 20 fps each, which is why the per-step budget, not decode cost,
is the third cause. The Step 2 spec (`zr-cua-loop/step2-hd/step2-hd.spec.ts`,
archived under gitignored `.opencode/`; copy it to `web/e2e/` to run) asserts
nothing; the pass criterion is the media gate's decoded screen fps >= 15. Not
measured: a human legibility grade at 720p, the WSL2 venue, and sources other
than 1920x1080 (the cap is a formula in `screenScale`).

| File | What it is |
|---|---|
| `step2-hd-screen-2026-11-30.txt` | The five-arm record: topology, command, the screen-decoded / skipped / frozen / keyframe table, host-encode and native `dims=` resolution histograms per arm, the three source changes, the rejected 1080p arm, and the explicit list of what was not measured. |
| `step2-hd-probes-2026-11-30.json` | The five native `ZR_BUDGET_PROBE` JSONs verbatim, one per arm. `per_slot[].pictures / window_s` reproduces every fps quoted above; `skipped`, `frozen_frames`, `decode.keyframe_requests` and `decode.video.software.errors` are the rest of the table. Each probe's `commit` field holds the arm tag, not a git commit. |

## The `-Full` gate's HD steps move to the native venue (2026-12-02): `gate-venue-native-2026-12-02.txt`

The `-Full` gate at `0113cf7` was red in four steps from two causes. The two HD
browser steps were red on the WSL2 NAT venue: `web/e2e/ridswitch.spec.ts:81`
asserts the subscriber's **baseline** remote tile is `>= 1000` px before anything
is forced - an HD premise that cannot hold when the NAT hop pins the publisher's
`availableOutgoingBitrate` at ~114 kbps
([`bwe-native-ab-2026-11-29.txt`](bwe-native-ab-2026-11-29.txt)). At `0113cf7`
the **same client** fails the drill **0 of 3** on WSL NAT and passes **3 passed**
on native loopback, so the venue is the only variable between fail and pass; a
`git worktree` bisect of **`571e98e`** (the commit `docs/status-ledger.md`
records as `e2e-drill 3 passed`) also fails **0 of 3** on WSL, so the failure is
not new to that range. The camera simulcast layers carry the same parameters in
both trees (`q` 250 kbps / scale 4, `h` 700 kbps / scale 1; the file changed
substantially for the screen-share work, so it is not byte-identical). The two
steps now boot the native Windows `zoomd.exe`
(`scripts/e2e.ps1 -NativeServer`, no NAT hop); `-Audio`, `-Tls` and `-Native` stay
on WSL, so the NAT path is still exercised. `scripts/build-native-openroomd.ps1`
(new) builds the MSVC release exe under `vcvars64` and proves its embedded git SHA
is HEAD's (`binary-sha.sh` cannot see this exe - it is not under `$HOME`), and the
`-NativeServer` branch of `scripts/e2e.ps1` re-proves that SHA before it boots.
The gate's other red steps, `test-anon`/`test-accounts`, were a host-dependent
assertion in `crates/openroom-desktop/src/probe.rs` (a `frame_cpu_ms.len()` that is
`2` on Linux, `1` on Windows); the fix compares against the seeded length. The
whole `-Full` gate is then green (§4 of the receipt).

| File | What it is |
|---|---|
| `gate-venue-native-2026-12-02.txt` | The venue diagnosis and fix, plus the probe-assertion fix. Symptom: `e2e-plain` **48 passed, 1 failed** (the `ridswitch.spec.ts` baseline assert), `e2e-drill` **0 of 3**, and `test-anon`/`test-accounts` stopped at the probe test, all at `0113cf7`. Evidence: at `0113cf7` the same client fails the drill **0 of 3** on WSL NAT and passes **3 passed** on native loopback (venue the only variable), and the `571e98e` worktree also fails **0 of 3** on WSL; plus the NAT-pin attribution from the A/B. Fix: `scripts/gate.ps1` points `e2e-plain`/`e2e-drill` at `-NativeServer`, adds a `build-native` step (`scripts/build-native-openroomd.ps1`), and reports the venue in the receipt; `probe.rs` compares against the seeded length. Full `-Full` re-run: **verdict PASS**, every step rc=0, `test-anon`/`test-accounts` **714 passed** each, `e2e-plain` **49 passed**, `e2e-drill` **3 passed**, skip classes unchanged. |

## Windows display capture through WGC (2026-12-02): `screen-wgc-2026-12-02.txt`

The first device run of the desktop's Windows display-capture backend, the last
media-plane piece Track 2A was missing. `crates/openroom-client-media/src/screen_wgc.rs`
(feature `screen-wgc`) drives Windows Graphics Capture over D3D11 behind the
`Capture` seam: COM MTA, a BGRA device with a WARP fallback, the primary
monitor's `GraphicsCaptureItem`, a free-threaded frame pool, one STAGING copy and
one `Map` per frame, and the pure `src/screen.rs` converter (BGRA8 -> I420,
BT.601 limited range, 2x2 chroma average). On this host's 1920x1080 primary
display the probe pulled **29/30 frames** with pixel luma **16..235** across
**219 distinct values**, and the last luma plane, converted to a PNG outside the
repo, is the live desktop with readable text. MSVC clippy is rc=0 and the
converter's 5 unit tests passed on Linux at that commit. The backend is now wired to the
desktop's start-share path (SH13, under `ZR_SCREEN`), which was later run live
end to end through a real server with the synthetic source
([`screen-live-2026-12-02.txt`](screen-live-2026-12-02.txt)); WGC capture through
the wire, and the manual rows 21-24 (a person on a real display), stay
UNVERIFIED. This is a developer-run receipt, not a
gate artifact; the gate has no Windows runner, and its new `screen` step is a
compile check that skips when the mingw target or `dlltool` is absent.

| File | What it is |
|---|---|
| `screen-live-2026-12-02.txt` | The desktop's start-share path run live end to end through a real `zoomd`: the synthetic source claimed the presenter slot, a real Chrome decoded a `Screen`-tagged tile at 1920px, and a stop released the floor (inbound video frames 12 -> 0). Records what it does and does not prove (synthetic source, headless participant). |
| `screen-wgc-2026-12-02.txt` | The first device run of WGC screen capture: the MSVC clippy result, the probe output (1920x1080, 29/30 frames, luma 16..235 / 219 values), the converter's 5 tests, and an explicit list of what it does and does not prove (written before the start-share wiring: no send path, one monitor, no timing claim). |

## System audio on a share (2026-12-06): `w2-l6-system-audio-2026-12-06.txt`

A Windows product build can carry the machine's own speaker output with a
screen share. `crates/openroom-client-media/src/loopback_win.rs` (feature
`audio-device`, Windows only) opens a WASAPI **process-loopback** stream with
`PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE` on our own PID, so the
voices the client itself renders are never re-captured and echoed back; the
ungated `loopback.rs` holds the bounded lock-free SPSC ring, the gain-ramped
mixer with its sub-full-scale limiter, the downmix and the rate conversion, and
`send.rs` sums the result into the microphone frame after AEC3/RNNoise and
before the Opus encode. The desktop wires it to the share picker and a dock cue,
gated on `sharing && share_audio && supported && !host_muted`, with a 10 ms
fade and a 250 ms stop bound. The receipt carries the gate **PASS** (950/950 in
both auth modes), the `--features audio-device` test counts, and the MSVC
clippy result that caught a real `E0793` misaligned read in the packed mix
format. It also records, rather than waives, the three wall-clock desktop tests
that failed 3/318 once under load and then passed 5/5 each and 321/321 as a
suite. No live Windows run was made: rows 27-29 of
[`../../desktop-manual-checklist.md`](../../desktop-manual-checklist.md) stay
UNVERIFIED, and the gate's new `audio-device` step skips on this host (no
mingw target, no `dlltool`), leaving MSVC as the compile authority.

| File | What it is |
|---|---|
| `w2-l6-system-audio-2026-12-06.txt` | System audio on a share (WASAPI process loopback). The gate **PASS** receipt pointer (950/950 in both auth modes), the `--features audio-device` test counts (media lib **347**, send integration **2**, desktop **321**), the MSVC clippy results for both the backend and the product feature set (rc=0 each), and - recorded rather than waived - the three wall-clock desktop tests that failed 3/318 in the first `test-accounts` run and then passed 5/5 isolated each plus 321/321 as a suite. Names what it does not prove: **no live Windows run**, so manual rows 27-29 stay UNVERIFIED, and the gate's `audio-device` step skips on this host, leaving MSVC as the authority. |

## A host alone in a room it just created (2026-12-07): `w2-a-fix1-empty-roster-2026-12-07.txt`

`zoom-desktop`'s media worker returned `Err("nobody else is in the room yet")` when
the roster named only this client - always true for a host who had just created a
room - so the host could not enter, and `Event::Failed` was neither logged nor
drawn (`screens/meeting.rs` did not render `app.notice`). The subscriber's
publisher set is fixed at accept and the client does not renegotiate, so the
receive half is now deferred: the loop runs the seat, camera, microphone and dock
commands while alone, and `install_receive` builds the subscriber/pipeline the
moment a second participant appears; a failed build is retried on a 2 s timer,
and an immediate retry is taken only when the roster differs from the last failed
one (so presence churn cannot spin offers) - the decision is unit-tested in
`media.rs`. `App::new` seeds the welcome form from
`ZR_ROOM`/`ZR_NAME`, and the meeting draws `app.notice`. The receipt carries the
gate **PASS** (956/956 in both auth modes, all 13 steps rc=0) and the new e2e
regression test, whose second half has a guest join and open a seat so the host's
deferred subscriber comes up (a `Layout`). No live Windows run was made, so
nothing here is an operator result, and the guest publishes no media, so the
deferred subscriber is exercised without asserting a decoded frame.

| File | What it is |
|---|---|
| `w2-a-fix1-empty-roster-2026-12-07.txt` | Room entry when the host is alone (W2-A-FIX1). The gate **PASS** receipt pointer (956/956 in both auth modes, all 13 steps rc=0), the new e2e regression test `a_host_alone_in_its_own_room_enters_without_a_failure`, the five new `media::tests` for the deferred retry decision, the six clippy findings the first run raised in the new code, and what it does not prove: **no live Windows run**, and no media flows through the deferred subscriber (the e2e has the guest join and open a seat so the subscriber comes up, but the guest publishes nothing). |

## A camera-off peer froze on screen and PLI-stormed the SFU (2026-12-07): `fix-l1-camoff-pli-2026-12-07.txt`

A camera turned off left the far tile frozen on its last decoded frame and the
off publisher's counters climbing: +532 PLIs in 2.6 min while `camera=Off`, and
one keyframe finally answering a request that had been pending across the whole
gap (`pli_to_keyframe_ms_max=163006.4`). Four layers each kept it alive. The
desktop publisher never reported its own `camera_off` - the only client-side
`MediaState` echoed the room's last word - so `RosterEntry.camera_off` stayed
false and both renderers kept drawing the last decode; the SFU's 300 ms
`retry_keyframes` re-asks and its inactive-rid guard is bypassed exactly when a
publisher looks fully idle, which a camera-off publisher always does; and the
sender armed a `pending_pli` before its camera-state branch, so the off gap was
billed as request-to-IDR latency. The fix makes the client the authority on its
own camera (one `MediaState` carries both flags), adds a self-view stop epoch so
a pre-stop frame cannot republish, purges a peer's camera slot when the roster
says off, hides the web tile's `<video>` behind a `.cam-off` class, adds a
camera gate at the SFU's single PLI choke point, and counts an off-window request
as ignored while forcing one IDR on resume, and reports the supervisor's own
device transitions so a camera lost mid-meeting or recovered reaches the room,
and reports a camera-less build as off rather than a phantom on.
The receipt carries the gate
**PASS** (966/966 in both auth modes, all 13 steps rc=0) and the tests that pin each half, including
a new e2e that proves the room records the desktop client's camera as off. No
live Windows run was made, and the default gate is Rust-only, so the web tile
spec was not executed in this round.

| File | What it is |
|---|---|
| `fix-l1-camoff-pli-2026-12-07.txt` | Camera-off frozen frame + PLI storm + 163 s resume latency (FIX-L1). The gate **PASS** receipt pointer (966/966 in both auth modes, all 13 steps rc=0), the four fixed layers, the eleven review-round fixes (mic-neutral camera reports, one camera-control helper for both entry points, a join seed that yields to `Joined`, the supervisor's device transitions reported on the wire, preview lock ordering, closed PLI accounting, a relay count that cannot exceed the requests, the dead `camera_off` mirror removed, the relay-path gate test, and the `CameraReports` trait that gives the shared `apply_camera_control` a test, and a device-less report that keeps a camera-less build off `on`), the tests added or rewritten for this fix (`a_camera_less_host_reports_its_camera_off_to_the_room`, `a_frame_the_camera_stop_retired_is_not_republished`, `a_keyframe_request_across_camera_off_is_ignored_and_the_resume_sends_an_idr`, `the_camera_purge_drops_only_a_peer_the_roster_reports_off`, `the_outbox_reports_the_local_camera_state_with_the_mic`, `a_seed_cannot_override_the_mic_state_the_room_has_stated`, `a_camera_toggle_reports_the_flag_and_retires_the_self_view`, `a_device_loss_and_recovery_reach_the_room_once_each`, `an_off_camera_is_not_retried_for_a_keyframe_until_the_gate_is_cleared`, `a_camera_pli_is_gated_while_the_room_reports_the_camera_off` and the other two `enforcement.rs` cases), and the two vacuous tests caught and removed. Names what it does not prove: **no live Windows run**, so the frozen tile and the `163006.4` ms number stay pre-fix evidence. |

## The camera self-view is choppy and the device is the cap (2026-12-07): `fix-l2-camframe-2026-12-07.txt`

A live Windows run showed the operator's own camera as "delayed / very choppy" on
loopback, while the desktop was sending 155 frames in the first 10 s (15.5 fps with the
camera's warm-up, then a steady 16.6-16.7) and the
keyframe counter climbed 35 -> 114. Three explanations were tested. The RTP clock
is elapsed-time (`video.rs:547` -> `publish.rs:346` -> str0m's 90 kHz rebase), so
the fixed `+3000`-tick drift does not exist: the delta is 5400 at this camera's
60 ms gap and 2970 at 33 ms. The keyframes are not a storm either - the only real
one is the camera-off storm FIX-L1 already fixed, and after the resume the
publisher answers one keyframe per ~6.8 s (below its own 3.6 s IDR cadence) with
`94 = 79 + 15 + 0 + 0` closing exactly. What is left is the device, and it is
measurable from the tree now: `camera_probe` gained a cadence phase because its
fixed-33 ms loop reports a 60 ms device as "50% pull success" rather than as
16.67 fps. On the real device the same camera delivers **31.14 fps at 640x360**
(the size the product asks for) and **10.15 fps at 1280x720**, then settles to
**16.67 fps after ~20 s** of continuous delivery - and an 8 ms retry on a missed
tick recovers no extra frames once it has, so the pull loop is tracking the device rather
than capping it. The one candidate change, camera frame-skip off, was implemented
and then **rejected on measurement**: OpenH264 warns that a bitrate cannot be
controlled without the skip, and a full-motion 320x180 source spends **3990 kbps
against a 180 kbps target** (640x360: 16127 against 600); all six modes in the locked
openh264 were measured under this exact config and none does both (`Quality`
3983/16093, `Timestamp` 3983/16097, `RC_OFF_MODE` 9543/38103, and the post-skip mode
fails on the first picture while buffer mode fails after 11), so "never drop a picture" means "ignore the
budget" and the 180 kbps always-on layer would become a ~4 Mbps one. Nothing
behavioural ships; the two tests, one production no-op extraction and one probe
phase pin what was learned.

| File | What it is |
|---|---|
| `fix-l2-camframe-2026-12-07.txt` | Choppy self-view (FIX-L2), diagnosed and closed without a behaviour change. The disproved RTP fixed-step theory (5400/2970 ticks, elapsed time, not accumulation) and the disproved keyframe storm (`94 = 79 + 15 + 0 + 0` after FIX-L1's camera-off storm, one keyframe per ~6.8 s, below the natural 3.6 s IDR cadence; a forced IDR can never be skipped, so the skip flag cannot move that counter), the device cadence measured on the real hardware (31.14 fps cold at 640x360, 10.15 at 1280x720, settling to 16.67 after ~20 s, with an interleaved 3x10 s A/B showing a bounded retry recovers no extra frames once the device has settled), and the rejected camera `.skip_frames(false)`, measured across **all six** rate-control modes under the shipped config (3990/16127 kbps with the skip off against 253/918 with it on; `Quality` 3983/16093, `Timestamp` 3983/16097, `RC_OFF_MODE` 9543/38103, and the post-skip mode fails on the first picture while buffer mode fails after 11 - no mode does both). The gate ran four times - one red on the first draft (a load-sensitive `gap < 60 ms` assertion, recorded in the receipt) then three green: pre-review, after the round-1 fixes, and after the round-2 fixes. The one on disk is the final run at 581.6 s, 968/968 in both auth modes, all 13 steps rc=0 - two above FIX-L1's 966, exactly the two tests this task adds. Carries the two tests it ships (`the_video_clock_follows_the_wall_clock_not_the_frame_count` and `the_camera_profile_spends_pictures_to_keep_its_budget`) and the `camera_probe` cadence phase. Names what it does not prove: **why** the device settles at 16.67 fps (its own exposure/power behaviour or its USB pipeline - a camera setting, not a patch), and that the screen arm's pre-existing skip-off cost was not re-measured. |

## The fullscreen Stage froze because the shared window was occluded, not because DX12 stalled (2026-12-08): `fix-l3-fullscreen-occlusion-2026-12-08.txt`

A live Windows run froze the shared picture when the operator pressed the in-app
**Fullscreen** button on a locally-shared screen while the sharing Chrome window
kept playing; leaving fullscreen resumed it. It was reported as a possible
DX12 / wgpu / iced presentation stall. A temporary `diag:`-instrumented build
ruled that out. Through both long fullscreen holds the presenter kept drawing at the
display rate - `view=prepare=render=presented=288` every 2 s, 288 ~= 144 fps -
while the captured picture alone stopped advancing: `frames=0` with
`last_frame_seq` pinned at `249` for 40 s (hold 1, 21 records) and at `592` for
22 s (hold 2, 12 records). The instant the shared window was un-occluded the frames resumed
**while still fullscreen**, `+46` frames in one 2 s interval (`249 -> 254 ->
300`). On a single monitor entering fullscreen sizes `zoom-desktop` to the whole
display and occludes the locally-shared Chrome window behind it; Chromium's
Windows `NativeWindowOcclusionTracker` stops painting an occluded window, so
Windows Graphics Capture delivers no new frames. The stall is upstream of the
client; nothing behavioural ships. The instrumentation was reverted to clean
`91730e9`, and the run's send counters also confirm the FIX-L1 camera-off
behaviour: `pli_requests=0 pli_suppressed=0` with `camera=Off` across the whole
run.

| File | What it is |
|---|---|
| `fix-l3-fullscreen-occlusion-2026-12-08.txt` | Fullscreen Stage freeze (FIX-L3), diagnosed as capture-source occlusion and closed with **no behaviour change**. Read from the operator's live log (.opencode/zr-cua-loop/phase2a2-dx12/logs/rtx4050-diag.log), the instrument's `diag: 2s display pipeline` records split the three hypotheses in one run: our own `view/prepare/render/presented` counters never stopped (288 every 2 s = 144 fps through both long holds) so presentation/composition is healthy; only the captured `frames`/`last_frame_seq` stopped (249 pinned 40 s = 21 records, 592 pinned 22 s = 12 records) and resumed the moment the source window was un-occluded while still fullscreen (+46 frames at `23:07:17`). Verdict: on one monitor fullscreen occludes the locally-shared Chrome window, Chromium's `NativeWindowOcclusionTracker` pauses painting it, and WGC gets 0 new frames - upstream of the client. Corroboration: `pli_requests=0 pli_suppressed=0 camera=Off` throughout. Names what it does not prove: the mechanism is inferred from the correlation plus Chromium's documented occlusion behaviour (the log cannot see inside Chromium), the run had one monitor so the multi-monitor case is unexercised, and the instrumented build is not the shipped one. |

## A denied camera left the web Share screen control dead, and the dock's Invite glyph read as Share screen (2026-12-08): `fix-l4-web-screen-2026-12-08.txt`

A live browser test at `http://localhost:8080` joined as view-only (the room said
`No local capture (NotAllowedError: Permission denied)`) and could not share a
screen. The audit found the cause in the shell: `#b-screen` was disabled whenever
`media.getLocalStream() === null` (`web/src/screens/room.ts:722`), so a **denied
camera** - a permission unrelated to `getDisplayMedia` - silently killed screen
sharing. The same audit found the dock's **Invite** button (`#b-share`) drew the
monitor-with-up-arrow glyph, so the button that shares a screen and the button that
invites read backwards. The fix drops the camera term from the disable rule (keeping
only the honest blocks - no `getDisplayMedia`, another presenter, a `host_only`
guest - and using the reason as the tooltip), lets `publishScreen`/`buildPublisher`
send the SFU's camera+screen+audio shape with the camera and audio m-lines carrying
no track, and swaps the glyphs so `#b-screen` is the share-screen icon and
`#b-share` is a person. No Rust file changed: the SFU's publisher path does no
track/m-line validation, and a silent camera mid is the ordinary camera-off case.
Proven by the native-venue web suite - 10 passed, real headless Chrome - with a
negative proof for each new assertion (each revert fails exactly its target, then
the suite passes restored).

| File | What it is |
|---|---|
| `fix-l4-web-screen-2026-12-08.txt` | Denied-camera screen share + dock icon (FIX-L4). `web/`-only. Audit of every dock/header control with its disabled condition; root cause `web/src/screens/room.ts:722` (`getLocalStream() === null`) and `#b-share` drawing `ICONS.share`; fix decouples screen share from `getUserMedia`, emits a trackless camera/audio m-line (SFU research: no Rust change needed), and disambiguates the icons (removing the now-dead `screenOff` glyph), and shows a not-yet-seated seat the neutral start label. Evidence: `npm run typecheck` rc=0, `scripts/e2e.ps1 -NativeServer -Spec screen.spec.ts` **10 passed** (new `screen.spec.ts:712` and `:816`), negative proofs (each revert fails exactly its target): reverting the `stopScreenPublish` guard fails `screen.spec.ts:781` (a publisher survives), disabling the busy branch fails `screen.spec.ts:756` (`toBeDisabled()` received `enabled`), and disabling the `shareUnsupported` branch while removing the `#b-copy` `data-i18n-title` is **2 failed** (the header tooltip received `""` at `:736`, the no-API case `toBeDisabled()` received `enabled`), then **10 passed** restored, catalogs 196 keys. Names what it does not prove: no live operator re-test, and the dock's horizontal scroll is kept (prototype behaviour, a non-defect). |

## A hot-unplugged microphone stayed dead and a fallen-back switch ticked the wrong device (2026-12-08): `fix-l5-mic-apartment-2026-12-08.txt`

The live run at `32c8ee6` opened the microphone's specific device at meeting start; a
hot-unplug killed it for the rest of the meeting, because the reopen on the system default
failed with `default input config: Failed to get audio client: Cannot change thread mode
after it is set. (os error -2147417850)` (`RPC_E_CHANGED_MODE`, `0x80010106`) - and the
dock kept ticking the removed device, because the switch committed the pick it asked for
rather than the one it landed on.

Two defects. **The apartment:** cpal 0.18.2 opens the OS-default endpoint through
`ActivateAudioInterfaceAsync` (only the `Specific` arm uses `IMMDevice::Activate`), and
its default-device notification callbacks make a Windows pool thread STA; once the process
also holds an MTA (the camera/screen/loopback guards), that default activation returns
`RPC_E_CHANGED_MODE` while a specific device keeps working - upstream `RustAudio/cpal#1402`.
`device.rs` now resolves `DeviceSelection::Default` to the current default's id and reopens
it through `device_by_id` (a specific `IMMDevice`) for input, output and both `describe()`s,
so every product open avoids the async path and cpal's `DefaultDeviceMonitor` (the poisoner);
`Default` is still re-resolved on every open. **The report:** `switch_with` now returns
`Switched { device, effective, fallback }`, every caller commits `effective`, and
`Event::DeviceNotice` carries the selection in force, which `app.rs` commits to
`mic_device`/`speaker_device` (both `on_lobby` and `on_media`) so a fallback moves the modal's
tick to the System default row - and a swap the send path (or the speaker mixer) **refuses**
reports the previous device it kept open, not the pick that failed.

| File | What it is |
|---|---|
| `fix-l5-mic-apartment-2026-12-08.txt` | Hot-unplugged mic + false fallback tick (FIX-L5). Rust (`zoom-client-media` + `zoom-desktop`). Root cause is upstream `RustAudio/cpal#1402`: cpal 0.18.2 opens the OS-default device via `ActivateAudioInterfaceAsync` (`cpal/src/host/wasapi/device.rs:571-593`) and its `DefaultDeviceMonitor` callbacks STA a Windows pool thread (`stream.rs:139-181`, `com.rs:18`), so with a process MTA (camera `camera_mf.rs:260`, screen `screen_wgc.rs:389`, loopback `loopback_win.rs:75`) the default activation returns `RPC_E_CHANGED_MODE` while a specific `IMMDevice::Activate` keeps working. Fix: `device.rs` `resolve_default` (`:361`) resolves `Default` -> current default id -> `device_by_id`, used by `input_device_for`/`output_device_for` (`:375`/`:394`, arms `:378`/`:397`) and both `describe()`s (`:1054`/`:1229`); `Default` is still re-resolved every open. Second defect: `switch_with` (`media.rs:321`) returns `Switched { device, effective, fallback }` (`:307`), callers commit `effective`, and `Event::DeviceNotice` (`:2340`) gains `selection` which `app.rs` (`on_lobby` `:1445-1446`, `on_media` `:1637-1638`) commits to `mic_device`/`speaker_device` so a fallback moves the tick, and a refused swap carries the previous device (`media.rs:423-428`, speaker `:3216-3224`). Evidence: `cargo fmt --check` rc=0; `cargo clippy --all-targets --features audio-device,camera-mf,screen-wgc --target x86_64-pc-windows-msvc -- -D warnings` rc=0 both crates (the four-element `build_publisher` return is now the named `BuiltPublisher` struct, `media.rs:2056`, clearing a `clippy::type_complexity`); MSVC tests pass with the exact commands and counts in the receipt (media `--lib` `a_default_pick`: 2 passed / 347 filtered; desktop `a_mic_fallback_notice_commits`, `a_speaker_fallback_notice_commits` and `a_lobby_notice_commits`: 1 passed / 341 filtered each - `zoom-desktop` is a bin crate, no `--lib`); five red-on-revert proofs (each fails exactly its target; committed assertion line, then the reverted-tree panic line): restoring `host.default_input_device()` fails the input `assert!` `device.rs:1873` (panic `:1874`), removing the send-pass commit fails `media.rs:5499` (panic `:5497`), the `on_media` mic/speaker arms fail `app.rs:3136`/`:3165`, and the two `on_lobby` arms fail `app.rs:2447` (`mic-gone`) and `app.rs:2461` (`spk-gone`), all with `left: Specific(DeviceId(...)), right: Default`. Names what it does not prove: no live hot-unplug run; the poisoning is not reproducible in isolation (the test asserts the handle-kind invariant, not the raw error, and fails rather than passing when no default endpoint exists); cpal #1402 is open, so this is a mitigation; the refused-swap `Some(current)`/`Some(speaker_sel)` notices are not unit-test reachable, so that branch is read-and-reasoned, not red-on-revert proven; and a `Default` capture no longer watches a live default change - it re-resolves on the next open (cpal reports that change as `StreamInvalidated`, which the client already did not latch). |
