#!/usr/bin/env bash
# (Re)start zoomd with the local run config and verify it serves assets.
cd /mnt/c/Zoom-Rust
pkill -f 'zoomrs-target/release/zoomd' 2>/dev/null
bash scripts/wc.sh build --release --bin zoomd 2>&1 | tail -1
nohup /home/usertiendat/zoomrs-target/release/zoomd zoomd.toml > /tmp/zoomd.log 2>&1 &
sleep 2
echo "--- health: $(curl -s -m 3 http://localhost:8080/healthz)"
echo "--- main.js head: $(curl -s -m 3 http://localhost:8080/main.js | head -c 60)"
