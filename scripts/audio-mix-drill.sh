#!/usr/bin/env bash
# The 30-minute audio mix drill: the native client receiving real decoded Opus
# from synthetic publishers, long enough to see the device xrun rate rather than
# the start-up transient. The order's clean-evidence item asks for a per-minute
# device-xrun histogram and xruns/hour **after the first minute**.
#
#   bash scripts/audio-mix-drill.sh                 # build + a 30 min, 20-peer run
#   bash scripts/audio-mix-drill.sh analyze         # re-analyse the last run only
#   OPENROOM_MIX_MINUTES=10 OPENROOM_MIX_PEERS=3 bash scripts/audio-mix-drill.sh
#
# The client and the publishers are the same stack `desktop-meeting-run.sh`
# brings up on loopback (openroomd, s6-load replaying real encoded H.264 + Opus); the
# only difference is the window, and that this script reads the client's own
# once-a-minute `audio device ring` lines back as a histogram.
#
# It writes the summary to docs/perf/raw/audio-mix-<timestamp>.txt (commit it).
set -uo pipefail

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/openroom-target}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
LOG="/tmp/openroom-meeting"
CLIENT_LOG="$LOG/client.log"
CAPTURE="$LOG/mix-capture.raw"
OUTDIR="$ROOT/docs/perf/raw"
MINUTES="${OPENROOM_MIX_MINUTES:-30}"
PEERS="${OPENROOM_MIX_PEERS:-20}"
WINDOW=$((MINUTES * 60))
PROBE="$LOG/mix-probe.json"

# One `audio device ring` line per minute: cumulative counters. The per-minute
# delta is the rate; the histogram bins those deltas.
analyze() {
  if [ ! -f "$CLIENT_LOG" ]; then
    # The meeting runner tears its own log dir down on exit, so a re-analysis has
    # to fall back to the snapshot the run flow kept for exactly this.
    local snap
    snap="$(ls -t /tmp/openroom-mix-client-*.log 2>/dev/null | head -1)"
    if [ -n "$snap" ]; then
      echo "mix-drill: $CLIENT_LOG is gone; using snapshot $snap" >&2
      CLIENT_LOG="$snap"
    else
      echo "mix-drill: no client log at $CLIENT_LOG (run it first)" >&2
      return 1
    fi
  fi
  local stamp summary
  stamp="$(date +%Y-%m-%dT%H-%M-%S)"
  summary="$OUTDIR/audio-mix-$stamp.txt"
  {
    echo "audio mix drill: window ${WINDOW}s, ${PEERS} synthetic publishers, room loopback"
    echo "commit=$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null)  $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "device-side lead: ${OPENROOM_AUDIO_LEAD_MS:-product default 80 ms}  device trace: ${OPENROOM_DEVICE_TRACE:-off}"
    python3 - "$CLIENT_LOG" "$MINUTES" <<'PY'
import re, statistics, sys

log, minutes = sys.argv[1], int(sys.argv[2])
dev_re = re.compile(
    r"audio device ring device_ms=([\d.]+) blocks=(\d+) catchups=(\d+) resyncs=(\d+) "
    r"capped=(\d+) dropped_frames=(\d+) xruns=(\d+) errors=(\d+) ring_dropped=(\d+)")
und_re = re.compile(r"path_underruns=(\d+)")
skip_re = re.compile(r"forced_skip_frames=(\d+)")
pid_re = re.compile(r"participant=([0-9a-f]+)")
trace_re = re.compile(r"audio device underrun #\d+ unix_ms=(\d+)")

# The `audio path` line is cumulative per participant and repeats every minute,
# so the acceptance figure is the **last** line per participant, not the delta
# between the first and last line the file happens to end on (with 20
# participants that delta is meaningless and can even read negative).
dev, per, trace_times = [], {}, []
for line in open(log, errors="replace").read().splitlines():
    m = dev_re.search(line)
    if m:
        dev.append([float(x) for x in m.groups()])
        continue
    if "audio device underrun" in line:
        t = trace_re.search(line)
        if t:
            trace_times.append(int(t.group(1)))
        continue
    if "audio path" in line:
        u, s, p = und_re.search(line), skip_re.search(line), pid_re.search(line)
        if u and s and p:
            per[p.group(1)] = (int(u.group(1)), int(s.group(1)))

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
if per:
    us = sorted(v[0] for v in per.values())
    fs = sorted(v[1] for v in per.values())
    med = statistics.median
    print(f"per-participant path underruns: median {med(us):.0f}, "
          f"min {us[0]}, max {us[-1]} ({len(us)} participants, {late} min)")
    # The per-participant distribution, not just its median: the acceptance
    # names agreement within 2x and one 124-underrun seat hid behind a median.
    print("per-participant underruns (id=count, sorted): " +
          ", ".join(f"{k[:8]}={v[0]}" for k, v in
                    sorted(per.items(), key=lambda kv: kv[1][0])))
    if trace_times:
        ts = sorted(trace_times)
        print(f"device underrun trace (OPENROOM_DEVICE_TRACE): {len(ts)} events, "
              f"first unix_ms={ts[0]}, last unix_ms={ts[-1]}")
    print(f"per-participant forced skips: median {med(fs):.0f}, max {fs[-1]}")
    # The acceptance, after the first minute, per participant: the median
    # participant's raw underruns and forced skips are both <= 2/hour.
    ok = med(us) / late * 60 <= 2.0 and med(fs) / late * 60 <= 2.0
    print("acceptance (raw, <=2/h after minute 1 for both): " + ("PASS" if ok else "MISS"))
PY
    # Criterion 4 is wired on **audible** dropouts, not the raw counter PLC
    # conceals; the sink-monitor capture is scanned for gaps/steps > 10 ms.
    echo ""
    echo "--- audible-dropout scan of the sink-monitor capture ---"
    if [ -f "$CAPTURE" ]; then
      python3 "$ROOT/scripts/audio-dropout-scan.py" "$CAPTURE" \
        --rate 48000 --channels 2 --skip 60
    else
      echo "no sink-monitor capture at $CAPTURE (the run did not capture the device)"
    fi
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
    cargo build --release -p openroom-desktop --features audio-device || exit 1
    mkdir -p "$OUTDIR"
    # parec writes straight into $CAPTURE; the meeting runner creates $LOG only
    # later, so make it here or a fresh host silently captures nothing.
    mkdir -p "$LOG"
    echo "running the mix drill: ${MINUTES} min, ${PEERS} publishers" >&2
    # Capture the sink's monitor alongside the run: the mix publishers replay a
    # steady 440 Hz tone, so the capture is a *continuous* signal and a silence
    # gap or a step burst in it is an audible dropout, not a programming silence.
    rm -f "$CAPTURE"
    parec_pid=""
    if command -v parec >/dev/null 2>&1; then
      monitor="$(pactl get-default-sink 2>/dev/null || pactl info 2>/dev/null | sed -n 's/^Default Sink: //p').monitor"
      echo "capturing sink monitor $monitor for $((WINDOW + 60))s" >&2
      timeout "$((WINDOW + 60))" env -u PULSE_LATENCY_MSEC \
        parec -d "$monitor" --format=s16le --rate=48000 \
        --channels=2 >"$CAPTURE" 2>"$LOG/parec.log" &
      parec_pid=$!
    else
      echo "mix-drill: parec not found; no audible-dropout capture this run" >&2
    fi
    bash "$ROOT/scripts/desktop-meeting-run.sh" run "$PROBE" $((WINDOW + 120)) \
      "mix-${MINUTES}m" "$PEERS" "$WINDOW" || echo "mix-drill: run exited $?" >&2
    # The runner tears its own log dir down on exit, so keep the client log where
    # a later re-analysis can still find it.
    cp "$CLIENT_LOG" "/tmp/openroom-mix-client-$(date +%Y%m%dT%H%M%S).log" 2>/dev/null || true
    [ -n "${parec_pid:-}" ] && { kill "$parec_pid" 2>/dev/null; wait "$parec_pid" 2>/dev/null; }
    analyze
    ;;
esac
