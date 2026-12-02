#!/usr/bin/env bash
# Run the Rust quality gate and report every step's real exit code.
#
# `scripts/gate.sh` prints "RC=<status>" and then always exits 0 (its last
# command is that echo), so a wrapper that trusted the script's own status would
# report PASS for a failing gate. This parses the RC line instead.
#
# Usage: bash scripts/gate-all.sh [fmt|clippy|camera|screen|test|deny|audit ...]
#        bash scripts/gate-all.sh all          # the default step set, in order
set -u
cd "$(dirname "$0")/.." || exit 1

steps="${*:-all}"
if [ "$steps" = "all" ]; then
  steps="fmt clippy camera screen test deny audit"
fi

fail=0
for step in $steps; do
  echo "================ gate: $step ================"
  out=$(bash scripts/gate.sh "$step" 2>&1)
  printf '%s\n' "$out"
  rc=$(printf '%s\n' "$out" | sed -n 's/^RC=//p' | tail -1)
  if [ -z "$rc" ]; then rc="missing"; fi
  echo "---- $step exit=$rc"
  if [ "$rc" != "0" ]; then fail=1; fi
done

echo "================ gate-all: steps='$steps' ================"
if [ "$fail" -eq 0 ]; then
  echo "GATE PASS"
else
  echo "GATE FAIL"
fi
exit "$fail"