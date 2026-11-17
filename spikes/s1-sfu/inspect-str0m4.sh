#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== bwe.rs (full)"
cat "$V/src/bwe.rs"
echo
echo "== Event variants that mention bitrate/estimate"
grep -n "Bitrate\|Estimate" "$V/src/lib.rs" | head -30
echo
echo "== enable_bwe"
grep -rn "enable_bwe" "$V/src/config.rs" | head
grep -rn "pub fn enable_bwe" -A 10 "$V/src/config.rs" | head -20