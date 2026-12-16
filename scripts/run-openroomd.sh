#!/usr/bin/env bash
# (Re)start openroomd with the local run config and verify it serves assets.
cd "$(cd "$(dirname "$0")/.." && pwd)"
pkill -f 'openroom-target/release/openroomd' 2>/dev/null
bash scripts/wc.sh build --release --bin openroomd 2>&1 | tail -1
nohup /home/usertiendat/openroom-target/release/openroomd openroomd.toml > /tmp/openroomd.log 2>&1 &
sleep 2
echo "--- health: $(curl -s -m 3 http://localhost:8080/healthz)"
echo "--- main.js head: $(curl -s -m 3 http://localhost:8080/main.js | head -c 60)"
