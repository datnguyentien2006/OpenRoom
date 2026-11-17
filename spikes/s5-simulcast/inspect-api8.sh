#!/usr/bin/env bash
set -uo pipefail
V=$(ls -d "$HOME"/.cargo/registry/src/*/str0m-0.15.0 | head -1)
echo "== public re-exports in lib.rs"
grep -n "pub use" "$V/src/lib.rs" | head -40
echo
echo "== Simulcast / SimulcastLayer / RestrictionId paths"
grep -rn "pub use.*Simulcast\|pub use.*RestrictionId\|pub use.*CodecExtra" "$V/src" | head -20
echo
echo "== media re-exports"
grep -n "pub use" "$V/src/media/mod.rs" | head -30