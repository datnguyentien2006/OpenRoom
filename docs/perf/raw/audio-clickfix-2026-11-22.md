# The click round on the live path — 2026-11-22

Spec 2.6. The fixes in this round (`conceal.rs`, the jitter tail, the mixer's
soft knee, the device callback) are each proven by a virtual-time scenario in
`crates/openroom-client-media/tests/click_scenarios.rs`. This file is the other half:
the same speech through the **real** path, to check that the product path is not
grossly clicking and to put the calibrated metric on a real capture. What it
shows — and what it cannot — is stated first, because the result is a null one.

## What was run

- **Input (spec 2.1):** `zr-ear/repro-speech.wav`, built by
  `scripts/audio-repro-input.sh` from the clean Test-1 default capture: 10 s of
  that recording's speech + 10 s of digital silence, looped. Chrome replays it as
  its fake microphone (`--use-file-for-fake-audio-capture`), so the *content* is
  the same in every run and no operator is needed. Gitignored, never committed.
- **Path:** Windows Chrome (fake mic) → `zoomd` → native `zoom-desktop`
  (release, `--features audio-device`) → the real cpal device → WSLg `RDPSink` →
  `parec` on `RDPSink.monitor`. Driven by `scripts/audio-latency-real.ps1`, the
  same harness the latency drill uses.
- **Two builds:** the working tree with this round's fixes, and `HEAD`
  (`3edae3b`) built from a `git worktree` into a separate target dir — the
  baseline without the fixes.
- **Two settings:** the shipped default, and `PULSE_LATENCY_MSEC=40` (the setting
  whose ear test was buzzy in Test 1).
- Each capture runs ~334 s of client playback; the metric is taken over the
  **first 300 s** of each (the harness's `parec` runs on to 510 s because its pid
  file is wrong, so the tail is post-client silence and is excluded).

## The numbers (calibrated metric, k = 0.8, 40 ms envelope, 10 ms refractory)

| Run | Build | Setting | Events / 300 s | Events/min | Peak step |
|---|---|---|---:|---:|---:|
| fixed, default | this round | shipped default | 3,718 | 743.6 | **6.3 % FS** |
| baseline, default | `3edae3b` | shipped default | 3,844 | 768.8 | 6.2 % FS |
| fixed, 40 ms | this round | `PULSE_LATENCY_MSEC=40` | 3,778 | 755.6 | 15.6 % FS |
| baseline, 40 ms | `3edae3b` | `PULSE_LATENCY_MSEC=40` | 3,840 | 768.0 | 6.2 % FS |
| **Test-1 clean default** (ear) | `7ba910c` | default | 15,133 / 330 s | 2,750.9 | 74.3 % FS |
| Test-1 40 ms (ear, buzzy) | `7ba910c` | 40 ms | 21,170 / 330 s | 3,848.8 | 27.8 % FS |

Client counters at the 5-minute line (one row per run):

| Run | `path_underruns` | `xruns` | `resyncs` | `plc_frames` | device errors |
|---|---:|---:|---:|---:|---:|
| fixed, default | 12 | 30 | 0 | 0 | 1 |
| baseline, default | 8 | 30 | 0 | 0 | 46 |
| fixed, 40 ms | 30 | 20 | 0 | 0 | 0 |
| baseline, 40 ms | 8 | 24 | 0 | 0 | 29 |

## What it shows

**No gross clicks on either build, at either setting.** The largest single-sample
step is 6.2–6.3 % FS on the default and 6.2 % on the 40 ms baseline; every run
passes the drill's 25 % FS absolute click test. The Test-1 defect produced a
**74.3 % FS** step on the clean default and **27.8 % FS** at 40 ms. **The defect
did not reproduce on this host during these runs.**

**The live metric does not separate the two builds.** Same input, same window:

- default: 3,718 (fixed) vs 3,844 (baseline) — fixed is **3.3 % lower**;
- 40 ms: 3,778 (fixed) vs 3,840 (baseline) — fixed is **1.6 % lower**.

Both are inside run-to-run noise. The reason is arithmetic: with only 8–12 path
underruns per 300 s, the defect contributes O(10) events against a
speech-dominated floor of ~3,800, i.e. under 1 %. The metric was calibrated where
the defect moved **1.4–1.6×** (the ear recordings); it cannot resolve a handful
of concealed underruns in a speech count.

**The "3.7× lower" success claim is UNPROVEN.** The fixed default reads 743.6
events/min against the Test-1 clean default's 2,750.9/min — **3.7× lower** — but
the numbers are not the same input type: the replay is a Chrome fake-mic file,
the Test-1 capture a live microphone, and the replay is 3.7× smoother for the
*same* speech. The matched baseline reads the same as the fixed run. The bound
cannot be judged from this replay; only the operator's live-mic run can settle
it.

## What the fixes rest on instead

`crates/openroom-client-media/tests/click_scenarios.rs` — seven virtual-time runs of
the real `Mixer`, jitter buffer and `BoundaryConceal`, measured with the same
metric: each concealed case is **0 events**, and the same case with the old zero
fill is **> 0**, so the zero is not vacuous. Alongside them, the per-mechanism
unit tests in `conceal.rs`, `jitter.rs`, `mixer.rs` and `callback.rs` pin each
fix individually (the soft knee's transparency at 0.9 FS, the dither's one-LSB
bound, the whole-frame chunk arithmetic). That is the proof that the six
mechanisms work; this live run is the check that they do not break the real path
(the peak step above) and the record of the counters.

## Remaining, for the operator's ear

The matched live pair cannot settle whether the residual is audible, and the
defect did not reproduce here. The acceptance test is the ear, on a live
microphone, with the commands in
[`../../audio-listening-checklist.md`](../../audio-listening-checklist.md) §3b:

```bash
ZR_ROOM=<room-id> bash scripts/audio-capture-listen.sh 5                                  # default
ZR_ROOM=<room-id> PULSE_LATENCY_MSEC=40 bash scripts/audio-capture-listen.sh 5            # 40 ms
ZR_ROOM=<room-id> PULSE_LATENCY_MSEC=60 ZR_AUDIO_JITTER=mean bash scripts/audio-capture-listen.sh 5
```

Record each and run `python3 scripts/audio-crackle-metric.py <wav>`; compare with
`ear-results-2026-11-22.md`. **Peak step is not the defect test:** the
ear-labelled CLEAN Test-1 default reads **74.3 % FS**, the highest of the six,
and a buzzy capture reads 27.8 % FS — peak step is one transient over the
window, not a crackle count. Compare **events/min within one input type**: the
live-mic captures with each other, the Chrome fake-mic replays with each other.
The replay here (743.6/min) and the live-mic Test-1 default (2,750.9/min) are
not comparable.

Raw evidence (harness text, unedited): `audio-latency-clickfix2-*.txt`,
`audio-latency-baseline-*.txt`, `audio-latency-fixed40-*.txt`,
`audio-latency-baseline40-*.txt` in this directory. Their `verdict: FAIL` line is
the **marker-train** verdict, and there is no marker train in a speech file — it
is not a crackle verdict. The crackle numbers are the table above.