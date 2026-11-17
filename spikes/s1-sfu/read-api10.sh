#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo '=== h264 packetizer entry'
grep -n "pub fn write_rtp\|fn packetize\|CREATE_START\|start_code\|0x00, 0x00, 0x00, 0x01" "$S/src/packet/h264.rs" | head -30
echo '=== context around packetize'
awk '/fn packetize/,/^}/' "$S/src/packet/h264.rs" | head -60
echo '=== tests/bidirectional.rs how frames are made'
grep -n "h264\|H264\|H264Packet\|write(" "$S/tests/bidirectional.rs" | head -40