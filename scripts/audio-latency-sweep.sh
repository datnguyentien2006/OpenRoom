#!/usr/bin/env bash
# The audio-latency sweep: the real mouth-to-ear run repeated across the two
# knobs the M2 diagnosis left open, so the shipped default is a measured choice.
#
#   bash scripts/audio-latency-sweep.sh                 # full sweep, 5 min each
#   OPENROOM_SWEEP_WINDOW=120 bash scripts/audio-latency-sweep.sh
#   OPENROOM_SWEEP_LATENCIES="40 default" OPENROOM_SWEEP_POLICIES="p95" bash scripts/audio-latency-sweep.sh
#
# It drives the same drill as `scripts/audio-latency-real.ps1` (Chrome publisher
# -> openroomd -> the native client -> the WSLg sink) and varies, per run:
#
#   * PULSE_LATENCY_MSEC    the WSLg PulseAudio sink buffer: 40/60/80/100/150 ms,
#                           and "default" for the product/unset request. This is
#                           the knob the operator shrank from 1.96 s to 40 ms.
#   * OPENROOM_AUDIO_JITTER       the jitter-buffer target policy: "mean" (the product
#                           adaptive target) or "p95" (hold the observed p95 plus
#                           a two-packet margin).
#
# Per run it records, from the wire and the client's own once-a-minute lines:
#   sink_latency_ms (p50/p95, from pactl)   mouth_to_ear_ms (p50/p95)
#   path_underruns_per_min (after minute 1) device_xruns_per_min (after minute 1)
#   forced_skip_frames  ratio_clamped_share  resyncs
#
# It then prints a table and the pick, and writes the same rows to
# docs/perf/raw/audio-sweep-<timestamp>.txt (commit that). This script decides
# nothing by ear; it produces the numbers the ear re-test then confirms.
#
# Requirements: the same as `audio-latency-real.ps1` (Windows Chrome, node, a
# WSLg sink), plus `powershell.exe` reachable through WSL interop.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
LOG=/tmp/openroom-latency
SWEEP=/tmp/openroom-sweep
DISTRO="${OPENROOM_WSL_DISTRO:-Ubuntu-24.04}"
WINDOW="${OPENROOM_SWEEP_WINDOW:-300}"
LATENCIES="${OPENROOM_SWEEP_LATENCIES:-40 60 80 100 150 default}"
POLICIES="${OPENROOM_SWEEP_POLICIES:-mean p95}"
PORT="${OPENROOM_SWEEP_PORT:-8080}"
OUTDIR="$ROOT/docs/perf/raw"
STAMP="$(date +%Y-%m-%dT%H-%M-%S)"
RESULTS="$SWEEP/results-$STAMP.txt"

mkdir -p "$SWEEP" "$LOG" "$OUTDIR"

# One row of the sweep, from a client log and a sink-latency sample file.
collect() {
  local label="$1"
  python3 - "$LOG/client-$label.log" "$SWEEP/sink-$label.txt" "$label" "$WINDOW" <<'PY'
import re, sys

log_path, sink_path, label, window = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4])

def num(s):
    return float(s)

path_re = re.compile(
    r"audio path participant=(\S+) packets=(\d+) arrival_delay_ms=([\d.]+) "
    r"peak_arrival_ms=([\d.]+) jitter_mean_ms=([\d.]+) jitter_p50_ms=([\d.]+) "
    r"jitter_p95_ms=([\d.]+) jitter_p99_ms=([\d.]+) jitter_depth_ms=([\d.]+) "
    r"target_ms=([\d.]+) mixer_ms=([\d.]+) plc_frames=(\d+) plc_bursts=(\d+) "
    r"concealed_frames=(\d+) forced_skip_frames=(\d+) talkspurts=(\d+) ratio=([\d.]+) "
    r"ratio_clamped=(\d+) resyncs=(\d+) path_underruns=(\d+) mouth_to_ear_ms=([\d.]+)")
dev_re = re.compile(
    r"audio device ring device_ms=([\d.]+) blocks=(\d+) catchups=(\d+) resyncs=(\d+) "
    r"capped=(\d+) dropped_frames=(\d+) xruns=(\d+) errors=(\d+) ring_dropped=(\d+)")

paths, devs = [], []
try:
    log_lines = open(log_path, errors="replace").read().splitlines()
except FileNotFoundError:
    print(f"# {label}: no client log at {log_path} (the run did not reach the client)", file=sys.stderr)
    sys.exit(0)

for line in log_lines:
    m = path_re.search(line)
    if m:
        paths.append(dict(zip(
            ["label", "packets", "arrival", "peak_arrival", "jitter_mean", "j50",
             "j95", "j99", "jitter_depth", "target", "mixer", "plc_frames",
             "plc_bursts", "concealed", "forced_skip", "talkspurts", "ratio",
             "clamped", "resyncs", "underruns", "mte"],
            [m.group(1)] + [num(x) for x in m.groups()[1:]])))
        continue
    m = dev_re.search(line)
    if m:
        devs.append(dict(zip(
            ["device_ms", "blocks", "catchups", "resyncs", "capped", "dropped",
             "xruns", "errors", "ring_dropped"],
            [num(x) for x in m.groups()])))

def percentile(values, p):
    if not values:
        return 0.0
    v = sorted(values)
    rank = int(-(-len(v) * p // 1))  # ceil
    return v[max(rank - 1, 0)]

if not paths:
    print(f"# {label}: no audio path lines in the client log", file=sys.stderr)
    sys.exit(0)

# Mouth-to-ear p50/p95 across the minutes after the first (warm-up excluded).
late_paths = paths[1:] if len(paths) > 1 else paths
mte = [p["mte"] for p in late_paths]
j95 = [p["j95"] for p in late_paths]
target = [p["target"] for p in late_paths]

# Per-minute deltas of the cumulative counters, warm-up minute excluded.
minutes = max(len(paths) - 1, 1)
under_delta = (paths[-1]["underruns"] - paths[0]["underruns"]) if len(paths) > 1 else 0.0
skip_delta = (paths[-1]["forced_skip"] - paths[0]["forced_skip"]) if len(paths) > 1 else 0.0
resync_delta = (paths[-1]["resyncs"] - paths[0]["resyncs"]) if len(paths) > 1 else 0.0
clamped_delta = (paths[-1]["clamped"] - paths[0]["clamped"]) if len(paths) > 1 else 0.0
blocks_delta = (devs[-1]["blocks"] - devs[0]["blocks"]) if len(devs) > 1 else 0.0
xrun_delta = (devs[-1]["xruns"] - devs[0]["xruns"]) if len(devs) > 1 else 0.0
err_delta = (devs[-1]["errors"] - devs[0]["errors"]) if len(devs) > 1 else 0.0

clamped_share = (clamped_delta / blocks_delta * 100.0) if blocks_delta > 0 else 0.0

# The sink's own latency, from the concurrent pactl samples.
sink_us = []
try:
    for line in open(sink_path):
        parts = line.split()
        if len(parts) == 2 and parts[1] not in ("", "0", "n/a"):
            sink_us.append(float(parts[1]))
except FileNotFoundError:
    pass
sink_ms = [u / 1000.0 for u in sink_us if u > 0]

print("\t".join(str(x) for x in [
    label,
    f"{percentile(sink_ms, 0.5):.1f}",
    f"{percentile(sink_ms, 0.95):.1f}",
    f"{percentile(mte, 0.5):.1f}",
    f"{percentile(mte, 0.95):.1f}",
    f"{percentile(j95, 0.5):.1f}",
    f"{percentile(target, 0.5):.1f}",
    f"{under_delta / minutes:.2f}",
    f"{xrun_delta / minutes:.2f}",
    f"{err_delta / minutes:.2f}",
    f"{skip_delta / minutes:.1f}",
    f"{clamped_share:.2f}",
    f"{resync_delta / minutes:.2f}",
    len(paths),
]))
PY
}

# The sink's own latency, sampled once a second for the window, in usec.
sample_sink() {
  local label="$1" secs="$2" out="$SWEEP/sink-$label.txt"
  : > "$out"
  local sink
  sink="$(pactl get-default-sink 2>/dev/null || pactl info 2>/dev/null | sed -n 's/^Default Sink: //p')"
  for _ in $(seq 1 "$secs"); do
    local usec
    usec="$(pactl list sinks 2>/dev/null | awk -v s="$sink" '
      $0 ~ ("Name: " s "$") {f=1}
      f && /Latency:/ {print $2; exit}')"
    echo "$(date +%s) ${usec:-0}" >> "$out"
    sleep 1
  done
}

run_one() {
  local lat="$1" pol="$2"
  local label="lat${lat}-${pol}"
  local env="OPENROOM_AUDIO_JITTER=${pol}"
  [ "$lat" = "default" ] || env="PULSE_LATENCY_MSEC=${lat} ${env}"

  echo "=== $label (window ${WINDOW}s, env: $env) ===" >&2
  sample_sink "$label" "$WINDOW" &
  local sampler=$!

  powershell.exe -NoProfile -ExecutionPolicy Bypass \
    -File "$(wslpath -w "$ROOT/scripts/audio-latency-real.ps1")" \
    -Label "$label" -Window "$WINDOW" -Port "$PORT" -Distro "$DISTRO" \
    -ClientEnv "$env" -SkipBuild >&2
  local rc=$?

  kill "$sampler" 2>/dev/null; wait "$sampler" 2>/dev/null

  if [ "$rc" -ne 0 ]; then
    echo "  run $label exited $rc; the drill writes its own analysis" >&2
  fi
  collect "$label" | tee -a "$RESULTS"
}

{
  echo "# audio-latency sweep  $STAMP"
  echo "# window=${WINDOW}s  latencies='$LATENCIES'  policies='$POLICIES'"
  printf '%s\n' "label	sink_p50_ms	sink_p95_ms	mte_p50_ms	mte_p95_ms	jitter_p95_med	target_med	path_underruns_per_min	device_xruns_per_min	device_errors_per_min	forced_skips_per_min	ratio_clamped_pct	resyncs_per_min	minutes"
} | tee "$RESULTS"

for lat in $LATENCIES; do
  for pol in $POLICIES; do
    run_one "$lat" "$pol"
  done
done

# The pick: the smallest total latency that meets the bound, then the policy
# that meets it with the fewest underruns. "Total" is sink p50 + mouth_to_ear
# p50, because the two are on opposite sides of the WSLg hop the operator hears
# through; the bound is <= 2 path underruns per participant-hour after minute 1.
python3 - "$RESULTS" <<'PY'
import sys
rows = []
for line in open(sys.argv[1]):
    if line.startswith("#") or line.startswith("label\t"):
        continue
    f = line.rstrip("\n").split("\t")
    if len(f) < 14:
        continue
    rows.append(f)

def g(f, i):
    try:
        return float(f[i])
    except ValueError:
        return float("inf")

# underruns per hour from the per-minute rate.
for f in rows:
    f.append(g(f, 7) * 60.0)  # index 14: underruns/hour

print("\n# summary: sink_p50 + mte_p50, then underruns/hour after minute 1")
print("label\ttotal_p50_ms\tunderruns_per_hour\txruns_per_hour\tclamped_pct")
ranked = sorted(rows, key=lambda f: g(f, 1) + g(f, 3))
for f in ranked:
    total = g(f, 1) + g(f, 3)
    print(f"{f[0]}\t{total:.1f}\t{f[14]:.1f}\t{g(f, 8) * 60.0:.1f}\t{f[11]}")
meeting = [f for f in ranked if f[14] <= 2.0]
if meeting:
    best = meeting[0]
    print(f"\npick (smallest total meeting <=2 underruns/h): {best[0]} "
          f"(total {g(best, 1) + g(best, 3):.1f} ms, {best[14]:.1f} underruns/h)")
else:
    print("\nno config met <= 2 underruns/hour; keep the default conservative "
          "and report the blocking jitter source with data")
PY

echo ""
echo "rows: $RESULTS"
echo "per-run analyses: $OUTDIR/audio-latency-lat*-*.txt (commit the ones you cite)"
