//! The wire protocol shared by the Zoom-Rust server and client.
//!
//! Three frame kinds travel over one connection:
//!
//! - a **request** carries a client-chosen id, a method name and its params;
//! - a **reply** carries back the same id plus either a result or an error;
//! - an **event** is pushed by the server without being asked for (a participant
//!   joined, a call is ringing, a clip finished).
//!
//! The envelope is JSON so it is inspectable with ordinary tools, and the method
//! table is a real enum rather than free-form strings, so a typo is a decode
//! error at the edge instead of a mystery failure deep in the server.

mod envelope;
mod error;
mod event;
mod method;

pub use envelope::{Frame, Reply, Request};
pub use error::ProtoError;
pub use event::Event;
pub use method::{Method, ParticipantRef};

/// The protocol version. Bumped when a frame shape changes incompatibly.
pub const PROTOCOL_VERSION: u32 = 1;
