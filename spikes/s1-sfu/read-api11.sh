#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
sed -n '700,745p' "$S/src/lib.rs"
echo '--- media mod exports'
sed -n '1,40p' "$S/src/media/mod.rs"