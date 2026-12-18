//! The receive session: this client as a str0m *subscriber*, against the SFU.
//!
//! The shape is the one the S5 spike proved and the browser client already uses:
//! one session per participant, per direction. This module is the receiving one.
//! It offers one `recvonly` video m-line per participant it wants to watch, plus
//! one `recvonly` audio m-line per participant, sends the offer through a
//! [`Signaller`] (the app owns HTTP; this crate does not), applies the answer and
//! then runs a plain blocking pump over a real UDP socket.
//!
//! Three things are deliberate:
//!
//! - **Blocking, not async.** The client has no async runtime by decision
//!   (ADR-0023); the media thread blocks in [`Subscriber::pump`] with a timeout
//!   and the UI thread never waits on it. One thread, one socket, no executor.
//! - **Order is meaning.** The answer's video m-lines are matched to the
//!   participant list positionally, which is why the same list travels in the
//!   offer (`OfferBody::wanted`) and is checked there rather than guessed.
//! - **The payload is opaque here.** This module moves access units; it does not
//!   know H.264 from Opus. Decoding is a separate, testable step (M2's next
//!   piece), so a transport bug cannot hide behind a decoder and a decode bug
//!   cannot look like packet loss.
//!
//! What it does not do: send. The publisher session is the other half of M2/M3
//! and its own module, because a sender has policy (layers, bitrate, keyframes)
//! that a receiver does not.
//!
//! Data channels belong to the publisher too: this session offers none, so the
//! answer it gets carries no application m-line and nothing here handles channel
//! events. The room's reactions (and the rest of the reliable traffic) ride the
//! publisher's three channels ([\`crate::publish::Sender\`]).

use std::collections::HashMap;
use std::fmt;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use openroom_proto::canvas::CanvasMsg;
use openroom_proto::datachannel::{
    DataChannelKind, DataChannelMsg, DecodeError, ReactionKind, decode,
};
use openroom_proto::files::FileMsg;
use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, Reliability};
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc};
// Re-exported because it is part of the [`Signaller`] trait's signature: an
// implementation in another crate (the app, an integration test) must name the
// same type the trait does, and reaching it through this module is what keeps
// the seam one type rather than two `openroom_proto` paths that could drift.
pub use openroom_proto::api::VideoKind;

/// Every data-channel kind a publisher session offers, in offer order. The three
/// channels ride one SCTP association (one application m-line); their labels
/// and shapes come from the proto contract ([`DataChannelKind`]), never
/// re-typed here, so client and SFU cannot drift into two vocabularies for
/// one channel.
pub const DATA_CHANNEL_KINDS: [DataChannelKind; 3] = [
    DataChannelKind::Realtime,
    DataChannelKind::Reliable,
    DataChannelKind::Files,
];

/// Outbound backpressure ceilings, per kind: a write is refused (returns
/// false) once the channel's buffered amount passes its ceiling, so a stuck
/// peer cannot grow this process's SCTP queue without bound. The realtime
/// channel is at-most-once state, so its ceiling is small; the reliable
/// channel carries reactions, and files may legitimately hold bulk.
pub const REALTIME_HIGH_WATER_BYTES: usize = 128 * 1024;
/// See [`REALTIME_HIGH_WATER_BYTES`].
pub const RELIABLE_HIGH_WATER_BYTES: usize = 2 * 1024 * 1024;
/// See [`REALTIME_HIGH_WATER_BYTES`].
pub const FILES_HIGH_WATER_BYTES: usize = 512 * 1024;

/// The outbound buffered-amount ceiling for one kind (see
/// [`REALTIME_HIGH_WATER_BYTES`]).
pub fn channel_high_water(kind: DataChannelKind) -> usize {
    match kind {
        DataChannelKind::Realtime => REALTIME_HIGH_WATER_BYTES,
        DataChannelKind::Reliable => RELIABLE_HIGH_WATER_BYTES,
        DataChannelKind::Files => FILES_HIGH_WATER_BYTES,
    }
}

/// The str0m config for one kind, from the proto contract: label and
/// ordering verbatim, and the retransmit budget as MaxRetransmits when the
/// contract sets one (Some(0) for realtime) or plain reliable otherwise.
pub(crate) fn channel_config(kind: DataChannelKind) -> ChannelConfig {
    ChannelConfig {
        label: kind.label().to_string(),
        ordered: kind.ordered(),
        reliability: match kind.max_retransmits() {
            Some(retransmits) => Reliability::MaxRetransmits { retransmits },
            None => Reliability::Reliable,
        },
        ..Default::default()
    }
}

/// One data-channel happening, raised by the publisher session.
///
/// The publisher surfaces these through its pump events
/// ([`crate::publish::Event::Channel`]) and through
/// [`crate::publish::Sender::take_channel_events`]. The subscriber offers no
/// data channels at all (see the module docs), so the publisher is the only
/// session that produces them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelEvent {
    /// A channel opened (locally created before the offer, or remote-created
    /// under a known label): writes may now be attempted on it.
    Open { kind: DataChannelKind },
    /// A channel closed: its slot is cleared and writes refuse until a fresh
    /// open (a rebuild creates a fresh session, never recycles one).
    Close { kind: DataChannelKind },
    /// A reaction broadcast arrived on the reliable channel.
    ReactionReceived {
        sender_id: u64,
        kind: ReactionKind,
        seq: u32,
    },
    /// A canvas (whiteboard) message arrived: a decoded
    /// [`openroom_proto::canvas::CanvasMsg`] from either the realtime or the
    /// reliable channel, channel-checked by the canvas decoder. Carries a
    /// heap payload for stroke/text/snapshot messages, which is why this
    /// enum no longer derives `Copy`.
    Canvas(CanvasMsg),
    /// A file-transfer message arrived: a decoded
    /// [`openroom_proto::files::FileMsg`] from the reliable channel (offer,
    /// withdraw, pull start, ack, abort, complete) or the files channel (a
    /// chunk), channel-checked by the files decoder. Like `Canvas`, it can
    /// carry a heap payload (a chunk's data), so the enum stays non-`Copy`.
    Files(FileMsg),
}

/// Validate and translate one inbound payload: the size cap for its kind is
/// checked *before* either proto decode (an oversize payload is dropped
/// undecoded), and a valid non-broadcast datachannel message (a reaction
/// send arriving here, the two-byte resync request) is dropped. None is
/// every drop; there is no error to report for a peer's malformed bytes.
///
/// Dispatch order (publisher only — the subscriber offers no channels):
/// `datachannel::decode` first; on [`DecodeError::UnknownOpcode`] the
/// payload is handed to `canvas::decode(kind, payload)`, and if the canvas
/// decoder refuses too it goes to `files::decode(kind, payload)` (opcodes
/// `0x40..=0x4F`), forwarded as [`ChannelEvent::Files`]. The one shared
/// opcode `0x01` is the exception the canvas module documents: its
/// three-byte canvas form is refused by the datachannel decoder as a length
/// error, not an unknown opcode, so that exact shape (opcode `0x01`, three
/// bytes) also falls through to the canvas decoder. Every other datachannel
/// refusal stays a drop, and a canvas or files refusal (wrong channel
/// included) is a drop too. Canvas is tried before files on purpose: the
/// canvas decoder is the older contract and its accepted bytes must keep
/// meaning what they meant.
pub(crate) fn channel_event_for(kind: DataChannelKind, payload: &[u8]) -> Option<ChannelEvent> {
    if payload.len() > kind.max_inbound_payload() {
        return None;
    }
    match decode(kind, payload) {
        Ok(DataChannelMsg::ReactionBroadcast {
            kind: reaction,
            sender_id,
            seq,
        }) => Some(ChannelEvent::ReactionReceived {
            sender_id,
            kind: reaction,
            seq,
        }),
        Ok(_) => None,
        Err(DecodeError::UnknownOpcode(_)) => {
            canvas_event_for(kind, payload).or_else(|| files_event_for(kind, payload))
        }
        Err(DecodeError::BadLength { .. })
            if payload.get(1) == Some(&openroom_proto::canvas::OP_RESYNC_REQUEST)
                && payload.len() == 3 =>
        {
            canvas_event_for(kind, payload)
        }
        Err(_) => None,
    }
}

/// The canvas half of [`channel_event_for`]'s dispatch: decode on `kind`
/// (the canvas decoder itself checks the opcode's channel pairing) and
/// wrap a hit as [`ChannelEvent::Canvas`]; any refusal is a drop.
fn canvas_event_for(kind: DataChannelKind, payload: &[u8]) -> Option<ChannelEvent> {
    openroom_proto::canvas::decode(kind, payload)
        .ok()
        .map(ChannelEvent::Canvas)
}

/// The files half of [`channel_event_for`]'s dispatch, reached only after
/// both the datachannel and canvas decoders refused the payload: decode on
/// `kind` (the files decoder itself checks the opcode's channel pairing,
/// `0x40..=0x47` on `or-rel` and `0x48` on `or-files`) and wrap a hit as
/// [`ChannelEvent::Files`]; any refusal is a drop.
fn files_event_for(kind: DataChannelKind, payload: &[u8]) -> Option<ChannelEvent> {
    openroom_proto::files::decode(kind, payload)
        .ok()
        .map(ChannelEvent::Files)
}

/// How often one track may ask for a keyframe because of loss. The SFU throttles
/// the same request per route at 250 ms; asking faster only adds upstream work.
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(300);

/// How long ICE may stay `Disconnected` before the session is given up on.
///
/// str0m says that state "may trigger intermittently and resolve just as
/// spontaneously", so a single report is not a dead call: the socket is kept and
/// the caller is told. Past this window the session is ended — a reconnect is a
/// fresh offer, and pretending a dead one is alive only delays it.
pub(crate) const ICE_GRACE: Duration = Duration::from_secs(5);

/// Where the offer goes and the answer comes back from.
///
/// The app implements this with its typed HTTP client and the participant token;
/// tests implement it against a live SFU. Returning `serde_json::Value` keeps
/// str0m's SDP types on this side of the seam — `openroom-client-core` must not
/// depend on str0m (ADR-0023).
pub trait Signaller {
    /// Post this SDP offer for `wanted`, in that order, and return the server's
    /// answer unchanged. An `Err` is shown to the user, so it should be a
    /// sentence rather than a status code alone.
    ///
    /// `video_kinds` tags each `m=video` section of `sdp` in the offer's own
    /// order: one `Camera` per section for the shipped camera-only offer. An
    /// empty slice is sent as an absent field, the shape that predates screen
    /// share; the SFU does not read the tag yet.
    fn offer(
        &self,
        sdp: serde_json::Value,
        wanted: &[String],
        video_kinds: &[VideoKind],
    ) -> Result<serde_json::Value, String>;

    /// Any address on the server, port irrelevant: only the route matters.
    ///
    /// ICE needs a host candidate, and this client has no STUN to discover one,
    /// so the source address the kernel would use towards the server is the
    /// address to advertise. The HTTP endpoint's own host:port is enough — the
    /// route to a host does not depend on the port or the protocol. `None`
    /// means loopback, which is right for tests and for a same-machine dev
    /// stack, and wrong for a call between two machines.
    fn server(&self) -> Option<SocketAddr> {
        None
    }
}

/// Why a session could not start. Nothing here is retryable except by the
/// caller's own decision: a bind failure is the machine, an answer refusal is
/// the room.
#[derive(Debug)]
pub enum SessionError {
    /// The socket could not be bound or configured.
    Socket(std::io::Error),
    /// str0m refused our own candidate (a bad local address).
    Candidate(String),
    /// str0m refused the initial clock-prime Timeout fed right after
    /// build (see connect_inner).
    Clock(String),
    /// No participants were asked for; there is nothing to offer.
    NoPublishers,
    /// The SDP library produced an offer with no media in it.
    NoChanges,
    /// The offer could not be serialised into the wire's JSON.
    Encode(String),
    /// The signaller failed — the sentence it returned is the one to show.
    Signalling(String),
    /// The answer was not an SDP answer, or was one str0m refused.
    Answer(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socket(e) => write!(f, "media socket: {e}"),
            Self::Candidate(e) => write!(f, "local candidate: {e}"),
            Self::Clock(e) => write!(f, "cannot prime the media clock: {e}"),
            Self::NoPublishers => write!(f, "nobody to subscribe to"),
            Self::NoChanges => write!(f, "the offer contains no media"),
            Self::Encode(e) => write!(f, "cannot encode the offer: {e}"),
            Self::Signalling(e) => write!(f, "signalling: {e}"),
            Self::Answer(e) => write!(f, "the server's answer could not be applied: {e}"),
        }
    }
}

impl std::error::Error for SessionError {}

/// Video or audio. Audio carries no layers; video carries `q`/`h` rids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
}

/// One participant's slot: its label, whether its video is the camera or the
/// screen, and what actually arrived for it.
pub struct Slot {
    /// The participant ID the m-line was offered for.
    pub label: String,
    /// Whether this slot's video m-line carries the participant's camera or
    /// their screen. A screen is a second, independent H.264 stream, so it gets
    /// a slot — and therefore a decoder in the pipeline — of its own rather
    /// than sharing the camera's.
    pub content: VideoKind,
    pub stats: SlotStats,
    video: Mid,
}

/// Counters for one participant's stream. `gaps` counts discontinuities, which
/// on video is the only local evidence that a keyframe is due.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotStats {
    pub frames: u64,
    pub bytes: u64,
    pub gaps: u64,
    pub keyframe_requests: u64,
}

/// One received access unit, still encoded.
pub struct Media {
    /// Index into [`Subscriber::slots`].
    pub slot: usize,
    pub kind: Kind,
    /// `Some("q")` or `Some("h")` only if the sender signalled a rid for this
    /// stream. The SFU forwards one stream per subscription with no rid of its
    /// own, so against this server it is always `None`: the layer is chosen
    /// upstream and is not re-exposed on the wire.
    pub rid: Option<String>,
    /// Whether the access unit is a keyframe, as str0m parsed it. Audio always
    /// reports false: Opus has no keyframes.
    pub keyframe: bool,
    /// False when the sequence numbers had a hole before this unit.
    pub contiguous: bool,
    /// The first RTP sequence number in this unit, so a consumer can count what
    /// the hole cost rather than only that there was one. Audio uses it to bound
    /// concealment; video ignores it.
    pub seq: u64,
    /// The RTP timestamp: 90 kHz on video, 48 kHz on audio, per the payload.
    pub time: MediaTime,
    /// Arrival time of the first packet of this unit, str0m's clock.
    pub network_time: Instant,
    pub data: Vec<u8>,
}

/// What a pump produced.
pub enum Event {
    /// ICE and DTLS are up; media may flow.
    Connected,
    /// The session is over. The caller decides whether to re-offer.
    Disconnected,
    Media(Media),
}

/// The result of one pump.
pub struct Pump {
    pub events: Vec<Event>,
    /// The instant str0m next needs the loop, so the caller can sleep exactly
    /// that long instead of polling.
    pub next: Instant,
    /// False once the session has ended. Events still describe how it ended.
    pub alive: bool,
}

/// Cached transport statistics for one session leg, refreshed from str0m's
/// stats events (about once a second) and shared through an `Arc` so the
/// desktop feeder can poll it from the media loop while the pump thread owns
/// the session. Legs stay separate here; the desktop combines them. Fields a
/// leg structurally cannot produce stay `None` (a recvonly subscriber has no
/// TWCC send register, so its `rtt_ms` is honestly absent).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TransportStats {
    pub rtt_ms: Option<f32>,
    pub ingress_loss_fraction: Option<f32>,
    pub egress_loss_fraction: Option<f32>,
    pub packets_received: u64,
    pub packets_sent: u64,
    pub updated_at: Option<Instant>,
}

/// Sanitise a str0m RTT duration to milliseconds: only finite, non-negative
/// values survive.
pub(crate) fn sanitize_rtt_ms(rtt: Duration) -> Option<f32> {
    let ms = rtt.as_secs_f32() * 1000.0;
    if ms.is_finite() && ms >= 0.0 {
        Some(ms)
    } else {
        None
    }
}

/// Sanitise a loss fraction to the `0.0..=1.0` range: non-finite values
/// become unknown rather than clamped into a false reading.
pub(crate) fn sanitize_fraction(value: Option<f32>) -> Option<f32> {
    value.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0))
}

/// Latest per-(mid, rid) ingress figures: (sanitised loss, cumulative packets).
type IngressMediaMap = HashMap<(Mid, Option<String>), (Option<f32>, u64)>;

/// A subscriber session. One per participant: it holds one UDP socket, one str0m
/// instance and one slot per publisher it asked for.
pub struct Subscriber {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    slots: Vec<Slot>,
    camera: HashMap<Mid, usize>,
    screen: HashMap<Mid, usize>,
    audio: HashMap<Mid, usize>,
    /// Per-slot time after which another loss-driven keyframe request is worth
    /// sending. Indexed like `slots`.
    keyframe_due: Vec<Instant>,
    connected: bool,
    /// When ICE last said `Disconnected`, if it has not recovered since.
    disconnected_at: Option<Instant>,
    /// The shared transport-stats cache (see [`TransportStats`]). Written
    /// only on stats events (~1/s), read by holding the handle.
    transport: Arc<Mutex<TransportStats>>,
    /// Latest peer-level ingress loss fraction, kept so the cached value can
    /// fall back to the per-mid maximum when the peer figure is absent.
    peer_ingress_loss: Option<f32>,
    /// Latest per-(mid, rid) ingress figures: sanitised loss fraction and
    /// cumulative packets. Aggregation state for the shared cache, not part
    /// of it: the cache holds the recomputed maximum loss and packet sum.
    ingress_media: IngressMediaMap,
}

impl Subscriber {
    /// Offer `publishers` (in that order) as camera-only and complete the answer
    /// exchange.
    ///
    /// The order is the contract: the server answers one video m-line per entry
    /// in the same order, and [`Media::slot`] indexes this list. This is the
    /// shape that predates screen share;
    /// [`connect_with_screen`](Self::connect_with_screen) adds the screen
    /// m-lines.
    pub fn connect<S: Signaller + ?Sized>(
        publishers: &[String],
        signaller: &S,
    ) -> Result<Self, SessionError> {
        Self::connect_inner(publishers, signaller, false)
    }

    /// Offer `publishers` as a `[Camera, Screen]` pair each, then one audio
    /// m-line each, and complete the answer exchange.
    ///
    /// The SFU's screen shape requires exactly this order: the k-th
    /// participant's camera is the 2k-th video m-line and its screen the
    /// 2k+1-th, and every audio m-line follows the video ones (any other shape
    /// is refused rather than allowed to bind a stream to the wrong tile). Each
    /// screen gets a slot of its own, so a screen never overwrites a camera tile
    /// and the camera's simulcast (`q`/`h`) is untouched.
    pub fn connect_with_screen<S: Signaller + ?Sized>(
        publishers: &[String],
        signaller: &S,
    ) -> Result<Self, SessionError> {
        Self::connect_inner(publishers, signaller, true)
    }

    fn connect_inner<S: Signaller + ?Sized>(
        publishers: &[String],
        signaller: &S,
        want_screen: bool,
    ) -> Result<Self, SessionError> {
        if publishers.is_empty() {
            return Err(SessionError::NoPublishers);
        }

        let socket = bind_socket()?;
        let bound = socket.local_addr().map_err(SessionError::Socket)?;
        // The socket is bound to the wildcard so it accepts the server's
        // datagrams; the *candidate* has to name a concrete address or the SFU
        // has nowhere to send. Ask the kernel which address it would use to
        // reach the server — a connected UDP socket discovers that without a
        // packet on the wire.
        let advertise = SocketAddr::new(local_ip_for(signaller.server())?, bound.port());

        let mut rtc = Rtc::builder()
            .set_stats_interval(Some(Duration::from_secs(1)))
            .build();
        // Prime str0m's clock with a real Timeout before the candidate or
        // any SDP connect/init can race ahead of the pump's first tick
        // (pump feeds Timeout(now) too, but connect_inner reaches
        // accept_answer first). Rtc::new leaves last_now at str0m's
        // already_happened() BEGINNING origin; the first Timeout runs
        // init_time and anchors it at this real now, so SCTP/dimpl init
        // during connect never sees a backwards step. Defensive mirror
        // of the SFU's build-time prime. A refusal here is propagated
        // like the candidate error below rather than warned and
        // continued: continuing would hand the caller a session str0m
        // has already refused on its first input.
        rtc.handle_input(Input::Timeout(Instant::now()))
            .map_err(|e| SessionError::Clock(format!("{e:?}")))?;
        let candidate = Candidate::host(advertise, "udp")
            .map_err(|e| SessionError::Candidate(format!("{e:?}")))?;
        rtc.add_local_candidate(candidate);

        let mut change = rtc.sdp_api();
        let n = publishers.len();
        let mut video = Vec::with_capacity(if want_screen { 2 * n } else { n });
        let mut audio = Vec::with_capacity(n);
        // Video first, then audio, for every participant. With a screen each
        // participant contributes a `[Camera, Screen]` pair in that order; the
        // camera-only shape is one video m-line per participant. Either way the
        // SFU binds each route from the k-th participant's m-lines of this
        // offer, and the slot map below indexes the same order — so both ends
        // derive the same mapping without either reading the answer's SDP back.
        for _ in publishers {
            video.push(change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None));
            if want_screen {
                video.push(change.add_media(
                    MediaKind::Video,
                    Direction::RecvOnly,
                    None,
                    None,
                    None,
                ));
            }
        }
        for _ in publishers {
            audio.push(change.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None));
        }
        let (offer, pending) = change.apply().ok_or(SessionError::NoChanges)?;
        // One tag per `m=video` section, in the offer's own order: a `Camera`
        // each, or `[Camera, Screen]` per participant. The SFU reads this list
        // to bind the screen routes.
        let video_kinds = offer_video_kinds(n, want_screen);
        let answer = signaller
            .offer(
                serde_json::to_value(&offer).map_err(|e| SessionError::Encode(e.to_string()))?,
                publishers,
                &video_kinds,
            )
            .map_err(SessionError::Signalling)?;
        accept_answer(&mut rtc, pending, answer)?;

        // Slots: the first `n` are the participants' cameras (each carrying the
        // participant's audio too), the next `n` their screens, when the shape
        // carries them. A screen on its own slot means it can never be written
        // into a camera tile, and the camera slot's simulcast is untouched.
        let mut slots = Vec::with_capacity(if want_screen { 2 * n } else { n });
        let mut camera_map = HashMap::with_capacity(n);
        let mut screen_map = HashMap::with_capacity(n);
        let mut audio_map = HashMap::with_capacity(n);
        for (i, label) in publishers.iter().enumerate() {
            let camera_mid = video[camera_mline(i, want_screen)];
            camera_map.insert(camera_mid, camera_slot(i));
            audio_map.insert(audio[i], i);
            slots.push(Slot {
                label: label.clone(),
                content: VideoKind::Camera,
                stats: SlotStats::default(),
                video: camera_mid,
            });
        }
        if want_screen {
            for (i, label) in publishers.iter().enumerate() {
                let screen_mid = video[screen_mline(i)];
                screen_map.insert(screen_mid, screen_slot(i, n));
                slots.push(Slot {
                    label: label.clone(),
                    content: VideoKind::Screen,
                    stats: SlotStats::default(),
                    video: screen_mid,
                });
            }
        }

        Ok(Self {
            rtc,
            socket,
            local: advertise,
            slots,
            camera: camera_map,
            screen: screen_map,
            audio: audio_map,
            keyframe_due: vec![Instant::now(); if want_screen { 2 * n } else { n }],
            connected: false,
            disconnected_at: None,
            transport: Arc::new(Mutex::new(TransportStats::default())),
            peer_ingress_loss: None,
            ingress_media: HashMap::new(),
        })
    }

    /// The participants, in offer order. Also the index space of [`Media::slot`].
    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    /// The socket's local address, for a probe or a bug report.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// A handle to the shared transport-stats cache. Clone it before the
    /// subscriber moves into its pipeline; the cache keeps refreshing on
    /// stats events for as long as the session pumps.
    pub fn transport_stats_handle(&self) -> Arc<Mutex<TransportStats>> {
        Arc::clone(&self.transport)
    }

    /// Receive, advance the clock, and collect what str0m produced.
    ///
    /// Blocks up to `wait` for the first datagram, then drains whatever queued
    /// behind it — one `recv` per call would cap a 25-stream session at the poll
    /// rate. Media is handed over as it arrives, still encoded.
    pub fn pump(&mut self, wait: Duration) -> Pump {
        let mut events = Vec::new();
        let mut buf = [0u8; 2048];
        let mut burst = 0usize;

        let wait = wait.max(Duration::from_millis(1));
        if self.socket.set_read_timeout(Some(wait)).is_err() {
            return self.ended(events);
        }

        while let Ok((n, source)) = self.socket.recv_from(&mut buf) {
            if let Ok(contents) = buf[..n].try_into() {
                let input = Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.local,
                        contents,
                    },
                );
                if let Err(e) = self.rtc.handle_input(input)
                    && !crate::is_per_packet_error(&e)
                {
                    return self.ended(events);
                }
            }
            burst += 1;
            if burst == 1 {
                // Non-blocking for the rest of the burst, so a busy socket is
                // drained in one call and an idle one costs one wait.
                let _ = self.socket.set_nonblocking(true);
            }
            if burst >= 256 {
                break;
            }
        }
        if burst > 0 {
            let _ = self.socket.set_nonblocking(false);
        }

        let now = Instant::now();
        if self.rtc.handle_input(Input::Timeout(now)).is_err() {
            return self.ended(events);
        }
        // ICE may have been down for long enough that this is a dead call rather
        // than a blip; a re-offer is the caller's next step either way.
        if let Some(since) = self.disconnected_at
            && now.saturating_duration_since(since) > ICE_GRACE
        {
            return self.ended(events);
        }

        let next = loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => break t,
                Ok(Output::Transmit(t)) => {
                    // A failed send is a datagram lost on the wire, which is
                    // what ICE retransmission exists for; the session is not
                    // over because one write failed.
                    let _ = self.socket.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(event)) => {
                    if !self.on_rtc(event, &mut events) {
                        return self.ended(events);
                    }
                }
                Err(_) => return self.ended(events),
            }
        };

        Pump {
            events,
            next,
            alive: true,
        }
    }

    /// Ask one participant's publisher for a fresh keyframe.
    ///
    /// The local decoder needs this after a gap or a layer switch: the SFU gates
    /// a route on a keyframe and forwards nothing until one arrives.
    pub fn request_keyframe(&mut self, slot: usize) -> Result<(), String> {
        let Some(s) = self.slots.get_mut(slot) else {
            return Err(format!("no such slot: {slot}"));
        };
        let mid = s.video;
        let mut writer = self
            .rtc
            .writer(mid)
            .ok_or_else(|| format!("slot {slot} has no receiver yet"))?;
        writer
            .request_keyframe(None, KeyframeRequestKind::Pli)
            .map_err(|e| format!("cannot request a keyframe on slot {slot}: {e:?}"))?;
        s.stats.keyframe_requests += 1;
        Ok(())
    }

    /// Tear the session down. Idempotent.
    pub fn disconnect(&mut self) {
        self.rtc.disconnect();
        self.connected = false;
    }

    fn ended(&mut self, mut events: Vec<Event>) -> Pump {
        self.connected = false;
        events.push(Event::Disconnected);
        Pump {
            events,
            next: Instant::now(),
            alive: false,
        }
    }

    /// Translate one str0m event. Returns false when the session is over.
    fn on_rtc(&mut self, event: RtcEvent, out: &mut Vec<Event>) -> bool {
        match event {
            RtcEvent::Connected => {
                self.connected = true;
                self.disconnected_at = None;
                out.push(Event::Connected);
                true
            }
            RtcEvent::MediaData(data) => {
                self.media(data, out);
                true
            }
            // `Connected` is the event that says media may flow; this one says
            // the path is down. str0m can come back from it, so the socket stays
            // open and the caller is told the call is interrupted; `pump` ends
            // the session once `ICE_GRACE` has passed without a recovery.
            RtcEvent::IceConnectionStateChange(state) if state.is_disconnected() => {
                self.connected = false;
                self.disconnected_at = Some(Instant::now());
                out.push(Event::Disconnected);
                true
            }
            RtcEvent::IceConnectionStateChange(state) if state.is_connected() => {
                self.connected = true;
                self.disconnected_at = None;
                out.push(Event::Connected);
                true
            }
            // Stats events (~1/s): fold the figures into the shared cache
            // and hand nothing to the caller. The peer ingress fraction is
            // preferred; the per-mid maximum is the fallback. A poisoned
            // cache lock skips the write rather than ending the session.
            RtcEvent::PeerStats(stats) => {
                self.peer_ingress_loss = sanitize_fraction(stats.ingress_loss_fraction);
                let media_max = self
                    .ingress_media
                    .values()
                    .filter_map(|(loss, _)| *loss)
                    .reduce(f32::max);
                if let Ok(mut cache) = self.transport.lock() {
                    cache.rtt_ms = stats.rtt.and_then(sanitize_rtt_ms);
                    cache.ingress_loss_fraction = self.peer_ingress_loss.or(media_max);
                    cache.egress_loss_fraction = sanitize_fraction(stats.egress_loss_fraction);
                    cache.updated_at = Some(Instant::now());
                }
                true
            }
            RtcEvent::MediaIngressStats(stats) => {
                let rid_key = stats.rid.as_ref().map(|rid| {
                    let text: &str = rid;
                    text.to_string()
                });
                self.ingress_media.insert(
                    (stats.mid, rid_key),
                    (sanitize_fraction(stats.loss), stats.packets),
                );
                let media_max = self
                    .ingress_media
                    .values()
                    .filter_map(|(loss, _)| *loss)
                    .reduce(f32::max);
                let packets_received: u64 = self
                    .ingress_media
                    .values()
                    .map(|(_, packets)| *packets)
                    .sum();
                if let Ok(mut cache) = self.transport.lock() {
                    cache.ingress_loss_fraction = self.peer_ingress_loss.or(media_max);
                    cache.packets_received = packets_received;
                    cache.updated_at = Some(Instant::now());
                }
                true
            }
            _ => true,
        }
    }

    /// One access unit: find its slot, count it, and hand it over.
    fn media(&mut self, data: str0m::media::MediaData, out: &mut Vec<Event>) {
        let (slot, kind) = match self.camera.get(&data.mid) {
            Some(&slot) => (slot, Kind::Video),
            // A screen is video too: it decodes through the same `Kind::Video`
            // path, on its own slot's decoder, so it can never be written into a
            // camera tile. (Its slot index is a screen slot; see
            // [`screen_slot`].)
            None => match self.screen.get(&data.mid) {
                Some(&slot) => (slot, Kind::Video),
                None => match self.audio.get(&data.mid) {
                    Some(&slot) => (slot, Kind::Audio),
                    // A mid the answer added that we did not offer. str0m does
                    // not produce these for our own offer, so this is a bug, not
                    // a network condition; dropping it silently beats guessing a
                    // slot.
                    None => return,
                },
            },
        };

        let keyframe = data.is_keyframe();
        {
            let stats = &mut self.slots[slot].stats;
            stats.frames += 1;
            stats.bytes += data.data.len() as u64;
            if !data.contiguous {
                stats.gaps += 1;
            }
        }

        // Loss on video means the decoder has lost its reference and cannot use
        // anything but a keyframe, so ask now — throttled, because a burst of
        // losses would otherwise be a burst of PLIs. Audio is self-contained.
        if kind == Kind::Video && !data.contiguous {
            let now = data.network_time;
            if now >= self.keyframe_due[slot] {
                self.keyframe_due[slot] = now + KEYFRAME_INTERVAL;
                let _ = self.request_keyframe(slot);
            }
        }

        let rid = data.rid.map(|rid| {
            let s: &str = &rid;
            s.to_string()
        });
        out.push(Event::Media(Media {
            slot,
            kind,
            rid,
            keyframe,
            contiguous: data.contiguous,
            seq: **data.seq_range.start(),
            time: data.time,
            network_time: data.network_time,
            data: data.data,
        }));
    }
}

/// The offer's video m-line index for participant `i`'s camera: the `2i`-th
/// section in the screen shape, the `i`-th in the camera-only shape.
fn camera_mline(i: usize, want_screen: bool) -> usize {
    if want_screen { 2 * i } else { i }
}

/// The offer's video m-line index for participant `i`'s screen. Screen shape
/// only: the screen follows its camera as the `2i + 1`-th section.
fn screen_mline(i: usize) -> usize {
    2 * i + 1
}

/// The slot index for participant `i`'s camera: the first `publishers` slots, in
/// offer order.
fn camera_slot(i: usize) -> usize {
    i
}

/// The slot index for participant `i`'s screen: after every camera slot, so a
/// screen can never collide with (and overwrite) a camera tile.
fn screen_slot(i: usize, publishers: usize) -> usize {
    publishers + i
}

/// The `video_kinds` tags for an offer of `publishers` participants, in the
/// offer's own m-line order: one `Camera` each, or `[Camera, Screen]` per
/// participant when `want_screen`. The SFU binds its routes from this list, so a
/// wrong order would bind a screen to a camera's tile.
fn offer_video_kinds(publishers: usize, want_screen: bool) -> Vec<VideoKind> {
    let per = if want_screen { 2 } else { 1 };
    let mut kinds = Vec::with_capacity(publishers * per);
    for _ in 0..publishers {
        kinds.push(VideoKind::Camera);
        if want_screen {
            kinds.push(VideoKind::Screen);
        }
    }
    kinds
}

/// The address this machine would send from to reach `server`.
///
/// Connecting a UDP socket sends nothing; it only asks the kernel to resolve the
/// route, after which `local_addr` names the interface address that route uses.
/// That is the address the SFU must send to, and it is not knowable any other
/// way in a client with no STUN: "the machine's IP" is a guess that is wrong on
/// every machine with more than one interface.
///
/// `None` (the trait default) means loopback, which is correct for the tests and
/// for a single-machine dev stack.
pub(crate) fn local_ip_for(server: Option<SocketAddr>) -> Result<std::net::IpAddr, SessionError> {
    let Some(server) = server else {
        return Ok(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    };
    let probe = UdpSocket::bind("0.0.0.0:0").map_err(SessionError::Socket)?;
    probe.connect(server).map_err(SessionError::Socket)?;
    let addr = probe.local_addr().map_err(SessionError::Socket)?;
    Ok(addr.ip())
}

/// A UDP socket sized for a call, not for a control channel.
///
/// 4 MB of receive buffer is the same figure the S5 subscriber used: at 25
/// streams the kernel's 200 KB default is a fraction of one frame, and a dropped
/// datagram costs a retransmission at best and a visible tile at worst.
pub(crate) fn bind_socket() -> Result<UdpSocket, SessionError> {
    let s = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .map_err(SessionError::Socket)?;
    s.set_recv_buffer_size(4 * 1024 * 1024)
        .map_err(SessionError::Socket)?;
    s.set_send_buffer_size(1024 * 1024)
        .map_err(SessionError::Socket)?;
    s.bind(&"0.0.0.0:0".parse::<SocketAddr>().expect("literal").into())
        .map_err(SessionError::Socket)?;
    Ok(UdpSocket::from(s))
}

/// Apply the server's answer to the pending offer.
pub(crate) fn accept_answer(
    rtc: &mut Rtc,
    pending: SdpPendingOffer,
    answer: serde_json::Value,
) -> Result<(), SessionError> {
    let answer: SdpAnswer = serde_json::from_value(answer)
        .map_err(|e| SessionError::Answer(format!("not an SDP answer: {e}")))?;
    rtc.sdp_api()
        .accept_answer(pending, answer)
        .map_err(|e| SessionError::Answer(format!("{e:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A signaller that answers with whatever it was given, so the parts of
    /// `connect` that do not need a peer can be exercised.
    struct Echo(serde_json::Value);

    impl Signaller for Echo {
        fn offer(
            &self,
            _sdp: serde_json::Value,
            _wanted: &[String],
            _video_kinds: &[VideoKind],
        ) -> Result<serde_json::Value, String> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn no_publishers_is_refused_before_a_socket_is_opened() {
        let echo = Echo(serde_json::Value::Null);
        let err = Subscriber::connect(&[], &echo).err().expect("refused");
        assert!(matches!(err, SessionError::NoPublishers), "{err}");
    }

    #[test]
    fn an_answer_that_is_not_an_answer_is_named_as_such() {
        let echo = Echo(serde_json::json!({ "not": "an answer" }));
        let err = Subscriber::connect(&["p1".to_string()], &echo)
            .err()
            .expect("refused");
        assert!(matches!(err, SessionError::Answer(_)), "{err}");
    }

    #[test]
    fn a_camera_offer_tags_one_camera_per_participant() {
        // The shape that predates screen share is unchanged: one `Camera` per
        // wanted participant, so an existing camera-only deployment is not
        // offered a screen it never asked for.
        assert!(offer_video_kinds(0, false).is_empty());
        assert_eq!(
            offer_video_kinds(2, false),
            vec![VideoKind::Camera, VideoKind::Camera]
        );
    }

    #[test]
    fn a_screen_offer_tags_a_camera_screen_pair_per_participant() {
        // The SFU's screen shape: `[Camera, Screen]` per participant, in that
        // order. A misordered list would bind a screen to a camera's tile.
        assert_eq!(
            offer_video_kinds(2, true),
            vec![
                VideoKind::Camera,
                VideoKind::Screen,
                VideoKind::Camera,
                VideoKind::Screen,
            ]
        );
    }

    #[test]
    fn channel_configs_carry_the_contract_labels_and_shapes() {
        let rt = channel_config(DataChannelKind::Realtime);
        assert_eq!(rt.label, "or-rt");
        assert!(!rt.ordered);
        assert_eq!(
            rt.reliability,
            Reliability::MaxRetransmits { retransmits: 0 }
        );
        for kind in [DataChannelKind::Reliable, DataChannelKind::Files] {
            let config = channel_config(kind);
            assert_eq!(config.label, kind.label());
            assert!(config.ordered);
            assert_eq!(config.reliability, Reliability::Reliable);
        }
        // The ceilings the write path refuses past, per kind.
        assert_eq!(channel_high_water(DataChannelKind::Realtime), 128 * 1024);
        assert_eq!(
            channel_high_water(DataChannelKind::Reliable),
            2 * 1024 * 1024
        );
        assert_eq!(channel_high_water(DataChannelKind::Files), 512 * 1024);
    }

    #[test]
    fn inbound_validation_caps_size_before_decode_and_drops_non_broadcasts() {
        use openroom_proto::datachannel::{encode_reaction_broadcast, encode_reaction_send};
        // A broadcast round-trips to its event.
        let payload = encode_reaction_broadcast(ReactionKind::Heart, 42, 7);
        assert_eq!(
            channel_event_for(DataChannelKind::Reliable, &payload),
            Some(ChannelEvent::ReactionReceived {
                sender_id: 42,
                kind: ReactionKind::Heart,
                seq: 7,
            })
        );
        // A send-shaped or resync payload is valid but not ours to surface.
        assert_eq!(
            channel_event_for(
                DataChannelKind::Reliable,
                &encode_reaction_send(ReactionKind::Clap)
            ),
            None
        );
        // Malformed (bad version) and wrong-channel payloads drop silently.
        assert_eq!(
            channel_event_for(DataChannelKind::Reliable, &[9, 0x11, 1]),
            None
        );
        assert_eq!(channel_event_for(DataChannelKind::Realtime, &payload), None);
        // Oversize for the kind drops before decode, even shaped like a
        // broadcast: one byte past the realtime cap on the realtime kind.
        let mut oversize = payload.to_vec();
        oversize.resize(DataChannelKind::Realtime.max_inbound_payload() + 1, 0);
        assert_eq!(
            channel_event_for(DataChannelKind::Realtime, &oversize),
            None
        );
    }

    #[test]
    fn canvas_payloads_decode_through_the_unknown_opcode_fallthrough() {
        use openroom_proto::canvas::{
            CanvasMsg, CanvasObjectData, CanvasScope, StrokeStyle, encode_laser_broadcast,
            encode_object_commit_broadcast, encode_resync_request,
        };
        // A realtime canvas verb: the datachannel decoder refuses its opcode
        // as unknown, and the canvas decoder (channel-checked) takes it.
        let laser = encode_laser_broadcast(CanvasScope::Whiteboard { page: 0 }, 42, 9, 100, 200);
        assert_eq!(
            channel_event_for(DataChannelKind::Realtime, &laser),
            Some(ChannelEvent::Canvas(CanvasMsg::LaserBroadcast {
                scope: CanvasScope::Whiteboard { page: 0 },
                sender_id: 42,
                seq: 9,
                x: 100,
                y: 200,
            }))
        );
        // The same bytes on the reliable channel are a canvas wrong-channel
        // refusal, hence a drop — never a misrouted event.
        assert_eq!(channel_event_for(DataChannelKind::Reliable, &laser), None);
        // A reliable canvas broadcast round-trips whole, payload included.
        let data = CanvasObjectData::Arrow {
            style: StrokeStyle {
                color_rgba: 0x1122_3344,
                width_bp: 100,
            },
            start: openroom_proto::canvas::NormPoint { x: 1, y: 2 },
            end: openroom_proto::canvas::NormPoint { x: 3, y: 4 },
        };
        let commit = encode_object_commit_broadcast(
            CanvasScope::Whiteboard { page: 1 },
            77,
            5,
            12,
            34,
            &data,
        );
        assert_eq!(
            channel_event_for(DataChannelKind::Reliable, &commit),
            Some(ChannelEvent::Canvas(CanvasMsg::ObjectCommitBroadcast {
                scope: CanvasScope::Whiteboard { page: 1 },
                author: 77,
                local_seq: 5,
                z_order: 12,
                revision: 34,
                data: data.clone(),
            }))
        );
        // The shared opcode's three-byte canvas form also falls through (the
        // datachannel decoder refuses it on length, not on opcode) and is
        // distinct from the two-byte datachannel resync it drops above.
        let resync = encode_resync_request(1);
        assert_eq!(
            channel_event_for(DataChannelKind::Reliable, &resync),
            Some(ChannelEvent::Canvas(CanvasMsg::ResyncRequest { domain: 1 }))
        );
    }

    #[test]
    fn file_payloads_decode_after_canvas_and_only_on_their_channel() {
        use openroom_proto::files::{
            FILE_CHUNK_SIZE, encode_file_chunk, encode_file_offer_broadcast,
        };
        // An SFU-relayed offer on or-rel surfaces whole, after both the
        // datachannel and canvas decoders refuse its opcode.
        let offer = encode_file_offer_broadcast(
            9,
            42,
            1024,
            FILE_CHUNK_SIZE,
            [0x22; 32],
            "photo.png",
            "image/png",
        );
        assert_eq!(
            channel_event_for(DataChannelKind::Reliable, &offer),
            Some(ChannelEvent::Files(FileMsg::FileOfferBroadcast {
                file_id: 9,
                sender_id: 42,
                size_bytes: 1024,
                chunk_size: FILE_CHUNK_SIZE,
                sha256: [0x22; 32],
                name: String::from("photo.png"),
                mime: String::from("image/png"),
            }))
        );
        // A chunk carries its file data on or-files.
        let chunk = encode_file_chunk(10, 42, 3, true, &[1, 2, 3, 4]);
        assert_eq!(
            channel_event_for(DataChannelKind::Files, &chunk),
            Some(ChannelEvent::Files(FileMsg::FileChunk {
                transfer_id: 10,
                dest_peer_id: 42,
                chunk_idx: 3,
                is_final: true,
                data: vec![1, 2, 3, 4],
            }))
        );
        // The same bytes on the wrong channel are a files wrong-channel
        // refusal, hence a drop - never a misrouted event.
        assert_eq!(channel_event_for(DataChannelKind::Realtime, &offer), None);
        assert_eq!(channel_event_for(DataChannelKind::Reliable, &chunk), None);
        // Malformed (data_len disagrees with the bytes carried) drops
        // silently: the low byte of the u16 sits at offset 23.
        let mut short = encode_file_chunk(10, 42, 0, false, &[1, 2, 3]);
        short[23] = 4;
        assert_eq!(channel_event_for(DataChannelKind::Files, &short), None);
    }

    #[test]
    fn a_screen_never_shares_a_camera_slot() {
        // Two publishers: cameras at slots 0 and 1, screens at 2 and 3. The
        // first participant's screen is a slot of its own, so it cannot
        // overwrite the second participant's camera.
        assert_eq!(camera_slot(0), 0);
        assert_eq!(camera_slot(1), 1);
        assert_eq!(screen_slot(0, 2), 2);
        assert_eq!(screen_slot(1, 2), 3);
        assert_ne!(screen_slot(0, 2), camera_slot(1));
        // And the offer's m-line order matches the slot layout: with a screen
        // the camera sits at 2i and its screen at 2i+1; without, at i.
        assert_eq!(camera_mline(1, true), 2);
        assert_eq!(camera_mline(1, false), 1);
        assert_eq!(screen_mline(1), 3);
    }

    /// A signaller that keeps the SDP it was handed and then refuses the
    /// answer: the offer is built before the exchange, so its shape is
    /// assertable without a peer.
    #[derive(Default)]
    struct Capture(Arc<Mutex<Vec<String>>>);

    impl Signaller for Capture {
        fn offer(
            &self,
            sdp: serde_json::Value,
            _wanted: &[String],
            _video_kinds: &[VideoKind],
        ) -> Result<serde_json::Value, String> {
            // The SDP travels as one JSON string, so the text is unwrapped
            // before it is stored: asserting on lines needs the real newlines.
            let text = sdp
                .get("sdp")
                .and_then(|v| v.as_str())
                .or_else(|| sdp.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| sdp.to_string());
            self.0.lock().unwrap().push(text);
            Err("the test never answers".to_string())
        }
    }

    #[test]
    fn a_subscriber_offer_carries_no_data_channels() {
        // The application m-line belongs to the publisher (see the module
        // docs): a subscriber that offered one would negotiate a second SCTP
        // association with no handler behind it. The SDP is what the server
        // reads, so the SDP is what is asserted on.
        let capture = Capture::default();
        let err = Subscriber::connect(&["p1".to_string()], &capture)
            .err()
            .expect("the capture refuses the answer");
        assert!(matches!(err, SessionError::Signalling(_)), "{err}");
        let sdp = capture.0.lock().unwrap()[0].clone();
        assert!(
            !sdp.contains("m=application"),
            "the subscriber offered a data section: {sdp}"
        );
    }
}
