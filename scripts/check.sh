#!/usr/bin/env bash
# Check-build with a compact error filter, run from wc.sh.
cd /mnt/c/Zoom-Rust
bash scripts/wc.sh build --workspace 2>&1 | grep -E 'error|expected|no method|unresolved' | head -20
echo "---rc=${PIPESTATUS[0]}"
