# The send path's latency, hop by hop (M3, 2026-11-24)

The ear round heard **600–800 ms** mouth-to-Chrome-ear for the native client's
WSLg microphone. This file is the measurement that splits that number into hops,
names the hop the app owns, and states plainly which part the repository cannot
reach.

The instrument is `web/e2e/send-latency.spec.ts`, run by
`scripts\e2e.ps1 -SendLatency` (~78 s, opt-in `OPENROOM_SEND_LATENCY=1`). It publishes
from the real release `openroom-desktop` through the real WSLg default source — the
same leg the ear round heard — and reads each hop **on the side that owns it**,
never from a guess. `OPENROOM_CLIENT_OS=native` swaps the WSLg client for the Windows
`openroom-desktop.exe` (the WASAPI leg the native ear round heard): hop (i) is then the
capture probe's receipt rather than `pactl`, and the process sample reports `n/a`
because Windows has no `/proc`.
`docs/perf/raw/windows-native-audio-2026-11-26.txt` §5 uses that branch for the
2026-11-26 before/after. Each hop and the side that owns it:

| hop | who owns it | where the number comes from |
|---|---|---|
| (i) Windows mic → WSLg RDP | Windows/WSLg | `pactl list sources`, the `RDPSource` line — the PulseAudio source's own configured latency. The RDP transport above it is not visible from inside WSL. |
| (ii) cpal capture callback + ring | **this repo** | the client's `audio send` line: `period_frames`/`period_ms` (the granted device period), `dev_delay_ms` plus `dev_delay_p50_ms`/`dev_delay_p95_ms` (the backend's own capture-to-callback gap), `capture_queue_ms_avg/max` (the ring backlog the send path reads) |
| (iii) Opus framing + encode | **this repo** | the same line: `frame_age_ms_avg/max` (a frame's oldest sample at the moment of the write), `encode_us_avg` |
| (iv) str0m SFU forwarding | `openroomd` | the once-a-minute `sfu audio residence` line: UDP receive → subscriber send turn (`audio_res_*`, `audio_handoff_*`) |
| (v) Chrome WebRTC playout | Chrome | the receiver's `inbound-rtp`: `jitterBufferDelay / jitterBufferEmittedCount` |

## The three receipts

Column 1 is a **configuration** A/B — the legacy `BufferSize::Default` capture
buffer against the shipped 10 ms period, both on the `6a196a9` build. Column 2 is
that commit's shipped default. Column 3 is the same shipped default after the L2b
work. Every number is from its own run; none is derived from another column.

| hop (ms) | legacy, `OPENROOM_CAPTURE_PERIOD_MS=0` (`6a196a9`) | `6a196a9` shipped | **after-L2b shipped** |
|---|---:|---:|---:|
| (i) WSLg source configured latency | 10.0 | 10.0 | 10.0 |
| (ii) backend capture-to-callback delay | 27.3 (mean) | 23.3 (mean) | **31.5 p50 / 88.2 p95** |
| (ii) granted device period (`period_ms`) | 10.7 | 6.7 | 6.7 |
| (ii) capture ring backlog (`capture_queue_ms_avg/max`) | 18.2 / 74 | 18.4 / 86 | **10.2 / 53** |
| (iii) frame age, oldest sample → write | 19.0 | 19.0 | 19.4 |
| (iii) Opus encode | 0.09 | 0.23 | 0.10 |
| (iv) SFU residence, p50 (p95 / max) | 27.8 (48.5 / 108.0) | 27.8 (48.5 / 128.1) | **0.035 (0.089 / 0.292)** |
| (v) Chrome playout jitter buffer | 88.9 | 90.3 | **37.8** |
| **sum of the measured hops** | **≈ 173** | **≈ 171** | **≈ 99** |
| `capture_overrun` | 0 | 0 | **0** |
| `rtp_dropped` | 5 | 5 | **0** |

Raw: `docs/perf/raw/send-latency-before-2026-11-24T06-43-42-381Z.txt`,
`send-latency-after-2026-11-24T06-45-29-570Z.txt`, and
`send-latency-after-l2b-final-2026-11-24T12-43-13-417Z.txt`.

The final column is one run; the four after-L2b runs land in **99–108 ms** of
summed hops. Chrome's playout in those four is 37.8, 47.0, 47.2 and 50.6 ms — it
moves run to run, so the target figure is the distribution, not the best one.

## What moved, and what did not

- **(iv) SFU residence, 27.8 ms → 0.035 ms.** The fan-out ran *after* the client
  loop, so a subscriber transmitted a forwarded packet only on its next turn — a
  whole poll interval late. `poll_all` now sweeps, forwards and sweeps again
  (bounded to 4 passes), so the write and the transmit share one call. The
  receive→hand-off sub-leg fell with it (11.6 ms → 0.033 ms), i.e. the residence
  was almost entirely the wait for the subscriber's turn, not the depacketiser.
- **(ii) capture ring backlog, 18.4 ms → 10.2 ms.** The media loop blocked 20 ms
  per pass and the ring filled behind it; `PUMP_WAIT` is now 5 ms, near one
  granted period. `capture_overrun` stayed 0, so the shallower read did not starve
  the device.
- **(v) Chrome playout, 90.3 ms → 37.8–50.6 ms.** Not a Chrome setting: once the
  SFU stopped batching the arrivals, the receiver's adaptive jitter buffer sized
  itself smaller. We cannot push it lower from this side — announcing a 30 ms
  playout-delay cap instead of the shipped 60 ms changed nothing (47.0 ms against
  47.2 ms, receipt `send-latency-playout30-…`), so the cap does not bind below
  Chrome's own floor and stays at 60.
- **(iii) frame age, 19.0 ms → 19.4 ms — unchanged, and expected.** A 20 ms Opus
  frame's oldest sample is ~20 ms old when the frame completes; `frame_age` is
  that framing wait, not a queue. The lever is 10 ms Opus frames; it was measured
  in L2c (below): it halves this hop but makes Chrome buffer 150–250 ms, so the
  20 ms default is kept and 10 ms is an opt-in knob.
- **`rtp_dropped` 5 → 0.** The legacy count was the same burstiness that held the
  SFU response for a poll interval; with same-pass forwarding the subscriber's
  queue no longer overflows on localhost.

## L2c: the PulseAudio audit, the audio-first loop, and the 10 ms benchmark

After L2b the operator's ear still heard the native path ~300–400 ms slower than
a same-machine **Chrome-to-Chrome** control (Chrome tab 1 → `openroomd` → Chrome tab
2, which never touches WSLg's microphone and lands at ~200–300 ms). That isolates
the extra time to the WSLg/native capture leg, so L2c audited that leg directly.

### The PulseAudio audit (no `sudo`, no system edits)

With the real `openroom-desktop` capturing through cpal, `pactl list source-outputs`
and a direct `parec` were compared on the same `RDPSource`:

| reader | granted `Buffer Latency` | granted `Source Latency` |
|---|---:|---:|
| cpal (ALSA→Pulse shim, the product) | 187 µs | 10000 µs |
| `parec --latency-msec=5/10/20/40` (direct libpulse) | 0 µs | 10000 µs |

The source grants a **constant 10 ms** `Source Latency` to every reader regardless
of the requested latency; the ALSA shim cpal uses adds only **~0.19 ms** of buffer
latency. A direct-`libpulse` capture path would therefore save at most ~0.19 ms,
and it cannot be built without `libpulse-dev`, which is **not installed** (only the
runtime `libpulse0` is present) and would need `sudo apt install` — so it is named
in "what only you can do", not implemented. The RDPSource's 10 ms plus the RDP
transport above it is the hop (i) floor, unchanged.

### The audio-first loop

`pipeline.step` decodes every video frame in the received burst, which in a busy
room occupies the media thread for tens of milliseconds inside one call; the audio
send path pumped *after* that step, so a long decode was added whole to the next
frame's age. The microphone is now drained and sent **before** the step, and while
publishing the socket wait is 2 ms instead of 5 ms. `capture_queue_ms_max` and
`frame_age_ms_max` did **not** collapse to single digits: the remaining tail is the
RDPSource's own burst (see `dev_delay_p95` = 87–112 ms), which fills the ring faster
than any poll can drain and is upstream of this code. The loop change removes one
structural delay source; it does not fix the burst.

### The 20 ms vs 10 ms benchmark (the framing lever)

`OPENROOM_OPUS_FRAME_MS=10` sends 10 ms frames. It halves the framing hop but Chrome's
playout buffer reacts badly to the doubled, tightly-spaced packet rate:

| hop (ms) | `2f42cc7` (L2b) | after-L2c, 20 ms | after-L2c, 10 ms (run 1 / run 2) |
|---|---:|---:|---:|
| (i) WSLg source configured latency | 10.0 | 10.0 | 10.0 / 10.0 |
| (ii) backend capture-to-callback, p50/p95 | 31.5 / 88.2 | 57.9 / 103.9 | 29.3 / 87.3 · 56.1 / 111.5 |
| (ii) granted period | 6.7 | 6.7 | 6.7 / 6.7 |
| (ii) capture ring backlog avg/max | 10.2 / 53 | 9.8 / 46 | 9.9 / 46 · 9.9 / 46 |
| (iii) frame age avg (max) | 19.4 | 19.4 (64.0) | 9.7 (26.7) · 9.7 (58.3) |
| (iii) Opus encode avg | 0.10 | 0.17 | 0.07 · 0.11 |
| (iv) SFU residence p50/p95 | 0.035 / 0.089 | 0.040 / 0.096 | 0.028 / 0.079 · 0.030 / 0.096 |
| (v) Chrome playout jitter buffer | 37.8 | **25.9** | **152.9 · 247.9** |
| **sum of the measured hops** | **≈ 99** | **≈ 113** | **≈ 202 · ≈ 324** |
| `capture_overrun` / `rtp_dropped` | 0 / 0 | 0 / 0 | 0 / 0 · 0 / 0 |

The sum is `(i) + (ii backend capture-to-callback, p50) + (iii frame age) + (iii
encode) + (iv residence p50) + (v playout`, the same six terms that made the
after-L2b ≈99; the granted period and the ring backlog are sub-parts of hop (ii)
and are shown, not added twice. The 20 ms run's prose below says "~120 ms": that
is the same run with the 9.8 ms ring backlog added (≈123), the arithmetic the
earlier paragraph used. The 10 ms rows are dominated by Chrome's playout buffer,
not by the send path.

10 ms takes ~10 ms off hop (iii) and moves `rtp_dropped`/`capture_overrun` by
nothing — but Chrome's adaptive buffer grew from ~26 ms to 153 ms and then 248 ms
across two runs. The net is **worse**, reproducibly, so **20 ms stays the default
and 10 ms stays an opt-in knob** (`OPENROOM_OPUS_FRAME_MS=10`), not a shipped change.

The `dev_delay` (hop ii) is the least stable number in every run: across L2b and
the three L2c runs its **p50 spans 29–58 ms and its p95 spans 87–111 ms**, because
the WSLg `RDPSource` delivers in bursts below this process. Column 2's 57.9 ms p50
is the high end of that band, which is why its summed hops (~113, ≈123 with the
ring backlog) sits above L2b's 98.8 and must not be read as a regression from the
loop change. The band is the measurement's noise floor, not a product change.

### After the audio send thread split (Step 4 safety)

The microphone's capture, encode and RTP send were moved off the media loop onto
their own thread (`zr-audio-send`), so what the video decoders and the camera are
doing cannot age a capture frame. Two runs on the same build, same knobs as the
L2c 20 ms column:

| hop (ms) | after-L2c, 20 ms (`ca05150`) | thread split, run 1 | thread split, run 2 |
|---|---:|---:|---:|
| (ii) backend capture-to-callback, p50/p95 | 57.9 / 103.9 | 49.0 / 102.0 | 35.8 / 58.8 |
| (ii) capture ring backlog avg/max | 9.8 / 46 | 8.7 / 33 | 8.6 / 33 |
| (iii) frame age avg (max) | 19.4 (64.0) | 19.6 (29.0) | 19.6 (32.5) |
| (iii) Opus encode avg | 0.17 | 0.13 | 0.10 |
| (iv) SFU residence p50/p95 | 0.040 / 0.096 | 0.034 / 0.081 | 0.030 / 0.080 |
| (v) Chrome playout jitter buffer | **25.9** | 46.9 | **30.2** |
| **sum of the measured hops** | **≈ 113** | **≈ 126** | **≈ 96** |
| `capture_overrun` / `rtp_dropped` / `encode_errors` | 0 / 0 / 0 | 0 / 0 / 0 | 0 / 0 / 0 |

No regression. The hop the split targets — how long a frame waits inside the
process — is the one that tightened: capture ring max **46 → 33 ms**, frame age max
**64.0 → 29.0/32.5 ms**, with `capture_overrun` 0 in every run (an overrun is the
queue overflowing, i.e. the symptom a stalled send path would produce). Chrome's
playout buffer is the noisy term, not ours: across the ten send-latency runs on
this host it has read 26, 30, 38, 47, 47, 51, 89, 90, 153 and 248 ms, so run 1's
46.9 sits mid-band and run 2's 30.2 sits near the L2c low. The dotted terms are
inside the `dev_delay` band above: run 1's 49.0 p50 alone accounts for ~13 ms of
its 30 ms gap to run 2.

These are also the first receipts to carry `aec_dev_delay_ms` and
`aec_est_delay_ms` from the F2 wiring. In **these two runs** the device layer
reported 0.0 ms of its own delay (`aec_dev_delay_ms=0.0`, `aec_est_delay_ms=183.5`):
the open-time snapshot had no `InputCallbackInfo` timestamp yet, so the device
half read zero while the estimator tracked ~183 ms of play-to-capture — that
unmeasured WSLg capture leg plus the speaker buffer. The later under-video run
(§"Under video load (Step 4)") recomputes the device half every tick and reads the
non-zero 480.3 ms; the 0.0 here is the old open-time snapshot, not a
contradiction.

### Under video load (Step 4)

The Step 4 question is not "how fast is video" but "does video make audio worse".
One run with `OPENROOM_CAMERA=synthetic`, so the client publishes both simulcast layers
and the microphone at once (`-SendLatency`, label `under-video`):

| quantity | value |
|---|---:|
| (ii) backend capture-to-callback, p50/p95 | 27.0 / 38.5 ms |
| (ii) capture ring backlog avg/max | 8.5 / 33 ms |
| (iii) frame age avg (max) | 20.9 (43.2) ms |
| (iii) Opus encode | 0.32 ms |
| (iv) SFU audio residence p50/p95 | 0.052 / 0.187 ms |
| (v) Chrome playout jitter buffer | 38.1 ms |
| **sum of the measured hops** | **≈ 95 ms** |
| `capture_overrun` / `rtp_dropped` / `encode_errors` | **0 / 0 / 0** |

Audio does not regress under video: the summed hops land inside the no-video
band (99–108 ms of summed hops across the four after-L2b runs; 95–126 across the
thread-split runs, whose Chrome term is the noisy one), and the three audio
counters that a stalled send path would move are all **0**. The video encoder's
own once-a-10-s line, from the same run:

| quantity | value |
|---|---:|
| `q` 320x180 encode, avg (last) | 1.82 (0.82) ms |
| `h` 640x360 encode, avg (last) | 4.13 (2.08) ms |
| frame budget at 30 fps | 33.33 ms |
| governor | `full`, EMA 4.89 ms, 0 demotions, 0 promotions |
| `encode_errors` / `governor_skips` / `queue_dropped` | 0 / 0 / 28 |
| client process while audio+video are live | **2.455 cores**, VmRSS **224.9 MiB** (10 s `/proc` sample) |
| `aec_dev_delay_ms` / `aec_est_delay_ms` | 480.3 / 196.8 ms |

Two numbers to read plainly. `queue_dropped=28` is the bounded video queue doing
its job — a stale video frame is dropped rather than queued in front of audio, and
the far side asks for a keyframe. The run's `pli_to_keyframe_ms_max=1610.7` is the
**startup** PLI (the Chrome receiver joins, the SFU asks for a keyframe, the
publisher's first picture is still opening): the steady-state bound is the
`-Native` layer-switch case (`pli_keyframes` grows, request→IDR < 2000 ms) and the
`video.rs` unit test (< 1000 ms), not this first-picture outlier. `aec_dev_delay_ms`
is now non-zero (480.3 ms) because the F2 fix recomputes the device delay every
tick from the live capture + output delay; the earlier 0.0 ms was the
open-time snapshot.

Raw: `docs/perf/raw/send-latency-under-video-2026-11-25T04-37-04-837Z.txt`.

**The defect-1 before/after pair (`OPENROOM_CAMERA=synthetic`).** The Step 4 manual
check saw the unbounded video drain double `capture_queue_ms_max` (33 → 66 ms)
with audible crackle; the drain is now capped at two access units per pass, and
the deterministic proof of that bound is the unit test
`a_video_burst_cannot_lengthen_an_audio_pass`. The three machine runs taken as
the receipt pair do **not** reproduce the 66 ms — the capture-queue maximum reads
26 / 33 / 33 ms — and the receiver-side concealment the fix targets is inside
this host's run-to-run noise:

| run | binary | `capture_queue_ms_max` | Chrome `concealmentEvents` | `concealedSamples` |
|---|---|---:|---:|---:|
| before | `55ba0d0` (unbounded drain) | 26 ms | 1 | 120 |
| after 1 | `58cdc09` (bounded) | 33 ms | 0 | 0 |
| after 2 | `58cdc09` (bounded) | 33 ms | 1 | 120 |

One concealment event per 78 s is not the crackle scale and appears on either
binary, so the pair proves **no regression under video**, not the fix;
`capture_overrun`/`rtp_dropped`/`encode_errors` are 0 in all three. Raw:
`docs/perf/raw/send-latency-before-video-55ba0d0-2026-11-25T14-40-09-923Z.txt`,
`docs/perf/raw/send-latency-after-video-58cdc09-2026-11-25T15-03-38-805Z.txt`,
`docs/perf/raw/send-latency-after-video-58cdc09-run2-2026-11-25T15-05-53-850Z.txt`.

## The PulseAudio knob (`PULSE_LATENCY_MSEC`) and the capture period

The directive asked for the `PULSE_LATENCY_MSEC` before/after and its
overrun/crackle threshold. It was measured with the device probe
(`crates/openroom-client-media/examples/audio_device.rs capture 8`), two reps of an
8 s window per setting, and the honest answer is that **it is not a capture lever
on this host**: the ALSA `pulse` plugin grants the same 320-frame (6.7 ms) period
at every requested latency, and the delay distribution does not move.

| `PULSE_LATENCY_MSEC` | granted period | rep 1 p50 / p95 (ms) | rep 2 p50 / p95 (ms) |
|---|---|---:|---:|
| unset | 320 frames / 6.7 ms | 11.5 / 73.4 | 66.4 / 142.0 |
| 40 | 320 / 6.7 | 2.4 / 158.4 | 10.9 / 79.2 |
| 20 | 320 / 6.7 | 42.8 / 167.6 | 15.5 / 151.7 |
| 10 | 320 / 6.7 | 20.6 / 116.6 | 53.1 / 152.7 |
| 5 | 320 / 6.7 | 12.2 / 82.3 | 63.1 / 144.0 |

The apparent effect of one earlier 6 s sweep (a 10 ms request reading 2 ms) does
not survive repetition: six-second *means* of identical configurations came out
22.0 / 4.0 / 62.7 ms unset, 1.0 / 6.4 / 18.0 at a 5 ms period and 9.2 / 3.8 /
26.0 at 10 ms. The gap is bimodal — an ALSA fragment plus the WSLg RDP source's
burstiness — so a mean is not a number to quote, which is why the client now
reports p50/p95 as well.

What *is* deterministic is the period: `OPENROOM_CAPTURE_PERIOD_MS=0`
(`BufferSize::Default`) grants 512 frames / 10.7 ms; 10 ms grants 320 / 6.7; 5 ms
grants 160 / 3.3. The 10 ms default is kept because 5 ms buys no measurable delay
(the same noise band) and leaves the ring a pump shallower.

So the earlier in-process `PULSE_LATENCY_MSEC=10` default was removed rather than
shipped on an artefact. On *playback* the knob is real — the accepted ear round
(`docs/audio-listening-checklist.md`) is the `unset` row, the cleanest sound, and
`PULSE_LATENCY_MSEC=40` was already heard as a faint buzz with more underruns — so
setting it silently in the client would have risked crackle the operator did not
ask for, for no measured capture gain.

## The floor

The ear round's 600–800 ms is the whole acoustic loop. The hops above sum to
**≈ 99 ms** (99–108 across the four after-L2b runs) and every one of them is
measured. The remainder is the Windows microphone → WSLg **RDP** input transport
plus Chrome → Windows speaker output, and it is **UNMEASURED**:

- no probe inside WSL can timestamp either end. The app's own ALSA delay query
  stops at the PulseAudio plugin; `pactl` reports only the source's configured
  latency (10 ms); and the RDP transport is upstream of the server's source
  buffer, so nothing the WSL side reads contains it.
- the previous "≈ 430–630 ms of WSLg RDP" was `600…800 − 170`, i.e. arithmetic on
  the operator's ear estimate. A later `500–700 ms` figure was the same
  subtraction against the 99 ms sum. Both are withdrawn: neither OS leg is
  measured, each is **UNMEASURED**, and only the operator's ear and the
  Chrome-to-Chrome control speak to their size.

An optional probe would need a **physical acoustic path** — the headphones off,
the speaker audible to the microphone — because neither leg exposes a timestamp
inside WSL. Playing a chirp on the Windows default output while recording the
Windows default input and cross-correlating the two yields the speaker → room →
microphone loop, which contains the RDP output leg, the room and the RDP input leg
together and therefore cannot separate them. It is not part of this round's
acceptance and was not run; the ear re-test (paste-ready commands below) remains
the acceptance on top of the measured sum.

## The device-delay query (what F2 can use)

Of the two device-delay APIs reachable here, one reports a live number and one
does not:

- **Works — cpal's callback timestamp.** `cpal::InputCallbackInfo::timestamp()`
  gives a `StreamInstant` pair (`capture`, `callback`); `callback − capture` is the
  backend's own capture-to-callback gap, per callback. It is implemented in
  `crates/openroom-client-media/src/device.rs` and exposed three ways:
  `capture_delay_us_avg` (the mean), and `capture_delay_us_pct(0.50/0.95)` over a
  bounded 4096-sample window. On this host the mean swings 23–68 ms between
  identical 8 s runs, so **F2 should align to the p50, not the mean**: the
  distribution is bimodal and the mean sits between the modes. This is the
  ring-*below* delay; it is **not** the WSLg/RDP transport.
- **Readable but not a delay source — PulseAudio.** `pactl list sources` reports
  the `RDPSource`'s own `Latency: 10000 usec, configured`, the PulseAudio-side
  buffer only. There is no ALSA card on this host (`aplay -l` lists none), so
  `snd_pcm_status` is reached only through the plugin and adds nothing cpal's
  timestamp does not already give.

## Reproducing it

```powershell
# L2b baseline (config A/B): legacy BufferSize::Default vs the shipped 10 ms period
$env:OPENROOM_SEND_LATENCY_LABEL='legacy'; $env:OPENROOM_CAPTURE_PERIOD_MS='0'
.\scripts\e2e.ps1 -SendLatency
Remove-Item Env:\OPENROOM_CAPTURE_PERIOD_MS

# the shipped 20 ms framing (product default)
$env:OPENROOM_SEND_LATENCY_LABEL='20ms'
.\scripts\e2e.ps1 -SendLatency

# the opt-in 10 ms framing benchmark (not shipped; Chrome buffers far more)
$env:OPENROOM_SEND_LATENCY_LABEL='10ms'; $env:OPENROOM_OPUS_FRAME_MS='10'
.\scripts\e2e.ps1 -SendLatency
Remove-Item Env:\OPENROOM_OPUS_FRAME_MS
```

Each run writes `docs/perf/raw/send-latency-<label>-<stamp>.txt`. The device probe
is `cargo run -p openroom-client-media --features audio-device --release --example
audio_device -- capture 8`, and it honours `OPENROOM_CAPTURE_PERIOD_MS` and
`PULSE_LATENCY_MSEC` from the environment.
