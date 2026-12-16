#!/usr/bin/env bash
# Item 2c: the apples-to-apples sink control. The earlier sink control played a
# single constant tone; the drill plays a 20-stream summed mix. This plays the
# **same** offline-rendered mix the detector's own negative control uses, through
# the default sink, captures it back through the sink monitor, and runs the same
# detector — so the drill's ~200/h can be attributed: ~0/h here means the rate is
# our process; a similar rate means the sink or the host is the cause.
#
#   bash scripts/audio-sink-mix-control.sh [minutes]        (default 15)
#
# The WAV and the raw capture are large and are written OUTSIDE the repo ($OUT,
# default /tmp/openroom-meeting); they are never committed. The scan summary is printed.
set -uo pipefail
export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
MINUTES="${1:-15}"
RATE=48000
CHANNELS=2
OUT="${OUT:-/tmp/openroom-meeting}"
mkdir -p "$OUT"
stamp="$(date +%Y-%m-%dT%H-%M-%S)"
wav="$OUT/sink-mix-$stamp.wav"
raw="$OUT/sink-mix-$stamp.raw"
scan="$OUT/sink-mix-$stamp.scan.txt"

if ! command -v paplay >/dev/null 2>&1 || ! command -v parec >/dev/null 2>&1; then
  echo "audio-sink-mix-control: paplay/parec not found (pulseaudio-utils)" >&2
  exit 2
fi

secs=$((MINUTES * 60))
echo "audio-sink-mix-control: ${MINUTES} min, rendering ${secs}s of the 20-publisher mix" >&2
python3 "$ROOT/scripts/audio-dropout-scan.py" --render-out "$wav" \
  --render-seconds "$secs" --render-publishers 20 --rate "$RATE" --channels "$CHANNELS" || exit 3

sink="$(pactl get-default-sink 2>/dev/null)"
if [ -z "$sink" ]; then
  sink="$(pactl info 2>/dev/null | sed -n 's/^Default Sink: //p')"
fi
if [ -z "$sink" ]; then
  echo "audio-sink-mix-control: no default sink (is WSLg's PulseAudio up?)" >&2
  exit 3
fi
monitor="$sink.monitor"

# `env -u PULSE_LATENCY_MSEC`: the recorder's buffer must be constant; there is no
# client here to give the variable to, so it must not leak in from the shell.
echo "capturing $monitor for $((secs + 10))s, then playing the mix through $sink" >&2
rm -f "$raw"
timeout "$((secs + 10))" env -u PULSE_LATENCY_MSEC \
  parec -d "$monitor" --format=s16le --rate="$RATE" --channels="$CHANNELS" \
  >"$raw" 2>"$OUT/sink-mix-parec.log" &
parec_pid=$!
sleep 2
paplay "$wav"
rc=$?
sleep 2
kill "$parec_pid" 2>/dev/null
wait "$parec_pid" 2>/dev/null

echo ""
echo "--- audible-dropout scan of the replayed mix (the drill's own detector) ---"
python3 "$ROOT/scripts/audio-dropout-scan.py" "$raw" --rate "$RATE" \
  --channels "$CHANNELS" --skip 60 | tee "$scan"
echo ""
echo "audio-sink-mix-control: done"
echo "  paplay rc=$rc (124 = the timeout, not a failure)"
echo "  wav  (huge, not committed): $wav"
echo "  raw  (huge, not committed): $raw"
echo "  scan (the summary):         $scan"
