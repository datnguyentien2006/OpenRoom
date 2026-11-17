#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
sed -n '370,440p' "$S/src/streams/send.rs"
echo "=== 995,1020"
sed -n '995,1020p' "$S/src/streams/send.rs"