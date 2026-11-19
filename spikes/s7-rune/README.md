# S7 — Rune feasibility spike (archived)

**Archived after ADR-0021: Rune is rejected (NO-GO), and the upstream dependency
has been removed so nothing in this tree can fetch the Rune repository.** The
source is kept only as the record the S7 write-up cites; **it does not build**
and is not part of any workspace, gate or `cargo deny`/`cargo audit` run.

Full write-up: [`../../docs/perf/s7-rune.md`](../../docs/perf/s7-rune.md).
Verdict: [`../../docs/adr/0021-rune-canvas-web-frontend.md`](../../docs/adr/0021-rune-canvas-web-frontend.md).

## The rejected dependency (record only)

| Field | Value |
|---|---|
| Repository | `https://github.com/anomalyco/rune` |
| Revision | `4adb0518d49df48db58f21b0dc635c9f8eb02480` |
| Commit date | 2026-11-18 21:23:25 −0600 |
| Licence | MIT (Copyright (c) 2026 Anomaly) |

The throwaway clone at `~/rune-src` in WSL was **deleted** after the verdict.
`deny.toml` now allows **no** git source (`unknown-git = "deny"`), and
`app/Cargo.toml` no longer declares the dependency, so re-fetching it takes a
deliberate revert of both. The two licence failures the spike hit — `Zlib`
(taffy→slotmap) and `MPL-2.0` (rune-spell→spellbook) — were in that rejected tree
only and are not in the product lock.

## Files

| Path | What |
|---|---|
| `app/src/lib.rs` | the welcome / share / meeting screens and `window.__zr` |
| `app/src/qr.rs` | a hand-written QR encoder (Rune has none, and no DOM to borrow one) |
| `app/index.html` | entry page: the `#app` canvas, the hybrid `<video>`, `window.__s7ready` |
| `probe.mjs` | serves the build, drives Chrome/Firefox/WebKit, writes `report.json` |
| `dom-audit.mjs` | dumps the DOM Rune creates beside the canvas (input/a11y mirrors) |
| `alt/` | the DOM-framework size comparison (Leptos CSR, Dioxus web): `leptos/`, `dioxus/`, `build.sh`, `alt-smoke.mjs` |

## How it was run (before archiving)

**It does not build now** — the Rune dependency was removed. These are the
commands that produced the evidence, kept so the numbers can be audited:

```bash
# 1. build the wasm into target/s7/web (gitignored). Needs the pinned clone.
wsl -d Ubuntu-24.04 -- bash /mnt/c/Zoom-Rust/target/s7/build.sh

# 2. drive it in Chrome and save the evidence
node spikes/s7-rune/probe.mjs                 # main + fragment
S7_PASSES=engines node spikes/s7-rune/probe.mjs   # Firefox + WebKit
node spikes/s7-rune/dom-audit.mjs

# 3. the alt comparison (Leptos CSR vs Dioxus web, welcome form only)
wsl -d Ubuntu-24.04 -- bash spikes/s7-rune/alt/build.sh
node spikes/s7-rune/alt/alt-smoke.mjs target/s7/alt/leptos leptos
node spikes/s7-rune/alt/alt-smoke.mjs target/s7/alt/dioxus dioxus
```

Output lands in `target/s7/proof/` (screenshots + `report.json`); the report
files the docs cite are copied to `docs/perf/raw/`.
