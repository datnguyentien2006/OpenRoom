//! Per-transfer credit and acknowledgement state machines.
//!
//! One [`OutgoingTransfer`] is one file going to one receiver. The
//! receiver grants credits ([`OutgoingTransfer::grant`]); a sender may
//! hold at most [`MAX_CREDITS_PER_TRANSFER`], and every
//! [`OutgoingTransfer::take_chunk_slot`] spends one and hands back the
//! chunk index to send. [`OutgoingTransfer::is_stalled`] is the timeout
//! check, against the caller's clock.
//!
//! One [`IncomingTransfer`] is the receiving side of the same transfer.
//! Chunks must arrive in index order, are hashed as they land, and every
//! [`ACK_EVERY_CHUNKS`] accepted chunks the outcome carries an ack that
//! grants [`ACK_GRANT`] credits back, keeping a full window full without
//! an ack per chunk. [`IncomingTransfer::finalize`] returns the SHA-256
//! over everything received.
//!
//! Both are pure: no socket, no clock (every time-dependent call takes
//! `now_ms`), no `unsafe`. The caller owns I/O and drives the state.

use sha2::{Digest, Sha256};

use super::{FILE_CHUNK_SIZE, MAX_CREDITS_PER_TRANSFER, TRANSFER_STALL_TIMEOUT_MS};

/// Accepted chunks between acks.
pub const ACK_EVERY_CHUNKS: u16 = 4;
/// Credits an ack grants.
pub const ACK_GRANT: u16 = 4;

/// Number of [`FILE_CHUNK_SIZE`] chunks a file of `size_bytes` needs.
///
/// Rounds up: an exact multiple is that many chunks, anything larger needs
/// one more for the tail. Saturates at [`u32::MAX`] rather than wrapping.
pub fn chunk_count(size_bytes: u64) -> u32 {
    let chunks = size_bytes.div_ceil(FILE_CHUNK_SIZE as u64);
    chunks.min(u64::from(u32::MAX)) as u32
}

/// How many chunks a credit window lets travel before an ack is needed:
/// the window clamped to [`MAX_CREDITS_PER_TRANSFER`].
pub fn chunks_in_flight(window: u16) -> u16 {
    window.min(MAX_CREDITS_PER_TRANSFER)
}

/// The sending side of one transfer: how far it has got, how many credits
/// a receiver has granted, and when it last moved.
///
/// `next_seq` is the sequence number for the next chunk message; it
/// advances with every slot taken, so a retransmission of the same chunk
/// index can still carry a fresh sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutgoingTransfer {
    pub transfer_id: u64,
    pub file_id: u64,
    pub receiver_id: u64,
    pub total_chunks: u32,
    pub next_chunk_to_send: u32,
    /// Credits the receiver has granted and not yet spent; never above
    /// [`MAX_CREDITS_PER_TRANSFER`].
    pub credits_remaining: u16,
    pub last_activity_ms: u64,
    pub declared_sha256: [u8; 32],
    pub next_seq: u32,
}

impl OutgoingTransfer {
    /// A transfer that has sent nothing yet and holds no credits; the
    /// receiver grants the first window.
    pub fn new(
        transfer_id: u64,
        file_id: u64,
        receiver_id: u64,
        total_chunks: u32,
        declared_sha256: [u8; 32],
        now_ms: u64,
    ) -> Self {
        Self {
            transfer_id,
            file_id,
            receiver_id,
            total_chunks,
            next_chunk_to_send: 0,
            credits_remaining: 0,
            last_activity_ms: now_ms,
            declared_sha256,
            next_seq: 0,
        }
    }

    /// Add credits from a receiver grant, clamped to
    /// [`MAX_CREDITS_PER_TRANSFER`] in total.
    pub fn grant(&mut self, credits: u16) {
        self.credits_remaining = self
            .credits_remaining
            .saturating_add(credits)
            .min(MAX_CREDITS_PER_TRANSFER);
    }

    /// Whether a chunk can be sent now: a credit is available and chunks
    /// remain.
    pub fn can_send(&self) -> bool {
        self.credits_remaining > 0 && self.next_chunk_to_send < self.total_chunks
    }

    /// Spend one credit and return the chunk index to send, or `None` when
    /// [`Self::can_send`] is false.
    pub fn take_chunk_slot(&mut self) -> Option<u32> {
        if !self.can_send() {
            return None;
        }
        self.credits_remaining -= 1;
        let chunk_idx = self.next_chunk_to_send;
        self.next_chunk_to_send += 1;
        self.next_seq = self.next_seq.wrapping_add(1);
        Some(chunk_idx)
    }

    /// Record activity at `now_ms` (a chunk sent, an ack received).
    pub fn note_activity(&mut self, now_ms: u64) {
        self.last_activity_ms = now_ms;
    }

    /// Whether the transfer has been silent for at least
    /// [`TRANSFER_STALL_TIMEOUT_MS`]. A `now_ms` earlier than the last
    /// activity (a regressed clock) is an age of zero, never a
    /// wraparound.
    pub fn is_stalled(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.last_activity_ms) >= TRANSFER_STALL_TIMEOUT_MS
    }

    /// Whether every chunk has been handed out.
    pub fn is_complete(&self) -> bool {
        self.next_chunk_to_send >= self.total_chunks
    }

    /// Chunks still to hand out.
    pub fn chunks_remaining(&self) -> u32 {
        self.total_chunks.saturating_sub(self.next_chunk_to_send)
    }
}

/// What one accepted chunk produced: an ack to send back, if the window
/// says one is due, and whether the transfer is complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkOutcome {
    /// Ack to send: `(next expected chunk index, credits granted)`.
    pub ack_due: Option<(u32, u16)>,
    /// The sender marked this chunk final and every declared byte has
    /// landed.
    pub complete: bool,
}

/// Why a chunk was refused. A refusal changes no state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncomingError {
    /// The chunk index is not the next one expected.
    OutOfOrder,
    /// The payload exceeds [`FILE_CHUNK_SIZE`] or the declared file size.
    Oversize,
    /// [`IncomingTransfer::finalize`] before every declared byte arrived.
    Incomplete,
    /// The received bytes do not hash to the declared SHA-256.
    DigestMismatch,
}

/// The receiving side of one transfer: the next chunk expected, bytes and
/// digest accumulated so far, and the ack window.
///
/// The hasher is private state; the fields the caller needs to act on are
/// public. `new` starts at chunk 0 with an empty digest.
pub struct IncomingTransfer {
    pub transfer_id: u64,
    pub file_id: u64,
    pub sender_id: u64,
    pub declared_size: u64,
    /// All-zero means the sender announced no digest.
    pub declared_sha256: [u8; 32],
    pub expected_chunk_idx: u32,
    pub received_bytes: u64,
    pub chunks_since_ack: u16,
    pub last_activity_ms: u64,
    hasher: Sha256,
}

impl IncomingTransfer {
    /// Start receiving `declared_size` bytes from `sender_id`.
    ///
    /// The wire's own size bounds
    /// (`MIN_FILE_SIZE_BYTES`/`MAX_FILE_SIZE_BYTES`) are the caller's check
    /// before this point; here the declared size is only the budget chunks
    /// are counted against.
    pub fn new(
        transfer_id: u64,
        file_id: u64,
        sender_id: u64,
        declared_size: u64,
        declared_sha256: [u8; 32],
        now_ms: u64,
    ) -> Self {
        Self {
            transfer_id,
            file_id,
            sender_id,
            declared_size,
            declared_sha256,
            expected_chunk_idx: 0,
            received_bytes: 0,
            chunks_since_ack: 0,
            last_activity_ms: now_ms,
            hasher: Sha256::new(),
        }
    }

    /// Take the next chunk.
    ///
    /// [`IncomingError::OutOfOrder`] unless `chunk_idx` is
    /// [`Self::expected_chunk_idx`]; [`IncomingError::Oversize`] when the
    /// payload is longer than [`FILE_CHUNK_SIZE`] or would pass
    /// `declared_size`. Both leave the transfer untouched. An accepted
    /// chunk is hashed, advances the expected index, and every
    /// [`ACK_EVERY_CHUNKS`] chunks yields an ack of `(next expected,
    /// granted)` in the outcome, granting [`ACK_GRANT`] credits.
    pub fn accept_chunk(
        &mut self,
        chunk_idx: u32,
        data: &[u8],
        is_final: bool,
    ) -> Result<ChunkOutcome, IncomingError> {
        if chunk_idx != self.expected_chunk_idx {
            return Err(IncomingError::OutOfOrder);
        }
        let new_total = self.received_bytes.saturating_add(data.len() as u64);
        if data.len() > FILE_CHUNK_SIZE || new_total > self.declared_size {
            return Err(IncomingError::Oversize);
        }
        self.hasher.update(data);
        self.received_bytes = new_total;
        self.expected_chunk_idx = self.expected_chunk_idx.saturating_add(1);
        self.chunks_since_ack = self.chunks_since_ack.saturating_add(1);
        let ack_due = if self.chunks_since_ack >= ACK_EVERY_CHUNKS {
            self.chunks_since_ack = 0;
            Some((self.expected_chunk_idx, ACK_GRANT))
        } else {
            None
        };
        Ok(ChunkOutcome {
            ack_due,
            complete: is_final && self.received_bytes == self.declared_size,
        })
    }

    /// The SHA-256 over everything received so far.
    ///
    /// [`IncomingError::Incomplete`] until every declared byte has
    /// arrived. A non-zero [`Self::declared_sha256`] is also compared, and
    /// a mismatch is [`IncomingError::DigestMismatch`]; all-zero means the
    /// sender announced no digest, so only the length is enforced.
    pub fn finalize(&mut self) -> Result<[u8; 32], IncomingError> {
        if self.received_bytes != self.declared_size {
            return Err(IncomingError::Incomplete);
        }
        let hashed = self.hasher.clone().finalize();
        let mut digest = [0u8; 32];
        digest.copy_from_slice(&hashed);
        if self.declared_sha256 != [0u8; 32] && digest != self.declared_sha256 {
            return Err(IncomingError::DigestMismatch);
        }
        Ok(digest)
    }

    /// Record activity at `now_ms` (a chunk accepted, an ack sent).
    pub fn note_activity(&mut self, now_ms: u64) {
        self.last_activity_ms = now_ms;
    }

    /// Whether the transfer has been silent for at least
    /// [`TRANSFER_STALL_TIMEOUT_MS`]; a regressed clock is an age of zero.
    pub fn is_stalled(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.last_activity_ms) >= TRANSFER_STALL_TIMEOUT_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add((i % 251) as u8))
            .collect()
    }

    fn digest(data: &[u8]) -> [u8; 32] {
        let hashed = Sha256::digest(data);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&hashed);
        bytes
    }

    #[test]
    fn incoming_single_byte_file_completes_and_hashes() {
        let data = [0xABu8];
        let mut transfer = IncomingTransfer::new(1, 10, 7, 1, digest(&data), 0);
        let outcome = transfer.accept_chunk(0, &data, true).expect("chunk 0");
        assert!(outcome.complete);
        assert_eq!(outcome.ack_due, None);
        assert_eq!(transfer.finalize(), Ok(digest(&data)));
    }

    #[test]
    fn incoming_exact_chunk_of_32768_is_one_chunk() {
        let data = payload(FILE_CHUNK_SIZE, 3);
        assert_eq!(chunk_count(data.len() as u64), 1);
        let mut transfer = IncomingTransfer::new(2, 11, 7, data.len() as u64, digest(&data), 0);
        let outcome = transfer.accept_chunk(0, &data, true).expect("chunk 0");
        assert!(outcome.complete);
        assert_eq!(transfer.finalize(), Ok(digest(&data)));
    }

    #[test]
    fn incoming_32769_bytes_arrives_in_two_chunks() {
        let data = payload(FILE_CHUNK_SIZE + 1, 5);
        assert_eq!(chunk_count(data.len() as u64), 2);
        let mut transfer = IncomingTransfer::new(3, 12, 8, data.len() as u64, digest(&data), 0);
        let first = transfer
            .accept_chunk(0, &data[..FILE_CHUNK_SIZE], false)
            .expect("chunk 0");
        assert!(!first.complete);
        assert_eq!(transfer.expected_chunk_idx, 1);
        let second = transfer
            .accept_chunk(1, &data[FILE_CHUNK_SIZE..], true)
            .expect("chunk 1");
        assert!(second.complete);
        assert_eq!(transfer.finalize(), Ok(digest(&data)));
    }

    #[test]
    fn incoming_256k_acks_every_four_chunks() {
        let data = payload(256 * 1024, 7);
        assert_eq!(chunk_count(data.len() as u64), 8);
        let mut transfer = IncomingTransfer::new(4, 13, 9, data.len() as u64, digest(&data), 0);
        for (index, chunk) in data.chunks(FILE_CHUNK_SIZE).enumerate() {
            let outcome = transfer
                .accept_chunk(index as u32, chunk, index == 7)
                .expect("in-order chunk");
            match index {
                3 => assert_eq!(outcome.ack_due, Some((4, 4))),
                7 => assert_eq!(outcome.ack_due, Some((8, 4))),
                _ => assert_eq!(outcome.ack_due, None),
            }
            assert_eq!(outcome.complete, index == 7);
        }
        assert_eq!(transfer.finalize(), Ok(digest(&data)));
    }

    #[test]
    fn incoming_out_of_order_chunk_is_refused_without_state_change() {
        let data = payload(64, 1);
        let mut transfer = IncomingTransfer::new(5, 14, 7, 64, digest(&data), 0);
        assert_eq!(
            transfer.accept_chunk(1, &data[32..], false),
            Err(IncomingError::OutOfOrder)
        );
        assert_eq!(transfer.expected_chunk_idx, 0);
        assert_eq!(transfer.received_bytes, 0);
        assert!(transfer.accept_chunk(0, &data[..32], false).is_ok());
        // A duplicate of an already-taken chunk is out of order too.
        assert_eq!(
            transfer.accept_chunk(0, &data[..32], false),
            Err(IncomingError::OutOfOrder)
        );
    }

    #[test]
    fn incoming_oversize_chunk_is_refused_without_state_change() {
        let data = payload(4, 9);
        let mut transfer = IncomingTransfer::new(6, 15, 7, 3, [0u8; 32], 0);
        assert_eq!(
            transfer.accept_chunk(0, &data, false),
            Err(IncomingError::Oversize)
        );
        assert_eq!(transfer.received_bytes, 0);
        assert_eq!(transfer.expected_chunk_idx, 0);
        // A payload over the wire chunk size is refused even when the
        // declared size would have room for it.
        let big = payload(FILE_CHUNK_SIZE + 1, 1);
        let mut oversized = IncomingTransfer::new(7, 16, 7, big.len() as u64, [0u8; 32], 0);
        assert_eq!(
            oversized.accept_chunk(0, &big, false),
            Err(IncomingError::Oversize)
        );
    }

    #[test]
    fn incoming_finalize_requires_every_byte_and_the_declared_digest() {
        let data = payload(100, 2);
        let mut transfer = IncomingTransfer::new(8, 17, 7, 100, digest(&data), 0);
        transfer
            .accept_chunk(0, &data[..50], false)
            .expect("chunk 0");
        assert_eq!(transfer.finalize(), Err(IncomingError::Incomplete));
        transfer
            .accept_chunk(1, &data[50..], true)
            .expect("chunk 1");
        assert_eq!(transfer.finalize(), Ok(digest(&data)));
        // A wrong declaration is caught...
        let mut wrong = IncomingTransfer::new(9, 18, 7, 100, [0xEE; 32], 0);
        wrong.accept_chunk(0, &data, true).expect("chunk 0");
        assert_eq!(wrong.finalize(), Err(IncomingError::DigestMismatch));
        // ...and an all-zero declaration means "unknown", not "mismatch".
        let mut unknown = IncomingTransfer::new(10, 19, 7, 100, [0u8; 32], 0);
        unknown.accept_chunk(0, &data, true).expect("chunk 0");
        assert_eq!(unknown.finalize(), Ok(digest(&data)));
    }

    fn outgoing(total_chunks: u32) -> OutgoingTransfer {
        OutgoingTransfer::new(1, 42, 8, total_chunks, [0u8; 32], 1_000)
    }

    #[test]
    fn outgoing_grant_clamps_to_the_window() {
        let mut transfer = outgoing(10);
        assert!(!transfer.can_send());
        transfer.grant(5);
        assert_eq!(transfer.credits_remaining, 5);
        transfer.grant(10);
        assert_eq!(transfer.credits_remaining, MAX_CREDITS_PER_TRANSFER);
        transfer.grant(0);
        assert_eq!(transfer.credits_remaining, MAX_CREDITS_PER_TRANSFER);
    }

    #[test]
    fn outgoing_eight_slots_then_the_window_is_spent() {
        let mut transfer = outgoing(10);
        transfer.grant(MAX_CREDITS_PER_TRANSFER);
        for expected in 0..8 {
            assert_eq!(transfer.take_chunk_slot(), Some(expected));
        }
        assert!(!transfer.can_send());
        assert_eq!(transfer.take_chunk_slot(), None);
        assert_eq!(transfer.next_seq, 8);
        // Running out of chunks ends the sendable state too.
        let mut small = outgoing(2);
        small.grant(8);
        assert_eq!(small.take_chunk_slot(), Some(0));
        assert_eq!(small.take_chunk_slot(), Some(1));
        assert!(small.is_complete());
        assert_eq!(small.chunks_remaining(), 0);
        assert!(!small.can_send());
        assert_eq!(small.take_chunk_slot(), None);
    }

    #[test]
    fn outgoing_stall_boundary_is_exactly_the_timeout() {
        let mut transfer = outgoing(1);
        assert!(!transfer.is_stalled(1_000 + TRANSFER_STALL_TIMEOUT_MS - 1));
        assert!(transfer.is_stalled(1_000 + TRANSFER_STALL_TIMEOUT_MS));
        transfer.note_activity(20_000);
        assert!(!transfer.is_stalled(20_000));
        assert!(transfer.is_stalled(20_000 + TRANSFER_STALL_TIMEOUT_MS));
        // A regressed clock is an age of zero, not a wraparound.
        assert!(!transfer.is_stalled(0));
    }

    #[test]
    fn incoming_stall_boundary_is_exactly_the_timeout() {
        let mut transfer = IncomingTransfer::new(1, 2, 7, 10, [0u8; 32], 5_000);
        assert!(!transfer.is_stalled(5_000 + TRANSFER_STALL_TIMEOUT_MS - 1));
        assert!(transfer.is_stalled(5_000 + TRANSFER_STALL_TIMEOUT_MS));
        transfer.note_activity(90_000);
        assert!(!transfer.is_stalled(90_000));
        assert!(transfer.is_stalled(90_000 + TRANSFER_STALL_TIMEOUT_MS));
    }

    #[test]
    fn chunk_math_rounds_up_and_the_window_caps() {
        assert_eq!(chunk_count(0), 0);
        assert_eq!(chunk_count(1), 1);
        assert_eq!(chunk_count(FILE_CHUNK_SIZE as u64), 1);
        assert_eq!(chunk_count(FILE_CHUNK_SIZE as u64 + 1), 2);
        assert_eq!(chunk_count(256 * 1024), 8);
        assert_eq!(chunks_in_flight(0), 0);
        assert_eq!(chunks_in_flight(4), 4);
        assert_eq!(chunks_in_flight(20), MAX_CREDITS_PER_TRANSFER);
    }
}
