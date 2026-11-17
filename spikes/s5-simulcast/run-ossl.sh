#!/usr/bin/env bash
# Run the harness against the openssl-provider build (the one used for the
# policy and scale numbers, since it is the cheaper of the two).
set -u
TARGET="/home/usertiendat/s5-target-openssl" exec bash /mnt/c/Zoom-Rust/spikes/s5-simulcast/run-test.sh "$@"