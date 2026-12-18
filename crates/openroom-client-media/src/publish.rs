//! The send session: this client as a str0m *publisher*, against the SFU.
//!
//! The receive half ([`crate::session::Subscriber`]) subscribes to everyone
//! else; this is the other half of one participant's presence: one `sendonly`
//! audio m-line (and, from Step 4, one `sendonly` video m-line carrying two
//! simulcast layers) offered through a [`Signaller`], the answer applied, and a
//! plain blocking pump over a real UDP socket.
//!
//! The module moves packets; it does not encode. The policy for *which* video
//! packets leave — two layers, scaled, under a cost governor — is
//! [`crate::simulcast`], and the picture that reaches it is
//! [`crate::encode`]'s. The two are split so that an encoder bug cannot look
//! like a transport bug and the reverse.
//!
//! Four things are deliberate, and they mirror the receive session:
//!
//! - **Blocking, not async.** The media thread blocks in [`Sender::pump`] with a
//!   timeout; the UI thread never waits on it (ADR-0023).
//! - **The payload is opaque here.** This module moves Opus and H.264 packets;
//!   it does not know a codec from a keyframe.
//! - **Written before connected is counted, not pretended.** str0m drops media
//!   written before ICE and DTLS are up; [`SendStats::audio_dropped`] says how
//!   much, rather than the sender reporting packets the wire never saw.
//! - **A keyframe request is a bit, not a call.** Incoming RTCP PLI/FIR arrives
//!   on this session's own thread; it is folded into a shared two-bit mask that
//!   the video encoder thread reads and clears. The transport never reaches into
//!   a codec, and a PLI storm cannot block the pump.
//!
//! A publisher with nothing to send still exists: [`Sender::connect_data_only`]
//! offers no media m-lines at all, only the application m-line its three data
//! channels ride. That is the leg a meeting keeps open for reactions when there
//! is no microphone, camera or screen to publish.

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid, Rid, Simulcast, SimulcastLayer};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc};

use openroom_proto::datachannel::{DataChannelKind, ReactionKind, encode_reaction_send};
use str0m::channel::ChannelId;

use crate::session::{
    ChannelEvent, DATA_CHANNEL_KINDS, SessionError, Signaller, TransportStats, accept_answer,
    bind_socket, channel_config, channel_event_for, channel_high_water, local_ip_for,
    sanitize_fraction, sanitize_rtt_ms,
};
use crate::simulcast::Layer;
use openroom_proto::api::VideoKind;

/// Counters for the send session. `bytes` counts what was handed to the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendStats {
    pub audio_packets: u64,
    pub audio_bytes: u64,
    /// Packets not sent: no ICE/DTLS yet, no negotiated audio m-line, or str0m
    /// refused the write. A dropped packet is a hole the receiver must conceal,
    /// so it is counted rather than hidden.
    pub audio_dropped: u64,
    /// Frames written before ICE and DTLS came up — the handshake window at the
    /// start of a session. Not part of `audio_dropped`: there was no live
    /// transport for them to be lost on, but naming them separates the expected
    /// startup frames from a steady-state refusal, which is the signal that the
    /// send path is outrunning the transport.
    pub audio_dropped_preconnect: u64,
    /// Video access units handed to the wire, both layers together.
    pub video_packets: u64,
    pub video_bytes: u64,
    /// Video access units not sent, counted like `audio_dropped` and split out
    /// from the pre-connect window for the same reason.
    pub video_dropped: u64,
    pub video_dropped_preconnect: u64,
    /// Incoming RTCP keyframe requests (PLI/FIR), by layer or for the whole
    /// m-line. Evidence that a PLI reached this client, whatever the encoder did
    /// with it.
    pub video_keyframe_requests: u64,
    /// Screen-share access units handed to the wire. A screen share is one
    /// stream, not a layer pair, so it is counted apart from `video_packets`.
    pub screen_packets: u64,
    pub screen_bytes: u64,
    /// Screen access units not sent, split out from the pre-connect window for
    /// the same reason as `video_dropped`.
    pub screen_dropped: u64,
    pub screen_dropped_preconnect: u64,
    /// Incoming RTCP keyframe requests on the screen m-line.
    pub screen_keyframe_requests: u64,
}

/// What a send pump produced.
pub enum Event {
    /// ICE and DTLS are up; media written now may reach the SFU.
    Connected,
    /// The session is over. The caller decides whether to re-offer.
    Disconnected,
    /// A data channel opened, closed, or carried a reaction broadcast
    /// (see [`crate::session::ChannelEvent`]). The same facts are also
    /// drained through [`Sender::take_channel_events`], which is the view
    /// the desktop send thread reads after each pump; the pump copy keeps
    /// the existing return path complete for direct pump consumers.
    Channel(ChannelEvent),
}

/// The result of one [`Sender::pump`].
pub struct Pump {
    pub events: Vec<Event>,
    /// The instant str0m next needs the loop, so the caller can sleep exactly
    /// that long instead of polling.
    pub next: Instant,
    /// False once the session has ended.
    pub alive: bool,
}

/// The one conversion every write makes of the producer's millisecond stamp:
/// elapsed milliseconds in, a `MediaTime` out, which str0m rebases to the
/// payload's clock (90 kHz on video, 48 kHz on audio).
///
/// It is a function so the unit test calls the product's conversion rather than
/// restating it — a test that re-implements these two steps keeps passing if the
/// conversion changes.
fn media_clock(rtp_ms: u64) -> MediaTime {
    Duration::from_millis(rtp_ms).into()
}

/// The channel one encoded canvas payload belongs on, read from its opcode
/// byte (byte 1, after the version byte): the realtime verbs (laser move /
/// broadcast `0x20`/`0x21`, stroke delta / broadcast `0x22`/`0x23`) ride
/// `or-rt`; every other canvas opcode — the shared resync `0x01`, board
/// control/state, object commit/erase, board clear, snapshot chunk — rides
/// `or-rel`. `None` when the bytes carry no opcode byte, so the caller can
/// fall back to the kind it asked for. This mirrors the pairing
/// `openroom_proto::canvas::decode` enforces on receipt.
pub(crate) fn canvas_channel_for_bytes(bytes: &[u8]) -> Option<DataChannelKind> {
    match bytes.get(1).copied() {
        Some(
            openroom_proto::canvas::OP_LASER_MOVE
            | openroom_proto::canvas::OP_LASER_BROADCAST
            | openroom_proto::canvas::OP_STROKE_DELTA
            | openroom_proto::canvas::OP_STROKE_DELTA_BROADCAST,
        ) => Some(DataChannelKind::Realtime),
        Some(
            openroom_proto::canvas::OP_RESYNC_REQUEST
            | openroom_proto::canvas::OP_BOARD_CONTROL
            | openroom_proto::canvas::OP_BOARD_STATE_BROADCAST
            | openroom_proto::canvas::OP_OBJECT_COMMIT
            | openroom_proto::canvas::OP_OBJECT_COMMIT_BROADCAST
            | openroom_proto::canvas::OP_OBJECT_ERASE
            | openroom_proto::canvas::OP_OBJECT_ERASE_BROADCAST
            | openroom_proto::canvas::OP_BOARD_CLEAR
            | openroom_proto::canvas::OP_BOARD_CLEAR_BROADCAST
            | openroom_proto::canvas::OP_BOARD_SNAPSHOT_CHUNK,
        ) => Some(DataChannelKind::Reliable),
        _ => None,
    }
}

/// Latest per-(mid, rid) egress figures: (sanitised loss, packets, RTT ms).
type EgressMediaMap = HashMap<(Mid, Option<String>), (Option<f32>, u64, Option<f32>)>;

/// A publisher session: one UDP socket, one str0m instance, one audio track
/// (absent on a data-only sender), and, when the meeting sends video, one
/// simulcast video track.
pub struct Sender {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    /// The audio m-line, or `None` on a data-only sender: a publisher that
    /// offers only the application m-line and its data channels.
    audio: Option<Mid>,
    video: Option<VideoTrack>,
    /// The screen-share m-line, when this publisher offers one. A screen share
    /// is a single encode (no simulcast layers), so it is one track with one
    /// keyframe mask, distinct from the camera two-layer `video`.
    screen: Option<VideoTrack>,
    connected: bool,
    /// When ICE last said `Disconnected`, if it has not recovered since.
    disconnected_at: Option<Instant>,
    /// Events str0m raised that the caller has not been handed yet. Kept here so
    /// an event raised during a `write_audio`'s flush is not lost before the next
    /// `pump`.
    pending: Vec<Event>,
    stats: SendStats,
    /// The shared transport-stats cache (see
    /// [`crate::session::TransportStats`]). Written only on stats events
    /// (~1/s); the desktop may swap in its own handle before pumping.
    transport: Arc<Mutex<TransportStats>>,
    /// Latest peer-level egress loss fraction and RTT, kept so the cached
    /// values can fall back to the per-mid figures when the peer figures
    /// are absent.
    peer_egress_loss: Option<f32>,
    peer_rtt_ms: Option<f32>,
    /// Latest per-(mid, rid) egress figures: sanitised loss fraction,
    /// cumulative packets, sanitised RTT ms. Aggregation state for the
    /// shared cache, not part of it.
    egress_media: EgressMediaMap,
    /// Data channels: the offered id per kind and the live id -> kind map
    /// (mirrors the subscriber's; an open replaces the offered id).
    dc_offered: HashMap<DataChannelKind, ChannelId>,
    dc_by_id: HashMap<ChannelId, DataChannelKind>,
    /// Channel happenings since the last drain (see
    /// [`Sender::take_channel_events`]). Kept beside `pending`, which
    /// carries the same facts as [`Event::Channel`] for pump callers.
    channel_events: Vec<ChannelEvent>,
}

/// The video m-line and the shared keyframe mask.
///
/// `pli` is the seam between this session's thread and the video encoder thread:
/// a keyframe request sets a layer's bit here, and the encoder takes it with a
/// `swap(0)`. The transport never calls into a codec, and the encoder never
/// touches the socket.
struct VideoTrack {
    mid: Mid,
    pli: Arc<AtomicU64>,
}

impl VideoTrack {
    fn new(mid: Mid, pli: Arc<AtomicU64>) -> Self {
        Self { mid, pli }
    }
}

impl Sender {
    /// Offer one `sendonly` audio m-line and complete the answer exchange.
    ///
    /// The app's [`Signaller`] must post this as a *publisher* offer
    /// (`OfferBody::kind = "pub"`); the server ignores the wanted list for a
    /// publisher, so none is passed.
    pub fn connect<S: Signaller + ?Sized>(signaller: &S) -> Result<Self, SessionError> {
        Self::offer(signaller, None, None, true)
    }

    /// Offer the three data channels and nothing else: one application
    /// m-line, no audio or video section.
    ///
    /// This is the publisher leg a meeting keeps when there is nothing to
    /// send but the room's data channels are still wanted (reactions, and the
    /// rest of the reliable traffic). The offer is a complete WebRTC offer on
    /// its own: str0m creates the application section from the channels, and
    /// the SFU accepts it like any other publisher's. Writes that need a media
    /// m-line ([`Self::write_audio`] and the video writes) refuse and count
    /// instead of pretending to send.
    ///
    /// The app's [`Signaller`] must post this as a *publisher* offer
    /// (`OfferBody::kind = "pub"`), exactly like [`Self::connect`].
    pub fn connect_data_only<S: Signaller + ?Sized>(signaller: &S) -> Result<Self, SessionError> {
        Self::offer(signaller, None, None, false)
    }

    /// Offer the audio m-line *and* a simulcast camera video m-line (`q`/`h`),
    /// and complete the answer exchange.
    ///
    /// `pli` is the shared two-bit camera keyframe mask: this session sets a
    /// layer's bit on every incoming RTCP PLI/FIR, and the caller's encoder
    /// thread reads and clears it. Sharing it at construction (rather than
    /// reading it back out of the session) is what lets the encoder thread own
    /// the mask while this session — on the audio send thread — owns the socket.
    pub fn connect_with_video<S: Signaller + ?Sized>(
        signaller: &S,
        pli: Arc<AtomicU64>,
    ) -> Result<Self, SessionError> {
        Self::offer(signaller, Some(pli), None, true)
    }

    /// Offer the audio m-line, an optional simulcast camera m-line, and a
    /// single-stream screen-share m-line.
    ///
    /// The `video_kinds` beside the offer are in m-line order — `Camera` for the
    /// camera section, then `Screen` — which is how the SFU binds each section
    /// to a route (`openroom-media::sfu`). The screen is one encode with no
    /// simulcast layers, exactly the shape the web publisher offers, so a
    /// browser viewer decodes it without a renegotiation. Passing `None` for the
    /// camera is a screen-only publisher (a meeting with no camera).
    pub fn connect_with_video_and_screen<S: Signaller + ?Sized>(
        signaller: &S,
        camera: Option<Arc<AtomicU64>>,
        screen: Arc<AtomicU64>,
    ) -> Result<Self, SessionError> {
        Self::offer(signaller, camera, Some(screen), true)
    }

    fn offer<S: Signaller + ?Sized>(
        signaller: &S,
        camera: Option<Arc<AtomicU64>>,
        screen: Option<Arc<AtomicU64>>,
        with_audio: bool,
    ) -> Result<Self, SessionError> {
        let socket = bind_socket()?;
        let bound = socket.local_addr().map_err(SessionError::Socket)?;
        let advertise = SocketAddr::new(local_ip_for(signaller.server())?, bound.port());

        let mut rtc = Rtc::builder()
            .set_stats_interval(Some(Duration::from_secs(1)))
            .build();
        // Clock prime, mirroring session.rs connect_inner: a fresh Rtc's
        // last_now is str0m's synthetic already_happened() (its beginning
        // of time minus an hour), which the SCTP layer (dimpl, with its
        // own later-primed beginning) converts during accept_answer's
        // init -- the row50 `Time went backwards` warn. Feeding one real
        // Timeout first anchors last_now at wall-clock now; a refusal is
        // propagated like the candidate error below.
        rtc.handle_input(Input::Timeout(Instant::now()))
            .map_err(|e| SessionError::Clock(format!("{e:?}")))?;
        let candidate = Candidate::host(advertise, "udp")
            .map_err(|e| SessionError::Candidate(format!("{e:?}")))?;
        rtc.add_local_candidate(candidate);

        let mut change = rtc.sdp_api();
        // One audio m-line: the same `m=audio ... sendonly` the web client
        // offers, so the SFU needs no special case for the native sender. A
        // data-only sender offers none: the application section below is then
        // the whole session, which is a valid offer on its own.
        let audio = with_audio
            .then(|| change.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None));
        // The video m-lines, in the order the SFU reads `video_kinds`: the
        // camera first, then the screen. The camera carries two send layers
        // whose RIDs the SFU's layer policy parses (`q` low, `h` high, ADR-0009);
        // str0m turns them into the `a=simulcast:send q;h` line and a rid RTP
        // extension. The screen is a single stream with no simulcast, the shape
        // a shared desktop wants (there is nothing to layer) and the one the
        // browser publisher offers.
        let mut kinds = Vec::new();
        let video = camera.map(|pli| {
            let mut simulcast = Simulcast::new();
            simulcast.add_send_layer(SimulcastLayer::new(Layer::Q.rid()));
            simulcast.add_send_layer(SimulcastLayer::new(Layer::H.rid()));
            let mid = change.add_media(
                MediaKind::Video,
                Direction::SendOnly,
                None,
                None,
                Some(simulcast),
            );
            kinds.push(VideoKind::Camera);
            VideoTrack::new(mid, pli)
        });
        let screen = screen.map(|pli| {
            let mid = change.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
            kinds.push(VideoKind::Screen);
            VideoTrack::new(mid, pli)
        });
        // The three data channels, offered beside the media m-lines (the
        // first creates the one application m-line). A peer or SFU answer
        // without the application section simply never opens them.
        let mut dc_offered: HashMap<DataChannelKind, ChannelId> = HashMap::new();
        for kind in DATA_CHANNEL_KINDS {
            let id = change.add_channel_with_config(channel_config(kind));
            dc_offered.insert(kind, id);
        }
        let (offer, pending) = change.apply().ok_or(SessionError::NoChanges)?;
        // The tags travel beside the SDP, in the offer's own m-line order: a
        // `Camera` for the camera section and a `Screen` for the screen section,
        // the same list the browser publisher sends. The SFU binds a publisher's
        // routes from it, so a tag in the wrong position would put a screen on
        // the camera route.
        let answer = signaller
            .offer(
                serde_json::to_value(&offer).map_err(|e| SessionError::Encode(e.to_string()))?,
                &[],
                &kinds,
            )
            .map_err(SessionError::Signalling)?;
        accept_answer(&mut rtc, pending, answer)?;

        Ok(Self {
            rtc,
            socket,
            local: advertise,
            audio,
            video,
            screen,
            connected: false,
            disconnected_at: None,
            pending: Vec::new(),
            stats: SendStats::default(),
            transport: Arc::new(Mutex::new(TransportStats::default())),
            peer_egress_loss: None,
            peer_rtt_ms: None,
            egress_media: HashMap::new(),
            dc_by_id: dc_offered.iter().map(|(&kind, &id)| (id, kind)).collect(),
            dc_offered,
            channel_events: Vec::new(),
        })
    }

    /// The socket's local address, for a probe or a bug report.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn stats(&self) -> SendStats {
        self.stats
    }

    /// A handle to the shared transport-stats cache.
    pub fn transport_stats_handle(&self) -> Arc<Mutex<TransportStats>> {
        Arc::clone(&self.transport)
    }

    /// Swap in a caller-owned transport-stats handle, e.g. one the desktop
    /// media loop created before this session existed on its thread. The
    /// previous cache is dropped with its handle; stats events then write
    /// into the new one from the next event on.
    pub fn set_transport_stats_handle(&mut self, handle: Arc<Mutex<TransportStats>>) {
        self.transport = handle;
    }

    /// Send one Opus packet on the audio track. Returns whether it reached the
    /// wire; a `false` after the session is up is counted in
    /// [`SendStats::audio_dropped`], never hidden.
    ///
    /// A write before ICE and DTLS complete has nowhere to go, so it is counted
    /// separately as [`SendStats::audio_dropped_preconnect`]: it is the
    /// handshake window at the start of a session, not a steady-state loss, and
    /// mixing the two would make a healthy send path's first 100 ms look like a
    /// transport defect.
    ///
    /// `rtp_ms` is the packet's place on the 48 kHz media clock, in
    /// milliseconds. The caller owns that clock because a muted send path stops
    /// writing for an arbitrary span: the timestamp must jump by the real gap,
    /// not by one 20 ms packet, or the receiver sees a discontinuity.
    pub fn write_audio(&mut self, packet: &[u8], rtp_ms: u64) -> bool {
        // A data-only sender has no audio m-line: the write is refused and
        // counted, never pretended sent (the same rule `write_video` follows
        // without a video m-line).
        let Some(audio) = self.audio else {
            self.stats.audio_dropped += 1;
            return false;
        };
        let time = media_clock(rtp_ms);

        if !self.connected {
            self.stats.audio_dropped_preconnect += 1;
            return false;
        }
        let Some(writer) = self.rtc.writer(audio) else {
            self.stats.audio_dropped += 1;
            return false;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::Opus)
            .map(|p| p.pt())
        else {
            self.stats.audio_dropped += 1;
            return false;
        };
        match writer.write(pt, Instant::now(), time, packet.to_vec()) {
            Ok(()) => {
                self.stats.audio_packets += 1;
                self.stats.audio_bytes += packet.len() as u64;
                // str0m refuses a second write before it has polled, and the
                // send path writes every whole frame in one call, so the flush
                // here is what makes this method's name true: one written packet
                // is one packet str0m has released, not one parked until the
                // caller next polls. Any event the flush produces is kept for
                // the next `pump`, so nothing is lost.
                if self.flush().is_err() {
                    self.connected = false;
                }
                true
            }
            Err(_) => {
                self.stats.audio_dropped += 1;
                false
            }
        }
    }

    /// Send one encoded H.264 access unit on a simulcast layer. `rtp_ms` is the
    /// access unit's place on the 90 kHz video clock, in milliseconds. Returns
    /// whether it reached the wire; a `false` after the session is up is counted
    /// in [`SendStats::video_dropped`].
    ///
    /// A session offered without video (`connect`) has no video m-line, so this
    /// refuses and counts, rather than silently succeeding.
    pub fn write_video(&mut self, layer: Layer, packet: &[u8], rtp_ms: u64) -> bool {
        let Some(video) = &self.video else {
            self.stats.video_dropped += 1;
            return false;
        };
        let mid = video.mid;
        let time = media_clock(rtp_ms);

        if !self.connected {
            self.stats.video_dropped_preconnect += 1;
            return false;
        }
        let Some(writer) = self.rtc.writer(mid) else {
            self.stats.video_dropped += 1;
            return false;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
        else {
            self.stats.video_dropped += 1;
            return false;
        };
        let rid = Rid::from(layer.rid());
        match writer
            .rid(rid)
            .write(pt, Instant::now(), time, packet.to_vec())
        {
            Ok(()) => {
                self.stats.video_packets += 1;
                self.stats.video_bytes += packet.len() as u64;
                if self.flush().is_err() {
                    self.connected = false;
                }
                true
            }
            Err(_) => {
                self.stats.video_dropped += 1;
                false
            }
        }
    }

    /// Send one encoded H.264 screen-share access unit. `rtp_ms` is the access
    /// unit's place on the 90 kHz video clock, in milliseconds. Returns whether
    /// it reached the wire, counted exactly like [`write_video`](Self::write_video).
    ///
    /// The screen is a single stream: unlike the camera there is no layer to
    /// name, so the write carries no RID. A session offered without a screen
    /// m-line refuses and counts, rather than silently succeeding.
    pub fn write_screen(&mut self, packet: &[u8], rtp_ms: u64) -> bool {
        let Some(screen) = &self.screen else {
            self.stats.screen_dropped += 1;
            return false;
        };
        let mid = screen.mid;
        let time = media_clock(rtp_ms);

        if !self.connected {
            self.stats.screen_dropped_preconnect += 1;
            return false;
        }
        let Some(writer) = self.rtc.writer(mid) else {
            self.stats.screen_dropped += 1;
            return false;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
        else {
            self.stats.screen_dropped += 1;
            return false;
        };
        match writer.write(pt, Instant::now(), time, packet.to_vec()) {
            Ok(()) => {
                self.stats.screen_packets += 1;
                self.stats.screen_bytes += packet.len() as u64;
                if self.flush().is_err() {
                    self.connected = false;
                }
                true
            }
            Err(_) => {
                self.stats.screen_dropped += 1;
                false
            }
        }
    }

    /// Whether this session offered the camera video m-line.
    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }

    /// Whether this session offered the screen-share m-line.
    pub fn has_screen(&self) -> bool {
        self.screen.is_some()
    }

    /// Drain the data-channel happenings since the last drain (opens,
    /// closes, reaction broadcasts). The desktop send thread calls this
    /// after every pump pass and forwards the facts to the UI; `pump`
    /// callers get the same facts as [`Event::Channel`].
    pub fn take_channel_events(&mut self) -> Vec<ChannelEvent> {
        std::mem::take(&mut self.channel_events)
    }

    fn note_channel_event(&mut self, event: ChannelEvent) {
        // `ChannelEvent` is no longer `Copy` (its canvas variant carries a
        // heap payload), so one copy is cloned for the drain queue.
        self.channel_events.push(event.clone());
        self.pending.push(Event::Channel(event));
    }

    /// Write one binary payload on `kind`'s channel. False when the channel
    /// is not open, when its buffered amount is past the kind's high-water
    /// ceiling ([`channel_high_water`]), or when str0m refuses the write.
    pub fn write_data(&mut self, kind: DataChannelKind, payload: &[u8]) -> bool {
        let Some(&id) = self.dc_offered.get(&kind) else {
            return false;
        };
        let Some(mut channel) = self.rtc.channel(id) else {
            return false;
        };
        if channel.buffered_amount() > channel_high_water(kind) {
            return false;
        }
        channel.write(true, payload).is_ok()
    }

    /// The bytes queued on `kind`'s channel and not yet handed to the wire, or
    /// `None` when this session did not offer `kind` or the channel is gone
    /// (closed, or never opened). The outbound file pacer reads this to decide
    /// whether the next chunk fits: [`Self::write_data`] refuses once the
    /// buffered amount passes the kind's high-water ceiling
    /// ([`channel_high_water`]), so this is the figure that says how close a
    /// write is to that refusal.
    pub fn buffered_amount(&mut self, kind: DataChannelKind) -> Option<usize> {
        let &id = self.dc_offered.get(&kind)?;
        let mut channel = self.rtc.channel(id)?;
        Some(channel.buffered_amount())
    }

    /// Send this participant's reaction: the proto send payload on the
    /// reliable channel. False exactly when [`Self::write_data`] refuses.
    pub fn send_reaction(&mut self, kind: ReactionKind) -> bool {
        self.write_data(DataChannelKind::Reliable, &encode_reaction_send(kind))
    }

    /// Write one already-encoded canvas message's bytes on the right data
    /// channel: `or-rt` for laser moves and in-flight stroke deltas, `or-rel`
    /// for everything else (resync, board control/state, commits, erases,
    /// clears, snapshot chunks). The channel is taken from the payload's
    /// opcode byte ([`canvas_channel_for_bytes`]) so a caller cannot put a
    /// realtime verb on the reliable channel by mistake; `kind` is the
    /// caller's channel and is used only when the bytes carry no readable
    /// opcode. Delegates to [`Self::write_data`], so the kind's buffered-
    /// amount high-water backpressure applies exactly as for reactions.
    /// False exactly when [`Self::write_data`] refuses.
    pub fn send_canvas(&mut self, kind: DataChannelKind, bytes: &[u8]) -> bool {
        let channel = canvas_channel_for_bytes(bytes).unwrap_or(kind);
        self.write_data(channel, bytes)
    }

    fn on_channel_open(&mut self, id: ChannelId, label: String) {
        let Some(kind) = DataChannelKind::from_label(&label) else {
            return;
        };
        if let Some(old) = self.dc_offered.insert(kind, id) {
            self.dc_by_id.remove(&old);
        }
        self.dc_by_id.insert(id, kind);
        self.note_channel_event(ChannelEvent::Open { kind });
    }

    fn on_channel_close(&mut self, id: ChannelId) {
        let Some(kind) = self.dc_by_id.remove(&id) else {
            return;
        };
        if self.dc_offered.get(&kind) == Some(&id) {
            self.dc_offered.remove(&kind);
        }
        self.note_channel_event(ChannelEvent::Close { kind });
    }

    fn on_channel_data(&mut self, data: str0m::channel::ChannelData) {
        // Publisher only: the subscriber offers no data channels, so this is
        // the sole inbound channel-data path. `channel_event_for` tries
        // `datachannel::decode` first and, on `DecodeError::UnknownOpcode`,
        // falls through to `canvas::decode` (see `crate::session`), so a
        // canvas message arrives here as `ChannelEvent::Canvas`.
        let Some(&kind) = self.dc_by_id.get(&data.id) else {
            return;
        };
        if let Some(event) = channel_event_for(kind, &data.data) {
            self.note_channel_event(event);
        }
    }

    /// Poll str0m until it has nothing left to hand over, transmitting every
    /// datagram it produced and recording every event it raised.
    fn flush(&mut self) -> Result<Instant, ()> {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => return Ok(t),
                Ok(Output::Transmit(t)) => {
                    let _ = self.socket.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(event)) => {
                    if !self.on_rtc(event) {
                        return Err(());
                    }
                }
                Err(_) => return Err(()),
            }
        }
    }

    /// Receive, advance the clock, and transmit what str0m queued.
    ///
    /// A publisher still has to read its socket: ICE consent, DTLS and any
    /// RTCP feedback arrive there, and a sender that never reads its socket
    /// never completes the handshake.
    pub fn pump(&mut self, wait: Duration) -> Pump {
        let events = std::mem::take(&mut self.pending);
        let mut buf = [0u8; 2048];

        let wait = wait.max(Duration::from_millis(1));
        if self.socket.set_read_timeout(Some(wait)).is_err() {
            return self.ended(events);
        }

        let mut burst = 0usize;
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
        // A sender that stays disconnected through the same grace the
        // subscriber allows is a dead call; the caller re-offers.
        if let Some(since) = self.disconnected_at
            && now.saturating_duration_since(since) > crate::session::ICE_GRACE
        {
            return self.ended(events);
        }

        let next = match self.flush() {
            Ok(next) => next,
            Err(()) => return self.ended(events),
        };

        Pump {
            events,
            next,
            alive: true,
        }
    }

    /// Tear the session down. Idempotent. The channels die with the
    /// session: their slots clear here (each reported closed once), so a
    /// write after teardown refuses instead of reaching a dead stream.
    /// A reconnect builds a fresh `Sender`, never reuses this one.
    pub fn disconnect(&mut self) {
        self.rtc.disconnect();
        self.connected = false;
        let kinds: Vec<DataChannelKind> = self.dc_by_id.drain().map(|(_, kind)| kind).collect();
        self.dc_offered.clear();
        for kind in kinds {
            self.note_channel_event(ChannelEvent::Close { kind });
        }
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

    fn on_rtc(&mut self, event: RtcEvent) -> bool {
        match event {
            RtcEvent::Connected => {
                self.connected = true;
                self.disconnected_at = None;
                self.pending.push(Event::Connected);
                true
            }
            RtcEvent::IceConnectionStateChange(state) if state.is_disconnected() => {
                self.connected = false;
                self.disconnected_at = Some(Instant::now());
                self.pending.push(Event::Disconnected);
                true
            }
            RtcEvent::IceConnectionStateChange(state) if state.is_connected() => {
                self.connected = true;
                self.disconnected_at = None;
                self.pending.push(Event::Connected);
                true
            }
            // A keyframe was asked for on our video. Fold it into the mask the
            // encoder thread reads; the rate limit lives there (it knows when a
            // keyframe was actually produced), not in the transport.
            RtcEvent::KeyframeRequest(request) => {
                if let Some(video) = &self.video
                    && video.mid == request.mid
                {
                    let bits = match request.rid {
                        Some(rid) => {
                            let s: &str = &rid;
                            Layer::of_rid(s).map_or(0, Layer::bit)
                        }
                        // No RID: the whole m-line. A receiver that cannot name
                        // the layer gets both, which it would retry into anyway.
                        None => Layer::Q.bit() | Layer::H.bit(),
                    };
                    if bits != 0 {
                        video.pli.fetch_or(bits, Ordering::AcqRel);
                        self.stats.video_keyframe_requests += 1;
                    }
                } else if let Some(screen) = &self.screen
                    && screen.mid == request.mid
                {
                    // A screen share is one stream: any request is for it whole,
                    // whatever the receiver named.
                    screen.pli.fetch_or(1, Ordering::AcqRel);
                    self.stats.screen_keyframe_requests += 1;
                }
                true
            }
            // Stats events (~1/s): fold the figures into the shared cache
            // and hand nothing to the caller. Peer figures are preferred;
            // per-mid maxima are the fallback. A poisoned cache lock skips
            // the write rather than ending the session.
            RtcEvent::PeerStats(stats) => {
                self.peer_egress_loss = sanitize_fraction(stats.egress_loss_fraction);
                self.peer_rtt_ms = stats.rtt.and_then(sanitize_rtt_ms);
                let media_loss_max = self
                    .egress_media
                    .values()
                    .filter_map(|(loss, _, _)| *loss)
                    .reduce(f32::max);
                let media_rtt_max = self
                    .egress_media
                    .values()
                    .filter_map(|(_, _, rtt)| *rtt)
                    .reduce(f32::max);
                if let Ok(mut cache) = self.transport.lock() {
                    cache.rtt_ms = self.peer_rtt_ms.or(media_rtt_max);
                    cache.egress_loss_fraction = self.peer_egress_loss.or(media_loss_max);
                    cache.updated_at = Some(Instant::now());
                }
                true
            }
            RtcEvent::MediaEgressStats(stats) => {
                let rid_key = stats.rid.as_ref().map(|rid| {
                    let text: &str = rid;
                    text.to_string()
                });
                self.egress_media.insert(
                    (stats.mid, rid_key),
                    (
                        sanitize_fraction(stats.loss),
                        stats.packets,
                        stats.rtt.and_then(sanitize_rtt_ms),
                    ),
                );
                let media_loss_max = self
                    .egress_media
                    .values()
                    .filter_map(|(loss, _, _)| *loss)
                    .reduce(f32::max);
                let media_rtt_max = self
                    .egress_media
                    .values()
                    .filter_map(|(_, _, rtt)| *rtt)
                    .reduce(f32::max);
                let packets_sent: u64 = self
                    .egress_media
                    .values()
                    .map(|(_, packets, _)| *packets)
                    .sum();
                if let Ok(mut cache) = self.transport.lock() {
                    cache.rtt_ms = self.peer_rtt_ms.or(media_rtt_max);
                    cache.egress_loss_fraction = self.peer_egress_loss.or(media_loss_max);
                    cache.packets_sent = packets_sent;
                    cache.updated_at = Some(Instant::now());
                }
                true
            }
            RtcEvent::ChannelOpen(id, label) => {
                self.on_channel_open(id, label);
                true
            }
            RtcEvent::ChannelData(data) => {
                self.on_channel_data(data);
                true
            }
            RtcEvent::ChannelClose(id) => {
                self.on_channel_close(id);
                true
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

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
    fn an_answer_that_is_not_an_answer_is_named_as_such() {
        let echo = Echo(serde_json::json!({ "not": "an answer" }));
        let err = Sender::connect(&echo).err().expect("refused");
        assert!(matches!(err, SessionError::Answer(_)), "{err}");
    }

    /// Every offer the fake signaller saw, as the SDP text plus the tags
    /// beside it, in the order the sender produced them.
    type Offers = Arc<Mutex<Vec<(String, Vec<VideoKind>)>>>;

    /// A signaller that keeps every offer it was handed and then refuses the
    /// answer. The offer is built before the exchange, so a refusal still leaves
    /// the shape to assert on - which is the only thing an SDP does here that a
    /// unit test can pin without a peer.
    #[derive(Default)]
    struct Capture(Offers);

    impl Signaller for Capture {
        fn offer(
            &self,
            sdp: serde_json::Value,
            _wanted: &[String],
            video_kinds: &[VideoKind],
        ) -> Result<serde_json::Value, String> {
            // The SDP travels as one JSON string, so the text is unwrapped
            // before it is stored: asserting on lines needs the real newlines.
            let text = sdp
                .get("sdp")
                .and_then(|v| v.as_str())
                .or_else(|| sdp.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| sdp.to_string());
            self.0.lock().unwrap().push((text, video_kinds.to_vec()));
            Err("the test never answers".to_string())
        }
    }

    fn offered(capture: &Capture) -> (String, Vec<VideoKind>) {
        let all = capture.0.lock().unwrap();
        all.first().cloned().expect("one offer")
    }

    #[test]
    fn a_screen_offer_tags_camera_then_screen_and_layers_only_the_camera() {
        let capture = Capture::default();
        let pli = Arc::new(AtomicU64::new(0));
        let _ = Sender::connect_with_video_and_screen(&capture, Some(Arc::clone(&pli)), pli);
        let (sdp, kinds) = offered(&capture);

        // The tags ride beside the SDP in m-line order: the SFU binds a
        // publisher's routes from this list, so a camera after a screen would
        // put the desktop's screen on its camera route.
        assert_eq!(kinds, vec![VideoKind::Camera, VideoKind::Screen]);
        let video: Vec<&str> = sdp.lines().filter(|l| l.starts_with("m=video ")).collect();
        assert_eq!(
            video.len(),
            2,
            "one camera m-line and one screen m-line: {sdp}"
        );
        // Two send layers on the camera; a screen has nothing to layer.
        assert_eq!(sdp.matches("a=simulcast:send q;h").count(), 1);
        // The screen section is the one after the second `m=video`, and it
        // carries no rid or simulcast attribute: the browser publisher's shape.
        let screen = sdp.split("m=video ").nth(2).expect("a second video m-line");
        assert!(
            !screen.contains("a=simulcast") && !screen.contains("a=rid:"),
            "the screen m-line carries a layer: {screen}"
        );
    }

    #[test]
    fn a_camera_only_offer_tags_one_camera_and_no_screen() {
        let capture = Capture::default();
        let pli = Arc::new(AtomicU64::new(0));
        let _ = Sender::connect_with_video(&capture, pli);
        let (sdp, kinds) = offered(&capture);
        assert_eq!(kinds, vec![VideoKind::Camera]);
        assert_eq!(sdp.matches("m=video ").count(), 1);
        assert_eq!(sdp.matches("a=simulcast:send q;h").count(), 1);
    }

    #[test]
    fn the_offer_carries_one_application_section_for_the_data_channels() {
        let capture = Capture::default();
        let pli = Arc::new(AtomicU64::new(0));
        let _ = Sender::connect_with_video(&capture, pli);
        let (sdp, _) = offered(&capture);
        // Three channels multiplex over one application m-line: exactly one
        // such section, whatever the media shape beside it.
        assert_eq!(sdp.matches("m=application ").count(), 1, "{sdp}");
    }

    #[test]
    fn a_data_only_offer_carries_only_the_application_section() {
        // The always-up publisher leg a meeting opens when it has nothing to
        // send: no media m-line at all, so nothing can be bound to a route,
        // and exactly one application section for the three channels.
        let capture = Capture::default();
        let _ = Sender::connect_data_only(&capture);
        let (sdp, kinds) = offered(&capture);
        assert!(
            kinds.is_empty(),
            "a data-only offer tagged video: {kinds:?}"
        );
        assert_eq!(sdp.matches("m=application ").count(), 1, "{sdp}");
        assert_eq!(sdp.matches("m=audio ").count(), 0, "{sdp}");
        assert_eq!(sdp.matches("m=video ").count(), 0, "{sdp}");
    }

    #[test]
    fn canvas_bytes_route_to_their_contract_channel() {
        use openroom_proto::canvas::{
            CanvasScope, ToolKind, encode_board_control, encode_laser_move, encode_resync_request,
            encode_stroke_delta,
        };
        let wb = CanvasScope::Whiteboard { page: 0 };
        // Realtime verbs route to or-rt; the shared resync and a board
        // control route to or-rel, whatever `kind` the caller asked for.
        assert_eq!(
            canvas_channel_for_bytes(&encode_laser_move(wb, 1, 2)),
            Some(DataChannelKind::Realtime)
        );
        assert_eq!(
            canvas_channel_for_bytes(&encode_stroke_delta(
                wb,
                1,
                ToolKind::Pen,
                openroom_proto::canvas::StrokeStyle {
                    color_rgba: 0xFF00_00FF,
                    width_bp: 100,
                },
                true,
                &[openroom_proto::canvas::NormPoint { x: 0, y: 0 }],
            )),
            Some(DataChannelKind::Realtime)
        );
        assert_eq!(
            canvas_channel_for_bytes(&encode_resync_request(1)),
            Some(DataChannelKind::Reliable)
        );
        assert_eq!(
            canvas_channel_for_bytes(&encode_board_control(
                openroom_proto::canvas::BoardAction::Open
            )),
            Some(DataChannelKind::Reliable)
        );
        // No opcode byte, no routing opinion.
        assert_eq!(canvas_channel_for_bytes(&[]), None);
        assert_eq!(canvas_channel_for_bytes(&[1]), None);
    }
    /// The video clock is elapsed time, not a count of frames.
    ///
    /// Every write builds its timestamp through [`media_clock`]
    /// (`Duration::from_millis` into a `MediaTime`), which str0m rebases to the
    /// payload's clock — 90 kHz for H.264. A frame therefore advances the clock
    /// by the gap that actually passed: 5400 ticks at the ~60 ms this host's
    /// camera delivers, 2970 at a 30 fps 33 ms, and never a nominal 3000.
    ///
    /// What this pins is the conversion each write makes, because it calls the
    /// product's [`media_clock`] rather than restating it. The producer's half
    /// of the contract — the `Instant::elapsed` stamp at
    /// `openroom-desktop/src/video.rs:547` — is another crate and not covered here.
    #[test]
    fn the_video_clock_follows_the_wall_clock_not_the_frame_count() {
        use str0m::media::Frequency;

        // The product's conversion, then str0m's rebase: what the wire carries.
        let ticks = |rtp_ms: u64| media_clock(rtp_ms).rebase(Frequency::NINETY_KHZ).numer();

        // 16.67 fps: ~60 ms per frame, this host's measured camera cadence.
        assert_eq!(ticks(60) - ticks(0), 5_400);
        // 30 fps: the producer stamps whole milliseconds, so 33.33 arrives as 33.
        // It is still the real interval, not a nominal 1/30 s.
        assert_eq!(ticks(33) - ticks(0), 2_970);

        // A fixed step is not another convention, it is another clock: at this
        // camera's 60 ms cadence it runs 2400 ticks (26.7 ms) short of every
        // frame, which is the 27 ms per frame the drift theory predicted.
        assert_eq!(ticks(60) - ticks(0) - 3_000, 2_400);

        // Seventeen real gaps sum to exactly the ticks their elapsed time spans:
        // an elapsed-time stamp cannot accumulate drift the way a fixed step
        // would (17 x 3000 = 51 000, against 91 890).
        let gaps = [
            60u64, 59, 61, 60, 62, 58, 60, 61, 60, 60, 59, 60, 61, 60, 60, 62, 58,
        ];
        let (mut at, mut span, mut prev) = (0u64, 0u64, ticks(0));
        for gap in gaps {
            at += gap;
            let now = ticks(at);
            span += now - prev;
            prev = now;
        }
        assert_eq!(at, 1_021, "the gaps no longer sum to a second");
        assert_eq!(span, at * 90, "the clock drifted from elapsed time");
    }

    /// The millisecond stamp is a u64, so the media clock it builds does not
    /// wrap where the 32-bit RTP timestamp does: 2^32 ticks is 13.25 h at
    /// 90 kHz and 24.85 h at 48 kHz, both inside the 30-hour meeting cap.
    /// Past either point the rebased numerator must keep counting elapsed
    /// milliseconds exactly, never restart near zero. Pure arithmetic at
    /// the boundary offsets — no clock is waited out.
    #[test]
    fn the_millisecond_media_clock_stays_monotonic_past_both_rtp_wrap_periods() {
        use str0m::media::Frequency;

        let ticks_at = |rtp_ms: u64, freq: Frequency, per_ms: u64| {
            let ticks = media_clock(rtp_ms).rebase(freq).numer();
            assert_eq!(ticks, rtp_ms * per_ms, "the clock drifted at {rtp_ms} ms");
            ticks
        };

        // First whole millisecond at or past 2^32 ticks, per rate.
        let wrap_ms = |rate: u64| ((1u64 << 32) * 1000).div_ceil(rate);
        let (video_wrap_ms, audio_wrap_ms) = (wrap_ms(90_000), wrap_ms(48_000));
        let thirty_hours_ms = 30 * 3600 * 1000u64;
        assert!(video_wrap_ms < audio_wrap_ms);
        assert!(audio_wrap_ms < thirty_hours_ms);

        // One millisecond either side of each wrap period, and the 30-hour
        // cap itself, strictly increase at both rates.
        for &(freq, per_ms) in &[
            (Frequency::NINETY_KHZ, 90u64),
            (Frequency::FORTY_EIGHT_KHZ, 48u64),
        ] {
            let mut prev = ticks_at(0, freq, per_ms);
            for ms in [
                video_wrap_ms - 1,
                video_wrap_ms,
                video_wrap_ms + 1,
                audio_wrap_ms - 1,
                audio_wrap_ms,
                audio_wrap_ms + 1,
                thirty_hours_ms,
            ] {
                let now = ticks_at(ms, freq, per_ms);
                assert!(now > prev, "the clock stopped increasing at {ms} ms");
                prev = now;
            }
            // A single millisecond across a wrap boundary is still exactly
            // one millisecond of ticks, not a restart from zero.
            assert_eq!(
                ticks_at(video_wrap_ms + 1, freq, per_ms) - ticks_at(video_wrap_ms, freq, per_ms),
                per_ms
            );
            assert_eq!(
                ticks_at(audio_wrap_ms + 1, freq, per_ms) - ticks_at(audio_wrap_ms, freq, per_ms),
                per_ms
            );
        }
    }

    /// A Sender whose channel maps are empty, built from its fields rather
    /// than through `offer`: the offer path needs a real answer exchange, and
    /// this test only pins the unoffered lookup. Nothing here pumps, writes or
    /// reads the socket.
    #[test]
    fn buffered_amount_is_none_for_a_kind_this_session_did_not_offer() {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("a loopback socket");
        let local = socket.local_addr().expect("a bound address");
        let mut sender = Sender {
            rtc: Rtc::builder().build(),
            socket,
            local,
            audio: None,
            video: None,
            screen: None,
            connected: false,
            disconnected_at: None,
            pending: Vec::new(),
            stats: SendStats::default(),
            transport: Arc::new(Mutex::new(TransportStats::default())),
            peer_egress_loss: None,
            peer_rtt_ms: None,
            egress_media: HashMap::new(),
            dc_offered: HashMap::new(),
            dc_by_id: HashMap::new(),
            channel_events: Vec::new(),
        };
        // No channel was offered, so every kind has none to report on - and
        // the lookup says so instead of inventing a zero.
        for kind in DATA_CHANNEL_KINDS {
            assert_eq!(sender.buffered_amount(kind), None, "{kind:?}");
        }
    }
}
