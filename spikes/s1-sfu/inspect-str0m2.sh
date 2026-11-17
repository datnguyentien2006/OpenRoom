#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== src tree (top level)"
ls "$V/src"
echo
echo "== MediaData"
grep -rn "pub struct MediaData" -A 32 "$V/src" | head -40
echo
echo "== MediaAdded"
grep -rn "pub struct MediaAdded" -A 18 "$V/src" | head -26
echo
echo "== impl Writer — public methods"
W=$(grep -rln "pub struct Writer" "$V/src" | head -1); echo "file: $W"
grep -n "    pub fn " "$W" | head -40
echo
echo "== bitrate / pacing knobs"
grep -rn "pub fn set_bitrate\|pub fn target_bitrate\|pub fn limit_bitrate\|packet_size" "$V/src" | head -20
echo
echo "== how MediaData carries rid (reader side)"
grep -rn "rid" "$V/src/media/mod.rs" | head -30