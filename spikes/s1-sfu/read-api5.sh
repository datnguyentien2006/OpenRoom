#!/usr/bin/env bash
set -u
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== MediaData rest"
sed -n '236,300p' "$S/src/media/event.rs"
echo
echo "=== Writer::write sig"
sed -n '120,190p' "$S/src/media/writer.rs"
echo
echo "=== examples list + util"
ls -la "$S/examples" "$S/examples/util"
echo
echo "=== chat.rs size"
wc -l "$S/examples/chat.rs"