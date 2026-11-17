#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== tree src (depth 2)"
find "$S/src" -maxdepth 2 -name '*.rs' | sed "s|$S/||" | sort
echo
echo "=== lib.rs public exports"
grep -n "^pub " "$S/src/lib.rs" | head -60
echo
echo "=== Rtc builder / setters"
grep -rn "pub fn " "$S/src/rtc.rs" 2>/dev/null | head -50 || true
grep -rn "pub fn " "$S/src/lib.rs" | head -60