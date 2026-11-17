#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo '--- new_mid'
grep -n "pub fn new_mid" -A 12 "$S/src/lib.rs"
echo '--- medias accessor'
grep -rn "pub fn medias\|pub struct Medias\|impl.*Medias" "$S/src/lib.rs" "$S/src/media/mod.rs" | head
echo '--- session.medias type'
grep -n "medias:" "$S/src/session.rs" | head