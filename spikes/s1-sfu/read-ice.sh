#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo '=== "Remove failed pair" context'
grep -n "Remove failed pair" -B 30 "$S/src/ice/agent.rs"
echo
echo '=== ice_lite mentions in agent'
grep -n "ice_lite\|is_lite\|Lite" "$S/src/ice/agent.rs" | head -40