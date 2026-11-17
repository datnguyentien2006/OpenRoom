#!/usr/bin/env bash
set -uo pipefail
for base in "$HOME"/.cargo/registry/src/*/str0m-proto-0.1.2 "$HOME"/.cargo/registry/src/*/str0m-0.15.0; do
  echo "== $base"
  grep -rn "struct Bitrate" "$base/src" | head
done
P=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-proto-0.1.2 | head -1)
F=$(grep -rl "struct Bitrate" "$P/src" | head -1); echo "file: $F"
grep -n "impl Bitrate" -A 45 "$F" | head -60