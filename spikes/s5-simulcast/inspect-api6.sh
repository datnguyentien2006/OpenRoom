#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== RtcConfig public setters"
grep -n "pub fn set_\|pub fn enable_" "$V/src/config.rs" | head -40
echo
echo "== reordering / buffer sizing"
grep -rn "reordering_size\|buffer_size\|set_reordering" "$V/src/config.rs" | head -20
echo
echo "== Stats fields (for server /stats)"
grep -n "pub struct Stats" -A 40 "$V/src/stats.rs" | head -60