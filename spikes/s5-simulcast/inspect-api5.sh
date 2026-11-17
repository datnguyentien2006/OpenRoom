#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== str_id macro full (id.rs 1..140)"
sed -n '1,140p' "$V/src/rtp/id.rs"
echo
echo "== how rid ext value becomes Rid"
grep -rn "Rid" "$V/src/rtp/ext.rs" | head -20