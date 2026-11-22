# Ear results — 2026-11-22 (the six labelled captures)

**Source: operator, by ear.** The recordings were taken at the sink monitor, i.e.
*before* the WSLg/RDP leg, so the verdict is the application's output and not the
host's playback path. Speech was intelligible in all six. The WAVs stay in
`zr-ear/` (gitignored, never committed); this file is the record, as the operator
wrote it.

The point of the two rounds is a **change**: between them the default buffer went
from clean to the worst of its set, so something after `7ba910c` is a candidate
regression (or the run conditions differed).

## Test 1 — build `7ba910c`, before the pacer fix

| Capture | Buffer | Ear verdict |
|---|---|---|
| `ear-2026-11-22T05-50-19.wav` | default | **CLEAN** |
| `ear-2026-11-22T06-05-12.wav` | 40 ms | heavy buzz and distortion |
| `ear-2026-11-22T06-11-24.wav` | 60 ms | heavy buzz and distortion |

Confound, already fixed: in these runs `parec` inherited `PULSE_LATENCY_MSEC`, so
the recorder's buffer was as tight as the client's. From `e269712` on, `parec` is
launched with `env -u PULSE_LATENCY_MSEC` and the variable reaches the client
only.

## Test 2 — after `e269712`, `parec` env unset

| Capture | Buffer | Ear verdict |
|---|---|---|
| `ear-2026-11-22T15-29-09.wav` | default | quite loud crackling/popping — **the loudest of the three** |
| `ear-2026-11-22T15-38-24.wav` | 40 ms | still quite loud crackling, slightly quieter |
| `ear-2026-11-22T15-44-14.wav` | 60 ms | noticeable crackling, the quietest, still present |

The client counters for Test 2 were not pasted; the run directories under
`/tmp/zr-ear/` were gone by the time they were looked for, so the counter
columns for these three are **not available** and are not quoted anywhere.

## The calibrated metric on the six (spec 2.2)

`scripts/audio-crackle-metric.py --calibrate zr-ear` — second-difference
outliers normalised by a 40 ms local RMS, `k = 0.8`, 10 ms refractory, n = 6,
330 s each:

| Capture | Events | Events/min | Peak step |
|---|---:|---:|---:|
| T1 default (clean) | 15,133 | 2,750.9 | 74.3 % FS |
| T1 40 ms (buzzy) | 21,170 | 3,848.8 | 27.8 % FS |
| T1 60 ms (buzzy) | 20,985 | 3,815.2 | 21.8 % FS |
| T2 default (loud) | 10,709 | 1,946.5 | 88.6 % FS |
| T2 40 ms (mid) | 5,609 | 1,019.7 | 18.2 % FS |
| T2 60 ms (quiet) | 3,666 | 666.5 | 38.9 % FS |

Orderings, as required:

- **Test 1:** default 15,133 **<** 40 ms 21,170 ≈ 60 ms 20,985 — holds, margin
  **1.39×** (the nearer of the two).
- **Test 2:** default 10,709 **>** 40 ms 5,609 **>** 60 ms 3,666 — holds, margin
  **1.53×**.

### The caveat that matters for 2.6

The metric is **relative to the local envelope**, so it is a property of the
defect and not of the level — that is why it reproduces each round's ordering.
But its *absolute* count also tracks the speech, and the two rounds are different
speech: the T1 "clean" default reads **more** events than the T2 "loud" default
(15,133 vs 10,709). Comparing a new capture's count against the T1 default
therefore answers "is this as clean as that one", which is the criterion the
operator set — **not** "does it sound like the T2 default", which no count can
settle. The ear remains the ground truth for the cross-round judgement.