#!/usr/bin/env bash
# Ad-hoc build/test helper. Single arg: check | build | test | fmt | clippy
export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="$HOME/openroom-target"
cd "$(cd "$(dirname "$0")/.." && pwd)" || exit 1
case "$1" in
  check) cargo check --workspace --all-targets ;;
  build) cargo build --workspace --release ;;
  test)  cargo test --workspace ;;
  fmt)   cargo fmt --all -- --check ;;
  clippy) cargo clippy --workspace --all-targets -- -D warnings ;;
  *) echo "usage: $0 check|build|test|fmt|clippy" >&2; exit 2 ;;
esac
echo "RC=$?"