#!/usr/bin/env bash
# The virtual-time audio-latency check, as a named gate step.
#
# The M2 defect was a queue that grew for minutes; these tests reproduce that
# traffic — speech bursts over 2-30 s silences, RTP timestamp jumps, loss,
# jitter, reordering and duplicates — on a virtual clock and fail if the
# mouth-to-ear latency grows past its bound, at the max and at the 95th
# percentile of the active ticks. The three-hour soak is the same traffic at
# acceptance length.
#
# They are part of `cargo test --workspace` too; this step runs them alone and
# surfaces the measured `audio-latency:` lines, so a gate receipt carries the
# numbers rather than only a pass/fail.
set -euo pipefail

export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/openroom-target}"
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1

# The filter matches both tests by their shared word: ...never_accumulate_latency
# and ...stay_inside_the_latency_bound.
cargo test -p openroom-client-media --lib -- --nocapture latency

echo "audio-latency: the virtual-time latency bounds held (see the lines above)"
