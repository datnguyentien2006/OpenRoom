#!/usr/bin/env bash
# Usage: build.sh [openssl|rust-crypto]
#
# Each provider gets its own target directory ($HOME/s5-target-<provider>), so the
# two builds can be compared without rebuilding: run-test.sh picks one via TARGET.
set -uo pipefail
# wsl.exe starts us with a minimal PATH; tail lives in /usr/bin.
export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:$HOME/.cargo/bin"
PROVIDER=${1:-openssl}
export CARGO_TARGET_DIR="$HOME/s5-target-$PROVIDER"
if [ "$PROVIDER" = openssl ]; then
  # pkg-config is not installed in this image, so openssl-sys needs pointing at
  # the system library by hand.
  export OPENSSL_LIB_DIR=/usr/lib/x86_64-linux-gnu
  export OPENSSL_INCLUDE_DIR=/usr/include
fi
cd /mnt/c/Zoom-Rust/spikes/s5-simulcast
cargo build --release --no-default-features --features "$PROVIDER" 2>&1 | tail -25