#!/usr/bin/env bash
# Build the wasm side of the S2 UI spike and run wasm-bindgen's glue generation.
# Output: pkg/s2_ui.js + pkg/s2_ui_bg.wasm (served by serve.py).
set -euo pipefail
export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:$HOME/.cargo/bin"
cd /mnt/c/Zoom-Rust/spikes/s2-ui
export CARGO_TARGET_DIR="$HOME/s2-target"
cargo build --release --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir pkg \
  "$HOME/s2-target/wasm32-unknown-unknown/release/s2_ui.wasm"
ls -la pkg/
