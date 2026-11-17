#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== Simulcast mentions in media/mod.rs"
grep -n "Simulcast\|RestrictionId" "$V/src/media/mod.rs" | head -20
echo
echo "== sed 1..60 of media/mod.rs (use lines)"
sed -n '1,40p' "$V/src/media/mod.rs"
echo
echo "== sdp/mod.rs pub use"
grep -n "pub use" "$V/src/sdp/mod.rs" | head -30