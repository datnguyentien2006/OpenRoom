#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== public modules"
grep -n "^pub mod \|^pub mod\|pub mod " "$V/src/lib.rs" | head -30
echo
echo "== lines 660..800"
sed -n '660,800p' "$V/src/lib.rs"