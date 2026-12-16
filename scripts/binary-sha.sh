#!/usr/bin/env bash
# Prove the release binaries the browser and native tiers boot were built from HEAD.
#
# The gate's browser steps (`scripts/e2e.ps1`) start
# `$HOME/openroom-target/release/openroomd`, and `-Native` starts the release WSL
# `openroom-desktop`. A warm target dir happily holds a binary from an older commit, so
# "the gate passed" could describe code that is not what was committed. This step
# closes that gap: each embeds the commit it was built from
# (`crates/openroomd/build.rs` and `crates/openroom-desktop/build.rs` ->
# `cargo:rustc-env=OPENROOM_GIT_SHA`, printed by `--version`), and here that SHA is
# required to equal `git rev-parse HEAD`. `openroom-desktop` must also report its
# `audio: audio-device` marker: the native spec publishes the real
# microphone, so a build without `--features audio-device` is a stale binary
# in everything but its SHA and is failed here too.
#
# The send-latency native mode publishes from the Windows MSVC `openroom-desktop.exe`,
# which is not under `$HOME`; `scripts/e2e.ps1` proves that exe's SHA and feature
# itself and calls this script with `openroomd` alone, so its WSL check still covers
# the SFU it boots.
#
#   bash scripts/binary-sha.sh            # both release binaries
#   bash scripts/binary-sha.sh openroomd      # just the SFU (the native/send-latency
#                                         # Windows publisher is checked elsewhere)
# Exit 0 = every named release binary reports HEAD; 1 = one does not (or cannot say).
set -u

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
TARGET="${CARGO_TARGET_DIR:-$HOME/openroom-target}/release"
head="$(cd "$ROOT" && git rev-parse HEAD)"
echo "HEAD sha:   $head"

names=("$@")
if [ "${#names[@]}" -eq 0 ]; then names=(openroomd openroom-desktop); fi

rc=0
for name in "${names[@]}"; do
  bin="$TARGET/$name"
  if [ ! -x "$bin" ]; then
    echo "$name: FAIL ($bin missing; the -Full browser tier builds it first)"
    rc=1
    continue
  fi
  line="$("$bin" --version 2>&1 | head -1)"
  sha="$(printf '%s' "$line" | sed -n 's/.*(git \([0-9a-fA-F]\{7,40\}\)).*/\1/p')"
  echo "binary:     $line"
  echo "binary sha: ${sha:-<none>}  ($name)"
  if [ -z "$sha" ]; then
    echo "$name: FAIL (reports no git SHA; rebuild with -Full)"
    rc=1
  elif [ "$sha" != "$head" ]; then
    echo "$name: FAIL (built from $sha, HEAD is $head; rebuild with -Full)"
    rc=1
  fi
  # `openroom-desktop` must also carry the microphone feature the native and
  # send-latency specs publish from; without it the dock opens with no mic
  # controls and the spec fails for the wrong reason. Its `--version` states the
  # feature, so a stripped build is failed here rather than at the mic.
  if [ "$name" = "openroom-desktop" ] && ! printf '%s' "$line" | grep -q '\[audio: audio-device,'; then
    echo "$name: FAIL (built without --features audio-device: the real microphone is absent)"
    rc=1
  fi
done

if [ "$rc" -ne 0 ]; then
  echo "binary-sha: FAIL (a release binary is not HEAD's)"
  exit 1
fi
pass="binary-sha: PASS (release ${names[*]} built from HEAD"
for n in "${names[@]}"; do [ "$n" = openroom-desktop ] && pass="$pass; openroom-desktop carries audio-device"; done
echo "$pass)"
