//! The SFU's authoritative file-transfer catalog for one room (Phase 3).
//!
//! This is the sticky state behind the file wire format in
//! `openroom_proto::files`, the file counterpart of [`crate::whiteboard`] and
//! [`crate::annotation`]. The SFU (`crate::sfu`) owns one
//! [`FileRoomCatalog`] per room, keyed by the room id carried on the accepted
//! media session, and applies every accepted client op here before relaying.
//!
//! Identity is never taken from a payload: the caller passes the actor id it
//! derived from the sender's authenticated participant label
//! (`sender_id_for_participant`), and the catalog stamps that id into every
//! frame it emits -- the offer broadcast's `sender_id`, the pull's `peer_id`,
//! and the abort/ack/complete `peer_id`. A client's own `peer_id` field is
//! ignored entirely.
//!
//! ## What the catalog holds
//!
//! * `offers`: the room-wide offer list, keyed by the SFU-minted `file_id`
//!   (`BTreeMap`, so late-joiner replay and withdrawal are in id order).
//!   Minting is monotonic and non-zero: `0` is reserved for "no file" and is
//!   skipped on wrap, exactly like the annotation share session.
//! * `active`: one entry per running transfer, keyed by `transfer_id`,
//!   naming both ends by label and id. It is what makes chunk relay
//!   targeted: a chunk is forwarded only when its `(sender_id, dest_id,
//!   transfer_id)` triple matches a registered transfer, so a peer cannot
//!   inject chunks into someone else's download by guessing an id.
//!
//! ## Bounds
//!
//! Offer storage is capped at [`MAX_OFFERS_PER_ROOM`] per room and
//! [`MAX_OFFERS_PER_PEER`] per sender, and running transfers at
//! [`MAX_CONCURRENT_UPLOADS_PER_SENDER`] per sender and
//! [`MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER`] per receiver, so a hostile peer
//! cannot grow memory or fan-out work without limit. Offer metadata is
//! validated here (`1..=MAX_FILE_SIZE_BYTES`, a [`FILE_CHUNK_SIZE`] chunk,
//! a non-empty NUL-free name of at most `MAX_FILENAME_BYTES`, a MIME type of
//! at most `MAX_MIME_BYTES`) even though the wire decoder checks the same
//! ranges: the catalog is also fed by internal callers (tests, future
//! local-file paths) that never went through `decode`.
//!
//! ## Rate limiting
//!
//! [`OfferRateLimiter`] is the per-peer offer bucket (5 offers per 10 s,
//! burst 5) the SFU holds per label. It lives here because the whiteboard's
//! `TokenBucket` is private to that module; the discipline is the same
//! integer-millitoken one documented there.

use std::collections::BTreeMap;
use std::time::Instant;

use openroom_proto::files::{
    FILE_CHUNK_SIZE, FileAbortReason, MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER,
    MAX_CONCURRENT_UPLOADS_PER_SENDER, MAX_CREDITS_PER_TRANSFER, MAX_FILE_SIZE_BYTES,
    MAX_FILENAME_BYTES, MAX_MIME_BYTES, MAX_OFFERS_PER_PEER, MAX_OFFERS_PER_ROOM,
    MIN_FILE_SIZE_BYTES, WithdrawReason, encode_file_abort, encode_file_ack, encode_file_complete,
    encode_file_offer_broadcast, encode_file_pull_start, encode_file_withdraw_broadcast,
};

/// Why a file op was refused. The SFU maps each variant to a DEBUG line and a
/// counter; none of them disconnects the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FtReject {
    /// The actor is not a leg the op belongs to: someone else's offer, a
    /// pull of one's own file, or an ack/complete from the sender side.
    PermissionDenied,
    /// No such offer or transfer (already withdrawn, aborted, or never
    /// registered).
    NotFound,
    /// A concurrency cap: 3 uploads per sender or 3 downloads per receiver.
    Busy,
    /// Malformed for this state: bad size/chunk/name/MIME, a duplicate
    /// transfer id, or a chunk index past the offered file.
    Invalid,
    /// Offer storage is full: 100 per room or 20 per peer.
    Cap,
}

/// One outstanding offer, as the SFU catalog holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferEntry {
    /// The room-wide id the SFU minted for this offer.
    pub file_id: u64,
    /// The offering participant's label.
    pub sender_label: String,
    /// `sender_id_for_participant(sender_label)`, the id every relayed
    /// frame carries.
    pub sender_id: u64,
    pub size_bytes: u64,
    pub chunk_size: u32,
    pub sha256: [u8; 32],
    pub name: String,
    pub mime: String,
}

/// One running transfer: the file, both ends, and the id both legs use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveTransfer {
    /// The receiver's id for this transfer, unique within the room while it
    /// runs (the key of the active map).
    pub transfer_id: u64,
    /// The offer being transferred.
    pub file_id: u64,
    pub sender_label: String,
    pub sender_id: u64,
    pub receiver_label: String,
    pub receiver_id: u64,
}

/// The authoritative file-transfer catalog of one room.
#[derive(Clone, Debug, Default)]
pub struct FileRoomCatalog {
    offers: BTreeMap<u64, OfferEntry>,
    active: BTreeMap<u64, ActiveTransfer>,
    /// Last minted file id; `0` is skipped on wrap so it is never handed out.
    next_file_id: u64,
    /// Bumped on every accepted change; purely informational today.
    revision: u64,
}

impl FileRoomCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Offers held, room-wide.
    pub fn offer_count(&self) -> usize {
        self.offers.len()
    }

    /// Transfers running, room-wide.
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Transfers `sender_label` is uploading.
    pub fn active_count_for_sender(&self, sender_label: &str) -> usize {
        self.active
            .values()
            .filter(|a| a.sender_label == sender_label)
            .count()
    }

    /// Transfers `receiver_label` is downloading.
    pub fn active_count_for_receiver(&self, receiver_label: &str) -> usize {
        self.active
            .values()
            .filter(|a| a.receiver_label == receiver_label)
            .count()
    }

    /// Whether the catalog holds any state naming `label` (as an offer's
    /// sender or either end of a transfer). The reap pass uses it to settle a
    /// departed label whose client legs are already gone.
    pub fn has_peer(&self, label: &str) -> bool {
        self.offers.values().any(|o| o.sender_label == label)
            || self
                .active
                .values()
                .any(|a| a.sender_label == label || a.receiver_label == label)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// The next non-zero file id: `wrapping_add` then skip `0`, so the
    /// reserved "no file" value is never minted even after `u64::MAX`. A
    /// collision with an id minted 2^64 offers ago is accepted -- the id
    /// space is effectively inexhaustible in one room's lifetime.
    fn mint_file_id(&mut self) -> u64 {
        loop {
            self.next_file_id = self.next_file_id.wrapping_add(1);
            if self.next_file_id != 0 {
                return self.next_file_id;
            }
        }
    }

    /// Admit one offer and return the encoded `FileOfferBroadcast` to fan out
    /// to the room.
    ///
    /// Refused ([`FtReject::Invalid`]) when `size_bytes` is outside
    /// `1..=MAX_FILE_SIZE_BYTES`, `chunk_size` is not exactly
    /// [`FILE_CHUNK_SIZE`], `name` is empty, over `MAX_FILENAME_BYTES` or
    /// contains a NUL, or `mime` is over `MAX_MIME_BYTES`; at
    /// [`MAX_OFFERS_PER_ROOM`] or [`MAX_OFFERS_PER_PEER`] offers
    /// ([`FtReject::Cap`]). There is no duplicate check: the same file may be
    /// offered twice and the caps bound the cost either way.
    #[allow(clippy::too_many_arguments)]
    pub fn offer(
        &mut self,
        sender_label: &str,
        sender_id: u64,
        size_bytes: u64,
        chunk_size: u32,
        sha256: [u8; 32],
        name: &str,
        mime: &str,
    ) -> Result<Vec<u8>, FtReject> {
        if !(MIN_FILE_SIZE_BYTES..=MAX_FILE_SIZE_BYTES).contains(&size_bytes) {
            return Err(FtReject::Invalid);
        }
        if chunk_size != FILE_CHUNK_SIZE {
            return Err(FtReject::Invalid);
        }
        if name.is_empty() || name.len() > MAX_FILENAME_BYTES || name.contains('\0') {
            return Err(FtReject::Invalid);
        }
        if mime.len() > MAX_MIME_BYTES {
            return Err(FtReject::Invalid);
        }
        if self.offers.len() >= MAX_OFFERS_PER_ROOM
            || self
                .offers
                .values()
                .filter(|o| o.sender_id == sender_id)
                .count()
                >= MAX_OFFERS_PER_PEER
        {
            return Err(FtReject::Cap);
        }
        let file_id = self.mint_file_id();
        let entry = OfferEntry {
            file_id,
            sender_label: sender_label.to_string(),
            sender_id,
            size_bytes,
            chunk_size,
            sha256,
            name: name.to_string(),
            mime: mime.to_string(),
        };
        let bytes = encode_file_offer_broadcast(
            file_id, sender_id, size_bytes, chunk_size, sha256, name, mime,
        );
        self.offers.insert(file_id, entry);
        self.changed();
        Ok(bytes)
    }

    /// Withdraw one of `sender_id`'s own offers. Returns the encoded
    /// `FileWithdrawBroadcast` (reason `WithdrawnBySender`) and, for every
    /// transfer of that file, abort frames for both legs as
    /// `(target label, bytes)` -- sender leg first, receiver leg second.
    ///
    /// Someone else's offer is [`FtReject::PermissionDenied`] and an unknown
    /// id is [`FtReject::NotFound`]; a refusal changes nothing.
    #[allow(clippy::type_complexity)]
    pub fn withdraw(
        &mut self,
        _sender_label: &str,
        sender_id: u64,
        file_id: u64,
    ) -> Result<(Vec<u8>, Vec<(String, Vec<u8>)>), FtReject> {
        let Some(entry) = self.offers.remove(&file_id) else {
            return Err(FtReject::NotFound);
        };
        if entry.sender_id != sender_id {
            // Put it back: a refused withdraw changes nothing.
            self.offers.insert(file_id, entry);
            return Err(FtReject::PermissionDenied);
        }
        self.changed();
        let broadcast = encode_file_withdraw_broadcast(
            file_id,
            entry.sender_id,
            WithdrawReason::WithdrawnBySender,
        );
        let transfers: Vec<u64> = self
            .active
            .iter()
            .filter(|(_, a)| a.file_id == file_id)
            .map(|(id, _)| *id)
            .collect();
        let mut aborts = Vec::new();
        for transfer_id in transfers {
            aborts.extend(self.take_transfer(transfer_id, FileAbortReason::Cancelled));
        }
        Ok((broadcast, aborts))
    }

    /// Open a download of `file_id` by `receiver_id`. Returns the offering
    /// sender's label and the encoded `FilePullStart` to unicast there,
    /// stamped `peer_id = receiver_id` and with `initial_credits` clamped to
    /// `1..=MAX_CREDITS_PER_TRANSFER`.
    ///
    /// Refused: an unknown offer ([`FtReject::NotFound`]), pulling one's own
    /// file ([`FtReject::PermissionDenied`]), a zero or already-running
    /// transfer id ([`FtReject::Invalid`]), and the 3-uploads / 3-downloads
    /// concurrency caps ([`FtReject::Busy`]).
    pub fn pull(
        &mut self,
        receiver_label: &str,
        receiver_id: u64,
        file_id: u64,
        transfer_id: u64,
        initial_credits: u16,
    ) -> Result<(String, Vec<u8>), FtReject> {
        let Some(offer) = self.offers.get(&file_id) else {
            return Err(FtReject::NotFound);
        };
        if offer.sender_id == receiver_id {
            return Err(FtReject::PermissionDenied);
        }
        if transfer_id == 0 || self.active.contains_key(&transfer_id) {
            return Err(FtReject::Invalid);
        }
        let sender_label = offer.sender_label.clone();
        let sender_id = offer.sender_id;
        if self.active_count_for_sender(&sender_label) >= MAX_CONCURRENT_UPLOADS_PER_SENDER
            || self.active_count_for_receiver(receiver_label)
                >= MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER
        {
            return Err(FtReject::Busy);
        }
        let credits = initial_credits.clamp(1, MAX_CREDITS_PER_TRANSFER);
        self.active.insert(
            transfer_id,
            ActiveTransfer {
                transfer_id,
                file_id,
                sender_label: sender_label.clone(),
                sender_id,
                receiver_label: receiver_label.to_string(),
                receiver_id,
            },
        );
        self.changed();
        Ok((
            sender_label,
            encode_file_pull_start(file_id, transfer_id, receiver_id, credits),
        ))
    }

    /// The receiver's ack for `transfer_id`: forwarded to the sender with
    /// `peer_id` stamped with the receiver's authoritative id (the payload's
    /// field was already ignored). `grant_credits` is clamped to
    /// `0..=MAX_CREDITS_PER_TRANSFER` (0 is a pure progress report).
    ///
    /// Only the registered receiver may ack: anyone else, including the
    /// sender, is [`FtReject::PermissionDenied`]; an unknown transfer is
    /// [`FtReject::NotFound`].
    pub fn ack(
        &mut self,
        _label: &str,
        label_id: u64,
        transfer_id: u64,
        next_expected_chunk: u32,
        grant_credits: u16,
    ) -> Result<(String, Vec<u8>), FtReject> {
        let Some(active) = self.active.get(&transfer_id) else {
            return Err(FtReject::NotFound);
        };
        if active.receiver_id != label_id {
            return Err(FtReject::PermissionDenied);
        }
        Ok((
            active.sender_label.clone(),
            encode_file_ack(
                transfer_id,
                active.receiver_id,
                next_expected_chunk,
                grant_credits.min(MAX_CREDITS_PER_TRANSFER),
            ),
        ))
    }

    /// Abort `transfer_id` from either end: the counterpart gets the encoded
    /// `FileAbort` with `peer_id` stamped with the aborting actor's id, and
    /// the transfer closes. Unknown transfer -> [`FtReject::NotFound`]; a
    /// label that is neither end -> [`FtReject::PermissionDenied`].
    pub fn abort(
        &mut self,
        _label: &str,
        label_id: u64,
        transfer_id: u64,
        reason: FileAbortReason,
    ) -> Result<(String, Vec<u8>), FtReject> {
        let Some(active) = self.active.get(&transfer_id) else {
            return Err(FtReject::NotFound);
        };
        let target = if active.sender_id == label_id {
            active.receiver_label.clone()
        } else if active.receiver_id == label_id {
            active.sender_label.clone()
        } else {
            return Err(FtReject::PermissionDenied);
        };
        self.active.remove(&transfer_id);
        self.changed();
        Ok((target, encode_file_abort(transfer_id, label_id, reason)))
    }

    /// The receiver completed `transfer_id` (SHA-256 verified): the encoded
    /// `FileComplete`, `peer_id` stamped with the receiver's authoritative
    /// id, is forwarded to the sender and the transfer closes.
    pub fn complete(
        &mut self,
        _label: &str,
        label_id: u64,
        transfer_id: u64,
        verified_sha256: [u8; 32],
    ) -> Result<(String, Vec<u8>), FtReject> {
        let Some(active) = self.active.get(&transfer_id) else {
            return Err(FtReject::NotFound);
        };
        if active.receiver_id != label_id {
            return Err(FtReject::PermissionDenied);
        }
        let target = active.sender_label.clone();
        let receiver_id = active.receiver_id;
        self.active.remove(&transfer_id);
        self.changed();
        Ok((
            target,
            encode_file_complete(transfer_id, receiver_id, verified_sha256),
        ))
    }

    /// Check a chunk against the registered transfer before any relay. On
    /// `Ok(Some(receiver_label))` the chunk goes to that receiver's files
    /// leg; `Ok(None)` is reserved for a known transfer with nothing to relay
    /// (not produced today). `Err` means it must never be relayed.
    ///
    /// The triple is checked exactly: unknown `transfer_id`
    /// ([`FtReject::NotFound`]); `sender_id` must be the registered sender
    /// and `dest_id` the registered receiver ([`FtReject::PermissionDenied`]);
    /// `chunk_idx` must be inside the offered file and `data_len` a legal
    /// non-empty chunk ([`FtReject::Invalid`]).
    pub fn chunk(
        &self,
        sender_id: u64,
        dest_id: u64,
        transfer_id: u64,
        chunk_idx: u32,
        data_len: usize,
    ) -> Result<Option<String>, FtReject> {
        let Some(active) = self.active.get(&transfer_id) else {
            return Err(FtReject::NotFound);
        };
        if active.sender_id != sender_id || active.receiver_id != dest_id {
            return Err(FtReject::PermissionDenied);
        }
        let Some(offer) = self.offers.get(&active.file_id) else {
            return Err(FtReject::NotFound);
        };
        let total_chunks = offer.size_bytes.div_ceil(u64::from(FILE_CHUNK_SIZE));
        if u64::from(chunk_idx) >= total_chunks
            || data_len == 0
            || data_len > FILE_CHUNK_SIZE as usize
        {
            return Err(FtReject::Invalid);
        }
        Ok(Some(active.receiver_label.clone()))
    }

    /// Remove `transfer_id` and return per-leg abort frames, sender leg first
    /// then receiver leg, each stamped with the counterpart's id. Used when
    /// the SFU itself ends a transfer (backpressure); a no-op when the id is
    /// unknown.
    pub fn abort_transfer(
        &mut self,
        transfer_id: u64,
        reason: FileAbortReason,
    ) -> Vec<(String, Vec<u8>)> {
        self.take_transfer(transfer_id, reason)
    }

    /// End one transfer, returning the two abort frames (sender leg, then
    /// receiver leg).
    fn take_transfer(
        &mut self,
        transfer_id: u64,
        reason: FileAbortReason,
    ) -> Vec<(String, Vec<u8>)> {
        let Some(active) = self.active.remove(&transfer_id) else {
            return Vec::new();
        };
        self.changed();
        vec![
            (
                active.sender_label.clone(),
                encode_file_abort(transfer_id, active.receiver_id, reason),
            ),
            (
                active.receiver_label.clone(),
                encode_file_abort(transfer_id, active.sender_id, reason),
            ),
        ]
    }

    /// `label` left the room as a sender: withdraw every offer it still holds
    /// (reason `SenderLeft`, in file-id order) and abort every transfer it is
    /// uploading. Returns the withdraw broadcasts to fan out and the abort
    /// frames `(target label, bytes)` to unicast.
    #[allow(clippy::type_complexity)]
    pub fn sender_left(&mut self, label: &str) -> (Vec<Vec<u8>>, Vec<(String, Vec<u8>)>) {
        let file_ids: Vec<u64> = self
            .offers
            .iter()
            .filter(|(_, o)| o.sender_label == label)
            .map(|(id, _)| *id)
            .collect();
        let mut broadcasts = Vec::new();
        for file_id in file_ids {
            if let Some(entry) = self.offers.remove(&file_id) {
                self.changed();
                broadcasts.push(encode_file_withdraw_broadcast(
                    file_id,
                    entry.sender_id,
                    WithdrawReason::SenderLeft,
                ));
            }
        }
        let transfer_ids: Vec<u64> = self
            .active
            .iter()
            .filter(|(_, a)| a.sender_label == label)
            .map(|(id, _)| *id)
            .collect();
        let mut aborts = Vec::new();
        for transfer_id in transfer_ids {
            aborts.extend(self.take_transfer(transfer_id, FileAbortReason::SenderLeft));
        }
        (broadcasts, aborts)
    }

    /// `label` left the room as a receiver: abort every transfer it was
    /// downloading and return `(sender label, abort bytes)` to unicast, with
    /// `peer_id` stamped with the departed receiver's id.
    pub fn receiver_left(&mut self, label: &str) -> Vec<(String, Vec<u8>)> {
        let transfer_ids: Vec<u64> = self
            .active
            .iter()
            .filter(|(_, a)| a.receiver_label == label)
            .map(|(id, _)| *id)
            .collect();
        let mut out = Vec::new();
        for transfer_id in transfer_ids {
            let Some(active) = self.active.get(&transfer_id) else {
                continue;
            };
            let target = active.sender_label.clone();
            let receiver_id = active.receiver_id;
            self.active.remove(&transfer_id);
            self.changed();
            out.push((
                target,
                encode_file_abort(transfer_id, receiver_id, FileAbortReason::Cancelled),
            ));
        }
        out
    }

    /// Every outstanding offer as an encoded `FileOfferBroadcast`, in
    /// file-id order: what a late joiner (or a domain-3 resync) needs to
    /// rebuild the room's offer list.
    pub fn offer_broadcasts_for_late_joiner(&self) -> Vec<Vec<u8>> {
        self.offers
            .iter()
            .map(|(file_id, o)| {
                encode_file_offer_broadcast(
                    *file_id,
                    o.sender_id,
                    o.size_bytes,
                    o.chunk_size,
                    o.sha256,
                    &o.name,
                    &o.mime,
                )
            })
            .collect()
    }
}

/// Per-peer token bucket for file offers: a burst of [`Self::BURST`] offers,
/// then one every [`Self::REFILL_MS`] milliseconds (5 per 10 s sustained).
///
/// Integer millitokens, refilled from a caller-injected monotonic `Instant`
/// -- never a wall clock read here -- with the same discipline as the
/// whiteboard buckets: a refusal spends nothing, and a backwards `now` earns
/// nothing and moves nothing.
#[derive(Clone, Debug)]
pub struct OfferRateLimiter {
    tokens_milli: u64,
    /// Sub-milli-token earning remainder carried between refills, so the
    /// 0.5 milli-tokens per millisecond rate accrues exactly instead of
    /// rounding down on every frequent call.
    earn_carry: u64,
    last: Option<Instant>,
}

impl Default for OfferRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl OfferRateLimiter {
    /// How many offers a quiet sender may fire at once.
    pub const BURST: u64 = 5;
    /// Milliseconds per regenerated token: 5 offers per 10 s sustained.
    pub const REFILL_MS: u64 = 2_000;

    const MILLI_PER_TOKEN: u64 = 1_000;
    /// 500 milli-tokens per second is exactly one token per `REFILL_MS`.
    const RATE_MILLI_PER_SEC: u64 = 500;

    pub fn new() -> Self {
        Self {
            tokens_milli: Self::BURST * Self::MILLI_PER_TOKEN,
            earn_carry: 0,
            last: None,
        }
    }

    /// Whether one offer may go at `now`, spending a token if so.
    pub fn allow(&mut self, now: Instant) -> bool {
        match self.last {
            None => self.last = Some(now),
            Some(last) => {
                let elapsed_ms = now.saturating_duration_since(last).as_millis() as u64;
                if elapsed_ms > 0 {
                    let total = elapsed_ms
                        .saturating_mul(Self::RATE_MILLI_PER_SEC)
                        .saturating_add(self.earn_carry);
                    let earned = total / Self::MILLI_PER_TOKEN;
                    self.earn_carry = total % Self::MILLI_PER_TOKEN;
                    self.tokens_milli = self
                        .tokens_milli
                        .saturating_add(earned)
                        .min(Self::BURST * Self::MILLI_PER_TOKEN);
                    // Saturating: only ever move the stamp forwards.
                    self.last = Some(last.max(now));
                }
            }
        }
        if self.tokens_milli >= Self::MILLI_PER_TOKEN {
            self.tokens_milli -= Self::MILLI_PER_TOKEN;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_proto::datachannel::DataChannelKind;
    use openroom_proto::files::{FileMsg, decode};

    const RELIABLE: DataChannelKind = DataChannelKind::Reliable;

    fn sha(seed: u8) -> [u8; 32] {
        [seed; 32]
    }

    /// Offer one file and return its minted id (asserting it encoded a
    /// broadcast).
    fn offer(cat: &mut FileRoomCatalog, label: &str, id: u64, name: &str) -> u64 {
        let bytes = cat
            .offer(
                label,
                id,
                1024,
                FILE_CHUNK_SIZE,
                sha(id as u8),
                name,
                "application/pdf",
            )
            .expect("offer accepted");
        match decode(RELIABLE, &bytes) {
            Ok(FileMsg::FileOfferBroadcast { file_id, .. }) => file_id,
            other => panic!("offer did not encode a broadcast: {other:?}"),
        }
    }

    /// Pull one file and return the sender label plus the encoded frame.
    fn pull(
        cat: &mut FileRoomCatalog,
        label: &str,
        id: u64,
        file_id: u64,
        transfer_id: u64,
        credits: u16,
    ) -> (String, Vec<u8>) {
        cat.pull(label, id, file_id, transfer_id, credits)
            .expect("pull accepted")
    }

    #[test]
    fn file_ids_are_monotonic_and_skip_zero_on_wrap() {
        let mut cat = FileRoomCatalog::new();
        assert_eq!(offer(&mut cat, "a", 1, "one.txt"), 1);
        assert_eq!(offer(&mut cat, "a", 1, "two.txt"), 2);
        // Force the mint to the wrap point: u64::MAX is handed out, then the
        // wrap to 0 is skipped for 1 (the reserved "no file" value).
        cat.next_file_id = u64::MAX - 1;
        assert_eq!(offer(&mut cat, "a", 1, "max.txt"), u64::MAX);
        assert_eq!(offer(&mut cat, "a", 1, "wrapped.txt"), 1);
    }

    #[test]
    fn offers_cap_at_one_hundred_per_room_and_twenty_per_peer() {
        let mut cat = FileRoomCatalog::new();
        for peer in 0..5u64 {
            for n in 0..MAX_OFFERS_PER_PEER {
                cat.offer(
                    &format!("p{peer}"),
                    peer,
                    1024,
                    FILE_CHUNK_SIZE,
                    sha(0),
                    &format!("f{n}.bin"),
                    "",
                )
                .expect("under both caps");
            }
        }
        assert_eq!(cat.offer_count(), MAX_OFFERS_PER_ROOM);
        // The room cap refuses even a fresh peer ...
        assert_eq!(
            cat.offer("p9", 9, 1024, FILE_CHUNK_SIZE, sha(0), "x.bin", ""),
            Err(FtReject::Cap)
        );
        // ... and a peer at its own cap is refused too (the same variant:
        // both are storage caps, told apart only by which map is full).
        assert_eq!(
            cat.offer("p0", 0, 1024, FILE_CHUNK_SIZE, sha(0), "x.bin", ""),
            Err(FtReject::Cap)
        );
        assert_eq!(cat.offer_count(), MAX_OFFERS_PER_ROOM);
    }

    #[test]
    fn offer_validates_size_chunk_name_and_mime() {
        let mut cat = FileRoomCatalog::new();
        for size in [0u64, MAX_FILE_SIZE_BYTES + 1] {
            assert_eq!(
                cat.offer("a", 1, size, FILE_CHUNK_SIZE, sha(0), "a", ""),
                Err(FtReject::Invalid),
                "size {size} accepted"
            );
        }
        for chunk_size in [0u32, FILE_CHUNK_SIZE - 1, FILE_CHUNK_SIZE + 1] {
            assert_eq!(
                cat.offer("a", 1, 1024, chunk_size, sha(0), "a", ""),
                Err(FtReject::Invalid),
                "chunk size {chunk_size} accepted"
            );
        }
        assert_eq!(
            cat.offer("a", 1, 1024, FILE_CHUNK_SIZE, sha(0), "", ""),
            Err(FtReject::Invalid),
            "an empty name accepted"
        );
        let too_long_name = "n".repeat(MAX_FILENAME_BYTES + 1);
        assert_eq!(
            cat.offer("a", 1, 1024, FILE_CHUNK_SIZE, sha(0), &too_long_name, ""),
            Err(FtReject::Invalid)
        );
        assert_eq!(
            cat.offer("a", 1, 1024, FILE_CHUNK_SIZE, sha(0), "a\0b", ""),
            Err(FtReject::Invalid),
            "a NUL in the name accepted"
        );
        let too_long_mime = "m".repeat(MAX_MIME_BYTES + 1);
        assert_eq!(
            cat.offer("a", 1, 1024, FILE_CHUNK_SIZE, sha(0), "a", &too_long_mime),
            Err(FtReject::Invalid)
        );
        assert_eq!(cat.offer_count(), 0, "a refused offer was stored");

        // The boundaries are accepted.
        assert!(
            cat.offer(
                "a",
                1,
                MIN_FILE_SIZE_BYTES,
                FILE_CHUNK_SIZE,
                sha(0),
                "a",
                ""
            )
            .is_ok()
        );
        assert!(
            cat.offer(
                "a",
                1,
                MAX_FILE_SIZE_BYTES,
                FILE_CHUNK_SIZE,
                sha(0),
                &"n".repeat(MAX_FILENAME_BYTES),
                &"m".repeat(MAX_MIME_BYTES),
            )
            .is_ok()
        );
    }

    #[test]
    fn withdraw_removes_the_offer_and_aborts_both_legs() {
        let mut cat = FileRoomCatalog::new();
        let file_id = offer(&mut cat, "sender", 7, "report.pdf");
        pull(&mut cat, "receiver", 9, file_id, 11, 4);
        assert_eq!(cat.active_count(), 1);

        // Someone else's offer is refused and changes nothing.
        assert_eq!(
            cat.withdraw("other", 8, file_id),
            Err(FtReject::PermissionDenied)
        );
        assert_eq!(cat.offer_count(), 1);
        assert_eq!(cat.active_count(), 1);

        let (broadcast, aborts) = cat.withdraw("sender", 7, file_id).expect("withdraw");
        assert_eq!(
            decode(RELIABLE, &broadcast),
            Ok(FileMsg::FileWithdrawBroadcast {
                file_id,
                sender_id: 7,
                reason: WithdrawReason::WithdrawnBySender,
            })
        );
        assert_eq!(aborts.len(), 2, "one abort per leg");
        assert_eq!(aborts[0].0, "sender");
        assert_eq!(
            decode(RELIABLE, &aborts[0].1),
            Ok(FileMsg::FileAbort {
                transfer_id: 11,
                peer_id: 9,
                reason: FileAbortReason::Cancelled,
            })
        );
        assert_eq!(aborts[1].0, "receiver");
        assert_eq!(
            decode(RELIABLE, &aborts[1].1),
            Ok(FileMsg::FileAbort {
                transfer_id: 11,
                peer_id: 7,
                reason: FileAbortReason::Cancelled,
            })
        );
        assert_eq!(cat.offer_count(), 0);
        assert_eq!(cat.active_count(), 0);
        assert_eq!(cat.withdraw("sender", 7, file_id), Err(FtReject::NotFound));
    }

    #[test]
    fn pull_caps_concurrency_and_clamps_credits() {
        let mut cat = FileRoomCatalog::new();
        let f1 = offer(&mut cat, "s", 1, "1.bin");
        let f2 = offer(&mut cat, "s", 1, "2.bin");
        let f3 = offer(&mut cat, "s", 1, "3.bin");
        let f4 = offer(&mut cat, "s", 1, "4.bin");

        // 0 credits is clamped up to 1 (the wire refuses 0), 99 down to 8.
        let (target, bytes) = pull(&mut cat, "r", 2, f1, 100, 0);
        assert_eq!(target, "s");
        assert_eq!(
            decode(RELIABLE, &bytes),
            Ok(FileMsg::FilePullStart {
                file_id: f1,
                transfer_id: 100,
                peer_id: 2,
                initial_credits: 1,
            })
        );
        let (_, bytes) = pull(&mut cat, "r", 2, f2, 101, 99);
        assert_eq!(
            decode(RELIABLE, &bytes),
            Ok(FileMsg::FilePullStart {
                file_id: f2,
                transfer_id: 101,
                peer_id: 2,
                initial_credits: MAX_CREDITS_PER_TRANSFER,
            })
        );
        let (_, bytes) = pull(&mut cat, "r", 2, f3, 102, 5);
        assert_eq!(
            decode(RELIABLE, &bytes),
            Ok(FileMsg::FilePullStart {
                file_id: f3,
                transfer_id: 102,
                peer_id: 2,
                initial_credits: 5,
            })
        );
        assert_eq!(cat.active_count_for_sender("s"), 3);
        assert_eq!(cat.active_count_for_receiver("r"), 3);

        // The receiver's 4th download is refused ...
        assert_eq!(cat.pull("r", 2, f4, 103, 1), Err(FtReject::Busy));
        // ... and a fresh receiver hits the sender's 3-upload cap.
        assert_eq!(cat.pull("r2", 3, f4, 104, 1), Err(FtReject::Busy));
        // Pulling one's own offer is refused.
        assert_eq!(
            cat.pull("s", 1, f4, 105, 1),
            Err(FtReject::PermissionDenied)
        );
        // An unknown offer, and a transfer id already running.
        assert_eq!(cat.pull("r2", 3, 999, 106, 1), Err(FtReject::NotFound));
        assert_eq!(cat.pull("r2", 3, f4, 100, 1), Err(FtReject::Invalid));
        assert_eq!(cat.active_count(), 3);
    }

    #[test]
    fn chunk_relay_requires_the_registered_triple() {
        let mut cat = FileRoomCatalog::new();
        let file_id = offer(&mut cat, "s", 1, "x.bin");
        pull(&mut cat, "r", 2, file_id, 50, 2);

        assert_eq!(cat.chunk(1, 2, 50, 0, 10), Ok(Some("r".to_string())));
        // Wrong sender, wrong destination, unknown transfer.
        assert_eq!(cat.chunk(2, 1, 50, 0, 10), Err(FtReject::PermissionDenied));
        assert_eq!(cat.chunk(1, 3, 50, 0, 10), Err(FtReject::PermissionDenied));
        assert_eq!(cat.chunk(1, 2, 51, 0, 10), Err(FtReject::NotFound));
        // The offered file is 1024 bytes: one chunk, so index 2 is past it.
        assert_eq!(cat.chunk(1, 2, 50, 2, 10), Err(FtReject::Invalid));
        // A chunk must carry 1..=FILE_CHUNK_SIZE bytes.
        assert_eq!(cat.chunk(1, 2, 50, 0, 0), Err(FtReject::Invalid));
        assert_eq!(
            cat.chunk(1, 2, 50, 0, FILE_CHUNK_SIZE as usize + 1),
            Err(FtReject::Invalid)
        );
    }

    #[test]
    fn acks_and_completions_stamp_the_authoritative_receiver() {
        let mut cat = FileRoomCatalog::new();
        let file_id = offer(&mut cat, "s", 1, "x.bin");
        pull(&mut cat, "r", 2, file_id, 20, 4);

        // The sender cannot ack its own transfer; the receiver's ack goes to it.
        assert_eq!(cat.ack("s", 1, 20, 3, 0), Err(FtReject::PermissionDenied));
        let (target, bytes) = cat.ack("r", 2, 20, 3, 0).expect("ack");
        assert_eq!(target, "s");
        assert_eq!(
            decode(RELIABLE, &bytes),
            Ok(FileMsg::FileAck {
                transfer_id: 20,
                peer_id: 2,
                next_expected_chunk: 3,
                grant_credits: 0,
            })
        );

        // Completion is the receiver's, forwarded to the sender, and closes it.
        let (target, bytes) = cat.complete("r", 2, 20, sha(9)).expect("complete");
        assert_eq!(target, "s");
        assert_eq!(
            decode(RELIABLE, &bytes),
            Ok(FileMsg::FileComplete {
                transfer_id: 20,
                peer_id: 2,
                verified_sha256: sha(9),
            })
        );
        assert_eq!(cat.active_count(), 0);
        assert_eq!(cat.ack("r", 2, 20, 3, 0), Err(FtReject::NotFound));

        // Either end aborts; the counterpart gets the actor's id and the
        // transfer closes.
        pull(&mut cat, "r", 2, file_id, 21, 4);
        let (target, bytes) = cat
            .abort("s", 1, 21, FileAbortReason::IoError)
            .expect("abort");
        assert_eq!(target, "r");
        assert_eq!(
            decode(RELIABLE, &bytes),
            Ok(FileMsg::FileAbort {
                transfer_id: 21,
                peer_id: 1,
                reason: FileAbortReason::IoError,
            })
        );
        assert_eq!(cat.active_count(), 0);
        assert_eq!(
            cat.abort("r", 2, 21, FileAbortReason::Cancelled),
            Err(FtReject::NotFound)
        );
    }

    #[test]
    fn sender_left_withdraws_offers_and_aborts_its_transfers() {
        let mut cat = FileRoomCatalog::new();
        let f1 = offer(&mut cat, "s", 1, "a.bin");
        let f2 = offer(&mut cat, "s", 1, "b.bin");
        let f3 = offer(&mut cat, "other", 2, "c.bin");
        pull(&mut cat, "r", 3, f1, 10, 1);
        pull(&mut cat, "r2", 4, f2, 11, 1);
        pull(&mut cat, "s", 1, f3, 12, 1);

        let (broadcasts, aborts) = cat.sender_left("s");
        assert_eq!(broadcasts.len(), 2);
        let ids: Vec<u64> = broadcasts
            .iter()
            .map(|bytes| match decode(RELIABLE, bytes) {
                Ok(FileMsg::FileWithdrawBroadcast {
                    file_id,
                    sender_id,
                    reason,
                }) => {
                    assert_eq!(sender_id, 1, "the leaving sender's id");
                    assert_eq!(reason, WithdrawReason::SenderLeft);
                    file_id
                }
                other => panic!("withdraw did not decode: {other:?}"),
            })
            .collect();
        assert_eq!(ids, vec![f1, f2], "offers withdraw in file-id order");

        // Two transfers, both legs each: sender leg first, receiver second.
        assert_eq!(aborts.len(), 4);
        assert_eq!(aborts[0].0, "s");
        assert_eq!(
            decode(RELIABLE, &aborts[0].1),
            Ok(FileMsg::FileAbort {
                transfer_id: 10,
                peer_id: 3,
                reason: FileAbortReason::SenderLeft,
            })
        );
        assert_eq!(aborts[1].0, "r");
        assert_eq!(
            decode(RELIABLE, &aborts[1].1),
            Ok(FileMsg::FileAbort {
                transfer_id: 10,
                peer_id: 1,
                reason: FileAbortReason::SenderLeft,
            })
        );
        // The transfer where s is the receiver is not this method's to end.
        assert_eq!(cat.active_count(), 1);
        assert_eq!(cat.offer_count(), 1, "the other sender's offer stays");

        let receiver_aborts = cat.receiver_left("s");
        assert_eq!(receiver_aborts.len(), 1);
        assert_eq!(receiver_aborts[0].0, "other");
        assert_eq!(
            decode(RELIABLE, &receiver_aborts[0].1),
            Ok(FileMsg::FileAbort {
                transfer_id: 12,
                peer_id: 1,
                reason: FileAbortReason::Cancelled,
            })
        );
        assert_eq!(cat.active_count(), 0);
        // Idempotent: nothing is left to settle.
        assert_eq!(cat.sender_left("s"), (Vec::new(), Vec::new()));
        assert!(cat.receiver_left("s").is_empty());
    }

    #[test]
    fn late_joiner_offers_decode_in_file_id_order() {
        let mut cat = FileRoomCatalog::new();
        let f1 = offer(&mut cat, "a", 1, "one.txt");
        let f2 = offer(&mut cat, "b", 2, "two.txt");
        let f3 = offer(&mut cat, "a", 1, "three.txt");
        // A withdrawn offer is not replayed.
        let gone = offer(&mut cat, "b", 2, "gone.txt");
        cat.withdraw("b", 2, gone).expect("withdraw");

        let frames = cat.offer_broadcasts_for_late_joiner();
        assert_eq!(frames.len(), 3);
        let ids: Vec<u64> = frames
            .iter()
            .map(|bytes| match decode(RELIABLE, bytes) {
                Ok(FileMsg::FileOfferBroadcast { file_id, .. }) => file_id,
                other => panic!("offer did not decode: {other:?}"),
            })
            .collect();
        assert_eq!(ids, vec![f1, f2, f3]);
        // The metadata rides along in full.
        assert_eq!(
            decode(RELIABLE, &frames[0]),
            Ok(FileMsg::FileOfferBroadcast {
                file_id: f1,
                sender_id: 1,
                size_bytes: 1024,
                chunk_size: FILE_CHUNK_SIZE,
                sha256: sha(1),
                name: "one.txt".to_string(),
                mime: "application/pdf".to_string(),
            })
        );
    }

    #[test]
    fn offer_limiter_bursts_five_then_refills_one_per_two_seconds() {
        let t0 = Instant::now();
        let mut limiter = OfferRateLimiter::new();
        for _ in 0..OfferRateLimiter::BURST {
            assert!(limiter.allow(t0));
        }
        assert!(!limiter.allow(t0), "the burst was exceeded");
        // A refusal spends nothing; 1.999 s earns no whole token.
        assert!(!limiter.allow(t0 + std::time::Duration::from_millis(1_999)));
        assert!(limiter.allow(t0 + std::time::Duration::from_millis(2_000)));
        assert!(!limiter.allow(t0 + std::time::Duration::from_millis(2_000)));
        // A backwards clock earns nothing and moves nothing.
        let mut regressed = OfferRateLimiter::new();
        let t1 = t0 + std::time::Duration::from_secs(10);
        for _ in 0..OfferRateLimiter::BURST {
            assert!(regressed.allow(t1));
        }
        assert!(!regressed.allow(t0));
        assert!(regressed.allow(t1 + std::time::Duration::from_secs(2)));
    }
}
