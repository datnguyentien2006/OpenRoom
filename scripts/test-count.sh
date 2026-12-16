#!/usr/bin/env bash
cd "$(cd "$(dirname "$0")/.." && pwd)"
bash scripts/wc.sh test --workspace 2>&1 | grep -oP '\d+(?= passed)' | awk '{s+=$1} END {print s " tests passed"}'
