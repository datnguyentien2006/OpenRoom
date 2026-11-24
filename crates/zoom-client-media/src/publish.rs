//! The send session: this client as a str0m *publisher*, against the SFU.
//!
//! The receive half ([`crate::session::Subscriber`]) subscribes to everyone
//! else; this is the other half of one participant's presence: one `sendonly`
//! audio m-line offered through a [`Signaller`], the answer applied, and a plain
//! blocking pump over a real UDP socket. It sends audio only — the video
//! publisher (simulcast `q`/`h`, keyframes, NACK) is Step 4 and a different
//! module, because a video sender has policy (layers, bitrate, keyframe
//! handling) that an audio sender does not.
//!
//! Three things are deliberate, and they mirror the receive session:
//!
//! - **Blocking, not async.** The media thread blocks in [`Sender::pump`] with a
//!   timeout; the UI thread never waits on it (ADR-0023).
//! - **The payload is opaque here.** This module moves Opus packets; it does not
//!   know a codec from a keyframe. Encoding is [`crate::audio`], the microphone
//!   is [`crate::playback::AudioCapture`], and the policy between them is
//!   [`crate::send`], so a transport bug cannot hide behind the codec.
//! - **Written before connected is counted, not pretended.** str0m drops media
//!   written before ICE and DTLS are up; [`SendStats::audio_dropped`] says how
//!   much, rather than the sender reporting packets the wire never saw.

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc};

use crate::session::{SessionError, Signaller, accept_answer, bind_socket, local_ip_for};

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

/// A publisher session: one UDP socket, one str0m instance, one audio track.
pub struct Sender {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    audio: Mid,
    connected: bool,
    /// When ICE last said `Disconnected`, if it has not recovered since.
    disconnected_at: Option<Instant>,
    /// Events str0m raised that the caller has not been handed yet. Kept here so
    /// an event raised during a `write_audio`'s flush is not lost before the next
    /// `pump`.
    pending: Vec<Event>,
    stats: SendStats,
}

impl Sender {
    /// Offer one `sendonly` audio m-line and complete the answer exchange.
    ///
    /// The app's [`Signaller`] must post this as a *publisher* offer
    /// (`OfferBody::kind = "pub"`); the server ignores the wanted list for a
    /// publisher, so none is passed.
    pub fn connect<S: Signaller + ?Sized>(signaller: &S) -> Result<Self, SessionError> {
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
        let (offer, pending) = change.apply().ok_or(SessionError::NoChanges)?;
        let answer = signaller
            .offer(
                serde_json::to_value(&offer).map_err(|e| SessionError::Encode(e.to_string()))?,
                &[],
            )
            .map_err(SessionError::Signalling)?;
        accept_answer(&mut rtc, pending, answer)?;

        Ok(Self {
            rtc,
            socket,
            local: advertise,
            audio,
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
                if self.rtc.handle_input(input).is_err() {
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
