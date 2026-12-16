#!/usr/bin/env bash
# Run an arbitrary cargo command against the workspace inside WSL2, with the
# Linux toolchain and a Linux target dir. Usage: wsl-cargo.sh <cargo args...>
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/openroom-target"
cd "$(cd "$(dirname "$0")/.." && pwd)"
cargo "$@"
