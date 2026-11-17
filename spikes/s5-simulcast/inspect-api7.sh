#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== send_buffer config docs + default"
sed -n '455,520p' "$V/src/config.rs"
echo
echo "== Default impl values"
sed -n '540,600p' "$V/src/config.rs"
echo
echo "== where send buffer is used"
grep -rn "send_buffer_video\|send_buffer_audio" "$V/src" | head -20