#!/usr/bin/env bash
# Attribute the audio jitter of a live run to the SFU and to the legs it does not
# own (the publisher's capture/encode and the transport to the SFU). See
# scripts/audio-jitter-attribution.py for how the table is built.
#
#   bash scripts/audio-jitter-attribution.sh synthetic  [window-s]   # default 180
#   bash scripts/audio-jitter-attribution.sh chrome-win [window-s]   # Windows Chrome
#
# `synthetic` runs the in-WSL synthetic publishers (`desktop-meeting-run.sh`): 20
# Opus publishers on loopback, no Chrome, so the arrival jitter the client sees is
# the SFU's and the loopback's. `chrome-win` runs the marker drill through
# `audio-latency-real.ps1` (Playwright, the *installed Windows Chrome*, UDP across
# the WSL VM boundary): the same SFU, but the publisher is a real browser and its
# packets cross Windows->WSL localhost forwarding.
#
# There is no `chrome-wsl` case: this host has no Linux Node or Chromium inside
# WSL, so the Playwright drill can only drive the Windows Chrome
# (`web/playwright.config.ts` pins `channel: "chrome"`). The SFU/Chrome/forwarding
# split is therefore (i) vs (iii): the SFU's own share is read directly on the
# openroomd side in both, and the difference between the two client columns is the
# browser-plus-forwarding leg. Say so in a report rather than inventing a case.
#
# Each writes its analysis to docs/perf/raw/audio-jitter-<case>-<stamp>.txt
# (commit it). The SFU residence is read from the openroomd log; the client jitter
# from the client log. Neither is invented here.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
CASE="${1:-synthetic}"
WINDOW="${2:-$( [ "$CASE" = synthetic ] && echo 180 || echo 120 )}"
OUTDIR="$ROOT/docs/perf/raw"
STAMP="$(date +%Y-%m-%dT%H-%M-%S)"
OUT="$OUTDIR/audio-jitter-${CASE}-${STAMP}.txt"
DISTRO="${OPENROOM_WSL_DISTRO:-Ubuntu-24.04}"
mkdir -p "$OUTDIR"

run_synthetic() {
  local probe=/tmp/openroom-attr/probe.json
  mkdir -p /tmp/openroom-attr
  echo "synthetic: ${OPENROOM_ATTR_PEERS:-20} Opus publishers on loopback, window ${WINDOW}s" >&2
  rm -f /tmp/openroom-meeting/openroomd.log /tmp/openroom-meeting/client.log
  bash "$ROOT/scripts/desktop-meeting-run.sh" run "$probe" $((WINDOW + 120)) \
    "attr-${CASE}" "${OPENROOM_ATTR_PEERS:-20}" "$WINDOW" >/tmp/openroom-attr/run.log 2>&1
  echo "synthetic run rc=$?" >&2
  OPENROOMD=/tmp/openroom-meeting/openroomd.log
  CLIENT=/tmp/openroom-meeting/client.log
}

run_chrome() {
  echo "chrome-win: the marker drill, installed Windows Chrome, window ${WINDOW}s" >&2
  # The sink's own reported latency, sampled beside the run, so the one-run
  # latency budget can carry it from the same window (never summed into the
  # client's own number).
  local sinkfile=/tmp/openroom-attr/sink-chrome.txt
  mkdir -p /tmp/openroom-attr
  : > "$sinkfile"
  (
    local sink
    sink="$(pactl get-default-sink 2>/dev/null || pactl info 2>/dev/null | sed -n 's/^Default Sink: //p')"
    for _ in $(seq 1 $((WINDOW + 60))); do
      local usec
      usec="$(pactl list sinks 2>/dev/null | awk -v s="$sink" \
        '$0 ~ ("Name: " s "$") {f=1} f && /Latency:/ {print $2; exit}')"
      echo "${usec:-0}" >>"$sinkfile"
      sleep 1
    done
  ) &
  local sampler=$!
  powershell.exe -NoProfile -ExecutionPolicy Bypass \
    -File "$(wslpath -w "$ROOT/scripts/audio-latency-real.ps1")" \
    -Label "attr-${CASE}" -Window "$WINDOW" -Distro "$DISTRO" \
    -SkipBuild >&2
  echo "chrome run rc=$?" >&2
  kill "$sampler" 2>/dev/null; wait "$sampler" 2>/dev/null
  # The drill writes openroomd's log under the *Windows* user temp (the ps1's $tmp),
  # not a WSL path; find it rather than guessing the Windows user name.
  OPENROOMD="$(ls -1 /mnt/c/Users/*/AppData/Local/Temp/openroom-e2e/openroomd.latency.log 2>/dev/null | head -1)"
  CLIENT="/tmp/openroom-latency/client-attr-${CASE}.log"
  SINK="$sinkfile"
}

case "$CASE" in
  synthetic)  run_synthetic ;;
  chrome-win) run_chrome ;;
  chrome-wsl)
    echo "chrome-wsl: not available on this host — WSL has no Linux Node or" >&2
    echo "Chromium, and the Playwright drill drives the installed Windows Chrome" >&2
    echo "only (web/playwright.config.ts: channel \"chrome\"). Use chrome-win." >&2
    exit 3 ;;
  *) echo "usage: $0 synthetic|chrome-win [window-s]" >&2; exit 2 ;;
esac

{
  echo "audio jitter attribution: case=$CASE window=${WINDOW}s"
  echo "commit=$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null)  $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "openroomd log:  ${OPENROOMD:-<none>}"
  echo "client log: ${CLIENT:-<none>}"
  echo ""
  python3 "$ROOT/scripts/audio-jitter-attribution.py" "${OPENROOMD:-/dev/null}" "${CLIENT:-/dev/null}" \
    --label "$CASE"
  if [ -n "${SINK:-}" ] && [ -s "$SINK" ]; then
    python3 - "$SINK" <<'PY'
import statistics, sys
v = [int(x) for x in open(sys.argv[1]).read().split() if x.strip().isdigit() and int(x) > 0]
if v:
    p50 = statistics.median(v) / 1000.0
    print(f"# sink's own reported latency: {p50:.1f} ms p50 "
          f"({max(v)/1000.0:.1f} max) over {len(v)} pctl samples — reported separately")
PY
  fi
} | tee "$OUT"
echo "" >&2
echo "wrote $OUT (commit it)" >&2
