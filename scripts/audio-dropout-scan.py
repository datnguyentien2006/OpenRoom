#!/usr/bin/env python3
"""Find audible dropouts (and clicks) in a sink-monitor capture of a *continuous*
test signal, so criterion 4 can be judged by the ear's unit instead of by the raw
jitter-buffer counter that PLC conceals.

    scripts/audio-dropout-scan.py <capture.raw> [--rate 48000] [--channels 2]
                                  [--skip 60] [--min-ms 10] [--slope-ratio 0.30]
                                  [--floor-ratio 0.03] [--tone-hz 440]
    scripts/audio-dropout-scan.py --selftest [--rate 48000]
    scripts/audio-dropout-scan.py --render-out mix.wav --render-seconds 900

Definitions (also in docs/desktop-acceptance.md section 3a):
  * an **audible dropout** is a maximal interval, **longer than 10 ms**, in which
    the signal is either silent (below the signal's own floor) or discontinuous
    (a sample-to-sample step the signal cannot itself produce). Two flagged
    intervals closer than 10 ms are merged into one event.
  * the rate is reported **per hour after the first minute**; the proposed bound
    is **<= 2/hour**.
  * the **click test** is the single largest sample-to-sample step in the
    capture, reported *relative to the local envelope* as well as in %FS.

Why the step test is **relative** rather than a fixed %FS (the detector-validity
item): the drill's signal is a *sum* of many 440 Hz tones, and the mixer saturates
that sum at full scale. A signal whose local envelope is E can move at most
`2*pi*f/fs * E` between adjacent samples (~5.8% of E at 440 Hz, 48 kHz); a
saturated sum is steeper only in proportion to how far its envelope is driven.
An **absolute** 25%-of-FS step threshold therefore can trip on loud-but-clean
signal, not on a defect. This detector flags a step only when it exceeds a
fraction of the signal's **own local envelope** — a property of the defect, not
of the excitation level — and reports the signal's own step bound so the two are
comparable at a glance.

`--selftest` runs the NEGATIVE and POSITIVE controls: a defect-free *single-source*
render passes through the same detector with 0 events; the drill's own
20-publisher **mix** is not clean — twenty detuned tones beat, and the sum's slow
deep envelope nulls carry a **≈34/h false-positive floor** — so the mix control
*asserts* only that its **step/click test stays clean** and *reports* the gap
count over a render long enough to contain a null, instead of hiding the floor
behind a short render that sees none; injected 5/11/22/50 ms gaps and a one-frame
(20 ms) packet drop are each detected once at the right size; an injected
full-scale discontinuity trips the click test.

Exit code is 0 when a report is produced, 1 for a failed control in
`--selftest`, 2 for a usage error.
"""
import argparse
import array
import math
import random
import sys
from collections import deque


def scan(path, rate, ch):
    """One streamed pass: a 1 ms peak envelope, 1 ms max step, the peak step."""
    frame = max(rate // 1000, 1)  # 1 ms of frames
    env, step_ms = [], []
    peak_step, peak_step_at = 0, 0.0
    window_max, window_step = 0, 0
    frames_seen = 0
    prev = None
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 22)  # 4 MiB
            if not chunk:
                break
            buf = array.array("h")
            buf.frombytes(chunk)
            if len(buf) % ch:
                buf = buf[: len(buf) - (len(buf) % ch)]
            base = 0
            for _ in range(len(buf) // ch):
                v = buf[base]
                base += ch
                a = v if v >= 0 else -v
                if a > window_max:
                    window_max = a
                if prev is not None:
                    d = v - prev
                    if d < 0:
                        d = -d
                    if d > peak_step:
                        peak_step = d
                        peak_step_at = frames_seen / rate
                    if d > window_step:
                        window_step = d
                prev = v
                frames_seen += 1
                if frames_seen % frame == 0:
                    env.append(window_max)
                    step_ms.append(window_step)
                    window_max = 0
                    window_step = 0
    return env, step_ms, peak_step, peak_step_at


def scan_arrays(samples, rate, ch):
    """The same pass over an in-memory s16 sequence (for the controls)."""
    frame = max(rate // 1000, 1)
    env, step_ms = [], []
    peak_step, peak_step_at = 0, 0.0
    window_max, window_step = 0, 0
    prev = None
    n = len(samples) - (len(samples) % ch)
    for idx in range(0, n, ch):
        v = samples[idx]
        a = v if v >= 0 else -v
        if a > window_max:
            window_max = a
        if prev is not None:
            d = v - prev
            if d < 0:
                d = -d
            if d > peak_step:
                peak_step = d
                peak_step_at = idx / (rate * ch)
            if d > window_step:
                window_step = d
        prev = v
        if ((idx // ch) + 1) % frame == 0:
            env.append(window_max)
            step_ms.append(window_step)
            window_max = 0
            window_step = 0
    return env, step_ms, peak_step, peak_step_at


def sliding_max(values, half):
    """The max of `values` over a `2*half+1` window, centred on each index."""
    n = len(values)
    out = [0] * n
    dq = deque()  # indices, values decreasing
    for i in range(n):
        hi = i + half
        if hi < n:
            while dq and values[dq[-1]] <= values[hi]:
                dq.pop()
            dq.append(hi)
        lo = i - half
        while dq and dq[0] < lo:
            dq.popleft()
        out[i] = values[dq[0]] if dq else 0
    return out


def runs_from_flags(flags, merge):
    """Maximal True runs, merging any two closer than `merge` windows."""
    runs = []
    i, n = 0, len(flags)
    while i < n:
        if not flags[i]:
            i += 1
            continue
        start = i
        j = i
        while j < n:
            while j < n and flags[j]:
                j += 1
            k, gap = j, 0
            while k < n and not flags[k] and gap < merge:
                k += 1
                gap += 1
            if k < n and flags[k]:
                j = k + 1
            else:
                break
        runs.append((start, j))
        i = j
    return runs


def classify(env, step_ms, floor, slope_ratio, min_ms):
    """Per-window flags and the merged raw event list with kinds."""
    local = sliding_max(env, 25)  # ~25 ms either side: the local amplitude
    gap = [env[i] < floor for i in range(len(env))]
    disc = [step_ms[i] > slope_ratio * max(local[i], floor) for i in range(len(env))]
    raw = [gap[i] or disc[i] for i in range(len(env))]
    events = []
    for a, b in runs_from_flags(raw, min_ms):
        has_gap = any(gap[a:b])
        has_disc = any(disc[a:b])
        kind = "gap+disc" if has_gap and has_disc else ("gap" if has_gap else "disc")
        events.append((a, b, kind))
    return gap, disc, local, events


def report(capture, rate, ch, env, step_ms, peak_step, peak_step_at, args):
    if not env:
        print(f"{capture}: empty capture")
        return None
    s = sorted(env)
    p95 = s[int(0.95 * (len(s) - 1))]
    floor = max(int(args.floor_ratio * p95), 16)
    frame = max(rate // 1000, 1)
    tone = 2 * math.pi * args.tone_hz / rate
    est_step = int(tone * p95)
    gap, disc, local, events = classify(
        env, step_ms, floor, args.slope_ratio, args.min_ms)

    skip_frames = int(args.skip * rate / frame)
    if args.events_out:
        with open(args.events_out, "w") as f:
            f.write(f"# {capture}: events at {args.rate} Hz x{ch} ch, floor {floor} "
                    f"({args.floor_ratio * 100:.0f}% of p95 envelope {p95}), "
                    f"step threshold {args.slope_ratio:.2f} x local envelope\n")
            f.write("# start_s\tlength_ms\tend_s\tkind\tnote\n")
            for a, b, kind in events:
                start = a * frame / args.rate
                length = (b - a) * frame / args.rate * 1000
                note = ""
                if length > 2000:
                    note = "scripted-silence?"
                elif a < skip_frames:
                    note = "warm-up"
                f.write(f"{start:.3f}\t{length:.0f}\t{b * frame / args.rate:.3f}\t"
                        f"{kind}\t{note}\n")

    after = [e for e in events
             if e[0] >= skip_frames and (e[1] - e[0]) > args.min_ms]
    hours_after = max((len(env) - skip_frames) * frame / args.rate, 1.0) / 3600.0
    per_hour = len(after) / hours_after

    worst_i = max(range(len(step_ms)),
                  key=lambda i: step_ms[i] / max(local[i], floor))
    worst_ratio = step_ms[worst_i] / max(local[worst_i], floor)

    print(f"{capture}: {len(env) * frame / args.rate:.1f} s @ {args.rate} Hz x{ch} ch")
    print(f"signal floor: {floor} ({args.floor_ratio * 100:.0f}% of p95 envelope "
          f"{p95}); dropout threshold: >{args.min_ms} ms; discontinuity threshold: "
          f"step > {args.slope_ratio:.2f} x local envelope")
    print(f"  the signal's own step at {args.tone_hz:.0f} Hz / {args.rate} Hz is "
          f"{tone * 100:.1f}% of envelope (~{est_step} at p95); the threshold is "
          f"{args.slope_ratio / tone:.1f}x that, so loud-but-clean signal cannot "
          f"trip it")
    print(f"audible dropouts: {len(events)} raw, {len(after)} after minute "
          f"{args.skip // 60} = {per_hour:.1f}/hour  "
          f"(bound <=2/hour -> {'PASS' if per_hour <= 2.0 else 'MISS'})")
    if after:
        print("  first 20 after the warm-up (start_s, length_ms, kind): " +
              ", ".join(f"({e[0] * frame / args.rate:.2f}, "
                        f"{(e[1] - e[0]) * frame / args.rate * 1000:.0f}, {e[2]})"
                        for e in after[:20]))
    print(f"click test: largest step {peak_step} ({peak_step / 32767 * 100:.1f}% FS, "
          f"{worst_ratio:.2f}x local envelope) at t={worst_i * frame / args.rate:.2f}s; "
          f"the signal's own p95 step is {est_step} ({est_step / 32767 * 100:.1f}% FS) "
          f"-> {'PASS' if worst_ratio <= args.slope_ratio else 'MISS'}")
    per_min = {}
    for a, _b, _k in events:
        m = a * frame // (60 * args.rate)
        per_min[m] = per_min.get(m, 0) + 1
    if per_min:
        print("per-minute histogram (min -> dropouts): " +
              ", ".join(f"{k}->{v}" for k, v in sorted(per_min.items())))
    return len(events)


def render_mix(seconds, rate, publishers, tone_hz, amp, seed=0xC0FFEE):
    """The clean expected mix: `publishers` copies of a `tone_hz` tone at `amp`,
    summed and clamped to full scale (the mixer's own rule), plus decode noise.

    The phases and the small per-publisher clock offsets are spread
    deterministically, so the render is reproducible; the sum's peak exceeds full
    scale once a few publishers line up, which is the saturation the relative
    step test has to tolerate.
    """
    rnd = random.Random(seed)
    phases = [rnd.uniform(0, 2 * math.pi) for _ in range(publishers)]
    freqs = [tone_hz * (1.0 + rnd.uniform(-200e-6, 200e-6)) for _ in range(publishers)]
    n = int(seconds * rate)
    acc = array.array("i", [0]) * n  # a 32-bit sum, before the rail
    two_pi = 2 * math.pi
    for k in range(publishers):
        w = two_pi * freqs[k] / rate
        ph = phases[k]
        for i in range(n):
            acc[i] += int(32767 * amp * math.sin(w * i + ph))
    out = array.array("h", [0]) * n
    for i in range(n):  # the mixer clamps; a decode leaves a little noise
        v = acc[i] + rnd.randint(-24, 24)
        out[i] = max(-32768, min(32767, v))
    return out


def write_render(path, samples, rate, channels=2):
    """Write the negative-control render as a WAV, so item 2c can play the **same**
    offline mix through the sink the drill uses (a constant tone is a different
    signal). Duplicated to `channels`; the interleave is a strided array slice, so
    it stays in C rather than a per-sample loop."""
    import wave
    with wave.open(path, "wb") as w:
        w.setnchannels(channels)
        w.setsampwidth(2)
        w.setframerate(rate)
        if channels <= 1:
            w.writeframes(samples.tobytes())
            return
        n = len(samples)
        frame = array.array("h", [0]) * (n * channels)
        for c in range(channels):
            frame[c::channels] = samples
        w.writeframes(frame.tobytes())


def _events_of(sig, rate, slope_ratio, min_ms=10):
    env, step_ms, _p, _a = scan_arrays(sig, rate, 1)
    s = sorted(env)
    p95 = s[int(0.95 * (len(s) - 1))] if s else 0
    floor = max(int(0.03 * p95), 16)
    _g, _d, _l, events = classify(env, step_ms, floor, slope_ratio, min_ms)
    return events, env, step_ms, floor, p95


def selftest(rate):
    """The NEGATIVE and POSITIVE controls the detector-validity item asks for."""
    print(f"audio-dropout-scan selftest @ {rate} Hz")
    seconds, frame = 12, max(rate // 1000, 1)
    ok = True

    # NEGATIVE A (clean signal): a defect-free *single-source* render must read 0
    # events at any length. A lone tone has no envelope nulls, so the relative
    # floor cannot trip on it; an event here would be a false positive.
    pristine = render_mix(seconds, rate, 1, 440.0, 0.6)
    events, env, step_ms, floor, p95 = _events_of(pristine, rate, 0.30)
    sys.stdout.write(f"NEGATIVE clean tone: p95 envelope {p95}, floor {floor}, "
                     f"peak step {max(step_ms) if step_ms else 0} "
                     f"({max(step_ms) / 32767 * 100 if step_ms else 0:.1f}% FS), "
                     f"events {len(events)} (want 0)\n")
    if events:
        print(f"  FALSE POSITIVE at {[e[0] * frame / rate for e in events][:8]}")
        ok = False

    # NEGATIVE B (the mix floor): the drill's own 20-publisher render is **not** a
    # clean signal, and the earlier control hid that behind a *short* render. The
    # twenty detuned tones beat, and when they cancel the sum dips under the
    # relative floor for ~100-300 ms - a real envelope null, not a dropout. So
    # twelve seconds read 0 while the drill's fifteen-minute render reads ~34/h
    # (docs/perf/raw/sink-mix-control-2026-11-22.txt). The control must show the
    # floor rather than deny it: what is *asserted* on the mix is that the
    # step/click test stays clean (a defect-free render must not produce a step
    # event); the gap count is *reported*, and a sample that caught no null is
    # named as a sample, not a clean bill.
    mix_seconds = 90
    clean = render_mix(mix_seconds, rate, 20, 440.0, 0.2)  # also the positives' base
    events, env, step_ms, floor, p95 = _events_of(clean, rate, 0.30)
    gaps = [e for e in events if e[2] != "disc"]
    steps = [e for e in events if e[2] == "disc"]
    peak = max(step_ms) if step_ms else 0
    sys.stdout.write(f"NEGATIVE mix floor: {mix_seconds} s x 20 publishers -> "
                     f"{len(gaps)} gap, {len(steps)} step events, peak step {peak} "
                     f"({peak / 32767 * 100:.1f}% FS, {peak / max(p95, 1):.2f}x local "
                     f"envelope) - the drill's render is NOT clean: its envelope "
                     f"nulls carry a documented ~34/h gap floor (a 12 s render "
                     f"reads 0, the 15-min render 8)\n")
    if steps:
        print("  FALSE POSITIVE: a defect-free mix must not produce a step event")
        ok = False
    if not gaps:
        print(f"  NOTE this {mix_seconds} s sample caught no null; that is not a "
              f"clean bill - the mix's gap floor is ~34/h, so only the *step* "
              f"claim is asserted on it")
    clean = clean[:seconds * rate]  # the positives need only `seconds` of it

    # POSITIVE: inject the known gaps and a one-frame (20 ms) packet drop.
    base, cases = 4.0, [("gap", 5), ("gap", 11), ("gap", 22), ("gap", 50),
                        ("one-frame", 20)]
    for name, ms in cases:
        sig = array.array("h", clean)
        start = int((base + 0.5) * rate)
        width = int(ms / 1000.0 * rate)
        for i in range(start, min(start + width, len(sig))):
            sig[i] = 0
        events, _e, _s, _f, _p = _events_of(sig, rate, 0.30)
        want_at = start / rate
        hit = [e for e in events if abs(e[0] * frame / rate - want_at) < 0.010]
        size = (hit[0][1] - hit[0][0]) * frame / rate * 1000 if hit else None
        good = bool(hit) and abs(size - ms) <= 1.5
        found = f"{size:.0f} ms" if hit else "nothing"
        print(f"POSITIVE {name:9s} {ms:3d} ms -> "
              f"{'detected' if good else ('wrong size' if hit else 'MISSED')} "
              f"({found}) at t={want_at:.2f}s")
        if not good:
            ok = False

    # POSITIVE: a full-scale one-sample discontinuity must trip the click test,
    # and its size (one window) must be reported.
    sig = array.array("h", clean)
    cut = int(6.5 * rate)
    sig[cut] = 32767 if sig[cut] < 0 else -32768
    env, step_ms, _p, _a = scan_arrays(sig, rate, 1)
    local = sliding_max(env, 25)
    worst = max(range(len(step_ms)), key=lambda i: step_ms[i] / max(local[i], 1))
    ratio = step_ms[worst] / max(local[worst], 1)
    click_ok = ratio > 0.30 and abs(worst * frame / rate - cut / rate) < 0.005
    print(f"POSITIVE click     1 sample full-scale jump -> "
          f"{'detected' if click_ok else 'MISSED'} at t={worst * frame / rate:.2f}s "
          f"({ratio:.2f}x local envelope, threshold 0.30)")
    if not click_ok:
        ok = False

    # Reported rather than hidden: a one-*sample* shift of a 440 Hz tone is a
    # quadrature glitch far under the discontinuity threshold, so the detector
    # does not claim it.
    shift_ms = 2 * math.pi * 440 / rate * 100
    print(f"NOTE one-sample shift of a 440 Hz tone is a {shift_ms:.1f}%-of-envelope "
          f"quadrature error — under the {0.30:.2f} threshold by design")

    print("selftest: " + ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


def main() -> int:
    if args.render_out:
        sig = render_mix(args.render_seconds, args.rate, args.render_publishers,
                         args.tone_hz, 0.2)
        ch = max(args.channels, 1)
        write_render(args.render_out, sig, args.rate, ch)
        print(f"wrote {args.render_out}: {args.render_seconds}s @ {args.rate} Hz "
              f"x{ch} ch, {args.render_publishers} publishers "
              f"(the detector's negative-control render; play it with paplay)")
        return 0
    if args.selftest:
        return selftest(args.rate)
    if not args.capture:
        print(__doc__)
        return 2
    env, step_ms, peak_step, peak_step_at = scan(
        args.capture, args.rate, max(args.channels, 1))
    n = report(args.capture, args.rate, max(args.channels, 1),
               env, step_ms, peak_step, peak_step_at, args)
    return 0 if n is not None else 1


if __name__ == "__main__":
    p = argparse.ArgumentParser(add_help=False)
    p.add_argument("capture", nargs="?")
    p.add_argument("--rate", type=int, default=48000)
    p.add_argument("--channels", type=int, default=2)
    p.add_argument("--skip", type=int, default=60, help="warm-up seconds excluded from the rate")
    p.add_argument("--min-ms", type=int, default=10)
    p.add_argument("--floor-ratio", type=float, default=0.03,
                   help="the signal's own floor, as a fraction of the p95 envelope")
    p.add_argument("--slope-ratio", type=float, default=0.30,
                   help="a step is a discontinuity above this multiple of the local envelope")
    p.add_argument("--events-out", help="write every raw event (start_s, length_ms, kind) here")
    p.add_argument("--tone-hz", type=float, default=440.0,
                   help="the test signal's tone, for the stated own-step bound")
    p.add_argument("--step-fs", type=float, default=0.25,
                   help="(deprecated) the old absolute step threshold; unused")
    p.add_argument("--selftest", action="store_true")
    p.add_argument("--render-out", help="write the negative-control mix as a WAV here and exit")
    p.add_argument("--render-seconds", type=int, default=900)
    p.add_argument("--render-publishers", type=int, default=20)
    args, _ = p.parse_known_args()
    sys.exit(main())
