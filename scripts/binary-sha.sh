#!/usr/bin/env bash
# Prove the release binary the browser tier boots was built from HEAD.
#
# The gate's browser steps (`scripts/e2e.ps1`) start
# `$HOME/zoomrs-target/release/zoomd`, and `-Native` starts the release
# `zoom-desktop`. A warm target dir happily holds a binary from an older commit,
# so "the gate passed" could describe code that is not what was committed. This
# step closes that gap: `zoomd` embeds the commit it was built from
# (`crates/zoomd/build.rs` -> `cargo:rustc-env=ZR_GIT_SHA`, printed by
# `--version`), and here that SHA is required to equal `git rev-parse HEAD`.
#
#   bash scripts/binary-sha.sh
# Exit 0 = the release zoomd reports HEAD; 1 = it does not (or cannot say).
set -u

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
BIN="${CARGO_TARGET_DIR:-$HOME/zoomrs-target}/release/zoomd"

if [ ! -x "$BIN" ]; then
  echo "binary-sha: FAIL ($BIN missing; the -Full browser tier builds it first)"
  exit 1
fi

line="$("$BIN" --version 2>&1 | head -1)"
sha="$(printf '%s' "$line" | sed -n 's/.*(git \([0-9a-fA-F]\{7,40\}\)).*/\1/p')"
head="$(cd "$ROOT" && git rev-parse HEAD)"

echo "binary:     $line"
echo "binary sha: ${sha:-<none>}"
echo "HEAD sha:   $head"

if [ -z "$sha" ]; then
  echo "binary-sha: FAIL ($(basename "$BIN") reports no git SHA; rebuild with -Full)"
  exit 1
fi
if [ "$sha" != "$head" ]; then
  echo "binary-sha: FAIL (built from $sha, HEAD is $head; rebuild with -Full)"
  exit 1
fi
echo "binary-sha: PASS (the release zoomd was built from HEAD)"
