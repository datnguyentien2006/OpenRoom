#!/usr/bin/env bash
# A scripted two-client conversation against a real `openroomd` over TCP.
#
#   scripts/demo.sh                 # expects target/debug/openroom[d]
#   BIN=/path/to/debug scripts/demo.sh  dir holding openroomd (and zoom if present)
#
# The client binary is `zoom`, the legacy CLI crate (legacy/crates/zoom-cli,
# untouched by the OpenRoom rename; no workspace binary is named `zoom`).
# Build it from legacy/ and point BIN, or ZOOM_CLI, at where it lives.
#
# Requires: the workspace built (cargo build), bash, sed, grep. Runs on Linux,
# WSL and macOS; it makes no assumptions beyond a POSIX shell.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
bin=${BIN:-$(cd "$here/.." && pwd)/target/debug}
port=${PORT:-7799}
store=$(mktemp -d)/openroom-store.json
addr=127.0.0.1:${port}

zoom_cli=${ZOOM_CLI:-$bin/zoom}
for program in openroomd; do
  if [ ! -x "$bin/$program" ]; then
    echo "missing $bin/$program — run: cargo build" >&2
    exit 1
  fi
done
if [ ! -x "$zoom_cli" ]; then
  echo "missing legacy CLI $zoom_cli - build legacy/crates/zoom-cli or set ZOOM_CLI (see header)" >&2
  exit 1
fi

"$bin/openroomd" --bind "$addr" --store "$store" --persist 1 &
daemon=$!
trap 'kill "$daemon" 2>/dev/null || true' EXIT
# Give the listener a moment to bind.
for _ in $(seq 1 50); do
  if "$zoom_cli" --addr "$addr" -c whoami >/dev/null 2>&1; then break; fi
  sleep 0.1
done

pass() { printf 'PASS  %s\n' "$1"; }
fail() { printf 'FAIL  %s\n' "$1"; exit 1; }
expect() { grep -qF -- "$2" <<<"$1" || fail "$3 (missing: $2)"; }

echo "== host opens a meeting =="
host_out=$("$zoom_cli" --addr "$addr" --script "$here/host-setup.txt")
echo "$host_out"
number=$(grep -o '#[0-9][0-9]*' <<<"$host_out" | head -1 | tr -d '#')
[ -n "$number" ] || fail "the host output carried no meeting number"
pass "meeting #$number was created and survived the host disconnecting"

echo
echo "== guest joins from a second process =="
sed "s/@NUMBER@/$number/g" "$here/guest.txt" > "$(dirname "$store")/guest.txt"
guest_out=$("$zoom_cli" --addr "$addr" --script "$(dirname "$store")/guest.txt")
echo "$guest_out"
expect "$guest_out" "ok joined" "the guest joined"
expect "$guest_out" "hello from the guest" "the guest sent a chat message"

echo
echo "== host returns and reads the history =="
sed "s/@NUMBER@/$number/g" "$here/host-report.txt" > "$(dirname "$store")/report.txt"
report_out=$("$zoom_cli" --addr "$addr" --script "$(dirname "$store")/report.txt")
echo "$report_out"
expect "$report_out" "chat [everyone] Guest: hello from the guest" "the chat history reached the host"
expect "$report_out" "note " "a note was created"
expect "$report_out" "clip " "a clip was created"
expect "$report_out" 'state=ended' "the meeting ended"

echo
echo "== a wrong passcode is refused =="
locked=$("$zoom_cli" --addr "$addr" --script /dev/stdin <<'EOF'
register locked@example.com "hunter2hunter2" --name Locked
start "Locked room" --passcode s3cret --waiting-room off
EOF
)
echo "$locked"
locked_number=$(grep -o '#[0-9][0-9]*' <<<"$locked" | head -1 | tr -d '#')
out=$("$zoom_cli" --addr "$addr" --script /dev/stdin <<EOF 2>&1
register outsider@example.com "hunter2hunter2" --name Outsider
join $locked_number --passcode wrong
join $locked_number
join $locked_number --passcode s3cret
EOF
)
echo "$out"
expect "$out" "forbidden: the passcode is incorrect" "a wrong passcode is refused"
expect "$out" "forbidden: a passcode is required" "a missing passcode is refused"
expect "$out" "ok joined" "the right passcode is accepted"

echo
echo "== the store survives a restart =="
sleep 2
kill "$daemon" 2>/dev/null || true
wait "$daemon" 2>/dev/null || true
"$bin/openroomd" --bind "$addr" --store "$store" --persist 60 &
daemon=$!
for _ in $(seq 1 50); do
  if "$zoom_cli" --addr "$addr" -c whoami >/dev/null 2>&1; then break; fi
  sleep 0.1
done
restart_out=$("$zoom_cli" --addr "$addr" --script /dev/stdin <<'EOF'
login host@example.com "hunter2hunter2"
meetings
notes
EOF
)
echo "$restart_out"
expect "$restart_out" "state=ended" "the meeting came back after the restart"
expect "$restart_out" "ask about the roadmap" "the note came back after the restart"
expect "$restart_out" 'pmi=' "the account came back after the restart"

echo
pass "every scripted assertion held"