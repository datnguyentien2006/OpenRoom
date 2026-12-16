# M2 closure — the receive path, and what is left to send

M2 is "meetings with no time limit", and the pieces it was accepted on — the
mixer, the decode report, ADR-0026 deferring the audio device — were already in
the tree. What closed here is the **gate list** the operator set around them: the
missing interop proof, the real device, the long-run audio path, the acceptance
protocol and the CI/workflow paperwork. This file is the honest summary: the
measured numbers live in [`desktop-budgets.md`](desktop-budgets.md), the audio
drill in [`../audio-listening-checklist.md`](../audio-listening-checklist.md),
and the sources are the files each section names.

> **Amendment — item 3's PASS was WITHDRAWN, and the audio path re-closed.**
> The operator's own listening test on real hardware (Windows Chrome microphone
> → `openroomd` in WSL → the native client in WSLg → a real device) heard the voice
> **five to six minutes late, distorted, choppy and buzzy**, worst on the first
> syllable after a silence — against a claimed "200 ms per-stream bound". The
> synthetic device and mixer passed; the *real* path did not. The earlier
> virtual-time PASS is therefore withdrawn as evidence for real traffic: the
> interop test used **continuous fake audio** and the old virtual-time test had
> **no silence, gap or timestamp jump** and asserted **no end-to-end latency**,
> so neither could see the defect. The root cause was a queue, not a codec:
> the receive loop produced one 20 ms block **per network pump pass**, and the
> device ring accepted without bound, so a call with video produced several
> times real time and the backlog grew into minutes. The path is re-closed in
> [§3](#3-long-run-audio-item-3-re-closed) below, and the before/after numbers
> are in [`desktop-budgets.md`](desktop-budgets.md) — "The audio latency bound".

## The gate list, and where each one landed

| # | Gate item | Result | Evidence |
|---|---|---|---|
| 1 | Real-encoder interop: the native client ← a **real Chrome** publisher | **PASS** | §1 below |
| 2 | Real audio through WSLg (cpal ALSA → PulseAudio) | **PASS, with one WSLg caveat** | §2 below |
| 3 | Long-run audio: jitter buffer, drift, PLC, lip-sync (virtual time, then the real run) | **PASS withdrawn; re-closed with the latency fix** | §3 below; the bounds are in the new tests, the real before/after in `raw/audio-latency-*` |
| 4 | `desktop-acceptance.md`, phone checklist, `windows.yml` | **written; accept run NOT DONE** | `../desktop-acceptance.md`, `../phone-test-checklist.md`, `../../.github/workflows/windows.yml` |
| 5 | `cargo check --target x86_64-pc-windows-gnu` for the desktop crates | **PASS** (check only; no run) | §4 below |
| 6 | The two report answers, and the throttle counters | **answered / implemented + tested** | §5 below |

The one item that is **not** a pass is item 4's acceptance run: the three-hour,
twenty-participant run is a protocol with an empty results block, on purpose. It
is a measurement only the operator can leave a machine alone for; §3 of
`../desktop-acceptance.md` is the receipt a completed run leaves.

## 1. Real-encoder interop (item 1)

The native client (WSL, `WGPU_BACKEND=vulkan`) subscribed through the **shipped
SFU** to a **real Chrome on Windows** publishing camera-shaped media with **2
simulcast rids, H.264 + Opus**, driven by the existing Playwright harness. The
receipt the run leaves is the client's own decode report, read back from the
probe file the harness points the client at:

| From the decode report | Value |
|---|---|
| video frames / errors | **900 / 0** |
| audio frames / errors | **3010 / 0** |
| forced rid switches handled | **2** — the SFU's switch total and the receiver's route each advanced by the two forced switches, and the SFU kept forwarding across them |
| publisher rids the encoder produced | `h`, `q` (asserted, not assumed) |

What the drill deliberately does **not** assert is per-layer packetisation
internals — FU-A vs STAP-A, in-band SPS/PPS, slice boundaries, B-frames. Those
are the H.264 depacketiser's business and the decode report already falsifies
them: a wrong reassembly shows up as a decoder error or a missing frame, and both
were zero over 900 frames. If receive had failed, the drill's job is to report
the failure *name* from the client log, not to re-assert the packet format. The
spec is `web/e2e/native-interop.spec.ts`, env-gated so the default suite still
skips it (`OPENROOM_INTEROP=1`), and the audit row is in
[`../system-changes.md`](../system-changes.md).

## 2. Real audio through WSLg (item 2)

Packages, the user-level `~/.asoundrc` bridge and the revert are in
[`../system-changes.md`](../system-changes.md); the device is
`crates/openroom-client-media/src/device.rs`, behind the default-off `audio-device`
feature, and ADR-0026's amendment is the record.

| Measurement (this host, 20 synthetic streams, 10 min) | Value |
|---|---|
| output device | `Default Audio Device`, 48000 Hz, 2 ch, F32 |
| sink | WSLg `RDPSink` (RDP audio → Windows) |
| device underruns | **3** (≈0.005 a second; the ring holds a constant 160 ms, so a miss is the device's, not a drained queue) |
| backend errors | **0** |
| mixer starved / dropped / clipped | **0 / 0 / 0** (28 808 192 frames mixed) |
| output latency (ring depth) | **160.0 ms** peak (7680 frames; bound `MAX_QUEUED_MS` = 200 ms). This is the **`audio_device` example's** ring, not the client's: the client caps its device ring at the pacer's 80 ms and its `audio path` line measured **12–47 ms** |
| process CPU | **0.02** of one core (13.00 s over 600.1 s wall) |

**The caveat, stated rather than hidden:** on WSLg's `RDPSink` the short `tone`
path raises `snd_pcm_avail_delay` "I/O error (5)" from the ALSA `pulse` plugin —
**35** of them — at stream start (then steady audio, 2 device underruns, 0
backend errors, and the ring still peaked at 160 ms); the long `mix` path, which
runs the same cpal stream, raised **none**. That is WSLg's RDP sink plugin, not
the client: the error comes from the `pulse` ALSA plugin's delay query against
the RDP transport, it self-clears once the stream is flowing, and the mix — the
path the product uses — is clean. It is reported here because "works on my
machine" is exactly what the operator cannot hear from the other side.

**The input side (not part of this gate, but no longer unverified).** WSLg *does*
expose the microphone: the operator's 2026-11-21 run of the drill's `$BIN mic 5`
moved the level meter with a **peak block RMS of 0.078**, so the Windows default
input reaches an ALSA client through WSLg's `RDPSource`. The product's own capture
path is still M3, but "WSLg does not expose the mic" is false and is not claimed.

## 3. Long-run audio (item 3, re-closed)

**The root cause, in three lines.** The receive loop woke on a datagram and, on
every pass, decoded whatever had arrived and *pushed* it into the mixer and then
the device ring; the device consumed one block per its own period and the ring
had no ceiling, so a meeting with video — more than one packet per device period
— produced several times real time and the excess accumulated as delay. A pump
that outruns the speaker is not a fault until something downstream accepts
without bound; the ring did. That is the minutes the operator heard, and it is
the same defect the `pacing.rs` regression test states numerically: a thousand
network passes in one second produced **20 s** of audio before, **1 s** after.

**The fix, behaviour by behaviour.**

| Required behaviour | Where |
|---|---|
| end-to-end latency has a hard cap; resync by **dropping to the target**, never by playing concealment | `pacing::AudioPacer` (cap `PaceConfig::cap_blocks = 4`, 80 ms at 20 ms); `JitterBuffer::resync` drops the queue to `target_frames` and cross-fades; audio is *pulled* one block per device block (`Pipeline::mix_block`), never pushed per packet |
| an RTP timestamp gap (or marker) after silence is a **new talkspurt**: reset the play-out point, no PLC across long gaps (PLC for short losses, then past it) | `TALKSPURT_JUMP_MS = 200`; `AudioStream::accept → reset_timeline → JitterBuffer::discontinuity`; PLC bounded by `MAX_PLC_PACKETS = 3`, concealment by `MAX_CONCEAL_FRAMES = 60 ms`; `CONCEAL_FRAMES` is one 20 ms packet, not the buffer ceiling |
| resampler ratio **clamped** (1000 ppm) and non-oscillating; outside the bounds, **resync** rather than chase | `JitterConfig::max_drift_ppm = 1000`, `RATIO_SLEW` + `DEPTH_GAIN` (a proportional term that stops the queue's random walk draining), the depth **low-passed** (`DEPTH_SMOOTH_BLOCKS`) and **deadbanded** (`DEPTH_DEADBAND`) so a bursty device pull cannot chatter the ratio; `ratio_clamped` is reported; past `max_depth_frames` the buffer resyncs |
| start-up is a **deterministic prime**, not a drift resync | `JitterBuffer::play` holds the queue to `target_frames` while unprimed (`primed`), and an over-deep pre-prime queue is trimmed to `min_target_frames` and counted as **stale**, so minute 1 has no forced skips and no pinned ratio (`a_startup_backfill_primes_to_the_floor_without_a_forced_skip`) |
| cross-fade after a resync; fade in at stream start and device start (the click/pop) | `JitterConfig::fade_frames = 240`; `device::FADE_FRAMES = 240` in the cpal callback |
| Opus decoder state reset after a long gap | `AudioDecoder::reset` → `OpusPure::reset` (a fresh decoder), called by `reset_timeline` |
| every queue bounded, every drop counted; the device ring lock-free | `device::Ring` (bounded SPSC, drops the oldest and counts); `pipeline::AudioView` names each stage's depth |

**The tests that would have caught it, and now do.** The traffic the old evidence
lacked is a first-class fixture: `pipeline::tests::bursty_speech` sends speech
bursts separated by silences of 2–30 s, with the sender's RTP timestamp carrying
the silence, plus loss, jitter, reordering and duplicates. Three tests sit on it —
`speech_bursts_over_silences_never_accumulate_latency` (max **and** p95, reading
length), `three_hours_of_bursty_speech_stay_inside_the_latency_bound` (the
acceptance length), and `a_fuzzed_wire_never_panics_and_never_grows_a_queue`
(random jumps, reordering and duplicates; no panic, no queue grows). The
regression test that fails on the old behaviour is
`pacing::tests::a_thousand_passes_a_second_produce_one_second_of_audio`. The
virtual check is a gate step (`scripts/audio-latency.sh`, added to `gate.ps1` and
`gate.sh`), and the real run is `scripts/audio-latency-real.ps1`: a marker-chirp
WAV into Chrome, captured off the sink monitor, with the residual drift printed
(the analyzer is `scripts/audio-latency-run.sh analyze`, the drill is
`web/e2e/audio-latency.spec.ts`).

**Measured (virtual time, this tree).** Reading run: 290 s of media, peak
**100 ms**, p95 **40 ms** over the active ticks; three-hour soak: 10 875 s of
media, peak **140 ms**, p95 **100 ms**, against a 200 ms bound. The old path put
five to six *minutes* here; the full before/after is in
[`desktop-budgets.md`](desktop-budgets.md) §"The audio latency bound". The ALSA
start-up `snd_pcm_avail_delay` errors are explained and handled in
[`../audio-listening-checklist.md`](../audio-listening-checklist.md) §2.

**Measured (real hardware, this tree).** The real run is no longer pending.
`scripts/audio-latency-real.ps1` drives the same 600 s drill — Windows Chrome
publishing the marker WAV, `openroomd` in WSL as the SFU, the shipped client playing
through the real cpal device, the sink monitor captured — and both binaries were
measured: the **pre-fix** client drifts **−760.4 s** over ten minutes (0.69× real
time, FAIL), the **shipped** client **+0.10 s** with a largest marker step of
**0.16 s** (PASS). The residual's constant ≈9.6 s is the capture-vs-marker phase
offset the drill cannot know; what it measures is the drift, and the shipped
drift is flat. The absolute figure is the client's own once-a-minute line —
`mouth_to_ear_ms` sat at 160–380 ms, dominated by the Chrome→WSL loopback's
arrival delay, not trending upward. Both analysis texts and probes are committed
under `raw/audio-latency-*`; the failure and the fix, and why the last binary's
`audio path` line never printed before (it used `tracing::info!`, and the desktop
app installs no subscriber — it is a `stderr` line now), are in
[`desktop-budgets.md`](desktop-budgets.md) §"The real run".

**The ear re-test, and where the remaining delay is.** The operator listened
again on the shipped binary (2026-11-21): the voice returned about **1.0 s** late,
**constant** — no growth, no buzz, no click, clean after silence. So the wire fix
holds but the **≤ 0.5 s** bar is still missed, and the miss is **not in the app**:
the drill captures `RDPSink.monitor`, which is *upstream* of WSLg's RDP transport
to Windows, so it cannot see the leg the ear hears. Measured directly: the
client's own path is ~0.2 s and flat (`mouth_to_ear_ms` 192–211 ms, device ring
`device_ms` 20 ms); the sink's own reported latency, sampled with `pactl` during
that run, is **231–385 ms** (p50 339); and a trivial `paplay` of the marker WAV —
no Zoom code in the path — makes the same sink report **0.9–1.0 s**. So the
residual is host-side; but **where it sits is partly unattributed** and the
earlier "the ~0.8 s is WSLg's RDP leg" reading is **withdrawn**: with
`PULSE_LATENCY_MSEC=40` the ear fell to **0.6–0.8 s** while `pactl` read
**150.7 ms** against a 10 ms `RDPSink`, so PulseAudio's own buffer is part of it
and the transport's share is not separated here
(`raw/ear-retest-2026-11-21.md`). The honest statement is "host-side, split
unattributed". The acceptance has to move to a native audio device (or M3's
Windows path). The 120 s corroboration is
`raw/audio-latency-rootcause-2026-11-21T04-25-00-762Z.txt` (its analyzer FAIL is a
one-missed-marker `k`-shift artefact, not drift). Full detail:
[`desktop-budgets.md`](desktop-budgets.md) §"The ear re-test, and where the
remaining delay is".

**The sweep: the shipped default is a measured choice, and the buffer is not the
defect.** The diagnosis above left two knobs open — the WSLg sink buffer
(`PULSE_LATENCY_MSEC`) and the jitter target policy (mean vs the observed p95
plus margin). `scripts/audio-latency-sweep.sh` ran the real drill 12 times across
both, 5 minutes each (`raw/audio-sweep-2026-11-21T12-50-43.txt`). **No setting met
the ≤ 2 path-underruns-per-participant-hour bound**; the best row is 615/h, and
neither knob moves the rate consistently (the sink buffer is downstream of the
jitter buffer, so it cannot). The three rows that ranked worst were re-run after
the audio-first SFU fix (`raw/audio-sweep-after-2026-11-21T16-53-00.txt`): every
one gains **40–108 ms p50** of mouth-to-ear and clears the click test, but the
underrun rate is **585–1665/h** — unchanged, which is the confirmation that the
blocking term is the host arrival process and not the SFU. After the fix the
sweep's own pick is the **shipped default** (lowest total, 357 ms p50). The target
already sat ~3× the observed
`jitter_p95_ms` and the buffer still starved — because the arrival stream carries
130–138 ms of depth and whole resync cycles against a 47–61 ms target, i.e. the
bursts are wider than any held depth that fits the 200 ms latency bound. So the
product default stays (mean target), the p95 floor is kept only as the
measured-against alternative (`JitterConfig::with_p95_floor`, `OPENROOM_AUDIO_JITTER`),
and the ≤ 2/h audio bound joins the ≤ 0.5 s ear bar as a **native-venue** item on
this host. Full table and reasoning:
[`desktop-budgets.md`](desktop-budgets.md) §"The sweep".

## 4. The Windows cross-check (item 5)

`cargo check --target x86_64-pc-windows-gnu` from WSL, toolchain in
[`../system-changes.md`](../system-changes.md) row 3. **PASS** — after one real
fix, and the fix is the finding.

The first run failed, and not in our code: `openroom-proto` and `openroom-client-core`
checked clean, but `openroom-client-media` and `openroom-desktop` stopped inside a
*dependency's* build script — `openssl-sys`, reached through str0m's `openssl`
crypto feature — because it was told to expand OpenSSL headers for the **Linux**
include path (`-I /usr/include`, from the workspace `.cargo/config.toml`) with
the mingw compiler, and this host has no OpenSSL built for the Windows target.
The block landed before a single line of `cfg(windows)` code was reached, so the
check said nothing about the client either way.

The fix is the provider, not a build flag. str0m takes its crypto backend as a
feature, and its **`wincrypto`** backend is Windows-native (CNG), so a Windows
build needs no OpenSSL headers or DLL at all. `openroom-client-media` now declares
str0m per target — `openssl` on unix (the provider the server links, ADR-0009/
0010), `wincrypto` on Windows — and both previously-blocked crates then check
clean:

| crate | `cargo check --target x86_64-pc-windows-gnu` |
|---|---|
| `openroom-proto` | PASS |
| `openroom-client-core` | PASS |
| `openroom-client-media` | **PASS** (str0m `wincrypto` v0.3.2) |
| `openroom-desktop` | **PASS** (the whole iced/wgpu tree) |

So the client's `cfg(windows)` paths compile. What this is **not**: a run.
`cargo check` proves the code builds for the target, not that a window opens or
that audio plays; those stay UNVERIFIED until a Windows machine runs the binary.
That gate — ADR-0023's Application Control block, and M6's MSVC *product* build —
is also where the per-platform provider is finally confirmed with the real
toolchain. No `cfg(windows)` path is called working on the strength of this check
alone.

## 5. The two report answers (item 6)

**Software decode at 20 participants.** Keep the shipped governors; do **not**
take layer-by-size or parallel decode yet. They are the right next reductions
(+0.10 cores and 0.22–0.51 cores respectively, measured), but the budget has 0.7
cores of spare on the hardware renderer and the software miss is the rasteriser's
bill, not the decode term's — so spending either now optimises the part of the
split that is already the small one. Both are M3, with the speaker view, where
"rendered size" becomes well defined.

**Why 127–130 MiB idle RSS misses its 120 MiB target.** Because the target was
set for a machine with a GPU. On this host the floor is the toolkit plus the
software renderer, and an `smaps` breakdown of a bare iced window puts
`libLLVM.so.20.1` (llvmpipe's shader JIT) at 58.9 MiB, gallium 10.1, the binary
9.9 and lavapipe 7.3 — the driver alone is over half the budget. On a machine
with a real Vulkan device the same window is 123.6 MiB, and the app's own share
is 4–6 MiB. No budget is relaxed; the miss is reported as a miss
([`desktop-budgets.md`](desktop-budgets.md) §"Idle RSS").

**The throttle counters.** `per_slot` now carries `skipped_gops` (whole GOPs the
governor dropped) and `frozen_frames` (pump steps a tile kept a stale picture).
Before them, `skipped` alone could not tell "the governor acted" from "the
publisher went quiet": a `Skip` that refuses whole GOPs looks the same as a
stream that stopped. The governor-to-`Skip` path and both counters are asserted
deterministically in `crates/openroom-client-media/tests/receive.rs` — a tile driven
to `Skip` counts `skipped > 0`, `skipped_gops > 0` and `frozen_frames > 0` while
the decode report's `video_frames()` does not move — so a forced run shows the
governor *acted* rather than only that it produced no errors. The archived live
forced-`Throttle` receipt
(`raw/desktop-budget-throttle-2026-11-20T22-49-55.json`) predates the two new
columns, so its per-slot rows carry only `action: Throttle`, `offered ≈ 4800`
and `skipped ≈ 900` per tile; the next forced run carries the GOP/frozen split.
The table and the reader-facing numbers are in
[`desktop-budgets.md`](desktop-budgets.md) §"the governor's action".

## 6. Vietnamese input (operator test, 2026-11-22)

The operator typed Vietnamese with the Windows IME into the iced client under
WSLg. The first accented letter disappears: the IME's Backspace reaches the app,
the composed Unicode event does not. Pasting `Nguyễn Văn Ạ` renders correctly.

| Path | Status | Evidence |
|---|---|---|
| Rendering and storage of composed Vietnamese | **VERIFIED** | paste of `Nguyễn Văn Ạ`; `DisplayName` stores NFC, counts grapheme clusters, refuses bidi/Cf |
| Windows IME typing under WSLg | **FAILS** | first accented letter lost; points at WSLg input forwarding, **unconfirmed** |
| Windows IME on native Windows | **UNVERIFIED** | not run — the 2026-11-26 bring-up opened no window; TSF → winit → iced `Ime::Preedit`/`Commit`, row 16 of the manual checklist |
| Telex / VNI | **UNVERIFIED** | needs a real IME; no claim that Vietnamese typing works |

The venue that separates the two causes is `scripts/wslg-ime-venue.sh`: a plain
`<input>` in Chromium under WSLg, fetched user-locally, no sudo. If it loses the
same first letter, the cause is the WSLg leg, not this client. The same section
of [`desktop-manual-checklist.md`](../desktop-manual-checklist.md) records the
rows that only native Windows can fill in.

## Honesty lists, one line each

- **Done and verified:** items 1, 2 and 5 (item 2 with the WSLg tone caveat, now
  explained and handled; item 5 being a `cargo check`, not a run), the documents
  of item 4, the throttle counters and the two report answers of item 6; and
  item 3 **re-closed**: the latency fix is verified in virtual time (max and p95
  asserted, a regression test that fails on the old behaviour) **and on real
  hardware** (the pre-fix binary drifts −760.4 s over ten minutes, the shipped one
  +0.10 s; both analysis texts committed), the once-a-minute probe/log
  instrumentation names every queue, and the ALSA start-up errors are counted and
  rate-limited.
- **Implemented but simplified / unverified:** the device ring is now a bounded
  lock-free SPSC (the old mutex priority-inversion trade is gone); the Windows
  audio adapter is M3 and UNVERIFIED; the phone checklist and the acceptance run
  are protocols, not results; the real drill's marker WAV is generated, not
  committed (only the window's analysis text is small enough); `wincrypto` is
  confirmed only at M6's MSVC build — no `cfg(windows)` path has run.
- **Not done / blocked:** the **≤ 0.5 s** acceptance itself — the ear re-test is
  now **done and FAILED** (~1.0 s, constant), and the remaining delay is
  host-side (PulseAudio's sink buffer plus the untraced WSLg/RDP transport),
  outside the product and **unattributed in split**, so the bar can only be met on
  a native device (M3's Windows path). Also blocked on the same host stack: the
  **≤ 2 path-underruns-per-participant-hour** audio bound — the 12-run sweep
  measured **615–2280/h** across every sink-buffer × target-policy setting
  (best 615/h, ~300× over; **585–1665/h** on the post-fix re-run), the underrun
  rate uncorrelated with either knob, so
  it is a native-venue item and not a client defect. Three controls taken on
  2026-11-22 sharpen that: a constant tone into the same sink with no Zoom code
  produces **≈0 gaps/h** against the drill's ≈203/h; the host's 10 ms scheduling
  probe is **0–1 late of 390,000 ticks** and the client's 57 device xruns in the
  one late run align with **none** of them; and the ring depth (60/80/100 ms)
  moves the rate only **1.26×** while 60 ms makes the pacer thrash. The rate is
  therefore not the client's timestamping or the ring depth, and the ≤ 2/h bound
  stays **proposed, not calibrated** — the detector reads ≈14 k/h on a recording
  the operator's ear calls clean, so it is not a speech-valid meter. Full tables:
  [`desktop-budgets.md`](desktop-budgets.md) §"The dropout attribution". Also not
  done: the three-hour acceptance run (operator's machine), the phone test
  (blocked on LAN routing + secure context — `../phone-test-checklist.md` §1);
  `windows.yml` is
  written, committed and pushed (`10011de`) but **dispatch-only** since `83d46dc`
  — no `push`/`pull_request` trigger, so it cannot run on its own. The earlier
  "not pushed" wording was wrong; the un-pushed claim is recorded as a P2
  history fact in [`../status-ledger.md`](../status-ledger.md), not as an open
  defect.
