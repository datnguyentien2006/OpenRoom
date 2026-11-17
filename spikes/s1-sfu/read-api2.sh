#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== config.rs pub fn"
grep -n "pub fn \|pub struct \|pub enum " "$S/src/config.rs" | head -60
echo
echo "=== change/direct.rs pub fn"
grep -n "pub fn \|pub struct \|pub enum " "$S/src/change/direct.rs" | head -60
echo
echo "=== media/writer.rs pub fn"
grep -n "pub fn " "$S/src/media/writer.rs" | head -60
echo
echo "=== Event enum body"
sed -n '847,1000p' "$S/src/lib.rs"