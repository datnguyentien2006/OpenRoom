#!/usr/bin/env bash
# The 30-minute audio mix drill: the native client receiving real decoded Opus
# from synthetic publishers, long enough to see the device xrun rate rather than
# the start-up transient. The order's clean-evidence item asks for a per-minute
# device-xrun histogram and xruns/hour **after the first minute**.
#
#   bash scripts/audio-mix-drill.sh                 # build + a 30 min, 20-peer run
#   bash scripts/audio-mix-drill.sh analyze         # re-analyse the last run only
#   ZR_MIX_MINUTES=10 ZR_MIX_PEERS=3 bash scripts/audio-mix-drill.sh
#
# The client and the publishers are the same stack `desktop-meeting-run.sh`
# brings up on loopback (zoomd, s6-load replaying real encoded H.264 + Opus); the
# only difference is the window, and that this script reads the client's own
# once-a-minute `audio device ring` lines back as a histogram.
#
# It writes the summary to docs/perf/raw/audio-mix-<timestamp>.txt (commit it).
set -uo pipefail

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/zoomrs-target}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
LOG="/tmp/zr-meeting"
CLIENT_LOG="$LOG/client.log"
OUTDIR="$ROOT/docs/perf/raw"
MINUTES="${ZR_MIX_MINUTES:-30}"
PEERS="${ZR_MIX_PEERS:-20}"
WINDOW=$((MINUTES * 60))
PROBE="$LOG/mix-probe.json"

# One `audio device ring` line per minute: cumulative counters. The per-minute
# delta is the rate; the histogram bins those deltas.
analyze() {
  if [ ! -f "$CLIENT_LOG" ]; then
    echo "mix-drill: no client log at $CLIENT_LOG (run it first)" >&2
    return 1
  fi
  local stamp summary
  stamp="$(date +%Y-%m-%dT%H-%M-%S)"
  summary="$OUTDIR/audio-mix-$stamp.txt"
  {
    echo "audio mix drill: window ${WINDOW}s, ${PEERS} synthetic publishers, room loopback"
    echo "commit=$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null)  $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    python3 - "$CLIENT_LOG" "$MINUTES" <<'PY'
import re, statistics, sys

log, minutes = sys.argv[1], int(sys.argv[2])
dev_re = re.compile(
    r"audio device ring device_ms=([\d.]+) blocks=(\d+) catchups=(\d+) resyncs=(\d+) "
    r"capped=(\d+) dropped_frames=(\d+) xruns=(\d+) errors=(\d+) ring_dropped=(\d+)")
und_re = re.compile(r"path_underruns=(\d+)")
skip_re = re.compile(r"forced_skip_frames=(\d+)")

dev, path = [], []
for line in open(log, errors="replace").read().splitlines():
    m = dev_re.search(line)
    if m:
        dev.append([float(x) for x in m.groups()])
        continue
    if "audio path" in line:
        u, s = und_re.search(line), skip_re.search(line)
        if u and s:
            path.append([float(u.group(1)), float(s.group(1))])

if len(dev) < 3:
    print(f"only {len(dev)} device-ring lines: too few to judge (need >= 3 minutes)")
    sys.exit(0)

# names for the dev columns
names = ["device_ms", "blocks", "catchups", "resyncs", "capped",
         "dropped", "xruns", "errors", "ring_dropped"]
print("per-minute (deltas; minute 1 is the warm-up, excluded from the rates):")
head = "  min  " + "  ".join(f"{n[:7]:>7}" for n in names[:1] + names[2:])
print(head)
hist = {}
for i in range(1, len(dev)):
    d = [dev[i][k] - dev[i - 1][k] for k in range(len(names))]
    xr = int(d[6])
    hist[xr] = hist.get(xr, 0) + 1
    print("  {min:>3}  {ms:>7.1f}  {ca:>7.0f}  {re:>7.0f}  {cp:>7.0f}  "
          "{dr:>7.0f}  {xr:>7.0f}  {er:>7.0f}  {rd:>7.0f}".format(
              min=i, ms=d[0], ca=d[2], re=d[3], cp=d[4], dr=d[5], xr=d[6],
              er=d[7], rd=d[8]))

late = len(dev) - 1
xr_late = dev[-1][6] - dev[0][6]
er_late = dev[-1][7] - dev[0][7]
print()
print(f"device xruns: {int(xr_late)} over {late} min after the first minute "
      f"= {xr_late / late * 60:.1f}/hour")
print(f"backend I/O errors: {int(er_late)} ({er_late / late * 60:.1f}/hour)")
print("per-minute xrun histogram (xruns -> minutes): " +
      ", ".join(f"{k}->{v}" for k, v in sorted(hist.items())))
if path:
    pu = path[-1][0] - path[0][0]
    fs = path[-1][1] - path[0][1]
    print(f"path underruns {int(pu)} ({pu / late * 60:.1f}/hour), "
          f"forced skips {int(fs)} ({fs / late * 60:.1f}/hour)")
    # The acceptance line, after the first minute: both counters <= 2/hour.
    ok = pu / late * 60 <= 2.0 and fs / late * 60 <= 2.0
    print("acceptance (<=2/h after minute 1 for both): " + ("PASS" if ok else "MISS"))
PY
  } | tee "$summary"
  echo ""
  echo "summary: $summary (commit it)"
}

case "${1:-run}" in
  analyze)
    analyze
    ;;
  run|*)
    cd "$ROOT" || exit 1
    bash "$ROOT/scripts/desktop-meeting-run.sh" build || exit 1
    # The drill is about **device** xruns, and only the real device reports them:
    # without this the meeting client mixes to the null sink and every xrun is a
    # zero that measures nothing. `desktop-meeting-run.sh build` builds the plain
    # client, so the cpal backend is added on top here.
    cargo build --release -p zoom-desktop --features audio-device || exit 1
    mkdir -p "$OUTDIR"
    echo "running the mix drill: ${MINUTES} min, ${PEERS} publishers" >&2
    bash "$ROOT/scripts/desktop-meeting-run.sh" run "$PROBE" $((WINDOW + 120)) \
      "mix-${MINUTES}m" "$PEERS" "$WINDOW" || echo "mix-drill: run exited $?" >&2
    analyze
    ;;
esac
