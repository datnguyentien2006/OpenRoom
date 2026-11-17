#!/usr/bin/env bash
# Per-socket UDP drop counters for the SFU's media port, before and after a run.
#
# /proc/net/udp has the authoritative per-socket counters: tx_queue, rx_queue and
# (kernel 5.17+) `drops`. That distinguishes "the kernel threw data away at the
# SFU socket" from "the load generator never put it on the wire", which the
# per-process counters cannot.
set -u
export PATH="$HOME/.cargo/bin:$PATH"
T="${TARGET:-$HOME/s5-target}/release"
OUT=${1:-$HOME/s5-runs/kern2.json}
LG_ARGS=${LG_ARGS:---pubs 100 --subs 100 --streams 25 --seconds 15}
SFU_ARGS=${SFU_ARGS:-}
PORT_HEX=2328   # 9000

rows() { grep -i ":$(printf '%04X' $((16#$PORT_HEX))) " /proc/net/udp; }
# sl local rem st tx:rx tr:tm retrnsmt uid timeout inode ref pointer drops
snap() { rows | awk '{print "txq="$5" uid="$8" drops="$13}'; }

pkill -f "$T/sfu" 2>/dev/null
pkill -f "$T/loadgen" 2>/dev/null
sleep 0.3
RUST_LOG=warn "$T/sfu" --http 127.0.0.1:8080 --port 9000 $SFU_ARGS >"$HOME/s5-runs/sfu-k2.log" 2>&1 &
SFU_PID=$!
for i in $(seq 1 100); do curl -sf http://127.0.0.1:8080/healthz >/dev/null 2>&1 && break; sleep 0.1; done

echo "socket before: $(snap)"
"$T/loadgen" --server 127.0.0.1:8080 --out "$OUT" $LG_ARGS >"$HOME/s5-runs/lg-k2.log" 2>&1
echo "socket after:  $(snap)"
grep -m1 'media socket bound' "$HOME/s5-runs/sfu-k2.log" || true
kill $SFU_PID 2>/dev/null
python3 /mnt/c/Zoom-Rust/spikes/s5-simulcast/show.py "$OUT" 2>/dev/null | head -12
python3 /mnt/c/Zoom-Rust/spikes/s5-simulcast/dig7.py "$OUT"