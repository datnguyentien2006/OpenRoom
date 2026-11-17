#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== all Simulcast struct/enum definitions with files"
grep -rn "pub struct Simulcast\|pub enum Simulcast" "$V/src"
echo
echo "== media::Simulcast? check event.rs and any re-export"
grep -rn "Simulcast" "$V/src/media/event.rs" | head
grep -rn "pub use.*Simulcast" "$V/src"
echo
echo "== add_media exact signature"
grep -n "pub fn add_media" -A 10 "$V/src/change/sdp.rs"
echo
echo "== AddMedia struct"
grep -rn "pub struct AddMedia" -A 25 "$V/src/change" | head -40