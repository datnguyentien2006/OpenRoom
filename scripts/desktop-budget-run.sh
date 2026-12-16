#!/usr/bin/env bash
# The WSL half of scripts/desktop-budget.ps1: build, then run one probe window.
#
# Why a file instead of an inline `bash -c` string: Windows PowerShell 5.1
# round-trips a native argument through its own quoting rules, which drops the
# `$HOME` and `$?` expansions inside the string. The run step then executed
# `/release/openroom-desktop` (an empty CARGO_TARGET_DIR) and still printed `rc=0`,
# so the script reported MISSING for every metric of a run that never happened.
# A file has no such layer: what is written here is what bash executes.
#
#   bash desktop-budget-run.sh build
#   bash desktop-budget-run.sh run <screen> <probe-path> <timeout-s>
#
# `run` exits 0 only when the app wrote the probe and exited 0 itself. 124 is
# `timeout`'s code: the app never wrote, which is a failed measurement, not a
# success with no data.
set -u

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="$HOME/openroom-target"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
BIN="$CARGO_TARGET_DIR/release/openroom-desktop"

case "${1:-}" in
  build)
    cd "$ROOT" || exit 1
    cargo build --release -p openroom-desktop
    ;;
  run)
    screen="${2:?usage: $0 run <screen> <probe-path> <timeout-s> [commit]}"
    probe="${3:?usage: $0 run <screen> <probe-path> <timeout-s> [commit]}"
    limit="${4:-90}"
    # WSL does not hand arbitrary Windows environment variables to the Linux
    # process (only WSLENV's list crosses), so the commit travels as an argument
    # rather than in the environment. Without it every raw file says "unknown".
    commit="${5:-unknown}"
    if [ ! -x "$BIN" ]; then
      echo "desktop-budget-run: no release binary at $BIN" >&2
      exit 3
    fi
    rm -f "$probe"
    cd "$ROOT" || exit 1
    # Pin the renderer. Left to itself, wgpu's environment-driven pick on this
    # machine spends an unbounded time failing over — two runs in four never
    # presented a first frame inside the timeout, and the two that did were the
    # slowest of the set. A budget run has to measure the app, not the loader's
    # mood, so the harness asks for Vulkan explicitly; on a machine with a real
    # GPU that is what it would have chosen anyway.
    WGPU_BACKEND="${WGPU_BACKEND:-vulkan}" \
      OPENROOM_BUDGET_COMMIT="$commit" \
      OPENROOM_BUDGET_PROBE="$probe" OPENROOM_BUDGET_SCREEN="$screen" \
      timeout "$limit" "$BIN" >/dev/null 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then
      echo "desktop-budget-run: probe run exited $rc (124 = it never wrote $probe)" >&2
    fi
    exit "$rc"
    ;;
  *)
    echo "usage: $0 build | run <screen> <probe-path> <timeout-s>" >&2
    exit 2
    ;;
esac