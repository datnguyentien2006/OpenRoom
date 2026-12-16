#!/usr/bin/env bash
# Build and test BOTH workspaces under WSL2 (Linux), because Windows runs
# are blocked on this laptop by Smart App Control (see docs/adr/0001).
#   root:    the product workspace (crates/openroom-*, ADR-0011 layout)
#   legacy/: the phase-0 study workspace, kept verbatim
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/openroom-target"
cd "$(cd "$(dirname "$0")/.." && pwd)"
echo "cargo: $(cargo --version)"
echo "--- product: build"
cargo build --workspace 2>&1 | tail -5
echo "--- product: test"
cargo test --workspace 2>&1 | grep -E '^(test result|running|error|warning: unused)' | tail -40
echo "--- legacy: test"
( cd legacy && CARGO_TARGET_DIR="$HOME/openroom-legacy-target" cargo test --workspace 2>&1 |
  grep -E '^test result' | tail -10 )
echo "--- exit: $?"
