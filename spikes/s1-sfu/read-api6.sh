#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
grep -n 'pub fn \|pub struct \|pub enum ' "$S/src/change/sdp.rs" | head -40
echo '--- add_media body'
awk '/pub fn add_media/,/^    }$/' "$S/src/change/sdp.rs"
echo '--- Mid::from / next mid logic'
grep -rn "fn next_mid\|Mid::from\|mids.iter" "$S/src/change/sdp.rs" | head