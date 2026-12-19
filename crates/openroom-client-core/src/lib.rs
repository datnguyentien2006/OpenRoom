//! openroom-client-core: the desktop client's protocol half.
//!
//! Layer position: `openroom-proto <- openroom-client-core <- openroom-client-media <-
//! openroom-desktop` (ADR-0023). This crate knows the wire and the rules a client
//! must obey to use it, and nothing about how any of it is presented:
//!
//! - no UI toolkit, no window, no GPU (a test enforces it: `tests/layering.rs`);
//! - no async runtime — the client is blocking by decision, so `iced` can own
//!   the main loop and a stalled socket cannot stall a frame;
//! - no OS API of its own: sockets, TLS and clocks are reached through traits
//!   the binary implements, so every rule here is testable without a network.
//!
//! ## What lives here
//!
//! | Module | Holds |
//! |---|---|
//! | [`roomid`] | the deployment's room-ID rules, mirrored so a form can refuse what the server would refuse |
//! | [`secret`] | a credential that cannot be printed, formatted or serialised by accident |
//! | [`join`] | the join/leave state machine and the errors it can end in |
//! | [`http`] | the typed REST calls, over an injected transport |
//! | [`reactions`] | the on-screen reaction overlay: lifetimes and caps, no rendering |
//! | [`files`] | file-name safety, transfer credit/ack state machines, and the offer catalog |
//!
//! The token never touches the disk. That is not a comment on a struct, it is
//! the shape of the type: [`secret::Secret`] implements no `Display`, no
//! `Serialize`, and a redacting `Debug`.

pub mod breakout;
pub mod canvas;
pub mod files;
pub mod http;
pub mod join;
pub mod reactions;
pub mod roomid;
pub mod secret;

/// The product's user-agent, sent on every request so the server's logs can
/// tell a desktop client from a browser tab.
pub const USER_AGENT: &str = concat!("OpenRoom-Desktop/", env!("CARGO_PKG_VERSION"));
