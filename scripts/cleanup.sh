#!/usr/bin/env bash
# Reclaim the WSL2/Linux build bloat for the OpenRoom workspace.
#
#   scripts/cleanup.sh                 # dry run: print what would be reclaimed
#   scripts/cleanup.sh --apply         # delete intermediates, keep release binaries
#   scripts/cleanup.sh --apply --full  # remove the whole target dir too
#
# The Linux target lives in $CARGO_TARGET_DIR (the gate uses
# ~/openroom-target), not in the repo. With --apply the default keeps the
# top-level release executables and shared objects (openroomd,
# openroom-desktop, *.so) so the last verified binaries stay runnable, and
# removes every intermediate tree under them.
#
# Safety: every deleted path is under $TARGET or a known temp/report dir. The
# script refuses to touch anything outside those roots and never runs
# `wsl --shutdown` (that is the user's call, and it would kill a live session).
#
# Freeing space inside WSL2 does NOT shrink ext4.vhdx on the Windows drive:
# after this, shut WSL down and compact the VHDX (see docs/maintenance.md or
# the command printed by scripts/cleanup.ps1).
set -u

APPLY=0
FULL=0
for arg in "$@"; do
  case "$arg" in
    --apply) APPLY=1 ;;
    --full) FULL=1 ;;
    --dry-run) APPLY=0 ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

TARGET="${CARGO_TARGET_DIR:-$HOME/openroom-target}"
if [ ! -d "$TARGET" ]; then
  echo "cleanup: no target directory at $TARGET"
  exit 0
fi

size_of() { du -sm "$1" 2>/dev/null | cut -f1; }
total=0
rows=()

reclaim() {
  local path="$1"
  [ -e "$path" ] || return 0
  local mb
  mb=$(size_of "$path")
  [ -n "${mb:-}" ] || mb=0
  [ "$mb" -gt 0 ] || return 0
  total=$((total + mb))
  if [ "$APPLY" -eq 1 ]; then
    rm -rf -- "$path"
    printf '  removed  %-52s %6s MB\n' "${path#$TARGET/}" "$mb"
  else
    printf '  would    %-52s %6s MB\n' "${path#$TARGET/}" "$mb"
  fi
}

echo "cleanup: $TARGET ($([ "$APPLY" -eq 1 ] && echo apply || echo dry run))"
if [ "$FULL" -eq 1 ]; then
  reclaim "$TARGET"
else
  reclaim "$TARGET/debug"
  for sub in release/incremental release/deps release/build release/.fingerprint release/examples \
             llvm-cov tmp doc package nextest; do
    reclaim "$TARGET/$sub"
  done
  # Loose artefact files beside the kept executables, never the executables.
  if [ -d "$TARGET/release" ]; then
    find "$TARGET/release" -maxdepth 1 -type f \( -name '*.d' -o -name '*.rlib' -o -name '*.rmeta' \) -print0 2>/dev/null |
      while IFS= read -r -d '' f; do
        mb=$(size_of "$f")
        echo "  $([ "$APPLY" -eq 1 ] && echo removed || echo would)  $(basename "$f")  ${mb:-0} MB"
        [ "$APPLY" -eq 1 ] && rm -f -- "$f"
      done
  fi
fi

# Only this project's own temp dir: /tmp/opencode is a shared root another
# running process may own.
for sub in /tmp/openroom-e2e; do
  [ -e "$sub" ] || continue
  mb=$(size_of "$sub")
  total=$((total + ${mb:-0}))
  if [ "$APPLY" -eq 1 ]; then rm -rf -- "$sub"; printf '  removed  %-52s %6s MB\n' "$sub" "${mb:-0}"
  else printf '  would    %-52s %6s MB\n' "$sub" "${mb:-0}"; fi
done

echo "cleanup: reclaimable ${total} MB ($(awk "BEGIN {printf \"%.2f\", $total/1024}") GB)"
echo "cleanup: df after: $(df -h / | tail -1)"
