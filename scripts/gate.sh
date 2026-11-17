#!/usr/bin/env bash
# Gate commands with honest exit codes.
export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="$HOME/zoomrs-target"
cd /mnt/c/Zoom-Rust || exit 1
case "$1" in
  fmt)    cargo fmt --all -- --check ;;
  fmtfix) cargo fmt --all ;;
  clippy) cargo clippy --workspace --all-targets -- -D warnings ;;
  test)   cargo test --workspace ;;
  deny)   cargo deny --workspace check 2>&1 ;;
  audit)  cargo audit 2>&1 ;;
  *) echo "usage: $0 fmt|fmtfix|clippy|test|deny|audit" >&2; exit 2 ;;
esac
echo "RC=$?"