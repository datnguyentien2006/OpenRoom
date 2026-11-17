//! The Zoom-Rust domain model.
//!
//! This crate holds the nouns and the rules of the app the APK study described,
//! with no I/O and no transport: users, meetings, participants, in-meeting chat,
//! phone calls, notes and clips. Everything above it (protocol, transport,
//! store, server, client) speaks in these types, so the rules live in exactly
//! one place.
//!
//! The module split mirrors the subsystems the native split named. `us.zoom.zim`
//! (messaging) is [`chat`], `us.zoom.zphone` is [`call`], the meeting engine
//! (`libzPTApp`) is [`meeting`]/[`participant`], `us.zoom.corekit` notes are
//! [`note`] and `us.zoom.zclips` is [`clip`].

pub mod chat;
pub mod call;
pub mod clip;
pub mod clock;
pub mod error;
pub mod id;
pub mod meeting;
pub mod note;
pub mod participant;
pub mod user;

pub use error::{CoreError, CoreResult};pub use id::{
    validate_chat_body, validate_display_name, validate_email, validate_meeting_passcode, CallId,
    ClipId, MeetingNumber, MessageId, NoteId, UserId,
};
pub use clock::{Clock, FixedClock, SystemClock};
pub use user::{PublicUser, Role, User};
