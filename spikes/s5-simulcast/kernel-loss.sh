#!/usr/bin/env bash
# Sample kernel UDP counters around a run, to tell SFU-side loss from
# kernel-side receive-buffer overflow.
set -u
export PATH="$HOME/.cargo/bin:$PATH"
T="$HOME/s5-target/release"
OUT=${1:-$HOME/s5-runs/kern.json}
SFU_ARGS=${SFU_ARGS:-}
LG_ARGS=${LG_ARGS:---pubs 100 --subs 100 --streams 25 --seconds 30}

snap() { awk '/^Udp:/{getline vals; print "InDatagrams InErrors NoPorts InCsumErrors => " vals; exit}' /proc/net/snmp; }

pkill -f "$T/sfu" 2>/dev/null
pkill -f "$T/loadgen" 2>/dev/null
sleep 0.3
RUST_LOG=info "$T/sfu" --http 127.0.0.1:8080 --port 9000 $SFU_ARGS >"$HOME/s5-runs/sfu-k.log" 2>&1 &
SFU_PID=$!
for i in $(seq 1 100); do curl -sf http://127.0.0.1:8080/healthz >/dev/null 2>&1 && break; sleep 0.1; done

echo "UDP before: $(snap)"
"$T/loadgen" --server 127.0.0.1:8080 --out "$OUT" $LG_ARGS >"$HOME/s5-runs/lg-k.log" 2>&1
echo "UDP after:  $(snap)"
echo "rcvbuf readback: $(grep -o 'rcvbuf=[0-9]*' "$HOME/s5-runs/sfu-k.log" | head -1)"
kill $SFU_PID 2>/dev/null
python3 /mnt/c/Zoom-Rust/spikes/s5-simulcast/dig2.py "$OUT" 2>/dev/null | head -12