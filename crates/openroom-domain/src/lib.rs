//! openroom-domain: the product's domain model, transport-free.
//!
//! Layer position: the bottom of the dependency arrow
//! (`domain <- app <- adapters <- binaries`, ADR-0011). This crate knows
//! nothing about HTTP, WebSockets, tokio or str0m; the rules it holds are the
//! ones a meeting server must enforce regardless of transport: who may join,
//! what a session is, what a plan allows, and how a room's membership
//! changes.

pub mod breakout;
pub mod entitle;
pub mod participant;
pub mod room;
pub mod session;
pub mod user;
