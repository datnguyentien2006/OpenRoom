#!/usr/bin/env bash
S="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/str0m-0.15.0"
echo "=== bwe module files"
ls "$S/src/bwe"
echo "=== set_desired_bitrate / pad / probe"
grep -rn "fn set_desired_bitrate\|fn set_current_bitrate\|fn pad\|pad_budget\|fn probe\|desired_bitrate" "$S/src" | head -40