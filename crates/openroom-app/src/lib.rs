//! openroom-app: transport-free services over the domain.
//!
//! Layer position: `domain <- app <- adapters <- binaries` (ADR-0011). The
//! services here — authentication, sessions, entitlements, rooms, the
//! signalling hub — are the *policy* of the product. HTTP, WebSockets and the
//! media plane are adapters (crates/openroom-http, crates/openroom-media) and may only
//! call into this crate, never the reverse.

pub mod auth;
pub mod breakout;
pub mod crypto;
pub mod entitle;
pub mod hub;
pub mod rooms;
