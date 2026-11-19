# S7 — Rune feasibility spike

A standalone Rust crate that draws the Zoom Rust welcome/share screens on Rune's
WebGPU canvas, plus a Playwright probe that measures what a browser can actually
do with it. This is a measurement harness, **not** a port: the TypeScript UI on
`main` is unchanged, and nothing here joins the product workspace (`[workspace]`
in `app/Cargo.toml`).

Full write-up: [`../../docs/perf/s7-rune.md`](../../docs/perf/s7-rune.md).
Verdict: [`../../docs/adr/0021-rune-canvas-web-frontend.md`](../../docs/adr/0021-rune-canvas-web-frontend.md).

## The pinned dependency

| Field | Value |
|---|---|
| Repository | `https://github.com/anomalyco/rune` |
| Revision | `4adb0518d49df48db58f21b0dc635c9f8eb02480` |
| Commit date | 2026-11-18 21:23:25 −0600 |
| Licence | MIT (Copyright (c) 2026 Anomaly) |

The clone lives **outside the repo** in WSL at `~/rune-src` (a throwaway
location; a 200 MB upstream tree is not committed). It must be at exactly the
revision above — `../target/s7/cargo.sh` refuses to run otherwise, and it points
Rune's seven `[patch.crates-io]` forks (under Rune's `vendor/`) at the clone,
which a consumer manifest cannot inherit.

`deny.toml` allows this one git source (`[sources] allow-git`).

## Files

| Path | What |
|---|---|
| `app/src/lib.rs` | the welcome / share / meeting screens and `window.__zr` |
| `app/src/qr.rs` | a hand-written QR encoder (Rune has none, and no DOM to borrow one) |
| `app/index.html` | entry page: the `#app` canvas, the hybrid `<video>`, `window.__s7ready` |
| `probe.mjs` | serves the build, drives Chrome/Firefox/WebKit, writes `report.json` |
| `dom-audit.mjs` | dumps the DOM Rune creates beside the canvas (input/a11y mirrors) |
| `alt/` | the DOM-framework size comparison (Leptos CSR, Dioxus web): `leptos/`, `dioxus/`, `build.sh`, `alt-smoke.mjs` |

## How to run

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
