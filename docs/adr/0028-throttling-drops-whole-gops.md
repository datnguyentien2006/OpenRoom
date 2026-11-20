# ADR-0028 — Throttling drops whole GOPs, not every other frame

**Status:** accepted (2026-11-20), implemented the same day in
`crates/zoom-client-media/src/policy.rs` (`DecodeAction::decode` +
`DecodeState`) and `.../src/pipeline.rs` (one `DecodeState` per slot). The
property is pinned by three unit tests in `policy.rs`.
**Decision owner:** the named follow-up in [0027](0027-decode-budget-is-the-media-thread.md),
which fixed the governor's *input* and left this defect latent underneath it.
**Relates to:** [0027](0027-decode-budget-is-the-media-thread.md) (the budget the
throttle answers to, and the measurement that surfaced the tear), and the M2
result in [`../perf/desktop-budgets.md`](../perf/desktop-budgets.md#the-governors-input-is-the-media-thread).

## Context

`zoom-client-media::policy` degrades a stream in three steps: `Full`, `Throttle`,
`Skip`. `Throttle` is the middle one, and its whole job is to halve a stream's
decode work without tearing it.

The first implementation halved on the *access unit*: keep the even units, drop
the odd ones, no knowledge of the bitstream. It reads well and it is wrong. H.264
is a reference chain: a P-frame can only be decoded if the frames it references
were. Dropping every other unit severs that chain, so the decoder meets
non-keyframes whose references were skipped, refuses them, and the client asks
the publisher for a keyframe — to repair a stream it damaged itself. That is
observable, not theoretical: it is ADR-0027's **1 162 and 1 222 decode errors**,
each with a matching keyframe request, in the two runs where the process-scoped
budget held every tile at `Throttle`.

ADR-0027 fixed the *input* (the governor now reads the media thread, so on that
host `pressure` fell to 0 and no tile throttles), which hid the symptom on this
machine but not the defect: on a host where the pipeline really does run out of
its core, `Throttle` would still tear every GOP it touched.

## Decision

`Throttle` decodes **whole GOPs, alternating** — one in full, the next dropped in
full — and the decision is taken **once**, at each keyframe. Two rules make it
safe:

- A GOP's keep/drop choice is made at its keyframe and held for the GOP, so a
  GOP is never half decoded.
- A unit is decoded only if its GOP is scheduled **and** the previous unit the
  policy handed the decoder was decoded (or the unit is a keyframe). A stream the
  policy has just dropped from therefore resumes only at a keyframe.

The policy stays pure: the history it needs — which GOP is in progress and
whether the chain reaches the last unit — lives in a `DecodeState` the caller
keeps per slot and hands back with every unit. `Pipeline` holds one per slot
beside the decoder it describes. `decode(keyframe, &mut state)` replaces
`skips(index)`; the unit index is no longer an input.

This does not touch units lost on the wire. A gap breaks the real reference chain
the same way, but it is the network's, and the session already asks for a keyframe
on a gap; `DecodeState` deliberately knows nothing about it.

## Alternatives considered

- **Keep unit-alternating and let the decoder conceal.** It hides the tear in the
  displayed picture but does not remove the cost: the decoder still refuses each
  orphaned unit, each refusal is an error and a keyframe request the SFU must
  answer, and the published bar is clean decode, not clean-looking concealment.
- **Drop from the first non-keyframe after the switch, keep the alternating
  schedule.** Halves the work but leaves the *resume* edge unsafe, and the
  asymmetry (drop mid-GOP, resume only at a keyframe) is harder to state than
  "whole GOPs, alternating".
- **Drop whole GOPs but choose at each unit by counting.** Needs the caller to
  track GOP boundaries anyway, and re-derives `DecodeState` with more state rather
  than less.

## Consequences

- **The invariant is now the code, not a hope.** A policy drop can no longer
  produce a decoder refusal, so a `Throttle`d stream's errors measure real
  faults, not self-inflicted ones. On the ADR-0027 runs that class of error is
  gone by construction.
- **Throttle halves less finely.** The grain is a GOP, so the saving per step is
  the GOP's share rather than every other frame, and a dropped GOP is a visible
  freeze to the next keyframe rather than a stutter. That is the intended trade:
  a correct half-stream, not a broken full one.
- **Nothing changes where the governor is healthy.** `Full` and `Skip` behave as
  before, and on this host (software renderer here, `pressure` 0) no tile
  throttles, so no measured M2 number moves. The change is exercised by unit
  tests here, not by a meeting run — a GOP-aligned throttle cannot be measured on
  a machine that never reaches `Throttle`, and that gap is stated rather than
  papered over.

## Verification

`cargo test -p zoom-client-media` (64 unit + 6 SFU-backed + 2 seat tests) and
`cargo fmt --check`, green. Three tests own the property:

- `throttle_decodes_whole_gops_alternately` — four GOPs of four units each decode
  as `[keep, drop, keep, drop]`, never half of either.
- `a_stream_that_has_just_dropped_resumes_only_on_a_keyframe` — after a `Skip`
  mid-GOP, `Full` refuses the next non-keyframe and resumes on the keyframe.
- `full_decodes_everything_and_skip_decodes_nothing` — the two ends.
