#!/usr/bin/env python3
"""Summarise a client log's per-minute `audio path` lines.

For item 1c: the arrival-jitter distribution (mean/p50/p95/p99), the jitter
buffer's held target, and the comparison between them — is the target below the
p95 the tail actually needs? — per minute and as a median over the run.

    scripts/audio-path-stats.py <client.log> [label]

It reads the same fields the sweep reads, so a run analysed here and one analysed
by `audio-latency-sweep.sh` agree by construction.
"""
import re
import statistics
import sys

PATH_RE = re.compile(
    r"audio path participant=(\S+) packets=(\d+) arrival_delay_ms=([\d.]+) "
    r"peak_arrival_ms=([\d.]+) jitter_mean_ms=([\d.]+) jitter_p50_ms=([\d.]+) "
    r"jitter_p95_ms=([\d.]+) jitter_p99_ms=([\d.]+) jitter_depth_ms=([\d.]+) "
    r"target_ms=([\d.]+) mixer_ms=([\d.]+) plc_frames=(\d+) plc_bursts=(\d+) "
    r"concealed_frames=(\d+) forced_skip_frames=(\d+) talkspurts=(\d+) ratio=([\d.]+) "
    r"ratio_clamped=(\d+) resyncs=(\d+) path_underruns=(\d+) mouth_to_ear_ms=([\d.]+)"
)
FIELDS = [
    "packets", "arrival", "peak_arrival", "jitter_mean", "j50", "j95", "j99",
    "depth", "target", "mixer", "plc_frames", "plc_bursts", "concealed",
    "forced_skip", "talkspurts", "ratio", "clamped", "resyncs", "underruns", "mte",
]


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    log, label = sys.argv[1], (sys.argv[2] if len(sys.argv) > 2 else sys.argv[1])
    rows = []
    try:
        lines = open(log, errors="replace").read().splitlines()
    except FileNotFoundError:
        print(f"# {label}: no log at {log}")
        return 1
    for line in lines:
        m = PATH_RE.search(line)
        if m:
            row = {"participant": m.group(1)}
            row.update(dict(zip(FIELDS, [float(x) for x in m.groups()[1:]])))
            rows.append(row)
    if not rows:
        print(f"# {label}: no audio path lines in {log}")
        return 1

    print(f"{label}: {len(rows)} minutes, participant {rows[0]['participant']}")
    print("min  arr   j_mean j50 j95  j99  target depth underruns clamped%  resyncs forced mte")
    for i, r in enumerate(rows, 1):
        cl = r["clamped"] / max(r["packets"], 1) * 100.0
        print(
            f"{i:>3}  {r['arrival']:>5.1f} {r['jitter_mean']:>5.1f}  {r['j50']:>3.0f} "
            f"{r['j95']:>3.0f}  {r['j99']:>3.0f}  {r['target']:>5.1f} {r['depth']:>5.1f} "
            f"{r['underruns']:>7.0f} {cl:>7.2f} {r['resyncs']:>7.0f} {r['forced_skip']:>6.0f} "
            f"{r['mte']:>5.1f}"
        )

    late = rows[1:] or rows
    med = statistics.median
    j95 = med([r["j95"] for r in late])
    tgt = med([r["target"] for r in late])
    print()
    print(f"# late-run medians: jitter p95 {j95:.1f} ms, target {tgt:.1f} ms, "
          f"mean {med([r['jitter_mean'] for r in late]):.1f} ms, "
          f"p99 {med([r['j99'] for r in late]):.1f} ms")
    print(f"# target {'COVERS' if tgt >= j95 else 'IS BELOW'} the observed p95 "
          f"({'ok' if tgt >= j95 else 'a starved tail'})")
    # Per-minute rate of the event the acceptance is written on, after minute 1.
    minutes = len(late)
    du = (rows[-1]["underruns"] - rows[0]["underruns"]) / max(minutes, 1)
    ds = (rows[-1]["forced_skip"] - rows[0]["forced_skip"]) / max(minutes, 1)
    print(f"# after minute 1: path_underruns {du:.2f}/min, forced_skips {ds:.1f}/min")
    return 0


if __name__ == "__main__":
    sys.exit(main())
