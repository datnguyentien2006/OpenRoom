# ADR-0025 — Opus in Rust, not libopus

**Status:** accepted (2026-11-20), implemented the same day in
`crates/openroom-client-media/src/audio.rs` and proven end to end against the SFU by
`crates/openroom-client-media/tests/receive.rs`.
**Decision owner:** operator model of the M2 milestone
([`../desktop-architecture.md`](../desktop-architecture.md) §4 names Opus decode
as M2 work).
**Relates to:** [0009](0009-media-codec.md) chooses the codec (Opus);
[0023](0023-native-desktop-client.md) sets the client's "our code is Rust"
posture and the native-dependency inventory this ADR keeps honest.

## Context

ADR-0009 fixes Opus as the meeting audio codec. M2 has to *decode* it. The
native-dependency inventory
([`../desktop-rust-inventory.md`](../desktop-rust-inventory.md)) listed the
expected dependency and its own caveat:

> `libopus` (via `audiopus`) | BSD-3 | … | no mature pure-Rust Opus decoder;
> re-check before linking | M2

Two facts force the re-check now rather than at link time:

- **Nothing on this machine provides libopus.** It is not installed, and `sudo`
  needs a password this session does not have, so a `pkg-config`-and-`apt`
  dependency is not a step the gate can run. The gate runs `cargo test` in WSL on
  a machine with no `libopus`, no `pkg-config` and no root.
- **The inventory's own rule is to re-check.** "No mature pure-Rust Opus decoder"
  was the M0 answer; it is a factual claim about the ecosystem, and the ecosystem
  moves.

## The re-check

`opus-pure` 0.2.3 (`license = "BSD-3-Clause"`, read from the crate's own
`Cargo.toml`) is a complete Opus implementation in Rust:

- Encoder *and* decoder for all three modes — SILK, CELT, hybrid — at 8, 12, 16,
  24 and 48 kHz, mono and stereo, at every one of the nine frame sizes.
- **No C, no `build.rs`, no FFI, no dependencies.** `[dependencies]` is empty.
  Adding it is one line in `Cargo.toml`; it cross-compiles wherever Rust does.
- Its own test suite holds it byte-exact against libopus 1.6.1 where the format
  allows, and measures it where it does not.
- It carries packet-loss concealment (decode an empty slice), in-band FEC, and
  the integer-PCM path with libopus's soft-clip.

The cost is decode speed: opus-pure's own measurements put its decode at
0.84–1.02× libopus's on the same machine and audio. That is the whole trade.

## Decision

**The client decodes Opus with `opus-pure`; `libopus`/`audiopus` is not linked.**

The reasoning is not that pure Rust is a virtue in itself — ADR-0023's rule is
"our *own* code is Rust", and `openh264` is C in the same crate. It is that
libopus is the one planned dependency whose *cost of shipping* is real and whose
*benefit* is a few percent of decode speed:

- A system library means a `pkg-config` step, a `-dev` package, and an entry in
  the native inventory that the M5 packaging review has to keep true — for every
  platform. `opus-pure` means none of that.
- The build rule this project already relies on is that the first iced build
  succeeded with no `-dev` packages and no `pkg-config`
  ([inventory §M0](../desktop-rust-inventory.md)). A `pkg-config`-required codec
  would be the first exception, and the exception would run before the audio
  path even works.
- The licence class is the same (BSD-3), so nothing about §"no GPL" changes.

`OpusPure` reports `DecodePath::Software` through the same trait as the video
decoder, so M2's gate — decode frames per software/hardware path — counts both.

## Consequences

- The inventory's `libopus` row moves from *planned* to *decided against*, with
  the re-check that closed it. The native table is one entry shorter than M2
  expected.
- The client's own decode-cost measurement (packets/s, CPU per stream at 50 pps)
  is **not done here**; it belongs with the M2 gate next to the H.264 numbers,
  and opus-pure's 0.84–1.02× claim is what will be checked, not assumed.
- In-band FEC — `decode_fec`, which reconstructs the *previous* packet from the
  next one's redundant copy — is available and not wired: the app must hold one
  packet of delay to use it. Concealment (empty slice) is wired today, which is
  the part that has no latency cost.
- A hardware or platform Opus path would be a new `AudioDecoder` impl and a new
  `DecodePath` count, not a change to this decision.
- **The decoder is proven conformant, not merely self-consistent.** The RFC 8251
  vectors pass 12/12, mono and stereo, against the official reference decodes
  (`scripts/opus-conformance.sh`; result in
  [`../perf/raw/opus-conformance-2026-11-23.txt`](../perf/raw/opus-conformance-2026-11-23.txt)).
  This matters because the receive path's own defect detector — the record mode's
  stage taps against an "offline reference" — uses this same decoder for the
  reference, so it cannot see a decoder bug. The vectors are what close that gap,
  and the check is cheap to re-run when the crate is upgraded.
