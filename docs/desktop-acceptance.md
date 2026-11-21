# Desktop acceptance — three hours, twenty participants

The long-meeting target: does the native client survive a real three-hour
meeting at twenty participants without leaking, drifting, stalling or losing the
session, and does its audio stay clean? Every other measurement in this project
is minutes long; this is the one that has to be hours, and it is the one whose
numbers are only meaningful if nothing interrupts the clock.

**Status: not yet run.** This file is the protocol, with the instrumentation that
exists today. The results section at the end is empty on purpose — a template
filled in before the run is a claim, not a measurement. `docs/perf/m2-closure.md`
says which parts of the milestone this blocks.

## What is being accepted

| # | Criterion | Threshold | Where the number comes from |
|---|---|---|---|
| 1 | No crash and no session loss | zero | the client's exit code, its log, and the plugin's own socket state; the run is only valid if the process is still the one that started |
| 2 | RSS does not climb | slope over the **last half** ≤ **1 MB/h**, after the fill phase | the sampled `VmRSS` series (§3), fit by least squares over the last half only |
| 3 | CPU is stable | no upward trend; the last five minutes within the first five minutes' p95 | the same series, `utime + stime` per sample |
| 4 | Audio stays clean | **audible dropouts ≤ 2 per participant-hour after the first minute** (the wired bound, below). The **raw path underruns** counter and forced skips are kept as **diagnostics** with the old ≤ 2/participant-hour target marked "raw" — PLC conceals most raw underruns, so they are reported, not gated | the audible-dropout detector on the sink-monitor capture (§4), plus the mixer's and the device's counters via the probe (§2) and the client log |
| 4a | App-side latency, **measured** | `mouth_to_ear_ms` **p95 ≤ 250 ms**, with its stage breakdown (arrival → jitter → resampler → mixer → device ring). The **sink latency from `pactl` is reported separately** and never added into the app number — it is the host's leg, not ours | the client's `audio path` line (§2) and `pactl`, sampled during the run |
| 4b | Ear test on a **native Windows audio device** | **UNVERIFIED** — no venue on this host; whatever the app-side 4a says, the ear cannot be taken here, and the residual delay is host-side (PulseAudio's sink buffer plus the untraced WSLg/RDP transport), **unattributed in split**, not the app's | `audio-listening-checklist.md` §3a, by ear |
| 5 | Nothing grows without bound | queues bounded (mixer `dropped`/`starved` flat after the fill phase); log size bounded; GPU memory bounded | the probe's `media` block, the log file's size, and `VmRSS` as the proxy on a software renderer (§5) |
| 6 | The run was a run | no sleep, no clock jump, nothing else on the machine | the validity gate in §4 — a violated gate marks the run **INVALID** and no verdict is given |

Criteria 2, 3 and 5 are the ones that need hours. Criterion 1 is the one that
usually fails first, and criterion 4 is the one that fails *quietly*.

Criterion 4's latency is split deliberately: **4a** is what the app's own code
does from RTP arrival to the device ring, and **4b** is the ear on a machine with
a real speaker. They are not the same test and must not be merged — on this host
4a can pass while 4b cannot even be run, because the host-side residual the ear
hears (≈0.6–1.0 s, and it moves with the Pulse sink request) sits outside the app,
which neither owns nor can measure from inside. `pactl` reports the sink's own leg
separately (§2), but the split between PulseAudio's buffer and the WSLg/RDP
transport is **unattributed** — the earlier "~0.8 s is WSLg's RDP leg" reading is
withdrawn ([`perf/desktop-budgets.md`](perf/desktop-budgets.md) §"The ear
re-test").

## 3a. The two audio counters, defined

Criterion 4 gates **audible dropouts**; the raw underrun counter stays a
diagnostic. The two are different measurements and must not be conflated:

- **Raw path underruns** — the jitter buffer asked for a block it did not have.
  This is the client log's `path_underruns` (and the probe's per-slot audio
  object). PLC conceals a short loss, so the ear often hears nothing: on this host
  the sweep measured **615–2280 raw underruns/h** (585–1665/h on the post-fix
  re-run) while the operator heard clean audio at 6–15 per five minutes. The old ≤ 2/participant-hour-after-minute-1
  target is kept **and marked "raw"**: it is reported, not used as the wired bar.
- **Audible dropouts** — a **silence gap or discontinuity longer than 10 ms**
  inside the continuous test signal, found on the **sink-monitor capture** by
  `scripts/audio-dropout-scan.py` (a run of samples below the signal's own floor,
  or a sample-to-sample step above the click threshold, each ≥ 10 ms after
  merging). Reported **per hour after minute 1**; the proposed acceptance bound is
  **≤ 2 audible dropouts/hour**. The 10 ms threshold is deliberate: one 20 ms
  Opus packet concealed by PLC is under the ear's notice, and anything that
  survives PLC shows up here as a gap or a click. **On this host the drill does
  not meet it**: three 30-minute loopback runs measured **187–364 audible
  dropouts/h**, dominated by 11–22 ms gaps, and the two clean runs after the
  phase fix measured **201.6/h and 203.7/h** — see
  [`perf/desktop-budgets.md`](perf/desktop-budgets.md#the-mix-drill-device-xruns-and-audible-dropouts).
  It is reported as a miss, not a green number.
- **The click test** — a **discontinuity above 0.30× the local signal envelope**
  (not an absolute %FS threshold). This replaced the old 25 % FS absolute step: a
  summed-tone signal's own steps can exceed 100 % FS, so an absolute threshold
  both missed real clicks in a loud mix and flagged the signal's own sum. The
  detector now measures the deviation from the signal's *local* envelope, so it
  is independent of how loud the signal happens to be at that instant. A clean
  marker is a 1 kHz burst at 0.5 FS, whose own largest step is
  ~`2π·1000/48000·16383 ≈ 2144` — well under the relative threshold — so a
  passing capture has margin; a failed fade at **stream start, device start, or
  after a resync** is a full-scale discontinuity and trips it. `--selftest` runs
  the controls the detector needs to be trusted: **NEGATIVE** (the offline render
  at the drill's **20 publishers** through the same detector → 0 events, worst
  step 0.08× the local envelope) and **POSITIVE** (known 5/11/22/50 ms gaps and a
  one-frame drop, each detected at its true size, plus a one-sample full-scale
  jump). Because the render's own summed steps sit at 0.08× envelope, the
  **0.79–0.82×** step seen on the two clean captures is a real discontinuity, not
  the mix: the relative test can tell them apart where the old absolute 25 %FS
  threshold could not. Both `scripts/audio-dropout-scan.py` (continuous signals) and
  `scripts/audio-latency-run.sh analyze` (marker drills) print it, and
  `gate.ps1`/`gate.sh` run the selftest, so the same calibrated detector covers
  both.

## 1. The run

Three processes, all inside WSL, on the loopback:

- `zoomd`, with the instrument config (`scripts/desktop-meeting-run.sh` generates
  it: accounts in memory, rate limits off, `max_room_participants = 64`);
- **nineteen publishers** replaying real encoded H.264 (simulcast `q`+`h`) and
  Opus — `spikes/s6-load` — so the room holds **twenty participants counting the
  client**;
- **the native client** as a receiver: it holds a seat, subscribes to all
  nineteen, decodes in software, renders and mixes.

```bash
bash scripts/desktop-meeting-run.sh build
bash scripts/desktop-meeting-run.sh run /tmp/acceptance-probe.json 11600 acceptance 19 10800
```

`run`'s arguments are `<probe-path> <timeout-s> <commit> <peers> <window-s>`.
`10800` is three hours; `11600` is the timeout, so a hung client is killed and
reported instead of sitting there. The publishers are asked for `window + 120`
seconds, so they are still sending when the client stops.

**One run at a time.** A `cargo build` beside a run moved a p95 by 6 ms in M1;
across three hours it would make criterion 3 say nothing. Nothing else on the
machine, and nothing on the Windows side doing audio work (that path shares the
RDP audio channel the client's speaker uses).

## 2. What the client already reports

The probe is `crates/zoom-desktop/src/probe.rs`, written when
`ZR_BUDGET_PROBE` names a path; the contract is in
[`perf/desktop-budgets.md`](perf/desktop-budgets.md) §"Probe contract". For this
acceptance the relevant parts are:

- `media.mix` — `frames_mixed`, `starved_frames`, `dropped_frames`,
  `clipped_samples`. `dropped` is the latency bound being enforced (a stream
  outrunning the device); it should be flat, not growing.
- `media.decode` — the decode report: units, frames, errors, `gaps`,
  `keyframe_requests`, `hardware_share`.
- `media.per_slot[]` — per participant: `offered`, `skipped`, `skipped_gops`,
  `frozen_frames`. `frozen_frames` is the one to watch for criterion 5: a tile
  that keeps showing a stale picture while content arrives is the visible form of
  a governor that has gone too far, or of a decoder that has stopped.
- `cpu_threads` — the window's CPU split by thread, which is how a leak in one
  worker (rather than in the process) is attributed.

The probe writes **one** object, at the end of its window, and `rss_kb` holds a
*maximum* over that window. That is not enough for a slope, which is why §3
samples from outside.

## 3. The series (this is what criteria 2, 3 and 5 are judged on)

Two samples a minute, taken by a loop that reads `/proc` — it does not touch the
client and needs no cooperation from it:

```bash
# Outside the client's window; run it for the whole three hours.
client_pid=$(pgrep -f 'zoomrs-target/release/zoom-desktop' | head -1)
out=/tmp/acceptance-series.jsonl
{
  while kill -0 "$client_pid" 2>/dev/null; do
    rss=$(awk '/^VmRSS:/{print $2}' "/proc/$client_pid/status" 2>/dev/null)
    stat=$(cat "/proc/$client_pid/stat" 2>/dev/null)
    mon=$(awk '{print $1}' /proc/uptime)          # CLOCK_MONOTONIC, seconds
    wall=$(date +%s)
    [ -n "$rss" ] && printf '{"mono":%s,"wall":%s,"rss_kb":%s,"stat":"%s"}\n' \
        "$mon" "$wall" "$rss" "$stat" >> "$out"
    sleep 30
  done
} &
```

`mono` and `wall` are both recorded **because they disagree when the machine
sleeps**: a suspend stops `CLOCK_MONOTONIC` on some platforms and jumps the wall
clock on all of them, and a series that kept only one of the two could not tell a
sleep from a stall. Thirty seconds is fine-grained enough for the last-half fit
(a 3-hour run is 360 rows) and cheap enough to be invisible.

`stat`'s fields 14 and 15 are `utime + stime` in clock ticks (100 Hz on every
Linux this runs on), which is the per-sample CPU.

## 4. Validity — checked before any verdict

| Gate | Test | If it fails |
|---|---|---|
| No sleep / suspend | no gap between consecutive `mono` samples longer than **90 s** (3× the period) | **INVALID**: list every gap and give no verdict. A fit across a hole is a fit of a different experiment. |
| No clock jump | `mono` and `wall` deltas agree within 2 s over the run | **INVALID**: the wall clock moved without the machine working (an NTP step, a resume) |
| Nothing else on the machine | the run started with no `cargo`, no browser, no second `zoom-desktop` | **INVALID** unless the operator records the exception and why in the results block |
| The client is the original process | the `client_pid` at the end is the one from the start, and the exit code is 0 | **FAILED**, not invalid: a restart is the failure criterion 1 tests for |

The first two gates are mechanical and should be run before looking at any
number. The third is the operator's, and it is the one that gets waived "just
this once" — which is why it is written down as a gate rather than a note.

## 5. What the instrumentation can and cannot see

Honesty about the instrument, before the numbers:

- **GPU memory is not measured.** There is no field for it. On this host the
  renderer is software (lavapipe) or Mesa's D3D12 path, and the client's GPU
  allocations are Vulkan buffers in the client's own address space, so `VmRSS` is
  a *proxy*: a leak there shows up as RSS growth. On a machine with a real
  discrete GPU, RSS would **not** be a proxy, and this criterion would need
  `nvidia-smi`/`amdgpu` numbers the probe does not collect. Stated as a gap.
- **Log growth is measured by the file, not by the app.** `wc -c` on
  `~/.../client.log` (or wherever stderr was sent) at the start, middle and end.
  A client that logs per frame would show it here and nowhere else; a bounded one
  grows in steps (joins, errors) and not linearly.
- **Audio glitches are counted, and the audible ones are detected on the capture.**
  Raw underruns and forced skips are counters; the wired half of criterion 4 is
  the **audible-dropout detector** on the sink-monitor capture (§3a), and the ear
  is still [`audio-listening-checklist.md`](audio-listening-checklist.md). Do not
  claim 4 from counters alone if the run also has to sound right. The steady,
  repeatable form is `scripts/audio-mix-drill.sh` (20 synthetic publishers, 30
  minutes): it captures the sink monitor beside the device counters and prints
  both the per-hour audible-dropout rate and the per-minute **xrun histogram**
  after the first minute — the two things the order's clean-evidence item asks for
  without the three-hour window.
- **"No session loss" is two-sided.** The client's exit code and log say the
  client kept its seat; `zoomd`'s log says the server never lost it. Both are
  read, because a client that reconnects silently would pass a one-sided check.

## 6. Analysis

- **RSS slope (criterion 2):** least squares over the **last half** of the rows
  whose `rss_kb` is non-zero, in MB/h. The last half is used because the first
  minutes are the fill phase — texture uploads, decoder allocation, the roster —
  and a slope computed across the fill phase is a slope of the fill phase. The
  gate is on the last half because it cannot contain the fill phase.
- **CPU (criterion 3):** per-sample cores from consecutive `utime + stime`,
  reported as mean, p95 and peak, plus the first five minutes against the last
  five. A stall is a sample pair where the counters did not advance at all.
- **Queues (criterion 5):** the probe's `dropped_frames` and `starved_frames` at
  the end, against the same fields in any earlier run of the same size. Growth is
  the failure, not the level: a mixer on a machine that cannot keep up starves
  from the first second and stays flat, which is a different report.
- **Sessions (criterion 1):** `grep -c 'seat\|session' client.log` at both ends is
  not enough — read the lines. One reconnect is a failure of criterion 1 even if
  the call continued.

## 7. Results

*To be filled in by the run, and left empty until then. One block per attempt,
including the ones that were invalidated — an invalidated run with its reason is
worth more than a rerun that quietly replaced it.*

```
attempt #: date: commit: renderer (WGPU_BACKEND/GALLIUM_DRIVER):
publishers / participants:      run seconds:      exit code:
validity: gaps ___  clock jumps ___  competing processes ___
RSS: first __ MiB  last __ MiB  peak __ MiB   last-half slope __ MB/h   verdict:
CPU: mean __ cores  p95 __  peak __  first 5 min __  last 5 min __  stalls __
audio: audible dropouts/h ___ (bound ≤2)  raw underruns/h ___  forced skips/h ___  latency __ ms
queues: dropped ___  starved ___  (flat? y/n)     log size: __ -> __ -> __
sessions: reconnects ___   keyframe_requests ___   frozen_frames (max slot) ___
anything that felt wrong:
```
