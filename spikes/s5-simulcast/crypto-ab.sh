#!/usr/bin/env bash
# A/B the two crypto providers at one fixed load. Same source, same args; the only
# difference is which SRTP implementation the build links.
set -u
RUNS=/home/usertiendat/s5-runs
export SFU_ARGS="--budget-kbps 2500 --rank-period 5"
export LG_ARGS="--pubs 25 --subs 25 --streams 25 --seconds 25"
for provider in rust-crypto openssl; do
  echo "=== $provider ==="
  TARGET="/home/usertiendat/s5-target-$provider" \
    bash /mnt/c/Zoom-Rust/spikes/s5-simulcast/run-test.sh "$RUNS/crypto-$provider.json" \
    | grep -E 'SFU (egress|CPU)|forwarded|frames per sub'
done
python3 /mnt/c/Zoom-Rust/spikes/s5-simulcast/table.py \
  "$RUNS/crypto-rust-crypto.json" "$RUNS/crypto-openssl.json"