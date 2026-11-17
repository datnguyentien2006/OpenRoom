#!/usr/bin/env bash
set -u
unset LD_LIBRARY_PATH LD_PRELOAD
export PATH="$HOME/.cargo/bin:$PATH"
cd "$HOME/w0-preflight" || exit 1
export CARGO_TARGET_DIR="$HOME/w0-target"
cargo test --bins 2>&1 | tail -14