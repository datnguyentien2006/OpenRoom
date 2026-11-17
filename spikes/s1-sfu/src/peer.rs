//! A synthetic WebRTC endpoint used by the load generator.
//!
//! It speaks the same signalling as the browser (HTTP POST of a str0m SDP offer)
//! and the same media path (real UDP, real DTLS/SRTP), so the SFU cannot tell it
//! from a browser. It does not decode anything: payloads are synthetic but
//! correctly framed, which is all an SFU forwards.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use crate::sfu::Slot;
use str0m::change::SdpAnswer;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

pub struct Peer {
    pub rtc: Rtc,
    pub sock: UdpSocket,
    pub label: String,
    pub slots: Vec<(Mid, Slot)>,
    pub connected: bool,
    pub frames: u64,
    pub bytes: u64,
    pub gaps: u64,
    pub first_frame_at: Option<Instant>,
    pub started: Instant,
    pub keyframe_requested: bool,
}

impl Peer {
    /// Offer `shape` media slots to the SFU and complete signalling.
    pub fn connect(http_addr: &str, label: &str, shape: &[MediaKind]) -> Result<Peer, String> {
        let sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let local = sock.local_addr().map_err(|e| format!("local_addr: {e}"))?;

        let mut rtc = Rtc::builder().build();
        let cand = Candidate::host(local, "udp").map_err(|e| format!("candidate: {e}"))?;
        rtc.add_local_candidate(cand);

        let mut change = rtc.sdp_api();
        let mut slots: Vec<(Mid, Slot)> = Vec::new();
        let (mut v_ord, mut a_ord) = (0u32, 0u32);
        for kind in shape {
            let mid = change.add_media(*kind, Direction::SendRecv, None, None, None);
            // MediaAdded only fires for media the *remote* side added, so our own
            // slots have to be recorded here.
            let ord = if kind.is_video() {
                let o = v_ord;
                v_ord += 1;
                o
            } else {
                let o = a_ord;
                a_ord += 1;
                o
            };
            slots.push((mid, Slot { kind: *kind, ord }));
        }
        let (offer, pending) = change.apply().ok_or("no changes to offer")?;

        let body = serde_json::to_vec(&offer).map_err(|e| format!("serialize offer: {e}"))?;
        let path = format!("/offer?label={label}");
        let resp = http_post_json(http_addr, &path, &body)?;
        let answer: SdpAnswer =
            serde_json::from_slice(&resp).map_err(|e| format!("parse answer: {e}"))?;

        rtc.sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| format!("accept_answer: {e:?}"))?;

        Ok(Peer {
            rtc,
            sock,
            label: label.to_string(),
            slots,
            connected: false,
            frames: 0,
            bytes: 0,
            gaps: 0,
            first_frame_at: None,
            started: Instant::now(),
            keyframe_requested: false,
        })
    }

    fn mid_for(&self, slot: Slot) -> Option<Mid> {
        self.slots
            .iter()
            .find(|(_, s)| *s == slot)
            .map(|(m, _)| *m)
    }

    /// Write one depayloaded frame into a slot. Returns false if the slot or a
    /// matching codec is not available yet.
    pub fn write_frame(&mut self, slot: Slot, elapsed: Duration, data: Vec<u8>) -> bool {
        let Some(mid) = self.mid_for(slot) else {
            return false;
        };
        let want = if slot.kind.is_video() {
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
        let wallclock = Instant::now();
        let time: MediaTime = elapsed.into();
        writer.write(pt, wallclock, time, data).is_ok()
    }

    /// One iteration: read whatever arrived, drive the clock forward, drain output.
    /// Returns the instant str0m next needs attention.
    pub fn pump(&mut self, buf: &mut [u8], max_wait: Duration) -> Instant {
        let wait = max_wait.max(Duration::from_micros(200));
        let _ = self.sock.set_read_timeout(Some(wait));

        match self.sock.recv_from(buf) {
            Ok((n, source)) => {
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
                    if let Err(e) = self.rtc.handle_input(input) {
                        tracing::debug!(label = %self.label, "input error: {e:?}");
                    }
                }
            }
            Err(_) => {} // timeout or would-block: both mean "nothing arrived"
        }

        let now = Instant::now();
        let _ = self.rtc.handle_input(Input::Timeout(now));

        let mut deadline = now + Duration::from_millis(20);
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    deadline = t;
                    break;
                }
                Ok(Output::Transmit(t)) => {
                    let _ = self.sock.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(e)) => match e {
                    Event::MediaAdded(m) => {
                        let ord = self
                            .slots
                            .iter()
                            .filter(|(_, s)| s.kind == m.kind)
                            .count() as u32;
                        let slot = Slot { kind: m.kind, ord };
                        if self.mid_for(slot).is_none() {
                            self.slots.push((m.mid, slot));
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
                        self.bytes += d.data.len() as u64;
                    }
                    Event::Connected => self.connected = true,
                    Event::KeyframeRequest(_) => self.keyframe_requested = true,
                    Event::IceConnectionStateChange(s) => {
                        if s == str0m::IceConnectionState::Disconnected {
                            self.rtc.disconnect();
                        }
                    }
                    _ => {}
                },
                Err(e) => {
                    tracing::debug!(label = %self.label, "poll error: {e:?}");
                    self.rtc.disconnect();
                    break;
                }
            }
        }
        deadline
    }

    /// Pump until connected or the timeout expires.
    pub fn wait_connected(&mut self, timeout: Duration) -> bool {
        let mut buf = vec![0u8; 2048];
        let until = Instant::now() + timeout;
        while Instant::now() < until {
            if self.connected {
                return true;
            }
            self.pump(&mut buf, Duration::from_millis(5));
        }
        self.connected
    }
}

/// Minimal HTTP/1.1 POST with `Connection: close`. Avoids pulling a full HTTP
/// client into the spike for signalling that is already plain JSON.
pub fn http_post_json(addr: &str, path: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.write_all(body))
        .map_err(|e| format!("write: {e}"))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("read: {e}"))?;

    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed http response")?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status = head.lines().next().unwrap_or_default().to_string();
    if !status.contains(" 200 ") {
        let body = String::from_utf8_lossy(&raw[split + 4..]).to_string();
        return Err(format!("{status}: {body}"));
    }
    Ok(raw[split + 4..].to_vec())
}

// ---------------------------------------------------------------------------
// Synthetic payloads.
//
// These are valid RTP payload formats (Annex-B NAL units, Opus packets) so that
// str0m depacketizes and re-packetizes them exactly as it would real media.
// They are not decodable pictures, and the report says so.
// ---------------------------------------------------------------------------

const SPS: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x1f, 0x1a, 0x32, 0x35, 0x01, 0x40, 0x7a, 0x40, 0x3c,
    0x22, 0x11, 0xa8,
];
const PPS: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x68, 0x1a, 0x34, 0xe3, 0xc8];

/// Deterministic pseudo-random filler, so runs are comparable.
fn fill(buf: &mut Vec<u8>, len: usize, mut seed: u64) {
    buf.reserve(len);
    for _ in 0..len {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        buf.push((seed >> 33) as u8);
    }
}

/// One Annex-B access unit of roughly `target_bytes`.
pub fn h264_frame(seq: u64, target_bytes: usize, keyframe: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(target_bytes + 32);
    if keyframe {
        v.extend_from_slice(SPS);
        v.extend_from_slice(PPS);
    }
    v.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    v.push(if keyframe { 0x65 } else { 0x41 }); // IDR vs non-IDR slice
    let body = target_bytes.saturating_sub(v.len());
    fill(&mut v, body, seq ^ if keyframe { 0xdead_beef } else { 0 });
    v
}

/// One Opus packet of roughly `bytes`.
pub fn opus_frame(seq: u64, bytes: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(bytes);
    fill(&mut v, bytes.saturating_sub(1).max(1), seq ^ 0x5eed);
    // A plausible TOC byte: config 9 (20 ms), mono.
    let toc = 0x48u8;
    v.insert(0, toc);
    v
}

pub fn addr_of(s: &str) -> Option<SocketAddr> {
    s.parse().ok()
}

/// Minimal HTTP/1.1 GET, same rationale as `http_post_json`.
pub fn http_get_json(addr: &str, path: &str) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("read: {e}"))?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed http response")?;
    Ok(raw[split + 4..].to_vec())
}

pub fn peer_shape() -> [MediaKind; 2] {
    [MediaKind::Video, MediaKind::Audio]
}