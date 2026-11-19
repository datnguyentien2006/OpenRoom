# ADR-0022 — QR encoding: the library, not a port of the spike's encoder

**Status:** accepted (2026-11-19)
**Decision owner:** operator (the S7 evidence supplied the comparison)
**Evidence:** [`../perf/s7-rune.md`](../perf/s7-rune.md) §testability and §port effort;
`web/e2e/share.spec.ts` (the decode test)
**Supersedes:** none. **Related:** [0021](0021-rune-canvas-web-frontend.md) (Rune NO-GO), [0013](0013-ui-shell-typescript-native-dom.md)

## Context

The share screen encodes the invite link into a QR canvas. The product does it
with `qrcode-generator` (MIT, Kazuhiko Arase): `web/src/qr.ts` is 62 lines of
glue that turns the encoder's module matrix into pixels, and the gate is a
**decode**, not a look — `web/e2e/share.spec.ts` renders the canvas to an
ImageData and decodes it with `jsqr` (Apache-2.0), asserting the payload.

The S7 spike could not use that library: Rune's web target has no DOM and no
canvas, so the spike hand-wrote a QR encoder in Rust — `spikes/s7-rune/app/src/qr.rs`,
**526 lines** of Reed-Solomon, masking and format bits. It works (the probe
decoded version 4, 33 modules, from both the model matrix and the rendered
pixels), and it is the single largest piece of code in the spike. Rune is now
NO-GO (ADR-0021), so the question is what happens to that encoder.

## Decision

**The product keeps `qrcode-generator`. The spike's encoder is not adopted.**

Reed-Solomon and masking are exactly the class of code that looks right and
scans wrong: a one-bit format error produces a pretty square that no phone
reads. A 526-line hand-written implementation is a maintenance liability in the
product for no gain the 62-line glue does not already give, and the 20 KB gzip
budget does not care either way. The dependency is one MIT package, already in
the lock and notices, and the decode test proves the output rather than the
implementation.

If a Rust frontend is ever adopted (Leptos or another DOM framework), its QR
path has two acceptable shapes and no third:

1. call `qrcode-generator` through the same interop the framework already needs, or
2. port `qr.rs` **and** run the same `jsqr` decode assertions against the rendered
   canvas — the spike's evidence is a reference, not a substitute for the gate.

## Consequences

- One runtime dependency (`qrcode-generator`) and one test-only dependency
  (`jsqr`); both are recorded in `THIRD-PARTY-NOTICES.md`.
- `spikes/s7-rune/app/src/qr.rs` stays in the excluded spike tree as the measured
  reference. It is not product code and is not built by the workspace.
- No change to the security property: the payload is the invite link, whose
  passcode lives in the URL fragment, so a screenshot of the QR does not put the
  passcode in a request log.