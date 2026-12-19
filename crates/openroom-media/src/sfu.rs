//! The SFU: UDP in, payload-level forwarding out, one media thread.
//!
//! Productised from the S1/S5 spikes (see docs/perf/s1-sfu-spike.md and
//! docs/perf/s5-simulcast.md); every mechanism here was measured there, and
//! the real-browser simulcast gate (docs/perf/s2-ui.md §S2a) passed against
//! this code's spike twin. The codec choice is ADR-0009 (H.264 + Opus, PT
//! order decides); the threading model and its measured limits are ADR-0010
//! (Phase 1 runs shards = 1; the shard boundaries are where Phase 2 grows).
//!
//! Policy knobs in `Config` are media-engine tuning with documented defaults,
//! overridable from openroomd's configuration file. They are distinct from
//! entitlements (openroom-domain), which are the product's capacity rules and
//! must come from configuration with no defaults.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// Re-exports: the signalling adapter speaks in these types without needing
// str0m itself on its dependency list.
pub use str0m::change::{SdpAnswer, SdpOffer};

use openroom_proto::canvas::{
    BoardAction, CanvasMsg, CanvasScope, ClearMode, MAX_SNAPSHOT_CHUNK_BYTES, ObjectId,
    RESYNC_DOMAIN_SCREEN_ANNOTATION, encode_board_clear_broadcast, encode_laser_broadcast,
    encode_object_commit_broadcast, encode_object_erase_broadcast, encode_snapshot_chunk,
    encode_stroke_delta_broadcast,
};
use openroom_proto::datachannel::{
    DataChannelKind, DataChannelMsg, DecodeError, ReactionRateLimiter, encode_reaction_broadcast,
    sender_id_for_participant,
};
use openroom_proto::files::{FileAbortReason, FileMsg, RESYNC_DOMAIN_FILES};

use crate::annotation::{AnnReject, AnnotationRoomState};
use crate::files::{FileRoomCatalog, FtReject, OfferRateLimiter};
use crate::whiteboard::{WbOutcome, WbPeerLimiters, WbReject, WhiteboardRoomState};
use serde::Serialize;
use str0m::bwe::{Bitrate, BweKind};
use str0m::channel::ChannelId;
use str0m::format::CodecExtra;
use str0m::media::{KeyframeRequestKind, MediaData, MediaTime, Mid, Rid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::Extension;
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

/// The two spatial layers a publisher sends. The policy picks between them per
/// receiver; nothing here transcodes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
pub enum Layer {
    /// ~180p, the always-on layer.
    Low,
    /// ~360p, the promoted layer.
    High,
}

impl Layer {
    pub const RID_LOW: &'static str = "q";
    pub const RID_HIGH: &'static str = "h";

    pub fn rid(self) -> Rid {
        match self {
            Layer::Low => Rid::from(Self::RID_LOW),
            Layer::High => Rid::from(Self::RID_HIGH),
        }
    }

    pub fn of_rid(rid: Rid) -> Option<Layer> {
        let s: &str = &rid;
        Self::from_rid(s)
    }

    /// Parse the wire name (`q`/`h`) — the HTTP layer's spelling of a layer.
    pub fn from_rid(s: &str) -> Option<Layer> {
        match s {
            Self::RID_LOW => Some(Layer::Low),
            Self::RID_HIGH => Some(Layer::High),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Layer::Low => Self::RID_LOW,
            Layer::High => Self::RID_HIGH,
        }
    }

    /// The other simulcast layer - what a route falls back to when the rid it
    /// wants has stopped producing.
    pub fn other(self) -> Layer {
        match self {
            Layer::Low => Layer::High,
            Layer::High => Layer::Low,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
pub enum Role {
    Pub,
    Sub,
}

/// Which content a publisher's video m-line carries: the camera or the screen.
///
/// A local copy of `openroom_proto::api::VideoKind`: `openroom-media` does not depend on
/// the wire crate (ADR-0023's layering test enforces it), so `openroom-http` maps
/// between the two at the seam where both are in scope.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum VideoKind {
    Camera,
    Screen,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub ice_lite: bool,
    pub prefer_h264: bool,
    /// How many of a subscriber's streams get the promoted layer.
    pub top_h: usize,
    /// How often the policy re-ranks. Each tick reshuffles the ranking, i.e.
    /// worst-case churn rather than a realistic speaker history.
    pub rank_period: Duration,
    /// Artificial per-subscriber egress cap in bit/s. 0 = off. A test
    /// instrument: loopback has no congestion, so the estimator needs a limit
    /// to react to.
    pub cap_bps: u64,
    /// After the estimator revokes the promoted layer, how long to stay down
    /// before probing it again. Without this the policy flaps: the estimate
    /// when sending low is low, which would read as "room for high".
    pub recover_hold: Duration,
    /// How long the estimate must stay short before the layer is actually
    /// revoked. The estimator lags a ramp-up by seconds, so a single reading is
    /// not evidence.
    pub demote_hold: Duration,
    /// Revoke when the delivered estimate drops below this fraction of the
    /// budget while the subscriber is already being served near that budget.
    pub demote_ratio: f64,
    /// Per-subscriber egress budget in bit/s. 0 = off: the layer mix comes from
    /// `top_h` alone. When set, the number of promoted streams is derived from
    /// the budget instead, so a 25-stream gallery stays inside a fixed downlink.
    pub budget_bps: u64,
    /// How close to the budget the measured egress must be for the estimate to
    /// count as evidence about the link rather than about our own send rate.
    pub pushing_ratio: f64,
    /// Nominal layer rates, used only to size the policy budget.
    pub low_bps: u64,
    pub high_bps: u64,
    pub audio_bps: u64,
    /// Screen-share egress budget in bit/s. A screen share is a single stream
    /// with no layer policy of its own, so `apply_policy` never clamps it; while
    /// one is being delivered, the cameras are held at the low layer and this
    /// is added to the subscriber's budget so the estimate is sized for what is
    /// actually on the wire. The default reserves 6 Mbit/s, enough to afford a
    /// crisp 1080p share at a steady 30 fps.
    pub screen_bps: u64,
    /// Malformed access units one session may send inside
    /// `parse_error_window` before it is disconnected. 0 = unlimited (the
    /// parser still drops each frame; only the budget is off). A hostile or
    /// broken client must not be able to spend the room's CPU forever.
    pub parse_error_limit: u32,
    pub parse_error_window: Duration,
    /// str0m keeps a 1000-packet ring buffer per sending stream by default;
    /// at 2,500 receiver-streams that is ~3 GB of RSS on its own.
    pub send_buffer_video: usize,
    pub send_buffer_audio: usize,
    /// How many packets str0m's depacketising buffer holds back waiting for an
    /// out-of-order gap to fill. str0m defaults to 15; audio has no retransmit
    /// and every Opus packet is a whole frame, so waiting only adds residence
    /// to a still-usable frame. 3 keeps a ~60 ms reorder window.
    pub reordering_audio: usize,
    /// The sender-side playout-delay, milliseconds, announced on forwarded
    /// audio so a WebRTC receiver (Chrome) caps its jitter buffer instead of
    /// sizing it from the arrival jitter alone. `None` leaves the extension
    /// off. The value is a cap: a receiver may still choose less.
    pub audio_playout_delay_ms: Option<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            ice_lite: true,
            prefer_h264: true,
            top_h: 6,
            rank_period: Duration::from_secs(5),
            cap_bps: 0,
            recover_hold: Duration::from_secs(10),
            demote_hold: Duration::from_secs(10),
            budget_bps: 0,
            demote_ratio: 0.75,
            pushing_ratio: 0.80,
            low_bps: 250_000,
            high_bps: 700_000,
            audio_bps: 32_000,
            screen_bps: 6_000_000,
            // 120/min is two bad access units a second sustained: far above
            // any real encoder's error rate, far below what it takes to keep a
            // core busy parsing garbage.
            parse_error_limit: 120,
            parse_error_window: Duration::from_secs(60),
            send_buffer_video: 1000,
            send_buffer_audio: 50,
            reordering_audio: 3,
            audio_playout_delay_ms: Some(60),
        }
    }
}

/// How many sweep/forward passes `poll_all` runs before it gives up draining
/// and lets the media loop tick. Two carry a two-peer call (one to depacketise
/// the publisher's audio, one to transmit it to the subscriber); the rest
/// drain a backlog without unbounded work under a flood.
const SWEEP_PASSES: usize = 4;

/// How long a camera rid counts as "still produced" after its last access unit.
/// `retry_keyframes` treats a rid quieter than this as inactive: a keyframe
/// request to it can never be answered, so re-asking is a PLI storm rather than
/// recovery. `apply_policy` uses the same window to keep from promoting a route
/// onto a rid the publisher is not emitting.
const RID_LIVE: Duration = Duration::from_millis(1000);

/// How long a screen keyframe request is held before the SFU asks again. A
/// 1080p keyframe is a *huge* frame: the Step 6E A/B measured screen access
/// units reaching 732 KB — 0.98 s at the 6 Mbit/s ceiling, but up to 1.16 s on
/// the wire once pacing is counted — so the camera's 250 ms relay throttle and
/// 300 ms retry both re-ask inside a large keyframe's own transmit time, and
/// the publisher answers each with a fresh IDR that queues behind the last on
/// its pacer: one requested keyframe becomes a start-up storm of stacked ones.
/// The screen re-asks on a hold that covers the largest measured transmit time;
/// the camera is a 320x180 layer of a few KB and keeps its fast cadence.
const SCREEN_KF_HOLD: Duration = Duration::from_millis(1200);

/// What one [`Sfu::sweep`] pass produced, before it is committed to the
/// session's counters. Kept separate so `poll_all` can forward a pass and sweep
/// again before returning.
#[derive(Default)]
struct Sweep {
    /// Publisher access units to fan out, one entry per access unit.
    inbox: Vec<(u64, MediaData)>,
    /// Subscriber keyframe requests to relay upstream: the publisher, which of
    /// its streams (camera with a rid, or screen with none).
    kf_relay: Vec<(u64, VideoKind, Option<Rid>)>,
    /// Data-channel payloads to handle after the client loop (fan-out needs
    /// `&mut self`, which the per-client borrow in `sweep` cannot give):
    /// sender client id, sender label, sender room, channel kind, payload.
    dc_inbox: Vec<(u64, String, String, DataChannelKind, Vec<u8>)>,
    /// Publisher legs whose reliable channel opened this pass (client id,
    /// label, room): a late-joiner whiteboard snapshot is due to each once
    /// the sweep's borrows end (see Sfu::forward_all).
    wb_join: Vec<(u64, String, String)>,
    dg_out: u64,
    b_out: u64,
    drops: u64,
    capped: u64,
    parse_errs: u64,
    parse_disconnects: u64,
    bwe_events: u64,
    send_ns: u64,
    rounds_total: u64,
    transmits: u64,
    audio_res: Vec<u64>,
}

impl Sweep {
    /// Fold another pass's counters into this one. `inbox`, `kf_relay` and
    /// `dc_inbox` have already been consumed by [`Sfu::forward_all`], so only
    /// counters and the residence samples merge.
    fn absorb(&mut self, other: Sweep) {
        self.dg_out += other.dg_out;
        self.b_out += other.b_out;
        self.drops += other.drops;
        self.capped += other.capped;
        self.parse_errs += other.parse_errs;
        self.parse_disconnects += other.parse_disconnects;
        self.bwe_events += other.bwe_events;
        self.send_ns += other.send_ns;
        self.rounds_total += other.rounds_total;
        self.transmits += other.transmits;
        self.audio_res.extend(other.audio_res);
    }

    /// Add the accumulated counters to the session, capped so a long run cannot
    /// grow the residence sample set without bound.
    fn commit(self, sfu: &mut Sfu) {
        sfu.datagrams_out += self.dg_out;
        sfu.bytes_out += self.b_out;
        sfu.send_drops += self.drops;
        sfu.cap_drops += self.capped;
        sfu.parse_errors += self.parse_errs;
        sfu.parse_error_disconnects += self.parse_disconnects;
        sfu.bwe_events_total += self.bwe_events;
        sfu.send_ns_total += self.send_ns;
        sfu.rounds_total += self.rounds_total;
        sfu.transmits_total += self.transmits;
        for v in self.audio_res {
            if sfu.audio_res_ns.len() < AUDIO_RES_CAP {
                sfu.audio_res_ns.push(v);
            } else {
                sfu.audio_res_dropped += 1;
            }
        }
    }
}

/// Token bucket over the artificial cap. Returns true if the packet may go.
pub struct Bucket {
    tokens: f64,
    last: Instant,
}

impl Bucket {
    fn new(now: Instant) -> Self {
        Self {
            tokens: 0.0,
            last: now,
        }
    }

    fn take(&mut self, bytes: usize, cap_bps: u64, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        // The bucket must be able to refill across a poll gap, otherwise the
        // burst ceiling, not the rate, is what binds: at a 22 ms poll interval a
        // 50 ms burst leaks 2.2x the nominal rate. 250 ms is long enough that the
        // sustained rate is the limit and short enough that a video frame at the
        // cap still fits.
        let burst = (cap_bps as f64 / 8.0) * 0.25;
        self.tokens = (self.tokens + dt * cap_bps as f64 / 8.0).min(burst);
        if self.tokens >= bytes as f64 {
            self.tokens -= bytes as f64;
            true
        } else {
            false
        }
    }
}

pub struct Route {
    pub pub_label: String,
    pub pub_id: u64,
    /// The subscriber's m-line for this publisher's camera stream.
    pub camera_mid: Mid,
    /// The subscriber's m-line for this publisher's screen stream, when the
    /// offer carried one (screen-share shape). `None` in the camera-only shape
    /// that predates screen share.
    pub screen_mid: Option<Mid>,
    pub audio_mid: Option<Mid>,
    pub layer: Layer,
    /// Set when the layer changed: nothing is forwarded until a keyframe on the
    /// new layer arrives, otherwise the receiver decodes garbage.
    pub waiting_kf: bool,
    /// The screen counterpart of `waiting_kf`. A screen share is a single
    /// stream, so it has no layer, but it still gates on its first keyframe.
    pub screen_waiting_kf: bool,
    /// A layer chosen by hand (host action / drill) instead of by the ranker.
    /// Pinned routes are skipped by `apply_policy` until the session ends: a
    /// quality choice that a 5 s tick silently reverses is not a choice.
    pub pinned: bool,
    /// The layer the host asked for with `force_layer`, kept while the route is
    /// temporarily forwarding the other rid because the wanted one went quiet.
    /// `None` on an unpinned route. The route returns to this layer on its own
    /// once its rid is live again, so a pin is deferred, not discarded.
    pub pinned_layer: Option<Layer>,
    /// Last time this route relayed a receiver's camera keyframe request
    /// upstream (throttle: a frozen decoder sends PLIs in a burst, the encoder
    /// must not).
    pub last_pli_at: Option<Instant>,
    /// The screen counterpart of `last_pli_at`, kept on its own clock so a
    /// camera PLI and a screen PLI cannot suppress each other — the same split
    /// `kf_requested_at`/`screen_kf_requested_at` makes for retries.
    pub screen_last_pli_at: Option<Instant>,
    /// When the keyframe request for a pending layer switch was last issued.
    /// `None` while `waiting_kf` means "due now". Requests are retried until a
    /// keyframe actually arrives: one lost or too-early PLI must not strand the
    /// receiver, because `waiting_kf` gates the route and nothing is forwarded.
    pub kf_requested_at: Option<Instant>,
    /// The screen counterpart of `kf_requested_at`, kept separate so a camera
    /// retry cadence cannot suppress the screen's.
    pub screen_kf_requested_at: Option<Instant>,
    pub sent_frames: u64,
    pub sent_bytes: u64,
    /// Of `sent_frames`, the ones that carried the screen stream.
    pub screen_sent_frames: u64,
    pub recv_frames: u64,
    pub recv_bytes: u64,
    pub recv_gaps: u64,
    pub switches: u64,
    pub stalls: u64,
    /// Of `stalls`, the ones on the screen's first-keyframe gate: a screen frame
    /// withheld because this route had not yet seen a screen keyframe.
    pub screen_stalls: u64,
}

impl Route {
    fn new(pub_label: String, pub_id: u64, camera_mid: Mid) -> Self {
        Self {
            pub_label,
            pub_id,
            camera_mid,
            screen_mid: None,
            audio_mid: None,
            layer: Layer::Low,
            waiting_kf: true,
            screen_waiting_kf: true,
            pinned: false,
            pinned_layer: None,
            last_pli_at: None,
            screen_last_pli_at: None,
            kf_requested_at: None,
            screen_kf_requested_at: None,
            sent_frames: 0,
            sent_bytes: 0,
            screen_sent_frames: 0,
            recv_frames: 0,
            recv_bytes: 0,
            recv_gaps: 0,
            switches: 0,
            stalls: 0,
            screen_stalls: 0,
        }
    }
}

/// Upper bounds on the SDP the SFU will read. The offer is client-supplied, and
/// this is the only place the media plane parses it, so the limits live here.
///
/// The section ceiling is sized to the largest room the entitlement table can
/// grant (500 seats, ADR-0015): a subscriber there offers one video and one
/// audio m-line per other participant, so 1000 sections, and 2048 leaves the
/// two-to-one ratio room to hold at that size. The byte ceiling is far above
/// what a 1000-section offer serialises to (about 1 MB) and is the backstop
/// for a body that reached the media thread by some path other than the HTTP
/// route's own JSON limit.
const MAX_SDP_BYTES: usize = 4 * 1024 * 1024;
/// RFC 4566 bounds an sdp-line at 1024 bytes; str0m does not wrap, so the widest
/// legitimate line is the `a=group:BUNDLE` line — about 17 KB at the largest
/// room. 64 KB refuses a pathological unterminated line well under the total.
const MAX_SDP_LINE: usize = 64 * 1024;
/// See the section ceiling above.
const MAX_MEDIA_SECTIONS: usize = 2048;
/// A mid is 16 bytes in str0m (`str_id!(Mid, "Mid", 16, 3)`). A longer value
/// would be silently truncated by `Mid::from`, so it is refused instead of
/// quietly colliding with a short one.
const MAX_MID_BYTES: usize = 16;

/// The mids of an offer's media sections, split by kind and kept in the
/// offer's own order.
///
/// A subscriber's offer is the contract for which publisher lands on which
/// slot: it adds one video m-line per wanted participant, in the order it
/// listed them, and the client reads its slot map back in that same order.
/// Reading the order out of the offer here — rather than inferring it from the
/// order str0m happens to fire `MediaAdded` events in — makes the binding a
/// checked fact instead of a convention between two independently-correct
/// pieces of code, and keeps it right even if the WebRTC stack's event
/// ordering ever changes.
///
/// The input is untrusted text, so the parse is bounded and validating: a size
/// cap, a line cap, a section cap, and a refusal for an empty, over-long,
/// duplicated, or unattached mid. The only allocation is one entry per `a=mid`
/// line, which the section cap bounds.
///
/// `str::lines()` drops the CR of the `\r\n` endings str0m serialises, so the
/// values need no further trimming.
fn offer_mids(sdp: &str) -> Result<(Vec<Mid>, Vec<Mid>), String> {
    if sdp.len() > MAX_SDP_BYTES {
        return Err(format!(
            "offer SDP is {} bytes, over the {MAX_SDP_BYTES}-byte limit",
            sdp.len()
        ));
    }
    let (mut video, mut audio) = (Vec::new(), Vec::new());
    let mut seen: HashSet<Mid> = HashSet::new();
    let mut sections = 0usize;
    let mut kind = None;
    // Inside an `m=application` section (`true`): data channels live there,
    // not media, so its mid is skipped entirely below rather than bucketed
    // into the previous section's kind (which would mis-bind a subscriber's
    // positional routes by one slot).
    let mut in_application = false;
    for line in sdp.lines() {
        if line.len() > MAX_SDP_LINE {
            return Err(format!(
                "offer SDP has a {}-byte line, over the {MAX_SDP_LINE}-byte limit",
                line.len()
            ));
        }
        if line.starts_with("m=video") || line.starts_with("m=audio") {
            sections += 1;
            if sections > MAX_MEDIA_SECTIONS {
                return Err(format!(
                    "offer SDP has more than {MAX_MEDIA_SECTIONS} media sections"
                ));
            }
            kind = Some(line.starts_with("m=video"));
            in_application = false;
        } else if line.starts_with("m=application") {
            // Counted against the same section cap (an offer cannot smuggle
            // unbounded sections past it), but neither bucketed nor an error:
            // the application section is where an offer's data channels sit.
            sections += 1;
            if sections > MAX_MEDIA_SECTIONS {
                return Err(format!(
                    "offer SDP has more than {MAX_MEDIA_SECTIONS} media sections"
                ));
            }
            in_application = true;
        } else if let Some(value) = line.strip_prefix("a=mid:") {
            if in_application {
                continue;
            }
            if value.is_empty() {
                return Err("offer SDP has an empty a=mid".to_string());
            }
            if value.len() > MAX_MID_BYTES {
                return Err(format!(
                    "offer SDP has a {}-byte mid, over the {MAX_MID_BYTES}-byte limit",
                    value.len()
                ));
            }
            let mid = Mid::from(value);
            if !seen.insert(mid) {
                return Err(format!("offer SDP repeats mid {value:?}"));
            }
            match kind {
                // All video and all audio were offered before any mid in this
                // shape, but keep the split by the section the mid sits in.
                Some(true) => video.push(mid),
                Some(false) => audio.push(mid),
                None => return Err("offer SDP has an a=mid before any m= line".to_string()),
            }
        }
    }
    Ok((video, audio))
}

/// The data channels this session has open, by kind. Only publisher
/// sessions register them: a subscriber's channels are accepted by SCTP but
/// never stored, so nothing can route to or from them. The `ChannelId`s are
/// str0m's per-session handles, learned from `Event::ChannelOpen` and
/// forgotten on `Event::ChannelClose`; a kind whose channel the peer never
/// opened (or has closed) is `None`, and fan-out simply has nowhere to
/// write for it. One slot per kind: a second channel with the same label
/// replaces the first, which is the newest declaration of the same role in
/// the room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SfuChannels {
    /// The `or-rt` channel (unordered, at most once).
    pub rt: Option<ChannelId>,
    /// The `or-rel` channel (ordered, reliable): reactions ride here.
    pub rel: Option<ChannelId>,
    /// The `or-files` channel (ordered, reliable).
    pub files: Option<ChannelId>,
}

impl SfuChannels {
    /// The open channel of `kind`, if the peer opened one.
    pub fn get(&self, kind: DataChannelKind) -> Option<ChannelId> {
        match kind {
            DataChannelKind::Realtime => self.rt,
            DataChannelKind::Reliable => self.rel,
            DataChannelKind::Files => self.files,
        }
    }

    /// Record `id` as the open channel of `kind`, replacing any previous.
    pub fn set(&mut self, kind: DataChannelKind, id: ChannelId) {
        match kind {
            DataChannelKind::Realtime => self.rt = Some(id),
            DataChannelKind::Reliable => self.rel = Some(id),
            DataChannelKind::Files => self.files = Some(id),
        }
    }

    /// Forget `id`, if it is the channel recorded for its kind. Closing an
    /// unknown id is a no-op (it may be a channel this SFU never learned
    /// the label of).
    pub fn clear(&mut self, id: ChannelId) {
        if self.rt == Some(id) {
            self.rt = None;
        }
        if self.rel == Some(id) {
            self.rel = None;
        }
        if self.files == Some(id) {
            self.files = None;
        }
    }

    /// The kind whose slot holds `id`, if this session recorded it.
    pub fn kind_for(&self, id: ChannelId) -> Option<DataChannelKind> {
        if self.rt == Some(id) {
            Some(DataChannelKind::Realtime)
        } else if self.rel == Some(id) {
            Some(DataChannelKind::Reliable)
        } else if self.files == Some(id) {
            Some(DataChannelKind::Files)
        } else {
            None
        }
    }
}

/// Buffered-amount high-water mark per data-channel kind, in bytes: past it
/// the SFU stops writing to that channel and drops the payload instead of
/// unboundedly buffering behind a peer that is not draining. The tiers
/// mirror the client-side ceilings (`openroom-client-media`'s
/// `REALTIME_HIGH_WATER_BYTES` / `RELIABLE_HIGH_WATER_BYTES` /
/// `FILES_HIGH_WATER_BYTES`): the realtime channel is at-most-once state,
/// so its ceiling is small; the reliable channel carries reactions; files
/// may legitimately hold bulk.
pub fn sfu_high_water(kind: DataChannelKind) -> usize {
    match kind {
        DataChannelKind::Realtime => 128 * 1024,
        DataChannelKind::Reliable => 2 * 1024 * 1024,
        DataChannelKind::Files => 512 * 1024,
    }
}

/// Whether `buffered` bytes queued on a channel of `kind` is past its
/// high-water mark. Strictly greater: at exactly the mark a write is still
/// allowed, one byte past it is dropped.
fn over_high_water(kind: DataChannelKind, buffered: usize) -> bool {
    buffered > sfu_high_water(kind)
}

/// Whether the buffered amount queued on `client`'s channel of `kind` is
/// past its high-water mark, without writing anything. The chunk relay
/// checks this before a write so a backpressured receiver produces an
/// explicit abort for both ends instead of a silently dropped chunk.
fn channel_over_high_water(client: &mut Client, kind: DataChannelKind) -> bool {
    let Some(channel_id) = client.channels.get(kind) else {
        return false;
    };
    let Some(mut channel) = client.rtc.channel(channel_id) else {
        return false;
    };
    over_high_water(kind, channel.buffered_amount())
}

pub struct Client {
    pub id: u64,
    pub label: String,
    pub role: Role,
    pub rtc: Rtc,
    pub connected: bool,
    /// The room this session was accepted into, from the offer handler's
    /// room id. Reaction fan-out never crosses a room boundary, so this is
    /// the tag that decides it. Empty for the legacy accept paths that
    /// carry no room.
    pub room: String,
    /// This session's open data channels, by kind (see [`SfuChannels`]).
    pub channels: SfuChannels,
    /// Set when a reliable-channel write was skipped for backpressure and
    /// kept until the peer's ResyncRequest is served (or the peer leaves):
    /// a later successful write does not prove the skipped payload arrived.
    /// Until the resync, its overlay may be missing what was skipped.
    pub needs_resync: bool,
    /// Data-channel labels already logged as ignored on this subscriber
    /// leg: one bit per known kind (`dc_kind_bit`). The SFU never registers
    /// a subscriber's channels, so this bitmask is the log's only memory
    /// and stays bounded (a u8) however often a peer reopens the same label.
    sub_dc_ignored_logged: u8,
    /// Whether the one allowed line about data arriving on an unregistered
    /// channel id has been logged for this session. Bounded on purpose: a
    /// peer can send on ids this SFU never registered without limit, and the
    /// log must not grow with it.
    dc_unregistered_data_logged: bool,
    /// Whether the one allowed line about an unknown data-channel label has
    /// been logged for this session. Labels are peer-chosen strings, so
    /// without this a peer could grow the log with opens alone.
    dc_unknown_label_logged: bool,

    // Publisher side.
    pub pub_camera: Option<Mid>,
    /// The screen m-line a publisher writes on, when it offered one (the
    /// camera-then-screen shape). `None` for a camera-only publisher.
    pub pub_screen: Option<Mid>,
    pub pub_audio: Option<Mid>,
    pub pub_frames_in: u64,
    pub pub_bytes_in: u64,
    pub pub_gaps_in: u64,
    pub pub_video_frames: u64,
    /// Of `pub_video_frames`, the ones on the screen m-line.
    pub pub_screen_frames: u64,
    pub pub_audio_frames: u64,
    pub pub_unmatched_frames: u64,
    /// Which kind each of this publisher's video m-lines carries, bound from the
    /// offer's `video_kinds` at accept time (Camera when the list is absent).
    pub pub_kinds: HashMap<Mid, VideoKind>,
    /// Last RTP arrival per camera rid, refreshed as publisher media arrives.
    /// `retry_keyframes` reads it to tell a rid the publisher has stopped
    /// emitting (an inactive simulcast encoding) from one it is still producing:
    /// only the latter can ever clear a route's `waiting_kf`.
    pub pub_rid_last: HashMap<Rid, Instant>,

    // RTCP this session has sent, by type. For a publisher these are the reports
    // its send-side estimate is built from: RR (201), TWCC/transport-cc (205) and
    // PSFB (206: PLI/FIR/REMB). Without them a sender's congestion control has
    // nothing to ramp on, whatever the SDP promised.
    pub rtcp_rr: u64,
    pub rtcp_twcc: u64,
    pub rtcp_psfb_pli: u64,
    pub rtcp_psfb_fir: u64,
    pub rtcp_psfb_remb: u64,
    pub rtcp_other: u64,
    /// TWCC's media SSRC and its packet statuses sit past byte 7 of the RTCP
    /// packet, and str0m hands `Output::Transmit` SRTCP-protected bytes
    /// (`protect_rtcp` in `session.rs`), so those fields are ciphertext here and
    /// are deliberately not counted — a tally from them would be noise, not
    /// evidence. Nothing is lost by omitting them: libWebRTC routes
    /// transport-cc at the transport level and ignores TWCC's SSRC field, and
    /// this SFU's ingress loss is already reported as `gaps_in`.
    /// PLIs this SFU has queued for this publisher: `request_keyframe`
    /// increments it when the request is written, which is before it leaves on
    /// the next poll (`keyframe_requests` counts the same events globally).
    pub pli_sent: u64,

    // Subscriber side.
    /// One route per publisher this subscriber asked for, built at accept time
    /// from the offer's own m-line order — never from event order.
    pub routes: Vec<Route>,
    pub bwe_bps: u64,
    pub bwe_events: u64,
    pub egress_bps: u64,
    /// What the policy decided this subscriber's layer mix should cost.
    pub budget_bps: u64,
    pub degraded: bool,
    /// No promotion before this instant. Set when the estimator revokes.
    pub degrade_until: Instant,
    /// First tick of the current run of short readings, if any.
    pub short_since: Option<Instant>,
    pub demotions: u64,
    pub promotions: u64,
    pub cap_drops: u64,
    pub sent_audio: u64,
    /// `network_time` of the most recent audio access unit written to this
    /// subscriber's send queue and not yet counted. The next time this session
    /// is polled, the residence from UDP receive to that turn is recorded: the
    /// audio is transmitted inside that turn, so this is "receive to send".
    audio_pending_net: Option<Instant>,
    last_route_bytes: u64,
    last_measure: Instant,
    /// When this session next needs any attention. str0m reports it through
    /// `Output::Timeout`; polling before it is pure waste.
    pub next_poll: Instant,
    /// Something happened to this session since the last poll: input arrived or
    /// media was written to it.
    pub dirty: bool,

    pub bucket: Bucket,
    disconnected_at: Option<Instant>,
    /// Malformed access units counted in the current budget window, and when
    /// that window opened.
    parse_errors_in_window: u32,
    parse_window_started: Instant,
}

impl Client {
    fn route_by_mid(&mut self, mid: Mid) -> Option<&mut Route> {
        self.routes
            .iter_mut()
            .find(|r| r.camera_mid == mid || r.screen_mid == Some(mid) || r.audio_mid == Some(mid))
    }
}

/// One malformed packet is still one packet. This counts it against the
/// session's budget and disconnects only when the session keeps exceeding it;
/// returns whether the session was disconnected. Shared by the receive path
/// (a corrupt datagram) and the poll path (a payload str0m cannot depacketize).
/// The receive path charges both `RtcError::Packet` and `RtcError::Dtls` here;
/// the poll path only `Packet`. A datagram-scoped `Dtls` record error is still
/// not session-fatal on its own: tolerating it bounds a peer that keeps sending
/// junk, though it does not revive a handshake the provider has already failed.
fn note_parse_error(c: &mut Client, cfg: &Config, now: Instant) -> bool {
    if now.saturating_duration_since(c.parse_window_started) >= cfg.parse_error_window {
        c.parse_window_started = now;
        c.parse_errors_in_window = 0;
    }
    c.parse_errors_in_window += 1;
    if cfg.parse_error_limit > 0 && c.parse_errors_in_window > cfg.parse_error_limit {
        tracing::warn!(
            client = c.id,
            label = %c.label,
            errors = c.parse_errors_in_window,
            window_s = cfg.parse_error_window.as_secs(),
            "parse-error budget exhausted, disconnecting"
        );
        c.rtc.disconnect();
        return true;
    }
    false
}

/// Whether a `handle_input` error raised while feeding one received datagram is
/// that datagram's problem rather than the session's, so it can be charged to the
/// peer's parse-error budget instead of ending the call outright.
///
/// `Dtls` is a record it cannot decrypt and `Packet` a payload it cannot
/// depacketize; both are properties of the single datagram. `Net` is absent on
/// purpose: an unparseable datagram never reaches `handle_input` here - the
/// `DatagramRecv` conversion (`data.try_into()`) drops it first. Tolerating the
/// error bounds a peer that keeps sending junk; it does not revive a wedged
/// handshake. `wincrypto` - the provider the *client* uses on Windows, not this
/// SFU - stays `Failed` forever once its handshake match hits a non-handshake
/// status (`docs/perf/raw/windows-loopback-dtls-2026-11-26.txt`), so a session
/// that wedged there would still linger to its caller's timeout. This crate
/// uses `aws-lc-rs` on Windows for exactly that reason
/// (`crates/openroom-media/Cargo.toml`).
fn is_bad_datagram(e: &str0m::error::RtcError) -> bool {
    use str0m::error::RtcError;
    matches!(e, RtcError::Packet(..) | RtcError::Dtls(..))
}

/// The next stamp to hand str0m: never earlier than the last one this Sfu
/// handed out. Defensive only: both call sites pass a fresh
/// Instant::now() (poll_all itself takes no caller stamp), and Instant
/// is monotonic, so under today's callers this is a no-op. It exists so
/// a FUTURE caller feeding a snapshot stamp taken earlier cannot regress
/// str0m time per-Sfu: str0m (and dimpl, its SCTP stack, with its own
/// separately primed clock origin) treats a backwards step as
/// 'Time went backwards'.
fn monotonic_next(prev: Instant, now: Instant) -> Instant {
    now.max(prev)
}

#[derive(Serialize, Clone, Default)]
pub struct PubStat {
    pub id: u64,
    pub label: String,
    pub connected: bool,
    pub frames_in: u64,
    pub video_frames: u64,
    /// Of `video_frames`, the ones on the publisher's screen m-line.
    pub screen_frames: u64,
    pub audio_frames: u64,
    pub unmatched_frames: u64,
    pub bytes_in: u64,
    pub gaps_in: u64,
    /// RTCP the SFU has sent this publisher, by type (see `Client`). A sender
    /// whose TWCC count is 0 has no transport-cc feedback and will sit at its
    /// minimum estimate.
    pub rtcp_rr: u64,
    pub rtcp_twcc: u64,
    pub rtcp_psfb_pli: u64,
    pub rtcp_psfb_fir: u64,
    pub rtcp_psfb_remb: u64,
    pub rtcp_other: u64,
    pub pli_sent: u64,
}

#[derive(Serialize, Clone, Default)]
pub struct SubStat {
    pub id: u64,
    pub label: String,
    pub connected: bool,
    pub streams: usize,
    pub high_streams: usize,
    pub recv_frames: u64,
    pub recv_bytes: u64,
    pub recv_gaps: u64,
    pub sent_frames: u64,
    /// Frames dropped because a switch was pending and the frame was not the
    /// awaited keyframe (proof the route actually gated on the new layer).
    pub stalls: u64,
    pub sent_audio: u64,
    pub switches: u64,
    pub bwe_bps: u64,
    pub egress_bps: u64,
    pub budget_bps: u64,
    pub bwe_events: u64,
    pub degraded: bool,
    pub demotions: u64,
    pub promotions: u64,
    pub cap_drops: u64,
    /// Screen frames this subscriber's routes actually wrote to their send
    /// queue — the number the SFU handed downstream.
    pub screen_sent_frames: u64,
    /// Screen frames withheld by a route's first-keyframe gate.
    pub screen_stalls: u64,
}

#[derive(Serialize, Clone, Default)]
pub struct Skip {
    pub no_rid: u64,
    pub other_layer: u64,
    pub stalled: u64,
    pub no_writer: u64,
    pub no_pt: u64,
    pub write_err: u64,
    pub audio_no_mid: u64,
    /// Screen frames skipped because the route had no screen m-line.
    pub screen_no_mid: u64,
}

#[derive(Serialize, Clone, Default)]
pub struct Stats {
    pub uptime_s: f64,
    pub publishers: usize,
    pub subscribers: usize,
    pub clients: usize,
    /// Media sessions accepted since start, one per offer (a participant's
    /// publisher and subscriber legs are separate sessions).
    pub sessions_created: u64,
    /// Sessions reaped after ICE teardown.
    pub sessions_closed: u64,
    /// Subscriber routes whose publisher no longer resolves to a session.
    /// Zero at rest after a churn run means no route outlived its publisher.
    pub stale_routes: u64,
    pub receiver_streams: usize,
    pub high_streams: usize,
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    pub pps_in: f64,
    pub pps_out: f64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub mbps_out: f64,
    pub frames_in: u64,
    pub writes_forwarded: u64,
    pub write_errors: u64,
    /// Access units str0m could not depacketize (a malformed payload from one
    /// publisher). Dropped individually: a bad frame is not a dead session.
    pub parse_errors: u64,
    /// Sessions closed because they kept exceeding the parse-error budget.
    pub parse_error_disconnects: u64,
    pub send_drops: u64,
    pub cap_drops: u64,
    pub unaccepted_datagrams: u64,
    pub keyframe_requests: u64,
    /// Of those, how many were relayed from a subscriber's own PLI/FIR.
    pub keyframe_relayed: u64,
    pub skips: Skip,
    pub video_no_rid: u64,
    /// Audio access units from a host-muted publisher, dropped by the SFU
    /// itself (the client's cooperation is not required).
    pub muted_audio_drops: u64,
    /// Screen access units dropped because the publisher was not the room's
    /// authorized presenter. Nobody is authorized by default.
    pub screen_gated_drops: u64,
    /// Data-channel payloads dropped for exceeding their channel kind's
    /// inbound payload bound, before decode.
    pub reaction_dropped_oversize: u64,
    /// Reaction sends dropped by the per-sender rate limiter.
    pub reaction_dropped_ratelimit: u64,
    /// Reaction broadcasts skipped for one target because its channel was
    /// past the buffered-amount high-water mark, across all kinds.
    pub dc_dropped_backpressure: u64,
    /// The same drops split by the kind of channel they were headed for
    /// (see [`sfu_high_water`]). The reliable tier moves for reaction,
    /// whiteboard and file-control fan-out, and the files tier for a file
    /// chunk relayed to a receiver's `or-files` leg; the realtime tier has
    /// no writer yet.
    pub dc_rt_dropped_backpressure: u64,
    pub dc_rel_dropped_backpressure: u64,
    pub dc_files_dropped_backpressure: u64,
    /// Whiteboard objects accepted and broadcast since start.
    pub wb_commits: u64,
    /// Whiteboard objects removed (single erases count 1; a board clear
    /// counts every object it removed).
    pub wb_erases: u64,
    /// Whiteboard snapshots sent to one peer (state broadcast + chunks),
    /// late-joiner and resync paths together.
    pub wb_snapshots_sent: u64,
    /// Whiteboard realtime ops (laser/stroke delta) dropped by the
    /// per-sender realtime limiter.
    pub wb_rt_dropped_ratelimit: u64,
    /// Reliable-tier ops dropped by the per-sender reliable limiter:
    /// whiteboard ops (resync requests share this tier) and file offers.
    pub wb_rel_dropped_ratelimit: u64,
    /// Whiteboard ops refused for permission (draw disabled, or a
    /// control action reserved to the board owner).
    pub wb_rejected_permission: u64,
    /// Sticky canvas ops refused because the board was not open.
    pub wb_rejected_closed: u64,
    /// Client-sent canvas broadcasts dropped: the SFU is the only
    /// broadcaster, so a client broadcast is a spoof attempt.
    pub wb_rejected_spoof: u64,
    /// Whiteboard commits refused because the target page is at the
    /// per-page object cap.
    pub wb_rejected_cap: u64,
    /// Board opens refused by the stage arbiter (a screen is authorized).
    pub wb_rejected_stage: u64,
    /// Other whiteboard refusals: bad page, page limit, duplicate or
    /// missing object, screen-scope sticky op, undecodable canvas payload.
    pub wb_rejected_invalid: u64,
    /// Annotation ops dropped because the share session they named is not
    /// the room's current, active one (never started, stopped, superseded).
    pub ann_stale_session_dropped: u64,
    /// Annotation ops refused for permission: a viewer with viewer
    /// annotation off, a viewer erasing another author's object, or a
    /// viewer clearing the layer.
    pub ann_permission_denied: u64,
    /// Laser moves relayed by the SFU, whiteboard and screen-annotation
    /// scopes together (the count the sampled per-peer DEBUG line names).
    pub canvas_laser_relayed: u64,
    /// File offers accepted and broadcast since start.
    pub ft_offers: u64,
    /// Accepted withdrawals (a sender took its own offer back).
    pub ft_withdraws: u64,
    /// Pull starts accepted and forwarded to the offering sender.
    pub ft_pulls: u64,
    /// File chunks relayed sender -> receiver on `or-files`.
    pub ft_chunks_relayed: u64,
    /// File payload bytes relayed (chunk data only; headers excluded).
    pub ft_bytes_relayed: u64,
    /// Transfers the SFU itself aborted because a receiver's files channel
    /// was past its high-water mark.
    pub ft_aborts_backpressure: u64,
    /// Chunks dropped because they did not match a registered transfer
    /// triple (wrong sender, wrong destination, or no such transfer).
    pub ft_unauthorized_chunks_dropped: u64,
    pub policy_ticks: u64,
    pub switches_total: u64,
    pub degrade_transitions: u64,
    pub degraded_now: usize,
    /// Configured per-subscriber budget (0 = policy driven by `top_h`).
    pub budget_kbps: u64,
    /// Configured screen-share egress budget, reporting only.
    pub screen_kbps: u64,
    /// Subscribers whose mandatory layers alone exceed the configured budget.
    pub subs_over_budget: usize,
    /// Media-thread loop instrumentation.
    pub loop_iters: u64,
    pub full_batches: u64,
    pub max_batch: u64,
    /// Mean time spent inside the poll sweep, in microseconds.
    pub poll_avg_us: f64,
    /// Share of the poll sweep spent inside `send_to`.
    pub send_share: f64,
    /// Rounds per client per sweep (each round payloads one AU per media).
    pub rounds_per_client: f64,
    /// Microseconds per transmitted datagram, send side only.
    pub send_us_per_pkt: f64,
    /// SFU-side audio residence: UDP receive of the access unit to the
    /// subscriber's turn in which it is transmitted (`audio_res_*`), and the
    /// receive-to-hand-off sub-leg (`audio_handoff_*`), in microseconds. A
    /// bounded reservoir, so the percentiles describe the run's start.
    pub audio_res_n: u64,
    pub audio_res_p50_us: f64,
    pub audio_res_p95_us: f64,
    pub audio_res_p99_us: f64,
    pub audio_res_max_us: f64,
    pub audio_handoff_p50_us: f64,
    pub audio_handoff_p95_us: f64,
    pub audio_handoff_max_us: f64,
    pub bwe_events_total: u64,
    pub rss_kb: u64,
    pub rss_hwm_kb: u64,
    pub cpu_ticks: u64,
    pub per_pub: Vec<PubStat>,
    pub per_sub: Vec<SubStat>,
}

/// How many residence samples the SFU keeps. At 20 audio streams x 50 pps this
/// covers ~200 s — long enough for the distribution — and is bounded so a
/// multi-hour run cannot grow the media thread's memory.
const AUDIO_RES_CAP: usize = 200_000;

/// The audio-first ordering key for one pass: `true` for a video access unit,
/// which sorts *after* audio. An audio unit that must go out must not wait
/// behind a burst of video in the same pass, or it lands late in the
/// subscriber's send queue — the tens of milliseconds the residence probe
/// measures. `pub_audio` maps a publisher id to its negotiated audio mid.
fn is_video(from: u64, mid: Mid, pub_audio: &HashMap<u64, Mid>) -> bool {
    pub_audio.get(&from) != Some(&mid)
}

/// Nearest-rank percentile of an ascending slice of nanosecond samples,
/// returned in microseconds. Zero for an empty slice.
fn pct_us(sorted_ns: &[u64], p: f64) -> f64 {
    if sorted_ns.is_empty() {
        return 0.0;
    }
    let rank = ((sorted_ns.len() as f64 - 1.0) * p).round() as usize;
    sorted_ns[rank.min(sorted_ns.len() - 1)] as f64 / 1000.0
}

/// The bit one known data-channel kind owns in a `Client`'s
/// `sub_dc_ignored_logged` mask.
fn dc_kind_bit(kind: DataChannelKind) -> u8 {
    match kind {
        DataChannelKind::Realtime => 1,
        DataChannelKind::Reliable => 2,
        DataChannelKind::Files => 4,
    }
}

/// Which leg a data-channel fan-out writes to: the first publisher leg with
/// the channel open, in client order. A subscriber leg is never a target:
/// the SFU writes SCTP data to publisher sessions only, and a subscriber's
/// channels are not even registered (`Event::ChannelOpen` ignores them).
/// `None` when no publisher leg has the channel open. `legs` yields
/// `(client index, role, has the channel open)`; the returned value is the
/// winning client index.
fn pub_leg(legs: impl Iterator<Item = (usize, Role, bool)>) -> Option<usize> {
    let mut legs = legs;
    legs.find(|(_, role, has_channel)| *role == Role::Pub && *has_channel)
        .map(|(idx, _, _)| idx)
}

/// What one backpressure-guarded data-channel write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteOutcome {
    /// The payload was queued on the channel.
    Written,
    /// The channel's buffered amount was past its kind's high-water mark:
    /// nothing was written and the payload is dropped.
    DroppedBackpressure,
    /// There is no open channel of that kind (its handle is gone, or the
    /// write itself failed).
    NoChannel,
}

/// One write to `client`'s channel of `kind`, guarded by the kind's
/// buffered-amount high-water mark ([`sfu_high_water`]): past it nothing is
/// written, so a peer that is not draining cannot grow the SCTP queue
/// without bound. Every payload the SFU sends is ordered and reliable.
///
/// The channel handle borrows the client's `rtc`, so it is confined to this
/// function and dropped before the caller touches the client's own fields
/// (`needs_resync`, `dirty`).
fn try_write_channel(client: &mut Client, kind: DataChannelKind, bytes: &[u8]) -> WriteOutcome {
    let Some(channel_id) = client.channels.get(kind) else {
        return WriteOutcome::NoChannel;
    };
    let Some(mut channel) = client.rtc.channel(channel_id) else {
        tracing::debug!(
            client = client.id,
            participant = %client.label,
            channel_kind = ?kind,
            "datachannel broadcast: channel handle unavailable, skipping"
        );
        return WriteOutcome::NoChannel;
    };
    if over_high_water(kind, channel.buffered_amount()) {
        return WriteOutcome::DroppedBackpressure;
    }
    match channel.write(true, bytes) {
        Ok(_) => WriteOutcome::Written,
        Err(e) => {
            tracing::debug!(
                client = client.id,
                participant = %client.label,
                channel_kind = ?kind,
                error = ?e,
                "datachannel broadcast write failed"
            );
            WriteOutcome::NoChannel
        }
    }
}

pub struct Sfu {
    socket: Arc<std::net::UdpSocket>,
    /// Host candidates this SFU hands out in SDP answers, most-preferred first.
    /// One address is the normal case; a LAN deployment lists the LAN IP and
    /// `127.0.0.1` so a phone and a same-machine browser each get an address
    /// they can reach (docs/network/lan-setup-howto.md). Never empty: `new`
    /// refuses an empty list.
    advertises: Vec<SocketAddr>,
    clients: Vec<Client>,
    /// Source address -> client id. Each synthetic peer and each browser uses
    /// its own UDP socket, so this is a stable key and keeps the per-datagram
    /// cost O(1) instead of O(clients).
    by_addr: HashMap<SocketAddr, u64>,
    pub cfg: Config,
    next_id: u64,
    sessions_closed: u64,
    started: Instant,
    datagrams_in: u64,
    datagrams_out: u64,
    bytes_in: u64,
    bytes_out: u64,
    frames_in: u64,
    writes_forwarded: u64,
    write_errors: u64,
    parse_errors: u64,
    parse_error_disconnects: u64,
    send_drops: u64,
    cap_drops: u64,
    unaccepted: u64,
    keyframe_requests: u64,
    keyframe_relayed: u64,
    skips: Skip,
    video_no_rid: u64,
    policy_ticks: u64,
    switches_total: u64,
    degrade_transitions: u64,
    bwe_events_total: u64,
    epoch: u64,
    next_rank: Instant,
    /// The latest instant this Sfu has handed to str0m (see
    /// monotonic_next); poll_all clamps its tick against it so a stale
    /// caller snapshot cannot move any session's clock backwards.
    last_now: Instant,
    /// Loop instrumentation: how often the media thread cycles, how long the
    /// poll sweep takes, and how often the receive batch hit its cap.
    loop_iters: u64,
    poll_ns_total: u64,
    full_batches: u64,
    max_batch: u64,
    send_ns_total: u64,
    rounds_total: u64,
    transmits_total: u64,
    /// Bounded reservoirs for the SFU-side audio residence measurement (see
    /// `Stats::audio_res_*`). Capped so a long run cannot grow memory; once
    /// full, further samples are counted but not stored.
    audio_res_ns: Vec<u64>,
    audio_handoff_ns: Vec<u64>,
    audio_res_dropped: u64,
    /// Publisher label -> id, refreshed whenever the client set changes.
    pub_ids: HashMap<String, u64>,
    dirty_map: bool,
    /// Publisher labels the room has host-muted. Their audio access units are
    /// dropped here, on the media thread, whether or not the client obeyed
    /// the mute message.
    audio_gated: HashSet<String>,
    muted_audio_drops: u64,
    /// Publisher labels whose camera the room reports off. Their camera
    /// keyframe requests are dropped at the SFU: a camera that is off cannot
    /// answer one, so asking it every retry tick would be a PLI storm aimed at
    /// an idle publisher. Screen authorization is separate (`screen_allowed`).
    video_disabled: HashSet<String>,
    /// Publisher labels authorized to have their screen RTP leave the SFU. The
    /// room's current presenter is the only member ever added; nobody is
    /// authorized by default.
    screen_allowed: HashSet<String>,
    screen_gated_drops: u64,
    /// Per-participant reaction rate limiters, keyed by label. An entry is
    /// created by a sender's first reaction and removed when its last
    /// session is reaped (see `reap`), so the map holds at most one entry
    /// per live participant.
    reaction_limiters: HashMap<String, ReactionRateLimiter>,
    /// Monotonic counter stamped into every reaction broadcast, wrapping
    /// at `u32::MAX`. It is one global counter, not one per room: within
    /// any single room the broadcasts a receiver sees are a strictly
    /// increasing subsequence of it, which is the per-room sequencing
    /// receivers rely on (duplicate/overtaken detection). A receiver in
    /// two rooms would see one interleaved sequence; it follows one room.
    reaction_seq: u32,
    /// Data-channel payloads dropped for exceeding their kind's inbound
    /// bound (plain fields: the single media thread owns `Sfu`, matching
    /// the other counters here).
    reaction_dropped_oversize: u64,
    /// Reaction sends dropped by [`ReactionRateLimiter`].
    reaction_dropped_ratelimit: u64,
    /// Broadcasts skipped for a backpressured target, across all channel
    /// kinds (see [`sfu_high_water`]).
    dc_dropped_backpressure: u64,
    /// The same drops split by the kind of channel they would have been
    /// written to. The reliable tier moves for reaction, whiteboard and
    /// file-control fan-out, and the files tier for a file chunk relayed to
    /// a receiver's `or-files` leg; the realtime tier has no writer yet, and
    /// the tiers exist so each writer is measured on its own, not folded in.
    dc_rt_dropped_backpressure: u64,
    dc_rel_dropped_backpressure: u64,
    dc_files_dropped_backpressure: u64,
    /// Per-room authoritative whiteboard state, keyed by room id (the same
    /// string accepted sessions carry; fan-out never crosses it). Created
    /// lazily on a room's first canvas op; an entry holds at most 10 pages
    /// by 2000 objects (see the whiteboard module), so the map is bounded
    /// by rooms times that cap, never by peer input rate. The SFU has no
    /// host notion (the roster lives in openroom-app), so board control is
    /// owner-only -- see the whiteboard module docs.
    boards: HashMap<String, WhiteboardRoomState>,
    /// Per-participant whiteboard limiters (realtime/reliable/resync
    /// buckets + laser sequence), keyed by label like reaction_limiters
    /// and evicted on the same reap, so memory is flat over a 30 h run.
    wb_limiters: HashMap<String, WbPeerLimiters>,
    /// Next snapshot id handed to a late joiner / resyncing peer. Zero is
    /// skipped so an id of 0 never names a real snapshot.
    wb_snapshot_next: u32,
    wb_commits: u64,
    wb_erases: u64,
    wb_snapshots_sent: u64,
    wb_rt_dropped_ratelimit: u64,
    wb_rel_dropped_ratelimit: u64,
    wb_rejected_permission: u64,
    wb_rejected_closed: u64,
    wb_rejected_spoof: u64,
    wb_rejected_cap: u64,
    wb_rejected_stage: u64,
    wb_rejected_invalid: u64,
    /// Per-room authoritative screen-annotation state, keyed by room id
    /// exactly like `boards` (fan-out never crosses it). One share at a
    /// time; an entry holds at most MAX_OBJECTS_PER_PAGE objects, so the
    /// map is bounded by rooms times that cap.
    annotations: HashMap<String, AnnotationRoomState>,
    ann_stale_session_dropped: u64,
    ann_permission_denied: u64,
    canvas_laser_relayed: u64,
    /// Per-room authoritative file-transfer catalog, keyed by room id
    /// exactly like `boards` and retained with it (an empty room keeps no
    /// catalog). Bounded by the proto's offer caps per room, never by peer
    /// input rate.
    file_catalogs: HashMap<String, FileRoomCatalog>,
    /// Per-participant file-offer limiters (5 offers per 10 s, burst 5),
    /// keyed by label like `wb_limiters` and evicted on the same reap, so
    /// memory is flat over a long run.
    file_offer_limiters: HashMap<String, OfferRateLimiter>,
    ft_offers: u64,
    ft_withdraws: u64,
    ft_pulls: u64,
    ft_chunks_relayed: u64,
    ft_bytes_relayed: u64,
    ft_aborts_backpressure: u64,
    ft_unauthorized_chunks_dropped: u64,
}

impl Sfu {
    pub fn new(socket: Arc<std::net::UdpSocket>, advertises: Vec<SocketAddr>, cfg: Config) -> Self {
        assert!(
            !advertises.is_empty(),
            "an SFU needs at least one advertise address to put in SDP answers"
        );
        Self {
            socket,
            advertises,
            clients: Vec::new(),
            by_addr: HashMap::new(),
            cfg,
            next_id: 0,
            sessions_closed: 0,
            started: Instant::now(),
            datagrams_in: 0,
            datagrams_out: 0,
            bytes_in: 0,
            bytes_out: 0,
            frames_in: 0,
            writes_forwarded: 0,
            write_errors: 0,
            parse_errors: 0,
            parse_error_disconnects: 0,
            send_drops: 0,
            cap_drops: 0,
            unaccepted: 0,
            keyframe_requests: 0,
            keyframe_relayed: 0,
            skips: Skip::default(),
            video_no_rid: 0,
            policy_ticks: 0,
            switches_total: 0,
            degrade_transitions: 0,
            bwe_events_total: 0,
            epoch: 0,
            next_rank: Instant::now(),
            last_now: Instant::now(),
            loop_iters: 0,
            poll_ns_total: 0,
            full_batches: 0,
            max_batch: 0,
            send_ns_total: 0,
            rounds_total: 0,
            transmits_total: 0,
            audio_res_ns: Vec::new(),
            audio_handoff_ns: Vec::new(),
            audio_res_dropped: 0,
            pub_ids: HashMap::new(),
            dirty_map: true,
            audio_gated: HashSet::new(),
            muted_audio_drops: 0,
            video_disabled: HashSet::new(),
            screen_allowed: HashSet::new(),
            screen_gated_drops: 0,
            reaction_limiters: HashMap::new(),
            reaction_seq: 0,
            reaction_dropped_oversize: 0,
            reaction_dropped_ratelimit: 0,
            dc_dropped_backpressure: 0,
            dc_rt_dropped_backpressure: 0,
            dc_rel_dropped_backpressure: 0,
            dc_files_dropped_backpressure: 0,
            boards: HashMap::new(),
            wb_limiters: HashMap::new(),
            wb_snapshot_next: 0,
            wb_commits: 0,
            wb_erases: 0,
            wb_snapshots_sent: 0,
            wb_rt_dropped_ratelimit: 0,
            wb_rel_dropped_ratelimit: 0,
            wb_rejected_permission: 0,
            wb_rejected_closed: 0,
            wb_rejected_spoof: 0,
            wb_rejected_cap: 0,
            wb_rejected_stage: 0,
            wb_rejected_invalid: 0,
            annotations: HashMap::new(),
            ann_stale_session_dropped: 0,
            ann_permission_denied: 0,
            canvas_laser_relayed: 0,
            file_catalogs: HashMap::new(),
            file_offer_limiters: HashMap::new(),
            ft_offers: 0,
            ft_withdraws: 0,
            ft_pulls: 0,
            ft_chunks_relayed: 0,
            ft_bytes_relayed: 0,
            ft_aborts_backpressure: 0,
            ft_unauthorized_chunks_dropped: 0,
        }
    }

    /// The address reported to str0m as the packet's destination. The first
    /// candidate is used: a datagram arrives on the one socket whichever local
    /// address the sender aimed at, and str0m needs a destination that matches
    /// a configured local candidate to route the input.
    fn primary(&self) -> SocketAddr {
        self.advertises[0]
    }

    pub fn note_loop(&mut self, iter_ns: u64, batch: usize) {
        self.loop_iters += 1;
        self.poll_ns_total += iter_ns;
        if batch >= 512 {
            self.full_batches += 1;
        }
        if batch as u64 > self.max_batch {
            self.max_batch = batch as u64;
        }
    }

    fn build_rtc(&self, role: Role) -> Rtc {
        let mut cfg = Rtc::builder()
            .set_ice_lite(self.cfg.ice_lite)
            .set_send_buffer_video(self.cfg.send_buffer_video)
            .set_send_buffer_audio(self.cfg.send_buffer_audio)
            .set_reordering_size_audio(self.cfg.reordering_audio);
        if self.cfg.audio_playout_delay_ms.is_some() {
            // str0m re-maps this to whatever id the offer used, so the answer
            // only carries the extension when the receiver offered it; the
            // placeholder id just has to be free in the session map.
            cfg = cfg.set_extension(5, Extension::PlayoutDelay);
        }
        if self.cfg.prefer_h264 {
            // Payload-type order in the answer decides what the sender encodes;
            // this is the S1 finding, carried over.
            cfg = cfg.clear_codecs();
            cfg = cfg.enable_h264(true);
            cfg = cfg.enable_opus(true);
            cfg = cfg.enable_vp8(true);
        }
        if role == Role::Sub {
            // Only the sending side needs an estimate.
            cfg = cfg.enable_bwe(Some(Bitrate::mbps(100)));
        }
        let mut rtc = cfg.build();
        // Prime str0m's clock with a real Timeout before anything can call
        // accept_offer on this Rtc. WHY: Rtc::new leaves
        // last_now = already_happened() (str0m's BEGINNING origin: the
        // first-ever prime instant minus 3600s) with need_init_time set;
        // the first handle_input(Timeout(_)) runs init_time (str0m 0.15
        // lib.rs:1780-1791), anchoring the Instant->unix conversion at that
        // real now. Without the prime, accept_offer initializes SCTP with
        // sctp.init(last_now = already_happened) while dimpl has already
        // primed its OWN separate BEGINNING later, so
        // already_happened_S < beginning_D and every join logged dimpl's
        // 'Time went backwards' once (94x across the row50 server logs,
        // clustered at joins). A failed prime is warned, not swallowed:
        // accept_offer surfaces any real problem next. The stamp is
        // clamped against this Sfu's last handed-out instant like every
        // other tick it feeds str0m (see monotonic_next).
        let prime = monotonic_next(self.last_now, Instant::now());
        if let Err(e) = rtc.handle_input(Input::Timeout(prime)) {
            tracing::warn!(
                "sfu: priming str0m clock at build failed (continuing to accept): {e:?}"
            );
        }
        rtc
    }

    /// A camera-only accept: the shape every caller used before screen share.
    /// The general exchange is [`Self::accept_offer_kinds`], which this passes
    /// an empty `video_kinds` to and the empty room to: a session accepted
    /// this way shares reaction fan-out only with other room-less sessions,
    /// which is to say it has nowhere to fan out to. Callers that know the
    /// participant's room (the HTTP offer handler) use the general form.
    pub fn accept_offer(
        &mut self,
        offer: SdpOffer,
        role: Role,
        label: String,
        wanted: Vec<String>,
    ) -> Result<(u64, SdpAnswer), String> {
        self.accept_offer_kinds(offer, role, label, wanted, &[], "")
    }

    pub fn accept_offer_kinds(
        &mut self,
        offer: SdpOffer,
        role: Role,
        label: String,
        wanted: Vec<String>,
        video_kinds: &[VideoKind],
        room: &str,
    ) -> Result<(u64, SdpAnswer), String> {
        // A subscriber's routes are bound from its offer's own m-line order, so
        // the offer and the wanted list have to agree. The answer carries the
        // offer's video m-lines matched to that list positionally: a trimmed
        // list or one m-line more than there is an entry for would put a later
        // participant's stream on the wrong slot. Refusing is the only outcome
        // that cannot do that. `openroom-http` checks the same count before it gets
        // here; the check lives here too, where the routes are actually built,
        // so no other caller can bypass it.
        //
        // The parser bounds and validates every accepted offer, either role.
        // The shape of a subscriber's routes comes from `video_kinds`, in the
        // offer's own order:
        //   * absent/empty -> one camera m-line per wanted participant, the
        //     shape that predates screen share;
        //   * [Camera; n]  -> the same camera-only shape, tagged explicitly;
        //   * [Camera, Screen] repeated n times -> two m-lines per participant,
        //     the k-th participant's camera at 2k and screen at 2k+1;
        //   * anything else -> refused, because a wrong shape would bind a
        //     stream to the wrong participant's tile.
        // A publisher's tags are matched to its own video m-lines by kind.
        let (offer_video, offer_audio) = offer_mids(&offer.to_sdp_string())?;
        let mut screen_shape = false;
        if role == Role::Sub {
            if video_kinds.is_empty() {
                if offer_video.len() != wanted.len()
                    || (!offer_audio.is_empty() && offer_audio.len() != wanted.len())
                {
                    return Err(format!(
                        "a subscriber offer for {} participants carries {} video and {} audio \
                         m-lines; the answer is matched to the list positionally, so it needs \
                         exactly {} video and 0 or {} audio",
                        wanted.len(),
                        offer_video.len(),
                        offer_audio.len(),
                        wanted.len(),
                        wanted.len()
                    ));
                }
            } else {
                if video_kinds.len() != offer_video.len() {
                    return Err(format!(
                        "a subscriber offer carries {} video m-lines but {} video_kinds tags; \
                         they must agree, one tag per m-line",
                        offer_video.len(),
                        video_kinds.len()
                    ));
                }
                let camera_only = video_kinds.iter().all(|k| *k == VideoKind::Camera);
                let camera_screen = video_kinds.len() >= 2
                    && video_kinds.len().is_multiple_of(2)
                    && video_kinds
                        .chunks(2)
                        .all(|c| c[0] == VideoKind::Camera && c[1] == VideoKind::Screen);
                if camera_only && offer_video.len() == wanted.len() {
                    // The camera-only shape, tagged explicitly.
                } else if camera_screen && offer_video.len() == 2 * wanted.len() {
                    screen_shape = true;
                } else {
                    return Err(format!(
                        "a subscriber offer with {} video m-lines and {} video_kinds tags is \
                         not a supported shape for {} participants: it must be one Camera per \
                         participant ({} m-lines) or a Camera then Screen per participant \
                         ({} m-lines)",
                        offer_video.len(),
                        video_kinds.len(),
                        wanted.len(),
                        wanted.len(),
                        2 * wanted.len()
                    ));
                }
                if !offer_audio.is_empty() && offer_audio.len() != wanted.len() {
                    return Err(format!(
                        "a subscriber offer carries {} audio m-lines; expected 0 or {} (one \
                         per participant)",
                        offer_audio.len(),
                        wanted.len()
                    ));
                }
            }
        }

        let mut rtc = self.build_rtc(role);
        for addr in &self.advertises {
            let cand = Candidate::host(*addr, "udp")
                .map_err(|e| format!("bad advertise addr {addr:?}: {e}"))?;
            rtc.add_local_candidate(cand);
        }
        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| format!("accept_offer: {e:?}"))?;

        // One route per wanted publisher. In the camera-only shape the k-th
        // video m-line is the route's camera mid; in the screen shape the k-th
        // participant's camera is at 2k and its screen at 2k+1. The audio mid is
        // the k-th audio m-line when the subscriber offered any. `pub_id` is
        // resolved by label, so a publisher that has not joined yet sits at 0
        // until `refresh_pub_ids` fills it in (the same sentinel a label with no
        // session has always used).
        let routes = if role == Role::Sub {
            wanted
                .iter()
                .enumerate()
                .map(|(k, lbl)| {
                    let (camera_mid, screen_mid) = if screen_shape {
                        (offer_video[2 * k], Some(offer_video[2 * k + 1]))
                    } else {
                        (offer_video[k], None)
                    };
                    let mut r = Route::new(
                        lbl.clone(),
                        self.pub_ids.get(lbl).copied().unwrap_or(0),
                        camera_mid,
                    );
                    r.screen_mid = screen_mid;
                    r.audio_mid = offer_audio.get(k).copied();
                    r
                })
                .collect()
        } else {
            Vec::new()
        };

        // A publisher's video m-lines carry their kind from the offer's tags, in
        // the offer's own order; an absent or shorter list is camera-only, the
        // shape that predates screen share.
        let pub_kinds: HashMap<Mid, VideoKind> = if role == Role::Pub {
            offer_video
                .iter()
                .enumerate()
                .map(|(i, m)| (*m, video_kinds.get(i).copied().unwrap_or(VideoKind::Camera)))
                .collect()
        } else {
            HashMap::new()
        };

        self.next_id += 1;
        let id = self.next_id;
        self.clients.push(Client {
            id,
            label,
            role,
            rtc,
            connected: false,
            room: room.to_string(),
            channels: SfuChannels::default(),
            needs_resync: false,
            sub_dc_ignored_logged: 0,
            dc_unregistered_data_logged: false,
            dc_unknown_label_logged: false,
            pub_camera: None,
            pub_screen: None,
            pub_audio: None,
            pub_frames_in: 0,
            pub_bytes_in: 0,
            pub_gaps_in: 0,
            pub_video_frames: 0,
            pub_screen_frames: 0,
            pub_audio_frames: 0,
            pub_unmatched_frames: 0,
            pub_kinds,
            pub_rid_last: HashMap::new(),
            rtcp_rr: 0,
            rtcp_twcc: 0,
            rtcp_psfb_pli: 0,
            rtcp_psfb_fir: 0,
            rtcp_psfb_remb: 0,
            rtcp_other: 0,
            pli_sent: 0,
            routes,
            bwe_bps: 0,
            bwe_events: 0,
            egress_bps: 0,
            budget_bps: 0,
            degraded: false,
            degrade_until: Instant::now(),
            short_since: None,
            demotions: 0,
            promotions: 0,
            cap_drops: 0,
            sent_audio: 0,
            audio_pending_net: None,
            last_route_bytes: 0,
            last_measure: Instant::now(),
            next_poll: Instant::now(),
            dirty: true,
            bucket: Bucket::new(Instant::now()),
            disconnected_at: None,
            parse_errors_in_window: 0,
            parse_window_started: Instant::now(),
        });
        self.dirty_map = true;
        Ok((id, answer))
    }

    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Disconnect every session carrying `label` (participant left the room).
    /// The sessions die via ICE teardown; the reap pass removes them.
    pub fn drop_label(&mut self, label: &str) {
        for c in self.clients.iter_mut().filter(|c| c.label == label) {
            tracing::info!(client = c.id, label = %c.label, "dropping on request");
            c.rtc.disconnect();
        }
        // A room-level departure ends the presenter's annotation share now
        // (viewers are told at once) rather than waiting for the reap; the
        // stale screen-gate entry is cleaned by reap.
        self.ann_stop_share_for(label);
        // Same for file state: offers are withdrawn and transfers aborted
        // now. `drop_role` deliberately does not do this (a transport
        // reconnect keeps the seat).
        self.file_settle_label(label);
    }

    /// Disconnect only the sessions of one `role` carrying `label`: a
    /// publisher whose transport reconnected (new socket, same seat) while its
    /// subscriber leg stayed up. The subscriber's routes re-bind to the new
    /// publisher by label through `refresh_pub_ids`, so nothing else changes.
    ///
    /// Deliberately does not revoke the screen gate or the annotation share:
    /// the seat is unchanged and the new leg rejoins under the same label.
    /// Only `drop_label`, `set_screen_allowed(false)` and the reap (ICE death)
    /// tear a share down.
    pub fn drop_role(&mut self, label: &str, role: Role) {
        for c in self
            .clients
            .iter_mut()
            .filter(|c| c.label == label && c.role == role)
        {
            tracing::info!(client = c.id, label = %c.label, ?role, "dropping role on request");
            c.rtc.disconnect();
        }
    }

    /// Host-mute enforcement at the media plane: when `muted`, every audio
    /// access unit from publisher `label` is dropped on the media thread
    /// instead of forwarded. The roster message asks the client to mute
    /// itself; this is what makes obedience optional.
    pub fn gate_audio(&mut self, label: &str, muted: bool) {
        if muted {
            self.audio_gated.insert(label.to_string());
        } else {
            self.audio_gated.remove(label);
        }
        tracing::info!(label = %label, %muted, "audio gate");
    }

    /// Camera gate at the media plane: when `disabled`, publisher `label`'s
    /// camera keyframe requests are dropped instead of forwarded. A camera the
    /// room reports off produces nothing to recover, so the retry loop must not
    /// keep PLI-ing it; the gate is released when the camera comes back and the
    /// pending demand is issued then. It never gates screen video.
    pub fn set_video_disabled(&mut self, label: &str, disabled: bool) {
        if disabled {
            self.video_disabled.insert(label.to_string());
        } else {
            self.video_disabled.remove(label);
        }
        tracing::info!(label = %label, %disabled, "video gate");
    }

    /// Authorize (or revoke) forwarding of publisher `label`'s screen video.
    /// Screen RTP is dropped on the media thread unless its publisher's label is
    /// in `screen_allowed`, so a publisher that is not the room's presenter
    /// cannot have screen frames leave the SFU even if it keeps sending them.
    /// Nobody is authorized by default; the room adds exactly the presenter.
    ///
    /// The same authorization starts the room's screen-annotation share (and
    /// revocation stops it) -- see `crate::annotation`; the annotation layer
    /// lives on the presenter's screen stage.
    pub fn set_screen_allowed(&mut self, label: &str, sharing: bool) {
        let newly_allowed = if sharing {
            self.screen_allowed.insert(label.to_string())
        } else {
            self.screen_allowed.remove(label);
            false
        };
        tracing::info!(label = %label, %sharing, "screen gate");
        if sharing {
            // Stage arbiter (b): authorizing a screen closes an open board
            // in the presenter's room (pages preserved) and tells the room.
            // The media plane enforces this because it cannot stop the
            // presenter's capture/encoder -- nor wait for its cooperation
            // -- while the screen RTP it already gates is what leaves.
            let mut rooms: Vec<String> = Vec::new();
            for c in &self.clients {
                if c.label == label && !rooms.contains(&c.room) {
                    rooms.push(c.room.clone());
                }
            }
            for room in rooms {
                let closed = match self.boards.get_mut(&room) {
                    Some(board) => board.on_screen_authorized(),
                    None => false,
                };
                if closed {
                    tracing::debug!(
                        room = %room,
                        label = %label,
                        "whiteboard closed by screen authorization (stage arbiter)"
                    );
                    if let Some(board) = self.boards.get(&room) {
                        let bytes = board.encode_state_broadcast();
                        self.wb_fanout(&room, DataChannelKind::Reliable, &bytes);
                    }
                }
            }
            // The annotation layer starts on the false -> true transition
            // only: a repeated authorization names the same share, and
            // restarting it would mint a new session and discard its objects.
            if newly_allowed {
                self.ann_start_share_for(label);
            }
        } else {
            // Revocation stops the share wherever `label` is presenter. Not
            // gated on the removal result: the gate entry may already be
            // gone (reap) while the share is not.
            self.ann_stop_share_for(label);
        }
    }

    /// Force the layer of every route of one subscriber (by label) and pin it:
    /// the controlled version of what `apply_policy` does on a rank tick, used
    /// by the browser gate to switch a real Chrome encoder mid-stream and by a
    /// future per-participant quality control. A pinned route is skipped by
    /// `apply_policy`, so the forced layer holds until the session ends.
    ///
    /// If the pinned rid stops producing, `retry_keyframes` may forward the
    /// other rid temporarily rather than starve the receiver, but it keeps this
    /// layer as the intent and returns to it once its rid is live again.
    ///
    /// Same semantics as a policy switch: mark `waiting_kf`, ask the publisher
    /// for a keyframe on the new rid, and count both.
    pub fn force_layer(&mut self, sub_label: &str, want: Layer) -> Result<usize, String> {
        self.refresh_pub_ids();
        let mut jobs: Vec<(u64, VideoKind, Option<Rid>)> = Vec::new();
        let mut changed = 0usize;
        for c in self.clients.iter_mut() {
            if c.role != Role::Sub || c.label != sub_label {
                continue;
            }
            for r in c.routes.iter_mut() {
                // Compare the stored intent, not the transient forwarding layer:
                // a pinned route may be forwarding the fallback rid while its pin
                // still names the other one, and re-pinning must follow the host.
                if r.pinned && r.pinned_layer == Some(want) {
                    continue;
                }
                let moved = r.layer != want;
                r.pinned = true;
                r.pinned_layer = Some(want);
                changed += 1;
                if moved {
                    r.layer = want;
                    r.waiting_kf = true;
                    r.kf_requested_at = None;
                    r.switches += 1;
                    self.switches_total += 1;
                    jobs.push((r.pub_id, VideoKind::Camera, Some(want.rid())));
                }
            }
        }
        if changed == 0 {
            return Err(format!(
                "no route changed for sub {sub_label:?}: no routes, or already pinned to {:?}",
                want.name()
            ));
        }
        for (pub_id, kind, rid) in jobs {
            self.pli(pub_id, kind, rid);
        }
        Ok(changed)
    }

    /// Ask one publisher for a fresh keyframe on one of its own streams (a PLI).
    /// `kind` selects the publisher's camera or screen m-line — the receiver's
    /// m-line for that stream is a different mid, so the request has to name the
    /// publisher's own; `rid` names the camera layer it is forwarding and is
    /// `None` for the screen (a single stream has no rid). The request is queued
    /// inside the session; it only leaves on the next poll.
    ///
    /// Returns whether a request actually reached the publisher, so a caller that
    /// counts relays never claims one the gate dropped.
    fn pli(&mut self, pub_id: u64, kind: VideoKind, rid: Option<Rid>) -> bool {
        let Some(pi) = self.clients.iter().position(|c| c.id == pub_id) else {
            return false;
        };
        // A camera the room reports off cannot answer, so the request is
        // dropped here, before any counter moves and before it reaches the
        // writer: this is the one gate every camera PLI path passes through
        // (receiver relay, layer switch, retry).
        if matches!(kind, VideoKind::Camera)
            && self.video_disabled.contains(&self.clients[pi].label)
        {
            return false;
        }
        let mid = match kind {
            VideoKind::Camera => self.clients[pi].pub_camera,
            VideoKind::Screen => self.clients[pi].pub_screen,
        };
        let Some(mid) = mid else {
            return false;
        };
        let Some(mut w) = self.clients[pi].rtc.writer(mid) else {
            return false;
        };
        if w.request_keyframe(rid, KeyframeRequestKind::Pli).is_ok() {
            self.keyframe_requests += 1;
            self.clients[pi].pli_sent += 1;
            self.clients[pi].dirty = true;
            true
        } else {
            false
        }
    }

    /// Re-issue keyframe requests for routes still waiting after a layer
    /// switch. A PLI can be lost, or reach the encoder before that rid is ready
    /// to produce one; because `waiting_kf` gates forwarding, an unanswered
    /// request is a permanent stall with the receiver still receiving nothing.
    /// Retried at most every 300 ms per stream, except the screen, which holds
    /// for `SCREEN_KF_HOLD` because one of its keyframes takes far longer to
    /// reach the wire. A route waiting on its screen's first keyframe is retried
    /// on the publisher's screen stream from its own cadence so a camera retry
    /// cannot suppress it — but only while that publisher may actually forward
    /// screen. A gated publisher's screen never leaves the SFU, so nothing can
    /// clear `screen_waiting_kf` and an ungated retry would ask it for a
    /// keyframe every hold forever, one PLI per subscriber route. The flag stays
    /// set, so the first keyframe is still demanded the moment the gate opens.
    fn retry_keyframes(&mut self, now: Instant) {
        // Snapshot per-rid camera liveness before the mutable pass below (which
        // borrows `self.clients` mutably): the map lets the camera arm tell a rid
        // the publisher has gone quiet on from one it is still emitting.
        let mut rid_last: HashMap<(u64, Rid), Instant> = HashMap::new();
        let mut pub_last: HashMap<u64, Instant> = HashMap::new();
        for c in self.clients.iter().filter(|c| c.role == Role::Pub) {
            if c.pub_camera.is_none() {
                continue;
            }
            for (rid, t) in &c.pub_rid_last {
                rid_last.insert((c.id, *rid), *t);
                let e = pub_last.entry(c.id).or_insert(*t);
                if *t > *e {
                    *e = *t;
                }
            }
        }

        let mut jobs: Vec<(u64, VideoKind, Option<Rid>)> = Vec::new();
        for c in self.clients.iter_mut().filter(|c| c.role == Role::Sub) {
            for r in c.routes.iter_mut() {
                let pub_id = r.pub_id;
                let live = |layer: Layer| {
                    pub_id != 0
                        && rid_last
                            .get(&(pub_id, layer.rid()))
                            .is_some_and(|t| now.saturating_duration_since(*t) < RID_LIVE)
                };
                // A pinned route that fell back to the other rid returns to the
                // host's layer as soon as that rid is producing again. This runs
                // outside the `waiting_kf` gate below: a successful fallback
                // cleared that flag, so nothing else would bring the route back.
                if let Some(pinned) = r.pinned_layer
                    && r.layer != pinned
                    && live(pinned)
                {
                    r.layer = pinned;
                    r.waiting_kf = true;
                    r.kf_requested_at = None;
                    r.switches += 1;
                    self.switches_total += 1;
                }
                if r.waiting_kf {
                    let due = match r.kf_requested_at {
                        None => true,
                        Some(t) => now.saturating_duration_since(t) >= Duration::from_millis(300),
                    };
                    // Only spend the retry when there is a publisher session to
                    // ask: a route bound before its publisher's id is known sits
                    // at the `0` sentinel, and marking the clock then would eat
                    // the first (often only decisive) request until the next
                    // 300 ms tick.
                    if due && pub_id != 0 {
                        let pub_live = pub_last
                            .get(&pub_id)
                            .is_some_and(|t| now.saturating_duration_since(*t) < RID_LIVE);

                        // The layer this route is meant to serve: the host's pin
                        // if there is one, otherwise whatever the ranker put in
                        // `r.layer`. It is the layer to return to once its rid
                        // is producing again.
                        let want = r.pinned_layer.unwrap_or(r.layer);
                        // Forward from the wanted layer when it is live, else
                        // from the other one when that is live. A rid the
                        // publisher has stopped emitting can never answer a
                        // keyframe request, so re-asking it every 300 ms is a
                        // PLI storm, not recovery - switch to the rid that is
                        // actually producing instead of starving the receiver.
                        // With nothing live (`!pub_live`: cold start, or an idle
                        // camera) keep the want as-is and ask: that request is
                        // the only thing that starts the stream.
                        let target = if live(want) {
                            want
                        } else if pub_live && live(want.other()) {
                            want.other()
                        } else {
                            want
                        };
                        if target != r.layer {
                            r.layer = target;
                            r.switches += 1;
                            self.switches_total += 1;
                        }
                        // Never ask a rid the publisher is not producing (when
                        // the publisher is alive at all): the request cannot be
                        // answered and retrying it is the storm this guards.
                        //
                        // A camera the room reports off cannot answer either, so
                        // a gated publisher is not marked and not asked - the
                        // flag stays set and the first demand goes out the
                        // moment the gate opens, exactly as the screen arm below
                        // holds its own request through its gate.
                        if !self.video_disabled.contains(&r.pub_label)
                            && (!pub_live || live(target))
                        {
                            r.kf_requested_at = Some(now);
                            jobs.push((pub_id, VideoKind::Camera, Some(target.rid())));
                        }
                    }
                }
                if r.screen_waiting_kf
                    && r.screen_mid.is_some()
                    && self.screen_allowed.contains(&r.pub_label)
                {
                    let due = match r.screen_kf_requested_at {
                        None => true,
                        Some(t) => now.saturating_duration_since(t) >= SCREEN_KF_HOLD,
                    };
                    // Same rule as the camera arm: never mark the clock for a
                    // `pub_id` of 0, or the first screen PLI is swallowed and
                    // the late joiner waits a whole extra tick for a picture.
                    if due && r.pub_id != 0 {
                        r.screen_kf_requested_at = Some(now);
                        jobs.push((r.pub_id, VideoKind::Screen, None));
                    }
                }
            }
        }
        for (pub_id, kind, rid) in jobs {
            if pub_id != 0 {
                self.pli(pub_id, kind, rid);
            }
        }
    }

    fn refresh_pub_ids(&mut self) {
        if !self.dirty_map {
            return;
        }
        self.pub_ids.clear();
        for c in self.clients.iter().filter(|c| c.role == Role::Pub) {
            self.pub_ids.insert(c.label.clone(), c.id);
        }
        for c in self.clients.iter_mut().filter(|c| c.role == Role::Sub) {
            for r in c.routes.iter_mut() {
                if let Some(id) = self.pub_ids.get(&r.pub_label) {
                    r.pub_id = *id;
                }
            }
        }
        self.dirty_map = false;
    }

    pub fn handle_datagram(&mut self, data: &[u8], source: SocketAddr) {
        self.datagrams_in += 1;
        self.bytes_in += data.len() as u64;

        let idx = match self.by_addr.get(&source) {
            Some(id) => self.clients.iter().position(|c| c.id == *id),
            None => None,
        };

        let idx = match idx {
            Some(i) => Some(i),
            None => {
                let Ok(contents) = data.try_into() else {
                    self.unaccepted += 1;
                    return;
                };
                let input = Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.primary(),
                        contents,
                    },
                );
                let found = self.clients.iter().position(|c| c.rtc.accepts(&input));
                if let Some(i) = found {
                    self.by_addr.insert(source, self.clients[i].id);
                    self.clients[i].dirty = true;
                    if let Err(e) = self.clients[i].rtc.handle_input(input) {
                        tracing::debug!(client = self.clients[i].id, "input error: {e:?}");
                    }
                } else {
                    // Normal at startup: the first STUN check can beat the Rtc
                    // registration. ICE retransmits and recovers.
                    self.unaccepted += 1;
                }
                return;
            }
        };

        let Some(i) = idx else { return };
        let Ok(contents) = data.try_into() else {
            self.unaccepted += 1;
            return;
        };
        let input = Input::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source,
                destination: self.primary(),
                contents,
            },
        );
        if let Err(e) = self.clients[i].rtc.handle_input(input) {
            // A payload str0m cannot depacketize, or a DTLS record it cannot
            // decrypt, is one bad packet charged against the session's budget
            // rather than ending the call; the budget is what bounds a peer
            // that keeps sending them. Anything else (ICE, SCTP) is a genuine
            // session failure. An unparseable datagram never reaches here: the
            // `try_into` above drops it.
            if is_bad_datagram(&e) {
                self.parse_errors += 1;
                if note_parse_error(&mut self.clients[i], &self.cfg, Instant::now()) {
                    self.parse_error_disconnects += 1;
                }
                self.clients[i].dirty = true;
            } else {
                tracing::info!(
                    client = self.clients[i].id,
                    label = %self.clients[i].label,
                    role = ?self.clients[i].role,
                    "input error, disconnecting: {e:?}"
                );
                self.clients[i].rtc.disconnect();
            }
        } else {
            self.clients[i].dirty = true;
        }
    }

    /// Drive every session forward, then fan out whatever arrived. Returns the
    /// instant str0m next needs attention.
    pub fn poll_all(&mut self) -> Instant {
        // Single choke point for the Timeout tick every session is driven
        // with (sweep below): clamp against the last stamp this Sfu handed
        // str0m (see monotonic_next). Defensive only — poll_all takes no
        // caller stamp and passes a fresh Instant::now(), so the clamp is
        // a no-op under a monotonic Instant today; it exists so a future
        // snapshot-fed caller cannot regress str0m time. The media loop's
        // own Instant::now() at the call site only times the pass
        // (note_loop); it never reaches str0m.
        let now = monotonic_next(self.last_now, Instant::now());
        self.last_now = now;
        self.refresh_pub_ids();
        // Publishers marked dirty here leave the request on their next poll in
        // this same pass.
        self.retry_keyframes(now);

        let mut deadline = now + Duration::from_millis(5);
        let mut total = Sweep::default();
        // Each pass forwards what the previous one depacketised and then sweeps
        // again, so audio written to a subscriber is transmitted before this
        // call returns instead of waiting for the media loop's next tick. That
        // wait for the next pass is the receive-to-send residence the probe
        // measures (`audio_res_*`): a fan-out that lands at the end of a sweep
        // is otherwise a whole poll interval late. Bounded so a publisher
        // backlog cannot hold the loop; a pass with nothing to forward ends it.
        for _ in 0..SWEEP_PASSES {
            let (mut s, pass_deadline) = self.sweep(now);
            if pass_deadline < deadline {
                deadline = pass_deadline;
            }
            let drained = s.inbox.is_empty();
            self.forward_all(&mut s, now);
            total.absorb(s);
            if drained {
                break;
            }
        }
        total.commit(self);

        self.apply_policy(now);
        self.expire(now);
        self.reap();
        deadline
    }

    /// One pass over every due session: drive it forward, transmit whatever
    /// str0m hands over, and collect the publisher access units plus the
    /// earliest instant a session next needs the loop.
    fn sweep(&mut self, now: Instant) -> (Sweep, Instant) {
        let mut deadline = now + Duration::from_millis(5);
        let mut inbox: Vec<(u64, MediaData)> = Vec::new();
        // Keyframe requests received from subscribers, relayed to the right
        // publisher after the client loop (self.pli needs &mut self): the
        // publisher id, which of its streams, and the camera rid (or `None`).
        let mut kf_relay: Vec<(u64, VideoKind, Option<Rid>)> = Vec::new();
        // Data-channel payloads are handled after this loop (fan-out needs
        // `&mut self`, which the per-client borrow above cannot give), the
        // same split `inbox` and `kf_relay` already make.
        let mut dc_inbox: Vec<(u64, String, String, DataChannelKind, Vec<u8>)> = Vec::new();
        // Publisher reliable-channel opens this pass: due a late-joiner
        // whiteboard snapshot in forward_all (needs &mut self, like dc_inbox).
        let mut wb_join: Vec<(u64, String, String)> = Vec::new();
        let sock = self.socket.clone();
        let cap_bps = self.cfg.cap_bps;
        let cfg = &self.cfg;
        let (mut dg_out, mut b_out, mut drops, mut capped) = (0u64, 0u64, 0u64, 0u64);
        let mut parse_errs = 0u64;
        let mut parse_disconnects = 0u64;
        let mut bwe_events = 0u64;
        let mut send_ns = 0u64;
        let mut rounds_total = 0u64;
        let mut transmits = 0u64;
        let mut audio_res: Vec<u64> = Vec::new();

        for c in self.clients.iter_mut() {
            if !c.rtc.is_alive() {
                continue;
            }
            let due = c.dirty || now >= c.next_poll;
            if !due {
                if c.next_poll < deadline {
                    deadline = c.next_poll;
                }
                continue;
            }
            c.dirty = false;
            // Audio written to this session since its last turn is transmitted
            // in this turn, so the receive-to-send residence lands here.
            if let Some(net) = c.audio_pending_net.take() {
                audio_res.push(Instant::now().saturating_duration_since(net).as_nanos() as u64);
            }
            // str0m payloads at most one queued access unit per media per
            // `Input::Timeout`. When more than one frame is pending it reports a
            // timeout that has already passed — the documented signal to advance
            // the clock again. Without this loop a 50 pps audio m-line fed from a
            // 30 fps forward loop backs up to str0m's 100-AU cap and starts
            // failing writes.
            let mut rounds = 0u32;
            loop {
                if c.rtc.handle_input(Input::Timeout(now)).is_err() {
                    c.rtc.disconnect();
                    break;
                }
                rounds += 1;
                let mut next = None;
                loop {
                    match c.rtc.poll_output() {
                        Ok(Output::Timeout(t)) => {
                            next = Some(t);
                            break;
                        }
                        Ok(Output::Transmit(t)) => {
                            // Only RTP is subject to the artificial cap: dropping
                            // STUN/DTLS/RTCP would break the session instead of
                            // congesting it. RTP's payload type is 0..=127, RTCP's
                            // is 192..=223, so the second byte tells them apart.
                            let is_rtp = t.contents.len() >= 12
                                && (t.contents[0] >> 6) == 2
                                && t.contents[1] < 128;
                            // Classify the RTCP this session emits. For a
                            // publisher this is the feedback its send-side
                            // congestion control is built from; counting it by
                            // type is how we tell "the SFU never sent TWCC" from
                            // "it sent TWCC". The RTCP header stays in the clear
                            // under SRTCP, so the type is readable even though the
                            // report body is not.
                            let is_rtcp = t.contents.len() >= 8
                                && (t.contents[0] >> 6) == 2
                                && (192..=223).contains(&t.contents[1]);
                            if is_rtcp {
                                match t.contents[1] {
                                    201 => c.rtcp_rr += 1,
                                    205 => match t.contents[0] & 0x1f {
                                        // RTPFB is shared: FMT 15 is transport-cc,
                                        // FMT 1 is generic NACK. Count only TWCC, or
                                        // this tally cannot tell the feedback a
                                        // sender's estimate rides on from a NACK.
                                        15 => c.rtcp_twcc += 1,
                                        _ => c.rtcp_other += 1,
                                    },
                                    206 => match t.contents[0] & 0x1f {
                                        1 => c.rtcp_psfb_pli += 1,
                                        4 => c.rtcp_psfb_fir += 1,
                                        15 => c.rtcp_psfb_remb += 1,
                                        _ => c.rtcp_other += 1,
                                    },
                                    _ => c.rtcp_other += 1,
                                }
                            }
                            let allow = if cap_bps == 0 || !is_rtp || c.role != Role::Sub {
                                true
                            } else {
                                c.bucket.take(t.contents.len(), cap_bps, now)
                            };
                            if !allow {
                                c.cap_drops += 1;
                                capped += 1;
                                continue;
                            }
                            let t_send = Instant::now();
                            let sent = sock.send_to(&t.contents, t.destination);
                            send_ns += t_send.elapsed().as_nanos() as u64;
                            match sent {
                                Ok(n) => {
                                    dg_out += 1;
                                    b_out += n as u64;
                                    transmits += 1;
                                }
                                Err(_) => drops += 1,
                            }
                        }
                        Ok(Output::Event(e)) => match e {
                            Event::MediaAdded(m) => {
                                // Only a publisher learns anything here now: a
                                // subscriber's routes were bound from its offer
                                // at accept time, so this event's order is no
                                // longer consulted for routing.
                                if c.role == Role::Pub {
                                    if m.kind.is_video() {
                                        let kind = c
                                            .pub_kinds
                                            .get(&m.mid)
                                            .copied()
                                            .unwrap_or(VideoKind::Camera);
                                        if kind == VideoKind::Camera {
                                            c.pub_camera = Some(m.mid);
                                        } else {
                                            c.pub_screen = Some(m.mid);
                                        }
                                    } else {
                                        c.pub_audio = Some(m.mid);
                                    }
                                    tracing::info!(
                                        client = c.id,
                                        label = %c.label,
                                        mid = %m.mid,
                                        video = m.kind.is_video(),
                                        "publisher media added"
                                    );
                                }
                            }
                            Event::MediaData(d) => {
                                if c.role == Role::Pub {
                                    if !d.contiguous {
                                        c.pub_gaps_in += 1;
                                    }
                                    if c.pub_camera == Some(d.mid) {
                                        c.pub_video_frames += 1;
                                        if let Some(rid) = d.rid {
                                            c.pub_rid_last.insert(rid, now);
                                        }
                                    } else if c.pub_screen == Some(d.mid) {
                                        c.pub_video_frames += 1;
                                        c.pub_screen_frames += 1;
                                    } else if c.pub_audio == Some(d.mid) {
                                        c.pub_audio_frames += 1;
                                    } else {
                                        c.pub_unmatched_frames += 1;
                                    }
                                    c.pub_frames_in += 1;
                                    c.pub_bytes_in += d.data.len() as u64;
                                    inbox.push((c.id, d));
                                } else if let Some(r) = c.route_by_mid(d.mid) {
                                    // What the receiver actually got: camera or
                                    // screen, on the mid this route bound it to.
                                    if d.mid == r.camera_mid || r.screen_mid == Some(d.mid) {
                                        if !d.contiguous {
                                            r.recv_gaps += 1;
                                        }
                                        r.recv_frames += 1;
                                        r.recv_bytes += d.data.len() as u64;
                                    }
                                }
                            }
                            Event::Connected => {
                                c.connected = true;
                                c.disconnected_at = None;
                            }
                            Event::EgressBitrateEstimate(kind) => {
                                let bps = match kind {
                                    BweKind::Twcc(b) => b.as_u64(),
                                    BweKind::Remb(_, b) => b.as_u64(),
                                };
                                c.bwe_bps = bps;
                                c.bwe_events += 1;
                                bwe_events += 1;
                            }
                            Event::KeyframeRequest(req) => {
                                // A receiver that lost its decoder reference
                                // (packet loss, or a layer switch whose
                                // keyframe it could not use) asks for a
                                // keyframe. Answer from the publisher that can
                                // produce one, on the publisher's own stream for
                                // this kind: the camera rid, or the screen.
                                // Throttled per route: a burst of PLIs from one
                                // frozen decoder must not become a burst at the
                                // encoder.
                                if c.role == Role::Sub
                                    && let Some(r) = c.route_by_mid(req.mid)
                                {
                                    let is_camera = req.mid == r.camera_mid;
                                    let is_screen = r.screen_mid == Some(req.mid);
                                    if is_camera || is_screen {
                                        // Camera and screen throttle on separate
                                        // clocks: a camera PLI must not swallow
                                        // the screen's, or a receiver that lost
                                        // both references in one loss burst gets
                                        // only one relayed.
                                        let last = if is_camera {
                                            &mut r.last_pli_at
                                        } else {
                                            &mut r.screen_last_pli_at
                                        };
                                        // A camera keyframe is a few KB, so a
                                        // 250 ms hold is a burst guard; a screen
                                        // keyframe takes over a second to reach
                                        // the wire, so re-relaying inside that
                                        // window stacks IDRs on the pacer
                                        // (`SCREEN_KF_HOLD`).
                                        let hold = if is_camera {
                                            Duration::from_millis(250)
                                        } else {
                                            SCREEN_KF_HOLD
                                        };
                                        let recent = matches!(
                                            *last,
                                            Some(t) if now.saturating_duration_since(t)
                                                < hold
                                        );
                                        if !recent {
                                            let (kind, rid) = if is_camera {
                                                (VideoKind::Camera, Some(r.layer.rid()))
                                            } else {
                                                (VideoKind::Screen, None)
                                            };
                                            // Only spend the throttle (and queue
                                            // the relay) for a bound route: an
                                            // unbound route is the `0` sentinel,
                                            // and `forward_all` drops its relay,
                                            // so marking the clock here would
                                            // swallow a real PLI for the hold
                                            // without ever asking anyone.
                                            if r.pub_id != 0 {
                                                *last = Some(now);
                                                kf_relay.push((r.pub_id, kind, rid));
                                            }
                                        }
                                    }
                                }
                            }
                            Event::IceConnectionStateChange(s) => {
                                tracing::info!(
                                    client = c.id,
                                    label = %c.label,
                                    role = ?c.role,
                                    state = ?s,
                                    "ice state"
                                );
                                if s == IceConnectionState::Connected {
                                    c.disconnected_at = None;
                                } else if s == IceConnectionState::Disconnected
                                    && c.disconnected_at.is_none()
                                {
                                    c.disconnected_at = Some(Instant::now());
                                }
                            }
                            Event::ChannelOpen(id, dc_label) => {
                                match DataChannelKind::from_label(&dc_label) {
                                    // Only a publisher's channels are
                                    // registered: the SFU writes SCTP data to
                                    // publisher legs only, and the fan-out
                                    // targets exactly those (`pub_leg`). A
                                    // subscriber's channel is never stored,
                                    // so nothing can route to or from it.
                                    Some(dc_kind) if c.role == Role::Pub => {
                                        c.channels.set(dc_kind, id);
                                        if dc_kind == DataChannelKind::Reliable {
                                            wb_join.push((c.id, c.label.clone(), c.room.clone()));
                                        }
                                        tracing::info!(
                                            client = c.id,
                                            participant = %c.label,
                                            dc_label = %dc_label,
                                            kind = ?dc_kind,
                                            "datachannel open label={dc_label} client={}",
                                            c.id
                                        );
                                    }
                                    Some(dc_kind) => {
                                        // Logged once per (client, kind): a
                                        // peer may reopen the same label at
                                        // will, and the bitmask keeps that
                                        // bounded.
                                        let bit = dc_kind_bit(dc_kind);
                                        if (c.sub_dc_ignored_logged & bit) == 0 {
                                            c.sub_dc_ignored_logged |= bit;
                                            tracing::debug!(
                                                client = c.id,
                                                participant = %c.label,
                                                dc_label = %dc_label,
                                                kind = ?dc_kind,
                                                "datachannel open on a subscriber leg, ignoring"
                                            );
                                        }
                                    }
                                    None => {
                                        // Once per session: the label is
                                        // peer-chosen, so a repeat line per
                                        // open would be unbounded.
                                        if !c.dc_unknown_label_logged {
                                            c.dc_unknown_label_logged = true;
                                            tracing::debug!(
                                                client = c.id,
                                                participant = %c.label,
                                                dc_label = %dc_label,
                                                "datachannel open with unknown label, ignoring (logged once per session)"
                                            );
                                        }
                                    }
                                }
                            }
                            Event::ChannelClose(id) => {
                                // Only a channel this SFU registered is
                                // worth a line: an unregistered id (a
                                // subscriber's ignored channel, or one
                                // already closed) is forgotten silently, so
                                // a peer cycling ids cannot grow the log.
                                if let Some(dc_kind) = c.channels.kind_for(id) {
                                    c.channels.clear(id);
                                    tracing::debug!(
                                        client = c.id,
                                        participant = %c.label,
                                        kind = ?dc_kind,
                                        "datachannel close"
                                    );
                                }
                            }
                            Event::ChannelData(cd) => match c.channels.kind_for(cd.id) {
                                Some(dc_kind) => dc_inbox.push((
                                    c.id,
                                    c.label.clone(),
                                    c.room.clone(),
                                    dc_kind,
                                    cd.data,
                                )),
                                None => {
                                    // Bounded like the ignored-open line:
                                    // one per session, however much a peer
                                    // floods a channel this SFU never
                                    // registered.
                                    if !c.dc_unregistered_data_logged {
                                        c.dc_unregistered_data_logged = true;
                                        tracing::debug!(
                                            client = c.id,
                                            participant = %c.label,
                                            bytes = cd.data.len(),
                                            "datachannel data on an unregistered channel, dropping (logged once per session)"
                                        );
                                    }
                                }
                            },
                            _ => {}
                        },
                        Err(e) => {
                            // A malformed payload is one bad access unit, not a
                            // dead participant. str0m reports it after popping
                            // the sample, so the session is still usable and the
                            // frame is simply lost — the same outcome a receiver
                            // would get from a corrupt packet, without costing
                            // the room a publish. Everything else (ICE, DTLS,
                            // SRTP) is session-fatal and disconnects.
                            if matches!(e, str0m::error::RtcError::Packet(..)) {
                                parse_errs += 1;
                                if note_parse_error(c, cfg, now) {
                                    parse_disconnects += 1;
                                    break;
                                }
                                c.dirty = true;
                                break;
                            }
                            tracing::info!(
                                client = c.id,
                                label = %c.label,
                                role = ?c.role,
                                "poll_output error, disconnecting: {e:?}"
                            );
                            c.rtc.disconnect();
                            break;
                        }
                    }
                }
                // A deadline in the past means str0m still has queued work (a
                // payload backlog). Any real deadline ends this client's turn.
                let Some(t) = next else { break };
                if t <= now && rounds < 64 {
                    continue;
                }
                c.next_poll = t;
                if t < deadline {
                    deadline = t;
                }
                break;
            }
            rounds_total += rounds as u64;
        }

        (
            Sweep {
                inbox,
                kf_relay,
                dc_inbox,
                wb_join,
                dg_out,
                b_out,
                drops,
                capped,
                parse_errs,
                parse_disconnects,
                bwe_events,
                send_ns,
                rounds_total,
                transmits,
                audio_res,
            },
            deadline,
        )
    }

    /// Forward every access unit a sweep collected: audio first, then the
    /// keyframe requests it surfaced, then the data-channel payloads.
    /// Audio first so a pass that carries both does not let a burst of
    /// video push audio behind it in the subscriber's send queue. `inbox`
    /// holds one entry per access unit, so the sort is cheap, and it is
    /// stable so each publisher's own order is kept.
    fn forward_all(&mut self, s: &mut Sweep, now: Instant) {
        let pub_audio: HashMap<u64, Mid> = self
            .clients
            .iter()
            .filter(|c| c.role == Role::Pub)
            .filter_map(|c| c.pub_audio.map(|m| (c.id, m)))
            .collect();
        s.inbox
            .sort_by_key(|(from, d)| is_video(*from, d.mid, &pub_audio));
        for (from, data) in s.inbox.drain(..) {
            self.forward(from, &data);
        }
        // Subscriber keyframe requests, answered upstream on the publisher's own
        // camera or screen stream (never on a receiver mid, and never on a rid
        // nobody asked for).
        for (pub_id, kind, rid) in s.kf_relay.drain(..) {
            if pub_id != 0 && self.pli(pub_id, kind, rid) {
                self.keyframe_relayed += 1;
            }
        }
        // Data-channel payloads the sweep collected, handled on the poll
        // stamp's clock (milliseconds since this SFU started) so the
        // per-sender limiters see the same monotonic time the media path
        // does.
        let now_ms = now.saturating_duration_since(self.started).as_millis() as u64;
        if !s.dc_inbox.is_empty() {
            for (sender_client, label, room, kind, data) in s.dc_inbox.drain(..) {
                self.handle_data_channel(sender_client, &label, &room, kind, &data, now_ms);
            }
        }
        // Late joiners: a publisher leg that just opened its reliable
        // channel is due the room board and annotation snapshots, if the
        // room has them. The snapshot is charged to its own 1-per-2 s bucket,
        // apart from explicit resyncs, so a join/leave loop cannot amplify
        // snapshot work (and a join never spends the client's resync token).
        // One join charge covers both planes: the bucket bounds the work a
        // join can trigger, not a message count.
        //
        // The annotation STATE frame is unicast before, and independent of,
        // that bucket: a presenter whose re-published leg opens or-rel after
        // the start broadcast (the screen renegotiation recreates it) missed
        // the fan-out, and the join's snapshot charge may already be spent by
        // an earlier join -- so a bucket-gated recovery would silently drop
        // her layer. The state frame is tiny and idempotent; the snapshot
        // STREAM stays bucket-gated below.
        for (_client, label, room) in s.wb_join.drain(..) {
            self.ann_send_state(&room, &label);
            let allowed = self
                .wb_limiters
                .entry(label.clone())
                .or_default()
                .allow_snapshot(now);
            if allowed {
                self.wb_send_snapshot(&room, &label);
                self.ann_send_snapshot(&room, &label);
                // The offer list is tiny and replayed under the same one
                // charge: a join's bucket bounds the work it can trigger, not
                // a message count (see `file_send_offers`).
                self.file_send_offers(&room, &label);
            } else {
                tracing::debug!(
                    participant = %label,
                    room = %room,
                    "late-joiner snapshot rate limited, dropping"
                );
            }
        }
    }

    /// Handle one inbound data-channel payload from `label` in `room`.
    ///
    /// Oversize payloads are dropped before decode (counted on
    /// `reaction_dropped_oversize`, the one oversize counter, whatever the
    /// kind: the bound is per kind, the drop is the same). Decode failures
    /// are debug-logged and dropped — a malformed payload costs the
    /// payload, never the session, the same rule the media path follows
    /// for a malformed access unit.
    ///
    /// A reaction send is rate-limited per sender label, stamped with the
    /// next global sequence and the canonical sender id, encoded once and
    /// fanned out to each distinct participant label in the sender's room
    /// — the sender included, via the same rule, so every overlay (the
    /// sender's own included) is driven by the one broadcast. Per target
    /// only a publisher leg is written ([`pub_leg`]); a target whose
    /// channel is past its kind's buffered-amount high-water mark is
    /// skipped, counted per tier, and (on the reliable channel) marked
    /// `needs_resync`, warned only on that transition. A broadcast a
    /// client sends itself is dropped: the SFU is the only broadcaster,
    /// and relaying a spoofed one would let any participant forge another's
    /// reactions. A resync request is a logged stub until the resync
    /// state exists (Turn 2+).
    fn handle_data_channel(
        &mut self,
        sender_client: u64,
        label: &str,
        room: &str,
        kind: DataChannelKind,
        data: &[u8],
        now_ms: u64,
    ) {
        if data.len() > kind.max_inbound_payload() {
            self.reaction_dropped_oversize += 1;
            tracing::debug!(
                client = sender_client,
                participant = %label,
                channel_kind = ?kind,
                bytes = data.len(),
                max = kind.max_inbound_payload(),
                "datachannel payload oversize, dropping"
            );
            return;
        }
        // Canvas opcodes are unknown to the datachannel decoder by
        // design; fall through to the canvas decoder on UnknownOpcode.
        // The one shared opcode (0x01) needs the length check too: its
        // three-byte canvas form arrives here as BadLength{expected: 2}.
        match openroom_proto::datachannel::decode(kind, data) {
            Ok(msg) => match msg {
                DataChannelMsg::ReactionSend { kind: reaction } => {
                    let allowed = self
                        .reaction_limiters
                        .entry(label.to_string())
                        .or_default()
                        .allow(now_ms);
                    if !allowed {
                        self.reaction_dropped_ratelimit += 1;
                        tracing::debug!(
                            client = sender_client,
                            participant = %label,
                            "reaction rate limited, dropping"
                        );
                        return;
                    }
                    self.reaction_seq = self.reaction_seq.wrapping_add(1);
                    let seq = self.reaction_seq;
                    let sender_id = sender_id_for_participant(label);
                    let bytes = encode_reaction_broadcast(reaction, sender_id, seq);
                    // Distinct participant labels in the sender's room, in
                    // client order, the sender's own label among them.
                    let mut labels: Vec<String> = Vec::new();
                    for c in &self.clients {
                        if c.room == room && !labels.contains(&c.label) {
                            labels.push(c.label.clone());
                        }
                    }
                    // One target per label: the first publisher leg with an
                    // open reliable channel. A participant with no such leg
                    // receives nothing (and is not a backpressure drop: there
                    // was nowhere to write).
                    let mut plan: Vec<usize> = Vec::new();
                    for target in &labels {
                        let legs = self
                            .clients
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| &c.label == target)
                            .map(|(i, c)| (i, c.role, c.channels.rel.is_some()));
                        if let Some(idx) = pub_leg(legs) {
                            plan.push(idx);
                        }
                    }
                    // Every write the SFU makes rides the reliable channel: a
                    // reaction is state whose loss or reordering changes its
                    // meaning. The kind is named once so the high-water tier and
                    // the counters below cannot drift from the channel written.
                    let write_kind = DataChannelKind::Reliable;
                    for idx in plan {
                        match try_write_channel(&mut self.clients[idx], write_kind, &bytes) {
                            WriteOutcome::Written => {
                                let target = &mut self.clients[idx];
                                // needs_resync is sticky: only a served
                                // ResyncRequest clears it, never a successful
                                // write (the payload that raised it may still be
                                // missing). Due next pass, so the queued SCTP
                                // data is transmitted promptly.
                                target.dirty = true;
                            }
                            WriteOutcome::DroppedBackpressure => {
                                self.note_dc_backpressure(write_kind);
                                let target = &mut self.clients[idx];
                                // Only the reliable channel has resync state: a
                                // dropped realtime message is superseded by the
                                // next one, and a file chunk is re-sent by its own
                                // protocol. The warning fires on the false -> true
                                // transition only, not once per drop.
                                if write_kind == DataChannelKind::Reliable {
                                    let was_resyncing = target.needs_resync;
                                    target.needs_resync = true;
                                    if !was_resyncing {
                                        tracing::warn!(
                                            client = target.id,
                                            participant = %target.label,
                                            channel_kind = ?write_kind,
                                            high_water = sfu_high_water(write_kind),
                                            "datachannel backpressure: dropping payload, marking needs_resync"
                                        );
                                    }
                                }
                            }
                            WriteOutcome::NoChannel => {}
                        }
                    }
                }
                DataChannelMsg::ReactionBroadcast { .. } => {
                    tracing::debug!(
                        client = sender_client,
                        participant = %label,
                        channel_kind = ?kind,
                        "inbound reaction broadcast from a client ignored (the SFU is the only broadcaster)"
                    );
                }
                DataChannelMsg::ResyncRequest => {
                    tracing::debug!(
                        client = sender_client,
                        participant = %label,
                        channel_kind = ?kind,
                        "datachannel resync request (stub: no resync state to send yet)"
                    );
                }
            },
            Err(DecodeError::UnknownOpcode(opcode)) => {
                // Breakout opcodes (0x50..=0x5F) are server-originated on the
                // reliable channel. A client-sent one is dropped and never
                // relayed; the server is the only broadcaster.
                if (0x50..=0x5F).contains(&opcode) {
                    match openroom_proto::breakout::decode(kind, data) {
                        Ok(_) => tracing::debug!(
                            client = sender_client,
                            participant = %label,
                            channel_kind = ?kind,
                            "inbound breakout frame from client ignored (the server is the only broadcaster)"
                        ),
                        Err(e) => tracing::debug!(
                            client = sender_client,
                            participant = %label,
                            channel_kind = ?kind,
                            error = ?e,
                            "breakout frame decode failed, dropping"
                        ),
                    }
                } else if (0x40..=0x4F).contains(&opcode) {
                    self.handle_files_msg(sender_client, label, room, kind, data, now_ms);
                } else {
                    self.handle_canvas_msg(sender_client, label, room, kind, data, now_ms);
                }
            }
            Err(DecodeError::BadLength { expected: 2 })
                if data.len() == 3 && data[1] == openroom_proto::canvas::OP_RESYNC_REQUEST =>
            {
                self.handle_canvas_msg(sender_client, label, room, kind, data, now_ms);
            }
            Err(e) => {
                tracing::debug!(
                    client = sender_client,
                    participant = %label,
                    channel_kind = ?kind,
                    bytes = data.len(),
                    error = ?e,
                    "datachannel decode failed, dropping"
                );
            }
        }
    }

    /// Handle one decoded canvas payload (whiteboard / annotation) from
    /// `label` in `room`. Reached from `handle_data_channel` when the
    /// datachannel decoder refuses the opcode as unknown (or the canvas
    /// three-byte resync form as a bad length): channel pairing has
    /// already been enforced by `openroom_proto::canvas::decode`.
    ///
    /// Authorship is always stamped here from the authenticated label
    /// (`sender_id_for_participant`): a payload carries no author the SFU
    /// trusts, and a broadcast variant arriving from a client is a spoof
    /// attempt -- dropped and counted, never relayed, never a disconnect.
    /// All fan-out rides `try_write_channel` via `wb_fanout` / `wb_write_one`:
    /// laser and stroke deltas on `or-rt`, everything sticky on `or-rel`.
    fn handle_canvas_msg(
        &mut self,
        sender_client: u64,
        label: &str,
        room: &str,
        kind: DataChannelKind,
        data: &[u8],
        now_ms: u64,
    ) {
        let now = self
            .started
            .checked_add(Duration::from_millis(now_ms))
            .unwrap_or(self.started);
        let msg = match openroom_proto::canvas::decode(kind, data) {
            Ok(m) => m,
            Err(e) => {
                self.wb_rejected_invalid += 1;
                tracing::debug!(
                    client = sender_client,
                    participant = %label,
                    channel_kind = ?kind,
                    bytes = data.len(),
                    error = ?e,
                    "canvas decode failed, dropping"
                );
                return;
            }
        };
        let actor_id = sender_id_for_participant(label);
        match msg {
            CanvasMsg::LaserMove { scope, x, y } => {
                if !self.wb_allow_rt(label, now, sender_client) {
                    return;
                }
                match scope {
                    CanvasScope::ScreenAnnotation { .. } => {
                        let checked = self
                            .annotations
                            .entry(room.to_string())
                            .or_default()
                            .check_laser(actor_id, label, scope);
                        if let Err(r) = checked {
                            self.ann_note_reject(r, sender_client, label, room, "laser");
                            return;
                        }
                    }
                    CanvasScope::Whiteboard { .. } => {
                        if !self.wb_may_draw(room, label) {
                            self.wb_rejected_permission += 1;
                            tracing::debug!(
                                client = sender_client,
                                participant = %label,
                                "whiteboard laser refused: board closed or draw not allowed"
                            );
                            return;
                        }
                    }
                }
                let seq = self
                    .wb_limiters
                    .entry(label.to_string())
                    .or_default()
                    .next_laser_seq();
                let bytes = encode_laser_broadcast(scope, actor_id, seq, x, y);
                self.wb_fanout(room, kind, &bytes);
                self.note_laser_relayed(label, now_ms);
            }
            CanvasMsg::StrokeDelta {
                scope,
                local_seq,
                tool,
                style,
                is_start,
                points,
            } => {
                if !self.wb_allow_rt(label, now, sender_client) {
                    return;
                }
                match scope {
                    CanvasScope::ScreenAnnotation { .. } => {
                        let checked = self
                            .annotations
                            .entry(room.to_string())
                            .or_default()
                            .check_stroke(actor_id, label, scope);
                        if let Err(r) = checked {
                            self.ann_note_reject(r, sender_client, label, room, "stroke_delta");
                            return;
                        }
                    }
                    CanvasScope::Whiteboard { .. } => {
                        if !self.wb_may_draw(room, label) {
                            self.wb_rejected_permission += 1;
                            tracing::debug!(
                                client = sender_client,
                                participant = %label,
                                "whiteboard stroke delta refused: board closed or draw not allowed"
                            );
                            return;
                        }
                    }
                }
                let bytes = encode_stroke_delta_broadcast(
                    scope, actor_id, local_seq, tool, style, is_start, &points,
                );
                self.wb_fanout(room, kind, &bytes);
            }
            CanvasMsg::ResyncRequest { domain } => {
                let allowed = self
                    .wb_limiters
                    .entry(label.to_string())
                    .or_default()
                    .allow_resync(domain, now);
                if !allowed {
                    self.wb_rel_dropped_ratelimit += 1;
                    tracing::debug!(
                        client = sender_client,
                        participant = %label,
                        domain,
                        "canvas resync rate limited, dropping"
                    );
                    return;
                }
                tracing::debug!(
                    client = sender_client,
                    participant = %label,
                    domain,
                    "canvas resync request, sending snapshot"
                );
                // Served: the sticky flag is cleared before the send, so a
                // chunk dropped by backpressure raises it again.
                for c in self.clients.iter_mut().filter(|c| c.label == label) {
                    c.needs_resync = false;
                }
                // Domain 2 is the screen-annotation layer, domain 3 the file
                // offers; the whiteboard (domain 1) is the only other domain
                // decode accepts.
                if domain == RESYNC_DOMAIN_SCREEN_ANNOTATION {
                    self.ann_send_snapshot(room, label);
                } else if domain == RESYNC_DOMAIN_FILES {
                    self.file_send_offers(room, label);
                } else {
                    self.wb_send_snapshot(room, label);
                }
            }
            CanvasMsg::BoardControl { action } => {
                if !self.wb_allow_rel(label, now, sender_client) {
                    return;
                }
                self.wb_handle_board_control(sender_client, label, room, actor_id, action);
            }
            CanvasMsg::ObjectCommit {
                scope,
                local_seq,
                data: object,
            } => {
                if !self.wb_allow_rel(label, now, sender_client) {
                    return;
                }
                match scope {
                    CanvasScope::ScreenAnnotation { .. } => {
                        let outcome = self
                            .annotations
                            .entry(room.to_string())
                            .or_default()
                            .commit(actor_id, label, scope, local_seq, object);
                        match outcome {
                            Ok(bytes) => {
                                self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                            }
                            Err(r) => {
                                self.ann_note_reject(r, sender_client, label, room, "object_commit")
                            }
                        }
                    }
                    CanvasScope::Whiteboard { .. } => {
                        let outcome = {
                            let board = self.boards.entry(room.to_string()).or_default();
                            board.commit(actor_id, scope, local_seq, object.clone())
                        };
                        match outcome {
                            Ok((z_order, revision)) => {
                                self.wb_commits += 1;
                                let bytes = encode_object_commit_broadcast(
                                    scope, actor_id, local_seq, z_order, revision, &object,
                                );
                                self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                            }
                            Err(r) => {
                                self.wb_note_reject(r, sender_client, label, room, "object_commit")
                            }
                        }
                    }
                }
            }
            CanvasMsg::ObjectErase {
                scope,
                target_author,
                target_seq,
            } => {
                if !self.wb_allow_rel(label, now, sender_client) {
                    return;
                }
                match scope {
                    CanvasScope::ScreenAnnotation { .. } => {
                        let outcome = self.annotations.entry(room.to_string()).or_default().erase(
                            actor_id,
                            label,
                            scope,
                            ObjectId {
                                author: target_author,
                                local_seq: target_seq,
                            },
                        );
                        match outcome {
                            Ok(bytes) => {
                                self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                            }
                            Err(r) => {
                                self.ann_note_reject(r, sender_client, label, room, "object_erase")
                            }
                        }
                    }
                    CanvasScope::Whiteboard { .. } => {
                        let outcome = {
                            let board = self.boards.entry(room.to_string()).or_default();
                            board.erase(
                                actor_id,
                                scope,
                                ObjectId {
                                    author: target_author,
                                    local_seq: target_seq,
                                },
                            )
                        };
                        match outcome {
                            Ok(revision) => {
                                self.wb_erases += 1;
                                let bytes = encode_object_erase_broadcast(
                                    scope,
                                    target_author,
                                    target_seq,
                                    revision,
                                );
                                self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                            }
                            Err(r) => {
                                self.wb_note_reject(r, sender_client, label, room, "object_erase")
                            }
                        }
                    }
                }
            }
            CanvasMsg::BoardClear { scope, clear_mode } => {
                if !self.wb_allow_rel(label, now, sender_client) {
                    return;
                }
                match scope {
                    CanvasScope::ScreenAnnotation { .. } => {
                        let outcome = self
                            .annotations
                            .entry(room.to_string())
                            .or_default()
                            .clear(actor_id, label, scope, clear_mode);
                        match outcome {
                            Ok(Some(bytes)) => {
                                self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                            }
                            Ok(None) => {
                                tracing::debug!(
                                    client = sender_client,
                                    participant = %label,
                                    "annotation clear removed nothing, no broadcast"
                                );
                            }
                            Err(r) => {
                                self.ann_note_reject(r, sender_client, label, room, "board_clear")
                            }
                        }
                    }
                    CanvasScope::Whiteboard { .. } => {
                        // ClearViewers is an annotation-layer mode: a
                        // whiteboard page has no viewers to clear, and the
                        // board state refuses it too. Counted with the
                        // existing invalid bucket, like the other
                        // unrepresentable canvas payloads.
                        if clear_mode == ClearMode::ClearViewers {
                            self.wb_rejected_invalid += 1;
                            tracing::debug!(
                                client = sender_client,
                                participant = %label,
                                room = %room,
                                "clear_viewers is annotation-only, refused on a whiteboard scope"
                            );
                            return;
                        }
                        let outcome = {
                            let board = self.boards.entry(room.to_string()).or_default();
                            board.clear(actor_id, scope, clear_mode)
                        };
                        match outcome {
                            Ok((revision, removed)) if removed > 0 => {
                                self.wb_erases += removed as u64;
                                let bytes = encode_board_clear_broadcast(
                                    scope, clear_mode, actor_id, revision,
                                );
                                self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                            }
                            Ok(_) => {
                                tracing::debug!(
                                    client = sender_client,
                                    participant = %label,
                                    "whiteboard clear removed nothing, no broadcast"
                                );
                            }
                            Err(r) => {
                                self.wb_note_reject(r, sender_client, label, room, "board_clear")
                            }
                        }
                    }
                }
            }
            CanvasMsg::AnnotationControl {
                allow_viewers_annotate,
            } => {
                if !self.wb_allow_rel(label, now, sender_client) {
                    return;
                }
                let outcome = self
                    .annotations
                    .entry(room.to_string())
                    .or_default()
                    .set_allow_viewers(actor_id, label, allow_viewers_annotate);
                match outcome {
                    Ok(bytes) => {
                        self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                    }
                    Err(r) => {
                        self.ann_note_reject(r, sender_client, label, room, "annotation_control")
                    }
                }
            }
            CanvasMsg::LaserBroadcast { .. }
            | CanvasMsg::StrokeDeltaBroadcast { .. }
            | CanvasMsg::BoardStateBroadcast { .. }
            | CanvasMsg::ObjectCommitBroadcast { .. }
            | CanvasMsg::ObjectEraseBroadcast { .. }
            | CanvasMsg::BoardClearBroadcast { .. }
            | CanvasMsg::AnnotationStateBroadcast { .. }
            | CanvasMsg::BoardSnapshotChunk { .. } => {
                self.wb_rejected_spoof += 1;
                tracing::debug!(
                    client = sender_client,
                    participant = %label,
                    channel_kind = ?kind,
                    "inbound canvas broadcast from a client ignored (the SFU is the only broadcaster)"
                );
            }
        }
    }

    /// Handle one decoded file-transfer payload from `label` in `room`.
    /// Reached from `handle_data_channel` when the datachannel decoder
    /// refuses the opcode as unknown and it lies in the file range
    /// `0x40..=0x4F`.
    ///
    /// Identity is always stamped here from the authenticated label
    /// (`sender_id_for_participant`): the catalog overwrites a payload's
    /// `peer_id` with the authoritative actor, and a broadcast variant
    /// arriving from a client is a spoof attempt -- dropped and counted,
    /// never relayed, never a disconnect. Offers and withdrawals fan out
    /// room-wide on `or-rel`; pulls, acks, aborts and completions are
    /// unicast to the counterpart's publisher leg; chunks relay sender ->
    /// receiver on `or-files` only after the catalog matches the transfer
    /// triple.
    fn handle_files_msg(
        &mut self,
        sender_client: u64,
        label: &str,
        room: &str,
        kind: DataChannelKind,
        data: &[u8],
        now_ms: u64,
    ) {
        let now = self
            .started
            .checked_add(Duration::from_millis(now_ms))
            .unwrap_or(self.started);
        let msg = match openroom_proto::files::decode(kind, data) {
            Ok(m) => m,
            Err(e) => {
                self.wb_rejected_invalid += 1;
                tracing::debug!(
                    client = sender_client,
                    participant = %label,
                    channel_kind = ?kind,
                    bytes = data.len(),
                    error = ?e,
                    "file decode failed, dropping"
                );
                return;
            }
        };
        let actor_id = sender_id_for_participant(label);
        match msg {
            FileMsg::FileOfferSend {
                size_bytes,
                chunk_size,
                sha256,
                name,
                mime,
                ..
            } => {
                let allowed = self
                    .file_offer_limiters
                    .entry(label.to_string())
                    .or_default()
                    .allow(now);
                if !allowed {
                    // The file offer shares the reliable tier's drop counter
                    // with the canvas: it is the same per-sender budget story.
                    self.wb_rel_dropped_ratelimit += 1;
                    tracing::debug!(
                        client = sender_client,
                        participant = %label,
                        "file offer rate limited, dropping"
                    );
                    return;
                }
                let outcome = self
                    .file_catalogs
                    .entry(room.to_string())
                    .or_default()
                    .offer(
                        label, actor_id, size_bytes, chunk_size, sha256, &name, &mime,
                    );
                match outcome {
                    Ok(bytes) => {
                        self.ft_offers += 1;
                        self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                    }
                    Err(r) => self.ft_note_reject(r, sender_client, label, room, "file_offer"),
                }
            }
            FileMsg::FileWithdraw { file_id } => {
                let outcome = self
                    .file_catalogs
                    .entry(room.to_string())
                    .or_default()
                    .withdraw(label, actor_id, file_id);
                match outcome {
                    Ok((broadcast, aborts)) => {
                        self.ft_withdraws += 1;
                        self.wb_fanout(room, DataChannelKind::Reliable, &broadcast);
                        for (target, bytes) in aborts {
                            self.file_unicast(&target, DataChannelKind::Reliable, &bytes);
                        }
                    }
                    Err(r) => self.ft_note_reject(r, sender_client, label, room, "file_withdraw"),
                }
            }
            FileMsg::FilePullStart {
                file_id,
                transfer_id,
                initial_credits,
                ..
            } => {
                // The payload's peer_id is ignored: the receiver is the
                // authenticated sender of this message, and the catalog
                // stamps that id into the forwarded frame.
                let outcome = self
                    .file_catalogs
                    .entry(room.to_string())
                    .or_default()
                    .pull(label, actor_id, file_id, transfer_id, initial_credits);
                match outcome {
                    Ok((sender_label, bytes)) => {
                        self.ft_pulls += 1;
                        self.file_unicast(&sender_label, DataChannelKind::Reliable, &bytes);
                    }
                    Err(r) => self.ft_note_reject(r, sender_client, label, room, "file_pull"),
                }
            }
            FileMsg::FileAck {
                transfer_id,
                next_expected_chunk,
                grant_credits,
                ..
            } => {
                let outcome = self.file_catalogs.entry(room.to_string()).or_default().ack(
                    label,
                    actor_id,
                    transfer_id,
                    next_expected_chunk,
                    grant_credits,
                );
                match outcome {
                    Ok((target, bytes)) => {
                        self.file_unicast(&target, DataChannelKind::Reliable, &bytes);
                    }
                    Err(r) => self.ft_note_reject(r, sender_client, label, room, "file_ack"),
                }
            }
            FileMsg::FileAbort {
                transfer_id,
                reason,
                ..
            } => {
                let outcome = self
                    .file_catalogs
                    .entry(room.to_string())
                    .or_default()
                    .abort(label, actor_id, transfer_id, reason);
                match outcome {
                    Ok((target, bytes)) => {
                        self.file_unicast(&target, DataChannelKind::Reliable, &bytes);
                    }
                    Err(r) => self.ft_note_reject(r, sender_client, label, room, "file_abort"),
                }
            }
            FileMsg::FileComplete {
                transfer_id,
                verified_sha256,
                ..
            } => {
                let outcome = self
                    .file_catalogs
                    .entry(room.to_string())
                    .or_default()
                    .complete(label, actor_id, transfer_id, verified_sha256);
                match outcome {
                    Ok((target, bytes)) => {
                        self.file_unicast(&target, DataChannelKind::Reliable, &bytes);
                    }
                    Err(r) => self.ft_note_reject(r, sender_client, label, room, "file_complete"),
                }
            }
            FileMsg::FileChunk {
                transfer_id,
                dest_peer_id,
                chunk_idx,
                data: chunk_data,
                ..
            } => {
                let outcome = self
                    .file_catalogs
                    .entry(room.to_string())
                    .or_default()
                    .chunk(
                        actor_id,
                        dest_peer_id,
                        transfer_id,
                        chunk_idx,
                        chunk_data.len(),
                    );
                let receiver_label = match outcome {
                    Ok(Some(receiver)) => receiver,
                    Ok(None) => return,
                    Err(r) => {
                        self.ft_unauthorized_chunks_dropped += 1;
                        tracing::debug!(
                            client = sender_client,
                            participant = %label,
                            room = %room,
                            transfer_id,
                            dest_peer_id,
                            chunk_idx,
                            reject = ?r,
                            "file chunk did not match a registered transfer, dropping"
                        );
                        return;
                    }
                };
                let legs = self
                    .clients
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.label == receiver_label)
                    .map(|(i, c)| (i, c.role, c.channels.files.is_some()));
                let Some(idx) = pub_leg(legs) else {
                    tracing::debug!(
                        participant = %receiver_label,
                        transfer_id,
                        "file chunk has no receiver files channel, dropping"
                    );
                    return;
                };
                // The high-water check runs before the write, so a receiver
                // that is not draining produces an explicit abort for both
                // ends instead of a silently dropped chunk.
                let over = channel_over_high_water(&mut self.clients[idx], DataChannelKind::Files);
                let write = if over {
                    WriteOutcome::DroppedBackpressure
                } else {
                    try_write_channel(&mut self.clients[idx], DataChannelKind::Files, data)
                };
                match write {
                    WriteOutcome::Written => {
                        self.clients[idx].dirty = true;
                        self.ft_chunks_relayed += 1;
                        self.ft_bytes_relayed += chunk_data.len() as u64;
                    }
                    WriteOutcome::DroppedBackpressure => {
                        self.note_dc_backpressure(DataChannelKind::Files);
                        self.ft_aborts_backpressure += 1;
                        let aborts = self
                            .file_catalogs
                            .get_mut(room)
                            .map(|c| c.abort_transfer(transfer_id, FileAbortReason::Backpressure))
                            .unwrap_or_default();
                        for (target, bytes) in aborts {
                            self.file_unicast(&target, DataChannelKind::Reliable, &bytes);
                        }
                    }
                    WriteOutcome::NoChannel => {}
                }
            }
            FileMsg::FileOfferBroadcast { .. } | FileMsg::FileWithdrawBroadcast { .. } => {
                self.wb_rejected_spoof += 1;
                tracing::debug!(
                    client = sender_client,
                    participant = %label,
                    channel_kind = ?kind,
                    "inbound file broadcast from a client ignored (the SFU is the only broadcaster)"
                );
            }
        }
    }

    /// Apply one `BoardControl` action to the room board and fan the new
    /// state out when it changed. Permission and range rules live in the
    /// whiteboard state; the stage arbiter's screen check is resolved
    /// here because only the SFU knows the authorized set.
    fn wb_handle_board_control(
        &mut self,
        sender_client: u64,
        label: &str,
        room: &str,
        actor_id: u64,
        action: BoardAction,
    ) {
        let screen_active = self.wb_room_screen_active(room);
        // Only Open may mint a board; every other action needs one that
        // exists (an absent board is the brief's close no-op, or a refusal).
        let outcome = match action {
            BoardAction::Open => self
                .boards
                .entry(room.to_string())
                .or_default()
                .apply_open(actor_id, screen_active),
            _ => match self.boards.get_mut(room) {
                Some(board) => match action {
                    BoardAction::Close => board.apply_close(actor_id),
                    BoardAction::AddPage => board.apply_add_page(actor_id),
                    BoardAction::SelectPage { page } => board.apply_select_page(actor_id, page),
                    BoardAction::SetAllowParticipantsDraw { allow } => {
                        board.apply_set_allow(actor_id, allow)
                    }
                    BoardAction::Open => unreachable!("the outer match took Open"),
                },
                None => match action {
                    BoardAction::Close => Ok(WbOutcome::NoOp),
                    _ => Err(WbReject::BoardClosed),
                },
            },
        };
        match outcome {
            Ok(WbOutcome::Changed(_)) => {
                if let Some(board) = self.boards.get(room) {
                    let bytes = board.encode_state_broadcast();
                    self.wb_fanout(room, DataChannelKind::Reliable, &bytes);
                }
            }
            Ok(WbOutcome::NoOp) => {
                tracing::debug!(
                    client = sender_client,
                    participant = %label,
                    "whiteboard control no-op"
                );
            }
            Err(r) => self.wb_note_reject(r, sender_client, label, room, "board_control"),
        }
    }

    /// Whether any publisher seated in `room` is currently screen
    /// authorized. The brief phrases the arbiter over the whole
    /// `screen_allowed` set; scoping it to the room's seats keeps one
    /// room's screen share from closing another room's board, and is the
    /// same answer wherever a room has exactly the one stage it arbitrates.
    fn wb_room_screen_active(&self, room: &str) -> bool {
        self.clients
            .iter()
            .any(|c| c.room == room && self.screen_allowed.contains(&c.label))
    }

    /// Whether `label` may mutate or draw on the room's board right now: a
    /// board must exist, be open, and admit the actor (anyone on an
    /// ownerless board, otherwise anyone while participants may draw, the
    /// owner always). Reads without creating: an absent board admits nothing.
    fn wb_may_draw(&self, room: &str, label: &str) -> bool {
        let actor = sender_id_for_participant(label);
        self.boards
            .get(room)
            .is_some_and(|board| board.open && board.can_draw(actor))
    }

    fn wb_allow_rt(&mut self, label: &str, now: Instant, client: u64) -> bool {
        let allowed = self
            .wb_limiters
            .entry(label.to_string())
            .or_default()
            .allow_rt(now);
        if !allowed {
            self.wb_rt_dropped_ratelimit += 1;
            tracing::debug!(
                client = client,
                participant = %label,
                "whiteboard realtime rate limited, dropping"
            );
        }
        allowed
    }

    fn wb_allow_rel(&mut self, label: &str, now: Instant, client: u64) -> bool {
        let allowed = self
            .wb_limiters
            .entry(label.to_string())
            .or_default()
            .allow_rel(now);
        if !allowed {
            self.wb_rel_dropped_ratelimit += 1;
            tracing::debug!(
                client = client,
                participant = %label,
                "whiteboard reliable rate limited, dropping"
            );
        }
        allowed
    }

    /// Charge one refused whiteboard op to its counter and DEBUG-log it.
    /// A refusal never disconnects the peer (Turn-2 brief s4).
    fn wb_note_reject(&mut self, reject: WbReject, client: u64, label: &str, room: &str, op: &str) {
        match reject {
            WbReject::PermissionDenied => self.wb_rejected_permission += 1,
            WbReject::BoardClosed => self.wb_rejected_closed += 1,
            WbReject::ScreenActive => self.wb_rejected_stage += 1,
            WbReject::PageFull => self.wb_rejected_cap += 1,
            WbReject::PageLimit
            | WbReject::BadPage
            | WbReject::DuplicateObject
            | WbReject::ObjectNotFound
            | WbReject::ScreenScope => self.wb_rejected_invalid += 1,
        }
        tracing::debug!(
            client = client,
            participant = %label,
            room = %room,
            op = %op,
            reject = ?reject,
            "whiteboard op rejected"
        );
    }

    /// Fan one encoded canvas payload out to every distinct participant
    /// label in `room` (the sender included) via its first publisher leg
    /// with `kind` open -- the same targeting the reaction fan-out uses,
    /// generalized over the channel kind so realtime whiteboard traffic
    /// rides `or-rt` and sticky traffic rides `or-rel`.
    fn wb_fanout(&mut self, room: &str, kind: DataChannelKind, bytes: &[u8]) {
        let mut labels: Vec<String> = Vec::new();
        for c in &self.clients {
            if c.room == room && !labels.contains(&c.label) {
                labels.push(c.label.clone());
            }
        }
        let mut plan: Vec<usize> = Vec::new();
        for target in &labels {
            let legs = self
                .clients
                .iter()
                .enumerate()
                .filter(|(_, c)| &c.label == target)
                .map(|(i, c)| (i, c.role, c.channels.get(kind).is_some()));
            if let Some(idx) = pub_leg(legs) {
                plan.push(idx);
            }
        }
        for idx in plan {
            let _ = self.wb_write_one(idx, kind, bytes);
        }
    }

    /// Fan a server-authored breakout frame out on the reliable channel to
    /// every publisher leg in each named room. Breakout state never crosses a
    /// room boundary unless the frame names that room. Returns how many
    /// channel writes were queued (or dropped for backpressure, counted in the
    /// same reliable tier as reactions).
    pub fn broadcast_breakout(&mut self, rooms: &[String], bytes: &[u8]) -> usize {
        let write_kind = DataChannelKind::Reliable;
        let mut wrote = 0usize;
        for room in rooms {
            let mut labels: Vec<String> = Vec::new();
            for c in &self.clients {
                if &c.room == room && !labels.contains(&c.label) {
                    labels.push(c.label.clone());
                }
            }
            let mut plan: Vec<usize> = Vec::new();
            for target in &labels {
                let legs = self
                    .clients
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| &c.label == target)
                    .map(|(i, c)| (i, c.role, c.channels.rel.is_some()));
                if let Some(idx) = pub_leg(legs) {
                    plan.push(idx);
                }
            }
            for idx in plan {
                match try_write_channel(&mut self.clients[idx], write_kind, bytes) {
                    WriteOutcome::Written => {
                        self.clients[idx].dirty = true;
                        wrote += 1;
                    }
                    WriteOutcome::DroppedBackpressure => {
                        self.note_dc_backpressure(write_kind);
                        let target = &mut self.clients[idx];
                        if !target.needs_resync {
                            target.needs_resync = true;
                            tracing::warn!(
                                client = target.id,
                                participant = %target.label,
                                channel_kind = ?write_kind,
                                high_water = sfu_high_water(write_kind),
                                "datachannel backpressure: dropping breakout frame, marking needs_resync"
                            );
                        }
                    }
                    WriteOutcome::NoChannel => {}
                }
            }
        }
        wrote
    }

    /// One backpressure-guarded write of a whiteboard payload, with the
    /// reliable tier's `needs_resync` bookkeeping (raised -- with one
    /// transition warning -- on a reliable backpressure drop; cleared only
    /// by a served ResyncRequest, never by a later write). Returns whether
    /// the payload was queued.
    fn wb_write_one(&mut self, idx: usize, kind: DataChannelKind, bytes: &[u8]) -> bool {
        match try_write_channel(&mut self.clients[idx], kind, bytes) {
            WriteOutcome::Written => {
                // needs_resync is sticky: only a served ResyncRequest (or
                // the peer leaving) clears it, never an unrelated later write.
                self.clients[idx].dirty = true;
                true
            }
            WriteOutcome::DroppedBackpressure => {
                self.note_dc_backpressure(kind);
                let target = &mut self.clients[idx];
                if kind == DataChannelKind::Reliable {
                    let was_resyncing = target.needs_resync;
                    target.needs_resync = true;
                    if !was_resyncing {
                        tracing::warn!(
                            client = target.id,
                            participant = %target.label,
                            channel_kind = ?kind,
                            high_water = sfu_high_water(kind),
                            "datachannel backpressure: dropping payload, marking needs_resync"
                        );
                    }
                }
                false
            }
            WriteOutcome::NoChannel => false,
        }
    }

    /// Send `label` the room board snapshot: the standalone
    /// `BoardStateBroadcast`, then the framed stream (state broadcast
    /// first, then every committed object in page-major z-order) in
    /// `BoardSnapshotChunk`s. No-ops when the room has no board content
    /// (closed with no objects, or never opened). An over-cap stream
    /// sends the state broadcast only plus a WARN -- see
    /// `WhiteboardRoomState::build_snapshot_stream` for the all-or-nothing
    /// rule.
    fn wb_send_snapshot(&mut self, room: &str, label: &str) {
        let (state_bytes, stream, revision) = {
            let Some(board) = self.boards.get(room) else {
                return;
            };
            if !board.has_snapshot_content() {
                return;
            }
            (
                board.encode_state_broadcast(),
                board.build_snapshot_stream(),
                board.revision,
            )
        };
        let legs = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, c)| c.label == label)
            .map(|(i, c)| (i, c.role, c.channels.rel.is_some()));
        let Some(idx) = pub_leg(legs) else {
            return;
        };
        if !self.wb_write_one(idx, DataChannelKind::Reliable, &state_bytes) {
            return;
        }
        self.wb_snapshots_sent += 1;
        let stream = match stream {
            Ok(s) => s,
            Err(needed) => {
                tracing::warn!(
                    room = %room,
                    participant = %label,
                    needed_bytes = needed,
                    "whiteboard snapshot exceeds the chunk cap, sending state broadcast only"
                );
                return;
            }
        };
        self.wb_snapshot_next = self.wb_snapshot_next.wrapping_add(1);
        if self.wb_snapshot_next == 0 {
            self.wb_snapshot_next = 1;
        }
        let snapshot_id = self.wb_snapshot_next;
        // The stream holds at least the framed state broadcast, and
        // build_snapshot_stream refused anything past 64 chunks, so the
        // quotient fits its u16 field by construction.
        let total_chunks = stream.len().div_ceil(MAX_SNAPSHOT_CHUNK_BYTES) as u16;
        for (chunk_idx, chunk) in stream.chunks(MAX_SNAPSHOT_CHUNK_BYTES).enumerate() {
            let bytes =
                encode_snapshot_chunk(snapshot_id, revision, chunk_idx as u16, total_chunks, chunk);
            if !self.wb_write_one(idx, DataChannelKind::Reliable, &bytes) {
                break;
            }
        }
    }

    // --- screen annotation -------------------------------------------------

    /// Start the annotation share for `label` in every room it is seated in
    /// and tell each room. Called on the screen gate's false -> true
    /// transition. The SFU has no host notion (the roster lives in
    /// openroom-app), so `host_id` is `0`: the authorized presenter is the
    /// only authority the media plane knows (see the annotation module).
    fn ann_start_share_for(&mut self, label: &str) {
        let mut rooms: Vec<String> = Vec::new();
        for c in &self.clients {
            if c.label == label && !rooms.contains(&c.room) {
                rooms.push(c.room.clone());
            }
        }
        let presenter_id = sender_id_for_participant(label);
        for room in rooms {
            let (session, bytes) = self
                .annotations
                .entry(room.clone())
                .or_default()
                .start_share(label, presenter_id, 0);
            tracing::debug!(
                room = %room,
                participant = %label,
                share_session = session,
                "screen annotation share started"
            );
            self.wb_fanout(&room, DataChannelKind::Reliable, &bytes);
        }
    }

    /// Stop `label`'s annotation share in every room where it is presenter
    /// and tell each room. A no-op for a label with no share, so the
    /// presenter check is the only condition (the screen gate entry may
    /// already be gone).
    fn ann_stop_share_for(&mut self, label: &str) {
        let mut stops: Vec<(String, Vec<u8>)> = Vec::new();
        for (room, ann) in self.annotations.iter_mut() {
            if ann.active && ann.presenter_label == label {
                stops.push((room.clone(), ann.stop_share()));
            }
        }
        for (room, bytes) in stops {
            tracing::debug!(
                room = %room,
                participant = %label,
                "screen annotation share stopped"
            );
            self.wb_fanout(&room, DataChannelKind::Reliable, &bytes);
        }
    }

    /// The annotation state frame and the publisher leg it would go to for
    /// `label` in `room`, when the room has annotation state. Both an ACTIVE
    /// share and a retained STOPPED entry are served: the presenter's leg is
    /// renegotiated at Stop Share as well, so she can miss the inactive
    /// fan-out exactly as she misses the start one, and the stopped state
    /// (active `false`, session `0`) is idempotent for clients -- it just
    /// resets the layer. A room with no entry (no share ever ran there) has
    /// nothing to send. Split from the write ([`Self::ann_send_state`]) so
    /// the bucket-independent wiring is unit-testable: a leg's SCTP channel
    /// cannot be opened without a peer in this harness, so the selection and
    /// the exact frame are what a unit test can pin (the wire delivery is
    /// covered by the enforcement tests).
    fn ann_state_target(&self, room: &str, label: &str) -> Option<(usize, Vec<u8>)> {
        let ann = self.annotations.get(room)?;
        let bytes = ann.state_broadcast_bytes();
        let legs = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, c)| c.label == label)
            .map(|(i, c)| (i, c.role, c.channels.rel.is_some()));
        let idx = pub_leg(legs)?;
        Some((idx, bytes))
    }

    /// Unicast the standalone `AnnotationStateBroadcast` (no object stream)
    /// to `label`'s publisher leg on `or-rel`, when the room has annotation
    /// state -- active or the retained stopped state. Not charged to the
    /// snapshot bucket: it is one small, idempotent frame whose loss would
    /// leave a presenter unable to annotate her own share (or to tear its
    /// overlay down), and a join cannot amplify it beyond one frame per
    /// opened channel.
    fn ann_send_state(&mut self, room: &str, label: &str) {
        let Some((idx, bytes)) = self.ann_state_target(room, label) else {
            return;
        };
        if self.wb_write_one(idx, DataChannelKind::Reliable, &bytes) {
            tracing::debug!(
                participant = %label,
                room = %room,
                "annotation state unicast on join"
            );
        }
    }

    /// Send `label` the room's annotation snapshot: the standalone
    /// `AnnotationStateBroadcast`, then the framed stream (state first,
    /// every object in z-order) in `BoardSnapshotChunk`s. No-ops when the
    /// room has no active share. An over-cap stream sends the state
    /// broadcast only plus a WARN -- the all-or-nothing rule of
    /// `AnnotationRoomState::build_snapshot_stream`.
    fn ann_send_snapshot(&mut self, room: &str, label: &str) {
        let (state_bytes, stream, revision) = {
            let Some(ann) = self.annotations.get(room) else {
                return;
            };
            if !ann.has_snapshot_content() {
                return;
            }
            (
                ann.state_broadcast_bytes(),
                ann.build_snapshot_stream(),
                ann.revision,
            )
        };
        let legs = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, c)| c.label == label)
            .map(|(i, c)| (i, c.role, c.channels.rel.is_some()));
        let Some(idx) = pub_leg(legs) else {
            return;
        };
        if !self.wb_write_one(idx, DataChannelKind::Reliable, &state_bytes) {
            return;
        }
        let stream = match stream {
            Ok(s) => s,
            Err(needed) => {
                tracing::warn!(
                    room = %room,
                    participant = %label,
                    needed_bytes = needed,
                    "annotation snapshot exceeds the chunk cap, sending state broadcast only"
                );
                return;
            }
        };
        // One snapshot-id space for the reliable channel: ids are minted
        // here and by `wb_send_snapshot`, and a receiver matches chunks by id.
        self.wb_snapshot_next = self.wb_snapshot_next.wrapping_add(1);
        if self.wb_snapshot_next == 0 {
            self.wb_snapshot_next = 1;
        }
        let snapshot_id = self.wb_snapshot_next;
        let total_chunks = stream.len().div_ceil(MAX_SNAPSHOT_CHUNK_BYTES) as u16;
        for (chunk_idx, chunk) in stream.chunks(MAX_SNAPSHOT_CHUNK_BYTES).enumerate() {
            let bytes =
                encode_snapshot_chunk(snapshot_id, revision, chunk_idx as u16, total_chunks, chunk);
            if !self.wb_write_one(idx, DataChannelKind::Reliable, &bytes) {
                break;
            }
        }
    }

    /// Charge one refused annotation op to its counter and DEBUG-log it.
    /// A refusal never disconnects the peer. The annotation counters are
    /// stale-session and permission; storage refusals share the whiteboard
    /// invalid/cap counters (same canvas plane, same peer-visible outcome:
    /// nothing sent).
    fn ann_note_reject(
        &mut self,
        reject: AnnReject,
        client: u64,
        label: &str,
        room: &str,
        op: &str,
    ) {
        match reject {
            AnnReject::StaleSession => self.ann_stale_session_dropped += 1,
            AnnReject::PermissionDenied => self.ann_permission_denied += 1,
            AnnReject::Invalid => self.wb_rejected_invalid += 1,
            AnnReject::TooManyObjects => self.wb_rejected_cap += 1,
        }
        tracing::debug!(
            client = client,
            participant = %label,
            room = %room,
            op = %op,
            reject = ?reject,
            "screen annotation op rejected"
        );
    }

    // --- file transfer -----------------------------------------------------

    /// Unicast one encoded file payload to `label`'s first publisher leg with
    /// `kind` open -- the same targeting rule as `wb_fanout` /
    /// `wb_send_snapshot`: a subscriber leg is never written. Returns whether
    /// the payload was queued.
    fn file_unicast(&mut self, label: &str, kind: DataChannelKind, bytes: &[u8]) -> bool {
        let legs = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, c)| c.label == label)
            .map(|(i, c)| (i, c.role, c.channels.get(kind).is_some()));
        let Some(idx) = pub_leg(legs) else {
            return false;
        };
        self.wb_write_one(idx, kind, bytes)
    }

    /// Unicast every outstanding file offer in `room` to `label`, in file-id
    /// order, on `or-rel` -- what a late joiner (or a domain-3 resync) needs
    /// to rebuild the offer list. A room with no offers sends nothing.
    ///
    /// The join path calls this under the shared `allow_snapshot` charge: the
    /// frames are tiny (at most the offer cap, tens of KB) and the one charge
    /// already bounds the work a join can trigger, so a second bucket would
    /// only make a join's automatic replay compete with its own resync. An
    /// explicit resync is charged to its own domain-3 bucket before this.
    fn file_send_offers(&mut self, room: &str, label: &str) {
        let frames = match self.file_catalogs.get(room) {
            Some(catalog) => catalog.offer_broadcasts_for_late_joiner(),
            None => return,
        };
        if frames.is_empty() {
            return;
        }
        let legs = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, c)| c.label == label)
            .map(|(i, c)| (i, c.role, c.channels.rel.is_some()));
        let Some(idx) = pub_leg(legs) else {
            return;
        };
        for bytes in frames {
            if !self.wb_write_one(idx, DataChannelKind::Reliable, &bytes) {
                break;
            }
        }
    }

    /// Settle `label`'s file state when the participant leaves for good (a
    /// room-level departure, or ICE death of its last leg): every offer it
    /// still holds is withdrawn as `SenderLeft`, and every transfer it is
    /// either end of is aborted, with the withdraw broadcasts fanned out to
    /// the room and the abort frames unicast to the surviving legs.
    ///
    /// `drop_role` deliberately never calls this: a publisher transport
    /// reconnect keeps the seat, and the new leg rejoins under the same
    /// label. Only `drop_label` and the reap tear file state down.
    fn file_settle_label(&mut self, label: &str) {
        let mut rooms: Vec<String> = Vec::new();
        for c in &self.clients {
            if c.label == label && !rooms.contains(&c.room) {
                rooms.push(c.room.clone());
            }
        }
        // The reap runs after the dead clients were removed, so the rooms
        // with state for the label come from the catalogs themselves.
        for (room, catalog) in &self.file_catalogs {
            if catalog.has_peer(label) && !rooms.contains(room) {
                rooms.push(room.clone());
            }
        }
        let mut withdrawals: Vec<(String, Vec<Vec<u8>>)> = Vec::new();
        let mut aborts: Vec<(String, Vec<u8>)> = Vec::new();
        for room in rooms {
            let Some(catalog) = self.file_catalogs.get_mut(&room) else {
                continue;
            };
            let (broadcasts, mut sender_aborts) = catalog.sender_left(label);
            let receiver_aborts = catalog.receiver_left(label);
            if !broadcasts.is_empty() {
                withdrawals.push((room.clone(), broadcasts));
            }
            aborts.append(&mut sender_aborts);
            aborts.extend(receiver_aborts);
        }
        for (room, broadcasts) in withdrawals {
            tracing::debug!(
                room = %room,
                participant = %label,
                "file offers withdrawn (sender left)"
            );
            for bytes in broadcasts {
                self.wb_fanout(&room, DataChannelKind::Reliable, &bytes);
            }
        }
        for (target, bytes) in aborts {
            self.file_unicast(&target, DataChannelKind::Reliable, &bytes);
        }
    }

    /// Charge one refused file op to its counter and DEBUG-log it. A refusal
    /// never disconnects the peer. File refusals share the canvas reject
    /// counters (the same plane, the same peer-visible outcome: nothing
    /// sent), exactly as annotation refusals do.
    fn ft_note_reject(&mut self, reject: FtReject, client: u64, label: &str, room: &str, op: &str) {
        match reject {
            FtReject::PermissionDenied => self.wb_rejected_permission += 1,
            FtReject::NotFound | FtReject::Invalid => self.wb_rejected_invalid += 1,
            FtReject::Busy | FtReject::Cap => self.wb_rejected_cap += 1,
        }
        tracing::debug!(
            client = client,
            participant = %label,
            room = %room,
            op = %op,
            reject = ?reject,
            "file op rejected"
        );
    }

    /// Count one relayed laser and emit the sampled per-peer DEBUG line
    /// (at most one per 2 s per peer): a laser streams at frame rate, so an
    /// un-sampled line would drown the log.
    fn note_laser_relayed(&mut self, label: &str, now_ms: u64) {
        self.canvas_laser_relayed += 1;
        let due = self
            .wb_limiters
            .entry(label.to_string())
            .or_default()
            .allow_laser_log(now_ms);
        if due {
            tracing::debug!(
                participant = %label,
                count = self.canvas_laser_relayed,
                "canvas laser relayed"
            );
        }
    }

    /// Charge one dropped data-channel payload to the total and to the tier
    /// counter of the kind it was headed for.
    fn note_dc_backpressure(&mut self, kind: DataChannelKind) {
        self.dc_dropped_backpressure += 1;
        match kind {
            DataChannelKind::Realtime => self.dc_rt_dropped_backpressure += 1,
            DataChannelKind::Reliable => self.dc_rel_dropped_backpressure += 1,
            DataChannelKind::Files => self.dc_files_dropped_backpressure += 1,
        }
    }

    /// Copy one publisher frame to every subscriber that asked for that
    /// publisher: camera frames only if they belong to the layer the receiver
    /// chose, screen frames whole (a screen share is a single stream with no
    /// layer). No transcode: the depayloaded frame is re-payloaded for each
    /// receiver.
    fn forward(&mut self, from: u64, data: &MediaData) {
        let Some(pi) = self.clients.iter().position(|c| c.id == from) else {
            return;
        };
        let is_camera = self.clients[pi].pub_camera == Some(data.mid);
        let is_screen = self.clients[pi].pub_screen == Some(data.mid);
        let is_audio = self.clients[pi].pub_audio == Some(data.mid);
        if !is_camera && !is_screen && !is_audio {
            return;
        }
        // Host-mute enforcement: the muted publisher's audio never leaves the
        // SFU, whether or not their client honoured the mute message. Video is
        // untouched — the product rule here is the microphone, not the camera.
        if is_audio && self.audio_gated.contains(&self.clients[pi].label) {
            self.muted_audio_drops += 1;
            return;
        }
        // Screen authorization: only the room's presenter may have screen RTP
        // leave the SFU. Nobody is authorized by default, so an unauthorized
        // publisher's screen frames are dropped here, before any write.
        if is_screen && !self.screen_allowed.contains(&self.clients[pi].label) {
            self.screen_gated_drops += 1;
            return;
        }
        let rid = data.rid;
        if is_camera && rid.is_none() {
            self.video_no_rid += 1;
        }
        let keyframe = (is_camera || is_screen) && is_keyframe(data);
        // Step 6D's ingress stamp: one line per screen access unit, before any
        // subscriber gate, so `in` is the relay's arrival side of the corridor.
        if is_screen {
            crate::trace::emit(
                "in",
                format_args!(
                    ",\"ts\":{},\"seq\":{},\"contig\":{},\"kb\":{}",
                    data.time.numer(),
                    **data.seq_range.start(),
                    data.contiguous,
                    data.data.len() / 1024
                ),
            );
        }
        let n = self.clients.len();
        let mut writes = 0u64;
        let mut errors = 0u64;
        // Receive-to-hand-off residence for this access unit, recorded once.
        let mut handoff_ns: Option<u64> = None;
        let now = Instant::now();

        for si in 0..n {
            if self.clients[si].role != Role::Sub {
                continue;
            }
            let c = &mut self.clients[si];
            for r in c.routes.iter_mut() {
                if r.pub_id != from {
                    continue;
                }
                let mid = if is_camera {
                    // Layer selection is downstream: the receiver gets one
                    // stream per subscription, with no RID of its own.
                    match rid.and_then(Layer::of_rid) {
                        None => {
                            self.skips.no_rid += 1;
                            continue;
                        }
                        Some(l) if l != r.layer => {
                            self.skips.other_layer += 1;
                            continue;
                        }
                        Some(_) => {}
                    }
                    if r.waiting_kf {
                        if !keyframe {
                            r.stalls += 1;
                            self.skips.stalled += 1;
                            continue;
                        }
                        r.waiting_kf = false;
                    }
                    r.camera_mid
                } else if is_screen {
                    // A screen share is a single stream: no rid, no layer
                    // selection, so `apply_policy`/`force_layer` (camera-only)
                    // never clamp it, by construction. The artificial cap_bps
                    // bucket in `sweep` is unchanged and still applies to its
                    // RTP. It gets its own first-keyframe gate, like the camera.
                    match r.screen_mid {
                        Some(m) => {
                            if r.screen_waiting_kf {
                                if !keyframe {
                                    r.stalls += 1;
                                    r.screen_stalls += 1;
                                    self.skips.stalled += 1;
                                    continue;
                                }
                                r.screen_waiting_kf = false;
                            }
                            m
                        }
                        None => {
                            self.skips.screen_no_mid += 1;
                            continue;
                        }
                    }
                } else {
                    match r.audio_mid {
                        Some(m) => m,
                        None => {
                            self.skips.audio_no_mid += 1;
                            continue;
                        }
                    }
                };
                let Some(w) = c.rtc.writer(mid) else {
                    self.skips.no_writer += 1;
                    continue;
                };
                // Forwarded audio carries the playout-delay cap so a WebRTC
                // receiver sizes its jitter buffer to it instead of to the
                // arrival jitter alone; video is untouched.
                let w = match (is_audio, self.cfg.audio_playout_delay_ms) {
                    (true, Some(ms)) => {
                        w.playout_delay(MediaTime::ZERO, MediaTime::from_millis(ms))
                    }
                    _ => w,
                };
                let Some(pt) = w.match_params(data.params) else {
                    self.skips.no_pt += 1;
                    continue;
                };
                if w.write(pt, data.network_time, data.time, data.data.clone())
                    .is_ok()
                {
                    c.dirty = true;
                    if is_screen {
                        // Step 6D's egress stamp: the same access unit queued
                        // for this subscriber. `in` and `out` share a frame's
                        // RTP timestamp, so the two hops line up per frame.
                        crate::trace::emit(
                            "out",
                            format_args!(
                                ",\"ts\":{},\"seq\":{},\"sub\":{}",
                                data.time.numer(),
                                **data.seq_range.start(),
                                c.id
                            ),
                        );
                    }
                    if is_audio {
                        c.sent_audio += 1;
                        // The audio is transmitted on this subscriber's next
                        // poll turn; that turn's residence is measured there.
                        c.audio_pending_net = Some(data.network_time);
                        if handoff_ns.is_none() {
                            handoff_ns =
                                Some(now.saturating_duration_since(data.network_time).as_nanos()
                                    as u64);
                        }
                    } else {
                        r.sent_frames += 1;
                        r.sent_bytes += data.data.len() as u64;
                        if is_screen {
                            r.screen_sent_frames += 1;
                        }
                    }
                    writes += 1;
                } else {
                    errors += 1;
                }
            }
        }

        self.writes_forwarded += writes;
        self.write_errors += errors;
        self.frames_in += 1;

        if let Some(v) = handoff_ns {
            if self.audio_handoff_ns.len() < AUDIO_RES_CAP {
                self.audio_handoff_ns.push(v);
            } else {
                self.audio_res_dropped += 1;
            }
        }
    }

    /// Re-rank every subscriber, decide the layer per stream, request a
    /// keyframe from the publisher wherever a layer actually changed.
    fn apply_policy(&mut self, now: Instant) {
        if now < self.next_rank {
            return;
        }
        // The first tick lands as soon as the loop starts, which is before any
        // subscriber has a route. Consuming it there would leave a long
        // `rank_period` with nothing promoted, so hold the tick until there is
        // something to rank.
        if !self
            .clients
            .iter()
            .any(|c| c.role == Role::Sub && !c.routes.is_empty())
        {
            return;
        }
        self.next_rank = now + self.cfg.rank_period;
        self.epoch = self.epoch.wrapping_add(1);
        self.policy_ticks += 1;

        // Which camera rids each publisher is still producing, so the ranker
        // only promotes onto a rid that can actually serve: a route promoted to
        // High over a dead `h` would stall until `retry_keyframes` moved it back,
        // and the next tick would promote it again - a flap every rank period.
        let mut rid_live: HashMap<u64, [bool; 2]> = HashMap::new();
        for p in self.clients.iter().filter(|c| c.role == Role::Pub) {
            if p.pub_camera.is_none() {
                continue;
            }
            let live = |layer: Layer| {
                p.pub_rid_last
                    .get(&layer.rid())
                    .is_some_and(|t| now.saturating_duration_since(*t) < RID_LIVE)
            };
            rid_live.insert(p.id, [live(Layer::Low), live(Layer::High)]);
        }
        let live_of = |pub_id: u64, layer: Layer| {
            let idx = match layer {
                Layer::Low => 0,
                Layer::High => 1,
            };
            rid_live.get(&pub_id).map(|l| l[idx]).unwrap_or(false)
        };

        let (epoch, top_h, h, l, a) = (
            self.epoch,
            self.cfg.top_h,
            self.cfg.high_bps,
            self.cfg.low_bps,
            self.cfg.audio_bps,
        );
        let (hold, demote_hold, demote_ratio, pushing_ratio) = (
            self.cfg.recover_hold,
            self.cfg.demote_hold,
            self.cfg.demote_ratio,
            self.cfg.pushing_ratio,
        );
        let mut jobs: HashSet<(u64, VideoKind, Option<Rid>)> = HashSet::new();
        let mut switches = 0u64;
        let mut transitions = 0u64;
        let n = self.clients.len();

        // Which subscribers are actually being sent the presenter's screen right
        // now: the route carries a screen m-line, the publisher is the one the
        // room authorized, and its first forwarded screen frame has cleared the
        // route's keyframe gate (so this is a delivered share, not an authorized
        // publisher that never started sending). Computed before the mutable
        // pass because reading `screen_allowed` inside it would borrow `self`.
        //
        // The presenter's own subscriber session has no route to its own screen
        // — a publisher is never one of its own `publishers` — so the route
        // test cannot see it. It decodes the same remote cameras as a viewer and
        // additionally runs the 1080p encode (it has no screen of its own to
        // decode), so a promoted camera beside its own share costs it more than
        // it costs a viewer. It has to be recognized by label: the label whose
        // pub session has put screen RTP on the wire and is still authorized.
        // Without this the one client that is also encoding the share kept
        // decoding every remote camera at the high layer, which is exactly the
        // compact the rule exists to prevent.
        let delivering: HashSet<&str> = self
            .clients
            .iter()
            .filter(|c| {
                c.role == Role::Pub
                    && c.pub_screen_frames > 0
                    && self.screen_allowed.contains(&c.label)
            })
            .map(|c| c.label.as_str())
            .collect();
        // The route test alone: the subscriber has the presenter's screen on
        // its own wire, so its plan and its reserved bits carry it.
        let receiving_screen: Vec<bool> = self
            .clients
            .iter()
            .map(|c| {
                c.role == Role::Sub
                    && c.routes.iter().any(|r| {
                        r.screen_mid.is_some()
                            && !r.screen_waiting_kf
                            && self.screen_allowed.contains(&r.pub_label)
                    })
            })
            .collect();
        // What is on the Stage, and so what reprices the cameras: a subscriber
        // receiving the share, or the presenter's own session delivering it
        // (which has no screen route of its own to test).
        let showing_screen: Vec<bool> = self
            .clients
            .iter()
            .zip(receiving_screen.iter())
            .map(|(c, &receiving)| {
                receiving || (c.role == Role::Sub && delivering.contains(c.label.as_str()))
            })
            .collect();

        for si in 0..n {
            if self.clients[si].role != Role::Sub {
                continue;
            }
            let sub_id = self.clients[si].id;
            let c = &mut self.clients[si];
            let k = c.routes.len();
            if k == 0 {
                continue;
            }
            // What the budget affords: audio and the low layer are mandatory, and only
            // spare bits can promote a stream to high. Without a budget the
            // configured `top_h` is the answer.
            //
            // A delivered screen share changes the answer: the screen is the
            // focus, so every camera is an off-focus thumbnail at the low layer
            // and the share's own budget is reserved. Promoting the cameras
            // beside the share is what starved the native client: it had to
            // decode two 1280x720 cameras plus the screen, skipped most of the
            // share's access units, and its per-GOP PLIs drove the sender's
            // `balanced` encoder down a resolution ladder on a path whose
            // estimate never moved.
            let hi_n = if showing_screen[si] {
                0
            } else if self.cfg.budget_bps > 0 {
                let base = k as u64 * (l + a);
                let extra = h.saturating_sub(l).max(1);
                let spare = self.cfg.budget_bps.saturating_sub(base);
                ((spare / extra).min(top_h as u64).min(k as u64)) as usize
            } else {
                top_h.min(k)
            };
            let screen = if receiving_screen[si] {
                self.cfg.screen_bps
            } else {
                0
            };
            let budget = hi_n as u64 * h + (k - hi_n) as u64 * l + k as u64 * a + screen;
            c.budget_bps = budget;

            // Measured egress, and an honest view for the estimator of what we
            // are actually sending.
            let bytes: u64 = c.routes.iter().map(|r| r.sent_bytes).sum();
            let dt = now
                .saturating_duration_since(c.last_measure)
                .as_secs_f64()
                .max(1e-3);
            c.egress_bps = ((bytes.saturating_sub(c.last_route_bytes)) as f64 * 8.0 / dt) as u64;
            c.last_route_bytes = bytes;
            c.last_measure = now;
            c.rtc.bwe().set_current_bitrate(Bitrate::bps(c.egress_bps));
            c.rtc
                .bwe()
                .set_desired_bitrate(Bitrate::bps(budget + budget / 4));

            // str0m's estimate is a delivery-rate estimate: it can only report what
            // the link actually carried, plus whatever padding probing adds. With
            // no RTX negotiated there is no probing, so the estimate sits at the
            // current send rate and "estimate < budget" while sending low means
            // nothing. Treat it strictly as a revocation signal:
            //
            //  * demote only while already pushing ~budget and the estimate still
            //    falls short (that is a real shortfall, not our own send rate);
            //  * after a revocation, hold the low layer for `recover_hold`, then
            //    probe high again — otherwise the low estimate would keep the
            //    subscriber pinned down forever.
            let observed = c.bwe_events > 0;
            let pushing = (c.egress_bps as f64) >= budget as f64 * pushing_ratio;
            let short_now =
                observed && pushing && (c.bwe_bps as f64) < budget as f64 * demote_ratio;
            if short_now {
                let since = *c.short_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= demote_hold {
                    c.degrade_until = now + hold;
                    c.short_since = None;
                }
            } else {
                c.short_since = None;
            }
            let allow_h = now >= c.degrade_until;
            let degraded = !allow_h;
            if c.degraded != degraded {
                c.degraded = degraded;
                transitions += 1;
                if degraded {
                    c.demotions += 1;
                } else {
                    c.promotions += 1;
                }
                tracing::info!(
                    sub = %c.label,
                    bwe_kbps = c.bwe_bps / 1000,
                    egress_kbps = c.egress_bps / 1000,
                    budget_kbps = budget / 1000,
                    degraded,
                    "bandwidth policy changed"
                );
            }

            let mut order: Vec<usize> = (0..k).collect();
            order.sort_by_key(|i| rank_key(c.routes[*i].pub_id, epoch, sub_id));
            for (pos, ri) in order.into_iter().enumerate() {
                let r = &mut c.routes[ri];
                // A pinned route is a deliberate choice; the ranker does not
                // touch it. It also does not count against `hi_n` in practice:
                // the budget is advisory and one pinned stream is bounded.
                if r.pinned {
                    continue;
                }
                // Promote only onto a rid the publisher is producing. When both
                // are live this is the plain `pos < hi_n` ranking; when the low
                // rid is dead but high is live, stay high rather than drop to a
                // rid that cannot serve.
                let high_live = live_of(r.pub_id, Layer::High);
                let low_live = live_of(r.pub_id, Layer::Low);
                let want = if allow_h && high_live && (pos < hi_n || !low_live) {
                    Layer::High
                } else {
                    Layer::Low
                };
                if r.layer != want {
                    r.layer = want;
                    r.waiting_kf = true;
                    r.kf_requested_at = None;
                    r.switches += 1;
                    switches += 1;
                    jobs.insert((r.pub_id, VideoKind::Camera, Some(want.rid())));
                }
            }
        }

        self.switches_total += switches;
        self.degrade_transitions += transitions;

        for (pub_id, kind, rid) in jobs {
            self.pli(pub_id, kind, rid);
        }
    }

    fn expire(&mut self, now: Instant) {
        for c in self.clients.iter_mut() {
            let Some(since) = c.disconnected_at else {
                continue;
            };
            // A Disconnected state is normal before the first peer binding
            // request arrives (ICE-lite prunes the pair); after a real drop it
            // is terminal. Only the latter should cost the session.
            let grace = if c.connected { 30 } else { 15 };
            if now.duration_since(since) > Duration::from_secs(grace) {
                tracing::info!(
                    client = c.id,
                    label = %c.label,
                    role = ?c.role,
                    connected = c.connected,
                    grace,
                    "ice grace expired, disconnecting"
                );
                c.rtc.disconnect();
            }
        }
    }

    fn reap(&mut self) {
        if self.clients.iter().all(|c| c.rtc.is_alive()) {
            return;
        }
        let dead: HashSet<u64> = self
            .clients
            .iter()
            .filter(|c| !c.rtc.is_alive())
            .map(|c| c.id)
            .collect();
        for id in &dead {
            if let Some(c) = self.clients.iter().find(|c| c.id == *id) {
                tracing::info!(
                    client = id,
                    label = %c.label,
                    role = ?c.role,
                    "client removed"
                );
            }
        }
        let dead_labels: Vec<String> = self
            .clients
            .iter()
            .filter(|c| !c.rtc.is_alive())
            .map(|c| c.label.clone())
            .collect();
        self.clients.retain(|c| c.rtc.is_alive());
        if !dead.is_empty() {
            self.sessions_closed += dead.len() as u64;
            for c in self.clients.iter_mut().filter(|c| c.role == Role::Sub) {
                c.routes.retain(|r| !dead.contains(&r.pub_id));
            }
        }
        // A participant whose last session just left takes its reaction
        // limiter with it: a rejoin starts from a full burst, and the map
        // cannot grow by one entry per departed label forever. (`drop_label`
        // only disconnects; this reap — reached on the next poll after the
        // teardown — is the removal.)
        let mut ownerless_rooms: Vec<String> = Vec::new();
        let mut ann_stops: Vec<(String, Vec<u8>)> = Vec::new();
        for label in dead_labels {
            if !self.clients.iter().any(|c| c.label == label) {
                self.reaction_limiters.remove(&label);
                self.wb_limiters.remove(&label);
                self.file_offer_limiters.remove(&label);
                // A departed presenter's screen gate and annotation share
                // must not outlive its last leg. `drop_role` deliberately
                // does not revoke (a transport reconnect keeps the seat), and
                // `set_screen_allowed(false)` is the room's explicit stop;
                // this reap -- ICE death of the last leg -- is the backstop
                // for both, so a stale gate cannot keep gating or keep a
                // share alive that nobody can present.
                self.screen_allowed.remove(&label);
                for (room, ann) in self.annotations.iter_mut() {
                    if ann.active && ann.presenter_label == label {
                        ann_stops.push((room.clone(), ann.stop_share()));
                    }
                }
                // A board whose owner just left becomes ownerless below,
                // so it is not trapped behind a departed participant.
                let gone = sender_id_for_participant(&label);
                for (room, board) in &self.boards {
                    if board.owner_id == gone && !ownerless_rooms.contains(room) {
                        ownerless_rooms.push(room.clone());
                    }
                }
                // File state dies with the label's last leg too: offers are
                // withdrawn and transfers aborted to the surviving peers.
                self.file_settle_label(&label);
            }
        }
        for (room, bytes) in ann_stops {
            tracing::debug!(
                room = %room,
                "screen annotation stopped on reap (presenter's last leg gone)"
            );
            self.wb_fanout(&room, DataChannelKind::Reliable, &bytes);
        }
        for room in ownerless_rooms {
            let cleared = match self.boards.get_mut(&room) {
                Some(board) => board.on_owner_gone(),
                None => false,
            };
            if cleared && let Some(board) = self.boards.get(&room) {
                let bytes = board.encode_state_broadcast();
                self.wb_fanout(&room, DataChannelKind::Reliable, &bytes);
            }
        }
        // A room with no client leg left keeps no board: pages are session
        // state, so an empty room's board goes with the room instead of
        // accumulating for the process lifetime.
        let live_rooms: std::collections::HashSet<String> =
            self.clients.iter().map(|c| c.room.clone()).collect();
        self.boards.retain(|room, _| live_rooms.contains(room));
        self.annotations.retain(|room, _| live_rooms.contains(room));
        self.file_catalogs
            .retain(|room, _| live_rooms.contains(room));
        self.dirty_map = true;
    }

    pub fn snapshot(&self) -> Stats {
        let uptime = self.started.elapsed().as_secs_f64();
        // Percentiles want the samples ordered; the clone is bounded by
        // `AUDIO_RES_CAP`, so this stays cheap at the once-per-500 ms cadence.
        let mut res = self.audio_res_ns.clone();
        res.sort_unstable();
        let mut ho = self.audio_handoff_ns.clone();
        ho.sort_unstable();
        let mut s = Stats {
            uptime_s: uptime,
            datagrams_in: self.datagrams_in,
            datagrams_out: self.datagrams_out,
            pps_in: self.datagrams_in as f64 / uptime.max(1e-3),
            pps_out: self.datagrams_out as f64 / uptime.max(1e-3),
            bytes_in: self.bytes_in,
            bytes_out: self.bytes_out,
            mbps_out: self.bytes_out as f64 * 8.0 / uptime.max(1e-3) / 1e6,
            frames_in: self.frames_in,
            writes_forwarded: self.writes_forwarded,
            write_errors: self.write_errors,
            parse_errors: self.parse_errors,
            parse_error_disconnects: self.parse_error_disconnects,
            send_drops: self.send_drops,
            cap_drops: self.cap_drops,
            unaccepted_datagrams: self.unaccepted,
            keyframe_requests: self.keyframe_requests,
            keyframe_relayed: self.keyframe_relayed,
            skips: self.skips.clone(),
            video_no_rid: self.video_no_rid,
            muted_audio_drops: self.muted_audio_drops,
            screen_gated_drops: self.screen_gated_drops,
            reaction_dropped_oversize: self.reaction_dropped_oversize,
            reaction_dropped_ratelimit: self.reaction_dropped_ratelimit,
            dc_dropped_backpressure: self.dc_dropped_backpressure,
            dc_rt_dropped_backpressure: self.dc_rt_dropped_backpressure,
            dc_rel_dropped_backpressure: self.dc_rel_dropped_backpressure,
            dc_files_dropped_backpressure: self.dc_files_dropped_backpressure,
            wb_commits: self.wb_commits,
            wb_erases: self.wb_erases,
            wb_snapshots_sent: self.wb_snapshots_sent,
            wb_rt_dropped_ratelimit: self.wb_rt_dropped_ratelimit,
            wb_rel_dropped_ratelimit: self.wb_rel_dropped_ratelimit,
            wb_rejected_permission: self.wb_rejected_permission,
            wb_rejected_closed: self.wb_rejected_closed,
            wb_rejected_spoof: self.wb_rejected_spoof,
            wb_rejected_cap: self.wb_rejected_cap,
            wb_rejected_stage: self.wb_rejected_stage,
            wb_rejected_invalid: self.wb_rejected_invalid,
            ann_stale_session_dropped: self.ann_stale_session_dropped,
            ann_permission_denied: self.ann_permission_denied,
            canvas_laser_relayed: self.canvas_laser_relayed,
            ft_offers: self.ft_offers,
            ft_withdraws: self.ft_withdraws,
            ft_pulls: self.ft_pulls,
            ft_chunks_relayed: self.ft_chunks_relayed,
            ft_bytes_relayed: self.ft_bytes_relayed,
            ft_aborts_backpressure: self.ft_aborts_backpressure,
            ft_unauthorized_chunks_dropped: self.ft_unauthorized_chunks_dropped,
            budget_kbps: self.cfg.budget_bps / 1000,
            screen_kbps: self.cfg.screen_bps / 1000,
            loop_iters: self.loop_iters,
            full_batches: self.full_batches,
            max_batch: self.max_batch,
            poll_avg_us: if self.loop_iters > 0 {
                self.poll_ns_total as f64 / self.loop_iters as f64 / 1000.0
            } else {
                0.0
            },
            send_share: if self.poll_ns_total > 0 {
                self.send_ns_total as f64 / self.poll_ns_total as f64
            } else {
                0.0
            },
            rounds_per_client: if self.loop_iters > 0 && !self.clients.is_empty() {
                self.rounds_total as f64 / self.loop_iters as f64 / self.clients.len() as f64
            } else {
                0.0
            },
            send_us_per_pkt: if self.transmits_total > 0 {
                self.send_ns_total as f64 / self.transmits_total as f64 / 1000.0
            } else {
                0.0
            },
            audio_res_n: res.len() as u64 + self.audio_res_dropped,
            audio_res_p50_us: pct_us(&res, 0.50),
            audio_res_p95_us: pct_us(&res, 0.95),
            audio_res_p99_us: pct_us(&res, 0.99),
            audio_res_max_us: res.last().copied().unwrap_or(0) as f64 / 1000.0,
            audio_handoff_p50_us: pct_us(&ho, 0.50),
            audio_handoff_p95_us: pct_us(&ho, 0.95),
            audio_handoff_max_us: ho.last().copied().unwrap_or(0) as f64 / 1000.0,
            policy_ticks: self.policy_ticks,
            switches_total: self.switches_total,
            degrade_transitions: self.degrade_transitions,
            bwe_events_total: self.bwe_events_total,
            rss_kb: proc_kb("VmRSS:"),
            rss_hwm_kb: proc_kb("VmHWM:"),
            cpu_ticks: cpu_ticks(),
            clients: self.clients.len(),
            sessions_created: self.next_id,
            sessions_closed: self.sessions_closed,
            stale_routes: self
                .clients
                .iter()
                .filter(|c| c.role == Role::Sub)
                .flat_map(|c| c.routes.iter())
                .filter(|r| r.pub_id == 0)
                .count() as u64,
            ..Default::default()
        };

        for c in &self.clients {
            match c.role {
                Role::Pub => {
                    s.publishers += 1;
                    s.per_pub.push(PubStat {
                        id: c.id,
                        label: c.label.clone(),
                        connected: c.connected,
                        frames_in: c.pub_frames_in,
                        video_frames: c.pub_video_frames,
                        screen_frames: c.pub_screen_frames,
                        audio_frames: c.pub_audio_frames,
                        unmatched_frames: c.pub_unmatched_frames,
                        bytes_in: c.pub_bytes_in,
                        gaps_in: c.pub_gaps_in,
                        rtcp_rr: c.rtcp_rr,
                        rtcp_twcc: c.rtcp_twcc,
                        rtcp_psfb_pli: c.rtcp_psfb_pli,
                        rtcp_psfb_fir: c.rtcp_psfb_fir,
                        rtcp_psfb_remb: c.rtcp_psfb_remb,
                        rtcp_other: c.rtcp_other,
                        pli_sent: c.pli_sent,
                    });
                }
                Role::Sub => {
                    s.subscribers += 1;
                    s.receiver_streams += c.routes.len();
                    s.high_streams += c.routes.iter().filter(|r| r.layer == Layer::High).count();
                    if c.degraded {
                        s.degraded_now += 1;
                    }
                    if self.cfg.budget_bps > 0 && c.budget_bps > self.cfg.budget_bps {
                        s.subs_over_budget += 1;
                    }
                    s.per_sub.push(SubStat {
                        id: c.id,
                        label: c.label.clone(),
                        connected: c.connected,
                        streams: c.routes.len(),
                        high_streams: c.routes.iter().filter(|r| r.layer == Layer::High).count(),
                        recv_frames: c.routes.iter().map(|r| r.recv_frames).sum(),
                        recv_bytes: c.routes.iter().map(|r| r.recv_bytes).sum(),
                        recv_gaps: c.routes.iter().map(|r| r.recv_gaps).sum(),
                        sent_frames: c.routes.iter().map(|r| r.sent_frames).sum(),
                        stalls: c.routes.iter().map(|r| r.stalls).sum(),
                        sent_audio: c.sent_audio,
                        switches: c.routes.iter().map(|r| r.switches).sum(),
                        bwe_bps: c.bwe_bps,
                        egress_bps: c.egress_bps,
                        budget_bps: c.budget_bps,
                        bwe_events: c.bwe_events,
                        degraded: c.degraded,
                        demotions: c.demotions,
                        promotions: c.promotions,
                        cap_drops: c.cap_drops,
                        screen_sent_frames: c.routes.iter().map(|r| r.screen_sent_frames).sum(),
                        screen_stalls: c.routes.iter().map(|r| r.screen_stalls).sum(),
                    });
                }
            }
        }
        s
    }
}

/// True for an H.264 access unit that carries a keyframe. str0m reports this
/// directly; the NAL sniff is a fallback for other codecs.
fn is_keyframe(d: &MediaData) -> bool {
    match &d.codec_extra {
        CodecExtra::H264(e) => e.is_keyframe,
        _ => looks_like_keyframe(&d.data),
    }
}

pub fn looks_like_keyframe(d: &[u8]) -> bool {
    fn nal(b: u8) -> u8 {
        b & 0x1f
    }
    if d.len() < 4 {
        return false;
    }
    if d[0] == 0 && d[1] == 0 && d[2] == 0 && d[3] == 1 {
        return d.len() > 4 && matches!(nal(d[4]), 7 | 5);
    }
    if d[0] == 0 && d[1] == 0 && d[2] == 1 {
        return d.len() > 3 && matches!(nal(d[3]), 7 | 5);
    }
    let len = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as usize;
    if len > 0 && len <= d.len().saturating_sub(4) {
        return matches!(nal(d[4]), 7 | 5);
    }
    matches!(nal(d[0]), 7 | 5)
}

/// Deterministic ranking, so two runs with the same inputs are comparable.
fn rank_key(pub_id: u64, epoch: u64, sub_id: u64) -> u64 {
    let mut x = pub_id
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(epoch.wrapping_mul(0xBF58_476D_1CE4_E5B9))
        .wrapping_add(sub_id.wrapping_mul(0x94D0_49BB_1331_11EB));
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    x
}

pub fn proc_kb(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1).map(|v| v.to_string()))
        })
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub fn cpu_ticks() -> u64 {
    // utime + stime in USER_HZ (100 on Linux/x86_64), where this runs.
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0;
    };
    let Some(rest) = s.rsplit(')').next() else {
        return 0;
    };
    let f: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = f.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = f.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    utime + stime
}

// ---------------------------------------------------------------------------
// Product API: the media thread as a service, driven over channels.
//
// The signalling adapter (openroom-http) never touches the socket or the `Sfu`;
// it sends jobs and reads stats. This is the seam ADR-0010's shards plug
// into: more shards = more job consumers, same interface.
// ---------------------------------------------------------------------------

/// A request for the media thread.
pub enum MediaJob {
    /// Accept a browser's SDP offer. `label` identifies the participant
    /// (one label = one media session); `wanted` names the publisher labels
    /// the subscriber will receive, in m-line order.
    Accept {
        offer: SdpOffer,
        role: Role,
        label: String,
        wanted: Vec<String>,
        /// The kind of each of the offer's `m=video` sections, in the offer's
        /// own order. Empty means the camera-only shape.
        video_kinds: Vec<VideoKind>,
        /// The room the session belongs to (the offer handler's room id).
        /// Data-channel fan-out is scoped to it. Empty on the legacy
        /// accept paths.
        room: String,
        reply: tokio::sync::oneshot::Sender<Result<SdpAnswer, String>>,
    },
    /// Disconnect every session carrying `label` (a participant left the
    /// room). ICE teardown happens on the media thread.
    Drop { label: String },
    /// Disconnect one role's sessions for `label` (publisher transport
    /// reconnect: same seat, new socket, subscriber leg untouched).
    DropRole { label: String, role: Role },
    /// Host-mute enforcement at the media plane: drop (or release) the audio
    /// of publisher `label`, regardless of client cooperation.
    GateAudio { label: String, muted: bool },
    /// Camera gate at the media plane: drop (or accept) publisher `label`'s
    /// camera keyframe requests. A camera the room reports off is not asked.
    VideoGate { label: String, disabled: bool },
    /// Screen authorization at the media plane: authorize (or revoke)
    /// forwarding of publisher `label`'s screen video, which also starts (or
    /// stops) the room's screen-annotation share. Nobody is authorized
    /// until the room says so.
    ScreenGate { label: String, sharing: bool },
    /// Force one subscriber's layer (`to`), as `apply_policy` would but on
    /// demand: the drill/gate path that swaps a real Chrome encoder
    /// mid-stream and watches the PLI round-trip.
    Switch {
        sub_label: String,
        to: Layer,
        reply: tokio::sync::oneshot::Sender<Result<usize, String>>,
    },
    /// Fan one server-authored breakout frame (`0x50`..`0x54`) out on `or-rel`
    /// to every named room in the meeting tree.
    BreakoutBroadcast { rooms: Vec<String>, bytes: Vec<u8> },
}

/// Handle to the running media thread.
#[derive(Clone)]
pub struct MediaHandle {
    jobs: std::sync::mpsc::Sender<MediaJob>,
    stats: Arc<Mutex<Stats>>,
}

#[cfg(test)]
impl MediaHandle {
    /// A clone of the stats handle. The media thread holds the only other
    /// strong reference to it, so a test can watch the count fall as the thread
    /// exits and prove the thread ended.
    fn stats_arc(&self) -> Arc<Mutex<Stats>> {
        Arc::clone(&self.stats)
    }
}

impl MediaHandle {
    pub async fn accept(
        &self,
        offer: SdpOffer,
        role: Role,
        label: String,
        wanted: Vec<String>,
    ) -> Result<SdpAnswer, String> {
        self.accept_kinds(offer, role, label, wanted, Vec::new(), "")
            .await
    }

    /// The same exchange as [`Self::accept`], carrying the offer's `m=video`
    /// kinds so the SFU can bind a screen m-line to its own route slot, and
    /// the participant's `room` so data-channel fan-out can be scoped to
    /// it (a reaction never crosses a room boundary).
    pub async fn accept_kinds(
        &self,
        offer: SdpOffer,
        role: Role,
        label: String,
        wanted: Vec<String>,
        video_kinds: Vec<VideoKind>,
        room: &str,
    ) -> Result<SdpAnswer, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs
            .send(MediaJob::Accept {
                offer,
                role,
                label,
                wanted,
                video_kinds,
                room: room.to_string(),
                reply: tx,
            })
            .map_err(|_| "media thread gone".to_string())?;
        rx.await
            .map_err(|_| "media thread dropped the job".to_string())?
    }

    /// The same exchange for a caller with no async runtime — the desktop
    /// client is blocking by design (ADR-0023), and its tests drive this
    /// directly.
    ///
    /// Panics if called from inside a tokio runtime, which is tokio's own rule
    /// for `blocking_recv`; the HTTP layer therefore uses [`Self::accept`].
    pub fn accept_blocking(
        &self,
        offer: SdpOffer,
        role: Role,
        label: String,
        wanted: Vec<String>,
    ) -> Result<SdpAnswer, String> {
        self.accept_blocking_kinds(offer, role, label, wanted, Vec::new())
    }

    /// The blocking counterpart of [`Self::accept_kinds`].
    pub fn accept_blocking_kinds(
        &self,
        offer: SdpOffer,
        role: Role,
        label: String,
        wanted: Vec<String>,
        video_kinds: Vec<VideoKind>,
    ) -> Result<SdpAnswer, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs
            .send(MediaJob::Accept {
                offer,
                role,
                label,
                wanted,
                video_kinds,
                // The blocking legacy shape carries no room: room-scoped
                // fan-out applies only to sessions accepted with one.
                room: String::new(),
                reply: tx,
            })
            .map_err(|_| "media thread gone".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "media thread dropped the job".to_string())?
    }

    pub fn drop_label(&self, label: &str) {
        let _ = self.jobs.send(MediaJob::Drop {
            label: label.to_string(),
        });
    }

    /// Disconnect one role's sessions for `label`: the publisher reconnected
    /// its transport while its subscriber leg stayed up.
    pub fn drop_role(&self, label: &str, role: Role) {
        let _ = self.jobs.send(MediaJob::DropRole {
            label: label.to_string(),
            role,
        });
    }

    /// Host-mute enforcement: gate (or release) the audio of publisher
    /// `label` at the media plane. Fire-and-forget, like [`Self::drop_label`].
    pub fn set_audio_muted(&self, label: &str, muted: bool) {
        let _ = self.jobs.send(MediaJob::GateAudio {
            label: label.to_string(),
            muted,
        });
    }

    /// Camera gate: drop (or accept) publisher `label`'s camera keyframe
    /// requests at the media plane. Fire-and-forget, like
    /// [`Self::set_audio_muted`].
    pub fn set_video_disabled(&self, label: &str, disabled: bool) {
        let _ = self.jobs.send(MediaJob::VideoGate {
            label: label.to_string(),
            disabled,
        });
    }

    /// Screen authorization: authorize (or revoke) forwarding of publisher
    /// `label`'s screen video -- and start/stop the room's annotation share --
    /// at the media plane. Fire-and-forget, like [`Self::set_audio_muted`].
    pub fn set_screen_sharing(&self, label: &str, sharing: bool) {
        let _ = self.jobs.send(MediaJob::ScreenGate {
            label: label.to_string(),
            sharing,
        });
    }

    /// Force one subscriber's layer on demand (host action / drill gate).
    /// Returns how many routes changed; an error means nothing changed
    /// (unknown subscriber, or it was already on that layer).
    pub async fn force_layer(&self, sub_label: &str, to: Layer) -> Result<usize, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs
            .send(MediaJob::Switch {
                sub_label: sub_label.to_string(),
                to,
                reply: tx,
            })
            .map_err(|_| "media thread gone".to_string())?;
        rx.await
            .map_err(|_| "media thread dropped the job".to_string())?
    }

    /// Fan a server-authored breakout frame out over the reliable channel to
    /// every room named (fire-and-forget, like the other media jobs).
    pub fn broadcast_reliable(&self, rooms: &[String], bytes: &[u8]) {
        let _ = self.jobs.send(MediaJob::BreakoutBroadcast {
            rooms: rooms.to_vec(),
            bytes: bytes.to_vec(),
        });
    }

    /// Latest stats snapshot (cheap clone, updated by the media thread).
    pub fn stats(&self) -> Stats {
        self.stats.lock().unwrap().clone()
    }
}

/// Bind the media socket and start the media thread. Returns the handle the
/// HTTP layer uses. `advertise` is the address put into SDP answers — on this
/// WSL2 dev setup, the WSL eth0 address (see docs/adr/0011, second-device
/// notes); in production, the server's public address.
pub fn spawn(advertise: SocketAddr, port: u16, cfg: Config) -> std::io::Result<MediaHandle> {
    spawn_multi(vec![advertise], port, cfg)
}

/// Like [`spawn`], but advertises several host candidates, most-preferred
/// first. A LAN deployment lists the LAN IP and `127.0.0.1` so a phone and a
/// same-machine browser each get an address they can reach. An empty list is
/// refused: an answer with no candidate can never connect.
pub fn spawn_multi(
    advertises: Vec<SocketAddr>,
    port: u16,
    cfg: Config,
) -> std::io::Result<MediaHandle> {
    if advertises.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "at least one advertise address is required",
        ));
    }
    // Large socket buffers: without them the limit is the kernel's 200 KB
    // default, not the SFU (S5, socket-drops).
    let s = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    s.set_reuse_address(true)?;
    s.set_recv_buffer_size(8 * 1024 * 1024)?;
    s.set_send_buffer_size(8 * 1024 * 1024)?;
    s.bind(&SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port).into())?;
    let sock = Arc::new(std::net::UdpSocket::from(s));

    let sfu = Sfu::new(sock.clone(), advertises, cfg);
    let stats: Arc<Mutex<Stats>> = Arc::new(Mutex::new(Stats::default()));
    let (tx, rx) = std::sync::mpsc::channel::<MediaJob>();

    let stats_thread = stats.clone();
    std::thread::Builder::new()
        .name("media".into())
        // The default 2 MiB stack is not enough for a worst-case DTLS
        // receive burst: the strengthened regression test (8 in-flight
        // 32 KiB chunks, the full MAX_CREDITS_PER_TRANSFER = 8 credit
        // window) overflows it in WSL, while 4 MiB passes. 8 MiB gives 2x
        // headroom over the measured requirement and covers deeper stacks
        // on Windows.
        .stack_size(8 * 1024 * 1024)
        .spawn(move || media_loop(sock, sfu, rx, stats_thread))?;

    Ok(MediaHandle { jobs: tx, stats })
}

fn media_loop(
    sock: Arc<std::net::UdpSocket>,
    mut sfu: Sfu,
    jobs: std::sync::mpsc::Receiver<MediaJob>,
    stats: Arc<Mutex<Stats>>,
) {
    let mut buf = vec![0u8; 2048];
    let mut next_wake = Instant::now();
    let mut last_stats = Instant::now();
    let mut last_audio_log = Instant::now();
    loop {
        // Drain the job queue, then leave once every `MediaHandle` clone is
        // gone: the owner shut the media plane down, so this thread ends and
        // releases its socket instead of running on as an orphan that keeps
        // sending to peers that have gone away.
        loop {
            let job = match jobs.try_recv() {
                Ok(job) => job,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            };
            match job {
                MediaJob::Accept {
                    offer,
                    role,
                    label,
                    wanted,
                    video_kinds,
                    room,
                    reply,
                } => {
                    let res = sfu
                        .accept_offer_kinds(offer, role, label, wanted, &video_kinds, &room)
                        .map(|(_, answer)| answer);
                    if let Err(e) = &res {
                        tracing::warn!("accept_offer failed: {e}");
                    }
                    let _ = reply.send(res);
                }
                MediaJob::Drop { label } => {
                    sfu.drop_label(&label);
                }
                MediaJob::DropRole { label, role } => {
                    sfu.drop_role(&label, role);
                }
                MediaJob::GateAudio { label, muted } => {
                    sfu.gate_audio(&label, muted);
                }
                MediaJob::VideoGate { label, disabled } => {
                    sfu.set_video_disabled(&label, disabled);
                }
                MediaJob::ScreenGate { label, sharing } => {
                    sfu.set_screen_allowed(&label, sharing);
                }
                MediaJob::BreakoutBroadcast { rooms, bytes } => {
                    sfu.broadcast_breakout(&rooms, &bytes);
                }
                MediaJob::Switch {
                    sub_label,
                    to,
                    reply,
                } => {
                    let _ = reply.send(sfu.force_layer(&sub_label, to));
                }
            }
        }

        // Block for the next datagram (or the deadline) on the first read, then
        // drain only what the socket already holds. A fixed batch window made
        // every fan-out wait for it, and that wait was the receive-to-send
        // residence the probe measures; draining without blocking forwards a
        // burst in one pass and returns to the idle wait immediately.
        let wait = next_wake
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(2))
            .max(Duration::from_micros(100));
        let _ = sock.set_read_timeout(Some(wait));

        let mut got = 0usize;
        // Every poll_all in this outer iteration is timed into this one sum:
        // note_loop is called once per iteration, so counting only the final
        // poll would under-report poll_avg_us and let send_share (send time
        // over poll time) exceed 1.
        let mut poll_ns = 0u64;
        if let Ok((n, src)) = sock.recv_from(&mut buf) {
            sfu.handle_datagram(&buf[..n], src);
            got += 1;
            // Bounded drain: a flood must not starve timers or the HTTP queue,
            // and the *time* bound below keeps the poll cadence from following
            // the packet rate.
            let _ = sock.set_nonblocking(true);
            let batch_deadline = Instant::now() + Duration::from_millis(2);
            while got < 512 {
                match sock.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        sfu.handle_datagram(&buf[..n], src);
                        got += 1;
                        // The DTLS record queue holds only 30 records and is
                        // drained by poll_output, which otherwise runs once
                        // per batch: a single 32 KiB SCTP message (~30
                        // records) already fills the 30-record queue, so a
                        // long batch can overflow it. Polling every 16
                        // datagrams keeps the queue far from the cap without
                        // paying a poll per packet.
                        if got.is_multiple_of(16) {
                            let t = Instant::now();
                            next_wake = next_wake.min(sfu.poll_all());
                            poll_ns += t.elapsed().as_nanos() as u64;
                        }
                        if got.is_multiple_of(32) && Instant::now() >= batch_deadline {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = sock.set_nonblocking(false);
        }

        if got > 0 || Instant::now() >= next_wake {
            let t = Instant::now();
            next_wake = sfu.poll_all();
            poll_ns += t.elapsed().as_nanos() as u64;
            sfu.note_loop(poll_ns, got);
        }

        if last_stats.elapsed() >= Duration::from_millis(500) {
            let snap = sfu.snapshot();
            // Once a minute, the SFU's own audio residence so a run can attribute
            // jitter without an authenticated HTTP call.
            if last_audio_log.elapsed() >= Duration::from_secs(60) && snap.audio_res_n > 0 {
                tracing::info!(
                    audio_res_n = snap.audio_res_n,
                    p50_us = snap.audio_res_p50_us,
                    p95_us = snap.audio_res_p95_us,
                    p99_us = snap.audio_res_p99_us,
                    max_us = snap.audio_res_max_us,
                    handoff_p50_us = snap.audio_handoff_p50_us,
                    handoff_p95_us = snap.audio_handoff_p95_us,
                    handoff_max_us = snap.audio_handoff_max_us,
                    "sfu audio residence (udp receive to send turn)"
                );
                last_audio_log = Instant::now();
            }
            *stats.lock().unwrap() = snap;
            last_stats = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::media::{Direction, MediaKind};

    /// An `Sfu` on a bound-but-silent loopback socket. `accept_offer` never
    /// touches the socket, so the binding tests below are deterministic where
    /// the UDP integration tests are at the mercy of timing.
    fn new_sfu() -> Sfu {
        str0m::crypto::from_feature_flags().install_process_default();
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind loopback");
        let addr = sock.local_addr().expect("local");
        Sfu::new(Arc::new(sock), vec![addr], Config::default())
    }

    /// `is_bad_datagram` accepts exactly the two variants `handle_input` raises
    /// for one received datagram (`Dtls`, `Packet`) and rejects session-level
    /// errors. `Net` is excluded because the `DatagramRecv` conversion drops an
    /// unparseable datagram before `handle_input` ever sees it.
    #[test]
    fn a_bad_datagram_is_scoped_to_the_datagram() {
        use str0m::error::{DtlsError, IceError, NetError, PacketError, RtcError, SctpError};

        let dtls = RtcError::Dtls(DtlsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "corrupt record",
        )));
        let packet = RtcError::Packet(
            Mid::from("v"),
            str0m::media::Pt::from(96u8),
            PacketError::ErrShortPacket,
        );
        assert!(
            is_bad_datagram(&dtls),
            "a corrupt DTLS record is one packet"
        );
        assert!(
            is_bad_datagram(&packet),
            "an undecodable payload is one packet"
        );

        assert!(!is_bad_datagram(&RtcError::RemoteSdp("x".into())));
        assert!(!is_bad_datagram(&RtcError::Ice(IceError::BadCandidate(
            "x".into()
        ))));
        assert!(!is_bad_datagram(&RtcError::Sctp(
            SctpError::WriteBeforeEstablished
        )));
        assert!(!is_bad_datagram(&RtcError::Net(NetError::Io(
            std::io::Error::new(std::io::ErrorKind::InvalidData, "unparseable")
        ))));
    }

    /// Dropping the last `MediaHandle` ends the media thread and releases its
    /// socket. The thread's only reference to shared state besides the `Sfu` is
    /// its clone of the stats `Arc`, so watching that count fall to one (the
    /// probe) proves the thread returned instead of draining forever.
    #[test]
    fn dropping_the_last_handle_ends_the_media_thread() {
        str0m::crypto::from_feature_flags().install_process_default();
        let advertise: SocketAddr = "127.0.0.1:0".parse().expect("addr");
        let handle = spawn(advertise, 0, Config::default()).expect("spawn media thread");
        let stats = handle.stats_arc();
        assert!(
            Arc::strong_count(&stats) > 1,
            "the live thread must hold a stats clone"
        );

        drop(handle);

        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&stats) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            Arc::strong_count(&stats),
            1,
            "the media thread did not end after the last handle dropped"
        );
    }

    #[test]
    fn audio_residence_percentiles_are_nearest_rank() {
        assert_eq!(pct_us(&[], 0.5), 0.0);
        // 1..=100 us: p50 -> index 50 -> 51 us, p95 -> index 94 -> 95 us,
        // p99 -> index 98 -> 99 us, max -> 100 us.
        let ns: Vec<u64> = (1..=100).map(|us| us * 1000).collect();
        assert_eq!(pct_us(&ns, 0.50), 51.0);
        assert_eq!(pct_us(&ns, 0.95), 95.0);
        assert_eq!(pct_us(&ns, 0.99), 99.0);
        assert_eq!(pct_us(&ns, 1.0), 100.0);
    }

    /// The audio-tuning defaults the send-latency work documents: a 3-packet
    /// reorder window and a 60 ms playout-delay cap.
    #[test]
    fn the_audio_tuning_defaults_are_the_documented_ones() {
        let cfg = Config::default();
        assert_eq!(cfg.reordering_audio, 3);
        assert_eq!(cfg.audio_playout_delay_ms, Some(60));
    }

    /// A later sweep pass folds its counters into the running total, and the
    /// commit caps the residence sample set so a long run cannot grow it
    /// without bound. This is the accounting the same-pass forwarding added.
    #[test]
    fn a_pass_is_absorbed_and_the_residence_set_is_capped_on_commit() {
        let mut total = Sweep {
            dg_out: 3,
            transmits: 5,
            ..Sweep::default()
        };
        total.absorb(Sweep {
            dg_out: 4,
            transmits: 6,
            audio_res: vec![10, 20],
            ..Sweep::default()
        });
        assert_eq!((total.dg_out, total.transmits), (7, 11));
        assert_eq!(total.audio_res, vec![10, 20]);

        let mut sfu = new_sfu();
        let mut full = Sweep {
            audio_res: vec![1u64; AUDIO_RES_CAP + 5],
            ..Sweep::default()
        };
        full.dg_out = 9;
        full.commit(&mut sfu);
        assert_eq!(sfu.audio_res_ns.len(), AUDIO_RES_CAP);
        assert_eq!(sfu.audio_res_dropped, 5);
        assert_eq!(sfu.datagrams_out, 9);
    }

    /// Audio that must go out in a pass is forwarded before video from the same
    /// pass. Regression for the residence probe's before-fix numbers: a video
    /// burst ahead of the audio unit pushed it tens of ms late in the
    /// subscriber's send queue.
    #[test]
    fn audio_is_forwarded_before_video_in_a_shared_pass() {
        let audio_mid = Mid::from("a0");
        let video_mid = Mid::from("v0");
        let pub_audio: HashMap<u64, Mid> = [(7u64, audio_mid)].into_iter().collect();

        // A mixed pass for one publisher, video first as the network delivered
        // it, plus a second publisher's video that must stay behind both.
        let mut inbox: Vec<(u64, Mid)> = vec![(7, video_mid), (9, video_mid), (7, audio_mid)];
        inbox.sort_by_key(|(from, mid)| is_video(*from, *mid, &pub_audio));

        assert_eq!(inbox[0].1, audio_mid, "audio was not forwarded first");
        assert_eq!(inbox[0].0, 7);
        // The two video units keep their relative order (the sort is stable).
        assert_eq!(inbox[1].0, 7);
        assert_eq!(inbox[2].0, 9);
    }

    /// An offer with `video` video and `audio` audio m-lines — all video first,
    /// then all audio, the shape both the client's `Subscriber` and a browser
    /// send.
    fn offer(video: usize, audio: usize, dir: Direction) -> SdpOffer {
        let mut rtc = Rtc::builder().build();
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        rtc.add_local_candidate(Candidate::host(addr, "udp").expect("host candidate"));
        let mut change = rtc.sdp_api();
        for _ in 0..video {
            change.add_media(MediaKind::Video, dir, None, None, None);
        }
        for _ in 0..audio {
            change.add_media(MediaKind::Audio, dir, None, None, None);
        }
        change.apply().expect("offer changes").0
    }

    fn accept_pub(sfu: &mut Sfu, label: &str) -> u64 {
        sfu.accept_offer(
            offer(1, 1, Direction::SendRecv),
            Role::Pub,
            label.to_string(),
            Vec::new(),
        )
        .expect("publisher accepted")
        .0
    }

    /// The fan-out target rule: only a publisher leg is ever written, the
    /// first one in client order, and a subscriber leg never is however many
    /// channels it opened. The integration test covers the wire; this pins
    /// the rule itself without a network.
    #[test]
    fn fanout_targets_only_the_first_publisher_leg() {
        let legs = |v: &[(usize, Role, bool)]| pub_leg(v.iter().copied());
        // A publisher leg with the channel open is the target.
        assert_eq!(legs(&[(0, Role::Pub, true)]), Some(0));
        // A subscriber leg with the channel open is not.
        assert_eq!(legs(&[(0, Role::Sub, true)]), None);
        // A publisher leg without the channel is skipped.
        assert_eq!(legs(&[(0, Role::Pub, false), (1, Role::Sub, true)]), None);
        // The first publisher leg in client order wins.
        assert_eq!(
            legs(&[
                (0, Role::Sub, true),
                (1, Role::Pub, true),
                (2, Role::Pub, true)
            ]),
            Some(1)
        );
        assert_eq!(
            legs(&[
                (0, Role::Pub, false),
                (1, Role::Sub, true),
                (2, Role::Pub, true)
            ]),
            Some(2)
        );
        // No legs at all: nowhere to write.
        assert_eq!(legs(&[]), None);
    }

    /// The three tiers are the documented client-side ceilings, and the drop
    /// test is strict: at exactly the high-water mark a write is still
    /// allowed, one byte past it is dropped.
    #[test]
    fn sfu_high_water_thresholds_are_the_documented_tiers() {
        assert_eq!(sfu_high_water(DataChannelKind::Realtime), 128 * 1024);
        assert_eq!(sfu_high_water(DataChannelKind::Reliable), 2 * 1024 * 1024);
        assert_eq!(sfu_high_water(DataChannelKind::Files), 512 * 1024);
        for kind in [
            DataChannelKind::Realtime,
            DataChannelKind::Reliable,
            DataChannelKind::Files,
        ] {
            let hw = sfu_high_water(kind);
            assert!(
                !over_high_water(kind, hw),
                "a write at exactly the {kind:?} high-water mark must be allowed"
            );
            assert!(!over_high_water(kind, hw - 1));
            assert!(
                over_high_water(kind, hw + 1),
                "a write past the {kind:?} high-water mark must be dropped"
            );
        }
    }

    // --- the parser ---------------------------------------------------------

    /// Video and audio are split by kind and kept in file order, and the
    /// BUNDLE group line (which also carries mids) is not mistaken for a media
    /// section.
    #[test]
    fn offer_mids_splits_by_kind_in_offer_order() {
        let sdp = "v=0\r\n\
                   o=- 1 2 IN IP4 0.0.0.0\r\n\
                   s=-\r\n\
                   a=group:BUNDLE aaa bbb\r\n\
                   m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
                   a=mid:aaa\r\n\
                   m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
                   a=mid:bbb\r\n\
                   m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
                   a=mid:ccc\r\n";
        let (video, audio) = offer_mids(sdp).expect("well-formed");
        let names = |mids: &[Mid]| mids.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&video), vec!["aaa", "bbb"]);
        assert_eq!(names(&audio), vec!["ccc"]);
    }

    /// An offer's data channels sit in an `m=application` section. Its mid
    /// is skipped entirely: not bucketed into the previous section's kind
    /// (which would shift every later positional binding by one), and not
    /// an error. The media mids around it keep their own sections' kinds.
    #[test]
    fn offer_mids_skips_the_application_section() {
        let sdp = "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
                   a=mid:aaa\r\n\
                   m=application 9 DTLS/SCTP 5000\r\n\
                   a=mid:data\r\n\
                   m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
                   a=mid:ccc\r\n\
                   m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
                   a=mid:bbb\r\n";
        let (video, audio) = offer_mids(sdp).expect("an application section was refused");
        let names = |mids: &[Mid]| mids.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        assert_eq!(
            names(&video),
            vec!["aaa", "bbb"],
            "the application mid landed in the video bucket"
        );
        assert_eq!(names(&audio), vec!["ccc"]);
    }

    /// Each limit is refused, by name, rather than truncated or ignored.
    #[test]
    fn malformed_sdp_is_refused() {
        assert!(
            offer_mids("m=video 9 x\r\na=mid:\r\n").is_err(),
            "an empty mid was accepted"
        );
        assert!(
            offer_mids("m=video 9 x\r\na=mid:aaaaaaaaaaaaaaaaa\r\n").is_err(),
            "an over-long mid was accepted"
        );
        assert!(
            offer_mids("m=video 9 x\r\na=mid:z\r\nm=audio 9 x\r\na=mid:z\r\n").is_err(),
            "a duplicate mid was accepted"
        );
        assert!(
            offer_mids("a=mid:z\r\n").is_err(),
            "a mid with no m-line was accepted"
        );
        let long = format!("m=video 9 {}\r\n", "9".repeat(MAX_SDP_LINE));
        assert!(offer_mids(&long).is_err(), "an over-long line was accepted");
        let many = "m=video 9 x\r\n".repeat(MAX_MEDIA_SECTIONS + 1);
        assert!(
            offer_mids(&many).is_err(),
            "more sections than the cap were accepted"
        );
        let big = "v=0\r\n".to_string() + &"a=z\r\n".repeat(MAX_SDP_BYTES / 4);
        assert!(offer_mids(&big).is_err(), "an over-size SDP was accepted");
    }

    /// Deterministic pseudo-random text through the parser: it must return Ok
    /// or Err, never panic, and never hold more mids than the section cap. The
    /// alphabet includes newlines, colons and CR so multi-line structure is
    /// exercised, not just a single junk line.
    #[test]
    fn adversarial_sdp_never_panics() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        for _ in 0..4000 {
            let n = (next() % 300) as usize;
            let s: String = (0..n)
                .map(|_| match next() % 24 {
                    0 => '\n',
                    1 => ':',
                    2 => '\r',
                    _ => (b' ' + (next() % 95) as u8) as char,
                })
                .collect();
            if let Ok((v, a)) = offer_mids(&s) {
                assert!(
                    v.len() + a.len() <= MAX_MEDIA_SECTIONS,
                    "parser held more mids than the section cap"
                );
            }
        }
    }

    // --- the binding --------------------------------------------------------

    /// The subscriber asks for two publishers in the reverse of the order they
    /// registered; each route must carry the name and the offer mid of the
    /// list position, not of registration.
    #[test]
    fn routes_follow_the_offer_order_not_the_registration_order() {
        let mut sfu = new_sfu();
        let p1 = accept_pub(&mut sfu, "p1");
        let p2 = accept_pub(&mut sfu, "p2");
        assert_ne!(p1, p2);

        let wanted = vec!["p2".to_string(), "p1".to_string()];
        let off = offer(2, 2, Direction::RecvOnly);
        let (vmids, amids) = offer_mids(&off.to_sdp_string()).expect("well-formed");
        sfu.accept_offer(off, Role::Sub, "sub".to_string(), wanted)
            .expect("subscriber accepted");
        // In production `poll_all` refreshes the label map at the top of every
        // pass; the test drives `accept_offer` directly, so it does it here.
        sfu.refresh_pub_ids();

        let sub = sfu.clients.iter().find(|c| c.label == "sub").expect("sub");
        assert_eq!(sub.routes.len(), 2);
        assert_eq!(sub.routes[0].pub_label, "p2");
        assert_eq!(sub.routes[0].pub_id, p2);
        assert_eq!(sub.routes[0].camera_mid, vmids[0]);
        assert_eq!(sub.routes[0].audio_mid, Some(amids[0]));
        assert_eq!(sub.routes[1].pub_label, "p1");
        assert_eq!(sub.routes[1].pub_id, p1);
        assert_eq!(sub.routes[1].camera_mid, vmids[1]);
        assert_eq!(sub.routes[1].audio_mid, Some(amids[1]));
    }

    /// Fewer video sections, more video sections, and a wrong audio count are
    /// all refused, and nothing is registered.
    #[test]
    fn an_offer_with_the_wrong_number_of_media_sections_is_refused() {
        let mut sfu = new_sfu();
        let two = || vec!["a".to_string(), "b".to_string()];

        for (video, audio, needle) in [(1, 1, "video"), (3, 3, "video"), (2, 1, "audio")] {
            let err = sfu
                .accept_offer(
                    offer(video, audio, Direction::RecvOnly),
                    Role::Sub,
                    "s".to_string(),
                    two(),
                )
                .expect_err("a mismatched offer was accepted");
            assert!(
                err.contains(needle),
                "wrong refusal for {video}v/{audio}a: {err}"
            );
        }
        assert_eq!(
            sfu.client_count(),
            0,
            "a refused offer left a session behind"
        );
    }

    /// A publisher named in the offer but not yet registered binds to the 0
    /// sentinel and is re-resolved by label when it joins.
    #[test]
    fn a_publisher_that_joins_after_the_offer_binds_when_it_arrives() {
        let mut sfu = new_sfu();
        sfu.accept_offer(
            offer(1, 1, Direction::RecvOnly),
            Role::Sub,
            "s".to_string(),
            vec!["late".to_string()],
        )
        .expect("subscriber accepted");

        {
            let sub = sfu.clients.iter().find(|c| c.label == "s").expect("sub");
            assert_eq!(sub.routes.len(), 1);
            assert_eq!(sub.routes[0].pub_label, "late");
            assert_eq!(sub.routes[0].pub_id, 0, "no publisher yet: the 0 sentinel");
        }

        let late = accept_pub(&mut sfu, "late");
        sfu.refresh_pub_ids();
        let sub = sfu.clients.iter().find(|c| c.label == "s").expect("sub");
        assert_eq!(sub.routes[0].pub_id, late);
    }

    /// The retry cadence must not be spent while a route is still the `0`
    /// sentinel: the relay would be dropped in `forward_all`, so marking the
    /// clock then would swallow the first decisive PLI for 300 ms.
    #[test]
    fn a_keyframe_retry_is_not_spent_while_the_route_is_unbound() {
        let mut sfu = new_sfu();
        sfu.accept_offer(
            offer(1, 1, Direction::RecvOnly),
            Role::Sub,
            "s".to_string(),
            vec!["late".to_string()],
        )
        .expect("subscriber accepted");

        // The route starts waiting (`Route::new`) and unbound.
        sfu.retry_keyframes(Instant::now());
        {
            let sub = sfu.clients.iter().find(|c| c.label == "s").expect("sub");
            assert_eq!(sub.routes[0].pub_id, 0, "expected the 0 sentinel");
            assert_eq!(
                sub.routes[0].kf_requested_at, None,
                "the retry clock was spent with no publisher to ask"
            );
        }

        // Once the publisher joins and the route binds, the retry fires at once.
        let late = accept_pub(&mut sfu, "late");
        sfu.refresh_pub_ids();
        sfu.retry_keyframes(Instant::now());
        let sub = sfu.clients.iter().find(|c| c.label == "s").expect("sub");
        assert_eq!(sub.routes[0].pub_id, late);
        assert!(
            sub.routes[0].kf_requested_at.is_some(),
            "a bound, waiting route was never asked for a keyframe"
        );
    }

    /// A publisher whose camera the room reports off must not be retried for a
    /// keyframe. The regression: the camera-off publisher looks idle, so
    /// `retry_keyframes` cannot tell it from a publisher that has not started
    /// encoding, and asks it every 300 ms — one PLI per tick, forever, because
    /// nothing is produced to clear the subscriber's still-waiting route. The
    /// gate holds the request and leaves the clock untouched, so the first
    /// demand goes out the moment the gate is cleared.
    #[test]
    fn an_off_camera_is_not_retried_for_a_keyframe_until_the_gate_is_cleared() {
        let mut sfu = new_sfu();
        let p1 = accept_pub(&mut sfu, "p1");
        sfu.accept_offer(
            offer(1, 1, Direction::RecvOnly),
            Role::Sub,
            "s".to_string(),
            vec!["p1".to_string()],
        )
        .expect("subscriber accepted");
        sfu.refresh_pub_ids();
        let asked = |sfu: &Sfu| {
            sfu.clients
                .iter()
                .find(|c| c.label == "s")
                .expect("sub")
                .routes[0]
                .kf_requested_at
        };

        // Gated: two ticks, the second well past the 300 ms re-ask cadence,
        // must leave the retry clock untouched.
        sfu.set_video_disabled("p1", true);
        let t0 = Instant::now();
        sfu.retry_keyframes(t0);
        sfu.retry_keyframes(t0 + Duration::from_millis(700));
        let sub = sfu.clients.iter().find(|c| c.label == "s").expect("sub");
        assert_eq!(sub.routes[0].pub_id, p1, "the route never bound");
        assert!(sub.routes[0].waiting_kf, "the route was not waiting");
        assert_eq!(
            asked(&sfu),
            None,
            "the retry clock was spent on a camera the room reports off"
        );

        // Cleared (the camera came back): the still-waiting route is asked at
        // once. That the un-gated tick fires is what makes the assertion above
        // the gate at work, not a route that never wanted a keyframe.
        sfu.set_video_disabled("p1", false);
        sfu.retry_keyframes(t0);
        assert_eq!(
            asked(&sfu),
            Some(t0),
            "clearing the gate did not resume the camera keyframe request"
        );
    }

    /// A screen keyframe is an order of magnitude larger than a camera's, so the
    /// screen's re-ask cadence must wait for one to fit on the wire. Step 6E
    /// measured screen access units reaching 732 KB — 0.98 s at the 6 Mbit/s
    /// ceiling, up to 1.16 s observed — so the camera's 300 ms re-ask turns a
    /// large keyframe into a stacked storm, because the publisher answers each
    /// request with a fresh IDR that queues behind the last on its pacer.
    #[test]
    fn a_screen_keyframe_is_not_re_asked_inside_one_keyframes_transmit() {
        let mut sfu = new_sfu();
        accept_pub(&mut sfu, "p1");
        let kinds = [VideoKind::Camera, VideoKind::Screen];
        sfu.accept_offer_kinds(
            offer(2, 1, Direction::RecvOnly),
            Role::Sub,
            "s".to_string(),
            vec!["p1".to_string()],
            &kinds,
            "",
        )
        .expect("screen-shape subscriber accepted");
        sfu.refresh_pub_ids();
        // The presenter may forward screen RTP; the route still waits on its
        // first screen keyframe, which is the default (`Route::new`).
        sfu.set_screen_allowed("p1", true);

        let asked = |sfu: &Sfu| {
            sfu.clients
                .iter()
                .find(|c| c.label == "s")
                .expect("sub")
                .routes[0]
                .screen_kf_requested_at
        };

        // The first ask is due immediately, so a late joiner is not delayed.
        let t0 = Instant::now() + Duration::from_millis(10);
        sfu.retry_keyframes(t0);
        assert_eq!(asked(&sfu), Some(t0), "the first screen ask was not made");

        // A camera would have re-asked by now (300 ms); the screen must not.
        sfu.retry_keyframes(t0 + Duration::from_millis(300));
        assert_eq!(
            asked(&sfu),
            Some(t0),
            "a second screen keyframe was asked for before the first could reach the wire"
        );

        // Past the largest keyframe's transmit time, the retry is spent again.
        let t1 = t0 + SCREEN_KF_HOLD;
        sfu.retry_keyframes(t1);
        assert_eq!(
            asked(&sfu),
            Some(t1),
            "the screen keyframe was never re-asked after the hold"
        );
    }

    #[test]
    fn the_screen_budget_is_sized_for_a_steady_1080p30_share() {
        // Step 6B dropped the share from 60 fps to 30 fps and halved the
        // ceiling, so the reserved egress must follow: a budget sized for a
        // 12 Mbit/s 60 fps stream would size the estimate for a stream the
        // encoder no longer produces.
        assert_eq!(super::Config::default().screen_bps, 6_000_000);
    }

    /// Cameras are ranked normally until the presenter's screen is actually
    /// being delivered; from then on every camera is held at the low layer and
    /// the share is counted in the subscriber's budget. This is the
    /// native-client shape a share collapsed on: two 1280x720 cameras beside
    /// the screen made it skip most screen access units, and its per-GOP PLIs
    /// pushed the sender's `balanced` encoder down a resolution ladder while the
    /// path estimate never moved.
    #[test]
    fn a_delivered_screen_holds_the_cameras_low() {
        let mut sfu = new_sfu();
        accept_pub(&mut sfu, "p1");
        accept_pub(&mut sfu, "p2");

        // Both rids live, as they are after a warm-up: the ranker may promote.
        // `pub_camera` is what `apply_policy` tests before it trusts
        // `pub_rid_last` at all, so the fake publisher has to look bound.
        let mark_live = |sfu: &mut Sfu, at: Instant| {
            for c in sfu.clients.iter_mut().filter(|c| c.role == Role::Pub) {
                if c.pub_camera.is_none() {
                    c.pub_camera = Some(Mid::from("v0"));
                }
                c.pub_rid_last.insert(Layer::Low.rid(), at);
                c.pub_rid_last.insert(Layer::High.rid(), at);
            }
        };

        // The screen shape: Camera then Screen for each participant.
        let kinds = [
            VideoKind::Camera,
            VideoKind::Screen,
            VideoKind::Camera,
            VideoKind::Screen,
        ];
        sfu.accept_offer_kinds(
            offer(4, 2, Direction::RecvOnly),
            Role::Sub,
            "s".to_string(),
            vec!["p1".to_string(), "p2".to_string()],
            &kinds,
            "",
        )
        .expect("screen-shape subscriber accepted");
        sfu.refresh_pub_ids();

        let layers = |sfu: &Sfu| {
            sfu.clients
                .iter()
                .find(|c| c.label == "s")
                .expect("sub")
                .routes
                .iter()
                .map(|r| r.layer)
                .collect::<Vec<_>>()
        };

        // Authorized but not yet delivered (the route is still gated on its
        // first screen keyframe): the camera policy is untouched.
        let t0 = Instant::now() + Duration::from_millis(10);
        mark_live(&mut sfu, t0);
        sfu.set_screen_allowed("p1", true);
        sfu.apply_policy(t0);
        assert_eq!(
            layers(&sfu),
            vec![Layer::High, Layer::High],
            "an authorized share that has not delivered a frame demoted the cameras"
        );

        // The presenter's first screen frame has been forwarded.
        {
            let sub = sfu
                .clients
                .iter_mut()
                .find(|c| c.label == "s")
                .expect("sub");
            assert_eq!(sub.routes[0].pub_label, "p1");
            sub.routes[0].screen_waiting_kf = false;
        }
        let t1 = t0 + Duration::from_secs(6);
        mark_live(&mut sfu, t1);
        sfu.apply_policy(t1);
        assert_eq!(
            layers(&sfu),
            vec![Layer::Low, Layer::Low],
            "a delivered screen left a camera promoted beside it"
        );
        let cfg = Config::default();
        let sub = sfu.clients.iter().find(|c| c.label == "s").expect("sub");
        assert_eq!(
            sub.budget_bps,
            2 * cfg.low_bps + 2 * cfg.audio_bps + cfg.screen_bps,
            "the budget did not reserve the share it is sending"
        );

        // Revoked (the share stopped): the next tick promotes the cameras again.
        sfu.set_screen_allowed("p1", false);
        let t2 = t1 + Duration::from_secs(6);
        mark_live(&mut sfu, t2);
        sfu.apply_policy(t2);
        assert_eq!(
            layers(&sfu),
            vec![Layer::High, Layer::High],
            "cameras stayed low after the share ended"
        );
        let sub = sfu.clients.iter().find(|c| c.label == "s").expect("sub");
        assert_eq!(
            sub.budget_bps,
            2 * cfg.high_bps + 2 * cfg.audio_bps,
            "a stopped share was still counted in the budget"
        );
    }

    /// The presenter's own subscriber session is held low too. A publisher is
    /// never one of its own `publishers`, so it has no route carrying the
    /// screen m-line and the route test above cannot see it. It runs the 1080p
    /// encode as well as the decode, so a promoted camera beside its own share
    /// costs it more than it costs a viewer.
    #[test]
    fn the_presenters_own_subscriber_session_holds_the_cameras_low() {
        let mut sfu = new_sfu();
        // p1 shares: one camera and one screen m-line.
        sfu.accept_offer_kinds(
            offer(2, 1, Direction::SendRecv),
            Role::Pub,
            "p1".to_string(),
            Vec::new(),
            &[VideoKind::Camera, VideoKind::Screen],
            "",
        )
        .expect("presenter accepted");
        accept_pub(&mut sfu, "p2");

        // The same participant's subscriber session, asking for the other
        // participant only -- its own label is never in its publisher list.
        sfu.accept_offer_kinds(
            offer(2, 1, Direction::RecvOnly),
            Role::Sub,
            "p1".to_string(),
            vec!["p2".to_string()],
            &[VideoKind::Camera, VideoKind::Screen],
            "",
        )
        .expect("the presenter's subscriber accepted");
        sfu.refresh_pub_ids();

        let mark_live = |sfu: &mut Sfu, at: Instant| {
            for c in sfu.clients.iter_mut().filter(|c| c.role == Role::Pub) {
                if c.pub_camera.is_none() {
                    c.pub_camera = Some(Mid::from("v0"));
                }
                c.pub_rid_last.insert(Layer::Low.rid(), at);
                c.pub_rid_last.insert(Layer::High.rid(), at);
            }
        };
        let layer = |sfu: &Sfu| {
            sfu.clients
                .iter()
                .find(|c| c.label == "p1" && c.role == Role::Sub)
                .expect("presenter's subscriber")
                .routes[0]
                .layer
        };

        // Authorized, but its pub half has not put a screen frame on the wire
        // yet: no share is being delivered, so the cameras rank as usual.
        let t0 = Instant::now() + Duration::from_millis(10);
        mark_live(&mut sfu, t0);
        sfu.set_screen_allowed("p1", true);
        sfu.apply_policy(t0);
        assert_eq!(
            layer(&sfu),
            Layer::High,
            "a share that has sent no screen frame demoted the presenter's cameras"
        );

        // The first screen frame arrives on p1's pub session. Its subscriber
        // half must now hold the remote camera low (it has no screen route, so
        // the share is not added to its budget).
        {
            let p1 = sfu
                .clients
                .iter_mut()
                .find(|c| c.label == "p1" && c.role == Role::Pub)
                .expect("presenter");
            p1.pub_screen_frames = 1;
        }
        let t1 = t0 + Duration::from_secs(6);
        mark_live(&mut sfu, t1);
        sfu.apply_policy(t1);
        assert_eq!(
            layer(&sfu),
            Layer::Low,
            "the presenter decoded a remote camera beside its own share"
        );
        let cfg = Config::default();
        let sub = sfu
            .clients
            .iter()
            .find(|c| c.label == "p1" && c.role == Role::Sub)
            .expect("presenter's subscriber");
        assert_eq!(
            sub.budget_bps,
            cfg.low_bps + cfg.audio_bps,
            "the presenter's own session reserved screen bits it has no route for"
        );

        // The share stops: the presenter's cameras rank normally again.
        sfu.set_screen_allowed("p1", false);
        let t2 = t1 + Duration::from_secs(6);
        mark_live(&mut sfu, t2);
        sfu.apply_policy(t2);
        assert_eq!(
            layer(&sfu),
            Layer::High,
            "the presenter's cameras stayed low after its share ended"
        );
    }

    // Accepted gaps: this pins the pure helper only. The poll_all clamp
    // wiring (fresh stamp in, last_now stored back, tick fed to sweep) is
    // NOT pinned by an_accepted_session_timeout_is_anchored_at_a_real_now
    // below -- that test drives poll_output directly and pins the
    // build_rtc prime, never poll_all. The clamp is a defensive no-op
    // under a monotonic Instant (both sites pass fresh now()), so the
    // wiring gap is accepted rather than papered over.
    #[test]
    fn monotonic_next_passes_in_order_stamps_and_clamps_regressions() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(5);
        assert_eq!(
            monotonic_next(t0, t1),
            t1,
            "an in-order stamp passes through"
        );
        assert_eq!(
            monotonic_next(t1, t0),
            t1,
            "a regressed stamp returns the previous"
        );
        assert_eq!(monotonic_next(t0, t0), t0, "equal stamps pass through");
    }

    /// Regression (Track C): a freshly accepted session's first
    /// Output::Timeout must be anchored at a real now. build_rtc primes
    /// the Rtc with a real Timeout before accept_offer, so str0m's
    /// last_now is that prime. Unprimed, Rtc::new leaves
    /// last_now = already_happened() (str0m BEGINNING: the first-ever
    /// prime minus 3600s) and the reported timeout is minutes-to-an-hour
    /// old, so this assertion fails by construction on the unprimed code.
    /// Existing tests that drive poll_all after accept keep working: the
    /// prime is a Timeout feed like any other, and feeding again is
    /// idempotent.
    #[test]
    fn an_accepted_session_timeout_is_anchored_at_a_real_now() {
        let mut sfu = new_sfu();
        accept_pub(&mut sfu, "primed");
        let client = sfu
            .clients
            .iter_mut()
            .find(|c| c.label == "primed")
            .expect("publisher");
        let mut timeout = None;
        for _ in 0..128 {
            match client.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    timeout = Some(t);
                    break;
                }
                Ok(_) => continue,
                Err(e) => panic!("poll_output after accept failed: {e:?}"),
            }
        }
        let t = timeout.expect("accepted session never reported a timeout");
        assert!(
            t > Instant::now() - Duration::from_secs(2),
            "first timeout {t:?} is anchored at the already_happened origin, not the build-time prime"
        );
    }

    // --- screen annotation wiring -------------------------------------------

    fn ann(sfu: &Sfu) -> &AnnotationRoomState {
        sfu.annotations.get("").expect("annotation state")
    }

    #[test]
    fn screen_authorization_starts_once_and_revocation_stops_the_annotation_share() {
        let mut sfu = new_sfu();
        accept_pub(&mut sfu, "p1");
        sfu.set_screen_allowed("p1", true);
        assert!(ann(&sfu).active);
        assert_eq!(ann(&sfu).presenter_label, "p1");
        assert_eq!(
            ann(&sfu).presenter_id,
            sender_id_for_participant("p1"),
            "the presenter id is the SFU-stamped participant id"
        );
        assert_eq!(ann(&sfu).host_id, 0, "the media plane knows no host");
        let session = ann(&sfu).share_session;
        assert_ne!(session, 0);

        // A repeated authorization is the same share: no new session.
        sfu.set_screen_allowed("p1", true);
        assert_eq!(ann(&sfu).share_session, session);

        sfu.set_screen_allowed("p1", false);
        assert!(!ann(&sfu).active);
        assert_eq!(ann(&sfu).share_session, 0);
        assert!(!sfu.screen_allowed.contains("p1"));
    }

    #[test]
    fn a_publisher_transport_reconnect_does_not_revoke_the_share() {
        let mut sfu = new_sfu();
        accept_pub(&mut sfu, "p1");
        sfu.set_screen_allowed("p1", true);
        let session = ann(&sfu).share_session;
        sfu.drop_role("p1", Role::Pub);
        assert!(
            sfu.screen_allowed.contains("p1"),
            "a reconnect is not a revocation"
        );
        assert!(ann(&sfu).active, "a reconnect must not stop the share");
        assert_eq!(ann(&sfu).share_session, session);
    }

    #[test]
    fn leaving_the_room_stops_the_share_at_once() {
        let mut sfu = new_sfu();
        accept_pub(&mut sfu, "p1");
        sfu.set_screen_allowed("p1", true);
        sfu.drop_label("p1");
        assert!(!ann(&sfu).active);
        assert_eq!(ann(&sfu).share_session, 0);
    }

    #[test]
    fn reap_clears_a_departed_presenters_screen_gate_and_share() {
        let mut sfu = new_sfu();
        let id = accept_pub(&mut sfu, "p1");
        sfu.set_screen_allowed("p1", true);
        // The ICE death the reap pass handles: the last leg of the label.
        for c in sfu.clients.iter_mut().filter(|c| c.id == id) {
            c.rtc.disconnect();
        }
        sfu.reap();
        assert!(sfu.clients.is_empty());
        assert!(
            sfu.screen_allowed.is_empty(),
            "a departed presenter's screen gate entry is stale"
        );
        assert!(
            sfu.annotations.is_empty(),
            "an empty room keeps no annotation state"
        );
    }

    /// The start broadcast races the presenter's re-published leg: the screen
    /// renegotiation recreates it, so its `or-rel` channel is often not open
    /// yet when `set_screen_allowed` fans the state out, and the presenter
    /// misses it. The join drain must therefore unicast the state frame to
    /// that leg independently of the shared snapshot bucket -- which an
    /// earlier join charge may already have spent.
    ///
    /// What this pins: the leg selection and the exact frame of the
    /// bucket-independent state unicast, with the bucket provably spent and
    /// provably untouched by it. The SCTP write itself cannot be opened
    /// without a peer in this harness, so wire delivery is the enforcement
    /// tests' job; the drain's call order is `ann_send_state` before the
    /// bucket check (see `forward_all`).
    #[test]
    fn a_presenter_joining_after_the_start_broadcast_still_gets_the_annotation_state() {
        let mut sfu = new_sfu();
        let id = accept_pub(&mut sfu, "p1");
        // The share starts while the presenter leg has no or-rel channel:
        // the fan-out reaches nobody, exactly the live race.
        sfu.set_screen_allowed("p1", true);
        let session = ann(&sfu).share_session;
        let idx = sfu
            .clients
            .iter()
            .position(|c| c.id == id)
            .expect("pub leg");
        assert!(sfu.clients[idx].channels.rel.is_none());
        assert_eq!(
            sfu.ann_state_target("", "p1"),
            None,
            "no leg to unicast on yet"
        );

        // The bucket is already spent by an earlier join's snapshot charge
        // (1 token per 2 s, burst 1).
        let now = Instant::now();
        let spent_once = sfu
            .wb_limiters
            .entry("p1".to_string())
            .or_default()
            .allow_snapshot(now);
        assert!(spent_once);
        assert!(
            !sfu.wb_limiters
                .entry("p1".to_string())
                .or_default()
                .allow_snapshot(now)
        );

        // The re-published leg opens or-rel: the wb_join drain would run now.
        let cid = sfu.clients[idx]
            .rtc
            .direct_api()
            .create_data_channel(str0m::channel::ChannelConfig::default());
        sfu.clients[idx]
            .channels
            .set(DataChannelKind::Reliable, cid);

        // Independent of the spent bucket, the state frame has a target...
        let (target, bytes) = sfu.ann_state_target("", "p1").expect("state target");
        assert_eq!(target, idx);
        assert_eq!(
            openroom_proto::canvas::decode(DataChannelKind::Reliable, &bytes),
            Ok(CanvasMsg::AnnotationStateBroadcast {
                active: true,
                share_session: session,
                presenter_id: sender_id_for_participant("p1"),
                allow_viewers_annotate: false,
                revision: ann(&sfu).revision,
            })
        );
        // ...and the unicast path neither needs nor spends the bucket.
        sfu.ann_send_state("", "p1");
        assert!(
            !sfu.wb_limiters
                .get_mut("p1")
                .expect("limiters")
                .allow_snapshot(now),
            "the state unicast must not spend the snapshot bucket"
        );

        // The mirror race at Stop Share: the presenter's leg is renegotiated
        // there too, so the retained stopped state must be unicast the same
        // way. Session 0 with active=false is idempotent -- it just resets
        // the layer -- so a duplicate is harmless.
        sfu.set_screen_allowed("p1", false);
        assert!(!ann(&sfu).active);
        let (target, bytes) = sfu
            .ann_state_target("", "p1")
            .expect("stopped state target");
        assert_eq!(target, idx);
        assert_eq!(
            openroom_proto::canvas::decode(DataChannelKind::Reliable, &bytes),
            Ok(CanvasMsg::AnnotationStateBroadcast {
                active: false,
                share_session: 0,
                presenter_id: 0,
                allow_viewers_annotate: false,
                revision: ann(&sfu).revision,
            })
        );
        // A room that never had an annotation entry still has nothing to send.
        assert_eq!(sfu.ann_state_target("never-had-a-share", "p1"), None);
    }

    // --- file transfer wiring ----------------------------------------------

    /// An offer from a client reaches the room catalog and is counted. No
    /// channel is open in this harness, so nothing is written to the wire;
    /// the catalog side is what this pins.
    #[test]
    fn a_file_offer_is_catalogued_and_counted() {
        let mut sfu = new_sfu();
        let id = accept_pub(&mut sfu, "p1");
        let bytes = openroom_proto::files::encode_file_offer_send(
            0,
            1024,
            openroom_proto::files::FILE_CHUNK_SIZE,
            [7; 32],
            "a.txt",
            "text/plain",
        );
        sfu.handle_data_channel(id, "p1", "", DataChannelKind::Reliable, &bytes, 0);
        assert_eq!(sfu.ft_offers, 1);
        assert_eq!(
            sfu.file_catalogs.get("").map(FileRoomCatalog::offer_count),
            Some(1)
        );
    }

    /// The broadcast variants are server-only: a client sending one is a
    /// spoof attempt, counted and dropped, exactly like a canvas broadcast.
    #[test]
    fn a_client_file_broadcast_is_a_spoof() {
        let mut sfu = new_sfu();
        let id = accept_pub(&mut sfu, "p1");
        let bytes = openroom_proto::files::encode_file_offer_broadcast(
            1,
            2,
            1024,
            openroom_proto::files::FILE_CHUNK_SIZE,
            [0; 32],
            "a.txt",
            "",
        );
        sfu.handle_data_channel(id, "p1", "", DataChannelKind::Reliable, &bytes, 0);
        assert_eq!(sfu.wb_rejected_spoof, 1);
        assert_eq!(sfu.ft_offers, 0);
    }

    /// A chunk whose triple matches no registered transfer is dropped and
    /// counted -- never relayed -- even when its sender is a real peer.
    #[test]
    fn a_chunk_for_an_unregistered_transfer_is_dropped_never_relayed() {
        let mut sfu = new_sfu();
        let id = accept_pub(&mut sfu, "p1");
        let bytes = openroom_proto::files::encode_file_chunk(50, 9, 0, false, &[1, 2, 3]);
        sfu.handle_data_channel(id, "p1", "", DataChannelKind::Files, &bytes, 0);
        assert_eq!(sfu.ft_unauthorized_chunks_dropped, 1);
        assert_eq!(sfu.ft_chunks_relayed, 0);
        assert_eq!(sfu.ft_bytes_relayed, 0);
    }
}
