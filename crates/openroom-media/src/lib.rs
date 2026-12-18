//! openroom-media: the SFU, productised from the S1/S5 spikes.
//!
//! Layer position: an adapter under `app` (ADR-0011). The room/membership
//! policy lives in openroom-app; this crate owns UDP, DTLS/SRTP, RTP forwarding
//! and the layer policy measured in S5 (ADR-0009 for the codec, ADR-0010 for
//! the threading model).
//!
//! Phase 1 runs the proven single-media-thread loop (shards = 1); the shard
//! boundaries of ADR-0010 are where this crate grows in Phase 2, not a
//! rewrite.

pub mod annotation;
pub mod files;
pub mod sfu;
mod trace;
pub mod whiteboard;

// The adapter-facing surface: everything openroomd/openroom-http need, without
// importing str0m.
pub use sfu::{Config, Layer, MediaHandle, MediaJob, Role, Stats, VideoKind, spawn, spawn_multi};
