#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== handle_input Timeout"
grep -n "Input::Timeout" "$S/src/lib.rs"
echo
sed -n '/fn handle_input/,/^    }/p' "$S/src/lib.rs" | head -70