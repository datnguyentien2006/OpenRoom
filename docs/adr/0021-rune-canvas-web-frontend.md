# ADR-0021 — Rune WebGPU-canvas frontend: NO-GO, keep the DOM

**Status:** accepted (2026-11-19) — NO-GO on Rune's WebGPU canvas
**Decision owner:** operator (the S7 evidence supplied the verdict)
**Evidence:** [`../perf/s7-rune.md`](../perf/s7-rune.md) (S7 spike)
**Supersedes:** none. **Related:** [0013](0013-ui-shell-typescript-native-dom.md) (the current shell, amended 2026-11-19)

## Context

The operator wants the Zoom Rust frontend written in Rust, and proposed Rune
(`https://github.com/anomalyco/rune`, MIT) — a framework whose web target
renders one canvas through WebGPU rather than the DOM. Rune publishes its own
limits: no WebGL fallback, no native audio/video or networking layer, and
"iPhone/Safari behaviour … still need device verification". Before committing to
a port, S7 measured whether that target can carry a video meeting UI. The
TypeScript shell stays on `main` throughout.

## Decision

**NO-GO on Rune's WebGPU canvas as *the* frontend.** Do not port the UI to it.
The canvas approach is admissible only as a *hybrid* (Rust-drawn chrome + DOM
for the parts that must be DOM), and that hybrid is strictly worse than a
DOM-based Rust framework, so it is not recommended either.

The frontend therefore stays **HTML/CSS from the four prototypes plus the thin
TypeScript layer** (ADR-0013, amended 2026-11-19). **Leptos CSR** is recorded as
the *candidate* for a future Rust frontend — it is the measured alternative that
keeps the native DOM and our gates — but it is not adopted: a promise, not a
port. No port of either kind is started here.

## Evidence (each number is from the S7 probe)

1. **Size.** The spike wasm is **2,491,178 B gzip** (6,915,010 B raw), against a
   **150 KB gzip ceiling** and a shipped shell of **19.8 KB gzip** — ~16.6× and
   ~126× over. Built `opt-level=s`, `LTO=thin`, `codegen-units=1`,
   `strip=debuginfo`; `wasm-opt -Oz` untested and would not close the gap.
2. **It is not really a canvas-only UI.** Rune creates a hidden **textarea**, a
   **password input**, a second canvas and a **`div[data-rune-a11y]` semantic
   mirror** beside the canvas; our hybrid adds a DOM `<video>`. Text input,
   accessibility and video — the parts that make it a *meeting* UI — are DOM.
3. **The phone targets are the weak spot.** The QR flow exists to bring phones
   into a meeting. WebKit (the closest automated Safari proxy) exposes **no
   WebGPU adapter** here and the canvas renders **blank** with an
   `OffscreenCanvas` error and a wasm trap. iOS Safari and Android Chrome are
   UNVERIFIED. Rune has no WebGL fallback, so this is not a degraded-but-usable
   path — it is no path.
4. **Accessibility is a generated mirror, not authored structure.** Rune's
   mirror works (the tree carries textbox/button/static-text roles), but axe on
   it returns 2 moderate violations (`meta-viewport`, `region`) and a serious
   `color-contrast` incomplete, i.e. it is *near* our 0-violation state but not
   there, and the structure is not ours to write.
5. **Cost.** Welcome+share on Rune was **1,401** lines of Rust (including a
   hand-written QR encoder) vs **289** lines of TypeScript plus markup/CSS for
   the same behaviour, ~5× more, much of it re-doing what the DOM does.
6. **Maturity.** The pinned upstream is ~4 weeks old (2,523 commits in 28 days),
   ~17 contributors, concentrated in one or two author identities — its WASM
   path is being rebuilt as fast as it is used, under the entire UI.
7. **The alternative is measured, not asserted.** The same welcome form in a
   DOM-based Rust framework, built with the identical release profile *and* the
   same `--remove-name-section` step Rune's builder uses: **Leptos 0.8 CSR =
   45,197 B gzip** (0.30× the ceiling, 101 lines) and **Dioxus 0.7 = 200,005 B
   gzip** (1.33×, 97 lines). Both mount, behave and return **axe 0 violations
   with no mirror and no `color-contrast` incomplete** in the `alt-smoke.mjs`
   run — because they are the real DOM.

Against this, two things genuinely worked and are worth recording: idle is
on-demand (**0 rAF / 0 GPU submits over 1 s**), and a hybrid DOM video overlay
aligned to Rune's rectangle is **pixel-exact once re-driven** (≤0.01 px across
five viewports). A WebGPU adapter was **hardware** (Intel gen-12lp), and
Firefox also reports one, so the negative result is not a software-renderer
artefact.

## Alternatives considered / rejected

| Alternative | Why not (or why noted) |
|---|---|
| **GO — port the UI to Rune as-is** | 2.49 MB gzip and a blank canvas on WebKit, for a phone-targeted flow; re-does text/input/a11y in a framework trying to remove the DOM. |
| **HYBRID — Rune chrome + DOM video/input/a11y** | Admissible in principle and measured to align, but it keeps the whole Rune wasm *and* re-adds the DOM for input, accessibility and video, with a second render pipeline to keep in sync. Strictly more machinery than a DOM framework for the same result. |
| **DOM-based Rust framework (Leptos CSR / Dioxus web)** | **Not adopted — recorded as the candidate for a later Rust frontend.** Measured: Leptos CSR = **45 KB gzip** (0.30× the 150 KB ceiling, 101 lines for the welcome form), Dioxus = **200 KB gzip** (1.33×); both return **axe 0 violations** on the real DOM. Keeps CSS, the accessibility tree and the Playwright/axe gates. Adopting it would need its own full-app measurement and the operator's approval. |
| **HTML/CSS + thin TypeScript (ADR-0013)** | **The current decision** (backend Rust; frontend the prototypes' HTML/CSS with the thin TypeScript layer). It ships today at 19.8 KB gzip and passes every gate; it is what stays on `main`. |

## Consequences

**With this decision.** The HTML/CSS + thin TypeScript UI stays; the S7 spike is
archived and its Rune dependency is removed, so nothing in the tree can fetch
the Rune repository. We keep a measured reason to decline future "rewrite the UI
in a GPU canvas" proposals. Leptos CSR remains the documented candidate if the
operator later chooses a Rust frontend, where our existing gates keep working.

**Costs / risks.** A DOM-based Rust framework still costs a framework
dependency and a build step we do not have today; its size and effort must be
measured the same way (S2b/ADR-0013 methodology) before a port, and the port
itself needs the operator's explicit approval.

## Revisit triggers

1. Rune (or a successor) ships a **WebGL/WASM fallback** and a **hardware WebGPU**
   story on mobile Safari *and* Android, verified on devices.
2. Rune's web payload drops to the **tens-to-low-hundreds of KB gzip** range, or
   a per-app tree-shaking story exists that reaches it.
3. Rune's accessibility mirror is **authored from our declarations** (landmarks,
   descriptions, contrast) such that axe returns 0 violations without a
   hand-written bridge.
4. The operator explicitly chooses the **hybrid** knowing the sync cost, after
   the DOM-framework numbers are in.
