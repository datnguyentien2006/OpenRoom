//! S1 spike: a minimal but real SFU built on str0m.
//!
//! Scope is deliberately narrow: prove that a Rust SFU can (a) terminate real
//! browser WebRTC sessions, (b) receive media from one peer and forward the
//! same payloads to N peers, and (c) be measured honestly under load.
//!
//! Track model is a spike simplification, not a Phase 1 design:
//! every client offers the same ordered set of m-lines ("slots"). A slot is
//! identified by (kind, ordinal-within-kind), so slot k of the publisher maps
//! to slot k of every subscriber without any renegotiation. Real product code
//! needs explicit track ids and server-initiated offers (see docs/ADR plan).

pub mod peer;
pub mod sfu;