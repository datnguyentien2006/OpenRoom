#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
sed -n '380,470p' "$S/src/media/mod.rs"
echo "=== lib.rs 1380-1450"
sed -n '1380,1460p' "$S/src/lib.rs"