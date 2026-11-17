#!/usr/bin/env bash
# Dump the parts of str0m's API that S5 depends on (simulcast, layer selection,
# feedback). Read-only inspection of the vendored registry source.
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== version dir: $V"
echo
echo "== add_media signature"
grep -n "pub fn add_media" -A 14 "$V/src/change/sdp.rs"
echo
echo "== MediaAdded"
grep -n "pub struct MediaAdded" -A 14 "$V/src/media/mod.rs"
echo
echo "== MediaData"
grep -n "pub struct MediaData" -A 22 "$V/src/media/mod.rs"
echo
echo "== Simulcast / Rid types"
grep -rn "pub struct Simulcast\|pub struct Rid\|pub enum Rid" -A 10 "$V/src" | head -60
echo
echo "== writer: layer/rid selection"
grep -rn "pub fn " "$V/src/rtp/writer.rs" | head -40
echo
echo "== receiver reports / twcc events"
grep -rn "pub enum Event" -A 60 "$V/src/lib.rs" | head -80