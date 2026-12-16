#!/usr/bin/env python3
"""Attribute the audio jitter of one run to its SFU and to the encoder/transport
legs, from the two logs a run already writes.

    scripts/audio-jitter-attribution.py <openroomd.log> <client.log> [--label NAME]

Inputs (both are plain text):

  * `openroomd.log`  - the media thread's once-a-minute
    `sfu audio residence (udp receive to send turn) p50_us=... p95_us=...`
    line: the residence **inside the SFU**, from the UDP receive of an audio
    access unit to the subscriber's send turn, and its `handoff_*` sub-leg
    (receive to the frame handed to str0m). This is the SFU's own contribution.
  * `client.log` - the client's own once-a-minute `audio path ...` line, which
    carries the **network arrival jitter** it measured (`jitter_p50_ms`,
    `jitter_p95_ms`, `jitter_p99_ms`) and the arrival-delay trend. That jitter
    contains the SFU's residence *plus* whatever the encoder and the network
    path added before the packet reached the SFU.

The table the order asks for falls out of the two: the SFU's numbers are one
column, the client's are the total, and the difference is the leg the SFU does
not own (Chrome capture/encode and the transport to the SFU).

Exit code 0 when a report is produced.
"""
import argparse
import re
import statistics
import sys

RES_RE = re.compile(
    r"audio_res_n=(\d+) p50_us=([\d.]+) p95_us=([\d.]+) p99_us=([\d.]+) "
    r"max_us=([\d.]+) handoff_p50_us=([\d.]+) handoff_p95_us=([\d.]+) "
    r"handoff_max_us=([\d.]+)")
PATH_RE = re.compile(
    r"audio path participant=(\S+) packets=(\d+) arrival_delay_ms=([\d.]+) "
    r"peak_arrival_ms=([\d.]+) jitter_mean_ms=([\d.]+) jitter_p50_ms=([\d.]+) "
    r"jitter_p95_ms=([\d.]+) jitter_p99_ms=([\d.]+)")


def read(path):
    try:
        with open(path, errors="replace") as f:
            return f.read().splitlines()
    except FileNotFoundError:
        return None


# The logs carry ANSI colour (tracing's terminal writer), which sits *between*
# the field name and its `=` and would break the regexes below.
ANSI = re.compile(r"\x1b\[[0-9;]*m")


def strip_ansi(line):
    return ANSI.sub("", line)


def main() -> int:
    ap = argparse.ArgumentParser(add_help=False)
    ap.add_argument("openroomd_log")
    ap.add_argument("client_log")
    ap.add_argument("--label", default="run")
    args, _ = ap.parse_known_args()

    zd = read(args.openroomd_log)
    cl = read(args.client_log)
    if zd is None and cl is None:
        print(f"{args.label}: neither log found", file=sys.stderr)
        return 1

    # The SFU's own residence: the last (most complete) line of the run.
    res = None
    for line in zd or []:
        m = RES_RE.search(strip_ansi(line))
        if m:
            res = [float(x) for x in m.groups()]

    # The client's arrival jitter, per minute, and the arrival-delay trend.
    j50, j95, j99, arr = [], [], [], []
    for line in cl or []:
        m = PATH_RE.search(strip_ansi(line))
        if m:
            arr.append(float(m.group(3)))
            j50.append(float(m.group(6)))
            j95.append(float(m.group(7)))
            j99.append(float(m.group(8)))

    def med(v):
        return statistics.median(v) if v else 0.0

    print(f"# audio jitter attribution: {args.label}")
    print("# leg                            p50_ms   p95_ms   p99_ms   how")
    if res:
        print(f"  SFU residence (recv->send)     {res[1]/1000:7.2f} {res[2]/1000:8.2f} "
              f"{res[3]/1000:8.2f}   openroomd 'sfu audio residence', n={int(res[0])}")
        print(f"    of which recv->hand-off      {res[5]/1000:7.2f} {res[6]/1000:8.2f} "
              f"{'':>8}   openroomd handoff_* (same line)")
        print(f"  SFU added spread (p95-p50)     {(res[2]-res[1])/1000:7.2f} "
              f"{(res[4]-res[1])/1000:8.2f} {'':>8}   the residence's own variation")
    else:
        print("  SFU residence (recv->send)           -        -        -   "
              "no 'sfu audio residence' line in the openroomd log")
    if arr:
        print(f"  client inter-arrival dev.      {med(j50):7.2f} {med(j95):8.2f} "
              f"{med(j99):8.2f}   client 'audio path' jitter_*_ms, median over {len(arr)} per-minute lines")
        print(f"  client arrival delay (queue)   {med(arr):7.2f} {max(arr):8.2f} "
              f"{'':>8}   client arrival_delay_ms, median/max")
    else:
        print("  client inter-arrival dev.            -        -        -   "
              "no 'audio path' line in the client log")
    print("# The SFU holds each packet for its residence; the client's deviation is")
    print("# |inter-arrival - 20 ms|. The SFU's *contribution* to the client's")
    print("# deviation is its residence spread, not its absolute value, so the two")
    print("# columns are read together, not subtracted.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
