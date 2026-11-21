# ADR-0013 — UI shell: TypeScript over native DOM, no framework

**Status:** accepted (2026-11-17); **amended 2026-11-19** to record the frontend decision after S7
**Decision owner:** operator (the S2b verdict supplied the evidence; S7 tested the Rust alternative)
**Supersedes:** none

## Current decision (2026-11-19)

- **Backend: Rust.** **Frontend: the four prototypes' HTML/CSS rendered by the
  thin TypeScript layer** — this is the decision, not a fallback.
- **Rune's WebGPU canvas is rejected** ([ADR-0021](0021-rune-canvas-web-frontend.md)).
- **Leptos CSR is only a candidate for a later Rust frontend**, not adopted.
  Revisit it only if all three hold, measured the same way as S2b:
  1. gallery cost at **25 tiles** is not worse than the TypeScript shell;
  2. **full-app** wasm gzip stays inside the **150 KB** budget;
  3. our **Playwright and axe gates pass unchanged** on the real DOM.

## Context

Phase 1 needed a browser UI: sign-in, a home screen, a pre-join step, and an
in-meeting view with a tile gallery, roster and controls. The repository's
default posture is stable Rust, so the first question was whether the UI should
be Rust→WASM. The second was whether it should use a framework.

Both questions have measurable answers, so both were measured before the
architecture committed ([`../perf/s2-ui.md`](../perf/s2-ui.md)).

## Decision

- **The UI is TypeScript, built with `esbuild`, rendering through the native
  DOM.** No UI framework, no runtime template compiler, no virtual DOM.
- **Rust stays on the media plane.** Signalling, SDP, RTP forwarding and the
  room model are Rust; the browser layer only captures media, exchanges SDP over
  HTTP, renders server state and reports measurements.
- **Every user-visible string lives in a keyed catalog** (`catalog.en.ts`,
  `catalog.vi.ts`), not in components.
- **Screens are assembled from small modules**: `dom.ts` (lookup/build helpers),
  `components/` (tile, dialog, panel, banner, button), `screens/` (auth, home,
  prejoin, room, settings), with `nav.ts` owning view switching.

## Evidence

| Measurement (100/500 tiles, same work both sides) | wasm/web-sys | plain JS |
|---|---|---|
| tick p50, 100 tiles | 0.50 ms | 0.40 ms |
| tick p95, 500 tiles | 1.10 ms | 0.70 ms |
| init (compile + build) | 21–26 ms | 10–17 ms |
| payload | +45 KiB wasm + 13.5 KiB glue | 0 in-bundle |
| DOM writes (correctness check) | 60 779 / 601 499 | identical |

Rust lost on every axis that was measured: 1.25–1.6× slower per tick, ~2×
slower to start, and 45 KiB heavier, for byte-identical DOM work. The gap widens
with tile count. That is the opposite of the media plane, where S1/S5 showed
Rust winning.

The shipped shell's own budget, from `npm run size` (`web/scripts/size.mjs`), is
**19.8 KB gzip total** — 12.8 KB of JS, 3.5 KB of CSS, 3.5 KB of HTML — against
a 150 KB gzip ceiling. Adding a framework would have to buy something the
19.8 KB does not already do; nothing in the screen set requires it.

## Consequences

**Good**

- No framework version treadmill, no hydration model, no build-time templating:
  the DOM the browser parses is the DOM the code edits.
- The whole shell fits in a handful of files a reader can finish, which matters
  for a codebase whose Rust half is the interesting part.
- Startup is one small script; there is no framework boot before first paint.

**Costs / risks**

- Hand-written DOM code can rot into imperative sprawl. The mitigation is
  structural, not fashionable: components are pure builders, screens own state,
  and `nav.ts` is the only place that switches views.
- Reactivity is manual (`renderRoster`, `paintFlags`, …). At the sizes this
  product has (hundreds of elements, not tens of thousands) that is cheaper than
  a reconciler. **Revisit if** a screen starts needing derived state across many
  independent subtrees — that is the signal a reconciler would earn its bytes,
  and it should be measured the same way this decision was.
- Accessibility, focus management and i18n are the shell's own responsibility
  (`a11y.ts`, `i18n.ts`); a framework would not have done them either.

## Revisit triggers

1. A screen whose state graph cannot be expressed without cross-module
   invalidation bugs.
2. Measured interaction latency that a framework demonstrably improves (same
   methodology as S2b, not a benchmark of a different workload).
3. The shell budget being exceeded by hand-written code, where a framework's
   smaller output would keep it under.