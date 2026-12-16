#!/usr/bin/env bash
# RFC 8251 conformance for the pure-Rust Opus decoder (ADR-0025).
#
# Why this exists next to the record mode: the record mode's "offline reference"
# is this same decoder, so a stage-tap-vs-reference comparison cannot expose a
# *decoder* defect — both sides would be wrong together. These vectors can. They
# are the published ones, they carry the official reference decodes, and the pass
# criterion is the one the Opus sources use themselves: `tests/run_vectors.sh`
# decoding each vector mono and stereo and accepting it if `src/opus_compare.c`
# matches either `testvectorNN.dec` or `testvectorNNm.dec`.
#
# The download is read-only (a temp dir, never the repo) and is checked against
# Xiph's published `SHA256SUMS.txt`. `opus_compare.c` is the standalone test
# utility from the Opus sources — libm only, **not** libopus. Nothing is
# installed. Not part of the gate: it needs the network and ~75 MB.
#
#   bash scripts/opus-conformance.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
WORK="${OPUS_CONFORMANCE_DIR:-/tmp/opus-conformance}"
VEC_URL="https://opus-codec.org/static/testvectors/opus_testvectors-rfc8251.tar.gz"
SUM_URL="https://ftp.mozilla.org/pub/opus/SHA256SUMS.txt"
# The reference decodes are 48 kHz regardless of a vector's own bandwidth, so
# every pass decodes at 48 kHz, exactly as `run_vectors.sh` does.
RATE=48000
VECTORS="01 02 03 04 05 06 07 08 09 10 11 12"

export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/openroom-target}"

mkdir -p "$WORK"
cd "$WORK" || exit 1

# --- 1. the archive, verified against the published checksum ------------------

echo "== archive =="
if [ ! -s opus_testvectors-rfc8251.tar.gz ]; then :; fi
EXPECT=$(curl -sS -I "$VEC_URL" | tr -d '\r' | awk '/^content-length:/ {print $2}')
for _ in 1 2 3 4 5 6; do
  have=$(stat -c%s opus_testvectors-rfc8251.tar.gz 2>/dev/null || echo 0)
  [ "$have" = "$EXPECT" ] && break
  echo "  have $have of $EXPECT bytes, resuming"
  curl -sS -L -C - -o opus_testvectors-rfc8251.tar.gz "$VEC_URL" || true
  sleep 2
done
have=$(stat -c%s opus_testvectors-rfc8251.tar.gz 2>/dev/null || echo 0)
if [ "$have" != "$EXPECT" ]; then
  echo "FAIL: archive is $have bytes, expected $EXPECT"
  exit 1
fi
gzip -t opus_testvectors-rfc8251.tar.gz || { echo "FAIL: gzip integrity"; exit 1; }

curl -sS -L -o SHA256SUMS.txt "$SUM_URL"
want=$(grep ' opus_testvectors-rfc8251.tar.gz$' SHA256SUMS.txt | awk '{print $1}')
got=$(sha256sum opus_testvectors-rfc8251.tar.gz | awk '{print $1}')
echo "  sha256  have $got"
echo "  sha256  want $want   (Xiph SHA256SUMS.txt)"
[ -n "$want" ] && [ "$want" = "$got" ] || { echo "FAIL: checksum mismatch"; exit 1; }
echo "  checksum OK"

rm -rf "$WORK/vectors" && mkdir -p "$WORK/vectors"
tar -xzf opus_testvectors-rfc8251.tar.gz -C "$WORK/vectors" || exit 1
VECDIR="$(find "$WORK/vectors" -maxdepth 2 -name 'testvector01.bit' -printf '%h\n' | head -1)"
echo "  vectors in $VECDIR"

# --- 2. the comparison tool, from the Opus sources ---------------------------

echo "== opus_compare =="
for url in \
  https://raw.githubusercontent.com/xiph/opus/master/src/opus_compare.c \
  https://raw.githubusercontent.com/xiph/opus/v1.3.1/src/opus_compare.c ; do
  if curl -sS -L -f -o opus_compare.c "$url"; then
    echo "  source: $url"
    break
  fi
done
if [ ! -s opus_compare.c ] || head -1 opus_compare.c | grep -q '404'; then
  echo "FAIL: could not fetch opus_compare.c"
  exit 1
fi
sha256sum opus_compare.c | sed 's/^/  /'
gcc -O2 -o opus_compare opus_compare.c -lm || { echo "FAIL: compile"; exit 1; }
echo "  compiled: $WORK/opus_compare"

# --- 3. decode the vectors with our decoder ----------------------------------

echo "== decode (pure-Rust decoder) =="
(cd "$ROOT" && cargo run --release -q -p openroom-client-media --example opus_vectors -- \
  "$VECDIR" "$WORK/out") || { echo "FAIL: decode"; exit 1; }

# --- 4. compare, exactly as run_vectors.sh does ------------------------------

echo
echo "== verdict (opus_compare; pass if either reference matches) =="
printf '%-14s %-6s %-8s %-6s %-8s\n' vector mono "Q(mono)" stereo "Q(stereo)"
failed=0
for v in $VECTORS; do
  mono_v="n/a"; st_v="n/a"; mq="-"; sq="-"
  for pass in mono stereo; do
    sw="$WORK/out/testvector$v.$pass.sw"
    [ -f "$sw" ] || continue
    flag=""
    [ "$pass" = stereo ] && flag="-s"
    verdict="FAIL"; best_q="-"
    for ref in "testvector$v.dec" "testvector${v}m.dec"; do
      out=$(./opus_compare $flag -r "$RATE" "$VECDIR/$ref" "$sw" 2>&1)
      rc=$?
      # `Opus quality metric: 98.4 % (...)`: the tool fails a vector whose Q
      # goes negative, so a 0 exit and a printed Q are the same statement.
      q=$(printf '%s\n' "$out" | awk '/quality metric/ {print $4; exit}')
      if [ "$rc" = 0 ]; then verdict="PASS"; best_q="${q:--}"; break; fi
    done
    if [ "$pass" = mono ]; then mono_v="$verdict"; mq="$best_q"; else st_v="$verdict"; sq="$best_q"; fi
    [ "$verdict" = FAIL ] && failed=$((failed + 1))
  done
  printf '%-14s %-6s %-8s %-6s %-8s\n' "testvector$v" "$mono_v" "$mq" "$st_v" "$sq"
done

echo
if [ "$failed" = 0 ]; then
  echo "opus-conformance: PASS (12 vectors, mono and stereo)"
else
  echo "opus-conformance: FAIL ($failed of 24 passes did not match a reference)"
fi
exit "$failed"
