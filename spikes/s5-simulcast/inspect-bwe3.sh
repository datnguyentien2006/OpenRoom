#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== enable_bwe"
grep -rn "fn enable_bwe" -A 20 "$S/src/lib.rs" | head -40
echo "=== padding_enabled"
sed -n '300,340p' "$S/src/streams/send.rs"
echo "=== pacer usage / padding_rate"
grep -rn "padding_rate\|set_padding_rate\|fn poll_padding\|padding" "$S/src/session.rs" | head -20