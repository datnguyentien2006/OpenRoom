#!/usr/bin/env bash
# Ear calibration: record the client's *own* output — the sink monitor, which is
# the signal as it leaves the app and **before** the WSLg/RDP leg — to a WAV
# while the operator speaks into Chrome in bursts, and write the detector's event
# list beside it.
#
# Why this separates the app from the leg: Windows playback carries the RDP leg,
# so a dropout heard on Windows is only the app's if it is also in this WAV. The
# WAV is the app's output; the ear on Windows judges the leg.
#
#   # 1. On Windows: bring up the server and the web shell, and print the URL.
#   .\scripts\e2e.ps1 -Serve
#   # 2. In Chrome: register, start/join a meeting, allow the microphone, and
#   #    copy the room id out of the URL.
#   # 3. In WSL: record that room while you speak in bursts.
#   OPENROOM_ROOM=<room-id> bash scripts/audio-capture-listen.sh           # default
#   OPENROOM_ROOM=<room-id> PULSE_LATENCY_MSEC=40 bash scripts/audio-capture-listen.sh
#   OPENROOM_ROOM=<room-id> PULSE_LATENCY_MSEC=60 bash scripts/audio-capture-listen.sh
#
# PULSE_LATENCY_MSEC is applied to the **client only**; `parec` is launched with
# `env -u PULSE_LATENCY_MSEC` so the recorder's buffer is constant across runs.
#
# Speak in **10 s bursts with 10 s silences** for the whole window (at least six
# bursts). The WAV and the list land OUTSIDE the repo (the voice must never be
# committed) under `OUT`, which defaults to the Windows user profile; the script
# prints the Windows path when it is done.
#
#   OUT=/some/dir   override the output directory
#   OPENROOM_SERVER       the server the client joins (default http://127.0.0.1:8080)
set -uo pipefail

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/openroom-target}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
BIN="$CARGO_TARGET_DIR/release/openroom-desktop"
LOG="/tmp/openroom-ear"
MINUTES="${1:-5}"
RATE=48000
CHANNELS=2

server="${OPENROOM_SERVER:-http://127.0.0.1:8080}"
room="${OPENROOM_ROOM:-}"
if [ -z "$room" ]; then
  echo "audio-capture-listen: OPENROOM_ROOM is unset." >&2
  echo "  1) on Windows:  .\\scripts\\e2e.ps1 -Serve" >&2
  echo "  2) in Chrome:   join a meeting, allow the microphone, copy the room id" >&2
  echo "  3) in WSL:      OPENROOM_ROOM=<room-id> bash scripts/audio-capture-listen.sh" >&2
  exit 2
fi
if ! command -v parec >/dev/null 2>&1 || ! command -v pactl >/dev/null 2>&1; then
  echo "audio-capture-listen: parec/pactl not found (pulseaudio-utils)" >&2
  exit 2
fi

# Outside the repo by default: a Windows path so the operator can play it, or the
# Linux home if the Windows profile cannot be resolved.
default_out() {
  local p u
  if [ -x /mnt/c/Windows/System32/cmd.exe ]; then
    p="$(/mnt/c/Windows/System32/cmd.exe /c echo %USERPROFILE% 2>/dev/null | tr -d '\r')"
  fi
  # `wslpath -u ""` answers `.`, which would put the voice in the repo; only
  # convert a real Windows path.
  if [ -n "$p" ]; then u="$(wslpath -u "$p" 2>/dev/null)"; fi
  if [ -n "${u:-}" ] && [ -d "$u" ]; then echo "$u/openroom-ear"; else echo "$HOME/openroom-ear"; fi
}
OUT="${OUT:-$(default_out)}"
mkdir -p "$OUT" "$LOG"
stamp="$(date +%Y-%m-%dT%H-%M-%S)"
raw="$OUT/ear-$stamp.raw"
wav="$OUT/ear-$stamp.wav"
events="$OUT/ear-$stamp.events.txt"
pulse="${PULSE_LATENCY_MSEC:-default}"

# Record mode (spec 2.3): off unless OPENROOM_RECORD is set. On, the client taps every
# audio stage plus the received RTP payloads into a run directory, and the
# verdict runs on the way out. The taps are bounded (a fixed ring per stage and
# a per-stage byte cap), so a long meeting cannot fill the disk.
rec=0
case "${OPENROOM_RECORD:-}" in 1|on|true|yes) rec=1 ;; esac
if [ "$rec" = 1 ]; then
  OPENROOM_RECORD=1
  OPENROOM_RECORD_DIR="${OPENROOM_RECORD_DIR:-$OUT/rec-$stamp}"
  export OPENROOM_RECORD OPENROOM_RECORD_DIR
  mkdir -p "$OPENROOM_RECORD_DIR"
fi

echo "audio-capture-listen: $MINUTES min, Pulse=$pulse, room=$room"
echo "  out: $OUT  (play the WAV on Windows with headphones)"
if [ "$rec" = 1 ]; then
  echo "  record: $OPENROOM_RECORD_DIR (stage taps, RTP, offline reference, verdict)"
fi
echo "  speak in 10 s bursts with 10 s silences, at least six bursts" >&2

# --- build the client with the device backend --------------------------------
cd "$ROOT" || exit 1
cargo build --release -p openroom-desktop --features audio-device || exit 1
[ -x "$BIN" ] || { echo "audio-capture-listen: $BIN missing" >&2; exit 3; }

# --- capture the sink monitor and run the client -----------------------------
sink="$(pactl get-default-sink 2>/dev/null)"
if [ -z "$sink" ]; then
  sink="$(pactl info 2>/dev/null | sed -n 's/^Default Sink: //p')"
fi
if [ -z "$sink" ]; then
  echo "audio-capture-listen: no default sink (is WSLg's PulseAudio up?)" >&2
  exit 3
fi
monitor="$sink.monitor"
echo "capturing $monitor for $((MINUTES + 1)) min" >&2
rm -f "$raw"
# `env -u PULSE_LATENCY_MSEC`: the recorder must not inherit the client's Pulse
# request, or a "tight buffer" run changes two things at once and the ear cannot
# attribute the buzz. See the client env block below.
timeout "$((MINUTES * 60 + 60))" env -u PULSE_LATENCY_MSEC \
  parec -d "$monitor" --format=s16le --rate="$RATE" \
  --channels="$CHANNELS" >"$raw" 2>"$LOG/parec.log" &
parec_pid=$!

# The client is a pure receiver: whatever Chrome publishes is what it plays, and
# therefore what the monitor carries. The Pulse request is the only variable the
# three candidate commands change **on the client side**. `parec` above is launched
# with `env -u PULSE_LATENCY_MSEC`, so the recorder's own buffer is the same in
# every run: the earlier 40/60 ms captures exported the variable into this shell,
# where the recorder inherited it too, and the ear reported "buzzy" on a run whose
# recorder was as tight as the client. The client env below is the only place the
# variable is applied.
client_env=(OPENROOM_SERVER="$server" OPENROOM_ROOM="$room" OPENROOM_NAME="Listen"
            OPENROOM_AUDIO_JITTER="${OPENROOM_AUDIO_JITTER:-mean}"
            OPENROOM_RECORD="${OPENROOM_RECORD:-0}" OPENROOM_RECORD_DIR="${OPENROOM_RECORD_DIR:-}"
            # The app joins a room from the environment only in measurement
            # mode. Without the probe gate it sits on the welcome screen, opens
            # no speaker, and the monitor records silence — the client log then
            # has no "audio output device opened" line and the record taps stay
            # empty. `OPENROOM_BUDGET_SECONDS` ends the run at the listening window, so
            # the app exits through its own path (which finalizes the recorder).
            OPENROOM_BUDGET_PROBE="$LOG/probe.json" OPENROOM_BUDGET_SCREEN="meeting"
            OPENROOM_BUDGET_SECONDS="$((MINUTES * 60))")
if [ -n "${PULSE_LATENCY_MSEC:-}" ]; then
  client_env+=(PULSE_LATENCY_MSEC="$PULSE_LATENCY_MSEC")
fi
env "${client_env[@]}" \
  timeout "$((MINUTES * 60 + 30))" "$BIN" >"$LOG/client.log" 2>&1
rc=$?
kill "$parec_pid" 2>/dev/null
wait "$parec_pid" 2>/dev/null
echo "audio-capture-listen: client exited $rc (124 = its own window closed first)" >&2

if [ "$rec" = 1 ]; then
  echo "" >&2
  echo "--- record-mode verdict ---" >&2
  python3 "$ROOT/scripts/audio-record-verdict.py" "$OPENROOM_RECORD_DIR" || true
  du -sh "$OPENROOM_RECORD_DIR" 2>/dev/null | sed 's/^/  record disk: /' >&2
fi

# --- WAV, so the operator can play it on Windows -----------------------------
if command -v ffmpeg >/dev/null 2>&1; then
  ffmpeg -y -loglevel error -f s16le -ar "$RATE" -ac "$CHANNELS" -i "$raw" "$wav" || true
elif command -v sox >/dev/null 2>&1; then
  sox -t raw -e signed -b 16 -r "$RATE" -c "$CHANNELS" "$raw" "$wav" || true
else
  python3 - "$raw" "$wav" "$RATE" "$CHANNELS" <<'PY'
import sys, wave
raw, wav, rate, ch = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
with open(raw, "rb") as f, wave.open(wav, "wb") as w:
    w.setnchannels(ch); w.setsampwidth(2); w.setframerate(rate)
    while True:
        block = f.read(1 << 20)
        if not block:
            break
        w.writeframes(block)
PY
fi

# --- the detector's event list -----------------------------------------------
python3 "$ROOT/scripts/audio-dropout-scan.py" "$raw" --rate "$RATE" \
  --channels "$CHANNELS" --skip 30 --events-out "$events" \
  >"$OUT/ear-$stamp.scan.txt" 2>&1 || true

win_raw="$(wslpath -w "$raw" 2>/dev/null || echo "$raw")"
win_wav="$(wslpath -w "$wav" 2>/dev/null || echo "$wav")"
win_events="$(wslpath -w "$events" 2>/dev/null || echo "$events")"
echo ""
echo "audio-capture-listen: done"
echo "  WAV    (play this on Windows): $win_wav"
echo "  events (timestamp, size):       $win_events"
echo "  raw    (for re-scanning):       $win_raw"
echo "  scan   (the detector's report): $(wslpath -w "$OUT/ear-$stamp.scan.txt" 2>/dev/null || echo "$OUT/ear-$stamp.scan.txt")"
echo ""
echo "Listen with headphones and note the timestamps where you hear a dropout."
echo "The events file is the detector's candidates; your notes are the ground truth."
