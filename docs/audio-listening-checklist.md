# Audio listening checklist — the native client's speaker, by ear

For you to run by hand. Every other check in this project counts frames; none of
them can tell us whether the mix *sounds* right, whether the buffer depth is
audible as a delay, or whether WSLg's audio path survives a real meeting. This is
that check, and it needs a human with speakers or headphones.

Three things are being checked, in order of how much they can fail:

1. **The machine can make a sound at all** (WSLg PulseAudio → cpal → speaker).
2. **The client's own audio path** — 20 decoded-synthetic streams summed by the
   mixer, played to the default device — with xruns, latency and CPU as numbers.
3. **The real path**: real Opus from a real publisher, decoded and mixed by the
   native client, out of the speaker. This is the one that can only be heard.

Everything runs inside WSL, because that is where the native client and the only
sound device this project can reach both are. Nothing here touches Windows audio,
the web client, or the trust store.

## 0. What has to be true before you start

| Check | Command (inside WSL) | Expect |
|---|---|---|
| The packages are installed | `dpkg -l libasound2-dev libasound2-plugins alsa-utils pulseaudio-utils \| grep ^ii` | four lines, all `ii` (logged in `docs/system-changes.md`) |
| ALSA is routed to WSLg's PulseAudio | `cat ~/.asoundrc` | the `pcm.!default { type pulse }` bridge (also in `system-changes.md`) |
| A sound server is reachable | `pactl info \| head -3` | `Server String:` naming a server, protocol version lines |
| There is a sink and a source | `pactl list short sinks; pactl list short sources` | `RDPSink …` and `RDPSource …` |
| ALSA-only clients can hear | `aplay -D default /usr/share/sounds/alsa/Front_Center.wav` | a voice saying "Front Center" from the Windows side |
| ALSA-only clients can record | `arecord -D default -f S16_LE -r 48000 -c 1 -d 3 /tmp/mic.wav && aplay /tmp/mic.wav` | you hear yourself, three seconds late |

If `aplay` says "no such device" the bridge is missing; if it hangs, WSLg's
PulseAudio server is not up (restart WSL with `wsl --shutdown` from Windows).

## 1. The device drill (no network, ~1 minute)

Build the one binary that talks to the device. The feature is **off by default**
so a headless machine still builds; the drill and the client are the only things
that need it.

```bash
bash scripts/wsl-cargo.sh build --release -p openroom-client-media --features audio-device --example audio_device
BIN=$HOME/openroom-target/release/examples/audio_device

$BIN caps        # what the device reports
$BIN tone 2      # two seconds of 440 Hz
$BIN mic 5       # a level meter; speak or tap the desk
```

| # | Do | Expect |
|---|---|---|
| 1 | `$BIN caps` | `output:` and `input:` lines naming `Default Audio Device`, `48000 Hz, 2 ch, F32`. A `none (…)` on the output line means stop here. |
| 2 | `$BIN tone 2`, headphones on | A steady, quiet 440 Hz tone for two seconds, no clicks at start or end. The line after it must read `device underruns 1..2` — the callbacks that fire between opening the stream and the first buffer are expected; anything in the dozens is a real x-run. |
| 3 | `$BIN mic 5`, speak normally | The `level` bars move with your voice and fall to near-zero between words; `peak block RMS` should be roughly `0.01–0.2`. **WSLg does expose the microphone** — the operator's run on 2026-11-21 moved the meter with a **peak block RMS of 0.078** — so this step works on this host. If the bars stay flat, the *Windows* input device is muted or the wrong one (Settings → System → Sound → Input); it is not that WSLg carries no input. |

**How loud the tone should be**: the drill writes at 0.2 full scale, so it is
deliberately quiet but clearly audible. If you hear nothing at all, the problem
is the device, not the mix — go back to step 0.

## 2. The 20-stream mix, 10 minutes (the acceptance measurement)

This is the long one, and it is the milestone's own acceptance: 20 synthetic
participants, each a distinct sine, summed by the mixer and played continuously
for ten minutes.

```bash
$BIN mix 10
```

Headphones on — twenty summed sines are loud and unpleasant, and they are what
the acceptance asks for. While it runs, watch the number of tones: distinct
frequencies (200 Hz to 960 Hz in 40 Hz steps) should all be audible, and no tone
should drop out or buzz for the whole ten minutes.

Record the four lines it prints:

```
mix done: N ticks over ___s wall; device underruns ___, backend errors ___
mixer: ___ frames mixed, ___ starved, ___ dropped, ___ clipped
output latency: peak ___ ms (___ frames ring depth / device rate)
cpu: ___s over ___s wall = ___ of one core
```

What the numbers mean, so a wrong one is recognisable:

- **device underruns** — the ring ran dry during a device callback. A handful at
  the start is the expected startup transient; growth over ten minutes means the
  producer is not keeping up.
- **starved / dropped** are the mixer's own counters, and are *not* the same
  thing: `starved` counts frames no queued stream could fill (the silence between
  two speakers, normal), `dropped` counts frames thrown away because a stream
  outran the device's 200 ms bound (not normal for 20 steady streams).
- **output latency** should sit at the drill's target depth — 160 ms with the
  shipped settings — and must stay inside the mixer's 200 ms bound.
- **cpu** is the whole process, and should be well under one core: this is a sum
  of 20 preallocated queues, not 20 decodes.

**The `tone` start-up I/O errors, explained.** `$BIN tone 2` makes the ALSA
`pulse` plugin raise a burst of `snd_pcm_avail_delay` `I/O error (5)` events at
stream start — about 38 in the first second in the older build, per
`crates/openroom-client-media/src/device.rs` — and none afterwards; `$BIN mix` raises
none. That is the plugin, not the client: cpal starts the stream and the plugin
polls the sink before PulseAudio has moved it to RUNNING, so the first few polls
return `EIO` and ALSA's recover path re-arms the stream. They are **stalls, not
faults**: the client counts them in its own `stalls` counter, *out of*
`backend errors`, so a clean run's `backend errors N` stays at the device's own
fault number and a real fault is still distinguishable. Only one line is printed
(`audio device stall #1 (stall): ...`), then at most one per 10 s, where a
genuine fault reads `audio device error #N (non-fatal)`.
Reproduce: `$BIN tone 2` and read the `tone done: device underruns ... backend
errors N ... stalls M` line — `N` stays low while `M` climbs; re-run `$BIN mix 1`
and see `backend errors` stay at the mixer's own clean number and no
`audio device stall` lines appear.

**The device's backlog is bounded now.** The example still reports a ~160 ms ring,
but the client's audio path caps the device ring at the pacer's 80 ms and the
jitter buffer at 120 ms, so the mouth-to-ear budget is ~200 ms and a queue that
grows past it resyncs instead of accumulating. The real client's own numbers come
from `scripts/audio-latency-real.ps1` (or `audio-latency-run.sh` by hand) and its
once-a-minute `audio path` log lines.

## 3. The real path: a real publisher, out of the native client's speaker

The drill proves the device. This proves the product path — network, jitter
buffer, Opus decode, mixer, speaker — with audio that came off the wire.

### 3a. With a real publisher (the meaningful one)

On Windows, in one terminal:

```powershell
cd <checkout>   # repo root folder (C:\Zoom-Rust until the Phase-5 rename, then C:\OpenRoom)
.\scripts\e2e.ps1 -Serve          # builds the web shell, starts openroomd, prints the URL
```

In Chrome, open the URL, **Start a meeting**, and join (no `register` step — the
server runs in `anonymous` mode). On the pre-join
screen allow the microphone and camera. You are now the publisher; whatever you
say is what the native client should play back.

In WSL, build the client *with the feature* and run it against that room:

```bash
bash scripts/wsl-cargo.sh build --release -p openroom-desktop --features audio-device
OPENROOM_SERVER=http://127.0.0.1:8080 OPENROOM_ROOM=<the room id> OPENROOM_NAME=Listen \
  $HOME/openroom-target/release/openroom-desktop
```

| # | Do | Expect |
|---|---|---|
| 4 | Let the meeting screen come up | The Chrome tile appears as a live video tile; its log line says `audio output device opened` with the rate and channel count |
| 5 | **Headphones on.** Watch a wall clock and **count aloud** — "one, two, three…" at a steady pace — for a full minute | Your own count comes back only a **fraction of a second** behind (well under half a second), at the same steady pace. It is not a word late, and it does not drift later as the minute goes on. |
| 6 | **Speak in bursts**: count for ten seconds, then go **silent for ten seconds**, then count again. Do this at least **six times** over two minutes | The **first syllable after each silence** is clean and prompt — not clipped, and not buzzy, choppy or "robotic" for its first second. The gap between your mouth and the speaker does not widen from one burst to the next. |
| 7 | Watch and listen across the whole window | No clicks, no crackle at the start of playback, no buzz, no drift from speech to robotic. A repeating buzz, or a delay that grows, is a failure — note whether it is worst right after a silence. |

**Acceptance, written down.** Two tests, not one:

- **(a) app-side latency, measured** — the client's `mouth_to_ear_ms` **p95 ≤ 250 ms**,
  read off its own once-a-minute `audio path` line with its stage breakdown. The
  **sink latency from `pactl` is reported separately** and is *not* part of this
  number (it is the host's leg, not the client's).
- **(b) ear test, native Windows audio device** — with headphones, counting aloud
  in ten-second bursts over two minutes, the delay is **≤ 0.5 s** and the first
  syllable after each silence is **clean with no buzz**. **UNVERIFIED on this
  host**: it has no native audio device, and the residual here is host-side
  (PulseAudio's sink buffer plus the untraced WSLg/RDP path — see §3a's result).
  This is exactly the test the earlier listening pass failed — the voice arrived
  five to six *minutes* late and buzzy — so it is the test that has to pass, but
  it can only be judged on a machine with a real speaker. Speak before you trust
  a green log line: the numbers are the wire's, this is the ear's.

The same traffic, without a microphone, is what `scripts/audio-latency-real.ps1`
drives (the drill is `web/e2e/audio-latency.spec.ts`, opt-in under `OPENROOM_LATENCY=1`):
a marker-chirp WAV as Chrome's fake microphone, captured off the sink monitor,
with the residual `onset − k·15s` printed and its drift judged. It has been run
on this host against both the pre-fix and the shipped client — the pre-fix binary
drifts **−760.4 s** over ten minutes (0.69× real time, FAIL), the shipped one
**+0.10 s** with no marker step above 0.16 s (PASS) — and the committed analysis
texts are in `docs/perf/raw/audio-latency-*.txt`. The client's own once-a-minute
`audio path` line carries `mouth_to_ear_ms`; on the passing run it sat at
**160–380 ms**, dominated by the Chrome→WSL loopback's arrival delay, and never
trended upward — what must not grow is the trend, not the constant. **What the
drill cannot do is listen**: steps 5–7 below are the ear's, and they remain the
acceptance test.

**Result (2026-11-21, build post-`d607d1d`).** The operator ran steps 5–7: the
voice returned about **1.0 s** late and **constant** over a six-minute burst run
— no growth, no buzz or robotic artefact, no start click, and the first syllable
after a 10 s and a 30 s silence was clean. So the fix holds on the wire **and** by
ear; the **≤ 0.5 s** line is **not met on this host**, and the residual is
**host-side, not the app's** — but where exactly it sits is **partly
unattributed**, and the earlier "the ~0.8 s is WSLg's RDP leg" reading is
**withdrawn**. What is measured:

| Setting | ear | `pactl` (the sink's own number) |
|---|---|---|
| default (Pulse request 1.96 s) | **≈1.0 s** | 231–385 ms (p50 339) |
| `PULSE_LATENCY_MSEC=40` | **0.6–0.8 s**, constant, a faint buzz | Buffer 32.2 ms, **sink 150.7 ms** (RDPSink configured 10 ms) |
| `paplay --latency-msec=40` of the same WAV (no Zoom code) | instantaneous | Buffer 30.2 ms, sink 45.4 ms |
| `paplay` of the same WAV (default) | — | 0.9–1.0 s |

So the residual **moved** when the Pulse *sink buffer* request dropped from
1.96 s to 40 ms, while `pactl` reported 150.7 ms against a 10 ms RDPSink and
`paplay` alone can produce up to a second with no Zoom code: the host path is
capable of the delay, and part of it is PulseAudio's own buffering rather than an
RDP transport constant. The transport leg's own share is **not measured by any
instrument here** — it is the unattributed remainder. The bar still has to be
re-taken on a machine with a native audio device (or M3's Windows/Media
Foundation path). Full detail: [`perf/desktop-budgets.md`](perf/desktop-budgets.md)
§"The ear re-test, and where the remaining delay is".

### 3b. The ear re-test commands (the two sweep candidates, plus the default)

Five minutes each, ten-second speech bursts with ten-second silences; one run at a
time, headphones on, and the machine otherwise idle. The sweep
(`perf/desktop-budgets.md` §"The same three rows after the SFU fix") ranked by
`sink_p50 + mouth_to_ear_p50`; none met the ≤ 2/h raw-underrun bound, so these are
the two Pareto points plus the shipped default. The numbers below are the
**post-fix** re-run (`raw/audio-sweep-after-2026-11-21T16-53-00.txt`); the fix is in
`openroomd`, so **rebuild it (the harness does) before re-listening**.

| Candidate | Env | Expected (post-fix) |
|---|---|---|
| **default (shipped)** | *unset* (`PULSE_LATENCY_MSEC` unset, `OPENROOM_AUDIO_JITTER` unset = mean) | the reference: ~1.0 s by ear, the cleanest sound; **203.8 ms** mouth-to-ear p50, **1305** raw underruns/h, and now the **lowest total** (357 ms p50) |
| **A — lowest latency** | `PULSE_LATENCY_MSEC=40 OPENROOM_AUDIO_JITTER=mean` | ear ~0.6–0.8 s constant (a faint buzz was heard at 40 ms); **208.0 ms** p50, **1665** raw underruns/h — already heard in the 2026-11-21 test |
| **B — fewest underruns** | `PULSE_LATENCY_MSEC=60 OPENROOM_AUDIO_JITTER=mean` | still the best raw-underrun row (**585/h**), but **230.7 ms** p50 and total 390 ms p50; the ear should be between the default and A |

Each is the same drill the sweep drives; the only variable is the client's
environment:

```bash
# A: build the client once, with the device feature
bash scripts/wsl-cargo.sh build --release -p openroom-desktop --features audio-device
BIN=$HOME/openroom-target/release/openroom-desktop

# For each candidate: start openroomd + publish, then the client with its env, and
# sample the sink's own latency beside it.
OPENROOM_AUDIO_JITTER=mean PULSE_LATENCY_MSEC=40 \
  OPENROOM_SERVER=http://127.0.0.1:8080 OPENROOM_ROOM=<room-id> OPENROOM_NAME=Listen \
  $BIN
# B: swap the env for  PULSE_LATENCY_MSEC=60 OPENROOM_AUDIO_JITTER=mean
# default: drop PULSE_LATENCY_MSEC and OPENROOM_AUDIO_JITTER entirely
```

The full harness (Chrome publisher + sink-monitor capture + `pactl` sampler) is
`scripts/audio-latency-sweep.sh`; a single candidate is one row of it, e.g.
`OPENROOM_SWEEP_WINDOW=300 OPENROOM_SWEEP_LATENCIES="40 60 default" OPENROOM_SWEEP_POLICIES="mean"
bash scripts/audio-latency-sweep.sh`. Speak in bursts (10 s on / 10 s off) and
judge the two things the numbers cannot: the **constant** delay and the **first
syllable after each silence** being clean.

### 3c. With the loopback harness (no microphone, no Chrome)

If you cannot get to a microphone, the same path runs end to end on loopback
with three synthetic publishers replaying a checked-in 440 Hz Opus stream:

```bash
bash scripts/desktop-meeting-run.sh build                       # openroomd + s6-load once
bash scripts/wsl-cargo.sh build --release -p openroom-desktop --features audio-device
bash scripts/desktop-meeting-run.sh run /tmp/listen-probe.json 200 listen 3 120
```

You should hear a **steady 440 Hz tone for about two minutes**. It is one tone,
not three, because all three publishers replay the same fixture — that is the
fixture's design (`audio.opus`, a tone), not a bug.

### 3d. What the click round changed, and what to listen for

The 2026-11-22 round fixed six specific click sources. Each has a virtual-time
test measured with the calibrated metric — the seven cross-stage scenarios in
`crates/openroom-client-media/tests/click_scenarios.rs`, plus the per-mechanism unit
tests in `conceal.rs`, `jitter.rs`, `mixer.rs` and `callback.rs` (the last being
the device callback's TPDF dither and whole-frame chunk arithmetic) — so this
section is about the one thing the tests cannot settle: whether *you* hear it.

| Source | What changed | Listen for |
|---|---|---|
| Device underrun (a short buffer at the callback) | a decaying, slope-continuing extrapolation instead of a zero fill, then a 5 ms fade back in (`conceal.rs`) | the **first syllable after a hiccup**: no pop before it, no click into it |
| A talkspurt ending (the jitter queue runs dry) | the same decaying tail instead of zeros (`jitter.rs`) | the **end** of each burst: it should die away, not cut |
| Lost packets | Opus PLC for short losses, already present; its tail now meets real data | a syllable lost mid-word should smear, not click |
| Resync / catch-up | a crossfade of at least 5 ms | a buffer change should be inaudible; a click means it is not |
| A hot mix | a soft knee at 0.9 FS instead of a hard ±1.0 clamp (`mixer.rs`) | a loud moment should **bend**, not rasp |
| Integer device formats | TPDF dither at one LSB on conversion (`callback.rs`) | a quiet decaying tail should fade to hiss, not to a buzz |

To put a number beside what you hear, record the sink monitor as in 3a and run the
speech-valid metric on the WAV:

```bash
python3 scripts/audio-crackle-metric.py /path/to/ear-XXXX.wav
# events, events/min and peak step; compare with docs/perf/raw/ear-results-2026-11-22.md
```

The success bound the operator set is: the new **live-mic** default recording's
event count is **no higher than the Test-1 clean default** (15,133 events over
330 s), with the margin stated. Compare only within one input type — live-mic
with live-mic, Chrome fake-mic replay with replay; the replay is ~3.7× smoother,
so it cannot be set against a live-mic count. **Peak step is not a defect test**
(the CLEAN Test-1 default reads 74.3 % FS, the highest of the six). The "3.7×
lower" replay result is **UNPROVEN** until this live-mic run; the ear decides the
cross-round judgement.

### 3e. Record everything (attribute a crackle to a stage)

`OPENROOM_RECORD=1` makes the client tap every receive stage — after Opus decode, after
the jitter buffer, after the mixer, at the device write — plus the received RTP
payloads and an offline decode of those same packets. Output lands in
`openroom-ear/rec-<stamp>/` (gitignored; the voice never leaves the machine). The taps
are lock-free rings; a drainer that falls behind drops blocks and counts them in
`tap.drops.txt`, so "the taps did not change the callback" is checkable. Disk is
bounded: a per-stage byte cap (`OPENROOM_RECORD_MAX_MB`, default 200 MiB) and a fixed
ring; a 2-minute run measured **155 MiB** (162 MB of files).

```bash
OPENROOM_RECORD=1 OPENROOM_ROOM=<room-id> bash scripts/audio-capture-listen.sh 5
# same run with the tight buffer:
OPENROOM_RECORD=1 OPENROOM_ROOM=<room-id> PULSE_LATENCY_MSEC=60 OPENROOM_AUDIO_JITTER=mean \
  bash scripts/audio-capture-listen.sh 5
```

The script runs `scripts/audio-record-verdict.py` on the way out. The verdict
names the FIRST stage whose events/min exceeds the offline reference by 1.5× (plus
60/min); if the reference is already the noisiest it says **source or network
(Chrome capture/encode, loss), not the pipeline**. A stage's `disc` column counts
clusters of events more than 200 ms apart (audible discontinuities, not samples).

**The harness joins from env only in measurement mode.** `audio-capture-listen.sh`
sets `OPENROOM_BUDGET_PROBE`/`OPENROOM_BUDGET_SCREEN=meeting`; without that gate the client
stays on the welcome screen and the monitor records silence.

### 3f. The send round: your microphone, out of Chrome (M3 Step 3)

This is the other direction, and the one M3 added: **the native client publishes**
its real WSLg microphone, and **Chrome on Windows plays it**. Everything above
tests the native client *hearing*; this tests it *speaking*. The wire is checked
automatically (the `-Native` smoke gate asserts Chrome decoded the stream, with
energy and no concealment storm); the **sound** is yours to judge.

**Headphones on.** The shipped default is AEC3 (echo cancellation on since the
Track 1B acceptance, 2026-11-27), so open speakers are the intended speakerphone
mode; `OPENROOM_AEC=off`/`headset-only` opts back to the un-cancelled `NoCanceller`, and
the dock then shows a red "echo cancellation off — use headphones" line whenever a
microphone is live (open speakers would loop). That line is dismissible: press
**I'm on headphones** beside it and the warning hides for the meeting (the
acknowledgement is per-meeting and is not stored anywhere).

On Windows, in one terminal — start `openroomd` and the web shell:

```powershell
cd <checkout>   # repo root folder (C:\Zoom-Rust until the Phase-5 rename, then C:\OpenRoom)
.\scripts\e2e.ps1 -Serve
```

In Chrome, open the URL, **Start a meeting** and join (no `register` step — the
server runs in `anonymous` mode; this window is
only listening; you may mute it). In WSL, build the client *with the device
feature* and run it as the publisher:

```bash
bash scripts/wsl-cargo.sh build --release -p openroom-desktop --features audio-device
BIN=$HOME/openroom-target/release/openroom-desktop

OPENROOM_RECORD=1 OPENROOM_RECORD_DIR=/tmp/openroom-ear-send \
OPENROOM_SERVER=http://127.0.0.1:8080 OPENROOM_ROOM=<the room id> OPENROOM_NAME=Send OPENROOM_PUBLISH=mic \
  $BIN
```

| # | Do | Expect |
|---|---|---|
| 8 | Let the meeting screen come up; grant no prompt (the mic is the WSLg input device) | A log line names the microphone (`OPENROOM_PUBLISH=mic`) and the record dir; Chrome shows the native client in the roster |
| 9 | **Headphones on.** Speak in **5–10 s bursts with 10 s silences**, for **five minutes** | Your voice arrives in Chrome **promptly and constantly** — no growth in the delay, no buzz or robotic artefact, no clicks at the start of playback |
| 10 | Listen across the whole run | No crackle, no buzz, level steady. A repeating buzz, or a delay that grows, is a failure — note whether it is worst right after a silence |
| 11 | Watch the native client's once-a-minute `audio send ...` log line | `capture_hz=48000 capture_ch=1`, `encoded`/`sent` climbing, `muted=0`, `encode_errors=0`, `capture_overrun` flat |
| 12 | Type a few `Ctrl`-nothing keys in Chrome / leave the meeting and rejoin | the native client's own audio resumes; `leave/rejoin` does not strand the mic (its roster row returns) |
| 13 | In Chrome, have the **host mute you** (an **allow** room: the default), then press **Unmute** in the native client's dock | the dock stops saying "Muted by host", and your voice **returns in Chrome**. If the dock says unmuted and Chrome still hears nothing, the report to the server did not land — this is the one bug the wire test cannot see |
| 14 | In a **strict** room, have the **host mute you**, then have the host **release** the mute from the roster (its row reads *Unmute \<you\>*) | the dock's disabled "Muted by host" clears, the control is yours again, and your voice returns in Chrome (the release is the only way out of a strict mute other than leaving) |

**Where the files land (outside the repo).** `OPENROOM_RECORD_DIR=/tmp/openroom-ear-send` is a
WSL temp path, not the working tree (`openroom-ear/` under the repo is the *default* and
is gitignored; `/tmp` is outside it entirely). After the run it holds:

- `tap.send.f32` — **what the sender fed the encoder**, 48 kHz mono, one block per
  20 ms frame (**silence while muted**), so it is exactly what the far end received
  before Opus. This is the send round's artifact.
- `tap.drops.txt` — per-stage samples/seconds and the dropped/capped block counts
  (a tap that could not keep up drops and counts; it never blocks the callback).
  It is written by the exit hook, so a plain **Ctrl-C** finalizes it: the taps are
  flushed and this file lands beside them.
- the receive taps (`tap.decode/jitter/mix/device.f32`, `tap.rtp.bin`) are present
  but empty unless the Chrome window also published audio.

**Why `tap.device.f32`/`tap.mix.f32` are ~2× `tap.send.f32`.** The receive taps
are the playback mixer's output at 48 kHz **stereo** (its own channels), while
`tap.send.f32` is the publisher's **mono** frame; the receive taps also fill for
the whole session (the mixer and the sink run whether or not anyone publishes),
while the send tap fills only while the microphone is open. A 63 MB / 63 MB / 33 MB
trio is that channel ratio plus a shorter send leg, not a leaked buffer.

**A Chrome-side recording, if you can arrange one.** No script captures Chrome's
playback on this host: the native sink-monitor harness (`audio-capture-listen.sh`)
records the *WSLg* sink, which is the wrong side here. A Windows recorder on the
default output — Audacity's **Windows WASAPI → speaker loopback**, or OBS with
desktop audio — works; save it outside the repo and run
`python3 scripts/audio-crackle-metric.py <file.wav>` for a diagnostic count. The
metric is a diagnostic only; **your ear is the judge.**

**Stop, and confirm nothing is left running.**

```bash
# in the client's terminal: Ctrl-C (the process is foreground)
pkill -f release/openroom-desktop   # belt and braces
pgrep -af 'openroom-desktop|openroomd'  # -> no matches
```

Then `Ctrl-C` the `-Serve` window on Windows (it owns `openroomd`). Nothing under
`/tmp/openroom-ear-send` is tracked, and nothing survives the two stops.

### 3g. The 2-minute latency re-test (allow room, real mic → Chrome)

This is §3f shortened to the one thing the 2026-11-24 rounds changed: the SFU's
same-poll-pass forwarding, the shorter send cadence (2 ms while the microphone is
open, was 5 ms), the audio drained before the video decode, and the reported capture-delay
percentiles. The path is the same (native WSLg mic → Chrome on Windows), so put
**headphones on**, and judge only **delay** and **cleanliness** — clarity and
crackle are §3f's rows. The measured hops and the unmeasured host floor are in
[`perf/send-latency.md`](perf/send-latency.md) if a number is wanted beside the ear.

On Windows, one terminal — start `openroomd` and the web shell:

```powershell
cd <checkout>   # repo root folder (C:\Zoom-Rust until the Phase-5 rename, then C:\OpenRoom)
.\scripts\e2e.ps1 -Serve
```

In Chrome open `http://localhost:8080`, **Start a meeting**, and join (an
**allow** room — the default; you are the host). There is no `register` step: the
server runs in `anonymous` mode. You may mute Chrome's own microphone; this window
only listens. In WSL, run the client as the publisher (the release binary the gate
rebuilt with audio-device is fine — this is not a gate run):

```bash
BIN=$HOME/openroom-target/release/openroom-desktop
$BIN --version        # must print: ... [audio: audio-device, ...]
OPENROOM_LOG=info OPENROOM_SERVER=http://127.0.0.1:8080 OPENROOM_ROOM=<the room id> OPENROOM_NAME=Send \
  OPENROOM_PUBLISH=mic $BIN
```

| # | Do | Expect |
|---|---|---|
| L1 | **Headphones on.** Count aloud "one, two, three…" at a steady pace for ~30 s, then go silent 10 s and count again; repeat for **2 minutes** in 5–10 s bursts | Your count returns **fractionally** behind, at the same pace; the **first syllable after each silence** is clean and prompt (not clipped, not buzzy for its first second) |
| L2 | Listen across the whole window | No clicks or crackle at the start of playback, no buzz, no delay that grows from one burst to the next |
| L3 | Watch for the client's once-a-minute line: `audio send … period_ms=6.7 dev_delay_p50_ms≈12 dev_delay_p95_ms≈88 capture_overrun=0 rtp_dropped=0` | `capture_overrun=0`, `rtp_dropped=0`, `period_ms` single digits, `frame_ms=20.0`. `dev_delay_p50_ms` is bimodal on this host (tens of ms, swinging with the RDP source's bursts) - read the distribution, not one value |
| L4 | Write down the mouth-to-ear delay you hear, roughly, in milliseconds | This is the acceptance number on top of the measured **≈99 ms** of instrumented hops. The rest of the ear's 600–800 ms is the Windows mic → WSLg RDP input and the Chrome → Windows speaker legs, which are **UNMEASURED** here (no probe inside WSL reaches either), so the ear is the measurement |

**Stop, and confirm nothing is left running.**

```bash
# in the client's terminal: Ctrl-C (the process is foreground)
pkill -f release/openroom-desktop   # belt and braces
pgrep -af 'openroom-desktop|openroomd'  # -> no matches
```

Then `Ctrl-C` the `-Serve` window on Windows.

## 4. What to report back

Copy this and fill it in. The failures and the "felt wrong" lines are worth more
than the passes:

```
caps output/input:                       tone audible (step 2):   y/n
mic meter moved (step 3):                peak block RMS:
mix 10 min: underruns ___  starved ___  dropped ___  clipped ___
            output latency ___ ms      cpu ___ of one core
tones audible in the mix (distinct?):    dropouts/buzz over 10 min:
3a: tile live ___  log line ___  voice audible ___  delay (s) ___
    bursts done (need 6): __   first syllable after silence clean:  y/n
    artefacts / clipping / drift:
3b: tone audible for the full window:    x-runs heard as clicks:  y/n
anything that felt wrong:
```

## 5. Known limits going in, so you do not spend time re-finding them

- **The client receives only.** At M2 the native client publishes no audio and no
  video, so this is one-way: what you hear is the publisher. Its own microphone
  is exercised by step 3 of the drill (`$BIN mic`) and becomes a product path
  when the capture traits land (M3).
- **The drill's 20 streams are synthetic and deliberately not music.** They are
  distinct sines so a dropout is audible; judging "does it sound good" needs
  real content, which is 3a.
- **WSLg's microphone is the Windows default input device**, not a separate one,
  and it goes through RDP like the speaker. Its own latency is not the mixer's.
- **The output latency is a buffer depth, not a clock offset.** 160 ms of buffer
  is what keeps the device fed through a scheduler hiccup; it is added to the
  network delay, not instead of it.
- **A sleeping host is a failed run.** If Windows sleeps, WSLg's audio server
  stops and every later number in that run is meaningless; re-run rather than
  reasoning about it.
- **No device backend on Windows yet.** The desktop crate's device is cpal's ALSA
  host; the Windows build exists but has no audio output path (the Media
  Foundation adapter is M3, `docs/desktop-manual-checklist.md`).

## 6. When you are done

The delegated apt rule **`/etc/sudoers.d/openroom-apt` was deleted by the operator
on 2026-11-24** (it had been deleted on 2026-11-21, re-created during the M3
AEC3/SpeexDSP experiment, and existed again with a different grant). Confirmed:

```bash
test -e /etc/sudoers.d/openroom-apt && echo exists   # -> (no output) No such file or directory
```

The old VA-API grant was removed when the VA-API work stopped; the AEC grant was
left over (ADR-0030 records SpeexDSP as considered and **not taken**). It is gone
now. `docs/system-changes.md` row 8 and `docs/status-ledger.md` ("The Step 0 clean
state") carry the same closure.

Note what neither rule ever covered: the audio packages in step 0 were installed
with your own sudo, so removing the rule does not affect them.

Nothing else in this checklist needs elevated rights, and `~/.asoundrc` is a
user-level file (deleting it reverts ALSA to having no default device — the
undo is in `docs/system-changes.md`).
