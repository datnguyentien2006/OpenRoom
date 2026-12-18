//! Files: the binary wire format for file transfer.
//!
//! This module owns the file opcode range `0x40..=0x4F` on the labelled data
//! channels defined in [`crate::datachannel`]. Payloads reuse that module's
//! envelope exactly: `[version, opcode, body]`, all multi-byte integers
//! little-endian, version byte [`PROTOCOL_VERSION`] (= 1).
//!
//! Opcodes `0x49..=0x4F` are reserved for later file messages: today they are
//! refused as [`FileDecodeError::UnknownOpcode`], exactly like an opcode
//! outside the range.
//!
//! Channel pairing is exact and checked before any body byte is trusted:
//!
//! | opcode(s) | message(s) | channel |
//! |---|---|---|
//! | `0x40`-`0x47` | offer, withdraw, pull start, ack, abort, complete | `or-rel` ([`DataChannelKind::Reliable`]) |
//! | `0x48` | chunk | `or-files` ([`DataChannelKind::Files`]) |
//!
//! Strings (file name, MIME type) are a `u16` little-endian length followed by
//! that many UTF-8 bytes. The length is range-checked before the bytes are
//! sliced or allocated, so a hostile prefix cannot make the decoder reserve
//! memory for a string that is not there.
//!
//! Decoding is validate-then-decode with exact lengths and no trailing
//! garbage: a truncated body and extra bytes after a complete body are both
//! [`FileDecodeError::BadLength`], and no input - however short or hostile -
//! can make [`decode`] panic.
//!
//! Encoders are infallible (like the canvas and datachannel encoders) and
//! never panic: they encode lengths as `u16`, truncating a value above
//! `u16::MAX`. Callers are expected to pass in-range values; a value outside
//! the documented ranges encodes as-is and [`decode`] refuses it on the far
//! end, which is the strict place to refuse it.
//!
//! ## Body layouts
//!
//! After the two envelope bytes, all integers little-endian, `sha256` is 32
//! raw bytes, and `name`/`mime` are the length-prefixed strings above:
//!
//! - `0x40` offer send: `local_offer_seq u32, size_bytes u64, chunk_size u32,
//!   sha256, name, mime`
//! - `0x41` offer broadcast: `file_id u64, sender_id u64, size_bytes u64,
//!   chunk_size u32, sha256, name, mime`
//! - `0x42` withdraw: `file_id u64`
//! - `0x43` withdraw broadcast: `file_id u64, sender_id u64, reason u8`
//! - `0x44` pull start: `file_id u64, transfer_id u64, peer_id u64,
//!   initial_credits u16`
//! - `0x45` ack: `transfer_id u64, peer_id u64, next_expected_chunk u32,
//!   grant_credits u16`
//! - `0x46` abort: `transfer_id u64, peer_id u64, reason u8`
//! - `0x47` complete: `transfer_id u64, peer_id u64, verified_sha256`
//! - `0x48` chunk: `transfer_id u64, dest_peer_id u64, chunk_idx u32, flags u8
//!   (bit 0 = final), data_len u16, data`

use crate::datachannel::{DataChannelKind, PROTOCOL_VERSION};

/// Smallest legal file a transfer may offer, in bytes. A zero-byte file is
/// refused: there is nothing to transfer, and the offer would still cost a
/// transfer slot.
pub const MIN_FILE_SIZE_BYTES: u64 = 1;
/// Largest legal file a transfer may offer, in bytes (50 MiB).
pub const MAX_FILE_SIZE_BYTES: u64 = 50 * 1024 * 1024;
/// Payload bytes in one file chunk: the fixed chunk size every transfer
/// uses, and the most one chunk message may carry.
pub const FILE_CHUNK_SIZE: u32 = 32_768;
/// Most bytes in a file name (UTF-8 bytes, not chars).
pub const MAX_FILENAME_BYTES: usize = 120;
/// Most bytes in a MIME type (UTF-8 bytes, not chars). Empty is legal: a
/// sender that does not know the type offers none.
pub const MAX_MIME_BYTES: usize = 96;
/// Most file offers one room may hold outstanding at once.
pub const MAX_OFFERS_PER_ROOM: usize = 100;
/// Most file offers one peer may hold outstanding at once.
pub const MAX_OFFERS_PER_PEER: usize = 20;
/// Most chunk credits a transfer may hold, and the most one message may
/// grant. Credits pace a transfer: each chunk spends one.
pub const MAX_CREDITS_PER_TRANSFER: u16 = 8;
/// Most concurrent uploads one sender may run.
pub const MAX_CONCURRENT_UPLOADS_PER_SENDER: usize = 3;
/// Most concurrent downloads one receiver may run.
pub const MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER: usize = 3;
/// Milliseconds a transfer may make no progress before it is considered
/// stalled and aborted.
pub const TRANSFER_STALL_TIMEOUT_MS: u64 = 15_000;
/// Domain byte naming the file-transfer channel in a resync request. The
/// canvas opcode `0x01` carries the domain, and [`crate::canvas::decode`]
/// accepts this value alongside the whiteboard and screen-annotation
/// domains.
pub const RESYNC_DOMAIN_FILES: u8 = 3;

/// Offer a file to one peer, client to SFU, on `or-rel`. The SFU turns an
/// accepted offer into [`OP_FILE_OFFER_BROADCAST`].
pub const OP_FILE_OFFER_SEND: u8 = 0x40;
/// An accepted offer as relayed by the SFU, on `or-rel`, stamped with the
/// room-wide `file_id` and the sender's `sender_id`.
pub const OP_FILE_OFFER_BROADCAST: u8 = 0x41;
/// Withdraw one of the sender's own offers, client to SFU, on `or-rel`.
pub const OP_FILE_WITHDRAW: u8 = 0x42;
/// A withdrawal as relayed by the SFU, on `or-rel`, naming the reason.
pub const OP_FILE_WITHDRAW_BROADCAST: u8 = 0x43;
/// Ask to download an offered file: opens a transfer with initial credits,
/// client to SFU (then forwarded to the sender), on `or-rel`.
pub const OP_FILE_PULL_START: u8 = 0x44;
/// Receiver feedback to the sender: the next chunk expected and the credits
/// granted for it, on `or-rel`.
pub const OP_FILE_ACK: u8 = 0x45;
/// Abort a transfer, either end, on `or-rel`.
pub const OP_FILE_ABORT: u8 = 0x46;
/// A transfer finished and its SHA-256 verified, receiver to sender, on
/// `or-rel`.
pub const OP_FILE_COMPLETE: u8 = 0x47;
/// One chunk of file data, sender to receiver, on `or-files`. Registered
/// `0x49..=0x4F` are reserved for later file messages.
pub const OP_FILE_CHUNK: u8 = 0x48;

/// Why an offer was withdrawn, carried by
/// [`FileMsg::FileWithdrawBroadcast`]. Wire values start at 1 so 0 is never a
/// valid reason byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WithdrawReason {
    WithdrawnBySender = 1,
    SenderLeft = 2,
}

impl WithdrawReason {
    /// The reason a wire byte names, strict: anything outside `1..=2` is
    /// `None`, never a clamp to the nearest reason.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(WithdrawReason::WithdrawnBySender),
            2 => Some(WithdrawReason::SenderLeft),
            _ => None,
        }
    }

    /// The wire byte naming this reason.
    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// Why a transfer was aborted, carried by [`FileMsg::FileAbort`]. Wire values
/// start at 1 so 0 is never a valid reason byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FileAbortReason {
    Cancelled = 1,
    SenderLeft = 2,
    OfferNotFound = 3,
    Busy = 4,
    SourceModified = 5,
    HashMismatch = 6,
    Backpressure = 7,
    Timeout = 8,
    ProtocolError = 9,
    IoError = 10,
}

impl FileAbortReason {
    /// The reason a wire byte names, strict: anything outside `1..=10` is
    /// `None`, never a clamp to the nearest reason.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(FileAbortReason::Cancelled),
            2 => Some(FileAbortReason::SenderLeft),
            3 => Some(FileAbortReason::OfferNotFound),
            4 => Some(FileAbortReason::Busy),
            5 => Some(FileAbortReason::SourceModified),
            6 => Some(FileAbortReason::HashMismatch),
            7 => Some(FileAbortReason::Backpressure),
            8 => Some(FileAbortReason::Timeout),
            9 => Some(FileAbortReason::ProtocolError),
            10 => Some(FileAbortReason::IoError),
            _ => None,
        }
    }

    /// The wire byte naming this reason.
    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// A decoded file-transfer payload. Layouts are documented per variant with
/// their opcode and channel; all integers are little-endian.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileMsg {
    /// `0x40`, `or-rel`: offer a file to one peer. `local_offer_seq` is the
    /// sender's per-peer offer sequence; `size_bytes` is
    /// `MIN_FILE_SIZE_BYTES..=MAX_FILE_SIZE_BYTES`; `chunk_size` is exactly
    /// `FILE_CHUNK_SIZE`; `sha256` is the whole file's digest; `name` is
    /// `1..=MAX_FILENAME_BYTES` bytes of UTF-8; `mime` is
    /// `0..=MAX_MIME_BYTES` bytes of UTF-8.
    FileOfferSend {
        local_offer_seq: u32,
        size_bytes: u64,
        chunk_size: u32,
        sha256: [u8; 32],
        name: String,
        mime: String,
    },
    /// `0x41`, `or-rel`: an accepted offer as relayed by the SFU.
    /// `file_id` is the room-wide offer id and `sender_id` the sender's
    /// hashed participant id; the rest is the offered file's metadata,
    /// checked exactly as in [`FileMsg::FileOfferSend`].
    FileOfferBroadcast {
        file_id: u64,
        sender_id: u64,
        size_bytes: u64,
        chunk_size: u32,
        sha256: [u8; 32],
        name: String,
        mime: String,
    },
    /// `0x42`, `or-rel`: withdraw the sender's own offer `file_id`.
    FileWithdraw { file_id: u64 },
    /// `0x43`, `or-rel`: a withdrawal as relayed by the SFU.
    FileWithdrawBroadcast {
        file_id: u64,
        sender_id: u64,
        reason: WithdrawReason,
    },
    /// `0x44`, `or-rel`: open a transfer for `file_id`. `transfer_id` is the
    /// receiver's id for this transfer, `peer_id` the other end, and
    /// `initial_credits` is `1..=MAX_CREDITS_PER_TRANSFER`.
    FilePullStart {
        file_id: u64,
        transfer_id: u64,
        peer_id: u64,
        initial_credits: u16,
    },
    /// `0x45`, `or-rel`: receiver feedback. `next_expected_chunk` is the
    /// chunk index the receiver wants next; `grant_credits` is
    /// `0..=MAX_CREDITS_PER_TRANSFER` (0 is a pure progress report).
    FileAck {
        transfer_id: u64,
        peer_id: u64,
        next_expected_chunk: u32,
        grant_credits: u16,
    },
    /// `0x46`, `or-rel`: abort a transfer for `reason`.
    FileAbort {
        transfer_id: u64,
        peer_id: u64,
        reason: FileAbortReason,
    },
    /// `0x47`, `or-rel`: the receiver finished the transfer and computed
    /// `verified_sha256`, which it expects to equal the offered digest.
    FileComplete {
        transfer_id: u64,
        peer_id: u64,
        verified_sha256: [u8; 32],
    },
    /// `0x48`, `or-files`: one chunk of file data. The header is 25 fixed
    /// bytes including the envelope; `data` is `1..=FILE_CHUNK_SIZE` bytes.
    /// `is_final` is bit 0 of the flags byte (every other bit is refused);
    /// `data_len` on the wire must equal the bytes actually carried.
    FileChunk {
        transfer_id: u64,
        dest_peer_id: u64,
        chunk_idx: u32,
        is_final: bool,
        data: Vec<u8>,
    },
}

/// Why a file payload was refused. Variants are ordered roughly as [`decode`]
/// checks them, mirroring `datachannel::DecodeError` first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDecodeError {
    /// Fewer than the two header bytes (version, opcode).
    TooShort,
    /// Byte 0 is not [`PROTOCOL_VERSION`].
    BadVersion,
    /// Byte 1 names no file opcode.
    UnknownOpcode(u8),
    /// The opcode is a file opcode but arrived on the wrong channel.
    WrongChannel,
    /// The body is shorter than its layout (or a length prefix) requires, or
    /// extra bytes follow a complete body.
    BadLength,
    /// An offered `size_bytes` is outside
    /// `MIN_FILE_SIZE_BYTES..=MAX_FILE_SIZE_BYTES`.
    BadSize,
    /// An offered `chunk_size` is not exactly `FILE_CHUNK_SIZE`.
    BadChunkSize,
    /// A file name is empty, over `MAX_FILENAME_BYTES`, or not valid UTF-8.
    BadName,
    /// A MIME type is over `MAX_MIME_BYTES` or not valid UTF-8.
    BadMime,
    /// `initial_credits` is `0` or over `MAX_CREDITS_PER_TRANSFER`, or
    /// `grant_credits` is over `MAX_CREDITS_PER_TRANSFER`.
    BadCredits,
    /// A chunk's `data_len` is `0`, over `FILE_CHUNK_SIZE`, or does not
    /// equal the bytes actually carried.
    BadData,
    /// A flags byte carries bits other than the final bit, or an enum byte
    /// (withdraw reason, abort reason) names nothing.
    BadFlag,
}

/// Bytes in a chunk's fixed header, envelope included: `ver` + `opcode` +
/// `transfer_id u64` + `dest_peer_id u64` + `chunk_idx u32` + `flags u8` +
/// `data_len u16`.
const FILE_CHUNK_HEADER_BYTES: usize = 25;

/// Bit 0 of a chunk's flags byte: this chunk is the last of the file.
const FILE_CHUNK_FLAG_FINAL: u8 = 0x01;

/// A bounds-checked cursor over one message body. Every read goes through
/// [`Reader::take`], which returns `BadLength` instead of indexing past the
/// end, so no truncation can panic.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], FileDecodeError> {
        let end = self.pos.checked_add(n).ok_or(FileDecodeError::BadLength)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(FileDecodeError::BadLength)?;
        self.pos = end;
        Ok(slice)
    }

    fn byte(&mut self) -> Result<u8, FileDecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16_le(&mut self) -> Result<u16, FileDecodeError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn u32_le(&mut self) -> Result<u32, FileDecodeError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn u64_le(&mut self) -> Result<u64, FileDecodeError> {
        let s = self.take(8)?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn sha256(&mut self) -> Result<[u8; 32], FileDecodeError> {
        let mut out = [0u8; 32];
        // `take` returns exactly 32 bytes or an error, so the copy can never
        // panic on a length mismatch.
        out.copy_from_slice(self.take(32)?);
        Ok(out)
    }

    fn remaining(&self) -> usize {
        // `take` only ever advances `pos` to a `get`-checked end, so
        // `pos <= bytes.len()` is an invariant, not an assumption.
        self.bytes.len() - self.pos
    }

    fn finish(&self) -> Result<(), FileDecodeError> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(FileDecodeError::BadLength)
        }
    }
}

/// Read a file name: `u16` length, then that many UTF-8 bytes. The length is
/// checked against `MAX_FILENAME_BYTES` before the bytes are sliced.
fn read_name(reader: &mut Reader) -> Result<String, FileDecodeError> {
    let len = reader.u16_le()?;
    if len == 0 || usize::from(len) > MAX_FILENAME_BYTES {
        return Err(FileDecodeError::BadName);
    }
    let bytes = reader.take(usize::from(len))?;
    let name = std::str::from_utf8(bytes).map_err(|_| FileDecodeError::BadName)?;
    Ok(name.to_owned())
}

/// Read a MIME type: `u16` length, then that many UTF-8 bytes. The length is
/// checked against `MAX_MIME_BYTES` before the bytes are sliced; an empty type
/// is legal.
fn read_mime(reader: &mut Reader) -> Result<String, FileDecodeError> {
    let len = reader.u16_le()?;
    if usize::from(len) > MAX_MIME_BYTES {
        return Err(FileDecodeError::BadMime);
    }
    let bytes = reader.take(usize::from(len))?;
    let mime = std::str::from_utf8(bytes).map_err(|_| FileDecodeError::BadMime)?;
    Ok(mime.to_owned())
}

/// Read the metadata every offer carries after its identity fields:
/// `size_bytes`, `chunk_size`, `sha256`, `name`, `mime`, each range-checked
/// as it is read.
fn read_offer_tail(
    reader: &mut Reader,
) -> Result<(u64, u32, [u8; 32], String, String), FileDecodeError> {
    let size_bytes = reader.u64_le()?;
    if !(MIN_FILE_SIZE_BYTES..=MAX_FILE_SIZE_BYTES).contains(&size_bytes) {
        return Err(FileDecodeError::BadSize);
    }
    let chunk_size = reader.u32_le()?;
    if chunk_size != FILE_CHUNK_SIZE {
        return Err(FileDecodeError::BadChunkSize);
    }
    let sha256 = reader.sha256()?;
    let name = read_name(reader)?;
    let mime = read_mime(reader)?;
    Ok((size_bytes, chunk_size, sha256, name, mime))
}

/// Validate, then decode, one file payload that arrived on `channel`.
///
/// The checks, in order: at least the two header bytes
/// ([`FileDecodeError::TooShort`]); version byte
/// ([`FileDecodeError::BadVersion`]); a known file opcode
/// ([`FileDecodeError::UnknownOpcode`]); the channel the opcode belongs to
/// ([`FileDecodeError::WrongChannel`]); then the body, field by field, with
/// exact-length refusals ([`FileDecodeError::BadLength`]) and the per-field
/// range checks documented on the error variants. No input panics: every body
/// read is bounds-checked.
pub fn decode(channel: DataChannelKind, payload: &[u8]) -> Result<FileMsg, FileDecodeError> {
    if payload.len() < 2 {
        return Err(FileDecodeError::TooShort);
    }
    if payload[0] != PROTOCOL_VERSION {
        return Err(FileDecodeError::BadVersion);
    }
    let opcode = payload[1];
    let expected_channel = match opcode {
        OP_FILE_OFFER_SEND
        | OP_FILE_OFFER_BROADCAST
        | OP_FILE_WITHDRAW
        | OP_FILE_WITHDRAW_BROADCAST
        | OP_FILE_PULL_START
        | OP_FILE_ACK
        | OP_FILE_ABORT
        | OP_FILE_COMPLETE => DataChannelKind::Reliable,
        OP_FILE_CHUNK => DataChannelKind::Files,
        other => return Err(FileDecodeError::UnknownOpcode(other)),
    };
    if channel != expected_channel {
        return Err(FileDecodeError::WrongChannel);
    }
    // Length is at least the two header bytes, so this slice is in bounds.
    let mut reader = Reader::new(&payload[2..]);
    match opcode {
        OP_FILE_OFFER_SEND => {
            let local_offer_seq = reader.u32_le()?;
            let (size_bytes, chunk_size, sha256, name, mime) = read_offer_tail(&mut reader)?;
            reader.finish()?;
            Ok(FileMsg::FileOfferSend {
                local_offer_seq,
                size_bytes,
                chunk_size,
                sha256,
                name,
                mime,
            })
        }
        OP_FILE_OFFER_BROADCAST => {
            let file_id = reader.u64_le()?;
            let sender_id = reader.u64_le()?;
            let (size_bytes, chunk_size, sha256, name, mime) = read_offer_tail(&mut reader)?;
            reader.finish()?;
            Ok(FileMsg::FileOfferBroadcast {
                file_id,
                sender_id,
                size_bytes,
                chunk_size,
                sha256,
                name,
                mime,
            })
        }
        OP_FILE_WITHDRAW => {
            let file_id = reader.u64_le()?;
            reader.finish()?;
            Ok(FileMsg::FileWithdraw { file_id })
        }
        OP_FILE_WITHDRAW_BROADCAST => {
            let file_id = reader.u64_le()?;
            let sender_id = reader.u64_le()?;
            let reason = WithdrawReason::from_u8(reader.byte()?).ok_or(FileDecodeError::BadFlag)?;
            reader.finish()?;
            Ok(FileMsg::FileWithdrawBroadcast {
                file_id,
                sender_id,
                reason,
            })
        }
        OP_FILE_PULL_START => {
            let file_id = reader.u64_le()?;
            let transfer_id = reader.u64_le()?;
            let peer_id = reader.u64_le()?;
            let initial_credits = reader.u16_le()?;
            if initial_credits == 0 || initial_credits > MAX_CREDITS_PER_TRANSFER {
                return Err(FileDecodeError::BadCredits);
            }
            reader.finish()?;
            Ok(FileMsg::FilePullStart {
                file_id,
                transfer_id,
                peer_id,
                initial_credits,
            })
        }
        OP_FILE_ACK => {
            let transfer_id = reader.u64_le()?;
            let peer_id = reader.u64_le()?;
            let next_expected_chunk = reader.u32_le()?;
            let grant_credits = reader.u16_le()?;
            if grant_credits > MAX_CREDITS_PER_TRANSFER {
                return Err(FileDecodeError::BadCredits);
            }
            reader.finish()?;
            Ok(FileMsg::FileAck {
                transfer_id,
                peer_id,
                next_expected_chunk,
                grant_credits,
            })
        }
        OP_FILE_ABORT => {
            let transfer_id = reader.u64_le()?;
            let peer_id = reader.u64_le()?;
            let reason =
                FileAbortReason::from_u8(reader.byte()?).ok_or(FileDecodeError::BadFlag)?;
            reader.finish()?;
            Ok(FileMsg::FileAbort {
                transfer_id,
                peer_id,
                reason,
            })
        }
        OP_FILE_COMPLETE => {
            let transfer_id = reader.u64_le()?;
            let peer_id = reader.u64_le()?;
            let verified_sha256 = reader.sha256()?;
            reader.finish()?;
            Ok(FileMsg::FileComplete {
                transfer_id,
                peer_id,
                verified_sha256,
            })
        }
        OP_FILE_CHUNK => {
            let transfer_id = reader.u64_le()?;
            let dest_peer_id = reader.u64_le()?;
            let chunk_idx = reader.u32_le()?;
            let flags = reader.byte()?;
            if flags & !FILE_CHUNK_FLAG_FINAL != 0 {
                return Err(FileDecodeError::BadFlag);
            }
            let is_final = flags & FILE_CHUNK_FLAG_FINAL != 0;
            let data_len = reader.u16_le()?;
            // Header range-check before the payload is touched: a header
            // claiming more than one chunk can carry is refused as BadData
            // even when the payload bytes are also missing.
            if data_len == 0 || u32::from(data_len) > FILE_CHUNK_SIZE {
                return Err(FileDecodeError::BadData);
            }
            if usize::from(data_len) != reader.remaining() {
                return Err(FileDecodeError::BadData);
            }
            let data = reader.take(usize::from(data_len))?.to_vec();
            reader.finish()?;
            Ok(FileMsg::FileChunk {
                transfer_id,
                dest_peer_id,
                chunk_idx,
                is_final,
                data,
            })
        }
        // Every known opcode has an arm above; this is defensive, never a panic.
        other => Err(FileDecodeError::UnknownOpcode(other)),
    }
}

fn begin(out: &mut Vec<u8>, opcode: u8) {
    out.push(PROTOCOL_VERSION);
    out.push(opcode);
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_sha256(out: &mut Vec<u8>, sha256: [u8; 32]) {
    out.extend_from_slice(&sha256);
}

/// Push a string as `u16` length plus UTF-8 bytes. A length above `u16::MAX`
/// truncates, exactly like the canvas text encoder; [`decode`] then refuses the
/// payload because the prefix disagrees with the body.
fn push_string(out: &mut Vec<u8>, value: &str) {
    push_u16(out, value.len() as u16);
    out.extend_from_slice(value.as_bytes());
}

/// `0x40`: `[ver, opcode, local_offer_seq u32, size_bytes u64, chunk_size u32,
/// sha256 (32), name, mime]` on `or-rel`. `name`/`mime` are `u16` length plus
/// UTF-8 bytes; `size_bytes` must be `1..=MAX_FILE_SIZE_BYTES` and
/// `chunk_size` exactly `FILE_CHUNK_SIZE` for [`decode`] to accept it.
pub fn encode_file_offer_send(
    local_offer_seq: u32,
    size_bytes: u64,
    chunk_size: u32,
    sha256: [u8; 32],
    name: &str,
    mime: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_OFFER_SEND);
    push_u32(&mut out, local_offer_seq);
    push_u64(&mut out, size_bytes);
    push_u32(&mut out, chunk_size);
    push_sha256(&mut out, sha256);
    push_string(&mut out, name);
    push_string(&mut out, mime);
    out
}

/// `0x41`: `[ver, opcode, file_id u64, sender_id u64, size_bytes u64,
/// chunk_size u32, sha256 (32), name, mime]` on `or-rel`.
pub fn encode_file_offer_broadcast(
    file_id: u64,
    sender_id: u64,
    size_bytes: u64,
    chunk_size: u32,
    sha256: [u8; 32],
    name: &str,
    mime: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_OFFER_BROADCAST);
    push_u64(&mut out, file_id);
    push_u64(&mut out, sender_id);
    push_u64(&mut out, size_bytes);
    push_u32(&mut out, chunk_size);
    push_sha256(&mut out, sha256);
    push_string(&mut out, name);
    push_string(&mut out, mime);
    out
}

/// `0x42`: `[ver, opcode, file_id u64]` on `or-rel`.
pub fn encode_file_withdraw(file_id: u64) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_WITHDRAW);
    push_u64(&mut out, file_id);
    out
}

/// `0x43`: `[ver, opcode, file_id u64, sender_id u64, reason u8]` on
/// `or-rel`.
pub fn encode_file_withdraw_broadcast(
    file_id: u64,
    sender_id: u64,
    reason: WithdrawReason,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_WITHDRAW_BROADCAST);
    push_u64(&mut out, file_id);
    push_u64(&mut out, sender_id);
    out.push(reason.to_u8());
    out
}

/// `0x44`: `[ver, opcode, file_id u64, transfer_id u64, peer_id u64,
/// initial_credits u16]` on `or-rel`. `initial_credits` must be
/// `1..=MAX_CREDITS_PER_TRANSFER`.
pub fn encode_file_pull_start(
    file_id: u64,
    transfer_id: u64,
    peer_id: u64,
    initial_credits: u16,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_PULL_START);
    push_u64(&mut out, file_id);
    push_u64(&mut out, transfer_id);
    push_u64(&mut out, peer_id);
    push_u16(&mut out, initial_credits);
    out
}

/// `0x45`: `[ver, opcode, transfer_id u64, peer_id u64, next_expected_chunk
/// u32, grant_credits u16]` on `or-rel`. `grant_credits` must be
/// `0..=MAX_CREDITS_PER_TRANSFER`.
pub fn encode_file_ack(
    transfer_id: u64,
    peer_id: u64,
    next_expected_chunk: u32,
    grant_credits: u16,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_ACK);
    push_u64(&mut out, transfer_id);
    push_u64(&mut out, peer_id);
    push_u32(&mut out, next_expected_chunk);
    push_u16(&mut out, grant_credits);
    out
}

/// `0x46`: `[ver, opcode, transfer_id u64, peer_id u64, reason u8]` on
/// `or-rel`.
pub fn encode_file_abort(transfer_id: u64, peer_id: u64, reason: FileAbortReason) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_ABORT);
    push_u64(&mut out, transfer_id);
    push_u64(&mut out, peer_id);
    out.push(reason.to_u8());
    out
}

/// `0x47`: `[ver, opcode, transfer_id u64, peer_id u64, verified_sha256
/// (32)]` on `or-rel`.
pub fn encode_file_complete(transfer_id: u64, peer_id: u64, verified_sha256: [u8; 32]) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_FILE_COMPLETE);
    push_u64(&mut out, transfer_id);
    push_u64(&mut out, peer_id);
    push_sha256(&mut out, verified_sha256);
    out
}

/// `0x48`: `[ver, opcode, transfer_id u64, dest_peer_id u64, chunk_idx u32,
/// flags u8, data_len u16, data]` on `or-files`, the 25-byte header plus the
/// data. `flags` bit 0 is `is_final`; the encoder writes only that bit.
/// [`decode`] accepts `data` of `1..=FILE_CHUNK_SIZE` bytes.
pub fn encode_file_chunk(
    transfer_id: u64,
    dest_peer_id: u64,
    chunk_idx: u32,
    is_final: bool,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(FILE_CHUNK_HEADER_BYTES + data.len());
    begin(&mut out, OP_FILE_CHUNK);
    push_u64(&mut out, transfer_id);
    push_u64(&mut out, dest_peer_id);
    push_u32(&mut out, chunk_idx);
    out.push(u8::from(is_final));
    push_u16(&mut out, data.len() as u16);
    out.extend_from_slice(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELIABLE: DataChannelKind = DataChannelKind::Reliable;
    const FILES: DataChannelKind = DataChannelKind::Files;

    fn sha(seed: u8) -> [u8; 32] {
        [seed; 32]
    }

    /// One encoded sample per [`FileMsg`] variant, with the message it must
    /// decode back to.
    fn every_variant_samples() -> Vec<(DataChannelKind, Vec<u8>, FileMsg)> {
        vec![
            (
                RELIABLE,
                encode_file_offer_send(
                    7,
                    1024,
                    FILE_CHUNK_SIZE,
                    sha(0x11),
                    "report.pdf",
                    "application/pdf",
                ),
                FileMsg::FileOfferSend {
                    local_offer_seq: 7,
                    size_bytes: 1024,
                    chunk_size: FILE_CHUNK_SIZE,
                    sha256: sha(0x11),
                    name: String::from("report.pdf"),
                    mime: String::from("application/pdf"),
                },
            ),
            (
                RELIABLE,
                encode_file_offer_broadcast(
                    9,
                    42,
                    2048,
                    FILE_CHUNK_SIZE,
                    sha(0x22),
                    "photo.png",
                    "image/png",
                ),
                FileMsg::FileOfferBroadcast {
                    file_id: 9,
                    sender_id: 42,
                    size_bytes: 2048,
                    chunk_size: FILE_CHUNK_SIZE,
                    sha256: sha(0x22),
                    name: String::from("photo.png"),
                    mime: String::from("image/png"),
                },
            ),
            (
                RELIABLE,
                encode_file_withdraw(9),
                FileMsg::FileWithdraw { file_id: 9 },
            ),
            (
                RELIABLE,
                encode_file_withdraw_broadcast(9, 42, WithdrawReason::SenderLeft),
                FileMsg::FileWithdrawBroadcast {
                    file_id: 9,
                    sender_id: 42,
                    reason: WithdrawReason::SenderLeft,
                },
            ),
            (
                RELIABLE,
                encode_file_pull_start(9, 10, 42, MAX_CREDITS_PER_TRANSFER),
                FileMsg::FilePullStart {
                    file_id: 9,
                    transfer_id: 10,
                    peer_id: 42,
                    initial_credits: MAX_CREDITS_PER_TRANSFER,
                },
            ),
            (
                RELIABLE,
                encode_file_ack(10, 42, 5, 0),
                FileMsg::FileAck {
                    transfer_id: 10,
                    peer_id: 42,
                    next_expected_chunk: 5,
                    grant_credits: 0,
                },
            ),
            (
                RELIABLE,
                encode_file_abort(10, 42, FileAbortReason::HashMismatch),
                FileMsg::FileAbort {
                    transfer_id: 10,
                    peer_id: 42,
                    reason: FileAbortReason::HashMismatch,
                },
            ),
            (
                RELIABLE,
                encode_file_complete(10, 42, sha(0x33)),
                FileMsg::FileComplete {
                    transfer_id: 10,
                    peer_id: 42,
                    verified_sha256: sha(0x33),
                },
            ),
            (
                FILES,
                encode_file_chunk(10, 42, 3, true, &[1, 2, 3, 4]),
                FileMsg::FileChunk {
                    transfer_id: 10,
                    dest_peer_id: 42,
                    chunk_idx: 3,
                    is_final: true,
                    data: vec![1, 2, 3, 4],
                },
            ),
        ]
    }

    #[test]
    fn limits_are_pinned_to_the_spec() {
        assert_eq!(MIN_FILE_SIZE_BYTES, 1u64);
        assert_eq!(MAX_FILE_SIZE_BYTES, 50 * 1024 * 1024);
        assert_eq!(MAX_FILE_SIZE_BYTES, 52_428_800u64);
        assert_eq!(FILE_CHUNK_SIZE, 32_768u32);
        assert_eq!(MAX_FILENAME_BYTES, 120usize);
        assert_eq!(MAX_MIME_BYTES, 96usize);
        assert_eq!(MAX_OFFERS_PER_ROOM, 100usize);
        assert_eq!(MAX_OFFERS_PER_PEER, 20usize);
        assert_eq!(MAX_CREDITS_PER_TRANSFER, 8u16);
        assert_eq!(MAX_CONCURRENT_UPLOADS_PER_SENDER, 3usize);
        assert_eq!(MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER, 3usize);
        assert_eq!(TRANSFER_STALL_TIMEOUT_MS, 15_000u64);
        assert_eq!(RESYNC_DOMAIN_FILES, 3u8);
        // The file resync domain must not collide with the canvas ones.
        assert_ne!(RESYNC_DOMAIN_FILES, crate::canvas::RESYNC_DOMAIN_WHITEBOARD);
        assert_ne!(
            RESYNC_DOMAIN_FILES,
            crate::canvas::RESYNC_DOMAIN_SCREEN_ANNOTATION
        );
    }

    #[test]
    fn opcode_values_are_pinned() {
        assert_eq!(OP_FILE_OFFER_SEND, 0x40);
        assert_eq!(OP_FILE_OFFER_BROADCAST, 0x41);
        assert_eq!(OP_FILE_WITHDRAW, 0x42);
        assert_eq!(OP_FILE_WITHDRAW_BROADCAST, 0x43);
        assert_eq!(OP_FILE_PULL_START, 0x44);
        assert_eq!(OP_FILE_ACK, 0x45);
        assert_eq!(OP_FILE_ABORT, 0x46);
        assert_eq!(OP_FILE_COMPLETE, 0x47);
        assert_eq!(OP_FILE_CHUNK, 0x48);
    }

    #[test]
    fn withdraw_and_abort_reasons_are_strict_and_numbered_from_one() {
        for reason in [
            WithdrawReason::WithdrawnBySender,
            WithdrawReason::SenderLeft,
        ] {
            assert_eq!(WithdrawReason::from_u8(reason.to_u8()), Some(reason));
        }
        assert_eq!(WithdrawReason::from_u8(0), None);
        assert_eq!(WithdrawReason::from_u8(3), None);
        assert_eq!(WithdrawReason::from_u8(255), None);

        let all_abort_reasons = [
            FileAbortReason::Cancelled,
            FileAbortReason::SenderLeft,
            FileAbortReason::OfferNotFound,
            FileAbortReason::Busy,
            FileAbortReason::SourceModified,
            FileAbortReason::HashMismatch,
            FileAbortReason::Backpressure,
            FileAbortReason::Timeout,
            FileAbortReason::ProtocolError,
            FileAbortReason::IoError,
        ];
        for (i, reason) in all_abort_reasons.iter().enumerate() {
            assert_eq!(reason.to_u8(), i as u8 + 1);
            assert_eq!(FileAbortReason::from_u8(reason.to_u8()), Some(*reason));
        }
        assert_eq!(FileAbortReason::from_u8(0), None);
        assert_eq!(FileAbortReason::from_u8(11), None);
        assert_eq!(FileAbortReason::from_u8(255), None);
    }

    #[test]
    fn every_variant_round_trips_on_its_channel() {
        for (channel, payload, expected) in every_variant_samples() {
            assert_eq!(
                decode(channel, &payload),
                Ok(expected),
                "opcode {:#04x} did not round-trip on {channel:?}",
                payload[1]
            );
        }
    }

    #[test]
    fn withdraw_broadcast_carries_both_reasons() {
        for reason in [
            WithdrawReason::WithdrawnBySender,
            WithdrawReason::SenderLeft,
        ] {
            let payload = encode_file_withdraw_broadcast(5, 6, reason);
            assert_eq!(
                decode(RELIABLE, &payload),
                Ok(FileMsg::FileWithdrawBroadcast {
                    file_id: 5,
                    sender_id: 6,
                    reason
                })
            );
        }
    }

    #[test]
    fn offer_accepts_the_size_and_string_boundaries() {
        let max_name = "n".repeat(MAX_FILENAME_BYTES);
        let max_mime = "m".repeat(MAX_MIME_BYTES);
        for (size, name, mime) in [
            (MIN_FILE_SIZE_BYTES, String::from("a"), String::new()),
            (MAX_FILE_SIZE_BYTES, max_name, max_mime),
        ] {
            let send = encode_file_offer_send(1, size, FILE_CHUNK_SIZE, sha(1), &name, &mime);
            assert_eq!(
                decode(RELIABLE, &send),
                Ok(FileMsg::FileOfferSend {
                    local_offer_seq: 1,
                    size_bytes: size,
                    chunk_size: FILE_CHUNK_SIZE,
                    sha256: sha(1),
                    name: name.clone(),
                    mime: mime.clone(),
                })
            );
            let broadcast =
                encode_file_offer_broadcast(2, 3, size, FILE_CHUNK_SIZE, sha(2), &name, &mime);
            assert_eq!(
                decode(RELIABLE, &broadcast),
                Ok(FileMsg::FileOfferBroadcast {
                    file_id: 2,
                    sender_id: 3,
                    size_bytes: size,
                    chunk_size: FILE_CHUNK_SIZE,
                    sha256: sha(2),
                    name: name.clone(),
                    mime: mime.clone(),
                })
            );
        }
    }

    #[test]
    fn offer_send_layout_is_little_endian_with_u16_prefixed_strings() {
        let payload = encode_file_offer_send(
            0x0102_0304,
            0x0102_0304_0506_0708,
            FILE_CHUNK_SIZE,
            sha(0xAB),
            "a.txt",
            "text/plain",
        );
        assert_eq!(payload[0], PROTOCOL_VERSION);
        assert_eq!(payload[1], OP_FILE_OFFER_SEND);
        assert_eq!(&payload[2..6], &0x0102_0304u32.to_le_bytes());
        assert_eq!(&payload[6..14], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(&payload[14..18], &FILE_CHUNK_SIZE.to_le_bytes());
        assert_eq!(&payload[18..50], &[0xAB; 32]);
        // Strings: u16 LE length, then UTF-8 bytes.
        assert_eq!(&payload[50..52], &5u16.to_le_bytes());
        assert_eq!(&payload[52..57], b"a.txt");
        assert_eq!(&payload[57..59], &10u16.to_le_bytes());
        assert_eq!(&payload[59..69], b"text/plain");
        assert_eq!(payload.len(), 69);
    }

    #[test]
    fn file_chunk_header_is_25_bytes_and_little_endian() {
        assert_eq!(FILE_CHUNK_HEADER_BYTES, 25);
        let data = [9u8; 4];
        let payload = encode_file_chunk(
            0x0102_0304_0506_0708,
            0x1112_1314_1516_1718,
            0xA1B2_C3D4,
            false,
            &data,
        );
        assert_eq!(payload.len(), FILE_CHUNK_HEADER_BYTES + data.len());
        assert_eq!(payload[0], PROTOCOL_VERSION);
        assert_eq!(payload[1], OP_FILE_CHUNK);
        assert_eq!(&payload[2..10], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(&payload[10..18], &0x1112_1314_1516_1718u64.to_le_bytes());
        assert_eq!(&payload[18..22], &0xA1B2_C3D4u32.to_le_bytes());
        assert_eq!(payload[22], 0, "bit 0 clear for a non-final chunk");
        assert_eq!(&payload[23..25], &4u16.to_le_bytes());
        assert_eq!(&payload[25..], &data);
    }

    #[test]
    fn file_chunk_carries_a_full_chunk_of_data_and_round_trips_exactly() {
        let data: Vec<u8> = (0..FILE_CHUNK_SIZE).map(|i| (i % 251) as u8).collect();
        let payload = encode_file_chunk(1, 2, 0, true, &data);
        assert_eq!(
            payload.len(),
            FILE_CHUNK_HEADER_BYTES + FILE_CHUNK_SIZE as usize
        );
        assert_eq!(payload[22], 1, "bit 0 set for the final chunk");
        assert_eq!(&payload[23..25], &(FILE_CHUNK_SIZE as u16).to_le_bytes());
        assert_eq!(
            decode(FILES, &payload),
            Ok(FileMsg::FileChunk {
                transfer_id: 1,
                dest_peer_id: 2,
                chunk_idx: 0,
                is_final: true,
                data,
            })
        );
    }

    #[test]
    fn decode_refuses_out_of_range_sizes_and_chunk_sizes() {
        for size in [0u64, MAX_FILE_SIZE_BYTES + 1] {
            assert_eq!(
                decode(
                    RELIABLE,
                    &encode_file_offer_send(0, size, FILE_CHUNK_SIZE, sha(0), "a", "")
                ),
                Err(FileDecodeError::BadSize),
                "offer send size {size} accepted"
            );
            assert_eq!(
                decode(
                    RELIABLE,
                    &encode_file_offer_broadcast(1, 2, size, FILE_CHUNK_SIZE, sha(0), "a", "")
                ),
                Err(FileDecodeError::BadSize),
                "offer broadcast size {size} accepted"
            );
        }
        for chunk_size in [0u32, FILE_CHUNK_SIZE - 1, FILE_CHUNK_SIZE + 1] {
            assert_eq!(
                decode(
                    RELIABLE,
                    &encode_file_offer_send(0, 1, chunk_size, sha(0), "a", "")
                ),
                Err(FileDecodeError::BadChunkSize),
                "chunk size {chunk_size} accepted"
            );
        }
    }

    #[test]
    fn decode_refuses_bad_names_and_mimes() {
        let too_long_name = "n".repeat(MAX_FILENAME_BYTES + 1);
        for name in [String::new(), too_long_name] {
            assert_eq!(
                decode(
                    RELIABLE,
                    &encode_file_offer_send(0, 1, FILE_CHUNK_SIZE, sha(0), &name, "")
                ),
                Err(FileDecodeError::BadName),
                "name of {} bytes accepted",
                name.len()
            );
        }
        // Name "a", mime "": the name byte sits at offset 52 (after the two
        // envelope bytes, four fixed fields and the u16 length prefix).
        let mut invalid_utf8_name = encode_file_offer_send(0, 1, FILE_CHUNK_SIZE, sha(0), "a", "");
        invalid_utf8_name[52] = 0xFF;
        assert_eq!(
            decode(RELIABLE, &invalid_utf8_name),
            Err(FileDecodeError::BadName)
        );

        let too_long_mime = "m".repeat(MAX_MIME_BYTES + 1);
        assert_eq!(
            decode(
                RELIABLE,
                &encode_file_offer_send(0, 1, FILE_CHUNK_SIZE, sha(0), "a", &too_long_mime)
            ),
            Err(FileDecodeError::BadMime)
        );
        // Name "a", mime "b": the mime byte sits at offset 55.
        let mut invalid_utf8_mime = encode_file_offer_send(0, 1, FILE_CHUNK_SIZE, sha(0), "a", "b");
        invalid_utf8_mime[55] = 0xFF;
        assert_eq!(
            decode(RELIABLE, &invalid_utf8_mime),
            Err(FileDecodeError::BadMime)
        );
    }

    #[test]
    fn decode_refuses_bad_credits() {
        for credits in [0u16, MAX_CREDITS_PER_TRANSFER + 1] {
            assert_eq!(
                decode(RELIABLE, &encode_file_pull_start(1, 2, 3, credits)),
                Err(FileDecodeError::BadCredits),
                "pull start credits {credits} accepted"
            );
        }
        assert_eq!(
            decode(
                RELIABLE,
                &encode_file_ack(1, 2, 0, MAX_CREDITS_PER_TRANSFER + 1)
            ),
            Err(FileDecodeError::BadCredits)
        );
        // An ack may grant zero credits (a pure progress report); a pull
        // start may not open a transfer with none.
        assert!(decode(RELIABLE, &encode_file_ack(1, 2, 0, 0)).is_ok());
        assert!(decode(RELIABLE, &encode_file_ack(1, 2, 0, 8)).is_ok());
        assert!(decode(RELIABLE, &encode_file_pull_start(1, 2, 3, 1)).is_ok());
    }

    #[test]
    fn decode_refuses_bad_chunk_data_lengths() {
        // data_len 0: an empty chunk is never legal.
        assert_eq!(
            decode(FILES, &encode_file_chunk(1, 2, 0, false, &[])),
            Err(FileDecodeError::BadData)
        );
        // A header claiming more than one chunk can carry is refused before
        // the missing bytes are noticed.
        let mut over = Vec::new();
        over.extend_from_slice(&[PROTOCOL_VERSION, OP_FILE_CHUNK]);
        over.extend_from_slice(&1u64.to_le_bytes());
        over.extend_from_slice(&2u64.to_le_bytes());
        over.extend_from_slice(&0u32.to_le_bytes());
        over.push(0);
        over.extend_from_slice(&(FILE_CHUNK_SIZE as u16 + 1).to_le_bytes());
        assert_eq!(decode(FILES, &over), Err(FileDecodeError::BadData));
        // data_len disagreeing with the bytes present, in both directions:
        // the low byte of the u16 sits at offset 23.
        let mut short = encode_file_chunk(1, 2, 0, false, &[1, 2, 3]);
        short[23] = 4;
        assert_eq!(decode(FILES, &short), Err(FileDecodeError::BadData));
        let mut long = encode_file_chunk(1, 2, 0, false, &[1, 2, 3]);
        long[23] = 2;
        assert_eq!(decode(FILES, &long), Err(FileDecodeError::BadData));
        // A one-byte chunk is legal: the minimum is 1, not 0.
        assert!(decode(FILES, &encode_file_chunk(1, 2, 0, false, &[7])).is_ok());
    }

    #[test]
    fn decode_refuses_bad_enum_and_flag_values() {
        // Withdraw reason at offset 18 (after the two ids).
        for reason in [0u8, 3, 255] {
            let mut payload = encode_file_withdraw_broadcast(1, 2, WithdrawReason::SenderLeft);
            payload[18] = reason;
            assert_eq!(
                decode(RELIABLE, &payload),
                Err(FileDecodeError::BadFlag),
                "withdraw reason {reason} accepted"
            );
        }
        // Abort reason at offset 18 too.
        for reason in [0u8, 11, 255] {
            let mut payload = encode_file_abort(1, 2, FileAbortReason::Timeout);
            payload[18] = reason;
            assert_eq!(
                decode(RELIABLE, &payload),
                Err(FileDecodeError::BadFlag),
                "abort reason {reason} accepted"
            );
        }
        // Chunk flags at offset 22: only bit 0 is defined.
        for flags in [0x02u8, 0x80, 0xFF] {
            let mut payload = encode_file_chunk(1, 2, 0, false, &[1]);
            payload[22] = flags;
            assert_eq!(
                decode(FILES, &payload),
                Err(FileDecodeError::BadFlag),
                "chunk flags {flags:#04x} accepted"
            );
        }
    }

    #[test]
    fn decode_refuses_each_family_on_the_wrong_channel() {
        let reliable_payloads: Vec<Vec<u8>> = vec![
            encode_file_offer_send(0, 1, FILE_CHUNK_SIZE, sha(0), "a", ""),
            encode_file_offer_broadcast(1, 2, 1, FILE_CHUNK_SIZE, sha(0), "a", ""),
            encode_file_withdraw(1),
            encode_file_withdraw_broadcast(1, 2, WithdrawReason::WithdrawnBySender),
            encode_file_pull_start(1, 2, 3, 1),
            encode_file_ack(1, 2, 0, 1),
            encode_file_abort(1, 2, FileAbortReason::Cancelled),
            encode_file_complete(1, 2, sha(0)),
        ];
        for payload in &reliable_payloads {
            for channel in [DataChannelKind::Realtime, FILES] {
                assert_eq!(
                    decode(channel, payload),
                    Err(FileDecodeError::WrongChannel),
                    "opcode {:#04x} accepted on {channel:?}",
                    payload[1]
                );
            }
        }
        let chunk = encode_file_chunk(1, 2, 0, false, &[1]);
        for channel in [DataChannelKind::Realtime, RELIABLE] {
            assert_eq!(
                decode(channel, &chunk),
                Err(FileDecodeError::WrongChannel),
                "0x48 accepted on {channel:?}"
            );
        }
    }

    #[test]
    fn channel_pairing_is_checked_before_the_body() {
        // Two-byte headers: nothing of the body is present, yet the channel
        // refusal comes first.
        let offer = encode_file_offer_send(0, 1, FILE_CHUNK_SIZE, sha(0), "a", "");
        assert_eq!(
            decode(FILES, &offer[..2]),
            Err(FileDecodeError::WrongChannel)
        );
        let chunk = encode_file_chunk(1, 2, 0, false, &[1]);
        assert_eq!(
            decode(RELIABLE, &chunk[..2]),
            Err(FileDecodeError::WrongChannel)
        );
    }

    #[test]
    fn decode_refuses_short_versionless_and_unknown_payloads() {
        assert_eq!(decode(RELIABLE, &[]), Err(FileDecodeError::TooShort));
        assert_eq!(
            decode(RELIABLE, &[PROTOCOL_VERSION]),
            Err(FileDecodeError::TooShort)
        );
        assert_eq!(
            decode(RELIABLE, &[2, OP_FILE_OFFER_SEND]),
            Err(FileDecodeError::BadVersion)
        );
        assert_eq!(
            decode(FILES, &[0, OP_FILE_CHUNK]),
            Err(FileDecodeError::BadVersion)
        );
        // 0x49..=0x4F are reserved but unassigned: still unknown today.
        for opcode in [0x00u8, 0x3F, 0x49, 0x4F, 0x50, 0xFF] {
            assert_eq!(
                decode(RELIABLE, &[PROTOCOL_VERSION, opcode]),
                Err(FileDecodeError::UnknownOpcode(opcode)),
                "opcode {opcode:#04x} was not refused as unknown"
            );
        }
    }

    #[test]
    fn every_prefix_of_every_variant_is_refused() {
        for (channel, payload, _) in every_variant_samples() {
            for len in 0..payload.len() {
                assert!(
                    decode(channel, &payload[..len]).is_err(),
                    "prefix of {len} bytes of opcode {:#04x} decoded without error",
                    payload[1]
                );
            }
        }
    }

    #[test]
    fn decode_refuses_trailing_bytes() {
        for (channel, payload, _) in every_variant_samples() {
            let opcode = payload[1];
            let mut trailed = payload;
            trailed.push(0);
            // A chunk's data_len must equal the bytes carried, so an extra
            // byte there is BadData; every other message sees BadLength.
            let expected = if channel == FILES {
                FileDecodeError::BadData
            } else {
                FileDecodeError::BadLength
            };
            assert_eq!(
                decode(channel, &trailed),
                Err(expected),
                "trailing byte accepted for opcode {opcode:#04x} on {channel:?}"
            );
        }
    }

    #[test]
    fn arbitrary_bodies_never_panic() {
        // No assertion on the result: the point is that no length or byte
        // pattern of any opcode on any channel can panic the decoder.
        let opcodes = [
            OP_FILE_OFFER_SEND,
            OP_FILE_OFFER_BROADCAST,
            OP_FILE_WITHDRAW,
            OP_FILE_WITHDRAW_BROADCAST,
            OP_FILE_PULL_START,
            OP_FILE_ACK,
            OP_FILE_ABORT,
            OP_FILE_COMPLETE,
            OP_FILE_CHUNK,
            0x49,
            0xFF,
        ];
        for opcode in opcodes {
            for len in 0..=72usize {
                let mut payload = vec![PROTOCOL_VERSION, opcode];
                payload.extend((0..len).map(|i| ((i * 37 + 11) % 256) as u8));
                for channel in [DataChannelKind::Realtime, RELIABLE, FILES] {
                    let _ = decode(channel, &payload);
                }
            }
        }
    }
}
