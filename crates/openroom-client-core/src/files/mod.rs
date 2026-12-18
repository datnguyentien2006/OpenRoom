//! File transfer: the parts a client decides on its own, before a socket
//! or a clock is involved.
//!
//! - [`sanitize`] turns a peer-chosen name into one safe basename
//!   component, flags dangerous extensions, and picks a non-colliding
//!   destination;
//! - [`transfer`] holds the per-transfer credit and acknowledgement state
//!   machines ([`OutgoingTransfer`], [`IncomingTransfer`]);
//! - [`catalog`] is the offer list the UI reads ([`FileCatalog`]).
//!
//! Everything here is pure and deterministic: no tokio, no iced, no
//! `unsafe`, and no clock of its own (every time-dependent entry point
//! takes the caller's `now_ms`). The only disk access is
//! [`sanitize::resolve_non_colliding_path`], which asks whether a name is
//! already taken and nothing else.
//!
//! ## Wire contract
//!
//! The wire types live in `openroom_proto::files`: the file messages
//! (`FileOfferSend`/`FileOfferBroadcast`, `FileWithdraw`,
//! `FilePullStart`, `FileAck`, `FileAbort`, `FileComplete`, `FileChunk`),
//! the enums `WithdrawReason` and `FileAbortReason`, and the size bounds
//! `MIN_FILE_SIZE_BYTES`/`MAX_FILE_SIZE_BYTES`. The constants this module
//! exposes are defined from that module rather than copied
//! ([`FILE_CHUNK_SIZE`], [`MAX_FILENAME_BYTES`],
//! [`MAX_CREDITS_PER_TRANSFER`], [`TRANSFER_STALL_TIMEOUT_MS`]), so a wire
//! change moves them too. The wire enums are not re-exported: the transfer
//! state machines deal in plain ids and outcomes, and the caller that owns
//! the socket maps a `WithdrawReason`/`FileAbortReason` to its own policy.

pub mod catalog;
pub mod sanitize;
pub mod transfer;

/// Chunk payload size on the wire, in bytes (the wire carries it as a
/// `u32`; local slicing needs a `usize`).
pub const FILE_CHUNK_SIZE: usize = openroom_proto::files::FILE_CHUNK_SIZE as usize;

/// Most bytes a sanitised file name may occupy.
pub const MAX_FILENAME_BYTES: usize = openroom_proto::files::MAX_FILENAME_BYTES;

/// Most chunk credits a sender may hold at once.
pub const MAX_CREDITS_PER_TRANSFER: u16 = openroom_proto::files::MAX_CREDITS_PER_TRANSFER;

/// How long a transfer may go without activity before it counts as
/// stalled, in milliseconds.
pub const TRANSFER_STALL_TIMEOUT_MS: u64 = openroom_proto::files::TRANSFER_STALL_TIMEOUT_MS;

pub use catalog::{
    CatalogError, FileCatalog, FileOffer, MAX_OFFERS, MAX_OFFERS_PER_SENDER, OfferStatus,
};
pub use sanitize::{
    human_size, is_dangerous_extension, resolve_non_colliding_path, sanitize_filename,
};
pub use transfer::{
    ACK_EVERY_CHUNKS, ACK_GRANT, ChunkOutcome, IncomingError, IncomingTransfer, OutgoingTransfer,
    chunk_count, chunks_in_flight,
};
