#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo '=== Cargo.toml features'
awk '/^\[features\]/,/^\[dependencies\]/' "$S/Cargo.toml"
echo '=== init_crypto_default'
sed -n '1960,2000p' "$S/src/lib.rs"
echo '=== from_feature_flags'
grep -rn "pub fn from_feature_flags" -A 30 "$S/src/crypto/mod.rs" | head -50
echo '=== default codec config'
grep -n "impl Default for CodecConfig" -A 40 "$S/src/format/codec_config.rs" | head -50