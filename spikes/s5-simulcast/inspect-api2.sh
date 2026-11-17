#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
P=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-proto-0.1.2 | head -1)
echo "== Rid impls anywhere"
grep -rn "for Rid" "$V/src" "$P/src" | head -20
echo
echo "== writer.rs write impl body (seq handling)"
sed -n '135,215p' "$V/src/media/writer.rs"
echo
echo "== does Writer take rid into account when writing?"
grep -n "rid" "$V/src/media/writer.rs" | head -20