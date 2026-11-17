#!/usr/bin/env bash
# Debug one connection: SFU with debug logs, one publisher + one receiver, short.
set -u
export PATH="$HOME/.cargo/bin:$PATH"
D="$HOME/s1-runs"; mkdir -p "$D"
T="$HOME/s1-target/release"
pkill -f "$T/sfu" 2>/dev/null; sleep 0.2

RUST_LOG=${RUST_LOG:-s1_sfu=debug,str0m=debug} stdbuf -oL -eL \
  "$T/sfu" --advertise 127.0.0.1 --udp-port 9000 --http-port 8080 >"$D/sfu-debug.log" 2>&1 &
SFU_PID=$!
sleep 0.8
"$T/loadgen" --server 127.0.0.1:8080 --receivers 1 --seconds 3 --out "$D/load-debug.json" >"$D/loadgen-debug.log" 2>&1
sleep 0.3
kill $SFU_PID 2>/dev/null; wait $SFU_PID 2>/dev/null
echo "--- log lines: $(wc -l < "$D/sfu-debug.log")"
grep -v time_tricks "$D/sfu-debug.log" | head -"${LINES_SHOWN:-60}"