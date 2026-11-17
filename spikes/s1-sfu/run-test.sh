#!/usr/bin/env bash
# Functional/load run: start the SFU, drive synthetic peers, collect SFU-side
# counters and CPU, print a compact summary.
#
#   run-test.sh <receivers> <seconds> <out.json> [extra loadgen args...]
set -u
export PATH="$HOME/.cargo/bin:$PATH"
T="$HOME/s1-target/release"
R=${1:-2}; S=${2:-5}; OUT=${3:-$HOME/s1-runs/load.json}; shift 3 2>/dev/null || true
mkdir -p "$(dirname "$OUT")"

pkill -f "$T/sfu" 2>/dev/null
sleep 0.2
RUST_LOG=info stdbuf -oL -eL "$T/sfu" --advertise 127.0.0.1 --udp-port 9000 --http-port 8080 >"$HOME/s1-runs/sfu.log" 2>&1 &
SFU_PID=$!
sleep 0.8

cpu_ticks() { awk '{print $14+$15}' "/proc/$1/stat"; }
t0=$(cpu_ticks $SFU_PID)

"$T/loadgen" --server 127.0.0.1:8080 --receivers "$R" --seconds "$S" --out "$OUT" "$@" >"$HOME/s1-runs/load.out" 2>&1
rc=$?

t1=$(cpu_ticks $SFU_PID)
echo "--- loadgen exit: $rc"
echo "--- sfu cpu: $(( t1 - t0 )) ticks over ${S}s (100 Hz) => $(awk -v a=$t0 -v b=$t1 -v s=$S 'BEGIN{printf "%.2f cores avg", (b-a)/100/s}')"
echo "--- sfu memory:"
awk '/VmHWM|VmRSS/ {print "    " $0}' "/proc/$SFU_PID/status"
echo "--- sfu warnings/errors:"
grep -E "WARN|ERROR" "$HOME/s1-runs/sfu.log" | grep -v time_tricks | head -10
echo "--- clients connected:"
grep -c "connected" "$HOME/s1-runs/sfu.log"
kill $SFU_PID 2>/dev/null
wait $SFU_PID 2>/dev/null
echo "--- summary ($OUT)"
python3 /mnt/c/Zoom-Rust/spikes/s1-sfu/show.py "$OUT" 2>&1 | head -60