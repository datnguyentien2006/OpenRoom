#!/usr/bin/env bash
# Build the S1 SFU spike. Source stays on the Windows side; the target dir lives
# on the Linux filesystem for speed (per the agreed environment decision).
set -u
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/s1-target"
cd /mnt/c/Zoom-Rust/spikes/s1-sfu || exit 1
echo "--- cargo build (release)"
cargo build --release 2>&1 | tail -40
echo "--- exit: $?"
ls -la "$CARGO_TARGET_DIR/release/sfu" "$CARGO_TARGET_DIR/release/loadgen" 2>/dev/null