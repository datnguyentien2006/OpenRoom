#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
grep -rn "rtx" "$S/src/change/sdp.rs" | head -40
echo "=== first_pt_with_rtx"
grep -rn "fn first_pt_with_rtx" -A 15 "$S/src"