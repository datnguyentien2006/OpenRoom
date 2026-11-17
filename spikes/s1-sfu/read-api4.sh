#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== MediaData struct"
grep -n "pub struct MediaData" -A 20 "$S/src/media/event.rs"
echo
echo "=== any pub fn read*"
grep -rn "pub fn read" "$S/src/streams/" "$S/src/media/" | head
echo
echo "=== write_rtp signature"
sed -n '250,300p' "$S/src/streams/send.rs"
echo
echo "=== WriteRtp / rtp::RtpWrite"
grep -rn "struct WriteRtp\|pub struct RtpWrite\|WriteRtp" "$S/src/streams/send.rs" "$S/src/rtp/mod.rs" | head