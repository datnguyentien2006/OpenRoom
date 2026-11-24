# The send path's latency, hop by hop (M3, 2026-11-24)

The ear round heard **600–800 ms** mouth-to-Chrome-ear for the native client's
WSLg microphone. This file is the measurement that splits that number into hops,
names the hop the app owns, and states plainly which part the repository cannot
reach.

The instrument is `web/e2e/send-latency.spec.ts`, run by
`scripts\e2e.ps1 -SendLatency` (~78 s, opt-in `ZR_SEND_LATENCY=1`). It publishes
from the real release `zoom-desktop` through the real WSLg default source — the
same leg the ear round heard — and reads each hop **on the side that owns it**,
never from a guess:

| hop | who owns it | where the number comes from |
|---|---|---|
| (i) Windows mic → WSLg RDP | Windows/WSLg | `pactl list sources`, the `RDPSource` line — the PulseAudio source's own configured latency. The RDP transport above it is not visible from inside WSL. |
| (ii) cpal capture callback + ring | **this repo** | the client's `audio send` line: `period_frames`/`period_ms` (the granted device period), `dev_delay_ms` plus `dev_delay_p50_ms`/`dev_delay_p95_ms` (the backend's own capture-to-callback gap), `capture_queue_ms_avg/max` (the ring backlog the send path reads) |
| (iii) Opus framing + encode | **this repo** | the same line: `frame_age_ms_avg/max` (a frame's oldest sample at the moment of the write), `encode_us_avg` |
| (iv) str0m SFU forwarding | `zoomd` | the once-a-minute `sfu audio residence` line: UDP receive → subscriber send turn (`audio_res_*`, `audio_handoff_*`) |
| (v) Chrome WebRTC playout | Chrome | the receiver's `inbound-rtp`: `jitterBufferDelay / jitterBufferEmittedCount` |

## The three receipts

Column 1 is a **configuration** A/B — the legacy `BufferSize::Default` capture
buffer against the shipped 10 ms period, both on the `6a196a9` build. Column 2 is
that commit's shipped default. Column 3 is the same shipped default after the L2b
work. Every number is from its own run; none is derived from another column.

| hop (ms) | legacy, `ZR_CAPTURE_PERIOD_MS=0` (`6a196a9`) | `6a196a9` shipped | **after-L2b shipped** |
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
  that framing wait, not a queue. The measured lever is 10 ms Opus frames, which
  would take ~9 ms off this hop and give Chrome a 2-packet floor, but it changes
  the wire framing, the packet rate and every interop assumption, so it is named
  here as the next lever rather than smuggled into this round.
- **`rtp_dropped` 5 → 0.** The legacy count was the same burstiness that held the
  SFU response for a poll interval; with same-pass forwarding the subscriber's
  queue no longer overflows on localhost.

## The PulseAudio knob (`PULSE_LATENCY_MSEC`) and the capture period

The directive asked for the `PULSE_LATENCY_MSEC` before/after and its
overrun/crackle threshold. It was measured with the device probe
(`crates/zoom-client-media/examples/audio_device.rs capture 8`), two reps of an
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

What *is* deterministic is the period: `ZR_CAPTURE_PERIOD_MS=0`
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
  the operator's ear estimate. That figure is withdrawn. The two OS legs must sum
  to 600–800 − 99 ≈ **500–700 ms** because they are the only parts outside the
  instrument, but their split, and each one's own delay, are not measured here.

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
  `crates/zoom-client-media/src/device.rs` and exposed three ways:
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
$env:ZR_SEND_LATENCY_LABEL='legacy'; $env:ZR_CAPTURE_PERIOD_MS='0'
.\scripts\e2e.ps1 -SendLatency
Remove-Item Env:\ZR_CAPTURE_PERIOD_MS
$env:ZR_SEND_LATENCY_LABEL='after-l2b'
.\scripts\e2e.ps1 -SendLatency
```

Each run writes `docs/perf/raw/send-latency-<label>-<stamp>.txt`. The device probe
is `cargo run -p zoom-client-media --features audio-device --release --example
audio_device -- capture 8`, and it honours `ZR_CAPTURE_PERIOD_MS` and
`PULSE_LATENCY_MSEC` from the environment.
