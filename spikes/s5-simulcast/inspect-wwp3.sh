#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== callsites of do_payload"
grep -rn "do_payload" "$S/src"
echo
echo "=== SendQueue / to_payload declared"
grep -rn "to_payload" "$S/src" | head -20