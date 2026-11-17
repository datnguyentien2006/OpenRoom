#!/usr/bin/env bash
# S1 setup: create the SFU spike on the Linux filesystem and pull the crates.
set -u
unset LD_LIBRARY_PATH LD_PRELOAD
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/s1-target"
echo "--- wsl version"
wsl.exe --version 2>/dev/null | head -3 || true
echo "--- tooling"
node -v 2>/dev/null || echo "node: missing"
python3 -V
echo "--- project"
rm -rf "$HOME/s1-sfu"
mkdir -p "$HOME/s1-sfu/src" "$HOME/s1-sfu/web"
cd "$HOME/s1-sfu" || exit 1
cat > Cargo.toml <<'EOF'
[package]
name = "s1-sfu"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
axum = { version = "0.8", features = ["ws"] }
tokio = { version = "1", features = ["rt-multi-thread", "macros", "net", "time", "sync", "signal"] }
tower-http = { version = "0.6", features = ["fs", "trace"] }
str0m = "0.15"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
rand = "0.9"
EOF
echo "hello" > src/main.rs
cargo fetch 2>&1 | tail -5
echo "--- str0m version resolved"
grep -A2 'name = "str0m"' Cargo.lock | head -6
echo "--- str0m examples shipped in the crate"
ls "$HOME/.cargo/registry/src/"*/str0m-*/ 2>/dev/null | head -20