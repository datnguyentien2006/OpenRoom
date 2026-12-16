#!/usr/bin/env bash
# The reproducible input for the click round (spec 2.1): turn a clean speech
# recording into a 10 s-burst / 10 s-silence WAV that Chrome's fake microphone
# replays, so the live path (Chrome -> SFU -> native client -> real sink -> parec)
# runs without the operator speaking and gives repeatable crackle counts.
#
# Chrome loops the file (`--use-file-for-fake-audio-capture`), so a file that is
# one 10 s burst followed by 10 s of silence becomes the burst/silence pattern
# the drill asks for, forever. The point is that the *content* is fixed across
# runs: the same bytes in, the same crackle count out, so a metric difference is
# the build's and not the speaker's.
#
#   # 1. make the input (defaults to the clean Test-1 capture, 30 s in)
#   bash scripts/audio-repro-input.sh
#   # or from any clean speech WAV:
#   bash scripts/audio-repro-input.sh /path/to/clean.wav
#
#   # 2. point the browser at it (Windows, one shell) and run the audio gate:
#   $env:OPENROOM_AUDIO_FILE = "<checkout>\openroom-ear\repro-speech.wav"
#   .\scripts\e2e.ps1 -Audio
#
#   # 3. for the live native-client run, keep OPENROOM_AUDIO_FILE set and drive the
#   #    publisher + recorder as in docs/audio-listening-checklist.md 3a:
#   OPENROOM_ROOM=<room-id> bash scripts/audio-capture-listen.sh 5
#
# The output stays in openroom-ear/ (gitignored; `sensitive-scan.ps1` rejects *.wav)
# and is never committed. `--selftest` just checks the default source exists.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEFAULT_SRC="$ROOT/openroom-ear/ear-2026-11-22T05-50-19.wav"
SRC="${1:-$DEFAULT_SRC}"
OUT="${OUT:-$ROOT/openroom-ear/repro-speech.wav}"
BURST_S="${BURST_S:-10}"
GAP_S="${GAP_S:-10}"
SKIP_S="${SKIP_S:-30}"

if [ "${1:-}" = "--selftest" ]; then
  [ -f "$DEFAULT_SRC" ] || { echo "repro-input: default source missing: $DEFAULT_SRC" >&2; exit 2; }
  echo "repro-input: selftest ok ($DEFAULT_SRC present)"
  exit 0
fi

if [ ! -f "$SRC" ]; then
  echo "repro-input: source WAV not found: $SRC" >&2
  echo "  pass one:  bash scripts/audio-repro-input.sh /path/to/clean.wav" >&2
  exit 2
fi
command -v python3 >/dev/null 2>&1 || { echo "repro-input: python3 not found" >&2; exit 2; }

python3 - "$SRC" "$OUT" "$BURST_S" "$GAP_S" "$SKIP_S" <<'PY'
import sys, wave, array

src, out, burst_s, gap_s, skip_s = (
    sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5]))
with wave.open(src, "rb") as w:
    if w.getsampwidth() != 2:
        sys.exit(f"repro-input: {src}: only 16-bit PCM is read")
    rate, ch = w.getframerate(), w.getnchannels()
    total = w.getnframes()
    start = min(skip_s * rate, max(total - 1, 0))
    w.setpos(start)
    burst = w.readframes(min(burst_s * rate, total - start))

# Trim to whole frames, and append exactly gap_s of digital silence.
frame = ch * 2
burst = burst[: len(burst) - (len(burst) % frame)]
silence = b"\x00" * ((gap_s * rate) * frame)
with wave.open(out, "wb") as w:
    w.setnchannels(ch)
    w.setsampwidth(2)
    w.setframerate(rate)
    w.writeframes(burst)
    w.writeframes(silence)

labels = {1: "mono", 2: "stereo"}
secs = (len(burst) + len(silence)) / frame / rate
print(f"repro-input: {out}")
print(f"  {burst_s} s burst + {gap_s} s silence, {labels.get(ch, str(ch) + 'ch')} "
      f"{rate} Hz, {secs:.0f} s looped")
print(f"  from {src} at {skip_s} s")
PY

echo ""
echo "repro-input: next"
echo "  Windows:  \$env:OPENROOM_AUDIO_FILE = \"$(wslpath -w "$OUT" 2>/dev/null || echo "$OUT")\""
echo "  then run: .\\scripts\\e2e.ps1 -Audio   (or the live path in audio-listening-checklist.md 3a)"