#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo '=== codec_config default impl'
grep -n "Default" -A 30 "$S/src/format/codec_config.rs" | sed -n '1,80p'
echo '=== new_mid'
grep -rn "fn new_mid" -A 8 "$S/src/" | head -20
echo '=== tools in wsl'
command -v cmake || echo 'cmake: missing'; command -v gcc; command -v pkg-config || echo 'pkg-config: missing'; ls /usr/include/openssl/ssl.h 2>/dev/null || echo 'libssl-dev: missing'