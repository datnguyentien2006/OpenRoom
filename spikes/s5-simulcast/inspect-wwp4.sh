#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== session.rs 190-240"
sed -n '190,240p' "$S/src/session.rs"
echo "=== session.rs 950-975"
sed -n '950,975p' "$S/src/session.rs"
echo "=== media/writer.rs 120-185"
sed -n '120,185p' "$S/src/media/writer.rs"