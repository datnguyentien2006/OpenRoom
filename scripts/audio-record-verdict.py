#!/usr/bin/env python3
"""The record-mode verdict (spec 2.4): name the FIRST stage whose output has
discontinuities the offline reference decode does not.

Reads a "record everything" run directory (see `crates/openroom-client-media/src/
record.rs`): `tap.decode.f32`, `tap.jitter.f32`, `tap.mix.f32`, `tap.device.f32`,
`tap.reference.f32`, `tap.rtp.bin` and `tap.drops.txt`. The reference is the same
RTP packets the client received, decoded offline by a fresh decoder with no
jitter buffer, no concealment and no reset — so a discontinuity that is already
in the reference did not come from the play-out path.

The crackle number per stage is the calibrated speech metric
(`scripts/audio-crackle-metric.py`, imported so there is one implementation).
The "disc" column clusters those events: two events more than 200 ms apart are
two audible discontinuities, not one.

    python3 scripts/audio-record-verdict.py openroom-ear/rec-<stamp>
    python3 scripts/audio-record-verdict.py            # newest openroom-ear/rec-*
    python3 scripts/audio-record-verdict.py --selftest # positive + negative control

Exit codes: 0 a verdict was printed (or the selftest passed), 1 an input is
missing/unreadable or the selftest failed, 2 usage.

HONESTY. The metric values are comparable only for the same input type (live mic
vs replay); see `docs/desktop-acceptance.md`. The reference is the project's own
decoder (ADR-0025 links no C libopus), so it is an independent *path*, not an
independent *codec*. The verdict is a heuristic with a stated margin, not a
proof: it says which stage is the first place the numbers diverge.
"""

import importlib.util
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
STAGES = ["decode", "jitter", "mix", "device"]
REFERENCE = "reference"
# The margin: a stage has to read at least 50 % more events per minute than the
# reference, plus a 60/min floor, before it is called a culprit. Chosen to sit
# well above the run-to-run scatter of the metric on replayed speech.
DIVERGE_FACTOR = 1.5
DIVERGE_FLOOR = 60.0
# Event clustering: events within this window are one discontinuity.
CLUSTER_MS = 200

CAUSES = {
    "decode": "the decoder's own output: a decoder reset or a PLC boundary",
    "jitter": "the play-out: a zero-fill underrun, a resync/catch-up, or a PLC boundary",
    "mix": "the mixer/resampler: a resampler step or a format conversion",
    "device": "the device leg: a Pulse/ALSA period mismatch or a ring underrun",
}


def load_metric():
    spec = importlib.util.spec_from_file_location(
        "crackle", os.path.join(HERE, "audio-crackle-metric.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def parse_drops(path):
    """stage -> (rate, channels)."""
    fmt = {}
    if not os.path.exists(path):
        return fmt
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        for line in f:
            parts = line.split()
            if len(parts) < 8 or not parts[0].startswith("tap."):
                continue
            name = parts[0][len("tap."):]
            try:
                fmt[name] = (int(parts[4]), int(parts[5]))
            except ValueError:
                continue
    return fmt


def clusters(positions, rate):
    """Distinct discontinuities: events more than CLUSTER_MS apart are separate."""
    if not positions:
        return 0
    gap = max(rate * CLUSTER_MS // 1000, 1)
    n = 1
    prev = positions[0]
    for p in positions[1:]:
        if p - prev > gap:
            n += 1
        prev = p
    return n


def measure(metric, path, rate, channels):
    x, _ = metric.load_raw(path, rate, channels, True)
    seconds = len(x) / float(rate) if rate else 0.0
    pos = metric.crackle_positions(x, rate)
    events = len(pos)
    return {
        "events": events,
        "per_min": events / seconds * 60.0 if seconds > 0 else 0.0,
        "peak_fs": metric.peak_step(x),
        "disc": clusters(pos, rate),
        "seconds": seconds,
    }


def digest(path):
    import hashlib
    if not os.path.exists(path):
        return None
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def analyse(run):
    """Measure every stage and decide which one diverged. Returns a result dict."""
    metric = load_metric()
    fmt = parse_drops(os.path.join(run, "tap.drops.txt"))
    rows = []
    for stage in STAGES + [REFERENCE]:
        path = os.path.join(run, f"tap.{stage}.f32")
        if not os.path.exists(path) or os.path.getsize(path) == 0:
            continue
        rate, channels = (48000, 1) if stage == REFERENCE else fmt.get(stage, (48000, 1))
        try:
            rows.append((stage, measure(metric, path, rate, channels)))
        except (OSError, ValueError) as e:
            print(f"# {stage}: {e}", file=sys.stderr)
    by = {name: m for name, m in rows}
    ref = by.get(REFERENCE)
    first = None
    if ref is not None:
        threshold = max(DIVERGE_FACTOR * ref["per_min"], ref["per_min"] + DIVERGE_FLOOR)
        for stage in STAGES:
            if stage in by and by[stage]["per_min"] > threshold:
                first = stage
                break
    same_as_mix = digest(os.path.join(run, "tap.device.f32")) is not None and \
        digest(os.path.join(run, "tap.device.f32")) == digest(os.path.join(run, "tap.mix.f32"))
    return {"rows": rows, "by": by, "ref": ref, "first": first, "same_as_mix": same_as_mix}


def verdict_lines(run, res):
    rows, by, ref, first = res["rows"], res["by"], res["ref"], res["first"]
    out = [
        f"run:       {run}",
        "input:     record mode, one live run; reference = offline opus-pure decode "
        "(ADR-0025: no C libopus)",
        f"{'stage':10} {'events/min':>11} {'peak %FS':>9} {'disc':>5} {'seconds':>8}",
    ]
    for name, m in rows:
        out.append(f"{name:10} {m['per_min']:11.1f} {m['peak_fs'] * 100:9.1f} "
                   f"{m['disc']:5d} {m['seconds']:8.1f}")
    if ref is None:
        out.append("verdict:   INCONCLUSIVE  (no offline reference in this run)")
        return out
    if first is None:
        stage_max = max((m["per_min"] for n, m in rows if n != REFERENCE), default=0.0)
        if ref["per_min"] > stage_max and ref["per_min"] > 0.0:
            out.append("first stage above the reference (1.5x + 60/min): none "
                       "(the reference is the noisiest)")
            out.append("verdict:   source or network (Chrome capture/encode, loss), "
                       "not the pipeline")
        else:
            out.append("first stage above the reference (1.5x + 60/min): none")
            out.append("verdict:   no stage added discontinuities the reference lacks "
                       "on this run")
        return out
    out.append(f"first stage above the reference (1.5x + 60/min): {first}")
    if first == "device" and res["same_as_mix"]:
        out.append("note:      tap.device.f32 is byte-identical to tap.mix.f32 (no format "
                   "conversion before write)")
    out.append(f"verdict:   {CAUSES[first]}")
    return out


def newest_run():
    root = os.path.join(os.getcwd(), "openroom-ear")
    if not os.path.isdir(root):
        return None
    cands = [os.path.join(root, d) for d in os.listdir(root)
             if d.startswith("rec-") and os.path.isdir(os.path.join(root, d))]
    return max(cands, key=os.path.getmtime) if cands else None


def selftest():
    """A positive control (a click at the jitter stage) and a negative one (no
    click anywhere); the verdict must name jitter, then name nothing."""
    import array
    import math
    import shutil
    import tempfile

    rate = 48000
    n = rate * 10
    base = [0.3 * math.sin(2.0 * math.pi * 440.0 * i / rate) for i in range(n)]

    def with_spikes(count):
        y = list(base)
        for k in range(count):
            t = (k + 1) * n // (count + 1)
            y[t] += 0.6 if k % 2 == 0 else -0.6
        return y

    def write_f32(path, x):
        with open(path, "wb") as f:
            array.array("f", x).tofile(f)

    def make(tag, spikes):
        d = tempfile.mkdtemp(prefix=f"zr-verdict-{tag}-")
        jit = with_spikes(spikes)
        for name, sig in (("reference", base), ("decode", base), ("jitter", jit),
                          ("mix", jit), ("device", jit)):
            write_f32(os.path.join(d, f"tap.{name}.f32"), sig)
        with open(os.path.join(d, "tap.drops.txt"), "w", encoding="utf-8") as f:
            for name in STAGES:
                f.write(f"tap.{name:<14} {n:>10} {n * 4:>12} {10.0:>10.1} "
                        f"{rate:>6} {1:>3} {0:>9} {0:>8}\n")
        return d

    ok = True
    for tag, spikes, want in (("positive", 20, "jitter"), ("negative", 0, None)):
        run = make(tag, spikes)
        res = analyse(run)
        got = res["first"]
        good = got == want
        ok = ok and good
        print(f"# selftest {tag}: first={got!r} want={want!r} -> {'ok' if good else 'FAIL'}")
        for line in verdict_lines(run, res):
            print(f"#   {line}")
        shutil.rmtree(run, ignore_errors=True)
    print(f"# selftest {'PASSED' if ok else 'FAILED'}")
    return 0 if ok else 1


def main(argv=None):
    args = list(sys.argv[1:] if argv is None else argv)
    if args and args[0] in ("-h", "--help"):
        print(__doc__)
        return 0
    if args and args[0] == "--selftest":
        return selftest()
    run = args[0] if args else newest_run()
    if run is None:
        print(f"audio-record-verdict: no run directory given and no openroom-ear/rec-* "
              f"under {os.getcwd()}", file=sys.stderr)
        return 2
    if not os.path.isdir(run):
        print(f"audio-record-verdict: not a directory: {run}", file=sys.stderr)
        return 1
    res = analyse(run)
    if not res["rows"]:
        print(f"audio-record-verdict: no stage taps in {run}", file=sys.stderr)
        return 1
    for line in verdict_lines(run, res):
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main())
