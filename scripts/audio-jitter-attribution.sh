#!/usr/bin/env bash
# Attribute the audio jitter of a live run to the SFU and to the legs it does not
# own (the encoder and the transport to the SFU). See
# scripts/audio-jitter-attribution.py for how the table is built.
#
#   bash scripts/audio-jitter-attribution.sh synthetic [window-s]   # default 120
#   bash scripts/audio-jitter-attribution.sh chrome-win  [window-s] # Windows Chrome
#   bash scripts/audio-jitter-attribution.sh chrome-wsl  [window-s] # WSL Chromium
#
# `synthetic` runs the in-WSL synthetic publishers (`desktop-meeting-run.sh`): 20
# Opus publishers on loopback, no Chrome. `chrome-win` runs the Windows-Chrome
# marker drill through `audio-latency-real.ps1` (Playwright, Windows Chrome,
# UDP across the WSL VM boundary). `chrome-wsl` is the same drill with the
# Playwright Chromium that runs *inside* WSL, so the publisher loopback never
# leaves the VM.
#
# Each writes its analysis to docs/perf/raw/audio-jitter-<case>-<stamp>.txt
# (commit it). The SFU residence is read from the zoomd log; the client jitter
# from the client log. Neither is invented here.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
CASE="${1:-synthetic}"
WINDOW="${2:-120}"
OUTDIR="$ROOT/docs/perf/raw"
STAMP="$(date +%Y-%m-%dT%H-%M-%S)"
OUT="$OUTDIR/audio-jitter-${CASE}-${STAMP}.txt"
DISTRO="${ZR_WSL_DISTRO:-Ubuntu-24.04}"
mkdir -p "$OUTDIR"

run_synthetic() {
  local probe=/tmp/zr-attr/probe.json
  mkdir -p /tmp/zr-attr
  echo "synthetic: 20 Opus publishers on loopback, window ${WINDOW}s" >&2
  bash "$ROOT/scripts/desktop-meeting-run.sh" run "$probe" $((WINDOW + 120)) \
    "attr-${CASE}" 20 "$WINDOW" >/tmp/zr-attr/run.log 2>&1
  echo "synthetic run rc=$?" >&2
  ZOOMD=/tmp/zr-meeting/zoomd.log
  CLIENT=/tmp/zr-meeting/client.log
}

run_chrome() {
  local wsl="$1"
  echo "chrome (wsl=$wsl): the marker drill, window ${WINDOW}s" >&2
  local env=""
  [ "$wsl" = "1" ] && env="ZR_PUBLISHER_INSIDE_WSL=1"
  powershell.exe -NoProfile -ExecutionPolicy Bypass \
    -File "$(wslpath -w "$ROOT/scripts/audio-latency-real.ps1")" \
    -Label "attr-${CASE}" -Window "$WINDOW" -Distro "$DISTRO" \
    -ClientEnv "$env" -SkipBuild >&2
  echo "chrome run rc=$?" >&2
  ZOOMD="/mnt/c/Users/$USER/AppData/Local/Temp/zoom-rust-e2e/zoomd.latency.log"
  # The drill writes the client log where it was told; the Playwright spec uses
  # /tmp/zr-latency/client-<label>.log for the sweep. Fall back to that.
  CLIENT="/tmp/zr-latency/client-attr-${CASE}.log"
}

case "$CASE" in
  synthetic) run_synthetic ;;
  chrome-win) run_chrome 0 ;;
  chrome-wsl) run_chrome 1 ;;
  *) echo "usage: $0 synthetic|chrome-win|chrome-wsl [window-s]" >&2; exit 2 ;;
esac

{
  echo "audio jitter attribution: case=$CASE window=${WINDOW}s"
  echo "commit=$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null)  $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "zoomd log:  ${ZOOMD:-<none>}"
  echo "client log: ${CLIENT:-<none>}"
  echo ""
  python3 "$ROOT/scripts/audio-jitter-attribution.py" "${ZOOMD:-/dev/null}" "${CLIENT:-/dev/null}" \
    --label "$CASE"
} | tee "$OUT"
echo "" >&2
echo "wrote $OUT (commit it)" >&2
