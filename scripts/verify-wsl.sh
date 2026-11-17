#!/usr/bin/env bash
# Build and test the whole workspace under WSL2 (Linux), because Windows runs
# are blocked on this laptop by Smart App Control (see docs/adr/0001). The tree
# is dependency-free, so this needs only cargo and a linker.
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/zoomrs-target"
cd /mnt/c/Zoom-Rust
echo "cargo: $(cargo --version)"
echo "--- build"
cargo build --workspace 2>&1 | tail -5
echo "--- test"
cargo test --workspace 2>&1 | grep -E '^(test result|running|error|warning: unused)' | tail -40
echo "--- exit: ${PIPESTATUS[0]}"
