//! Synthetic WebRTC endpoints for the S5 topology.
//!
//! A publisher sends two simulcast layers (`q` ~180p, `h` ~360p) plus Opus.
//! A subscriber offers one receive m-line per publisher it watches and counts
//! what actually arrives, per stream. Real DTLS/SRTP over real UDP, so the SFU
//! cannot tell these peers from browsers.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::format::Codec;
use str0m::media::{
    Direction, MediaKind, MediaTime, Mid, Rid, Simulcast, SimulcastLayer,
};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

pub const RID_Q: &str = "q";
pub const RID_H: &str = "h";

// ---------------------------------------------------------------------------
// Payloads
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
        buf.push((seed >> 33) as u8);
    }
}

/// Annex-B H.264 access unit. Encoded size is a parameter: the SFU forwards
/// payloads, so what matters is bytes per frame, not picture quality.
pub fn h264_frame(seq: u64, target_bytes: usize, keyframe: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(target_bytes + 32);
    if keyframe {
        v.extend_from_slice(SPS);
        v.extend_from_slice(PPS);
    }
    v.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    v.push(if keyframe { 0x65 } else { 0x41 });
    let pad = target_bytes.saturating_sub(v.len());
    fill(
        &mut v,
        pad,
        seq ^ if keyframe { 0xdead_beef } else { 0 },
    );
    v
}

pub fn opus_frame(seq: u64, bytes: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(bytes);
    fill(&mut v, bytes.saturating_sub(1).max(1), seq ^ 0x5eed);
    v.insert(0, 0x48);
    v
}

// ---------------------------------------------------------------------------
// One endpoint
// ---------------------------------------------------------------------------

pub struct Peer {
    pub rtc: Rtc,
    pub sock: UdpSocket,
    pub local: SocketAddr,
    pub label: String,
    pub connected: bool,
    disconnected_at: Option<Instant>,
    pub packets_out: u64,
    pub send_errors: u64,
    pub keyframe_requests: u64,
    pub timeouts: u64,
    pub kf_q: bool,
    pub kf_h: bool,
}

impl Peer {
    fn open(label: &str) -> Result<Self, String> {
        // A subscriber with 25 video streams plus audio is a 7-8 Mbit/s ingress;
        // the kernel's 200 KB default is a fraction of a millisecond of that, so
        // an unbuffered socket would measure the harness, not the SFU.
        let s = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .map_err(|e| format!("socket: {e}"))?;
        let _ = s.set_recv_buffer_size(4 * 1024 * 1024);
        let _ = s.set_send_buffer_size(1024 * 1024);
        s.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .map_err(|e| format!("bind: {e}"))?;
        let sock = UdpSocket::from(s);
        let local = sock.local_addr().map_err(|e| format!("local_addr: {e}"))?;
        let mut rtc = Rtc::builder().build();
        let cand = Candidate::host(local, "udp").map_err(|e| format!("candidate: {e}"))?;
        rtc.add_local_candidate(cand);
        Ok(Self {
            rtc,
            sock,
            local,
            label: label.to_string(),
            connected: false,
            disconnected_at: None,
            packets_out: 0,
            send_errors: 0,
            keyframe_requests: 0,
            timeouts: 0,
            kf_q: false,
            kf_h: false,
        })
    }

    fn finish_signalling(
        &mut self,
        http_addr: &str,
        path: &str,
        offer: str0m::change::SdpOffer,
        pending: SdpPendingOffer,
    ) -> Result<(), String> {
        let body = serde_json::to_vec(&offer).map_err(|e| format!("serialize: {e}"))?;
        let resp = http_post_json(http_addr, path, &body)?;
        let answer: SdpAnswer =
            serde_json::from_slice(&resp).map_err(|e| format!("parse answer: {e}"))?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| format!("accept_answer: {e:?}"))
    }

    /// One iteration: receive whatever is pending, advance the clock, drain
    /// output. Returns the instant str0m next needs attention.
    pub fn pump(&mut self, buf: &mut [u8], max_wait: Duration) -> Instant {
        self.pump_obs(buf, max_wait, |_, _, _| {})
    }

    /// Same, reporting each received access unit to `on_media`. The callback
    /// keeps counting allocation-free on the hot path.
    pub fn pump_obs<F>(&mut self, buf: &mut [u8], max_wait: Duration, mut on_media: F) -> Instant
    where
        F: FnMut(Mid, usize, bool),
    {
        let _ = self.sock.set_read_timeout(Some(max_wait.max(Duration::from_micros(100))));
        // Block for the first datagram, then drain whatever else queued up. One
        // recv per iteration would cap a 25-stream subscriber at the poll rate.
        let mut burst = 0usize;
        loop {
            match self.sock.recv_from(buf) {
                Ok((n, source)) => {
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
                        let _ = self.rtc.handle_input(input);
                    }
                }
                Err(_) => break, // timeout or would-block: nothing arrived
            }
            burst += 1;
            if burst == 1 {
                let _ = self.sock.set_nonblocking(true);
            }
            if burst >= 128 {
                break;
            }
        }
        if burst > 0 {
            let _ = self.sock.set_nonblocking(false);
        }

        let now = Instant::now();
        self.timeouts += 1;
        let _ = self.rtc.handle_input(Input::Timeout(now));

        let mut deadline = now + Duration::from_millis(20);
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    deadline = t;
                    break;
                }
                Ok(Output::Transmit(t)) => {
                    if self.sock.send_to(&t.contents, t.destination).is_ok() {
                        self.packets_out += 1;
                    } else {
                        self.send_errors += 1;
                    }
                }
                Ok(Output::Event(e)) => match e {
                    Event::MediaData(d) => {
                        on_media(d.mid, d.data.len(), d.contiguous);
                    }
                    Event::Connected => {
                        self.connected = true;
                        self.disconnected_at = None;
                    }
                    Event::KeyframeRequest(r) => {
                        self.keyframe_requests += 1;
                        match r.rid {
                            Some(rid) => {
                                let s: &str = &rid;
                                if s == RID_Q {
                                    self.kf_q = true;
                                } else if s == RID_H {
                                    self.kf_h = true;
                                }
                            }
                            None => {
                                self.kf_q = true;
                                self.kf_h = true;
                            }
                        }
                    }
                    Event::IceConnectionStateChange(s) => {
                        if s == IceConnectionState::Connected {
                            self.disconnected_at = None;
                        } else if s == IceConnectionState::Disconnected
                            && self.disconnected_at.is_none()
                        {
                            self.disconnected_at = Some(Instant::now());
                        }
                    }
                    _ => {}
                },
                Err(_) => {
                    self.rtc.disconnect();
                    break;
                }
            }
        }
        deadline
    }

    /// Advance the clock one step and drain output. str0m payloads at most **one**
    /// access unit per media per timeout, so a sender that writes N frames and
    /// polls once backlogs them and starts returning `WriteWithoutPoll` (which
    /// is really "send queue over 100 access units", not a poll problem). Calling
    /// this after every write keeps the queue at zero.
    pub fn flush(&mut self) {
        let now = Instant::now();
        self.timeouts += 1;
        let _ = self.rtc.handle_input(Input::Timeout(now));
        self.drain();
    }

    /// Drain pending output immediately. str0m requires a `poll_output()` between
    /// two writes on the same `Rtc` (otherwise the second returns
    /// `WriteWithoutPoll`), so a sender has to interleave them.
    pub fn drain(&mut self) {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(_)) => break,
                Ok(Output::Transmit(t)) => {
                    if self.sock.send_to(&t.contents, t.destination).is_ok() {
                        self.packets_out += 1;
                    } else {
                        self.send_errors += 1;
                    }
                }
                Ok(Output::Event(e)) => self.on_event(e),
                Err(_) => {
                    self.rtc.disconnect();
                    break;
                }
            }
        }
    }

    fn on_event(&mut self, e: Event) {
        match e {
            Event::Connected => {
                self.connected = true;
                self.disconnected_at = None;
            }
            Event::KeyframeRequest(r) => {
                self.keyframe_requests += 1;
                match r.rid {
                    Some(rid) => {
                        let s: &str = &rid;
                        if s == RID_Q {
                            self.kf_q = true;
                        } else if s == RID_H {
                            self.kf_h = true;
                        }
                    }
                    None => {
                        self.kf_q = true;
                        self.kf_h = true;
                    }
                }
            }
            Event::IceConnectionStateChange(s) => {
                if s == IceConnectionState::Connected {
                    self.disconnected_at = None;
                } else if s == IceConnectionState::Disconnected && self.disconnected_at.is_none() {
                    self.disconnected_at = Some(Instant::now());
                }
            }
            _ => {}
        }
    }

    fn write_media(
        &mut self,
        mid: Mid,
        rid: Option<Rid>,
        codec: Codec,
        elapsed: Duration,
        data: Vec<u8>,
    ) -> Result<(), String> {
        let res = {
            let Some(w) = self.rtc.writer(mid) else {
                return Err("no writer for mid".into());
            };
            let Some(params) = w.payload_params().find(|p| p.spec().codec == codec) else {
                return Err(format!("no payload params for {codec:?}"));
            };
            let pt = params.pt();
            let time: MediaTime = elapsed.into();
            let w = match rid {
                Some(r) => w.rid(r),
                None => w,
            };
            w.write(pt, Instant::now(), time, data)
                .map_err(|e| format!("{e:?}"))
        };
        if res.is_ok() {
            self.flush();
        }
        res
    }
}

// ---------------------------------------------------------------------------
// Publisher
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct LayerCfg {
    pub fps: u32,
    pub audio_pps: u32,
    pub q_bytes: usize,
    pub h_bytes: usize,
    pub audio_bytes: usize,
    /// Synthetic IDR every N frames on each layer, on top of PLI/FIR.
    pub kf_every: u64,
}

pub struct Publisher {
    pub peer: Peer,
    pub video_mid: Mid,
    pub audio_mid: Mid,
    pub start: Instant,
    pub sent_q: u64,
    pub sent_h: u64,
    pub sent_audio: u64,
    pub kf_q_sent: u64,
    pub kf_h_sent: u64,
    pub err_q: u64,
    pub err_h: u64,
    pub err_audio: u64,
    pub err_last: String,
}

impl Publisher {
    pub fn connect(http_addr: &str, label: &str) -> Result<Self, String> {
        let mut peer = Peer::open(label)?;
        let mut change = peer.rtc.sdp_api();
        let mut simulcast = Simulcast::new();
        simulcast.add_send_layer(SimulcastLayer::new(RID_Q));
        simulcast.add_send_layer(SimulcastLayer::new(RID_H));
        let video_mid = change.add_media(
            MediaKind::Video,
            Direction::SendOnly,
            Some(format!("{label}-v")),
            Some(format!("{label}-v")),
            Some(simulcast),
        );
        let audio_mid = change.add_media(
            MediaKind::Audio,
            Direction::SendOnly,
            Some(format!("{label}-a")),
            Some(format!("{label}-a")),
            None,
        );
        let (offer, pending) = change.apply().ok_or("no changes to offer")?;
        peer.finish_signalling(
            http_addr,
            &format!("/offer?role=pub&label={label}"),
            offer,
            pending,
        )?;
        Ok(Self {
            peer,
            video_mid,
            audio_mid,
            start: Instant::now(),
            sent_q: 0,
            sent_h: 0,
            sent_audio: 0,
            kf_q_sent: 0,
            kf_h_sent: 0,
            err_q: 0,
            err_h: 0,
            err_audio: 0,
            err_last: String::new(),
        })
    }

    /// Send whatever is due. One frame per layer per call, so a stalled process
    /// does not produce a catch-up burst that distorts the measurement.
    pub fn tick(&mut self, now: Instant, cfg: &LayerCfg) {
        let elapsed = now.duration_since(self.start);
        let due_video = (elapsed.as_secs_f64() * cfg.fps as f64) as u64;

        if due_video > self.sent_q {
            let kf = self.peer.kf_q || self.sent_q % cfg.kf_every.max(1) == 0;
            let data = h264_frame(self.sent_q, cfg.q_bytes, kf);
            match self.peer.write_media(
                self.video_mid,
                Some(Rid::from(RID_Q)),
                Codec::H264,
                elapsed,
                data,
            ) {
                Ok(()) => {
                    self.sent_q += 1;
                    self.peer.kf_q = false;
                    if kf {
                        self.kf_q_sent += 1;
                    }
                }
                Err(e) => {
                    self.err_q += 1;
                    self.err_last = format!("q: {e}");
                }
            }
        }
        if due_video > self.sent_h {
            let kf = self.peer.kf_h || self.sent_h % cfg.kf_every.max(1) == 0;
            let data = h264_frame(self.sent_h, cfg.h_bytes, kf);
            match self.peer.write_media(
                self.video_mid,
                Some(Rid::from(RID_H)),
                Codec::H264,
                elapsed,
                data,
            ) {
                Ok(()) => {
                    self.sent_h += 1;
                    self.peer.kf_h = false;
                    if kf {
                        self.kf_h_sent += 1;
                    }
                }
                Err(e) => {
                    self.err_h += 1;
                    self.err_last = format!("h: {e}");
                }
            }
        }
        let due_audio = (elapsed.as_secs_f64() * cfg.audio_pps as f64) as u64;
        // Audio is inelastic: the tick loop runs at the video frame rate, so at
        // most one audio frame may become due per tick. Send every frame that is
        // due rather than one, otherwise the publisher silently runs at
        // `video_fps` audio frames per second instead of `audio_pps`.
        while self.sent_audio < due_audio {
            let data = opus_frame(self.sent_audio, cfg.audio_bytes);
            match self
                .peer
                .write_media(self.audio_mid, None, Codec::Opus, elapsed, data)
            {
                Ok(()) => self.sent_audio += 1,
                Err(e) => {
                    self.err_audio += 1;
                    self.err_last = format!("a: {e}");
                    break;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Subscriber
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
pub struct Stream {
    pub frames: u64,
    pub bytes: u64,
    pub gaps: u64,
    pub first_at: Option<Instant>,
}

pub struct Subscriber {
    pub peer: Peer,
    /// Receive m-line -> publisher index, in offer order.
    pub mid_to_k: HashMap<Mid, usize>,
    pub start: Instant,
}

impl Subscriber {
    pub fn connect(
        http_addr: &str,
        label: &str,
        publishers: &[String],
        audio: bool,
    ) -> Result<Self, String> {
        let mut peer = Peer::open(label)?;
        let mut change = peer.rtc.sdp_api();
        let mut mid_to_k = HashMap::new();
        // Video m-lines first, then audio, so per-kind ordinal k refers to
        // publishers[k] on the SFU side too.
        for k in 0..publishers.len() {
            let mid = change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            mid_to_k.insert(mid, k);
        }
        if audio {
            for _ in 0..publishers.len() {
                // Offered so the SFU can fan out audio too; not counted here,
                // so it stays out of the per-stream video bookkeeping.
                change.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
            }
        }
        let (offer, pending) = change.apply().ok_or("no changes to offer")?;
        let subs = publishers.join(",");
        let path = format!("/offer?role=sub&label={label}&subs={subs}");
        peer.finish_signalling(http_addr, &path, offer, pending)?;
        Ok(Self {
            peer,
            mid_to_k,
            start: Instant::now(),
        })
    }
}

// ---------------------------------------------------------------------------
// Minimal HTTP client — signalling is plain JSON over localhost
// ---------------------------------------------------------------------------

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
    stream.read_to_end(&mut raw).map_err(|e| format!("read: {e}"))?;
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

pub fn http_get(addr: &str, path: &str) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| format!("read: {e}"))?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed http response")?;
    Ok(raw[split + 4..].to_vec())
}