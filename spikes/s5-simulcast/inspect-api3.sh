#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
P=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-proto-0.1.2 | head -1)
echo "== CodecExtra"
grep -rn "pub enum CodecExtra" -A 40 "$V/src" | head -50
echo
echo "== rids_rx / rids_tx"
grep -rn "fn rids_rx\|fn rids_tx" -A 8 "$V/src" | head -40
echo
echo "== StreamTx seq assignment"
grep -rn "struct StreamTx" -A 20 "$V/src/rtp" | head -30