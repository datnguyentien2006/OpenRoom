#!/usr/bin/env bash
# Ad-hoc probe: run a tiny topology and dump every counter, so loss can be
# attributed to the sender, the SFU's receive path, forwarding, or the receiver.
set -u
export PATH="$HOME/.cargo/bin:$PATH"
T="$HOME/s5-target/release"
mkdir -p "$HOME/s5-runs"
pkill -f "$T/sfu" 2>/dev/null
pkill -f "$T/loadgen" 2>/dev/null
sleep 0.3
"$T/sfu" --http 127.0.0.1:8080 --port 9000 $SFU_ARGS >"$HOME/s5-runs/sfu-probe.log" 2>&1 &
SFU_PID=$!
for i in $(seq 1 100); do curl -sf http://127.0.0.1:8080/healthz >/dev/null 2>&1 && break; sleep 0.1; done
"$T/loadgen" --server 127.0.0.1:8080 --out "$HOME/s5-runs/probe.json" $LG_ARGS >"$HOME/s5-runs/lg-probe.log" 2>&1
python3 - <<'EOF'
import json
r = json.load(open('/home/usertiendat/s5-runs/probe.json'))
b, a = r['sfu_before'] or {}, r['sfu_after'] or {}
w = r['timing']['window_s']
print(f"window {w:.2f}s")
keys = [k for k in (a or {}) if not isinstance(a[k], (list, dict))]
for k in sorted(keys):
    bv, av = b.get(k, 0), a.get(k, 0)
    if isinstance(av, (int, float)) and bv != av:
        print(f"  {k:24s} {bv} -> {av}   (d={av-bv})")
print("per_pub:", a.get('per_pub'))
print("recv:", r['receivers'])
print("layers:", r['layers'])
print("pubs:", r['publishers'])
print("subs:", [(s['label'], s['high'], s['low'], s['frames'], s['gaps']) for s in r['per_subscriber']])
print("clients_after:", a.get('per_sub'), a.get('per_pub'))
EOF
kill $SFU_PID 2>/dev/null
grep -E "WARN|ERROR" "$HOME/s5-runs/sfu-probe.log" | grep -v time_tricks | head -5
