#!/usr/bin/env bash
cd /mnt/c/Zoom-Rust
bash scripts/wc.sh test --workspace 2>&1 | grep -oP '\d+(?= passed)' | awk '{s+=$1} END {print s " tests passed"}'
