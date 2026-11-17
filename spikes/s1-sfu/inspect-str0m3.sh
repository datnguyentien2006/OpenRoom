#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== bwe.rs public surface"
grep -n "pub fn \|pub struct \|pub enum " "$V/src/bwe.rs" | head -40
echo
echo "== how bwe is exposed on Rtc / session"
grep -rn "bwe" "$V/src/lib.rs" | head -20
echo
echo "== writer.write body"
sed -n '120,190p' "$V/src/media/writer.rs"
echo
echo "== sample_impl / bitrate on Media or Stream"
grep -rn "pub fn bitrate\|pub fn set_bitrate\|max_bitrate\|min_bitrate" "$V/src/streams" "$V/src/media" | head -20