#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
grep -rn "struct Bitrate" "$V/src" | head
grep -rn "pub fn kbps\|pub fn mbps\|pub fn bps\|pub fn from_bps" "$V/src" | head -12
echo "== bitrate unit type"
F=$(grep -rln "struct Bitrate" "$V/src" | head -1); echo "file: $F"; grep -n "impl Bitrate" -A 40 "$F" | head -50