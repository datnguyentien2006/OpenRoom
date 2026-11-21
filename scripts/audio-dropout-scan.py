#!/usr/bin/env python3
"""Find audible dropouts (and clicks) in a sink-monitor capture of a *continuous*
test signal, so criterion 4 can be judged by the ear's unit instead of by the raw
jitter-buffer counter that PLC conceals.

    scripts/audio-dropout-scan.py <capture.raw> [--rate 48000] [--channels 2]
                                  [--skip 60] [--min-ms 10] [--step-fs 0.25]

Definitions (also in docs/desktop-acceptance.md section 3a):
  * an **audible dropout** is a maximal interval, **longer than 10 ms**, in which
    the signal is either silent (below the signal's own floor) or discontinuous
    (a sample-to-sample step above the click threshold). Two flagged intervals
    closer than 10 ms are merged into one event.
  * the rate is reported **per hour after the first minute**; the proposed bound
    is **<= 2/hour**.
  * the **click test** is the single largest sample-to-sample step in the
    capture, reported against a stated threshold.

Exit code is 0 when the report is produced, regardless of pass/fail.
"""
import argparse
import array
import sys


def scan(path, rate, ch):
    """One streamed pass: a 1 ms peak envelope, 1 ms step flags, the peak step."""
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


def events_from_flags(flags, min_len, gap_merge):
    events = []
    i, n = 0, len(flags)
    while i < n:
        if not flags[i]:
            i += 1
            continue
        j = i
        while j < n and flags[j]:
            j += 1
        while True:  # merge a following run if the gap is within the window
            k, gap = j, 0
            while k < n and not flags[k] and gap < gap_merge:
                k += 1
                gap += 1
            if k < n and flags[k]:
                while k < n and flags[k]:
                    k += 1
                j = k
            else:
                break
        if (j - i) > min_len:
            events.append((i, j))
        i = j
    return events


def main() -> int:
    if not args.capture:
        print(__doc__)
        return 2
    env, step_ms, peak_step, peak_step_at = scan(args.capture, args.rate, max(args.channels, 1))
    if not env:
        print(f"{args.capture}: empty capture")
        return 1
    step_thr = int(args.step_fs * 32767)
    s = sorted(env)
    p95 = s[int(0.95 * (len(s) - 1))]
    floor = max(int(0.03 * p95), 16)
    frame = max(args.rate // 1000, 1)
    flags = [env[i] < floor or step_ms[i] > step_thr for i in range(len(env))]
    events = events_from_flags(flags, args.min_ms, args.min_ms)

    skip_frames = int(args.skip * args.rate / frame)
    after = [e for e in events if e[0] >= skip_frames]
    hours_after = max((len(env) - skip_frames) * frame / args.rate, 1.0) / 3600.0
    per_hour = len(after) / hours_after

    print(f"{args.capture}: {len(env) * frame / args.rate:.1f} s @ {args.rate} Hz x{args.channels} ch")
    print(f"signal floor: {floor} (3% of p95 envelope {p95}); dropout threshold: "
          f">{args.min_ms} ms; step threshold: {step_thr} ({args.step_fs * 100:.0f}% FS)")
    print(f"audible dropouts: {len(events)} total, {len(after)} after minute "
          f"{args.skip // 60} = {per_hour:.1f}/hour  "
          f"(bound <=2/hour -> {'PASS' if per_hour <= 2.0 else 'MISS'})")
    if after:
        print("  first 20 after the warm-up (start_s, length_ms): " +
              ", ".join(f"({e[0] * frame / args.rate:.2f}, "
                        f"{(e[1] - e[0]) * frame / args.rate * 1000:.0f})" for e in after[:20]))
    print(f"click test: largest sample step {peak_step} ({peak_step / 32767 * 100:.1f}% FS) "
          f"at t={peak_step_at:.2f}s; threshold {step_thr} "
          f"-> {'PASS' if peak_step <= step_thr else 'MISS'}")
    per_min = {}
    for a, _ in events:
        m = a * frame // (60 * args.rate)
        per_min[m] = per_min.get(m, 0) + 1
    if per_min:
        print("per-minute histogram (min -> dropouts): " +
              ", ".join(f"{k}->{v}" for k, v in sorted(per_min.items())))
    return 0


if __name__ == "__main__":
    p = argparse.ArgumentParser(add_help=False)
    p.add_argument("capture", nargs="?")
    p.add_argument("--rate", type=int, default=48000)
    p.add_argument("--channels", type=int, default=2)
    p.add_argument("--skip", type=int, default=60, help="warm-up seconds excluded from the rate")
    p.add_argument("--min-ms", type=int, default=10)
    p.add_argument("--step-fs", type=float, default=0.25)
    args, _ = p.parse_known_args()
    sys.exit(main())
