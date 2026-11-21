# S2 — UI cost: Rust/WASM vs plain JS, plus the real-browser simulcast gate

**Spike status: COMPLETE.** Both halves ran in real Chrome with measured
verdicts. Throwaway code in `spikes/s2-ui/` and `spikes/s5-simulcast/`; nothing
here is product code.

## Question

Phase 1's UI layer is the one place the "Rust everywhere" rule could cost more
than it buys. Two things needed measuring before the architecture commits:

1. **S2a (folded in from S5's open item #1):** does simulcast really work with
   a *real* Chrome encoder and decoder — two actual rids, a mid-stream rid
   switch in both directions, and PLI-driven keyframes — not the synthetic
   publisher S5 used?
2. **S2b:** what does Rust→WASM actually cost for the DOM-heavy part of a UI
   (the participant gallery), against plain JS doing byte-identical work?

## S2a — real-browser simulcast: PASS

Harness: `spikes/s5-simulcast/browser-simulcast.ps1` (SFU in WSL2, two real
headless Chrome instances on the Windows side, verdict derived only from
browser-reported `getStats` counters).

Measured, `-SegmentSeconds 10`:

- Publisher: real `RTCRtpSender` H.264, **2 simulcast rids (`q`, `h`)**, both
  active for the whole run: `q` ≈ 616 frames / 0.42 MB, `h` ≈ 612 frames /
  2.9 MB (≈ 7:1 bitrate ratio between the layers, as designed).
- SFU: `keyframe_requests=3, switches=3`, forwarding skips attributed to
  layer/rid filtering (`skips_other_layer=550`) — i.e. rid-scoped PLI and
  per-rid forward rules work, not just "some frames flowed".
- Subscriber: real Chrome decoder, H.264, `frames 1 → 537`, `keyFrames 1 → 3`.
- **Mid-stream down-switch (`h` → `q`) and up-switch (`q` → `h`)**: each forced
  switch produced a decoded keyframe within 0–1 s (`keyFrames 1→2` at the first
  switch, `2→3` at the second). Longest decode stall across the run: **0 s**
  (`freezeCount=1`, total frozen 0.38 ms, 0 dropped, 0 lost).

This is the evidence S5 lacked: PLI → keyframe → decode-resume works with a
real browser on both ends, including an *upgrade* mid-stream. S5's verdict and
ADR-0010 stand unchanged; this closes their only open item.

One harness lesson worth keeping: a `pkill -f` pattern matched the wrapper
shell itself, leaving a stale SFU serving a later run. The harness now uses a
`[s]`-bracketed pattern and refuses to start unless `/stats` reports a fresh
uptime — "no PASS without a real run" applies to the harness too.

## S2b — UI cost: WASM loses to plain JS on every axis measured

Harness: `spikes/s2-ui/`. One gallery state machine (speaker ring rotation,
mute/hand toggles, per-tile quality class + bitrate text), implemented twice
with the same write-only-on-change discipline:

- `src/lib.rs` — Rust → `wasm32-unknown-unknown`, DOM via `web-sys`
- `spikes/s2-ui/web/gallery.js` — plain JS, same tile model, same update rule

The page drives one implementation per load through an identical `setTimeout`
tick chain in real headless Chrome and posts `performance.now()` timings plus
`longtask` counts. **The identical-work guarantee is checkable**: both sides
count their DOM writes and the numbers must match.

Results (100 tiles @ 100 ms, and 500 tiles @ 16 ms ≈ 60 fps; 300/600 ticks):

| Metric | wasm/web-sys | plain JS | ratio |
|---|---|---|---|
| tick p50 (100 tiles) | 0.50 ms | 0.40 ms | 1.25× |
| tick p95 (100 tiles) | 0.90 ms | 0.70 ms | 1.29× |
| tick p50 (500 tiles) | 0.80 ms | 0.50 ms | 1.60× |
| tick p95 (500 tiles) | 1.10 ms | 0.70 ms | 1.57× |
| init (fetch+compile+build) | 21–26 ms | 10–17 ms | ~1.5–2.5× |
| payload | 45 KiB wasm + 13.5 KiB glue | 0 (in-bundle) | +45 KiB |
| linear memory | 1.1 MiB (18 pages) | — | — |
| long tasks (>50 ms) | 0 | 0 | = |
| DOM writes (correctness) | 60 779 / 601 499 | identical | ✓ |

Readings:

- **WASM is 1.25–1.6× slower per tick, not faster.** The gallery's work is
  thousands of tiny DOM calls per tick; each `web-sys` call pays the
  JS↔wasm boundary, and DOM work itself is not compute-bound, so Rust's
  advantage never shows up. The gap *widens* with tile count (1.25× → 1.6×).
- Absolute numbers are small at both scales (p95 ≤ 1.1 ms, zero long tasks) —
  the DOM work is not the UI's bottleneck at 100–500 tiles either way. But
  where there is no win, there is no justification for the cost.
- The cost side is real: +45 KiB payload, ~2× init, a second memory space, and
  a build toolchain (wasm-bindgen CLI version pinning, BigInt boundary rules)
  for the UI's most-churned layer.

**Verdict: the thin TypeScript UI layer is justified — taken.** The measured
direction is unambiguous: Rust loses this specific fight. Phase 1's UI shell
(TypeScript, native DOM, no framework yet) is architecture, not a compromise;
the Rust side owns media, SFU, and control protocol (where S1/S5 *did* show
Rust wins). If a hot, compute-bound UI kernel ever appears (e.g. video
processing on a canvas), it can be a Rust→WASM module *inside* the TS shell —
measured then, promoted only if the numbers say so.

## Honesty notes

- S2a's subscriber "did not report" failure on the first run was a PowerShell
  `$sub` variable collision in the harness verdict code, not a media problem;
  the second run failed because of the stale-SFU bug described above. The
  reported PASS is from the third, guarded run, which is why the harness now
  checks SFU freshness itself.
- S2b timings are from one headless Chrome on this laptop (Ryzen-class
  Windows host), `performance.memory` where available; run-to-run variance was
  ±0.1 ms on p50s. Ratios, not absolutes, are the claim. `longtask` observer
  worked in both runs (0 >50 ms tasks on either side — neither runtime
  jank-prone at these sizes).
- The JS side's `performance.memory` (used-JS-heap) numbers are
  Chromium-only and include V8 overhead that is not comparable to wasm linear
  memory; that column is context, not a verdict.
- "Compressed-on-wire" caveat: the 45 KiB wasm is raw; over HTTPS it would
  compress to roughly 15–20 KiB. Even so the direction (wasm adds bytes and
  init latency, buys nothing here) is unchanged.

## Files

- `spikes/s5-simulcast/browser-simulcast.ps1` — real-browser gate (S2a)
- `spikes/s2-ui/` — Cargo.toml, src/lib.rs (wasm), spikes/s2-ui/web/gallery.js (js twin),
  spikes/s2-ui/web/index.html (harness page), serve.py, build.sh, run.ps1 (S2b)
