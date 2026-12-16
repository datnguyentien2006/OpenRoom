#!/usr/bin/env bash
# The real mouth-to-ear latency run, for the operator to start by hand.
#
#   bash scripts/audio-latency-run.sh build            # client (audio-device) + doctor
#   bash scripts/audio-latency-run.sh markers [secs]   # generate the marker WAV
#   bash scripts/audio-latency-run.sh run [secs] [room]
#
# What it measures, and how:
#
#   1. A WAV of **marker chirps** — a 120 ms 1 kHz burst every 15 s, silence in
#      between — is fed to Chrome as its fake microphone
#      (`--use-file-for-fake-audio-capture`). Chrome publishes it through the
#      shipped SFU as real Opus.
#   2. The native client subscribes, decodes and plays through the real cpal
#      device (WSLg → the Windows sink).
#   3. `parec` captures that sink's **monitor** for the whole window, so the
#      capture holds the markers as the client actually played them.
#   4. The analyzer finds each marker onset and prints `onset_k - k*15s`. That
#      residual is the play-out latency plus one constant we cannot know (the
#      capture started at an arbitrary point on the sender's clock). Its **drift
#      over the window** is the thing the M2 defect moved: five to six minutes in
#      ten, which the old path hid because every test used continuous audio. A
#      first syllable that is late after a silence shows as one residual step
#      jumping and staying jumped.
#
# The absolute figure the operator hears is also in the client's own log — the
# `audio-latency`/`audio path` lines, one per minute, carry `mouth_to_ear_ms`
# (arrival trend + jitter + mixer + device ring). The marker train checks that
# figure against the wire; the ear checks both against reality.
#
# Honest limits, stated so the script cannot overclaim:
#   - It needs a Windows Chrome, a WSLg audio sink and a *quiet* room; nothing
#     here can create them. `build` reports what is missing.
#   - The marker WAV is generated, not committed (600 s mono 16-bit is ~57 MB);
#     only the 600 s window's analysis text is small enough to commit.
#   - `parec` on a sink monitor that is not carrying the client (e.g. the client
#     opened a different device) yields a silent capture and a clear "no markers
#     detected" — that is a wiring fault, not a latency number.
set -uo pipefail

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/openroom-target}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
BIN="$CARGO_TARGET_DIR/release/openroom-desktop"
LOG="${OPENROOM_AUDIO_LOG:-/tmp/openroom-audio-latency}"
OUTDIR="${OPENROOM_AUDIO_OUT:-$ROOT/docs/perf/raw}"
DEFAULT_SECONDS=600
MARK_PERIOD_S=15
SERVER="${OPENROOM_SERVER:-http://127.0.0.1:8080}"

usage() {
  sed -n '2,10p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  exit 2
}

# --- build -------------------------------------------------------------------
cmd_build() {
  cd "$ROOT" || exit 1
  local missing=0
  cargo build --release -p openroom-desktop --features audio-device || exit 1
  [ -x "$BIN" ] || { echo "build: $BIN is missing" >&2; missing=1; }
  for tool in parec pactl python3; do
    command -v "$tool" >/dev/null 2>&1 || { echo "build: '$tool' not found (audio-device support needed)" >&2; missing=1; }
  done
  if command -v pactl >/dev/null 2>&1; then
    local sink monitor
    sink="$(pactl get-default-sink 2>/dev/null || pactl info 2>/dev/null | sed -n 's/^Default Sink: //p')"
    monitor="${sink}.monitor"
    if pactl list short sources 2>/dev/null | grep -qF "$monitor"; then
      echo "audio sink: $sink (monitor: $monitor) — OK"
    else
      echo "audio sink: no '$monitor' — is WSLg audio up? (pactl list short sources)" >&2
      missing=1
    fi
  fi
  [ "$missing" -eq 0 ] || exit 3
  echo "build: ready. On Windows, start the server + web shell with:"
  echo "  .\\scripts\\e2e.ps1 -Serve"
}

# --- markers -----------------------------------------------------------------
cmd_markers() {
  local seconds="${1:-$DEFAULT_SECONDS}"
  local out="$LOG/markers.wav"
  mkdir -p "$LOG"
  python3 - "$out" "$seconds" "$MARK_PERIOD_S" <<'PY'
import array, math, struct, sys, wave
out, seconds, period = sys.argv[1], float(sys.argv[2]), float(sys.argv[3])
rate, burst, freq = 48000, 0.12, 1000.0
total = int(seconds * rate)
buf = array.array("h", bytes(2 * total))
markers, t = [], 0.0
while t + burst < seconds:
    markers.append(t)
    start, end = int(t * rate), int((t + burst) * rate)
    for i in range(end - start):
        buf[start + i] = int(0.5 * 32767 * math.sin(2 * math.pi * freq * i / rate))
    t += period
with wave.open(out, "wb") as w:
    w.setnchannels(1); w.setsampwidth(2); w.setframerate(rate)
    w.writeframes(buf.tobytes())
print(f"markers: {len(markers)} bursts of {burst*1000:.0f} ms every {period:.0f} s "
      f"in {seconds:.0f} s -> {out}")
PY
}

# --- the analyzer ------------------------------------------------------------
# Read raw s16le from parec, find the marker onsets, and print the residual
# series `onset_k - k*period`; its drift is the latency growth the run can see.
analyze() {
  local raw="$1" rate="$2" channels="$3"
  python3 - "$raw" "$rate" "$channels" "$MARK_PERIOD_S" <<'PY'
import array, math, sys
raw, rate, ch, period = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4])
data = array.array("h")
with open(raw, "rb") as f:
    data.frombytes(f.read())
data = data[: len(data) - (len(data) % ch)]
frames = len(data) // ch
# Click test: the largest sample-to-sample step in the whole capture, against a
# stated threshold. A clean marker is a 1 kHz burst at 0.5 FS, whose own largest
# step is ~2*pi*1000/48000*16383 = 2144 (< 25% FS); a failed fade at stream
# start, device start or a resync is a full-scale discontinuity and shows here
# even when the marker residual is flat.
step_thr = int(0.25 * 32767)
click_max, click_at, prev = 0, 0.0, None
for idx in range(0, len(data), ch):
    v = data[idx]
    if prev is not None:
        d = v - prev
        if d < 0:
            d = -d
        if d > click_max:
            click_max = d
            click_at = idx / (rate * ch)
    prev = v
win = rate // 100  # 10 ms
env = []
for i in range(0, frames, win):
    n = min(win, frames - i)
    base = i * ch
    s = 0.0
    for j in range(n):
        v = data[base + j * ch]
        s += v * v
    env.append((s / max(n, 1)) ** 0.5)
peak = max(env) if env else 0.0
thr = max(peak * 0.25, 300.0)
onsets, in_burst = [], False
for i, e in enumerate(env):
    if not in_burst and e > thr:
        in_burst = True
        onsets.append(i * win / rate)
    elif in_burst and e < thr * 0.5:
        in_burst = False
print(f"capture: {frames/rate:.1f} s, {len(data)} samples, {ch} ch, peak envelope {peak:.0f}")
print(f"click test: largest sample step {click_max} ({click_max/32767*100:.1f}% FS) at "
      f"t={click_at:.2f}s; threshold {step_thr} ({step_thr/32767*100:.0f}% FS) -> "
      f"{'PASS' if click_max <= step_thr else 'MISS'}")
print(f"markers detected: {len(onsets)} (period {period:.0f} s, expected ~{frames/rate/period:.0f})")
if len(onsets) < 2:
    print("no marker train found: the sink monitor did not carry the client's playback")
    sys.exit(0)
# The residual, robust to a MISSED marker. The detector can drop one burst (a
# faint onset, a dropout in the capture); indexing by enumeration then shifts
# every later marker by exactly one period, which reads as a 15 s step and a
# false FAIL — the artefact in audio-latency-rootcause-*. Stated tolerance: **one
# marker may be missed**. Instead of counting, each onset's index is recovered
# from its own time (`round((onset-first)/period)`), so a single miss leaves the
# series intact, and a real drift would have to exceed half a period to round the
# wrong way. A drift verdict also needs at least 3 markers to be meaningful.
first = onsets[0]
# One point per marker: the detector can fire twice inside one burst (a dip in
# the 120 ms tone re-triggers it), and both hits recover the same index. Keep the
# first per index, so the series is one point per marker and `missed` is exact.
by_k = {}
for o in onsets:
    k = round((o - first) / period)
    by_k.setdefault(k, o)
ks = sorted(by_k)
resid = [by_k[k] - first - k * period for k in ks]
steps = [abs(resid[i + 1] - resid[i]) for i in range(len(resid) - 1)]
missed = (ks[-1] + 1) - len(ks)  # markers the train should have had but the detector did not
print(f"residual (onset - onset_0 - k*{period:.0f}s): first {resid[0]:.3f}s  last {resid[-1]:.3f}s")
print(f"markers missed by the detector: {missed} (tolerated: <= 1; k recovered per onset)")
print(f"latency drift over the run: {resid[-1] - resid[0]:+.3f} s "
      f"(min {min(resid):.3f}, max {max(resid):.3f})")
if steps:
    print(f"largest residual step between markers: {max(steps):.3f} s "
          f"(a talkspurt jump would show here)")
# The measurement itself, so an analysis text is a complete record and the
# numbers can be re-derived without the 100 MB capture.
print("onsets_s: " + ",".join(f"{o:.3f}" for o in onsets))
print("residual_s: " + ",".join(f"{r:.3f}" for r in resid))
if len(resid) < 3:
    print("verdict: INCONCLUSIVE  (fewer than 3 markers: too few for a drift)")
elif missed > 1:
    print(f"verdict: INCONCLUSIVE  ({missed} markers missed, tolerance is 1)")
else:
    verdict = "PASS" if abs(resid[-1] - resid[0]) < 0.5 and max(steps) < 0.5 else "FAIL"
    print(f"verdict: {verdict}  (want |drift| < 0.5 s and no step >= 0.5 s)")
PY
}

# --- run ---------------------------------------------------------------------
cmd_run() {
  local seconds="${1:-$DEFAULT_SECONDS}"
  local room="${2:-audio-latency}"
  local wav="$LOG/markers.wav"
  [ -x "$BIN" ] || { echo "run: build first ($BIN missing)" >&2; exit 3; }
  [ -f "$wav" ] || { echo "run: generate the markers first ($wav missing)" >&2; exit 3; }
  command -v parec >/dev/null 2>&1 || { echo "run: parec not found" >&2; exit 3; }
  mkdir -p "$LOG" "$OUTDIR"
  rm -f "$LOG/capture.raw" "$LOG/probe.json"

  if ! curl -sf -m 2 "$SERVER/healthz" >/dev/null 2>&1; then
    echo "run: no server at $SERVER — start it first with .\\scripts\\e2e.ps1 -Serve" >&2
    exit 3
  fi

  local created
  created="$(curl -sf -m 5 -X POST "$SERVER/api/rooms" -H 'content-type: application/json' \
    -d "{\"room_id\":\"$room\",\"display_name\":\"audio-latency\"}" 2>/dev/null)"
  case "$created" in *"$room"*) ;; *) echo "run: could not create room $room: $created" >&2; exit 1 ;; esac

  local winwav
  winwav="$(wslpath -w "$wav" 2>/dev/null || echo "$wav")"
  cat >&2 <<EOF

--- publisher (on Windows) -------------------------------------------------
Close every other tab that might grab the microphone, then start Chrome so it
plays the marker WAV as its microphone:

  & "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe" \`
      --user-data-dir="\$env:TEMP\\zr-audio-profile" \`
      --use-fake-ui-for-media-stream \`
      --use-fake-device-for-media-stream \`
      --use-file-for-fake-audio-capture="$winwav" \`
      "$SERVER/"

Register, Start a meeting, join room  $room  and allow the microphone.
The room's marker train is the publisher; nothing else should be in the room.
----------------------------------------------------------------------------
EOF
  echo "waiting for a publisher in $room ..." >&2
  local seated=0
  for _ in $(seq 1 120); do
    if curl -sf -m 3 "$SERVER/api/rooms/$room/roster" 2>/dev/null | grep -q '"'; then
      seated=1; break
    fi
    sleep 1
  done
  [ "$seated" -eq 1 ] && echo "publisher seated; capturing for ${seconds}s" >&2 || \
    echo "no publisher appeared after 120 s — continuing anyway" >&2

  # Capture the sink monitor for the whole window, raw s16le so a hard stop
  # cannot corrupt a WAV header mid-write.
  local sink monitor
  sink="$(pactl get-default-sink 2>/dev/null || pactl info 2>/dev/null | sed -n 's/^Default Sink: //p')"
  monitor="${sink}.monitor"
  timeout "$((seconds + 30))" parec -d "$monitor" --format=s16le --rate=48000 --channels=2 \
    > "$LOG/capture.raw" 2>"$LOG/parec.log" &
  local parec_pid=$!
  sleep 1

  echo "running the native client against $SERVER room $room ..." >&2
  OPENROOM_SERVER="$SERVER" OPENROOM_ROOM="$room" OPENROOM_NAME="Listen" \
    OPENROOM_BUDGET_PROBE="$LOG/probe.json" OPENROOM_BUDGET_SCREEN="meeting" \
    OPENROOM_BUDGET_SECONDS="$seconds" \
    timeout "$((seconds + 60))" "$BIN" >"$LOG/client.log" 2>&1
  local rc=$?

  kill "$parec_pid" 2>/dev/null; wait "$parec_pid" 2>/dev/null

  echo "" >&2
  echo "=== analysis ===" >&2
  local summary="$OUTDIR/audio-latency-$(date +%Y-%m-%dT%H-%M-%S).txt"
  {
    echo "audio-latency run: room=$room window=${seconds}s server=$SERVER"
    echo "client rc=$rc  commit=$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null)"
    echo "markers: $wav"
    analyze "$LOG/capture.raw" 48000 2
    echo ""
    echo "--- the client's own once-a-minute audio lines (mouth_to_ear_ms) ---"
    grep -E "audio path|audio-latency|mouth_to_ear" "$LOG/client.log" | tail -30
  } | tee "$summary"
  echo "" >&2
  echo "analysis written to $summary (commit this); the raw capture ($LOG/capture.raw) stays local" >&2
}

case "${1:-}" in
  build)   cmd_build ;;
  markers) shift; cmd_markers "$@" ;;
  run)     shift; cmd_run "$@" ;;
  analyze) shift; analyze "${1:?usage: analyze <capture.raw> [rate] [ch]}" "${2:-48000}" "${3:-2}" ;;
  *)       usage ;;
esac
