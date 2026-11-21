# Ear re-test — 2026-11-21

**Source: operator, by ear.** Reproduced verbatim below. The drill and the probe
measure the wire; only the ear settles the sound, so this is the acceptance
record, kept as the operator wrote it.

Build under test: `zoom-desktop` post-`d607d1d` (the shipped latency fix), run in
WSL against `zoomd` in WSL, output through WSLg's `RDPSink` to Windows.

---

## A. Shipped build, default Pulse buffer, ~6 min (18,001 packets)

Speech clean; no buzz, distortion or dropouts, none after 10 s and 30 s
silences; no startup click; delay constant ~1.0 s, unchanged by Chrome mic
mute/unmute. => the original defect is fixed.

## B. `paplay --latency-msec=40`

Buffer Latency 30.2 ms, Sink Latency 45.4 ms; sounded instantaneous. => WSLg is
NOT locked to 0.8-1.0 s; the earlier "the host buffers it" held only for the
default 1.96 s request.

## C. `zoom-desktop` with `PULSE_LATENCY_MSEC=40`, ~5 min (15,011 packets)

Sink input buffer 32.2 ms, sink latency 150.7 ms (RDPSink configured 10 ms); ear
0.6-0.8 s constant; a FAINT buzz/crackle audible.

Per minute 1..5: path underruns (cumulative) 155/183/243/293/299; ring catchups
212/371/528/653/805; ring resyncs 0/1/1/2/3; device_ms 34.7/9.3/14.7/20.0/33.3;
mouth_to_ear_ms 194.7/127.5/147.6/201.2/224.2; minute 1: path resyncs=2,
forced_skip_frames=14,248 (~0.3 s), ratio=0.999000; minute 5: ratio=0.999018,
ratio_clamped=11,813 of 15,000 blocks (79%), dropped_frames=0, capped=0.
Default-buffer run: 6-15 path underruns over the same span.

---

The readings above are the acceptance evidence for this round. The wire-level
companions — the 600 s marker drill and the 120 s corroboration — are
`audio-latency-fixed-*`, `audio-latency-rootcause-*` in this directory.
