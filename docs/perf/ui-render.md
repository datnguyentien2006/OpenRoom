# UI render cost

Measured on the shipped build in real headless Chrome (Playwright, `channel: chrome`), one session, by `web/e2e/audit/perf.spec.ts`. Render timings are quantised to 0.1 ms by the browser timer and move by a tenth or two between runs, so treat the absolute values as order-of-magnitude and the comparison as the claim.

## First paint of the home screen

| metric | value |
|---|---|
| shell first contentful paint (FCP) | 60 ms |
| DOMContentLoaded | 75.1 ms |
| load | 76.6 ms |
| home screen shown (`#view-welcome`) from navigation start | 31.2 ms |
| home screen shown → next painted frame | 25.6 ms |

The welcome screen is in the shell's markup and needs no server round-trip, so "welcome screen shown from navigation start" is the bundle's own boot cost. FCP is the shell's first paint. These numbers swing by several times between runs on this host depending on whether the bundle is in the OS cache (48 ms and 204 ms were both observed for FCP), so read them as "tens of milliseconds", not as a benchmark.

## In-meeting render cost

A real per-update cost over the **live two-tile gallery**: 50 microphone toggles, each triggering the shell's `paintMicCam` + `paintFlags` synchronously, and the DOM mutations they caused.

| what | n | p50 | p95 | max | mutations |
|---|---|---|---|---|---|
| 2-tile meeting, mic toggle (real) | 50 | 0.2 ms | 0.4 ms | 0.5 ms | 399 |

A **synthetic gallery** built through the shell's own tile primitives (`window.__zr.tile`): the same workload at 2 and 25 tiles — three tiles change per tick (flags + label), 300 ticks, write-only-on-change.

| tiles | build (add N tiles) | p50/tick | p95/tick | max | ticks | logical writes | DOM mutations |
|---|---|---|---|---|---|---|---|
| 2 | 2.5 ms | 0.2 ms | 0.3 ms | 0.7 ms | 300 | 1800 | 2700 |
| 25 | 21.6 ms | 0.2 ms | 0.4 ms | 1.3 ms | 300 | 1800 | 2700 |

## What this does and does not say

- **Does**: the render path stays in the sub-millisecond-to-low-millisecond range per update at both 2 and 25 tiles, with no long task; adding tiles scales the per-tick cost roughly with the number of tiles that change, not with the gallery size.
- **Does not**: it is not a 100-participant load test (that is ADR-0010's job), it does not measure decode/encode, and the synthetic ticks only exercise `addTile`, `setTileFlags` and `setTileLabel` — there is no per-tile quality in the product to drive, and the speaking indicator is not exercised here.
- Mutation counts are what a `MutationObserver` saw (attributes + childList + characterData); logical writes are the primitive calls the harness made.
