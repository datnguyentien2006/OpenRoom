#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== bwe.rs"
sed -n '1,140p' "$S/src/bwe.rs"
echo "=== session.rs 880-960"
sed -n '880,960p' "$S/src/session.rs"