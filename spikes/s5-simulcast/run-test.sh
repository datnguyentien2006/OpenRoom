#!/usr/bin/env bash
# S5 run harness: start SFU, drive synthetic peers, keep the raw JSON.
#
#   run-test.sh <out.json> [sfu args via SFU_ARGS] -- [loadgen args]
#
# Everything is parameterised through environment variables so a run can be
# reproduced from the report:
#   SFU_ARGS="--top-h 6 --rank-period 5 --cap-kbps 4000"
#   LG_ARGS="--pubs 100 --subs 100 --streams 25 --seconds 60"
set -u
export PATH="$HOME/.cargo/bin:$PATH"
# Target dir is overridable so two builds (rust-crypto vs openssl) can be
# compared without rebuilding: TARGET=$HOME/s5-target-openssl run-test.sh ...
T="${TARGET:-$HOME/s5-target}/release"
OUT=${1:-$HOME/s5-runs/run.json}
shift 1 2>/dev/null || true
mkdir -p "$(dirname "$OUT")" "$HOME/s5-runs"
SFU_ARGS=${SFU_ARGS:-}
LG_ARGS=${LG_ARGS:---pubs 3 --subs 3 --streams 2 --seconds 10}

pkill -f "$T/sfu" 2>/dev/null
pkill -f "$T/loadgen" 2>/dev/null
sleep 0.3

RUST_LOG=${RUST_LOG:-info} stdbuf -oL -eL "$T/sfu" --http 127.0.0.1:8080 --port 9000 $SFU_ARGS \
  >"$HOME/s5-runs/sfu.log" 2>&1 &
SFU_PID=$!
disown $SFU_PID 2>/dev/null

for i in $(seq 1 100); do
  if curl -sf http://127.0.0.1:8080/healthz >/dev/null 2>&1; then break; fi
  sleep 0.1
done

stdbuf -oL -eL "$T/loadgen" --server 127.0.0.1:8080 --out "$OUT" $LG_ARGS \
  >"$HOME/s5-runs/loadgen.log" 2>&1
rc=$?

echo "--- loadgen exit: $rc"
if [ $rc -ne 0 ]; then
  tail -20 "$HOME/s5-runs/loadgen.log"
fi
echo "--- sfu warnings/errors:"
grep -E "WARN|ERROR" "$HOME/s5-runs/sfu.log" | grep -v time_tricks | head -8
echo "--- sfu peak memory:"
awk '/VmHWM|VmRSS/ {print "    " $0}' "/proc/$SFU_PID/status" 2>/dev/null
kill $SFU_PID 2>/dev/null
wait $SFU_PID 2>/dev/null
echo "--- report: $OUT"
python3 /mnt/c/Zoom-Rust/spikes/s5-simulcast/show.py "$OUT" 2>&1 | head -80