#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== media/event.rs (MediaData)"
sed -n '1,80p' "$S/src/media/event.rs"
echo
echo "=== net mod (Receive/Transmit)"
sed -n '776,812p' "$S/src/lib.rs"
echo
echo "=== streams/receive.rs pub fn"
grep -n "pub fn " "$S/src/streams/receive.rs" | head -40
echo
echo "=== streams/send.rs pub fn"
grep -n "pub fn " "$S/src/streams/send.rs" | head -40
echo
echo "=== Media struct pub fn"
grep -rn "pub fn " "$S/src/media/mod.rs" | head -40