# ADR-0027 — The decode budget is the media thread's CPU

**Status:** accepted (2026-11-20), implemented the same day:
`openroom-desktop::media` reads `/proc/thread-self/stat`, and the budget probe's
per-thread split is the evidence. Two 120 s meeting runs before and after are in
[`../perf/desktop-budgets.md`](../perf/desktop-budgets.md#the-governors-input-is-the-media-thread).
**Decision owner:** the operator, asked directly on 2026-11-20 after the M2
attribution measurement — the three options offered were "measure the media
thread", "keep the process budget", and "measure both first".
**Relates to:** [0023](0023-native-desktop-client.md) (the native client whose
budget this is), [0026](0026-audio-out-mixer-now-device-later.md) (the mixer that
is part of the measured thread), and the M2 CPU result in
[`../perf/desktop-budgets.md`](../perf/desktop-budgets.md).

## Context

The layer policy (`openroom-client-media::policy`) decides how much of each
participant's video to decode when the client cannot afford all of it. It has one
input, `observe(load_cores, dt)`, and one budget, `budget_cores`, set to **1.0**
by the app. The field's own name in the policy is `load`, and the app's constant
was documented as "the decode budget the governor holds the app to".

The app filled that input from `/proc/self/stat`: the **whole process's**
`utime + stime`. The reasoning was that the budget protects the product's CPU and
the process is what the user's machine pays for — true, but only as long as the
measured cost is the cost the policy can act on. On a machine with a GPU it is:
the receive pipeline is essentially the process. On the M2 development host it is
not.

## The measurement that forced the decision

The probe now splits a window's CPU by thread
([`desktop-budgets.md` §Where the CPU goes](../perf/desktop-budgets.md#where-the-cpu-goes-the-process-split-by-thread)).
Four 120 s runs at 19 publishers, on a host whose wgpu default is software
(Vulkan is lavapipe; this host's later-measured hardware GL path is not the case
here — see [`perf/desktop-budgets.md`](../perf/desktop-budgets.md#the-hardware-renderer-this-host-has-and-the-two-ways-in)):

| Share of the window | Thread | What it is |
|---|---|---|
| **79 %** | `llvmpipe` × 16 | the software rasteriser painting the window |
| **14 %** | `zr-media` × 1 | session pump, 19 H.264 + 19 Opus decodes, the mixer |
| 4 % | `main` | iced's event loop |
| 2.5 % | unnamed iced/wgpu | threads that never call `set_name` |

So **0.84 of the governor's 1.0-core budget was being spent by work no decode
decision can reduce**, and the observed consequence was exactly that: `pressure`
sat at 2, all 20 tiles at `Throttle`, and decode held to ~14 frames a second per
slot. Two further costs of that behaviour were visible in the same runs: 1162 and
1222 video decode **errors** and the same number of **keyframe requests** — the
client was dropping units mid-GOP, losing the reference chain, and asking the
publisher to repair a stream it had damaged itself.

## Decision

The governor's input is **the media thread's own CPU**, read from
`/proc/thread-self/stat` (the kernel's symlink to the calling thread's `/proc`
entry), and nothing else. The 1.0-core budget therefore means "one core of
pipeline": pump, decode and mix.

The **process-wide** number keeps its meaning too, but as a *measured* budget
rather than a control input: `cpu_pct.meeting` in the probe contract is still the
process's `utime + stime` over the window, and the 0.82-core bar from
[`client-load.md`](../perf/client-load.md) is still judged against it.

## Alternatives considered

- **Keep the process budget.** Defensible as a product reading — the app's total
  CPU is what a fan and a battery feel — but it makes the policy throttle the one
  cost it controls in response to a cost it does not, and the measured price was
  half the frames plus a broken reference chain, for a ~14 % reduction of the
  total.
- **Two inputs** (process for the budget, thread for the decision). The policy
  would need a second tuning surface and a rule for when they disagree; nothing
  in the product asks for that yet, and a governor with two masters is harder to
  reason about than one budget with one meaning.
- **Compute the renderer's share and subtract it.** That is a measurement
  problem the probe already solves for reports; making the policy depend on it
  would couple the media crate to a measurement of the GPU stack.

## Consequences

- On a GPU host this changes almost nothing: the process is the pipeline plus a
  small renderer term, so the input moves by a few percent. On a GPU-less host it
  changes everything that matters, and the two runs show which way:

  | Before (process CPU) | After (media thread) |
  |---|---|
  | `pressure` 2, 20 tiles `Throttle` | `pressure` **0**, 20 tiles `Full` |
  | governor `load` 1.0–1.26 cores | 0.25–0.46 cores (budget 1.0) |
  | 34.7k–35.0k video frames (≈14 fps/slot) | 67 684–67 696 (**≈28 fps/slot**) |
  | 1162–1222 decode errors, as many keyframe requests | **0 errors, 0 keyframe requests** |
  | `cpu_pct.meeting` 105.6–105.9 % | 119.2–120.0 % |
  | `zr-media` 14.9 % | 26.4–26.9 % |

  Total CPU rises ~14 points because the client now does the work it was
  skipping. That is the honest trade: the same budget buys twice the video, and
  the process miss against the 0.82-core bar stands (and grows) — it is the
  renderer's cost, and M2's hardware-decode gap is where that is addressed.
- The policy no longer protects total app CPU. That is deliberate: a per-tile
  decode policy cannot reduce a rasteriser bill, and pretending otherwise cost
  frames. Total-CPU protection, when it is wanted, belongs to a product decision
  (render less, at 30 fps → 15 fps) rather than to the video layer policy.
- `openroom-desktop::procstat` is now the single parser for `/proc/*/stat`, shared by
  the governor and the probe, so the tick rate and the `(comm)` quoting rule are
  stated once.
- This fixed the governor's **input**, not the throttle's **mechanism**: the
  1 162–1 222 decode errors were `Throttle` dropping units mid-GOP and severing
  the reference chain. That defect is untouched here (this host's `pressure` fell
  to 0, so no tile throttles) and is closed by
  [0028](0028-throttling-drops-whole-gops.md), which makes `Throttle` drop whole
  GOPs.

## Verification

Accepted on two consecutive 120 s runs at 19 publishers, one at a time, commit
`8337b1b+dirty`: `pressure` 0 with every tile `Full`, zero decode errors, and the
governor's `load` an order of magnitude inside its budget — cross-checked against
the probe's independent `zr-media` row (0.25–0.46 cores reported by the governor,
26.4–26.9 % of a core by the probe, the same quantity by two paths). A future
report where `media.load_cores` and `cpu_threads`'s `zr-media` row disagree is a
measurement to investigate, not a budget to relax.