#!/usr/bin/env python3
"""The speech-valid crackle metric (spec 2.2).

The old detector (`audio-dropout-scan.py`) is calibrated on *synthetic tone
mixes*: an absolute step relative to full scale. On speech it is not valid — it
fires on ordinary speech onsets (see `docs/desktop-acceptance.md` §3a). This is
the metric that was built to be valid on speech, and it is the one the audio
acceptance round is written on.

The signal in a click/buzz is a *transient*: a curvature in the waveform that is
large relative to how loud the audio is locally. A single sample step is not
enough — ordinary fricatives are full of them — so the metric uses the second
difference and normalises it by a short local envelope:

    event  <=>  |x[n] - 2*x[n-1] + x[n-2]|  >  max(k * rms(x over 40 ms around n),
                                                   floor)

with a refractory of 10 ms so one click is one event, not a burst of adjacent
samples. A second difference is blind to a steady tone and to a slowly varying
envelope, and it suppresses the first-difference response to speech onsets; what
remains above the local level is a discontinuity.

`floor` is -80 dBFS. It exists because a purely relative test has no meaning at
digital silence, where the "local level" is rounding error and any two dust
values produce a large ratio; the six labelled captures have a 16-bit noise floor
well above it, and the calibration below is identical with and without it
(checked at 1e-4, 3e-4 and 1e-3). A synthetic run — a test, a mute, a decayed
concealment tail — is the case it protects.

k = 0.8 at a 40 ms envelope is the calibrated value. The family tested was the
first difference, the second difference, their max and their sum, over envelope
windows of 10 to 40 ms and k from 0.7 to 1.6; 71 of 152 candidates reproduce both
of the operator's orderings, and this one has the best balance on the weaker
test (the first difference at k=1.1, which an earlier version used, does not
reproduce Test 1: 0.59x at 10 ms in that capture set).

Calibration (n = 6, the six labelled ear recordings, `--calibrate`):

    Test 1  default CLEAN  <  40 ms  ~  60 ms         margin 1.39x
    Test 2  default  LOUD  >  40 ms  >  60 ms         margin 1.53x

Test 1's margin is the honest weak one: the buzzy captures are quieter overall
and their buzz sits at 0.3-1.2 kHz, below where the second difference is most
sensitive, so the clean capture's own fricatives narrow the gap. Test 2 is
strong. The metric is *relative* (a property of the defect, not of the level),
so a loud clean capture and a quiet crackly one are not confused.

    # one capture
    scripts/audio-crackle-metric.py ear-2026-11-22T15-29-09.wav
    # a raw stage tap (mono f32, what the debug tap writes)
    scripts/audio-crackle-metric.py tap.jitter.f32 --float32 --rate 48000
    # reproduce the operator's ordering on the six labelled files
    scripts/audio-crackle-metric.py --calibrate /path/to/openroom-ear

`--json` prints one object per input for the run scripts to consume. Exit code
is 0 on success, 1 if an input is missing or unreadable, 2 on a usage error.

Standard library only, deliberately: the gate and the claims check must be able
to run it wherever Python is, without a numpy install.
"""
import argparse
import array
import json
import math
import os
import struct
import sys
import wave

# The calibrated threshold: |second difference| must exceed this multiple of the
# local RMS.
DEFAULT_K = 0.8
DEFAULT_ENV_MS = 40
DEFAULT_REFRACTORY_MS = 10

# The absolute floor under that threshold, in full scale (-80 dBFS). A purely
# relative test has no meaning at digital silence: with an envelope of 1e-30 the
# ratio of any two rounding errors is large, and a synthetic run (a test, a mute,
# a decayed concealment tail) would "click" without making a sound. Real
# captures carry a 16-bit noise floor near 3e-5, well above this, so the floor
# changes nothing on the six labelled recordings — the calibration below holds
# at the same margins with or without it.
DEFAULT_FLOOR = 1e-4

# The operator's six labelled recordings, in the order the ordering is read.
# Test 1 was build 7ba910c (default clean; 40 and 60 ms buzzy). Test 2 was
# e269712+ (default the loudest crackle; 40 then 60 ms quieter but present).
CALIBRATION = [
    ("T1_default_clean", "ear-2026-11-22T05-50-19.wav", "t1", 0),
    ("T1_40ms_buzzy", "ear-2026-11-22T06-05-12.wav", "t1", 1),
    ("T1_60ms_buzzy", "ear-2026-11-22T06-11-24.wav", "t1", 2),
    ("T2_default_loud", "ear-2026-11-22T15-29-09.wav", "t2", 0),
    ("T2_40ms_mid", "ear-2026-11-22T15-38-24.wav", "t2", 1),
    ("T2_60ms_quiet", "ear-2026-11-22T15-44-14.wav", "t2", 2),
]


def load_wav(path):
    """A WAV as (mono floats, rate). Stereo is averaged, as the labels were read."""
    with wave.open(path, "rb") as w:
        ch, rate, n = w.getnchannels(), w.getframerate(), w.getnframes()
        width = w.getsampwidth()
        raw = w.readframes(n)
    if width != 2:
        raise ValueError(f"{path}: only 16-bit PCM WAV is read (got {width * 8}-bit)")
    buf = array.array("h")
    buf.frombytes(raw)
    if ch == 1:
        x = [v / 32768.0 for v in buf]
    else:
        x = [
            (buf[i] + buf[i + 1]) / 2.0 / 32768.0
            for i in range(0, len(buf) - 1, ch)
        ]
    return x, rate


def load_raw(path, rate, channels, float32):
    """A raw capture: s16le (default) or f32le (`--float32`), de-interleaved."""
    with open(path, "rb") as f:
        raw = f.read()
    if float32:
        buf = array.array("f")
        buf.frombytes(raw[: len(raw) - (len(raw) % 4)])
        scale = 1.0
    else:
        buf = array.array("h")
        buf.frombytes(raw[: len(raw) - (len(raw) % 2)])
        scale = 1.0 / 32768.0
    if channels == 1:
        return [v * scale for v in buf], rate
    x = []
    for i in range(0, len(buf) - (len(buf) % channels), channels):
        s = 0.0
        for c in range(channels):
            s += buf[i + c]
        x.append(s / channels * scale)
    return x, rate


def load(path, rate, channels, float32, force_raw):
    if not force_raw and path.lower().endswith(".wav"):
        return load_wav(path)
    return load_raw(path, rate, channels, float32)


def crackle_positions(x, rate, k=DEFAULT_K, env_ms=DEFAULT_ENV_MS,
                      refractory_ms=DEFAULT_REFRACTORY_MS, floor=DEFAULT_FLOOR):
    """Sample indices of the normalized second-difference outliers.

    The single implementation of the criterion; `crackle_events` counts these
    and the record-mode verdict clusters them, so a change to the threshold is a
    change to every consumer at once."""
    n = len(x)
    if n < 3:
        return []
    hop = max(rate * env_ms // 1000, 1)
    refractory = max(rate * refractory_ms // 1000, 1)
    pos = []
    prev1 = x[0]
    prev2 = x[0]
    last = -refractory
    i = 0
    while i < n:
        j = min(i + hop, n)
        # The block's own RMS: how loud the audio is where this sample lives.
        s = 0.0
        for t in range(i, j):
            v = x[t]
            s += v * v
        env = math.sqrt(s / (j - i))
        thr = max(k * env, floor)
        for t in range(i, j):
            v = x[t]
            d = v - 2.0 * prev1 + prev2
            if d < 0:
                d = -d
            if d > thr and (t - last) >= refractory:
                pos.append(t)
                last = t
            prev2 = prev1
            prev1 = v
        i = j
    return pos


def crackle_events(x, rate, k=DEFAULT_K, env_ms=DEFAULT_ENV_MS,
                   refractory_ms=DEFAULT_REFRACTORY_MS, floor=DEFAULT_FLOOR):
    """Count normalized second-difference outliers. Returns (events, seconds)."""
    events = len(crackle_positions(x, rate, k, env_ms, refractory_ms, floor))
    return events, len(x) / float(rate)


def peak_step(x):
    """The largest single-sample step, as a fraction of full scale (context)."""
    peak = 0.0
    prev = 0.0
    for v in x:
        d = v - prev
        if d < 0:
            d = -d
        if d > peak:
            peak = d
        prev = v
    return peak


def report(name, path, x, rate, k, env_ms, refractory_ms, floor, as_json):
    events, seconds = crackle_events(x, rate, k, env_ms, refractory_ms, floor)
    per_min = events / seconds * 60.0 if seconds > 0 else 0.0
    rec = {
        "name": name,
        "path": path,
        "seconds": round(seconds, 3),
        "events": events,
        "events_per_min": round(per_min, 2),
        "peak_step_fs": round(peak_step(x), 4),
        "k": k,
        "env_ms": env_ms,
        "floor": floor,
    }
    if as_json:
        print(json.dumps(rec))
    else:
        print(f"{name:22} {events:8d} events  {per_min:8.2f}/min  "
              f"peak step {rec['peak_step_fs'] * 100:5.1f}% FS  "
              f"({seconds:.0f}s)  {path}")
    rec["_events"] = events
    rec["_per_min"] = per_min
    return rec


def calibrate(directory, k, env_ms, refractory_ms, floor, as_json):
    """Read the six labelled files and check both orderings hold."""
    print(f"# calibration: k={k}, env={env_ms} ms, refractory={refractory_ms} ms, "
          f"floor={floor:g}, n=6")
    vals = {}
    missing = []
    for name, fname, tag, rank in CALIBRATION:
        path = os.path.join(directory, fname)
        if not os.path.exists(path):
            missing.append(path)
            continue
        x, rate = load_wav(path)
        rec = report(name, path, x, rate, k, env_ms, refractory_ms, floor, as_json)
        vals.setdefault(tag, []).append((rank, rec["events"]))

    if missing:
        print("# MISSING files (the calibration is not reproducible):")
        for m in missing:
            print(f"#   {m}")
        return 1

    print()
    ok = True
    for tag, label, want in (("t1", "Test 1 default < 40 ~ 60", "low"), ("t2", "Test 2 default > 40 > 60", "high")):
        series = [e for _, e in sorted(vals[tag])]
        if want == "low":
            # The criterion is default below BOTH other captures, so the margin
            # is the gap to the nearer of them (40 and 60 are not ranked).
            holds = series[0] < min(series[1], series[2])
            margin = min(series[1], series[2]) / max(series[0], 1)
        else:
            holds = series[0] > series[1] > series[2]
            margin = min(series[0] / max(series[1], 1), series[1] / max(series[2], 1))
        ok = ok and holds
        print(f"# {label}: {series}  -> {'HOLDS' if holds else 'FAILS'}  "
              f"(margin {margin:.2f}x)")
    print(f"# both orderings {'REPRODUCED' if ok else 'NOT reproduced'} at k={k}")
    return 0 if ok else 1


def main(argv=None):
    p = argparse.ArgumentParser(description="The speech-valid crackle metric.")
    p.add_argument("files", nargs="*", help="captures (WAV, or raw with --rate)")
    p.add_argument("--rate", type=int, default=48000)
    p.add_argument("--channels", type=int, default=2)
    p.add_argument("--float32", action="store_true",
                   help="raw input is little-endian f32 (a stage tap), not s16")
    p.add_argument("--raw", action="store_true",
                   help="treat a .wav name as raw bytes (rare)")
    p.add_argument("--k", type=float, default=DEFAULT_K)
    p.add_argument("--env-ms", type=int, default=DEFAULT_ENV_MS)
    p.add_argument("--refractory-ms", type=int, default=DEFAULT_REFRACTORY_MS)
    p.add_argument("--floor", type=float, default=DEFAULT_FLOOR,
                   help="absolute floor under the relative threshold, in full scale")
    p.add_argument("--json", action="store_true")
    p.add_argument("--calibrate", metavar="DIR",
                   help="reproduce the labelled ordering on the six ear files in DIR")
    args = p.parse_args(argv)

    if args.calibrate:
        return calibrate(args.calibrate, args.k, args.env_ms,
                         args.refractory_ms, args.floor, args.json)
    if not args.files:
        p.print_usage(sys.stderr)
        return 2
    rc = 0
    for path in args.files:
        try:
            x, rate = load(path, args.rate, args.channels, args.float32, args.raw)
        except (OSError, ValueError) as e:
            print(f"# {path}: {e}", file=sys.stderr)
            rc = 1
            continue
        report(os.path.basename(path), path, x, rate, args.k, args.env_ms,
               args.refractory_ms, args.floor, args.json)
    return rc


if __name__ == "__main__":
    sys.exit(main())
