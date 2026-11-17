#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== do_handle_timeout"
sed -n '/fn do_handle_timeout/,/^    }$/p' "$S/src/lib.rs" | head -80