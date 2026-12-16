# ADR-0029 — Render pressure is the governor's second axis

**Status:** accepted (2026-11-20), implemented the same day in
`crates/openroom-client-media/src/policy.rs` (`RenderPolicy`, `RenderAction`) and
`crates/openroom-desktop/src/grid.rs` (the per-tile action, the probe's `render`
object, the on-screen stat). Pinned by the policy's hysteresis tests, the grid's
action tests, and the forced-run pin `OPENROOM_RENDER_PIN`.
**Decision owner:** the operator's M2.5 directive ("add render pressure as an
input: the UI frame time (p95 over a window) and the non-media CPU").
**Relates to:** [0027](0027-decode-budget-is-the-media-thread.md) (the decode
budget this is the twin of), [0028](0028-throttling-drops-whole-gops.md) (the
throttle's schedule), [0023](0023-native-desktop-client.md) (the client whose
frame budget this protects), and the M2 result in
[`../perf/desktop-budgets.md`](../perf/desktop-budgets.md).

## Context

[ADR-0027](0027-decode-budget-is-the-media-thread.md) made the decode budget
measure the media thread, so the policy throttles what it can actually reduce.
That fixed *whose* CPU the budget reads, but not *which* cost can be reduced: on
the M2 host the media thread is a quarter of a core while the software rasteriser
spends four fifths of one painting the window. The decode governor cannot touch
that bill — dropping a tile's decode does not make the painter cheaper — so a
host whose *renderer* is the bottleneck had no lever at all.

The M2 measurement is blunt about the shape of the problem: the meeting's frame
cost is 2.2 ms against a 16.7 ms budget and 0 % of frames over it, while the
process spends 85 % of a core in `llvmpipe`. The frame cost the *probe* sees is
the app's own present, which is small; the painter's bill is inside
`cpu_pct.meeting`, which the decode budget deliberately no longer reads. Two
signals, neither a decode decision.

## Decision

Add a **second governor axis**, measured and applied on the UI thread, with the
same HIGH/LOW/HOLD hysteresis and class-ordered table as the decode side but its
own inputs and its own actions:

- **Inputs.** The UI frame cost (the grid's own p95 over a rolling window, in ms)
  and the CPU spent **outside** the media thread (in cores). Each is normalized
  by its budget (`RENDER_BUDGET_MS = 16.7`, `RENDER_BUDGET_CORES = 1.0`) and the
  **worse** of the two drives the level, so either signal alone can raise the
  pressure and both must be quiet to release it.
- **Actions**, per tile, in class order (Hidden first, Focused last): draw the
  tile **at `1/scale` resolution**, **at `1/divisor` the redraw rate**, or **not
  at all**. A dropped tile holds its last picture. The focused tile — the speaker
  — is only ever throttled, never dropped.

## Alternatives considered

- **Fold the frame cost into the decode budget.** One budget, one number — but
  the decode policy runs on the media thread and the frame cost is produced on
  the UI thread, and the levers are different: the decode governor can only skip
  access units, which cannot make a draw cheaper. One budget would have to carry
  two action tables and a rule for which wins.
- **Reduce the frame rate (30 → 15 fps) instead of per-tile detail.** Coarser and
  cheaper to reason about, but it degrades *every* tile at once including the
  speaker, and the operator asked for the per-tile levers by name (resolution,
  redraw rate, fewer tiles).
- **Let the renderer pick, in iced.** iced has no cross-tile budget and no place
  to put the hysteresis; the decision is policy, and the policy lives in
  `openroom-client-media` with the decode governor.

## Consequences

- **The synthetic grid is pinned off.** `Grid::pin_render_off` holds the level at
  0 on the measurement path, so the M2 frame budget — "does the renderer draw 25
  tiles in a frame" — cannot be met by drawing fewer. A run that sets
  `OPENROOM_RENDER_PIN` overrides the pin and measures the governor instead. This is
  the answer to "never relax a budget silently": the budget the grid is judged
  against is the un-degraded one.
- **A live meeting lets it act**, so a host whose rasteriser cannot keep up sheds
  drawn resolution and redraw rate before it drops frames.
- **At 19 publishers it does not fire**, and that is the honest reading: the
  frame cost is 2.2 ms against 16.7 and the non-media CPU is fractions of a core,
  so `render_load` stays under budget. The axis exists for the host and the
  frame where it *is* the bottleneck; on this one the miss is the software
  renderer's and the fix is the hardware path, not a governor.
- The probe gains a `render` object (`level`, `load`) on any screen with a frame
  clock, absent on the idle welcome screen rather than reported as a zero that
  would read as "a quiet renderer".

## Verification

- `policy.rs`: the render table at every level and class, the shared
  `HIGH`/`LOW`/`HOLD` hysteresis, a render load at the budget that does not flap,
  and an oscillating load that leaves the level at 0.
- `grid.rs`: the action per tile at levels 2 and 4 (visible tiles at half rate,
  then dropped; the speaker last), and
  `a_baseline_grid_never_degrades_because_the_budget_must_stay_honest`, which
  feeds 20 s of 60 ms frames to a pinned-off grid and asserts all 25 tiles stay.
- A forced run (`OPENROOM_RENDER_PIN`, grid screen) shows the level acting; the product
  path never sets it. See
  [`../perf/desktop-budgets.md`](../perf/desktop-budgets.md#the-render-axis-and-why-the-grid-keeps-it-off).
