# Legacy signalling workspace — the Phase-0 rebuild from the APK study.
#
# Kept verbatim (logic untouched) when the product workspace moved to the
# layered layout described in ADR-0011. This directory is its own workspace
# root, so `cargo test` here runs the study's 118 tests exactly as they were.
#
# The product server now lives in the root workspace (crates/zoom-*); this
# workspace keeps the study's artifacts buildable and its demo reproducible.

[badges]
maintenance = { status = "as-is" }
