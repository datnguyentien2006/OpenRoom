#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== str_id macro"
grep -rn "macro_rules! str_id" -A 60 "$V/src/rtp/id.rs" | head -70
echo
echo "== Bitrate type"
grep -rn "pub struct Bitrate\|impl Bitrate" -A 30 "$V/src/rtp" | head -50