#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== pt_for_padding"
grep -rn "pt_for_padding" "$S/src" | head
echo
echo "=== rtx() / set_rtx / negotiate rtx"
grep -rn "fn set_rtx\|fn rtx\b\|set_rtx(" "$S/src" | head -12