//! One synthetic endpoint, as two str0m sessions: the product separates the
//! publishing offer from the subscribing one (`kind: "pub" | "sub"` at
//! `POST /api/rooms/{id}/offer`), and each becomes its own SFU client. The
//! harness does the same, exchanging SDP with the media thread directly instead
//! of over HTTP.
//!
//! Nothing here decodes media. The payloads are correctly framed H.264 Annex-B
//! access units and Opus packets, which is all an SFU forwards.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use str0m::change::SdpAnswer;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

/// A pending negotiation: str0m's handle for the offer the SFU is answering.
pub type Pending = str0m::change::SdpPendingOffer;

pub struct Leg {
    pub rtc: Rtc,
    pub sock: UdpSocket,
    pub connected: bool,
    pub frames: u64,
    pub video_frames: u64,
    pub audio_frames: u64,
    pub datagrams: u64,
    pub bytes: u64,
    pub gaps: u64,
    pub first_frame_at: Option<Instant>,
    pub keyframe_requested: bool,
    /// The m-lines this endpoint writes into, by kind and ordinal.
    mids: Vec<(Mid, MediaKind, u32)>,
}

impl Leg {
    fn new() -> Result<Leg, String> {
        // 8 MB receive buffer, the same size the SFU sets: a default 200 KB is
        // the *client's* kernel dropping packets, which would read as SFU loss.
        let s = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .map_err(|e| format!("socket: {e}"))?;
        s.set_recv_buffer_size(8 * 1024 * 1024)
            .map_err(|e| format!("rcvbuf: {e}"))?;
        s.bind(
            &"127.0.0.1:0"
                .parse::<std::net::SocketAddr>()
                .unwrap()
                .into(),
        )
        .map_err(|e| format!("bind: {e}"))?;
        let sock: UdpSocket = s.into();
        let local = sock.local_addr().map_err(|e| format!("local_addr: {e}"))?;
        let mut rtc = Rtc::builder().build();
        let cand = Candidate::host(local, "udp").map_err(|e| format!("candidate: {e}"))?;
        rtc.add_local_candidate(cand);
        Ok(Leg {
            rtc,
            sock,
            connected: false,
            frames: 0,
            video_frames: 0,
            audio_frames: 0,
            datagrams: 0,
            bytes: 0,
            gaps: 0,
            first_frame_at: None,
            keyframe_requested: false,
            mids: Vec::new(),
        })
    }

    /// A publisher's offer: one video m-line carrying two simulcast layers
    /// (`q`, `h`, the names the SFU's policy selects by) and one audio m-line.
    pub fn publisher() -> Result<(Leg, str0m::change::SdpOffer, Pending), String> {
        let mut leg = Leg::new()?;
        let mut sim = str0m::media::Simulcast::new();
        sim.add_send_layer(str0m::media::SimulcastLayer::new("q"));
        sim.add_send_layer(str0m::media::SimulcastLayer::new("h"));
        let mut change = leg.rtc.sdp_api();
        let v = change.add_media(MediaKind::Video, Direction::SendRecv, None, None, Some(sim));
        let a = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        leg.mids.push((v, MediaKind::Video, 0));
        leg.mids.push((a, MediaKind::Audio, 0));
        let (offer, pending) = change.apply().ok_or("no changes to offer")?;
        Ok((leg, offer, pending))
    }

    /// A subscriber's offer: one video and one audio m-line per publisher it
    /// wants, **all the videos first, then all the audios** — the SFU binds the
    /// k-th video m-line to `wanted[k]` and the k-th audio to that same route.
    pub fn subscriber(wanted: usize) -> Result<(Leg, str0m::change::SdpOffer, Pending), String> {
        let mut leg = Leg::new()?;
        let mut change = leg.rtc.sdp_api();
        for _ in 0..wanted {
            change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        }
        for _ in 0..wanted {
            change.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        }
        let (offer, pending) = change.apply().ok_or("no changes to offer")?;
        Ok((leg, offer, pending))
    }

    pub fn accept(&mut self, pending: Pending, answer: SdpAnswer) -> Result<(), String> {
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| format!("accept_answer: {e:?}"))
    }

    fn mid_for(&self, kind: MediaKind, ord: u32) -> Option<Mid> {
        self.mids
            .iter()
            .find(|(_, k, o)| *k == kind && *o == ord)
            .map(|(m, _, _)| *m)
    }

    /// Write one payload into a slot. Returns false until that m-line has a
    /// matching codec, which is what makes the first seconds of a run silent.
    /// `rid` selects the simulcast layer; audio ignores it.
    pub fn write_frame(
        &mut self,
        kind: MediaKind,
        elapsed: Duration,
        data: Vec<u8>,
        rid: Option<str0m::media::Rid>,
    ) -> bool {
        let Some(mid) = self.mid_for(kind, 0) else {
            return false;
        };
        let want = if kind.is_video() {
            Codec::H264
        } else {
            Codec::Opus
        };
        let Some(writer) = self.rtc.writer(mid) else {
            return false;
        };
        let Some(params) = writer.payload_params().find(|p| p.spec().codec == want) else {
            return false;
        };
        let pt = params.pt();
        let writer = match rid {
            Some(r) => writer.rid(r),
            None => writer,
        };
        writer
            .write(pt, Instant::now(), MediaTime::from(elapsed), data)
            .is_ok()
    }

    /// One iteration: read whatever arrived, drive the clock, drain output.
    /// Returns the instant str0m next needs attention.
    pub fn pump(&mut self, buf: &mut [u8], max_wait: Duration) -> Instant {
        let wait = max_wait.max(Duration::from_micros(200));
        let _ = self.sock.set_read_timeout(Some(wait));

        // Drain everything queued, not one datagram: a burst left in the kernel
        // buffer is a burst the SFU cannot answer until the next tick.
        while let Ok((n, source)) = self.sock.recv_from(buf) {
            self.datagrams += 1;
            if let Ok(contents) = buf[..n].try_into() {
                let input = Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.sock.local_addr().unwrap(),
                        contents,
                    },
                );
                let _ = self.rtc.handle_input(input);
            }
        }

        let now = Instant::now();

        // str0m payloads at most one queued access unit per media per
        // `Input::Timeout`, and reports a timeout that has already passed while
        // it still has work queued (this is S5's bug #1, met again here: a
        // publisher with two video rids on one m-line got exactly half its
        // frames onto the wire until this loop was added). Keep feeding the
        // clock and draining until str0m asks for a future instant.
        let mut deadline = now + Duration::from_millis(20);
        'rounds: for _ in 0..64 {
            let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
            let mut more = false;
            loop {
                match self.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        if t <= Instant::now() {
                            more = true; // queued work remains
                        } else {
                            deadline = t;
                        }
                        break;
                    }
                    Ok(Output::Transmit(t)) => {
                        let _ = self.sock.send_to(&t.contents, t.destination);
                    }
                    Ok(Output::Event(e)) => match e {
                        Event::MediaAdded(m) => {
                            if !self.mids.iter().any(|(mid, _, _)| *mid == m.mid) {
                                let ord = self.mids.iter().filter(|(_, k, _)| *k == m.kind).count()
                                    as u32;
                                self.mids.push((m.mid, m.kind, ord));
                            }
                        }
                        Event::MediaData(d) => {
                            if self.first_frame_at.is_none() {
                                self.first_frame_at = Some(Instant::now());
                            }
                            if !d.contiguous {
                                self.gaps += 1;
                            }
                            self.frames += 1;
                            if d.params.spec().codec.is_video() {
                                self.video_frames += 1;
                            } else {
                                self.audio_frames += 1;
                            }
                            self.bytes += d.data.len() as u64;
                        }
                        Event::Connected => self.connected = true,
                        Event::KeyframeRequest(_) => self.keyframe_requested = true,
                        Event::IceConnectionStateChange(
                            str0m::IceConnectionState::Disconnected,
                        ) => {
                            self.rtc.disconnect();
                        }
                        _ => {}
                    },
                    Err(_) => {
                        self.rtc.disconnect();
                        break 'rounds;
                    }
                }
            }
            if !more {
                break;
            }
        }
        deadline
    }
}

// ---------------------------------------------------------------------------
// Synthetic payloads: valid RTP payload formats, not decodable pictures. The
// report says so.
// ---------------------------------------------------------------------------

const SPS: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x1f, 0x1a, 0x32, 0x35, 0x01, 0x40, 0x7a, 0x40, 0x3c,
    0x22, 0x11, 0xa8,
];
const PPS: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x68, 0x1a, 0x34, 0xe3, 0xc8];

fn fill(buf: &mut Vec<u8>, len: usize, mut seed: u64) {
    buf.reserve(len);
    for _ in 0..len {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        // No zero bytes: H.264 escapes the start-code pattern (0x000001) with
        // emulation-prevention bytes, and random filler without that rule
        // eventually carries one. The depacketizer then splits the access unit
        // on the bogus NAL header — here a type-27 header, which str0m rejects
        // outright, so the run ends with every publisher killed mid-frame.
        buf.push(((seed >> 33) as u8) | 1);
    }
}

/// One Annex-B access unit of roughly `target_bytes`.
pub fn h264_frame(seq: u64, target_bytes: usize, keyframe: bool, salt: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(target_bytes + 32);
    if keyframe {
        v.extend_from_slice(SPS);
        v.extend_from_slice(PPS);
    }
    v.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    v.push(if keyframe { 0x65 } else { 0x41 });
    let body = target_bytes.saturating_sub(v.len());
    fill(
        &mut v,
        body,
        seq ^ salt ^ if keyframe { 0xdead_beef } else { 0 },
    );
    v
}

/// One Opus packet of roughly `bytes`.
pub fn opus_frame(seq: u64, bytes: usize, salt: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(bytes);
    fill(&mut v, bytes.saturating_sub(1).max(1), seq ^ salt ^ 0x5eed);
    v.insert(0, 0x48u8); // config 9 (20 ms), mono
    v
}
