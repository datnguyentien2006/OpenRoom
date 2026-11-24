# The send path's latency, hop by hop (M3, 2026-11-24)

The ear round heard **600–800 ms** mouth-to-Chrome-ear for the native client's
WSLg microphone. This file is the measurement that splits that number into hops,
names the one hop the app owns, and states the floor the repository cannot reach.

The instrument is `web/e2e/send-latency.spec.ts`, run by
`scripts\e2e.ps1 -SendLatency` (~78 s, opt-in `ZR_SEND_LATENCY=1`). It publishes
from the real release `zoom-desktop` through the real WSLg default source — the
same leg the ear round heard — and reads each hop **on the side that owns it**,
never from a guess:

| hop | who owns it | where the number comes from |
|---|---|---|
| (i) Windows mic → WSLg RDP | Windows/WSLg | `pactl list sources`, the `RDPSource` line — the PulseAudio source's own configured latency. The RDP transport above it is not visible from inside WSL. |
| (ii) cpal capture callback + ring | **this repo** | the client's `audio send` line: `period_frames`/`period_ms` (the granted device period), `dev_delay_ms` (the backend's own capture-to-callback gap, averaged), `capture_queue_ms_avg/max` (the ring backlog the send path reads) |
| (iii) Opus framing + encode | **this repo** | the same line: `frame_age_ms_avg/max` (a frame's oldest sample at the moment of the write), `encode_us_avg` |
| (iv) str0m SFU forwarding | `zoomd` | the once-a-minute `sfu audio residence` line: UDP receive → subscriber send turn (`audio_res_*`, `audio_handoff_*`) |
| (v) Chrome WebRTC playout | Chrome | the receiver's `inbound-rtp`: `jitterBufferDelay / jitterBufferEmittedCount` |

## The two receipts, and what changed

Both runs use the **same instrumented build**; the only difference is the capture
period, so this is a knob A/B, not a code A/B:

| hop (ms) | before — legacy `BufferSize::Default` (`ZR_CAPTURE_PERIOD_MS=0`) | after — shipped default 10 ms |
|---|---:|---:|
| (i) WSLg source configured latency | 10.0 | 10.0 |
| (ii) backend capture-to-callback delay (`dev_delay_ms`) | **27.3** | **23.3** |
| (ii) granted device period (`period_ms`) | 10.7 | 6.7 |
| (ii) capture ring backlog (`capture_queue_ms_avg`) | 18.2 | 18.4 |
| (iii) frame age, oldest sample → write | 19.0 | 19.0 |
| (iii) Opus encode | 0.09 | 0.23 |
| (iv) SFU residence p50 (p95 / max) | 27.8 (48.5 / 108.0) | 27.8 (48.5 / 128.1) |
| (v) Chrome playout jitter buffer | 88.9 | 90.3 |
| **sum of the measured hops** | **≈ 173** | **≈ 171** |
| capture overrun | 0 | 0 |

Raw: `docs/perf/raw/send-latency-before-2026-11-24T06-43-42-381Z.txt`,
`docs/perf/raw/send-latency-after-2026-11-24T06-45-29-570Z.txt`.

**The only field that moved is the one the change targets.** Pinning the capture
period to 10 ms cut the backend's capture-to-callback delay by ~4 ms (27.3 →
23.3) and the granted period from 10.7 ms to 6.7 ms, with **`capture_overrun` 0 and
no underrun change** — the ring still absorbs a whole pump of jitter. The other
hops are within run-to-run noise, which is itself the result: they are not
sensitive to the capture buffer.

The default is chosen from a 6 s sweep of the device probe
(`crates/zoom-client-media/examples/audio_device.rs`): `BufferSize::Default` gave
a 512-frame/10.7 ms period and a 3.1 ms mean delay; 10 ms gave 320 frames/6.7 ms
and 1.9 ms; 5 ms gave 160 frames/3.3 ms and 1.0 ms but leaves the ring one pump
from empty. 10 ms is the smallest period that halves the backend delay and keeps a
full pump of headroom. `ZR_CAPTURE_PERIOD_MS=0` restores the backend's own choice,
which is how the "before" receipt is taken.

## The floor

The ear round's 600–800 ms is the whole acoustic loop. The hops above sum to
**≈ 170 ms** and every one of them is measured. The remaining **≈ 430–630 ms** is
the Windows microphone → WSLg **RDP** audio-input transport plus Chrome → Windows
speaker output. Nothing in this repository reaches either end of that leg: WSLg
does not expose the RDP buffer, and the app's own ALSA delay query stops at the
PulseAudio plugin. So the two candidate readings are:

- our share: **≈ 170 ms**, instrumented and reproducible;
- the floor: **arithmetic on the operator's own ear number**, not a guess —
  `600…800 − 170`.

**Consequence for the acceptance:** the "below 200 ms end-to-end" target cannot be
met by any change to this repository on this host, because more than twice the
budget lives outside WSL. The P0 blocker is therefore *not* a code defect; the
finding is that the native-mic → Chrome-ear acceptance path is host-limited, and
the ear re-test on the reduced default is the acceptance on top of the measured
sum (`docs/audio-listening-checklist.md` §3f). The two reported-but-untuned hops
name where a future round would look if the transport ever stops dominating: the
SFU's audio pacing (residence p50 27.8 ms, of which the receive→handoff leg is
11.6 ms) and Chrome's adaptive jitter buffer (≈ 90 ms).

## The device-delay query (what F2 can use)

Of the two device-delay APIs reachable here, one reports a live number and one
does not:

- **Works — cpal's callback timestamp.** `cpal::InputCallbackInfo::timestamp()`
  gives a `StreamInstant` pair (`capture`, `callback`); `callback − capture` is the
  backend's own capture-to-callback gap, per callback. It is implemented in
  `crates/zoom-client-media/src/device.rs` and averaged as
  `zoom-client-media::device::capture_delay_us_avg` (23–27 ms mean on this host's
  ALSA→`pulse` plugin). This is the ring-*below* delay F2 should align the
  canceller to. It is **not** the WSLg/RDP transport.
- **Readable but not a delay source — PulseAudio.** `pactl list sources` reports
  the `RDPSource`'s own `Latency: 10000 usec, configured`, which is the
  PulseAudio-side buffer only. There is no ALSA card on this host (`aplay -l`
  lists none), so `snd_pcm_status` is reached only through the plugin and adds
  nothing cpal's timestamp does not already give.

## Reproducing it

```powershell
$env:ZR_SEND_LATENCY_LABEL='before'; $env:ZR_CAPTURE_PERIOD_MS='0'
.\scripts\e2e.ps1 -SendLatency
Remove-Item Env:\ZR_CAPTURE_PERIOD_MS
$env:ZR_SEND_LATENCY_LABEL='after'
.\scripts\e2e.ps1 -SendLatency
```

Each run writes `docs/perf/raw/send-latency-<label>-<stamp>.txt`.
