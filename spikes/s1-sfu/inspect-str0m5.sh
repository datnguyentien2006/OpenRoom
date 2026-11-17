#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== Simulcast: constructors / helpers"
sed -n '1060,1160p' "$V/src/sdp/data.rs"
echo
echo "== RestrictionId"
grep -rn "pub struct RestrictionId\|impl RestrictionId" -A 12 "$V/src/sdp" | head -40
echo
echo "== Rid constructors"
sed -n '100,140p' "$V/src/rtp/id.rs"
echo
echo "== Bitrate constructors"
grep -rn "pub fn kbps\|pub fn mbps\|pub fn bps" "$V/src/rtp" "$V/src/util" | head -12
echo
echo "== any Simulcast helper in media mod"
grep -rn "Simulcast" "$V/src/media/mod.rs" | head -20