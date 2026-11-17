//! S5 spike: can one box carry 100 publishers x 100 subscribers x 25
//! subscriptions (2,500 receiver-streams) with a per-receiver layer policy?
//!
//! Scope: a measurement rig, not product code. Everything here is synthetic
//! but real at the transport layer — real UDP, real DTLS/SRTP, real TWCC
//! feedback — so the SFU cannot tell these peers from browsers.

pub mod endpoint;
pub mod sfu;