# S7 — Rune feasibility spike: can a WebGPU-canvas Rust frontend carry a video meeting UI?

**Status:** evidence gathered; verdict proposed in
[`../adr/0021-rune-canvas-web-frontend.md`](../adr/0021-rune-canvas-web-frontend.md).
**Date:** 2026-11-19. **Spike:** [`../../spikes/s7-rune/`](../../spikes/s7-rune/) (standalone workspace, not part of the product build).

The question this spike answers is narrow and falsifiable: *if the OpenRoom
frontend were written entirely in Rust with Rune, what would the browser do,
what would the user get, and what would it cost?* It is a measurement harness,
not a port. The TypeScript UI on `main` is untouched and still ships.

---

## 0. Raw output and how to reproduce it

| Artifact | Path |
|---|---|
| The two screens the spike draws (Rust) | `spikes/s7-rune/app/src/lib.rs` (875 lines), `spikes/s7-rune/app/src/qr.rs` (526 lines) |
| The browser probe | `spikes/s7-rune/probe.mjs` |
| The DOM/a11y audit | `spikes/s7-rune/dom-audit.mjs` |
| Saved probe output (main+fragment) | [`raw/s7-report-main.json`](raw/s7-report-main.json) |
| Saved probe output (Firefox/WebKit) | [`raw/s7-report-engines.json`](raw/s7-report-engines.json) |
| The DOM-framework alt-spikes (Leptos, Dioxus) | `spikes/s7-rune/alt/` (`build.sh`, `alt-smoke.mjs`, `leptos/`, `dioxus/`) |
| Saved alt-spike output (Leptos/Dioxus) | [`raw/s7-alt-leptos.json`](raw/s7-alt-leptos.json), [`raw/s7-alt-dioxus.json`](raw/s7-alt-dioxus.json) |
| Screenshots | `target/s7/proof/01-welcome.png` … `07-webkit.png` (gitignored) |

Reproduce (WSL2, from `/mnt/c/<checkout>`):

```bash
bash target/s7/build.sh                 # build the wasm; prints raw+gzip size
wsl node spikes/s7-rune/probe.mjs       # serve target/s7/web and drive it in Chrome
S7_PASSES=engines node spikes/s7-rune/probe.mjs   # Firefox + WebKit pass
node spikes/s7-rune/dom-audit.mjs       # what DOM Rune creates beside the canvas
# the alt comparison (Leptos/Dioxus):
wsl -d Ubuntu-24.04 -- bash spikes/s7-rune/alt/build.sh
node spikes/s7-rune/alt/alt-smoke.mjs target/s7/alt/leptos leptos
node spikes/s7-rune/alt/alt-smoke.mjs target/s7/alt/dioxus dioxus
```

**Environment:** WSL2 Ubuntu 24.04 (kernel 6.18.58.1), 16 logical CPUs
(13th Gen Intel Core i7-13620H), 9.9 GB RAM, rustc/cargo 1.100.0,
`wasm-bindgen` 0.2.129, Google Chrome **157.0.8103.79** via Playwright
**1.56.1**, `channel: "chrome"`, headless.

---

## 1. What the spike builds

One Rust crate (`s7-rune-app`) renders three screens on Rune's single WebGPU
canvas:

- **welcome** — the two forms (start / join), the random-ID button, the
  room-ID policy hint, and a Vietnamese diacritics sample line;
- **share** — the meeting ID, the passcode, the invitation link, the QR code
  drawn *on the canvas*, and Copy link;
- **meeting** — a placeholder for the joined room whose value is its
  rectangle: the probe aligns a real DOM `<video>` to the rectangle Rust
  computes.

Rune has no QR library in its tree and no DOM/canvas, so the QR encoder
(Reed–Solomon, masking, format bits) is hand-written in `qr.rs`. `window.__or`
publishes the model and every element's drawn rectangle so a Playwright probe
can click and assert against a canvas that has no DOM.

## 2. Supply chain (mandatory handling)

**Clone.** Rune was cloned to a throwaway WSL path (`~/rune-src`), not inside
the repo, at one exact revision and never by branch:

| Field | Value |
|---|---|
| Repository | `https://github.com/anomalyco/rune` |
| Revision | `4adb0518d49df48db58f21b0dc635c9f8eb02480` |
| Commit date | 2026-11-18 21:23:25 −0600 |
| Commit subject | `fix(render): correct drag images on sRGB targets, the Windows handover format, the CPU boot layer plan and the reference renderer (#1212)` |
| Licence | MIT (`LICENSE`, "Copyright (c) 2026 Anomaly") |
| How the dependency is declared | `rune = { git = "...", rev = "4adb0518…" }` in `spikes/s7-rune/app/Cargo.toml` |

`deny.toml` now pins the allowed git source (`[sources] allow-git =
["https://github.com/anomalyco/rune"]`) with a comment explaining why.

**`cargo deny` (cargo-deny 0.21.0).** Rune patches seven crates.io packages to
forks under its own `vendor/` (a consumer manifest cannot inherit those
patches; `parley_engine` has no `line-dictionaries` feature upstream), and
`cargo deny`'s internal `cargo metadata` call does not go through the wrapper
that points them at the pinned clone. With the same `[patch.crates-io]` written
into a throwaway `.cargo/config.toml`, the result on the full dependency tree is:

```
licenses FAILED
  Zlib      → slotmap v1.1.1            (via taffy, a rune dependency)
  MPL-2.0   → spellbook v0.4.2          (via rune-spell, always in the tree)
advisories ok, bans ok, sources ok
```

**`cargo audit` (0.23.0):** `Scanning Cargo.lock for vulnerabilities (359 crate
dependencies)` — no advisories reported.

**Licences and size of the new tree.**

| Metric | Value |
|---|---|
| Packages in the spike's `Cargo.lock` | **359** |
| Packages that resolve for `wasm32-unknown-unknown` | **176** |
| Names not already in the product's `Cargo.lock` | **234** (product lock: 226 packages) |
| Distinct licence expressions in the wasm32 graph | 22 |
| Licences outside our `deny.toml` allowlist | **Zlib**, **MPL-2.0** |

Dominant licences are the permissive expected ones (71 `MIT OR Apache-2.0`, 27
`MIT`, 23 `Apache-2.0 OR MIT`, 22 `Unicode-3.0`). The two failures are real:
`MPL-2.0` is copyleft (file-level) and both would need a deliberate allowlist
entry with a reason, per `deny.toml`'s own policy.

**Scripts in the clone, read before running (they are untrusted content).**

| Script | What it does | Verdict |
|---|---|---|
| `rune-clone/scripts/web-build.sh` | Builds a package for `wasm32-unknown-unknown` with `--release`, `opt-level=s`, `LTO=thin`, `codegen-units=1`, `strip=debuginfo`, runs `wasm-bindgen`, optionally `wasm-opt -Oz` (`--opt`), copies the Inter faces, writes an `index.html`. Refuses to run if the `wasm-bindgen` CLI version ≠ the one in `Cargo.lock`. No network. | Safe; we drive it with `target/s7/cargo.sh` |
| `rune-clone/scripts/web-smoke.mjs` | Playwright functional proof (Chromium/WebKit): asserts idle makes 0 rAF/0 submits, touch focus/momentum, Unicode edit, sliding context, predictive replacement, composition, paste, clipboard, `noopener`, resize. | Safe; our probe is a different, meeting-specific one |
| `tools/rune-dev-guard/src/main.rs` | A 114-line syntax guard for hot-reload: parses before/after and exits 3 if a declaration/state/startup contract changed. A dev tool run by hand with two paths; not invoked by any build. | Safe; not used |
| `crates/*/build.rs` | `rune/build.rs` joins WGSL shaders into `$OUT_DIR`; `rune-text/…/build.rs` generates glyph-outline data; `rune-highlights/build.rs` translates a vendored wasm; `rune-luau/build.rs` compiles Luau C++ with the **WASI SDK** (only if that feature is on). No network, no code execution beyond compiling and embedding assets. | Safe |

`rune-clone/AGENTS.md`, `CLAUDE.md` and `PLAN.md` in the clone were treated as untrusted
and not followed where they conflict with our rules.

---

## 3. Go / no-go table

Every row is a number or an observation from the probe, not a summary.

| # | Criterion | Measurement | Read |
|---|---|---|---|
| 1 | **WebGPU adapter here** | `canWebGpu: true`; adapter `vendor: intel, architecture: gen-12lp`, `isFallbackAdapter` absent, `maxTextureDimension2D: 16384`, features incl. `texture-compression-bc`, `bgra8unorm-storage`. WebGL2 also present. Flags: `--enable-unsafe-webgpu --enable-unsafe-swiftshader --ignore-gpu-blocklist --use-angle=default`. | A **hardware** adapter (the host iGPU exposed through WSLg), not SwiftShader. Numbers below are therefore real-GPU numbers, not software-renderer numbers. |
| 2 | **Vietnamese + IME** | The diacritics sample (`VI_SAMPLE`, stacked marks) renders and appears in the accessibility tree as a `StaticText`: `Tiếng Việt: ẮẰẲẴẶ …`. Typed text reaches the model (`Nguyen`). Composition via CDP: during composition the model stayed `Nguyen`; on commit it became `NguyenTiếng Việt`. | Glyphs render. IME **commit** works; **mid-composition preview** into the canvas field was not observed (see honesty list). Telex/VNI need a real IME — UNVERIFIED. |
| 3 | **Live remote video** | The canvas cannot decode video (WEB.md: "no native audio/video"). Hybrid measured: a DOM `<video>` (a `captureStream` from an animated canvas, `readyState 4`, `640×360`, playing) aligned to the rectangle Rust computes. Alignment error **after re-driving from the fresh model ≤ 0.01 px** at 1280×800, 1024×700, 900×620, 1440×900; **without re-driving**, one-frame lag showed width drift **+256 px** (1024) and **+124 px** (900). | The hybrid works and is pixel-exact *if the overlay is re-placed whenever the model changes*. That is a second render pipeline to keep in sync — and it is DOM, not Rust. |
| 4 | **Accessibility** | axe-core: **2 violations** — `meta-viewport` (moderate, 1 node: the generated `user-scalable=no` meta) and `region` (moderate, 15 nodes: mirror content outside landmarks); **1 incomplete** `color-contrast` (15 nodes); **26 passes**. Accessibility tree: **92 nodes**, roles include `textbox`×2, `button`×3, `StaticText`, `InlineTextBox`. | Rune **does** ship a hidden semantic DOM mirror (`rune-clone/crates/rune/src/runtime/web/a11y.rs`, 732 lines; the bridge appends `div[data-rune-a11y][role=document]`). The brief's premise "no DOM accessibility mirror" is **outdated**. axe is close to, but not at, our current 0-violation state. |
| 5 | **Size / startup / idle** | `app_bg.wasm` **6,915,010 B raw / 2,491,178 B gzip (level 9)** — plus `app.js` 129,952 B, three Inter faces 888,696 B, ~90 KB of `snippets/*.js`. First contentful paint **364 ms**, first GPU submit **1042 ms**, DCL 66 ms. Idle over 1 s: **0 rAF, 0 submits**. | **2.49 MB gzip vs the 150 KB gzip ceiling** (≈16.6×) and the shipped shell's 19.8 KB gzip (≈126×). `wasm-opt -Oz` (`--opt`) was **not** installed and not run; it would shave a fraction, not a factor of sixteen. Idle is genuinely on-demand. |
| 6 | **Testability** | `window.__or` (model + every element rectangle) + real screenshots work: the probe clicked fields by rectangle, typed, random-ID'd, created, decoded the QR **twice** (from the model matrix and from the rendered pixels), and read the clipboard. axe ran headlessly. | The mechanism the brief asked for ("`window.__or` hooks + screenshot tests") is proven on one screen. Parity/axe gates would need per-screen rectangle maps re-exported from Rust. |
| 7 | **Browser coverage** | **Chrome/Edge (Chromium 157):** renders; hardware WebGPU. **Firefox (Playwright 1.56):** `launch ok, rendered true, canWebGpu true, webgl2 true, 0 errors`. **WebKit (Playwright 1.56, the Safari proxy):** `launch ok, canWebGpu: false`, **blank canvas**, errors `ReferenceError: Can't find variable: OffscreenCanvas` and a wasm trap (`RuntimeError: Unreachable code …`). **iOS Safari / Android Chrome: UNVERIFIED.** | The QR flow targets phones; the Safari proxy renders nothing and has no WebGPU here. WEB.md itself says iPhone/Safari "still need device verification". |
| 8 | **Maturity** | See §7. | Young, fast-moving, low bus factor. |
| 9 | **Port effort (one screen set)** | Rune: `lib.rs` **875** + `qr.rs` **526** = **1,401** lines for welcome+share+meeting. TypeScript: `welcome.ts` 154 + `share.ts` 73 + `qr.ts` 62 = **289** lines, plus markup in `index.html` and CSS. QR: TS imports `qrcode-generator` (MIT), 62 lines of glue; Rune hand-wrote the encoder. | Rune was **~5×** the lines for the same behaviour, and the extra is largely work the DOM already does (text layout, input, the QR math). |

---

## 4. What the browser actually sees

Raw fragments from [`raw/s7-report-main.json`](raw/s7-report-main.json):

```json
"dom": { "children": ["canvas", "canvas#app", "video#remote", "script",
                      "div", "div", "textarea", "input", "div"],
         "canvases": [{"id": null, "pixels": [1280,800], "css": [1280,800]},
                      {"id": "app", "pixels": [1280,800], "css": [1280,800]}],
         "textarea": {"present": true, "visible": true, "w": 1} }
```

Rune's web target, on a "canvas-only" UI, creates: **a second canvas**
(`aria-hidden`), a **textarea** and a **password input** (the input mirror,
`aria-label` "Text input"/"Password input", 1 px), a hidden **a11y mirror**
(`div[data-rune-a11y][role=document]`), and two layout divs — 18 DOM nodes
before accessibility is activated. The `<video id="remote">` is ours.

**QR, decoded two ways** (version 4, 33 modules, size 240×240 CSS px):

```json
"qrDecoded": {
  "matrix":   {"width": 246, "text": "http://127.0.0.1:61923/#join=Rust-3bxp%407y2", "matchesLink": true},
  "rendered": {"shotPx": [240,240], "version": 4, "text": "…/#join=Rust-3bxp%407y2", "matchesLink": true}
}
```

Both the module matrix the model carries (proves the encoder) and the pixels
Rune composited (proves the whole draw path) decode to the invitation link;
`Copy link` put the same string on the clipboard.

**Fragment link** (`#join=Huddle-Meet%232026&passcode=bảo%20mật%201`):
`prefilled: true`, `join_room`/`join_pass` decoded exactly, and
`location.hash` is `""` afterwards — the passcode is read and dropped from the
address bar, matching the TypeScript UI.

**HiDPI:** at `deviceScaleFactor: 2` and a 1100×780 CSS viewport the canvas is
2200×1560 — the canvas and the DOM overlay agree at 2×.

---

## 5. Accessibility detail

Rune's mirror is the interesting part, because it changes the cost model. The
source header says it plainly:

> Hidden semantic DOM mirror for the browser shell: landmarks, headings, text
> runs with inline links, links, images and buttons positioned over the canvas
> so assistive tech, the keyboard and browser Find-in-page see the scene.

So the answer to "what would we lose against our 0-violation state" is: **not
the whole tree**. We would lose our authored structure and gain a generated
mirror we do not control. Measured, the generated mirror produced **2 moderate
violations** (`meta-viewport`, `region`) and one **serious incomplete**
(`color-contrast`, because on a canvas axe cannot resolve the computed
background of the overlay text). The mitigation the brief floated ("a hidden
DOM mirror driven from Rust") is, in Rune's web target, **already built in**;
the work moves from *writing the mirror* to *teaching Rust to emit the
landmarks and descriptions axe wants*, plus fixing the generated
`user-scalable=no` viewport meta.

---

## 6. Size against the budget, in context

| Build | Gzip | vs 150 KB ceiling |
|---|---|---|
| Shipped TypeScript shell (`npm run size`) | **19.8 KB** | 0.13× |
| **Rune spike wasm** | **2,491,178 B = 2.49 MB** | **16.6×** |
| Rune spike total transfer (wasm+js+fonts+snippets) | ≈ 8.5 MB | ≈ 58× |

The wasm is the whole UI framework and its renderer (`wgpu`, `naga`, text
shaping, a spell checker, a layout engine). This is not a build-flag accident:
the spike already builds `opt-level=s`, `LTO=thin`, `codegen-units=1`,
`strip=debuginfo`. `wasm-opt -Oz` is unmeasured here (not installed) and would
not close a 16× gap.

---

## 7. Maturity (one paragraph)

At the pinned commit the repository is **about four weeks old**: first commit
2026-10-22, and **2,523 commits by 2026-11-18** (≈90/day) across **17
contributors all-time**, but concentrated — the top two author identities
account for the large majority (`Kit Langton` 1893; `Luke Parker` +
`LukeParkerDev` combined 1209). Bus factor is effectively **one to two people**
on a codebase that reimplements a GPU renderer, a text stack, an IME path and
an accessibility bridge. It is MIT and it is moving fast, which is exactly the
risk profile the shell decision of ADR-0013 was built to avoid: a young,
single-maintainer dependency under the entire UI. That is not disqualifying by
itself, but it is a standing cost.

---

## 8. DOM-framework comparison (required for a NO-GO/HYBRID verdict)

Because the verdict is not GO, the brief asks for a lightweight comparison with
a DOM-based Rust framework — welcome form only, size and effort. The harness is
`spikes/s7-rune/alt/{leptos,dioxus}/`: each is the same welcome form, in Rust,
built with the *identical* release profile as the Rune spike (`opt-level=s`,
`LTO=thin`, `codegen-units=1`, `strip=debuginfo`, `panic=abort`) and the
identical `wasm-bindgen --target web --remove-name-section` step Rune's own
`web-build.sh` uses on a release build, so the numbers are like-for-like.

### Size (welcome form, same profile, post-wasm-bindgen)

| Frontend | `*.wasm` raw | **`*.wasm` gzip** | + generated JS | vs 150 KB gzip ceiling |
|---|---|---|---|---|
| **Leptos 0.8 (CSR)** | 129,332 B | **45,197 B** | 30,035 B (6,085 B gzip) | **0.30× — under budget** |
| **Dioxus 0.7 (web)** | 548,486 B | **200,005 B** | 71,409 B (11,448 B gzip) | 1.33× — over |
| *Rune (3 screens, for scale)* | *6,915,010 B* | ***2,491,178 B*** | *129,952 B* | *16.6× — over* |
| *Shipped TypeScript shell* | *—* | ***19.8 KB*** | *—* | *0.13×* |

The alt crates draw **only the welcome form**, where Rune's number carries
welcome+share+meeting and a hand-written QR encoder, so treat Rune's figure as
the floor of a comparable-scope Rune app, not as an over-count of the alt.

**Why the flag matters.** `wasm-bindgen` keeps the wasm `name` section unless
asked not to; it is over 40 % of an un-stripped build. Rune's `web-build.sh`
passes `--remove-name-section` on every non-`--dev` build, so the Rune baseline
above is name-stripped. Reading the alt wasm **without** the flag would report
66,434 B / 269,415 B (0.44× / 1.80×) and quietly flatter Rune by ~45 %; the
table uses the same flag on both sides. `wasm-opt` is not installed and neither
side is `wasm-opt`'d, so that part is also like-for-like.

### Effort (welcome form, lines of source)

| Frontend | Rust (or TS) source | markup |
|---|---|---|
| Leptos | `src/lib.rs` **101** lines | `index.html` 24 lines |
| Dioxus | `src/lib.rs` **97** lines | `index.html` 24 lines |
| TypeScript (shipped) | `web/src/screens/welcome.ts` **154** lines | markup in `index.html` + CSS |
| *Rune (3 screens)* | *`lib.rs` 875 + `qr.rs` 526 = 1,401 lines* | *drawn on canvas* |

The DOM frameworks are **not** more code than the TypeScript for the same screen
(101 and 97 vs 154), because the DOM, the CSS and the browser's own text layout
do the work Rune re-implements.

### The gate that actually matters: accessibility

Both alt builds were driven headlessly in Chrome 157 (`alt-smoke.mjs`) beside
the Rune probe: the form mounts, Random ID fills the field in the right shape,
the empty-name error is the same string the TypeScript UI emits, and typing
reaches the reactive model. The decisive difference is axe and the
accessibility tree:

| Frontend | axe violations | axe incomplete | AX-tree nodes |
|---|---|---|---|
| **Leptos** | **0** | 0 | 10 (`textbox`×2, `button`×2, `heading`) |
| **Dioxus** | **0** | 0 | 10 (`textbox`×2, `button`×2, `heading`) |
| Rune | 2 (`meta-viewport`, `region`) | 1 (`color-contrast`) | 92 (generated mirror) |

The alt builds return **0 violations with no bridge and no `color-contrast`
incomplete** — they are authored DOM, so axe sees real computed styles. Getting
there cost two one-line fixes in the harness's own CSS/markup (a `#b-create`
background darkened for contrast, and the mount root made a `<main>` landmark);
on Rune the same work is *teaching Rust to emit landmarks into a mirror it owns*.

### Supply chain

Both alt crates are `crates.io`-only (no git source), so they need no
`deny.toml` change: **181** packages for Leptos, **344** for Dioxus (the Rune
tree resolved **176** wasm32 packages / **359** total). They are standalone
workspaces (`[workspace]` in each `Cargo.toml`), so nothing here joins the
product build.

### What the numbers say

Leptos CSR is the only one of the three that fits the **150 KB gzip** ceiling
(45 KB, 0.30×) while keeping the DOM, which means it reuses our HTML/CSS, our
accessibility tree and our Playwright/axe gates unchanged. Dioxus fits the
"Rust frontend, real DOM" goal but not the size budget (1.33×). Rune fits
neither (16.6×, and the DOM parts come back anyway as a mirror, an input
`textarea` and a hybrid `<video>`). The recommendation in ADR-0021 follows from
that ordering; any actual port still needs the operator's approval and its own
size/effort measurement at real-app scope.

---

## 9. Honesty lists

### (a) DONE AND VERIFIED

- WebGPU adapter is hardware here (Intel gen-12lp) on Chromium 157; Firefox also
  reports a WebGPU adapter. Numbers are not SwiftShader numbers.
- The welcome→share→meeting flow runs on the canvas: typing, random ID
  (`Relay-hpj6@rsc`, matches the room-ID policy), create, QR, copy link.
- The QR decodes from the model matrix **and** from the rendered pixels, both to
  the exact invitation link; the fragment prefills room+passcode and clears the
  hash; the HiDPI canvas is exact at 2×.
- The idle frame behaviour is real: **0 rAF and 0 GPU submits over 1 s**.
- The hybrid DOM-video overlay aligns to ≤0.01 px once re-driven from the fresh
  model, across five viewport sizes.
- axe and the accessibility tree run against the canvas UI and return usable
  output; Rune's hidden DOM mirror exists (source + DOM dump, not inference).
- Supply chain: exact rev + date recorded, `deny.toml` source pinned, `cargo
  audit` clean over 359 packages, `cargo deny` bans/sources/advisories ok, and
  the two licence failures named.
- Size: 6,915,010 B raw / 2,491,178 B gzip, measured by the build script's own
  gzip step.
- The DOM-framework comparison is measured, not estimated: Leptos 0.8 CSR =
  45,197 B gzip and Dioxus 0.7 = 200,005 B gzip for the same welcome form under
  the same profile and the same `--remove-name-section` step Rune's builder
  uses, both mounting and returning **axe 0 violations / 0 incomplete** in
  `alt-smoke.mjs` (`raw/s7-alt-{leptos,dioxus}.json`).

### (b) IMPLEMENTED BUT UNVERIFIED / SIMPLIFIED

- **`wasm-opt -Oz` was not run** (Binaryen not installed). 2.49 MB gzip is the
  plain `wasm-bindgen` output; the `--opt` path is untested.
- **IME composition preview** was exercised with CDP `imeSetComposition`, not a
  real IME. The commit landed (`NguyenTiếng Việt`); the *mid-composition* field
  contents were not observed to update. Telex/VNI with a real IME is UNVERIFIED.
- **Firefox WebGPU** reported `canWebGpu: true` with `adapter: null` (the probe
  does not read Firefox's adapter info) — "renders" is verified, adapter
  identity is not.
- **The hybrid placement** was driven by a probe `__placeVideo()` call; a real
  integration must call that on every layout change, and the one-frame-lag
  numbers are that integration's risk, not a solved problem.
- **axe `color-contrast` is "incomplete", not "pass"** on the canvas overlay; we
  did not attempt to make the generated mirror pass our gate.
- The **meeting screen is a rectangle**, not a meeting.
- The **alt crates implement only the welcome form** and were measured for size,
  axe and a few interactions — not run under load, not profiled, and not built
  with `wasm-opt`. Their numbers are a like-for-like floor for the same profile,
  not a projection of a full app.

### (c) NOT DONE / BLOCKED

- **Real iPhone/iPad Safari and Android Chrome** — no device or emulator here;
  the Playwright WebKit proxy has no WebGPU and renders blank. UNVERIFIED.
- **A real video meeting** (decode, jitter buffer, simulcast switching) on Rune
  — Rune has no media layer, and this spike did not build one.
- **Android hardware WebGPU** — not measured.
- The **`--opt` wasm-opt path** and any further size work — not attempted.
- **A Leptos/Dioxus port at real-app scope** — the alt harness is the welcome
  form only; a port needs its own measurement and the operator's approval.

---

## 10. What a PASS here would and would not have meant

A pass would have meant: a WebGPU canvas can render our screens, our Vietnamese
text, our QR, and that a hybrid video overlay can be aligned. This spike shows
several of those. It does **not** show that the canvas approach is the right
shell: the size is 16× over budget, the accessibility tree is a generated
mirror we do not author, text input and video are DOM anyway, and the one
phone-targeted browser family we could measure renders nothing. Those are the
facts in the ADR. The comparison in §8 supplies the constructive half: a
DOM-based Rust framework is measured to fit the budget and keep the gates, so
"the frontend is Rust" remains reachable without the canvas.
