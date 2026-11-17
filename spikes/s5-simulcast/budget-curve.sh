#!/usr/bin/env bash
# Budget-to-egress curve at a fixed 25x25x25 topology, one subscriber budget per
# invocation. Same build, same load; only the policy budget changes.
#   ./budget-curve.sh <budget_kbps> <out.json>
set -u
BUDGET=${1:?budget in kbps}
OUT=${2:?out path}
export TARGET="/home/usertiendat/s5-target-openssl"
export SFU_ARGS="--budget-kbps $BUDGET --rank-period 9999"
export LG_ARGS="--pubs 25 --subs 25 --streams 25 --seconds 20"
exec bash /mnt/c/Zoom-Rust/spikes/s5-simulcast/run-test.sh "$OUT"