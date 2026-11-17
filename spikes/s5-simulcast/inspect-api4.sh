#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
P=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-proto-0.1.2 | head -1)
echo "== Rids type"
grep -rn "pub enum Rids" -A 40 "$V/src" | head -50
echo
echo "== Rids impl"
grep -rn "impl Rids" -A 40 "$V/src" | head -60
echo
echo "== H264CodecExtra"
grep -rn "pub struct H264CodecExtra" -A 12 "$V/src" | head -20
echo
echo "== Rid from str? try_from / Deref"
grep -rn "Rid" "$P/src/rtp/id.rs" | head -20