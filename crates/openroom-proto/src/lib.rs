//! openroom-proto: the product's wire contract.
//!
//! Layer position: beside `openroom-domain`, at the bottom of the graph, and below
//! every client. This crate holds only what is *sent*: the JSON bodies of the
//! REST calls and the messages on the meeting socket. It has no rules and no
//! I/O — the server's decisions live in `openroom-domain`/`openroom-app`, and a client
//! that links this crate learns the protocol, not the policy.
//!
//! Why it exists: the desktop client is a second client. Its protocol could be
//! re-typed in a second crate, and then the two would drift silently — one
//! server field renamed and the desktop app breaks in a way no gate covers.
//! One definition, two consumers, and a test in `tests/wire_shape.rs` that pins
//! the exact JSON both clients parse.
//!
//! ## Compatibility rules
//!
//! - Field names are part of the contract. Renaming one is a breaking change to
//!   every shipped client, including the browser tab someone left open.
//! - New fields are optional on the way in (`#[serde(default)]`) and additive on
//!   the way out; a client ignores what it does not know.
//! - Unknown message `type`s are a decode error the caller reports, not a
//!   silently ignored event.

pub mod api;
pub mod breakout;
pub mod canvas;
pub mod datachannel;
pub mod files;
pub mod ws;

/// Unix seconds, as the wire carries them. A newtype would add nothing a client
/// could enforce; the doc comment on each field carries the unit instead.
pub type UnixSeconds = u64;
