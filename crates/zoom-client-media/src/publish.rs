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

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid, Rid, Simulcast, SimulcastLayer};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc};

use crate::session::{SessionError, Signaller, accept_answer, bind_socket, local_ip_for};
use crate::simulcast::Layer;
use zoom_proto::api::VideoKind;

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
}

/// What a send pump produced.
pub enum Event {
    /// ICE and DTLS are up; media written now may reach the SFU.
    Connected,
    /// The session is over. The caller decides whether to re-offer.
    Disconnected,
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

/// A publisher session: one UDP socket, one str0m instance, one audio track and,
/// when the meeting sends video, one simulcast video track.
pub struct Sender {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    audio: Mid,
    video: Option<VideoTrack>,
    connected: bool,
    /// When ICE last said `Disconnected`, if it has not recovered since.
    disconnected_at: Option<Instant>,
    /// Events str0m raised that the caller has not been handed yet. Kept here so
    /// an event raised during a `write_audio`'s flush is not lost before the next
    /// `pump`.
    pending: Vec<Event>,
    stats: SendStats,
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
        Self::offer(signaller, None)
    }

    /// Offer the audio m-line *and* a simulcast video m-line (`q`/`h`), and
    /// complete the answer exchange.
    ///
    /// `pli` is the shared two-bit keyframe mask: this session sets a layer's bit
    /// on every incoming RTCP PLI/FIR, and the caller's encoder thread reads and
    /// clears it. Sharing it at construction (rather than reading it back out of
    /// the session) is what lets the encoder thread own the mask while this
    /// session — on the audio send thread — owns the socket.
    pub fn connect_with_video<S: Signaller + ?Sized>(
        signaller: &S,
        pli: Arc<AtomicU64>,
    ) -> Result<Self, SessionError> {
        Self::offer(signaller, Some(pli))
    }

    fn offer<S: Signaller + ?Sized>(
        signaller: &S,
        pli: Option<Arc<AtomicU64>>,
    ) -> Result<Self, SessionError> {
        let socket = bind_socket()?;
        let bound = socket.local_addr().map_err(SessionError::Socket)?;
        let advertise = SocketAddr::new(local_ip_for(signaller.server())?, bound.port());

        let mut rtc = Rtc::builder().build();
        let candidate = Candidate::host(advertise, "udp")
            .map_err(|e| SessionError::Candidate(format!("{e:?}")))?;
        rtc.add_local_candidate(candidate);

        let mut change = rtc.sdp_api();
        // One audio m-line: the same `m=audio ... sendonly` the web client
        // offers, so the SFU needs no special case for the native sender.
        let audio = change.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        // One video m-line with two send layers. The RIDs are the letters the
        // SFU's layer policy parses (`q` low, `h` high, ADR-0009); str0m turns
        // them into the `a=simulcast:send q;h` line and a rid RTP extension.
        let video = pli.map(|pli| {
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
            VideoTrack::new(mid, pli)
        });
        let (offer, pending) = change.apply().ok_or(SessionError::NoChanges)?;
        // One camera video m-line. A screen share will add a second,
        // `Screen`-tagged m-line to this offer; the SFU does not route it yet.
        let answer = signaller
            .offer(
                serde_json::to_value(&offer).map_err(|e| SessionError::Encode(e.to_string()))?,
                &[],
                &[VideoKind::Camera],
            )
            .map_err(SessionError::Signalling)?;
        accept_answer(&mut rtc, pending, answer)?;

        Ok(Self {
            rtc,
            socket,
            local: advertise,
            audio,
            video,
            connected: false,
            disconnected_at: None,
            pending: Vec::new(),
            stats: SendStats::default(),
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
        let time: MediaTime = Duration::from_millis(rtp_ms).into();

        if !self.connected {
            self.stats.audio_dropped_preconnect += 1;
            return false;
        }
        let Some(writer) = self.rtc.writer(self.audio) else {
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
        let time: MediaTime = Duration::from_millis(rtp_ms).into();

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

    /// Whether this session offered the video m-line.
    pub fn has_video(&self) -> bool {
        self.video.is_some()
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
                }
                true
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
