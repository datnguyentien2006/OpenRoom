#!/usr/bin/env bash
# Run a cargo command against the PRODUCT workspace in WSL2 (Linux toolchain,
# Linux target dir). Usage: wsl -- bash .../wc.sh <cargo args...>
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/zoomrs-target"
cd /mnt/c/Zoom-Rust
exec cargo "$@"
