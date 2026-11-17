#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
P=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-proto-0.1.2 | head -1)

echo "== MediaData fields"
sed -n '200,275p' "$V/src/media/event.rs"

echo
echo "== Event::EgressBitrateEstimate / KeyframeRequest"
grep -rn "EgressBitrateEstimate\|KeyframeRequest(" "$V/src/lib.rs" | head

echo
echo "== KeyframeRequest struct"
grep -rn "pub struct KeyframeRequest" -A 14 "$V/src/rtp" "$V/src/media" | head -30

echo
echo "== Writer::rid + write + match_params signatures"
grep -rn "pub fn rid\|pub fn write(\|pub fn match_params\|pub fn request_keyframe" -A 6 "$V/src/media/writer.rs" | head -60

echo
echo "== Writer seqno/rtp rewriting"
grep -n "seq_no\|SeqNo\|rewrite" "$V/src/media/writer.rs" | head -20

echo
echo "== SimulcastLayer / RestrictionId"
grep -rn "pub struct SimulcastLayer" -A 12 "$V/src/sdp/data.rs"
grep -rn "pub fn new_active" -A 12 "$P/src" "$V/src" | head -30

echo
echo "== enable_bwe"
grep -rn "pub fn enable_bwe" -A 12 "$V/src/config.rs"

echo
echo "== Rid From impls"
grep -rn "impl From<&str> for Rid\|impl.*From.*Rid" "$P/src/rtp/id.rs" "$V/src/rtp/id.rs" | head
grep -rn "impl From<&str> for Rid" -A 6 "$P/src/rtp/id.rs" | head -20