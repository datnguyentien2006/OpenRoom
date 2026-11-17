#!/usr/bin/env bash
# W0.0 fallback check: the same spike, built and run inside WSL2.
set -u
unset LD_LIBRARY_PATH LD_PRELOAD
export PATH="$HOME/.cargo/bin:$PATH"
rm -rf ~/w0-preflight
cp -r /mnt/c/Zoom-Rust/spikes/w0-preflight ~/w0-preflight
cd ~/w0-preflight || exit 1
export CARGO_TARGET_DIR=$HOME/w0-target
echo '--- clean build (cold, with crates.io fetch)'
/usr/bin/time -f 'wall=%es' cargo build --bins 2>&1 | tail -4
echo '--- hello'
"$CARGO_TARGET_DIR/debug/hello"; echo "exit=$?"
echo '--- http (loopback axum + reqwest)'
"$CARGO_TARGET_DIR/debug/http"; echo "exit=$?"
echo '--- tests'
cargo test --bins 2>&1 | grep -E 'test result|running' | head -6
echo '--- toolchain'
rustc -V; uname -srm