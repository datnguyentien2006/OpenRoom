#!/usr/bin/env bash
# Gate commands with honest exit codes.
export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="$HOME/zoomrs-target"
cd /mnt/c/Zoom-Rust || exit 1
case "$1" in
  fmt)    cargo fmt --all -- --check ;;
  fmtfix) cargo fmt --all ;;
  clippy) cargo clippy --workspace --all-targets -- -D warnings ;;
  # The virtual-time audio-latency bound, alone, so its measured numbers show.
  audio-latency) bash scripts/audio-latency.sh ;;
  # The audible-dropout detector's own controls (NEGATIVE + POSITIVE).
  audio-detector) python3 scripts/audio-dropout-scan.py --selftest ;;
  # Every repository path a doc/README/ADR names must exist (same script checks
  # a report: `python3 scripts/claims-check.py report.md`).
  doc-refs) python3 scripts/claims-check.py ;;
  # The browser tier (e2e plain/audio/drill/parity/audit) is `gate.ps1 -Full`;
  # it needs Chrome and a real zoomd, so it is not part of this fast shell gate.
  # The deployment mode is a product variable: the suite runs once per mode.
  # `gate.ps1` is the receipt-writing entry point and does both; this is the
  # by-hand equivalent.
  test)   ZR_AUTH_MODE=anonymous cargo test --workspace &&
          ZR_AUTH_MODE=accounts  cargo test --workspace ;;
  test-anon)     ZR_AUTH_MODE=anonymous cargo test --workspace ;;
  test-accounts) ZR_AUTH_MODE=accounts  cargo test --workspace ;;
  deny)   cargo deny --workspace check 2>&1 ;;
  audit)  cargo audit 2>&1 ;;
  *) echo "usage: $0 fmt|fmtfix|clippy|audio-latency|audio-detector|doc-refs|test|test-anon|test-accounts|deny|audit" >&2; exit 2 ;;
esac
echo "RC=$?"