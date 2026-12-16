//! Data channels: the binary wire format for the per-session SCTP channels.
//!
//! A participant's media session carries up to three labelled data channels
//! alongside its RTP. The labels are the whole addressing scheme — there is
//! no registry beyond them — and each label maps to exactly one
//! [`DataChannelKind`], which fixes the SCTP configuration the channel must
//! be created with and the largest inbound payload the SFU will accept on it:
//!
//! | label | kind | SCTP | max inbound payload |
//! |---|---|---|---|
//! | `or-rt` | [`DataChannelKind::Realtime`] | unordered, max 0 retransmits | 4096 bytes |
//! | `or-rel` | [`DataChannelKind::Reliable`] | ordered, reliable | 65536 bytes |
//! | `or-files` | [`DataChannelKind::Files`] | ordered, reliable | 65536 bytes |
//!
//! Message payloads are `version || opcode || body`, all multi-byte integers
//! little-endian. Decoding is validate-then-decode: [`decode`] checks the
//! length, the version, the opcode, the channel the message arrived on and
//! the exact expected length before it trusts any field, and it rejects
//! trailing bytes rather than ignoring them. A sender that appends junk to
//! a reaction is broken, and treating the junk as a second message would be
//! worse than dropping the first.
//!
//! Opcode ranges, reserved so later turns can claim a range without
//! renumbering an earlier one:
//!
//! - `0x01`-`0x0F`: transport (resync and friends). [`OP_RESYNC_REQUEST`] is
//!   the only member today.
//! - `0x10`-`0x1F`: reactions. Send and broadcast today; the range leaves
//!   room for reaction-adjacent messages without touching transport.
//! - `0x20`-`0x3F`: canvas (Turns 2-3).
//! - `0x40`-`0x4F`: files (Turn 4).
//! - `0x50`-`0x5F`: breakout rooms (Turn 5).

/// The wire version in byte 0 of every payload. A receiver that sees any
/// other value refuses the message: a version it does not speak is a body
/// layout it cannot guess at.
pub const PROTOCOL_VERSION: u8 = 1;

/// Ask the SFU to resend state the sender believes it missed. Carries no
/// body, so a valid payload is exactly the version and opcode bytes. Legal
/// on every channel kind: resync is a transport concern, not a payload one.
pub const OP_RESYNC_REQUEST: u8 = 0x01;

/// A participant's own reaction, client to SFU. Legal only on
/// [`DataChannelKind::Reliable`]: a reaction that arrives out of order or
/// not at all is a different signal than the one the participant sent.
pub const OP_REACTION_SEND: u8 = 0x10;

/// The SFU's fan-out of an accepted reaction, SFU to every participant in
/// the room (including the sender, whose own overlay is driven by the same
/// message as everyone else's). Legal only on [`DataChannelKind::Reliable`]
/// in both directions: a client sending one is spoofing the relay, and the
/// SFU drops it.
pub const OP_REACTION_BROADCAST: u8 = 0x11;

/// Which labelled SCTP channel a payload arrived on. The mapping to labels
/// and SCTP shapes is the table in the module docs; [`Self::label`] and
/// [`Self::from_label`] are its two directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DataChannelKind {
    /// `or-rt`: unordered, at-most-once. For state that is superseded by
    /// the next message anyway, so a drop costs nothing.
    Realtime,
    /// `or-rel`: ordered and reliable. Reactions ride here, and anything
    /// whose loss or reordering would change its meaning.
    Reliable,
    /// `or-files`: ordered and reliable, for file payloads (Turn 4). Kept
    /// separate from `or-rel` so a bulk transfer cannot head-of-line block
    /// a reaction behind it.
    Files,
}

impl DataChannelKind {
    /// The SCTP label that names this kind. This string is part of the
    /// contract: both ends create the channel under it, and the SFU routes
    /// on it.
    pub fn label(self) -> &'static str {
        match self {
            DataChannelKind::Realtime => "or-rt",
            DataChannelKind::Reliable => "or-rel",
            DataChannelKind::Files => "or-files",
        }
    }

    /// The kind a channel label names, or `None` for a label this build
    /// does not speak. An unknown label is not an error worth a disconnect:
    /// a channel this build did not ask for is simply not ours to route.
    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "or-rt" => Some(DataChannelKind::Realtime),
            "or-rel" => Some(DataChannelKind::Reliable),
            "or-files" => Some(DataChannelKind::Files),
            _ => None,
        }
    }

    /// Whether the SCTP channel must deliver in send order.
    pub fn ordered(self) -> bool {
        match self {
            DataChannelKind::Realtime => false,
            DataChannelKind::Reliable | DataChannelKind::Files => true,
        }
    }

    /// The retransmit budget for the SCTP channel: `Some(0)` (at most once)
    /// for [`Self::Realtime`], `None` (unbounded, reliable) otherwise.
    pub fn max_retransmits(self) -> Option<u16> {
        match self {
            DataChannelKind::Realtime => Some(0),
            DataChannelKind::Reliable | DataChannelKind::Files => None,
        }
    }

    /// The largest inbound payload the SFU accepts on this kind. Realtime
    /// messages are small state; the reliable kinds carry room for the
    /// largest single message either will ever bear (a file chunk).
    pub fn max_inbound_payload(self) -> usize {
        match self {
            DataChannelKind::Realtime => 4096,
            DataChannelKind::Reliable | DataChannelKind::Files => 65536,
        }
    }
}

/// One participant's reaction gesture. The wire values are part of the
/// contract and start at 1 so that 0 is never a valid kind byte — a body
/// truncated to zeros cannot decode as a reaction by accident.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ReactionKind {
    ThumbsUp = 1,
    Clap = 2,
    Heart = 3,
    Laugh = 4,
}

impl ReactionKind {
    /// The kind a wire byte names, strict: anything outside `1..=4` is
    /// `None`, never a clamp to the nearest gesture.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(ReactionKind::ThumbsUp),
            2 => Some(ReactionKind::Clap),
            3 => Some(ReactionKind::Heart),
            4 => Some(ReactionKind::Laugh),
            _ => None,
        }
    }

    /// The wire byte naming this kind.
    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// A decoded data-channel payload. Layouts (after the version and opcode
/// bytes): a reaction send is one kind byte; a broadcast is a kind byte,
/// then the sender's `u64` id little-endian, then a `u32` sequence
/// little-endian; a resync request has no body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataChannelMsg {
    /// [`OP_REACTION_SEND`]: the sender's reaction, before rate limiting
    /// and fan-out.
    ReactionSend { kind: ReactionKind },
    /// [`OP_REACTION_BROADCAST`]: an accepted reaction as the SFU relays
    /// it. `sender_id` is [`sender_id_for_participant`] of the sender's
    /// participant id; `seq` is the SFU's per-broadcast sequence, strictly
    /// increasing within a room's subsequence of the global counter (see
    /// the SFU), so a receiver can drop a duplicate or an overtaken
    /// broadcast.
    ReactionBroadcast {
        kind: ReactionKind,
        sender_id: u64,
        seq: u32,
    },
    /// [`OP_RESYNC_REQUEST`]: the sender believes it missed state.
    ResyncRequest,
}

/// Why a payload was refused. Variants are ordered as [`decode`] checks
/// them: a payload that fails an early check never reaches a later one, so
/// the variant also says how far validation got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Fewer than the two header bytes (version, opcode).
    TooShort,
    /// Byte 0 is not [`PROTOCOL_VERSION`].
    BadVersion,
    /// Byte 1 names no opcode this build knows.
    UnknownOpcode(u8),
    /// The payload is not exactly the length its opcode carries — shorter
    /// (a truncated body) or longer (trailing bytes, which are never
    /// silently ignored).
    BadLength { expected: usize },
    /// The reaction kind byte names no [`ReactionKind`].
    BadReactionKind(u8),
    /// A reaction verb arrived on a channel that is not
    /// [`DataChannelKind::Reliable`].
    WrongChannel,
}

const LEN_RESYNC_REQUEST: usize = 2;
const LEN_REACTION_SEND: usize = 3;
const LEN_REACTION_BROADCAST: usize = 15;

/// Validate, then decode, one payload that arrived on `channel`.
///
/// The checks, in the order they are applied — and therefore the order the
/// [`DecodeError`] variants above are listed:
///
/// 1. at least the two header bytes, else [`DecodeError::TooShort`];
/// 2. version byte equal to [`PROTOCOL_VERSION`], else
///    [`DecodeError::BadVersion`];
/// 3. a known opcode, else [`DecodeError::UnknownOpcode`];
/// 4. reaction verbs only on [`DataChannelKind::Reliable`], else
///    [`DecodeError::WrongChannel`] (a resync request is legal anywhere);
/// 5. exactly the length the opcode carries (2, 3 or 15 bytes), trailing
///    bytes included in the refusal, else [`DecodeError::BadLength`];
/// 6. a valid reaction kind byte where the layout has one, else
///    [`DecodeError::BadReactionKind`].
pub fn decode(channel: DataChannelKind, payload: &[u8]) -> Result<DataChannelMsg, DecodeError> {
    if payload.len() < 2 {
        return Err(DecodeError::TooShort);
    }
    if payload[0] != PROTOCOL_VERSION {
        return Err(DecodeError::BadVersion);
    }
    let opcode = payload[1];
    let expected = match opcode {
        OP_RESYNC_REQUEST => LEN_RESYNC_REQUEST,
        OP_REACTION_SEND => LEN_REACTION_SEND,
        OP_REACTION_BROADCAST => LEN_REACTION_BROADCAST,
        other => return Err(DecodeError::UnknownOpcode(other)),
    };
    if opcode != OP_RESYNC_REQUEST && channel != DataChannelKind::Reliable {
        return Err(DecodeError::WrongChannel);
    }
    if payload.len() != expected {
        return Err(DecodeError::BadLength { expected });
    }
    // Length is exact from here on, so every index below is in bounds.
    match opcode {
        OP_RESYNC_REQUEST => Ok(DataChannelMsg::ResyncRequest),
        OP_REACTION_SEND => {
            let byte = payload[2];
            let kind = ReactionKind::from_u8(byte).ok_or(DecodeError::BadReactionKind(byte))?;
            Ok(DataChannelMsg::ReactionSend { kind })
        }
        _ => {
            // OP_REACTION_BROADCAST: the only opcode left standing.
            let byte = payload[2];
            let kind = ReactionKind::from_u8(byte).ok_or(DecodeError::BadReactionKind(byte))?;
            let sender_id = u64::from_le_bytes([
                payload[3],
                payload[4],
                payload[5],
                payload[6],
                payload[7],
                payload[8],
                payload[9],
                payload[10],
            ]);
            let seq = u32::from_le_bytes([payload[11], payload[12], payload[13], payload[14]]);
            Ok(DataChannelMsg::ReactionBroadcast {
                kind,
                sender_id,
                seq,
            })
        }
    }
}

/// The payload for a [`DataChannelMsg::ReactionSend`]: `[version, opcode,
/// kind]`.
pub fn encode_reaction_send(kind: ReactionKind) -> [u8; 3] {
    [PROTOCOL_VERSION, OP_REACTION_SEND, kind.to_u8()]
}

/// The payload for a [`DataChannelMsg::ReactionBroadcast`]: `[version,
/// opcode, kind, sender_id LE (8 bytes), seq LE (4 bytes)]`.
pub fn encode_reaction_broadcast(kind: ReactionKind, sender_id: u64, seq: u32) -> [u8; 15] {
    let mut payload = [0u8; LEN_REACTION_BROADCAST];
    payload[0] = PROTOCOL_VERSION;
    payload[1] = OP_REACTION_BROADCAST;
    payload[2] = kind.to_u8();
    payload[3..11].copy_from_slice(&sender_id.to_le_bytes());
    payload[11..15].copy_from_slice(&seq.to_le_bytes());
    payload
}

/// The 64-bit id a reaction broadcast carries for `participant_id`:
/// FNV-1a (offset basis 14695981039346656037, prime 1099511628211) over the
/// participant id's bytes.
///
/// This is the canonical derivation both ends use — the SFU stamps it into
/// every broadcast and a client recomputes it from the roster id to learn
/// whose reaction it is — so it lives here, beside the broadcast layout,
/// rather than being reimplemented (and eventually divergently
/// reimplemented) at each end. It is an identifier for display routing,
/// not a credential: FNV is not a hash anyone should authenticate with,
/// and nothing here treats it as one.
pub fn sender_id_for_participant(participant_id: &str) -> u64 {
    const OFFSET_BASIS: u64 = 14695981039346656037;
    const PRIME: u64 = 1099511628211;
    let mut hash = OFFSET_BASIS;
    for byte in participant_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Per-sender token bucket for reactions: a burst of [`Self::BURST`], then
/// one token every [`Self::REFILL_MS`] milliseconds.
///
/// The bucket is integer millitokens (1000 per token) so the refill is
/// exact at every timescale: a millisecond earns 2 millitokens, and 500 ms
/// earns precisely one token with no floating-point drift. The bucket
/// starts full. One limiter serves one sender; the SFU holds a map from
/// participant label to limiter and discards an entry when the sender's
/// last session leaves, which is what stops a rejoining participant from
/// inheriting a drained bucket — or spending a saved one.
///
/// No clock is read internally: the caller injects `now_ms` (the unit is
/// the caller's monotonic milliseconds), which keeps the bucket
/// deterministic under test. A `now_ms` that goes backwards earns nothing
/// and moves nothing: the refill stamp only ever moves forwards, so a
/// regressed clock cannot mint tokens, and the bucket saturates at its
/// burst capacity no matter how long the gap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReactionRateLimiter {
    /// Whole-token balance, in millitokens. Never above the burst capacity.
    tokens_milli: u64,
    /// The `now_ms` of the last refill calculation. `None` until the first
    /// call, which sets the stamp without earning anything.
    last_ms: Option<u64>,
}

impl ReactionRateLimiter {
    /// How many reactions a quiet sender may fire at once.
    pub const BURST: u64 = 3;
    /// Milliseconds per regenerated token: the sustained reaction rate is
    /// two a second, the burst above.
    pub const REFILL_MS: u64 = 500;

    const MILLI_PER_TOKEN: u64 = 1000;
    /// 2 millitokens per millisecond is exactly one token per REFILL_MS.
    const REFILL_MILLI_PER_MS: u64 = Self::MILLI_PER_TOKEN / Self::REFILL_MS;

    /// A full bucket: [`Self::BURST`] reactions available immediately.
    pub fn new() -> Self {
        Self {
            tokens_milli: Self::BURST * Self::MILLI_PER_TOKEN,
            last_ms: None,
        }
    }

    /// Whether one reaction may go at `now_ms`, spending a token if so.
    ///
    /// Refills for the time since the last call first — saturating at the
    /// burst capacity, and earning nothing for a backwards step — then
    /// spends one whole token if the balance covers it. A refusal spends
    /// nothing, so hammering the limiter cannot dig the sender a deeper
    /// hole than the burst it started with.
    pub fn allow(&mut self, now_ms: u64) -> bool {
        match self.last_ms {
            None => self.last_ms = Some(now_ms),
            Some(last) => {
                // saturating_sub: a regressed clock earns 0, never a
                // wraparound's worth of tokens.
                let elapsed = now_ms.saturating_sub(last);
                if elapsed > 0 {
                    let earned = elapsed.saturating_mul(Self::REFILL_MILLI_PER_MS);
                    let capacity = Self::BURST * Self::MILLI_PER_TOKEN;
                    self.tokens_milli = self.tokens_milli.saturating_add(earned).min(capacity);
                    // Only ever move the stamp forwards: moving it back to
                    // a regressed `now_ms` would let the next forward call
                    // re-earn the same interval.
                    self.last_ms = Some(last.max(now_ms));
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

impl Default for ReactionRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_labels_round_trip_and_carry_their_sctp_shape() {
        for kind in [
            DataChannelKind::Realtime,
            DataChannelKind::Reliable,
            DataChannelKind::Files,
        ] {
            assert_eq!(
                DataChannelKind::from_label(kind.label()),
                Some(kind),
                "label {} did not round-trip",
                kind.label()
            );
        }
        assert_eq!(DataChannelKind::Realtime.label(), "or-rt");
        assert_eq!(DataChannelKind::Reliable.label(), "or-rel");
        assert_eq!(DataChannelKind::Files.label(), "or-files");
        assert_eq!(DataChannelKind::from_label("or-nope"), None);
        assert_eq!(DataChannelKind::from_label(""), None);

        assert!(!DataChannelKind::Realtime.ordered());
        assert!(DataChannelKind::Reliable.ordered());
        assert!(DataChannelKind::Files.ordered());

        assert_eq!(DataChannelKind::Realtime.max_retransmits(), Some(0));
        assert_eq!(DataChannelKind::Reliable.max_retransmits(), None);
        assert_eq!(DataChannelKind::Files.max_retransmits(), None);

        assert_eq!(DataChannelKind::Realtime.max_inbound_payload(), 4096);
        assert_eq!(DataChannelKind::Reliable.max_inbound_payload(), 65536);
        assert_eq!(DataChannelKind::Files.max_inbound_payload(), 65536);
    }

    #[test]
    fn reaction_kinds_are_strict_and_numbered_from_one() {
        assert_eq!(ReactionKind::ThumbsUp.to_u8(), 1);
        assert_eq!(ReactionKind::Clap.to_u8(), 2);
        assert_eq!(ReactionKind::Heart.to_u8(), 3);
        assert_eq!(ReactionKind::Laugh.to_u8(), 4);
        for kind in [
            ReactionKind::ThumbsUp,
            ReactionKind::Clap,
            ReactionKind::Heart,
            ReactionKind::Laugh,
        ] {
            assert_eq!(ReactionKind::from_u8(kind.to_u8()), Some(kind));
        }
        // 0 is the truncated-body byte, 5 is past the end: neither clamps.
        assert_eq!(ReactionKind::from_u8(0), None);
        assert_eq!(ReactionKind::from_u8(5), None);
        assert_eq!(ReactionKind::from_u8(255), None);
    }

    #[test]
    fn reaction_send_encodes_and_decodes_on_the_reliable_channel() {
        let payload = encode_reaction_send(ReactionKind::Heart);
        assert_eq!(payload, [PROTOCOL_VERSION, OP_REACTION_SEND, 3]);
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Ok(DataChannelMsg::ReactionSend {
                kind: ReactionKind::Heart
            })
        );
    }

    #[test]
    fn reaction_broadcast_layout_is_little_endian_and_round_trips() {
        let payload =
            encode_reaction_broadcast(ReactionKind::Clap, 0x0102_0304_0506_0708, 0x0a0b_0c0d);
        assert_eq!(payload.len(), 15);
        assert_eq!(payload[0], PROTOCOL_VERSION);
        assert_eq!(payload[1], OP_REACTION_BROADCAST);
        assert_eq!(payload[2], ReactionKind::Clap.to_u8());
        assert_eq!(
            &payload[3..11],
            &0x0102_0304_0506_0708u64.to_le_bytes(),
            "sender_id must be little-endian at bytes 3..11"
        );
        assert_eq!(
            &payload[11..15],
            &0x0a0b_0c0du32.to_le_bytes(),
            "seq must be little-endian at bytes 11..15"
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Ok(DataChannelMsg::ReactionBroadcast {
                kind: ReactionKind::Clap,
                sender_id: 0x0102_0304_0506_0708,
                seq: 0x0a0b_0c0d,
            })
        );
    }

    #[test]
    fn resync_request_decodes_on_every_channel() {
        let payload = [PROTOCOL_VERSION, OP_RESYNC_REQUEST];
        for kind in [
            DataChannelKind::Realtime,
            DataChannelKind::Reliable,
            DataChannelKind::Files,
        ] {
            assert_eq!(
                decode(kind, &payload),
                Ok(DataChannelMsg::ResyncRequest),
                "a resync on {kind:?} was refused"
            );
        }
    }

    #[test]
    fn decode_refuses_short_versionless_and_unknown_payloads() {
        assert_eq!(
            decode(DataChannelKind::Reliable, &[]),
            Err(DecodeError::TooShort)
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[PROTOCOL_VERSION]),
            Err(DecodeError::TooShort)
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[2, OP_REACTION_SEND, 1]),
            Err(DecodeError::BadVersion)
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[0, OP_RESYNC_REQUEST]),
            Err(DecodeError::BadVersion)
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[PROTOCOL_VERSION, 0x7f]),
            Err(DecodeError::UnknownOpcode(0x7f))
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[PROTOCOL_VERSION, 0x00]),
            Err(DecodeError::UnknownOpcode(0x00))
        );
    }

    #[test]
    fn decode_refuses_reactions_off_the_reliable_channel() {
        let send = encode_reaction_send(ReactionKind::ThumbsUp);
        let broadcast = encode_reaction_broadcast(ReactionKind::ThumbsUp, 7, 9);
        for kind in [DataChannelKind::Realtime, DataChannelKind::Files] {
            assert_eq!(
                decode(kind, &send),
                Err(DecodeError::WrongChannel),
                "a reaction send on {kind:?} was accepted"
            );
            assert_eq!(
                decode(kind, &broadcast),
                Err(DecodeError::WrongChannel),
                "a reaction broadcast on {kind:?} was accepted"
            );
        }
    }

    #[test]
    fn decode_refuses_wrong_lengths_and_trailing_bytes() {
        // Short bodies.
        assert_eq!(
            decode(
                DataChannelKind::Reliable,
                &[PROTOCOL_VERSION, OP_REACTION_SEND]
            ),
            Err(DecodeError::BadLength { expected: 3 })
        );
        assert_eq!(
            decode(
                DataChannelKind::Reliable,
                &[PROTOCOL_VERSION, OP_REACTION_BROADCAST, 1, 0, 0]
            ),
            Err(DecodeError::BadLength { expected: 15 })
        );
        // Trailing bytes are a hard refusal, not a second message.
        let mut send_trailing = encode_reaction_send(ReactionKind::Laugh).to_vec();
        send_trailing.push(0);
        assert_eq!(
            decode(DataChannelKind::Reliable, &send_trailing),
            Err(DecodeError::BadLength { expected: 3 })
        );
        let mut resync_trailing = vec![PROTOCOL_VERSION, OP_RESYNC_REQUEST];
        resync_trailing.extend_from_slice(&[1, 2, 3]);
        assert_eq!(
            decode(DataChannelKind::Realtime, &resync_trailing),
            Err(DecodeError::BadLength { expected: 2 })
        );
        let mut broadcast_trailing = encode_reaction_broadcast(ReactionKind::Laugh, 1, 2).to_vec();
        broadcast_trailing.push(0xff);
        assert_eq!(
            decode(DataChannelKind::Reliable, &broadcast_trailing),
            Err(DecodeError::BadLength { expected: 15 })
        );
    }

    #[test]
    fn decode_refuses_invalid_reaction_kind_bytes() {
        assert_eq!(
            decode(
                DataChannelKind::Reliable,
                &[PROTOCOL_VERSION, OP_REACTION_SEND, 0]
            ),
            Err(DecodeError::BadReactionKind(0))
        );
        assert_eq!(
            decode(
                DataChannelKind::Reliable,
                &[PROTOCOL_VERSION, OP_REACTION_SEND, 5]
            ),
            Err(DecodeError::BadReactionKind(5))
        );
        let mut broadcast = encode_reaction_broadcast(ReactionKind::Heart, 42, 3);
        broadcast[2] = 99;
        assert_eq!(
            decode(DataChannelKind::Reliable, &broadcast),
            Err(DecodeError::BadReactionKind(99))
        );
    }

    #[test]
    fn sender_id_is_the_pinned_fnv1a_of_the_participant_id() {
        // Pinned vectors: the offset basis for the empty id, and FNV-1a-64
        // over the id bytes for two fixed ids. Pinned so a change to the
        // derivation — the easiest silent two-ends drift there is — fails
        // here instead of in a meeting.
        assert_eq!(sender_id_for_participant(""), 14695981039346656037);
        assert_eq!(sender_id_for_participant("p1"), 636580981707762362);
        assert_eq!(
            sender_id_for_participant("participant-1"),
            9815747867903395960
        );
        assert_ne!(
            sender_id_for_participant("p1"),
            sender_id_for_participant("p2"),
            "distinct participants collided on a short id"
        );
    }

    #[test]
    fn limiter_allows_the_burst_then_rations_the_refill() {
        let mut limiter = ReactionRateLimiter::new();
        // The burst: three at the same instant, the fourth refused.
        assert!(limiter.allow(1_000));
        assert!(limiter.allow(1_000));
        assert!(limiter.allow(1_000));
        assert!(
            !limiter.allow(1_000),
            "the fourth at one instant went through"
        );
        // Refill is one token per REFILL_MS: nothing at +499, one at +500.
        assert!(!limiter.allow(1_499));
        assert!(limiter.allow(1_500), "the +500ms refill was not honoured");
        assert!(
            !limiter.allow(1_500),
            "one refill minted more than one token"
        );
    }

    #[test]
    fn limiter_never_accumulates_past_the_burst() {
        let mut limiter = ReactionRateLimiter::new();
        assert!(limiter.allow(0));
        assert!(limiter.allow(0));
        assert!(limiter.allow(0));
        assert!(!limiter.allow(0));
        // +10s would be 20 tokens uncredited: the cap holds it to the burst
        // of 3, not 23.
        assert!(limiter.allow(10_000));
        assert!(limiter.allow(10_000));
        assert!(limiter.allow(10_000));
        assert!(
            !limiter.allow(10_000),
            "a long gap accumulated past the burst cap"
        );
    }

    #[test]
    fn limiter_backwards_time_mints_nothing_and_never_panics() {
        let mut limiter = ReactionRateLimiter::new();
        assert!(limiter.allow(5_000));
        assert!(limiter.allow(5_000));
        assert!(limiter.allow(5_000));
        assert!(!limiter.allow(5_000));
        // Backwards: no refill is earned, so the refusal stands...
        assert!(!limiter.allow(0), "a backwards clock minted a token");
        assert!(!limiter.allow(4_999));
        // ...and the interval is not re-earned on the way forwards again:
        // at the old stamp the bucket is still empty, one token at +500.
        assert!(!limiter.allow(5_000));
        assert!(limiter.allow(5_500));
    }
}
