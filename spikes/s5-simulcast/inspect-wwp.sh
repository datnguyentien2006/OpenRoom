#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
grep -rn "WriteWithoutPoll" "$S/src" | head -30
echo "--- writer"
grep -rn "fn poll_output" "$S/src" | head