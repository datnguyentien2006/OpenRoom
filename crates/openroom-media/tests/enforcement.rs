//! Media-plane enforcement, driven by real str0m endpoints over real loopback
//! UDP — the same synthetic-peer harness the S1/S5 spikes used, pointed at the
//! product SFU (`openroom_media::spawn`) instead of the spike's.
//!
//! Two rules are proved here at the RTP level rather than by reading roster
//! flags:
//!
//! * a host-muted publisher's audio stops being forwarded even though the
//!   publisher keeps sending it (the client's cooperation is not required);
//! * a removed publisher's session is torn down in the SFU: the session is
//!   reaped, its routes are dropped, and nothing further is forwarded.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use openroom_media::{Config, MediaHandle, Role, VideoKind};
use openroom_proto::canvas::{
    BoardAction, CanvasMsg, CanvasObjectData, CanvasScope, ClearMode, NormPoint, StrokeStyle,
    ToolKind, encode_annotation_control, encode_board_clear, encode_board_control,
    encode_laser_move, encode_object_commit, encode_object_commit_broadcast, encode_object_erase,
    encode_resync_request,
};
use openroom_proto::datachannel::{
    DataChannelKind, DataChannelMsg, ReactionKind, encode_reaction_send, sender_id_for_participant,
};
use openroom_proto::files::{
    FILE_CHUNK_SIZE, FileAbortReason, FileMsg, MAX_CREDITS_PER_TRANSFER, WithdrawReason,
    decode as decode_file, encode_file_chunk, encode_file_complete, encode_file_offer_send,
    encode_file_pull_start,
};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::format::Codec;
use str0m::media::{
    Direction, KeyframeRequestKind, MediaKind, Mid, Rid, Simulcast, SimulcastLayer,
};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

/// One heavy test at a time: every test in this binary drives real UDP
/// sockets, str0m handshakes and the SFU's single media thread. Run all at
/// once on a loaded host and the DTLS handshakes starve (the documented
/// flake: ICE Completed, never connected). Serializing the suite keeps each
/// handshake's timing deterministic; the runtime stays bounded by the tests
/// themselves.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

/// A synthetic endpoint: real DTLS/SRTP, synthetic payloads. It does not
/// decode anything, which is all an SFU needs forwarded.
struct Peer {
    rtc: Rtc,
    sock: UdpSocket,
    label: String,
    /// Our own audio m-line — where a publisher writes and a subscriber
    /// receives (the spike's slot model: same ordered media set everywhere).
    own_audio: Option<Mid>,
    /// Our own video m-line, same slot model.
    own_video: Option<Mid>,
    /// The simulcast rids this peer writes video on, when it offered simulcast.
    /// Empty for a plain publisher, which is never video-forwarded (no rid).
    own_rids: Vec<Rid>,
    audio_frames_in: u64,
    video_frames_in: u64,
    written: u64,
    connected: bool,
    /// str0m ICE state as last reported, for a failure message that can tell
    /// a handshake that never started from one that stalled mid-check.
    ice_state: Option<str0m::IceConnectionState>,

    /// Every video and audio mid this peer offered. The SFU binds a subscriber's
    /// wanted list to these m-lines, but the order the browser-shaped offer
    /// serialises them in is not the order `add_media` was called, so receive
    /// accounting classifies by membership rather than by "the first slot".
    video_mids: Vec<Mid>,
    audio_mids: Vec<Mid>,
    /// Data channels this peer has seen open, `(id, label)` from
    /// `Event::ChannelOpen` — the peer-created channels it is waiting on
    /// in the data-channel tests. Presence here means open (the creating
    /// side sees the event on the DCEP ack, the receiving side on the
    /// DCEP open), unlike the id `add_channel_with_config` returned at
    /// offer time, which only proves intent.
    channels: Vec<(ChannelId, String)>,
    /// Every data-channel payload received, `(label, bytes)` with the
    /// label resolved from `channels` at receipt time (empty if the
    /// channel was never recorded open here).
    received_dcs: Vec<(String, Vec<u8>)>,
}

impl Peer {
    /// One video and one audio m-line (the `connect` shape) plus the given
    /// data channels, accepted into `room` so the SFU's room-scoped
    /// data-channel fan-out applies to this peer.
    async fn connect_dc(
        handle: &MediaHandle,
        label: &str,
        role: Role,
        wanted: Vec<String>,
        room: &str,
        dc_kinds: &[DataChannelKind],
    ) -> Peer {
        Peer::connect_inner(handle, label, role, wanted, false, 1, room, dc_kinds).await
    }

    // A test connector: each parameter is one independent facet of the offer
    // (role, media shape, room, channels); a config struct would only rename
    // the list.
    #[allow(clippy::too_many_arguments)]
    async fn connect_inner(
        handle: &MediaHandle,
        label: &str,
        role: Role,
        wanted: Vec<String>,
        simulcast: bool,
        slots: usize,
        room: &str,
        dc_kinds: &[DataChannelKind],
    ) -> Peer {
        // 8 MB receive buffer, the size `spikes/s6-load` sets: a default 200 KB
        // drops a forwarded video burst in the kernel, which reads as loss the
        // SFU did not cause.
        let raw = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .expect("socket");
        raw.set_recv_buffer_size(8 * 1024 * 1024).expect("rcvbuf");
        raw.bind(
            &"127.0.0.1:0"
                .parse::<std::net::SocketAddr>()
                .unwrap()
                .into(),
        )
        .expect("bind loopback");
        let sock: UdpSocket = raw.into();
        let local = sock.local_addr().unwrap();

        let mut rtc = Rtc::builder().build();
        let cand = Candidate::host(local, "udp").expect("host candidate");
        rtc.add_local_candidate(cand);

        // A subscriber receives; only a publisher sends. Offering RecvOnly for a
        // subscriber is the shape a browser and the s6-load harness both use.
        let dir = if role == Role::Sub {
            Direction::RecvOnly
        } else {
            Direction::SendRecv
        };
        let mut change = rtc.sdp_api();
        let mut own_audio = None;
        let mut own_video = None;
        let mut own_rids: Vec<Rid> = Vec::new();
        let mut video_mids: Vec<Mid> = Vec::new();
        let mut audio_mids: Vec<Mid> = Vec::new();
        for kind in [MediaKind::Video, MediaKind::Audio] {
            for slot in 0..slots {
                let sim = if simulcast && kind.is_video() && slot == 0 {
                    let mut s = Simulcast::new();
                    s.add_send_layer(SimulcastLayer::new("q"));
                    s.add_send_layer(SimulcastLayer::new("h"));
                    Some(s)
                } else {
                    None
                };
                let mid = change.add_media(kind, dir, None, None, sim);
                if kind.is_audio() {
                    own_audio.get_or_insert(mid);
                    audio_mids.push(mid);
                } else {
                    own_video.get_or_insert(mid);
                    video_mids.push(mid);
                    if simulcast && own_rids.is_empty() {
                        // Both advertised rids; the room's policy picks one per
                        // receiver (a small room promotes every stream to `h`),
                        // so the publisher writes on both.
                        own_rids.push(Rid::from("q"));
                        own_rids.push(Rid::from("h"));
                    }
                }
            }
        }
        // Data channels are added before the offer is applied: the first
        // one puts the `m=application` section in the SDP, the rest ride
        // DCEP on the same SCTP association. The SCTP shape is the kind's
        // own declaration (ordered / retransmit budget), so the harness
        // cannot drift from the protocol table.
        for dc_kind in dc_kinds {
            let config = ChannelConfig {
                label: dc_kind.label().to_string(),
                ordered: dc_kind.ordered(),
                reliability: match dc_kind.max_retransmits() {
                    Some(retransmits) => Reliability::MaxRetransmits { retransmits },
                    None => Reliability::Reliable,
                },
                ..Default::default()
            };
            change.add_channel_with_config(config);
        }
        let (offer, pending) = change.apply().expect("offer changes");

        let answer = handle
            .accept_kinds(offer, role, label.to_string(), wanted, Vec::new(), room)
            .await
            .expect("sfu accepted the offer");
        rtc.sdp_api()
            .accept_answer(pending, answer)
            .expect("accept answer");

        Peer {
            rtc,
            sock,
            label: label.to_string(),
            own_audio,
            own_video,
            own_rids,
            audio_frames_in: 0,
            video_frames_in: 0,
            written: 0,
            connected: false,
            ice_state: None,
            video_mids,
            audio_mids,
            channels: Vec::new(),
            received_dcs: Vec::new(),
        }
    }

    /// One pump: socket -> rtc, clock forward, drain output (relaying
    /// transmits over UDP). Returns whether the session is still alive.
    fn pump(&mut self) -> bool {
        let mut buf = vec![0u8; 2048];
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(1)));
        // Drain everything queued, not one datagram: a burst left in the kernel
        // buffer is a burst str0m cannot depayload until the next tick, and a
        // video access unit split across packets is dropped whole if its tail is
        // still in the socket. `spikes/s6-load`'s Leg::pump does the same.
        while let Ok((n, source)) = self.sock.recv_from(&mut buf) {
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
        if self
            .rtc
            .handle_input(Input::Timeout(Instant::now()))
            .is_err()
        {
            return false;
        }
        // str0m payloads at most one queued access unit per media per
        // `Input::Timeout`, then reports a deadline already in the past while it
        // still has work queued. Draining that backlog needs repeated clock
        // ticks, not one — `spikes/s6-load`'s Leg::pump does the same, and
        // without it a two-rid video publisher flushes only half its frames.
        for _ in 0..64 {
            let mut more = false;
            loop {
                match self.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        if t <= Instant::now() {
                            more = true;
                        }
                        break;
                    }
                    Ok(Output::Transmit(t)) => {
                        let _ = self.sock.send_to(&t.contents, t.destination);
                    }
                    Ok(Output::Event(e)) => match e {
                        Event::MediaData(d) => {
                            if self.audio_mids.contains(&d.mid) {
                                self.audio_frames_in += 1;
                            } else if self.video_mids.contains(&d.mid) {
                                self.video_frames_in += 1;
                            }
                        }
                        Event::Connected => self.connected = true,
                        Event::IceConnectionStateChange(s) => self.ice_state = Some(s),
                        Event::ChannelOpen(id, dc_label) => {
                            if !self.channels.iter().any(|(cid, _)| *cid == id) {
                                self.channels.push((id, dc_label));
                            }
                        }
                        Event::ChannelClose(id) => {
                            self.channels.retain(|(cid, _)| *cid != id);
                        }
                        Event::ChannelData(cd) => {
                            let dc_label = self
                                .channels
                                .iter()
                                .find(|(cid, _)| *cid == cd.id)
                                .map(|(_, label)| label.clone())
                                .unwrap_or_default();
                            self.received_dcs.push((dc_label, cd.data));
                        }
                        _ => {}
                    },
                    Err(_) => return false,
                }
            }
            if !more {
                break;
            }
            if self
                .rtc
                .handle_input(Input::Timeout(Instant::now()))
                .is_err()
            {
                return false;
            }
        }
        true
    }

    /// Write one 20 ms Opus access unit into our sending audio mid.
    fn write_audio(&mut self, seq: u64, started: Instant) {
        let Some(mid) = self.own_audio else { return };
        let Some(w) = self.rtc.writer(mid) else {
            return;
        };
        let pt = w
            .payload_params()
            .find(|p| p.spec().codec == Codec::Opus)
            .map(|p| p.pt());
        let Some(pt) = pt else { return };
        // A plausible Opus packet: TOC config 9 (20 ms, mono) + filler.
        let mut data = vec![0x48u8];
        data.resize(64, (seq * 31 % 251) as u8);
        if w.write(pt, Instant::now(), started.elapsed().into(), data)
            .is_ok()
        {
            self.written += 1;
        }
    }

    /// Write one Annex-B H.264 access unit into our sending video mid, on every
    /// advertised simulcast rid. `keyframe` writes NAL type 5 (IDR), which is
    /// what clears a subscriber route's initial keyframe gate. Returns whether
    /// at least one rid accepted the write.
    fn write_video(&mut self, seq: u64, keyframe: bool, started: Instant) -> bool {
        let Some(mid) = self.own_video else {
            return false;
        };
        let rids = self.own_rids.clone();
        let mut wrote = false;
        for rid in rids {
            let Some(w) = self.rtc.writer(mid) else {
                continue;
            };
            let Some(pt) = w
                .payload_params()
                .find(|p| p.spec().codec == Codec::H264)
                .map(|p| p.pt())
            else {
                continue;
            };
            let writer = w.rid(rid);
            let data = h264_frame(seq, 1200, keyframe);
            if writer
                .write(pt, Instant::now(), started.elapsed().into(), data)
                .is_ok()
            {
                wrote = true;
            }
        }
        wrote
    }

    /// Write arbitrary bytes into our sending audio mid. Opus has no NAL
    /// framing, so "malformed" here means a payload no decoder would accept;
    /// the SFU must forward or drop it, never panic or kill the session.
    fn write_audio_raw(&mut self, data: Vec<u8>, started: Instant) -> bool {
        let Some(mid) = self.own_audio else {
            return false;
        };
        let Some(w) = self.rtc.writer(mid) else {
            return false;
        };
        let pt = w
            .payload_params()
            .find(|p| p.spec().codec == Codec::Opus)
            .map(|p| p.pt());
        let Some(pt) = pt else { return false };
        w.write(pt, Instant::now(), started.elapsed().into(), data)
            .is_ok()
    }

    /// Write one raw Annex-B access unit into our sending video mid. Used to
    /// hand the SFU a payload it must reject without rejecting the session.
    fn write_video_raw(&mut self, data: Vec<u8>, started: Instant) -> bool {
        let Some(mid) = self.own_video else {
            return false;
        };
        let Some(w) = self.rtc.writer(mid) else {
            return false;
        };
        let pt = w
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt());
        let Some(pt) = pt else { return false };
        w.write(pt, Instant::now(), started.elapsed().into(), data)
            .is_ok()
    }

    /// The open channel id for `label`, if this peer has seen it open.
    fn dc_id(&self, label: &str) -> Option<ChannelId> {
        self.channels
            .iter()
            .find(|(_, l)| l == label)
            .map(|(id, _)| *id)
    }

    /// Whether the channel named `label` has been seen open.
    fn dc_is_open(&self, label: &str) -> bool {
        self.dc_id(label).is_some()
    }

    /// Write one binary payload on the open channel named `label`. False
    /// when the channel is not (yet) open here or str0m refuses the write
    /// — both are harness states the caller asserts on, not SFU behaviour.
    fn send_dc(&mut self, label: &str, data: &[u8]) -> bool {
        let Some(id) = self.dc_id(label) else {
            return false;
        };
        match self.rtc.channel(id) {
            Some(mut channel) => channel.write(true, data).is_ok(),
            None => false,
        }
    }

    /// The reaction broadcasts this peer received on `or-rel`, decoded.
    /// A payload that does not decode as a broadcast is not a broadcast
    /// the SFU fanned out, so it does not count here.
    fn dc_broadcasts(&self) -> Vec<DataChannelMsg> {
        self.received_dcs
            .iter()
            .filter(|(label, _)| label == "or-rel")
            .filter_map(|(_, data)| {
                openroom_proto::datachannel::decode(DataChannelKind::Reliable, data).ok()
            })
            .filter(|msg| matches!(msg, DataChannelMsg::ReactionBroadcast { .. }))
            .collect()
    }
}

/// One Annex-B H.264 access unit of roughly `target_bytes`. A keyframe carries
/// the SPS and PPS before the IDR, and the filler never emits a zero byte — the
/// `0x000001` start-code pattern inside random filler splits the access unit on
/// a bogus NAL that str0m rejects. Mirrors `spikes/s6-load`'s `h264_frame`, which
/// is the shape the SFU's own load test proves is forwardable.
fn h264_frame(seq: u64, target_bytes: usize, keyframe: bool) -> Vec<u8> {
    const SPS: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x1f, 0x1a, 0x32, 0x35, 0x01, 0x40, 0x7a, 0x40,
        0x3c, 0x22, 0x11, 0xa8,
    ];
    const PPS: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x68, 0x1a, 0x34, 0xe3, 0xc8];
    let mut v = Vec::with_capacity(target_bytes + 32);
    if keyframe {
        v.extend_from_slice(SPS);
        v.extend_from_slice(PPS);
    }
    v.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    v.push(if keyframe { 0x65 } else { 0x41 });
    let mut seed = seq ^ if keyframe { 0xdead_beef } else { 0 };
    while v.len() < target_bytes {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        v.push(((seed >> 33) as u8) | 1);
    }
    v
}

/// Free loopback port for the SFU socket. Probe-bind, then hand the port on.
fn free_port() -> u16 {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap().port()
}

fn spawn_sfu_with(cfg: Config) -> (MediaHandle, u16) {
    let port = free_port();
    let advertise: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let handle = openroom_media::spawn(advertise, port, cfg).expect("spawn sfu");
    (handle, port)
}

fn spawn_sfu() -> (MediaHandle, u16) {
    spawn_sfu_with(Config {
        // Long rank period: the layer policy is not what these tests are
        // about, and a mid-test re-rank would only add noise to the counts.
        rank_period: Duration::from_secs(3600),
        ..Config::default()
    })
}

/// Pump every peer, writing audio every pass. Returns when `until` passes.
fn pump_for(peers: &mut [Peer], until: Instant, send_audio: bool, started: Instant) {
    let mut seq = 0u64;
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _alive = p.pump();
        }
        if send_audio {
            for p in peers.iter_mut() {
                p.write_audio(seq, started);
            }
        }
        seq += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Connect one data-channel peer, retrying the whole session on a stalled
/// handshake.
///
/// A pre-existing transport flake (reproduced at HEAD on this host with no
/// data channels at all: ICE reaches Completed and DTLS never finishes, or
/// ICE falls to Disconnected, for one session out of a dozen under load) makes
/// a single attempt non-deterministic at scale. The flake is in the session's
/// handshake, not in the data-channel path under test, so a fresh session is
/// the honest retry: every assertion still runs against a real connected
/// peer. Each failed attempt is printed, never silently swallowed.
async fn connect_dc_retrying(
    handle: &MediaHandle,
    label_base: &str,
    room: &str,
    dc_kinds: &[DataChannelKind],
) -> Peer {
    connect_dc_retrying_role(handle, label_base, Role::Pub, Vec::new(), room, dc_kinds).await
}

/// [`connect_dc_retrying`] for either role and a wanted list: the same
/// fresh-session retry against the pre-existing handshake flake, for the
/// tests that need a subscriber carrying data channels.
async fn connect_dc_retrying_role(
    handle: &MediaHandle,
    label_base: &str,
    role: Role,
    wanted: Vec<String>,
    room: &str,
    dc_kinds: &[DataChannelKind],
) -> Peer {
    connect_dc_retrying_slots(handle, label_base, role, wanted, false, 1, room, dc_kinds).await
}

/// [`connect_dc_retrying_role`] with an explicit offer shape (simulcast and
/// slot count): the SFU binds a subscriber's wanted list positionally, so a
/// subscriber of N publishers must offer N video (and 0 or N audio) m-lines.
#[allow(clippy::too_many_arguments)]
async fn connect_dc_retrying_slots(
    handle: &MediaHandle,
    label_base: &str,
    role: Role,
    wanted: Vec<String>,
    simulcast: bool,
    slots: usize,
    room: &str,
    dc_kinds: &[DataChannelKind],
) -> Peer {
    const ATTEMPTS: usize = 6;
    for attempt in 1..=ATTEMPTS {
        let label = label_base;
        let mut peer = Peer::connect_inner(
            handle,
            label,
            role,
            wanted.clone(),
            simulcast,
            slots,
            room,
            dc_kinds,
        )
        .await;
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && !peer.connected {
            let _ = peer.pump();
            std::thread::sleep(Duration::from_millis(2));
        }
        if peer.connected {
            if attempt > 1 {
                eprintln!("{label_base}: connected on attempt {attempt}/{ATTEMPTS}");
            }
            return peer;
        }
        eprintln!(
            "{label_base}: attempt {attempt}/{ATTEMPTS} stalled (ice {:?});              retrying with a fresh session",
            peer.ice_state
        );
        // A stalled attempt may already be registered with the SFU (ICE
        // completed, DTLS pending). Drop it before the fresh session so the
        // server's session counts stay exact (a test asserting them would
        // otherwise see the abandoned attempt).
        drop(peer);
        handle.drop_role(label_base, role);
    }
    panic!("{label_base}: no session connected in {ATTEMPTS} attempts");
}

fn wait_connected(peers: &mut [Peer], timeout: Duration) {
    let until = Instant::now() + timeout;
    while Instant::now() < until && peers.iter().any(|p| !p.connected) {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for p in peers.iter() {
        assert!(
            p.connected,
            "peer {} never connected (ice {:?}, open channels {:?})",
            p.label,
            p.ice_state,
            p.channels
                .iter()
                .map(|(_, l)| l.clone())
                .collect::<Vec<_>>()
        );
    }
}

/// Pump every peer until each has seen every channel in `labels` open, or
/// the deadline passes (then the assertion names what is missing). The
/// condition is polled on the peers' real channel-open events, not on a
/// fixed wait: a fast machine proceeds as soon as the DCEP handshakes
/// land, a slow one gets the whole budget.
fn wait_dc_open(peers: &mut [Peer], labels: &[&str], timeout: Duration) {
    let until = Instant::now() + timeout;
    while Instant::now() < until
        && peers
            .iter()
            .any(|p| labels.iter().any(|label| !p.dc_is_open(label)))
    {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for p in peers.iter() {
        for label in labels {
            assert!(
                p.dc_is_open(label),
                "peer {} never opened data channel {label} (open: {:?})",
                p.label,
                p.channels
                    .iter()
                    .map(|(_, label)| label.clone())
                    .collect::<Vec<_>>()
            );
        }
    }
}

/// Pump every peer (no media writes) until `until`: the data-channel
/// tests' drain loop, letting SCTP data and acks flow both ways. Like
/// `pump_for` with `send_audio` off, kept separate so a DC test's window
/// reads as what it is.
fn pump_dc_for(peers: &mut [Peer], until: Instant) {
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Pump every peer while `sender` writes one camera delta frame on every rid plus
/// one audio unit per pass, for `dur`. Never a keyframe, so the subscriber's
/// camera route stays `waiting_kf` — the state the retry storm fires in. Returns
/// how many video frames the publisher actually wrote, so a test can prove the
/// camera stream was live instead of asserting a vacuous zero.
fn pump_camera(peers: &mut [Peer], sender: usize, dur: Duration, started: Instant) -> u64 {
    let until = Instant::now() + dur;
    let mut seq = 0u64;
    let mut video = 0u64;
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        if peers[sender].write_video(seq, false, started) {
            video += 1;
        }
        peers[sender].write_audio(seq, started);
        seq += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
    video
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_muted_publisher_audio_is_dropped_at_the_sfu() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        connect_dc_retrying_role(&handle, "p1", Role::Pub, vec![], "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    // Audio flows.
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1200),
        true,
        started,
    );
    let flowing = peers[1].audio_frames_in;
    assert!(
        flowing > 20,
        "subscriber received only {flowing} audio frames"
    );

    // Host mute, enforced where the RTP is: the publisher keeps sending and
    // does not honour anything.
    handle.set_audio_muted("p1", true);
    // Let the job land and in-flight datagrams drain before measuring.
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(300),
        true,
        started,
    );
    let gated_baseline = peers[1].audio_frames_in;
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1000),
        true,
        started,
    );
    let after_gate = peers[1].audio_frames_in;

    assert_eq!(
        after_gate, gated_baseline,
        "audio was forwarded past a host mute"
    );
    assert!(
        handle.stats().muted_audio_drops > 0,
        "the SFU should have counted what it dropped"
    );
    assert!(
        peers[0].written > 0,
        "the proof requires that the muted client really kept sending"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn releasing_the_gate_after_a_self_unmute_forwards_audio_again() {
    let _serial = serial().await;
    // ADR-0018 allow mode, media half: the room accepts the guest's own
    // unmute and the WS layer clears the gate with it. This pins the SFU side
    // — the gate was the only thing stopping the audio, so releasing it
    // resumes forwarding with no renegotiation and no new subscription.
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        connect_dc_retrying_role(&handle, "p1", Role::Pub, vec![], "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1200),
        true,
        started,
    );
    assert!(peers[1].audio_frames_in > 20, "audio never flowed");

    // The host's mute lands at the gate.
    handle.set_audio_muted("p1", true);
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(300),
        true,
        started,
    );
    let gated = peers[1].audio_frames_in;
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(600),
        true,
        started,
    );
    assert_eq!(peers[1].audio_frames_in, gated, "the gate did not hold");
    assert!(handle.stats().muted_audio_drops > 0, "nothing was dropped");

    // The guest takes the mic back: the domain cleared `host_muted` and the
    // WS layer calls this. Forwarding must resume for the same session.
    handle.set_audio_muted("p1", false);
    let written_before_release = peers[0].written;
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(300),
        true,
        started,
    );
    let released_baseline = peers[1].audio_frames_in;
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1000),
        true,
        started,
    );
    let after_release = peers[1].audio_frames_in;

    assert!(
        after_release > released_baseline + 10,
        "the release did not resume audio: {released_baseline} -> {after_release}"
    );
    assert!(
        peers[0].written > written_before_release,
        "the publisher stopped sending, so the proof is not about the gate"
    );
    assert_eq!(
        handle.stats().publishers,
        1,
        "the release must not have rebuilt the session"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_video_payload_costs_one_frame_not_the_session() {
    let _serial = serial().await;
    // S6's soak, in miniature. A publisher wrote an H.264 access unit whose
    // NAL header was a type nothing defines (str0m's depacketizer rejects it),
    // and the SFU treated the resulting error as session-fatal: the publisher
    // was disconnected, then reaped, and every subscriber's route to it was
    // dropped. One bad frame took a participant out of the room. It must cost
    // the frame and nothing else.
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        connect_dc_retrying_role(&handle, "p1", Role::Pub, vec![], "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(600),
        true,
        started,
    );
    assert!(peers[1].audio_frames_in > 10, "audio never flowed");

    // Annex-B start code + NAL header 0x1b = nal_unit_type 27.
    let mut bad = vec![0x00, 0x00, 0x00, 0x01, 0x1b];
    bad.resize(300, 0x5a);
    assert!(
        peers[0].write_video_raw(bad, started),
        "the publisher could not write the frame, so nothing was exercised"
    );

    // Give the media thread time to depacketize it and keep running.
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1200),
        true,
        started,
    );

    // The stats snapshot refreshes on the media thread's 500 ms cadence, and
    // a loaded host can stretch the depacketize pass; poll instead of reading
    // one snapshot. The same malformed unit is re-written while waiting: the
    // RTP path is realtime and a single packet can be lost under load, and
    // the property under test is what the SFU does when one arrives, not how
    // many arrive.
    let until = Instant::now() + Duration::from_secs(10);
    while handle.stats().parse_errors == 0 && Instant::now() < until {
        let mut bad = vec![0x00, 0x00, 0x00, 0x01, 0x1b];
        bad.resize(300, 0x5a);
        peers[0].write_video_raw(bad, started);
        pump_for(
            &mut peers,
            Instant::now() + Duration::from_millis(200),
            true,
            started,
        );
    }
    let stats = handle.stats();
    assert!(
        stats.parse_errors >= 1,
        "the malformed access unit was never counted"
    );
    assert_eq!(
        stats.publishers, 1,
        "one malformed frame killed the publisher's session"
    );
    assert_eq!(
        peers[1].video_frames_in, 0,
        "the malformed frame reached a subscriber"
    );

    // And the same session still carries media afterwards.
    let after_bad = peers[1].audio_frames_in;
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(600),
        true,
        started,
    );
    assert!(
        peers[1].audio_frames_in > after_bad + 10,
        "the publisher's media stopped after the parse error"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_publisher_session_is_torn_down_and_forwarding_stops() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        connect_dc_retrying_role(&handle, "p1", Role::Pub, vec![], "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1200),
        true,
        started,
    );
    assert!(peers[1].audio_frames_in > 20, "audio never flowed");

    // The removal path (openroom-http) drops the removed member's label first.
    handle.drop_label("p1");

    // The removed client keeps blasting into the void; the SFU must not
    // forward any of it, and the session must be reaped.
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(300),
        true,
        started,
    );
    let after_removal = peers[1].audio_frames_in;
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1000),
        true,
        started,
    );
    let silence = peers[1].audio_frames_in;

    assert_eq!(
        silence, after_removal,
        "a removed publisher is still forwarded"
    );
    assert_eq!(
        handle.stats().publishers,
        0,
        "the removed publisher's session was not reaped"
    );
    assert_eq!(
        handle.stats().receiver_streams,
        0,
        "routes pointing at the removed publisher were not dropped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_keeps_sending_malformed_frames_is_disconnected() {
    let _serial = serial().await;
    // S6's follow-up: one bad frame must cost one frame, but a client that
    // never stops sending them must not be able to spend the room's CPU
    // forever. The budget is per session, and three bad access units inside
    // the window are tolerated; the fourth ends the session.
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu_with(Config {
        rank_period: Duration::from_secs(3600),
        // Five, not three: the frames are resent until the count reaches the
        // budget (see below), and the budget's size is what the test checks.
        parse_error_limit: 5,
        ..Config::default()
    });

    let mut peers = vec![
        connect_dc_retrying_role(&handle, "p1", Role::Pub, vec![], "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(600),
        true,
        started,
    );
    assert!(peers[1].audio_frames_in > 10, "audio never flowed");

    // Annex-B start code + NAL header 0x1b = nal_unit_type 27, which str0m
    // rejects. Frames are written one at a time and resent until the SFU's
    // count reaches the budget: a realtime packet can be lost under load,
    // and the property under test is the budget, not the packet count. Each
    // pass waits past a 500 ms stats refresh, so the observed count tracks
    // the real one before the next frame goes out.
    let mut sends = 0;
    while handle.stats().parse_errors < 5 && sends < 20 {
        let mut bad = vec![0x00, 0x00, 0x00, 0x01, 0x1b];
        bad.resize(300, 0x5a + sends as u8);
        assert!(peers[0].write_video_raw(bad, started));
        pump_for(
            &mut peers,
            Instant::now() + Duration::from_millis(600),
            true,
            started,
        );
        sends += 1;
    }
    let within = handle.stats();
    assert!(
        within.parse_errors >= 5,
        "the frames were not counted: {} after {sends} sends",
        within.parse_errors
    );
    assert_eq!(
        within.parse_error_disconnects, 0,
        "a session inside its budget was disconnected"
    );
    assert_eq!(within.publishers, 1, "the publisher was reaped too early");

    // One past the limit: keep sending until the SFU disconnects it (the
    // disconnect is processed on the media thread's own cadence, so a fixed
    // window can miss it under load).
    let until = Instant::now() + Duration::from_secs(5);
    while handle.stats().parse_error_disconnects == 0 && Instant::now() < until {
        let mut bad = vec![0x00, 0x00, 0x00, 0x01, 0x1b];
        bad.resize(300, 0x7f);
        let _ = peers[0].write_video_raw(bad, started);
        pump_for(
            &mut peers,
            Instant::now() + Duration::from_millis(200),
            true,
            started,
        );
    }

    let after = handle.stats();
    assert_eq!(
        after.parse_error_disconnects, 1,
        "the over-budget session was not disconnected"
    );
    assert_eq!(
        after.publishers, 0,
        "the over-budget publisher is still in the room"
    );
    assert_eq!(
        after.receiver_streams, 0,
        "the disconnected publisher's routes were not dropped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_payloads_and_packets_cost_at_most_the_frame() {
    let _serial = serial().await;
    // A small property fuzz over the three inputs a publisher controls:
    // H.264 access units, Opus payloads, and raw datagrams addressed to the
    // SFU's socket. A single bad packet may be dropped or counted, but it must
    // never panic and never end the session. The budget is disabled here so
    // the test measures the parser's behaviour, not the budget's.
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, port) = spawn_sfu_with(Config {
        rank_period: Duration::from_secs(3600),
        parse_error_limit: 0,
        ..Config::default()
    });

    let mut peers = vec![
        connect_dc_retrying_role(&handle, "p1", Role::Pub, vec![], "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));
    // Let the media thread publish at least one stats snapshot before the
    // first assertion; otherwise every field reads as its default (zero).
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(700),
        true,
        started,
    );

    let mut seed = 0x243f_6a88_85a3_08d3u64;
    let mut next = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as u32
    };

    for round in 0..36 {
        match round % 6 {
            0 => {
                // Random Annex-B with a valid start code and random NAL type.
                let n = 1 + (next() as usize % 600);
                let mut v = vec![0x00, 0x00, 0x00, 0x01, (next() % 256) as u8];
                v.extend((0..n).map(|_| (next() % 256) as u8));
                let _ = peers[0].write_video_raw(v, started);
            }
            1 => {
                // A frame that is only a start code and an undefined NAL type.
                let mut v = vec![0x00, 0x00, 0x00, 0x01, 0x1b];
                v.resize(1 + next() as usize % 400, 0xa5);
                let _ = peers[0].write_video_raw(v, started);
            }
            2 => {
                // Arbitrary Opus payload; the SFU does not decode it.
                let n = next() as usize % 80;
                let v: Vec<u8> = (0..n).map(|_| (next() % 256) as u8).collect();
                let _ = peers[0].write_audio_raw(v, started);
            }
            3 => {
                // A datagram that is not RTP, not STUN, not DTLS.
                let n = 1 + next() as usize % 1200;
                let v: Vec<u8> = (0..n).map(|_| (next() % 256) as u8).collect();
                let _ = peers[0].sock.send_to(&v, format!("127.0.0.1:{port}"));
            }
            4 => {
                // An RTP-shaped datagram with a random body: valid version and
                // payload type, invalid SRTP authentication.
                let mut v = vec![0x80, 96, (next() % 256) as u8, (next() % 256) as u8];
                v.extend(next().to_be_bytes());
                v.extend(next().to_be_bytes());
                let n = next() as usize % 800;
                v.extend((0..n).map(|_| (next() % 256) as u8));
                let _ = peers[0].sock.send_to(&v, format!("127.0.0.1:{port}"));
            }
            _ => {
                // An Opus TOC byte with no payload at all.
                let _ = peers[0].write_audio_raw(vec![0xff], started);
            }
        }

        pump_for(
            &mut peers,
            Instant::now() + Duration::from_millis(40),
            true,
            started,
        );
        // The snapshot lags by up to 500 ms; the round that matters is the final
        // one, where the whole run is visible at once.
        let _ = round;
    }

    // The session survived every round; wait past a stats refresh before the
    // assertions so the whole run is in one snapshot.
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(700),
        true,
        started,
    );
    let after_fuzz = handle.stats();
    assert_eq!(
        after_fuzz.publishers, 1,
        "a malformed packet in the fuzz took the publisher's session down"
    );
    assert_eq!(
        after_fuzz.parse_error_disconnects, 0,
        "a session was disconnected although the budget is disabled"
    );

    // The session still carries media afterwards, which is the property that
    // matters: a bad packet is a packet, not a participant.
    let before = peers[1].audio_frames_in;
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(600),
        true,
        started,
    );
    assert!(
        peers[1].audio_frames_in > before + 5,
        "the publisher's audio stopped after the fuzz"
    );
    assert!(handle.stats().parse_errors > 0, "no payload was rejected");
}

/// An offer carrying `video` video and `audio` audio m-lines, for exercising the
/// SFU's positional binding check directly (no HTTP in front of it).
fn offer_with(video: usize, audio: usize) -> openroom_media::sfu::SdpOffer {
    let mut rtc = Rtc::builder().build();
    let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    rtc.add_local_candidate(Candidate::host(addr, "udp").expect("host candidate"));
    let mut change = rtc.sdp_api();
    for _ in 0..video {
        change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    }
    for _ in 0..audio {
        change.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
    }
    change.apply().expect("offer changes").0
}

/// The SFU binds a subscriber's wanted list to the offer's m-lines
/// positionally, so an offer that does not carry exactly one video m-line per
/// name (and 0 or one audio m-line per name) must be refused rather than bound
/// to the wrong slots. `openroom-http` checks the count first; this proves the check
/// also lives where the routes are built, so no other caller can bypass it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscriber_offer_that_does_not_match_its_wanted_list_is_refused() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    let two = vec!["p1".to_string(), "p2".to_string()];

    // One video m-line for two names: the second name has no slot to land on.
    let err = handle
        .accept(offer_with(1, 1), Role::Sub, "s1".into(), two.clone())
        .await
        .expect_err("an offer shorter than the wanted list was accepted");
    assert!(
        err.contains("video"),
        "the refusal does not name the mismatch: {err}"
    );

    // Two video but only one audio: a partial audio set is not one per name.
    let err = handle
        .accept(offer_with(2, 1), Role::Sub, "s1".into(), two)
        .await
        .expect_err("a half-audio offer was accepted");
    assert!(
        err.contains("audio"),
        "the refusal does not name the mismatch: {err}"
    );

    assert_eq!(
        handle.stats().receiver_streams,
        0,
        "a refused offer left a session behind"
    );
}

/// A subscriber offer for `publishers` wanted participants in the
/// camera+screen shape: camera then screen video per participant, then one
/// audio m-line per participant — the offer one member of a 50-seat room
/// makes for the other 49.
fn offer_camera_screen_audio(publishers: usize) -> openroom_media::sfu::SdpOffer {
    // str0m's mid generator only checks the session, not the pending lines of
    // the same change, so among 147 auto-generated mids a repeat is possible
    // (and the SFU refuses a repeated mid). Regenerate until the offer is
    // well formed; each attempt is independent.
    for attempt in 1..=16 {
        let mut rtc = Rtc::builder().build();
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        rtc.add_local_candidate(Candidate::host(addr, "udp").expect("host candidate"));
        let mut change = rtc.sdp_api();
        for _ in 0..publishers {
            change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        }
        for _ in 0..publishers {
            change.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        }
        let offer = change.apply().expect("offer changes").0;
        let sdp = offer.to_sdp_string();
        let mut mids: Vec<&str> = sdp
            .lines()
            .filter_map(|l| l.strip_prefix("a=mid:"))
            .collect();
        let count = mids.len();
        mids.sort_unstable();
        mids.dedup();
        if mids.len() == count {
            return offer;
        }
        eprintln!("offer attempt {attempt}: repeated mid, regenerating");
    }
    panic!("could not build an offer with unique mids in 16 attempts");
}

/// The 50-seat room's largest subscriber offer, against the section cap.
///
/// One subscriber wanting the other 49 publishers in the camera+screen
/// shape carries 49 x (camera + screen) + 49 audio = 147 media sections.
/// The SFU's parser refuses an offer over its private cap (2048 sections,
/// `sfu.rs`), so acceptance through the real media thread is the
/// product-path proof the shape fits; the count assertion is the
/// arithmetic. This is deliberately not a live 50-peer DTLS run: spinning
/// 50 real str0m endpoints (each a handshake, an 8 MB socket, and a 1 ms
/// recv-timeout pump pass) in a unit gate is neither cheap nor
/// deterministic, and the dedicated `spikes/s6-load` harness is the scale
/// vehicle — the live 50-peer proof rides its Phase-3 run. The room-level
/// 50/51 seat rule is pinned separately in `openroom-app`'s room tests.
///
/// The promotion half is the documented default only: with no egress
/// budget configured, `apply_policy` promotes `top_h.min(routes)` streams,
/// so at 49 routes the count is the default `top_h` however the routes
/// rank. (The ranking itself is private and pinned by the layer-policy
/// tests in this crate; a live promoted-stream count at 50 peers is part
/// of the same Phase-3 load run.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fifty_seat_subscriber_offer_fits_the_media_section_cap() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();

    let wanted: Vec<String> = (0..49).map(|i| format!("p{i}")).collect();
    let offer = offer_camera_screen_audio(wanted.len());
    let sections = offer
        .to_sdp_string()
        .lines()
        .filter(|l| l.starts_with("m="))
        .count();
    assert_eq!(sections, 49 * 3, "49 camera + 49 screen + 49 audio");
    assert!(sections < 2048, "{sections} sections over the 2048 cap");

    let video_kinds: Vec<VideoKind> = wanted
        .iter()
        .flat_map(|_| [VideoKind::Camera, VideoKind::Screen])
        .collect();
    handle
        .accept_kinds(
            offer,
            Role::Sub,
            "s50".into(),
            wanted.clone(),
            video_kinds,
            "testroom",
        )
        .await
        .expect("the 49-publisher camera+screen offer was refused");

    // The stats snapshot refreshes on the media thread's 500 ms cadence, so
    // poll briefly for the 49 routes to land in it.
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let stats = handle.stats();
        if stats.receiver_streams == wanted.len() {
            break;
        }
        assert!(
            Instant::now() < until,
            "routes never landed in stats (subscribers={}, receiver_streams={})",
            stats.subscribers,
            stats.receiver_streams
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let stats = handle.stats();
    assert_eq!(stats.subscribers, 1);
    assert_eq!(stats.receiver_streams, 49);

    let cfg = Config::default();
    assert_eq!(cfg.budget_bps, 0, "the no-budget branch is what ships");
    for _ in 0..3 {
        assert_eq!(cfg.top_h.min(wanted.len()), 6);
    }
    assert_eq!(cfg.top_h, 6, "the documented promoted-stream default");
}

/// Drive the peers on a fixed media cadence, the way `spikes/s6-load` does:
/// video at 30 fps on the `vid` peer (both simulcast rids) and audio at 50 pps
/// on the two publishers, with the schedule — not a sleep — deciding the rate.
/// Writing far faster than the media clock does not make the SFU forward more:
/// str0m paces the m-line, so an over-driven publisher only fills and drops its
/// own queue. `extra` runs once per turn after the baseline writes, which is
/// where the flood lives. Peers are pumped after writing.
fn drive_cadence(
    peers: &mut [Peer],
    dur: Duration,
    started: Instant,
    mut seq: u64,
    mut extra: impl FnMut(&mut [Peer], &mut u64),
) -> u64 {
    let video_period = Duration::from_millis(33);
    let audio_period = Duration::from_millis(20);
    let mut next_video = Instant::now();
    let mut next_audio = Instant::now();
    let until = Instant::now() + dur;
    while Instant::now() < until {
        let now = Instant::now();
        if now >= next_video {
            let _ = peers[0].write_video(seq, true, started);
            seq += 1;
            next_video = (next_video + video_period).max(now);
        }
        if now >= next_audio {
            for p in peers.iter_mut().take(2) {
                p.write_audio(seq, started);
            }
            seq += 1;
            next_audio = (next_audio + audio_period).max(now);
        }
        extra(peers, &mut seq);
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
    }
    seq
}

/// Item 1c: the audio-first ordering and the ~2 ms receive deadline must not let
/// one publisher starve another. A publisher floods audio — a high rate of Opus
/// access units plus raw datagrams the SFU must reject — while a second
/// publisher's video keeps being forwarded to a common subscriber.
///
/// Two properties are proved. (1) The flood does not stop the video: the SFU
/// keeps forwarding the video publisher's frames and the subscriber keeps
/// receiving them across the flood window, so audio-first is not "audio-only".
/// (2) A flood is bounded per loop pass: `max_batch` — the most datagrams drained
/// in one pass — never exceeds the media loop's 512 cap, so no pass can be
/// monopolised by the flood and the poll cadence stays off the packet rate. The
/// flood's own session must also survive inside its budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_audio_flood_does_not_starve_another_publishers_video() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, port) = spawn_sfu_with(Config {
        rank_period: Duration::from_secs(3600),
        // Generous budget: the malformed share is small and the point is that a
        // flood does not take the session down, not that it is disciplined.
        parse_error_limit: 400,
        ..Config::default()
    });

    let mut peers = vec![
        connect_dc_retrying_slots(&handle, "vid", Role::Pub, vec![], true, 1, "", &[]).await,
        connect_dc_retrying_role(&handle, "flood", Role::Pub, vec![], "", &[]).await,
        connect_dc_retrying_slots(
            &handle,
            "s1",
            Role::Sub,
            vec!["vid".into(), "flood".into()],
            false,
            2,
            "",
            &[],
        )
        .await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    // Warm-up: let the subscriber's video route clear its keyframe gate. The
    // loop stops as soon as frames land, so the flood window is not padded with
    // time the route spent stalled.
    let warm_deadline = Instant::now() + Duration::from_secs(4);
    let mut seq = 0u64;
    while peers[2].video_frames_in < 5 && Instant::now() < warm_deadline {
        seq = drive_cadence(
            &mut peers,
            Duration::from_millis(100),
            started,
            seq,
            |_, _| {},
        );
    }
    let video_before = peers[2].video_frames_in;
    let sent_before: u64 = handle.stats().per_sub.iter().map(|x| x.sent_frames).sum();
    assert!(
        video_before >= 5,
        "video never flowed ({video_before} frames); the flood test needs a live route"
    );

    // The flood: the second publisher sends a burst of audio AUs and raw
    // datagrams every turn while the video publisher keeps its 30 fps cadence.
    // Two seconds, then a short drain for the last in-flight frames.
    let garbage = [0x80u8; 300];
    seq = drive_cadence(
        &mut peers,
        Duration::from_millis(2000),
        started,
        seq,
        |peers, seq| {
            for _ in 0..24 {
                peers[1].write_audio(*seq, started);
                *seq += 1;
            }
            // Not RTP, not STUN, not DTLS: the SFU must reject and move on.
            for _ in 0..400 {
                let _ = peers[1].sock.send_to(&garbage, format!("127.0.0.1:{port}"));
            }
        },
    );
    drive_cadence(
        &mut peers,
        Duration::from_millis(600),
        started,
        seq,
        |_, _| {},
    );

    let video_during = peers[2].video_frames_in - video_before;
    let stats = handle.stats();
    let sent_during: u64 = stats.per_sub.iter().map(|x| x.sent_frames).sum::<u64>() - sent_before;
    assert!(
        video_during > 20,
        "the audio flood starved the other publisher's video: {video_during} frames through it"
    );
    assert!(
        sent_during > 20,
        "the SFU stopped forwarding the video publisher ({sent_during} frames forwarded)"
    );
    assert_eq!(
        stats.publishers, 2,
        "the flood took a session down (parse_error_disconnects {})",
        stats.parse_error_disconnects
    );
    assert_eq!(
        stats.parse_error_disconnects, 0,
        "a session inside its budget was disconnected by the flood"
    );
    assert!(
        stats.max_batch <= 512,
        "a single loop pass drained {} datagrams, over the 512 cap",
        stats.max_batch
    );
    assert!(
        peers[1].written > 0,
        "the flooder never wrote anything, so nothing was exercised"
    );
}

/// A publisher whose camera the room reports off keeps its transport alive and
/// its camera stream producing deltas, so its rid looks live and the
/// subscriber's route still waits for a keyframe. That is exactly the state
/// `retry_keyframes` fires in; the off-camera gate must stop it, or the SFU PLIs
/// a publisher that produces no keyframe to answer with, every 300 ms.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_video_disabled_publisher_is_never_asked_for_a_camera_keyframe() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    // The room reports the camera off before the subscriber exists, as the WS
    // join sync does.
    handle.set_video_disabled("p1", true);

    let mut peers = vec![
        connect_dc_retrying_slots(&handle, "p1", Role::Pub, vec![], true, 1, "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    // Two windows, each several 300 ms camera retry cadences long.
    let first = pump_camera(&mut peers, 0, Duration::from_millis(1500), started);
    let after_warmup = handle.stats().keyframe_requests;
    let second = pump_camera(&mut peers, 0, Duration::from_millis(1500), started);

    let stats = handle.stats();
    assert!(
        first > 0 && second > 0,
        "the publisher never sent camera video, so the gate was not exercised"
    );
    assert_eq!(
        stats.keyframe_requests, after_warmup,
        "the SFU kept asking a camera-off publisher for keyframes \
         ({after_warmup} -> {})",
        stats.keyframe_requests
    );
    assert_eq!(
        stats.keyframe_requests, 0,
        "a camera-off publisher was asked for a keyframe at all"
    );
    assert!(
        stats.per_pub.iter().all(|p| p.pli_sent == 0),
        "a camera-off publisher had PLIs queued for it"
    );
}

/// The other half of the gate, and the proof the test above is not vacuous:
/// clearing `camera_off` lets the still-waiting route demand its keyframe again,
/// and the PLI reaches the publisher, with no renegotiation and no new
/// subscription.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn releasing_the_video_gate_lets_a_camera_keyframe_request_through() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();
    handle.set_video_disabled("p1", true);

    let mut peers = vec![
        connect_dc_retrying_slots(&handle, "p1", Role::Pub, vec![], true, 1, "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    let gated = pump_camera(&mut peers, 0, Duration::from_millis(1000), started);
    assert!(
        gated > 0,
        "the publisher never sent camera video, so the proof is not about the gate"
    );
    assert_eq!(
        handle.stats().keyframe_requests,
        0,
        "the gate leaked a keyframe request before the release"
    );

    // The publisher turns the camera back on and the WS layer clears the gate.
    handle.set_video_disabled("p1", false);
    pump_camera(&mut peers, 0, Duration::from_millis(900), started);

    assert!(
        handle.stats().keyframe_requests > 0,
        "the release did not resume keyframe requests"
    );
}

/// The gate is not only reached by the retry arm: a subscriber's own camera PLI
/// goes through the same `pli`. A camera the room reports off must swallow that
/// request too, and clearing the gate must let the next one through — the camera
/// sibling of `a_subscriber_pli_on_the_screen_mid_is_relayed`, which pins the
/// gate itself rather than the retry guard that suppresses the job earlier.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_camera_pli_is_gated_while_the_room_reports_the_camera_off() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        connect_dc_retrying_slots(&handle, "p1", Role::Pub, vec![], true, 1, "", &[]).await,
        connect_dc_retrying_role(&handle, "s1", Role::Sub, vec!["p1".into()], "", &[]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    // Warm up until a keyframe reaches the subscriber, so the route leaves
    // `waiting_kf` and the 300 ms retry arm goes quiet. From here on a relayed
    // camera PLI can only be the subscriber's own request.
    let warm_deadline = Instant::now() + Duration::from_secs(6);
    let mut seq = 0u64;
    while Instant::now() < warm_deadline && peers[1].video_frames_in == 0 {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        peers[0].write_video(seq, seq.is_multiple_of(10), started);
        peers[0].write_audio(seq, started);
        seq += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        peers[1].video_frames_in > 0,
        "the camera never flowed, so the route never left its keyframe wait"
    );
    // Past a 500 ms stats refresh, with no keyframe written, so the baseline
    // sees the settled counters and the retry arm stays quiet.
    let until = Instant::now() + Duration::from_millis(600);
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    let camera_mid = peers[1].video_mids[0];
    let pli = |peers: &mut [Peer]| {
        let mut w = peers[1]
            .rtc
            .writer(camera_mid)
            .expect("the subscriber has a writer on its camera mid");
        w.request_keyframe(None, KeyframeRequestKind::Pli)
            .expect("the PLI was sent");
    };

    // The room reports the camera off. The subscriber's PLI reaches the SFU and
    // is dropped at the one gate every camera PLI passes through.
    handle.set_video_disabled("p1", true);
    let before = handle.stats();
    let before_relayed = before.keyframe_relayed;
    let before_requests = before.keyframe_requests;
    let before_pli: u64 = before.per_pub.iter().map(|p| p.pli_sent).sum();
    pli(&mut peers);
    let until = Instant::now() + Duration::from_millis(700);
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let gated = handle.stats();
    assert_eq!(
        gated.keyframe_requests, before_requests,
        "the gate let a camera-off publisher be asked for a keyframe"
    );
    assert_eq!(
        gated.keyframe_relayed, before_relayed,
        "the gate relayed a camera-off publisher's PLI"
    );
    assert_eq!(
        gated.per_pub.iter().map(|p| p.pli_sent).sum::<u64>(),
        before_pli,
        "the gate queued a PLI for a camera-off publisher"
    );

    // The publisher turns the camera back on. The same PLI now relays and the
    // camera counters move for the first time; the route is not waiting, so the
    // retry arm stays quiet and this relay is the subscriber's request.
    handle.set_video_disabled("p1", false);
    pli(&mut peers);
    // Poll for the relay, re-sending the PLI every 250 ms: one realtime packet
    // can be lost under load, and the claim is that the release relays one.
    let until = Instant::now() + Duration::from_secs(5);
    let mut last_pli = Instant::now();
    while handle.stats().keyframe_relayed <= before_relayed && Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        if last_pli.elapsed() >= Duration::from_millis(250) {
            pli(&mut peers);
            last_pli = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let released = handle.stats();
    assert!(
        released.keyframe_relayed > before_relayed,
        "the release did not relay the subscriber's camera PLI \
         (relayed {before_relayed} -> {})",
        released.keyframe_relayed
    );
    assert!(
        released.keyframe_requests > before_requests,
        "the release did not ask the publisher for a camera keyframe \
         (requests {before_requests} -> {})",
        released.keyframe_requests
    );
}

/// Three labelled channels open on a session, and a reaction in one room
/// broadcasts to that room only: the sender receives its own broadcast
/// (its overlay is driven by the same message as everyone else's), the
/// room-mate receives the same broadcast, and a peer in another room
/// receives nothing, because fan-out is scoped by the room tag, not by
/// media routes.
///
/// Every peer is a publisher holding a reliable channel, which is the only
/// leg the fan-out writes; the target rule is pinned without a network by
/// `fanout_targets_only_the_first_publisher_leg` in `sfu.rs`. A
/// subscriber that also opens data channels is exercised separately
/// (`unexpected_sub_channel_is_ignored_safely`): the room-scoping
/// assertion here does not depend on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_channels_open_and_reaction_broadcasts_to_room_only() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    let all = [
        DataChannelKind::Realtime,
        DataChannelKind::Reliable,
        DataChannelKind::Files,
    ];

    let mut peers = vec![
        connect_dc_retrying(&handle, "a", "room-a", &all).await,
        connect_dc_retrying(&handle, "b", "room-a", &all).await,
        connect_dc_retrying(&handle, "c", "room-b", &all).await,
    ];
    wait_dc_open(
        &mut peers,
        &["or-rt", "or-rel", "or-files"],
        Duration::from_secs(20),
    );

    let sent = encode_reaction_send(ReactionKind::Heart);
    assert!(
        peers[0].send_dc("or-rel", &sent),
        "a could not write its reaction on or-rel"
    );
    // Poll instead of one fixed window: fan-out is fast, but a loaded host
    // can stretch it past any single slice.
    let until = Instant::now() + Duration::from_secs(5);
    while peers[0].dc_broadcasts().is_empty() && Instant::now() < until {
        pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(100));
    }

    let expected = DataChannelMsg::ReactionBroadcast {
        kind: ReactionKind::Heart,
        sender_id: sender_id_for_participant("a"),
        seq: 1,
    };
    let a_broadcasts = peers[0].dc_broadcasts();
    assert_eq!(
        a_broadcasts.len(),
        1,
        "the sender should receive exactly its own broadcast, got {a_broadcasts:?}"
    );
    assert_eq!(a_broadcasts[0], expected);
    let b_broadcasts = peers[1].dc_broadcasts();
    assert_eq!(
        b_broadcasts.len(),
        1,
        "the room-mate should receive the one broadcast, got {b_broadcasts:?} \
         (all received: {:?})",
        peers[1].received_dcs
    );
    assert_eq!(b_broadcasts[0], expected);
    assert!(
        peers[2].received_dcs.is_empty(),
        "the room-b peer received a room-a reaction: {:?}",
        peers[2].received_dcs
    );
}

/// Connect `count` publisher seats sequentially, keeping every seated peer
/// pumped (every 50 ms) while each handshake runs: ICE consent lives on the
/// order of seconds, and a stalled attempt without a pump would let an early
/// seat drift to Disconnected before the storm.
async fn connect_storm_seats(
    handle: &MediaHandle,
    prefix: &str,
    room: &str,
    count: usize,
    dc_kinds: &[DataChannelKind],
) -> Vec<Peer> {
    let mut peers: Vec<Peer> = Vec::with_capacity(count);
    for i in 0..count {
        let label = format!("{prefix}{i}");
        let mut connected = false;
        for attempt in 1..=6 {
            let mut peer =
                Peer::connect_dc(handle, &label, Role::Pub, Vec::new(), room, dc_kinds).await;
            let until = Instant::now() + Duration::from_secs(10);
            let mut last_keepalive = Instant::now();
            while Instant::now() < until && !peer.connected {
                let _ = peer.pump();
                if last_keepalive.elapsed() >= Duration::from_millis(50) {
                    for seated in peers.iter_mut() {
                        let _ = seated.pump();
                    }
                    last_keepalive = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if peer.connected {
                if attempt > 1 {
                    eprintln!("{label}: connected on attempt {attempt}/6");
                }
                peers.push(peer);
                connected = true;
                break;
            }
            eprintln!(
                "{label}: attempt {attempt}/6 stalled (ice {:?}); retrying",
                peer.ice_state
            );
            drop(peer);
            handle.drop_role(&label, Role::Pub);
        }
        assert!(connected, "{label}: no session connected in 6 attempts");
    }
    peers
}
/// A 12-peer reaction storm: every peer fires ten sends as fast as the
/// harness can pump them. The per-sender limiter (burst 3, then one per
/// 500 ms) must bound what peer0 receives — at least the burst floor
/// arrives, the total sent (120) does not, and the bound grows only with
/// the elapsed refill allowance — and the SFU must still be responsive
/// afterwards: a thirteenth peer joins, sends, and its broadcast lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reaction_storm_rate_limited() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const PEERS: usize = 12;
    const SENDS_EACH: u8 = 10;

    let mut peers = connect_storm_seats(
        &handle,
        "storm",
        "storm-room",
        PEERS,
        &[DataChannelKind::Reliable],
    )
    .await;
    wait_dc_open(&mut peers, &["or-rel"], Duration::from_secs(15));

    let storm_start = Instant::now();
    for round in 0..SENDS_EACH {
        let kind = ReactionKind::from_u8(1 + round % 4).expect("a round kind");
        let payload = encode_reaction_send(kind);
        for p in peers.iter_mut() {
            assert!(
                p.send_dc("or-rel", &payload),
                "storm peer {} could not write round {round}",
                p.label
            );
        }
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
    }
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    let elapsed = storm_start.elapsed();

    let received = peers[0].dc_broadcasts().len() as u64;
    // Every peer may burst SENDS_EACH-capped 3 immediately, then earns
    // one token per 500 ms of elapsed storm time: 36 + 12 per 500 ms the
    // storm ran, plus slack for the in-flight edge. A limiter that let
    // everything through would deliver PEERS * SENDS_EACH = 120.
    let upper = 36 + 12 * (elapsed.as_millis() as u64 / 500) + 2;
    eprintln!(
        "reaction storm: peer0 received {received} broadcasts in {elapsed:?} (sent {}, bound {upper})",
        PEERS as u64 * SENDS_EACH as u64,
    );
    assert!(
        received <= upper,
        "storm delivered {received} broadcasts to peer0, over the rate-limit \
             bound {upper} after {elapsed:?} (unlimited would be {})",
        PEERS as u64 * SENDS_EACH as u64
    );
    assert!(
        received >= (PEERS * 2) as u64,
        "only {received} broadcasts survived the storm to peer0; at least \
         the burst floor (2 per peer) should arrive"
    );
    // And the bound came from the limiter, not from lost writes: the SFU
    // counted the sends it refused (the snapshot lags 500 ms; the drain above
    // covers it).
    assert!(
        handle.stats().reaction_dropped_ratelimit > 0,
        "the storm was not rate limited at the SFU: every send went through"
    );

    // Still responsive: a new peer joins the same room after the storm,
    // sends one reaction, and both it and peer0 hear it.
    let before = received;
    let mut late = vec![
        connect_dc_retrying(&handle, "late", "storm-room", &[DataChannelKind::Reliable]).await,
    ];
    wait_connected(&mut late, Duration::from_secs(20));
    wait_dc_open(&mut late, &["or-rel"], Duration::from_secs(20));
    assert!(
        late[0].send_dc("or-rel", &encode_reaction_send(ReactionKind::Clap)),
        "the late peer could not write its reaction"
    );
    let until = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < until {
        let _ = late[0].pump();
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let after = peers[0].dc_broadcasts().len() as u64;
    assert!(
        after > before,
        "peer0 heard nothing after the storm (before {before}, after {after}); \
         the SFU is not responsive"
    );
    assert!(
        !late[0].dc_broadcasts().is_empty(),
        "the late peer did not receive its own broadcast after joining"
    );
}

/// An oversize realtime payload and a reaction-shaped payload on the
/// files channel are both dropped before fan-out: no broadcast reaches
/// the room-mate (or the sender), no session dies, and the same sender's
/// next well-formed reaction on the reliable channel still goes through
/// — the positive control that proves the silence above was the drops,
/// not a dead path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversize_and_wrong_channel_rejected() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    let all = [
        DataChannelKind::Realtime,
        DataChannelKind::Reliable,
        DataChannelKind::Files,
    ];

    let mut peers = vec![
        connect_dc_retrying(&handle, "a", "room-c", &all).await,
        connect_dc_retrying(&handle, "b", "room-c", &[DataChannelKind::Reliable]).await,
    ];
    wait_dc_open(
        &mut peers[..1],
        &["or-rt", "or-rel", "or-files"],
        Duration::from_secs(20),
    );
    wait_dc_open(&mut peers[1..], &["or-rel"], Duration::from_secs(20));

    // 5000 bytes headed like a reaction send, on the realtime channel
    // whose inbound bound is 4096: dropped on size, before decode.
    let mut oversize = vec![1u8, 0x10, 1];
    oversize.resize(5000, 0xab);
    assert!(
        peers[0].send_dc("or-rt", &oversize),
        "the sender could not write the oversize payload"
    );
    // A well-formed reaction, but on the files channel: wrong channel.
    assert!(
        peers[0].send_dc("or-files", &encode_reaction_send(ReactionKind::Clap)),
        "the sender could not write the wrong-channel payload"
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(900));

    assert!(
        peers[1].dc_broadcasts().is_empty(),
        "the room-mate received a broadcast from a rejected payload: {:?}",
        peers[1].received_dcs
    );
    assert!(
        peers[0].dc_broadcasts().is_empty(),
        "the sender received a broadcast from its own rejected payload: {:?}",
        peers[0].received_dcs
    );
    assert!(
        peers.iter().all(|p| p.connected),
        "a rejected payload took a session down"
    );
    // The 5000-byte realtime payload really reached the SFU and was dropped
    // there for its size (the snapshot lags 500 ms; the drain above covers it).
    assert!(
        handle.stats().reaction_dropped_oversize > 0,
        "the oversize payload was never counted: it did not reach the SFU, \
         so the silent window proved nothing"
    );

    // Positive control: the well-formed path still works on this sender.
    assert!(
        peers[0].send_dc("or-rel", &encode_reaction_send(ReactionKind::ThumbsUp)),
        "the sender could not write the well-formed reaction"
    );
    // Poll instead of one fixed window: the fan-out is fast, but a loaded
    // host can stretch it past any single slice.
    let until = Instant::now() + Duration::from_secs(5);
    while peers[1].dc_broadcasts().is_empty() && Instant::now() < until {
        pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(100));
    }
    assert_eq!(
        peers[1].dc_broadcasts().len(),
        1,
        "the well-formed reaction after the rejections did not broadcast: {:?}",
        peers[1].received_dcs
    );
    assert_eq!(
        handle.stats().publishers,
        2,
        "a rejected payload reaped a publisher session"
    );
}

/// Data channels are a publisher-leg facility: two publishers open all
/// three channels, and a subscriber in the same room is never routed one.
/// The subscriber here deliberately opens a reliable channel of its own (the
/// worst case: a legacy or rogue client that does offer one), so the
/// "subscriber has no channels" claim is about the SFU, not about the offer:
/// the SFU registers nothing for it, no broadcast reaches it, and its own
/// send is not fanned out. A reaction from publisher a still reaches both
/// publisher legs (the sender's own included).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pub_only_datachannels_and_sub_channels_unrouted() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    let all = [
        DataChannelKind::Realtime,
        DataChannelKind::Reliable,
        DataChannelKind::Files,
    ];
    const ROOM: &str = "pub-only-room";

    let mut peers = vec![
        connect_dc_retrying(&handle, "a", ROOM, &all).await,
        connect_dc_retrying(&handle, "b", ROOM, &all).await,
        // The product's subscriber shape, plus a reliable channel it should
        // never have registered: media m-lines for two publishers, in the
        // same room. The retrying connector dodges the documented DTLS
        // handshake flake under parallel test load.
        connect_dc_retrying_slots(
            &handle,
            "c",
            Role::Sub,
            vec!["a".into(), "b".into()],
            false,
            2,
            ROOM,
            &[DataChannelKind::Reliable],
        )
        .await,
    ];
    wait_connected(&mut peers, Duration::from_secs(20));
    wait_dc_open(
        &mut peers[..2],
        &["or-rt", "or-rel", "or-files"],
        Duration::from_secs(20),
    );
    // The subscriber's own channel completes DCEP too (the SFU accepts the
    // SCTP stream but never registers it).
    wait_dc_open(&mut peers[2..], &["or-rel"], Duration::from_secs(20));

    assert_eq!(
        peers[0].channels.len(),
        3,
        "publisher a did not open all three channels: {:?}",
        peers[0].channels
    );
    assert_eq!(
        peers[1].channels.len(),
        3,
        "publisher b did not open all three channels: {:?}",
        peers[1].channels
    );
    assert_eq!(
        peers[2].channels.len(),
        1,
        "the subscriber's own channel did not open locally: {:?}",
        peers[2].channels
    );

    assert!(
        peers[0].send_dc("or-rel", &encode_reaction_send(ReactionKind::Heart)),
        "a could not write its reaction on or-rel"
    );
    // Poll instead of one fixed window: fan-out is fast, but a loaded host
    // can stretch it past any single slice.
    let until = Instant::now() + Duration::from_secs(5);
    while peers[0].dc_broadcasts().is_empty() && Instant::now() < until {
        pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(100));
    }

    let expected = DataChannelMsg::ReactionBroadcast {
        kind: ReactionKind::Heart,
        sender_id: sender_id_for_participant("a"),
        seq: 1,
    };
    for (i, name) in [(0usize, "a"), (1, "b")] {
        let got = peers[i].dc_broadcasts();
        assert_eq!(got.len(), 1, "{name} received {got:?}");
        assert_eq!(got[0], expected);
    }
    assert!(
        peers[2].received_dcs.is_empty(),
        "the subscriber received a data-channel broadcast: {:?}",
        peers[2].received_dcs
    );

    // The subscriber's own send is not fanned out either: the SFU never
    // registered its channel, so the publishers' broadcast counts do not move.
    assert!(
        peers[2].send_dc("or-rel", &encode_reaction_send(ReactionKind::Clap)),
        "c could not write its reaction on or-rel"
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    for (i, name) in [(0usize, "a"), (1usize, "b")] {
        assert_eq!(
            peers[i].dc_broadcasts().len(),
            1,
            "{name} received a broadcast from the subscriber's ignored channel"
        );
    }
}

/// A roster change rebuilds a subscriber's session (the Sub leg is dropped
/// and a fresh one connects under the same label) and the publisher's data
/// channels are untouched: no ChannelClose reaches it, its channel set is
/// identical, and its reaction still broadcasts afterwards.
///
/// "Time went backwards" is a server-side str0m clock property that a
/// client-side test cannot observe; what is asserted here is that the
/// rebuild completes with the publisher's session intact, which is the
/// client-visible half of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roster_change_sub_rebuild_preserves_pub_datachannels() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    let all = [
        DataChannelKind::Realtime,
        DataChannelKind::Reliable,
        DataChannelKind::Files,
    ];
    const ROOM: &str = "rebuild-room";

    let mut peers = vec![
        connect_dc_retrying(&handle, "a", ROOM, &all).await,
        // The retrying connector: the plain one hits the documented DTLS
        // handshake flake under parallel test load (ice Completed, never
        // connected), which would fail this test for an unrelated reason.
        connect_dc_retrying_role(&handle, "b", Role::Sub, vec!["a".into()], ROOM, &[]).await,
    ];
    wait_dc_open(
        &mut peers[..1],
        &["or-rt", "or-rel", "or-files"],
        Duration::from_secs(20),
    );

    let before: Vec<(ChannelId, String)> = peers[0].channels.clone();
    assert_eq!(
        before.len(),
        3,
        "publisher a did not open all three channels: {before:?}"
    );

    // The roster change: b's subscriber leg is dropped, then a fresh one
    // connects under the same label.
    handle.drop_role("b", Role::Sub);
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(400));

    let rebuilt =
        connect_dc_retrying_role(&handle, "b", Role::Sub, vec!["a".into()], ROOM, &[]).await;
    assert!(
        rebuilt.channels.is_empty(),
        "the rebuilt subscriber has data channels it never asked for"
    );

    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    assert_eq!(
        peers[0].channels, before,
        "the publisher's data channels changed across the subscriber rebuild (a ChannelClose reached it)"
    );

    assert!(
        peers[0].send_dc("or-rel", &encode_reaction_send(ReactionKind::Clap)),
        "the publisher could not write after the rebuild"
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    assert_eq!(
        peers[0].dc_broadcasts().len(),
        1,
        "the publisher no longer receives its own broadcast after the rebuild: {:?}",
        peers[0].received_dcs
    );
}

/// A subscriber that opens a data channel anyway - a client shape the
/// product never sends - is ignored safely. The channel may open on the
/// subscriber's own str0m session, but the SFU neither registers nor routes
/// it: a reaction sent on it produces no broadcast anywhere, and the
/// publisher's own reaction still works afterwards (the positive control).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unexpected_sub_channel_is_ignored_safely() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "sub-dc-room";

    let mut peers = vec![
        connect_dc_retrying(&handle, "a", ROOM, &[DataChannelKind::Reliable]).await,
        connect_dc_retrying_role(
            &handle,
            "c",
            Role::Sub,
            vec!["a".into()],
            ROOM,
            &[DataChannelKind::Reliable],
        )
        .await,
    ];
    wait_connected(&mut peers, Duration::from_secs(20));
    wait_dc_open(&mut peers, &["or-rel"], Duration::from_secs(20));

    // The channel is open on c's own session...
    assert!(
        peers[1].dc_is_open("or-rel"),
        "the subscriber's channel never opened on its own session"
    );
    // ...but the SFU did not register it, so its payload goes nowhere.
    assert!(
        peers[1].send_dc("or-rel", &encode_reaction_send(ReactionKind::Heart)),
        "c could not write on its own open channel"
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    assert!(
        peers[0].dc_broadcasts().is_empty(),
        "the publisher received a broadcast from a subscriber's channel: {:?}",
        peers[0].received_dcs
    );
    assert!(
        peers[1].dc_broadcasts().is_empty(),
        "the subscriber received a broadcast for its own unregistered channel: {:?}",
        peers[1].received_dcs
    );

    // Positive control: the publisher's own channel still works, and the
    // subscriber's open-but-unregistered channel still receives nothing
    // (the fan-out writes publisher legs only).
    assert!(
        peers[0].send_dc("or-rel", &encode_reaction_send(ReactionKind::Clap)),
        "the publisher could not write its reaction"
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    assert_eq!(
        peers[0].dc_broadcasts().len(),
        1,
        "the publisher's own reaction did not broadcast: {:?}",
        peers[0].received_dcs
    );
    assert!(
        peers[1].dc_broadcasts().is_empty(),
        "the subscriber's open channel received a broadcast: {:?}",
        peers[1].received_dcs
    );
}

/// Fifty seated publishers in one room, each firing ten reaction sends as
/// fast as the harness can write them (all writes first, then pump). The
/// per-sender limiter (burst 3, then one per 500 ms) bounds what peer0
/// receives and what the SFU refuses:
///
/// * every sender's burst of 3 is delivered: at least 150 broadcasts;
/// * the refusals are the remaining 350 minus at most one refill per sender
///   per 500 ms elapsed, so `dropped >= 350 - 50 * (elapsed/500)`.
///
/// Elapsed spans the write and drain phases, so the exact 150/350 branch is
/// only reachable on a machine that finishes the whole storm inside 500 ms;
/// it is asserted when it is, not assumed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fifty_peer_reaction_storm_rate_limited_over_pub_only() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const PEERS: usize = 50;
    const SENDS_EACH: u8 = 10;

    let mut peers = connect_storm_seats(
        &handle,
        "seat",
        "storm-room-50",
        PEERS,
        &[DataChannelKind::Reliable],
    )
    .await;
    wait_dc_open(&mut peers, &["or-rel"], Duration::from_secs(30));

    let storm_start = Instant::now();
    for round in 0..SENDS_EACH {
        let kind = ReactionKind::from_u8(1 + round % 4).expect("a round kind");
        let payload = encode_reaction_send(kind);
        for p in peers.iter_mut() {
            assert!(
                p.send_dc("or-rel", &payload),
                "storm peer {} could not write round {round}",
                p.label
            );
        }
    }
    // Pump until the SFU has accounted for every send - admitted broadcasts
    // reaching peer0 plus limiter drops - instead of a fixed window: 500
    // sends fanning out to 50 legs take longer than any fixed slice in a
    // debug build, and cutting the pump early undercounts both sides (the
    // first Turn 1.5 run stopped at 1.5 s with most sends still in flight).
    let total_sent = PEERS as u64 * SENDS_EACH as u64;
    let deadline = Instant::now() + Duration::from_secs(60);
    let (received, dropped) = loop {
        pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(100));
        let received = peers[0].dc_broadcasts().len() as u64;
        let dropped = handle.stats().reaction_dropped_ratelimit;
        if received + dropped >= total_sent || Instant::now() >= deadline {
            break (received, dropped);
        }
    };
    let elapsed = storm_start.elapsed();
    let stats = handle.stats();
    // Integer division matches the limiter's own whole-token accrual
    // (2 millitokens per ms = one token per 500 ms per sender): over the
    // measured window each sender admits at most its burst of 3 plus one
    // refilled token per whole 500 ms.
    let allowance = PEERS as u64 * (elapsed.as_millis() as u64 / 500);
    eprintln!(
        "50-peer reaction storm: peer0 received {received} broadcasts, SFU dropped {dropped} rate-limited sends in {elapsed:?} (sent {total_sent}, refill allowance {allowance})"
    );

    assert!(
        received >= 150,
        "only {received} broadcasts reached peer0; every sender's burst of 3 should have (50 x 3 = 150)"
    );
    assert_eq!(
        received + dropped,
        total_sent,
        "the SFU accounted for {} of {total_sent} sends (peer0 connected: {})",
        received + dropped,
        peers[0].connected
    );
    assert!(
        received <= 150 + allowance,
        "peer0 received {received} broadcasts, more than the burst plus refills the limiter allows in {elapsed:?} (150 + {allowance})"
    );
    assert!(
        dropped >= 350u64.saturating_sub(allowance),
        "the SFU dropped only {dropped} sends; with {allowance} refills allowed by {elapsed:?} it should have dropped at least {}",
        350u64.saturating_sub(allowance)
    );
    if elapsed < Duration::from_millis(500) {
        assert_eq!(
            received, 150,
            "no refill inside 500 ms, so exactly the burst"
        );
        assert_eq!(
            dropped, 350,
            "no refill inside 500 ms, so exactly the excess"
        );
    }
    // The fan-out itself never hit backpressure: the payloads are tiny
    // against the 2 MiB reliable high-water mark.
    assert_eq!(
        stats.dc_dropped_backpressure, 0,
        "the storm backpressured the fan-out"
    );

    // The limiter refills: after 600 ms peer0 has a token again, and its send
    // is admitted and received.
    let before = received;
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(600));
    assert!(
        peers[0].send_dc("or-rel", &encode_reaction_send(ReactionKind::ThumbsUp)),
        "peer0 could not write after the storm"
    );
    let refill_deadline = Instant::now() + Duration::from_secs(10);
    while peers[0].dc_broadcasts().len() as u64 <= before && Instant::now() < refill_deadline {
        pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(100));
    }
    let after = peers[0].dc_broadcasts().len() as u64;
    assert!(
        after > before,
        "the refilled token was not admitted: peer0 received no new broadcast ({before} -> {after})"
    );
}

// ---------------------------------------------------------------------------
// Whiteboard (canvas) tests: sticky room state at the SFU, driven over the
// same real loopback peers as the reaction tests above.
// ---------------------------------------------------------------------------

fn wb_scope(page: u8) -> CanvasScope {
    CanvasScope::Whiteboard { page }
}

fn wb_style(width_bp: u16) -> StrokeStyle {
    StrokeStyle {
        color_rgba: 0x1122_3344,
        width_bp,
    }
}

fn wb_rect(min_x: u16) -> CanvasObjectData {
    CanvasObjectData::Rect {
        style: wb_style(100),
        min: NormPoint { x: min_x, y: 20 },
        max: NormPoint {
            x: min_x + 10,
            y: 40,
        },
    }
}

fn wb_pen() -> CanvasObjectData {
    CanvasObjectData::Freehand {
        tool: ToolKind::Pen,
        style: wb_style(200),
        points: vec![
            NormPoint { x: 1, y: 2 },
            NormPoint { x: 300, y: 400 },
            NormPoint { x: 65535, y: 0 },
        ],
    }
}

fn wb_text() -> CanvasObjectData {
    CanvasObjectData::Text {
        color_rgba: 0xaabb_ccdd,
        font_size_bp: 120,
        pos: NormPoint { x: 42, y: 43 },
        text: String::from("hello board"),
    }
}

/// Every canvas message this peer received on `label`, decoded. Payloads
/// that are not canvas (reactions) simply do not decode here.
fn canvas_msgs(peer: &Peer, label: &str) -> Vec<CanvasMsg> {
    let kind = if label == "or-rt" {
        DataChannelKind::Realtime
    } else {
        DataChannelKind::Reliable
    };
    peer.received_dcs
        .iter()
        .filter(|(l, _)| l == label)
        .filter_map(|(_, data)| openroom_proto::canvas::decode(kind, data).ok())
        .collect()
}

fn canvas_state_msgs(peer: &Peer) -> Vec<CanvasMsg> {
    canvas_msgs(peer, "or-rel")
        .into_iter()
        .filter(|m| matches!(m, CanvasMsg::BoardStateBroadcast { .. }))
        .collect()
}

fn count_state(peer: &Peer, want_open: bool) -> usize {
    canvas_state_msgs(peer)
        .iter()
        .filter(|m| matches!(m, CanvasMsg::BoardStateBroadcast { open, .. } if *open == want_open))
        .count()
}

fn count_commits(peer: &Peer) -> usize {
    canvas_msgs(peer, "or-rel")
        .iter()
        .filter(|m| matches!(m, CanvasMsg::ObjectCommitBroadcast { .. }))
        .count()
}

/// Pump every peer until `pred` holds or the deadline passes. Returns
/// whether it held (the caller's assert names the expectation).
fn pump_until(peers: &mut [Peer], timeout: Duration, pred: impl Fn(&[Peer]) -> bool) -> bool {
    let until = Instant::now() + timeout;
    loop {
        if pred(peers) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Pump every peer until the SFU stats satisfy `pred` (stats lag the
/// media thread's 500 ms snapshot cadence, so poll rather than assume).
fn pump_until_stats(
    peers: &mut [Peer],
    handle: &MediaHandle,
    timeout: Duration,
    pred: impl Fn(&openroom_media::Stats) -> bool,
) -> bool {
    let until = Instant::now() + timeout;
    loop {
        if pred(&handle.stats()) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Reassemble a peer's snapshot chunks (ordered by chunk index) and parse
/// the u16 length-prefixed frames. `None` until a complete set arrived.
fn snapshot_frames(peer: &Peer) -> Option<Vec<CanvasMsg>> {
    let mut chunks: Vec<(u16, u16, Vec<u8>)> = canvas_msgs(peer, "or-rel")
        .iter()
        .filter_map(|m| match m {
            CanvasMsg::BoardSnapshotChunk {
                chunk_idx,
                total_chunks,
                payload,
                ..
            } => Some((*chunk_idx, *total_chunks, payload.clone())),
            _ => None,
        })
        .collect();
    if chunks.is_empty() {
        return None;
    }
    chunks.sort_by_key(|c| c.0);
    let total = usize::from(chunks[0].1);
    if chunks.len() < total {
        return None;
    }
    for (want, (idx, _, _)) in chunks.iter().enumerate().take(total) {
        if usize::from(*idx) != want {
            return None;
        }
    }
    let stream: Vec<u8> = chunks.iter().flat_map(|c| c.2.iter().copied()).collect();
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos < stream.len() {
        if pos + 2 > stream.len() {
            return None;
        }
        let len = usize::from(u16::from_le_bytes([stream[pos], stream[pos + 1]]));
        pos += 2;
        if pos + len > stream.len() {
            return None;
        }
        frames.push(
            openroom_proto::canvas::decode(DataChannelKind::Reliable, &stream[pos..pos + len])
                .ok()?,
        );
        pos += len;
    }
    Some(frames)
}

/// Multi-peer sync plus late joiner: A opens the board, adds a page and
/// draws Pen+Rect+Text on page 0 and a Pen on page 1 (B follows live);
/// C joins afterwards and must reconstruct the exact board from the
/// SFU's snapshot (standalone state broadcast + framed chunks).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whiteboard_sync_and_late_joiner_snapshot() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "wb-sync-room";
    let both = [DataChannelKind::Realtime, DataChannelKind::Reliable];

    let mut peers = vec![
        connect_dc_retrying(&handle, "wa", ROOM, &both).await,
        connect_dc_retrying(&handle, "wb", ROOM, &both).await,
    ];
    wait_dc_open(&mut peers, &["or-rt", "or-rel"], Duration::from_secs(20));
    let a_id = sender_id_for_participant("wa");

    assert!(
        peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)),
        "A could not send BoardControl Open"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            canvas_state_msgs(&ps[1]).iter().any(|m| {
                matches!(
                    m,
                    CanvasMsg::BoardStateBroadcast { open: true, owner_id, .. } if *owner_id == a_id
                )
            })
        }),
        "B never saw the board open under A: {:?}",
        peers[1].received_dcs
    );

    assert!(
        peers[0].send_dc("or-rel", &encode_board_control(BoardAction::AddPage)),
        "A could not send AddPage"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            canvas_state_msgs(&ps[1])
                .iter()
                .any(|m| matches!(m, CanvasMsg::BoardStateBroadcast { page_count: 2, .. }))
        }),
        "B never saw page_count=2"
    );

    let objects: [(CanvasObjectData, u32, u8); 4] = [
        (wb_pen(), 1, 0),
        (wb_rect(10), 2, 0),
        (wb_text(), 3, 0),
        (wb_pen(), 4, 1),
    ];
    for (i, (data, seq, page)) in objects.iter().enumerate() {
        assert!(
            peers[0].send_dc("or-rel", &encode_object_commit(wb_scope(*page), *seq, data)),
            "A could not commit object {i}"
        );
        let want = i + 1;
        assert!(
            pump_until(&mut peers, Duration::from_secs(10), |ps| {
                count_commits(&ps[1]) >= want
            }),
            "B did not receive live commit {i} (have {})",
            count_commits(&peers[1])
        );
        if i == 2 {
            // Move to page 1 before the last commit lands there.
            assert!(
                peers[0].send_dc(
                    "or-rel",
                    &encode_board_control(BoardAction::SelectPage { page: 1 })
                ),
                "A could not SelectPage 1"
            );
            assert!(
                pump_until(&mut peers, Duration::from_secs(10), |ps| {
                    canvas_state_msgs(&ps[1])
                        .iter()
                        .any(|m| matches!(m, CanvasMsg::BoardStateBroadcast { active_page: 1, .. }))
                }),
                "B never saw active_page=1"
            );
        }
    }
    let live = canvas_msgs(&peers[1], "or-rel");
    for (data, seq, _page) in &objects {
        assert!(
            live.iter().any(|m| matches!(
                m,
                CanvasMsg::ObjectCommitBroadcast { author, local_seq, data: d, .. }
                    if *author == a_id && local_seq == seq && d == data
            )),
            "B's live stream missed A's object seq {seq}: {live:?}"
        );
    }

    // Late joiner: connects after the board exists, gets state + snapshot.
    let mut late = vec![connect_dc_retrying(&handle, "wc", ROOM, &both).await];
    wait_dc_open(&mut late, &["or-rt", "or-rel"], Duration::from_secs(20));
    // Pump all three until the snapshot reassembles.
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until && snapshot_frames(&late[0]).is_none() {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        let _ = late[0].pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    let frames = snapshot_frames(&late[0]).expect("late joiner never got a complete snapshot");
    assert_eq!(
        frames[0],
        CanvasMsg::BoardStateBroadcast {
            open: true,
            active_page: 1,
            page_count: 2,
            owner_id: a_id,
            allow_participants_draw: true,
            revision: match frames.last() {
                Some(CanvasMsg::ObjectCommitBroadcast { revision, .. }) => *revision,
                other => panic!("snapshot ends with {other:?}"),
            },
        }
    );
    assert_eq!(
        frames.len(),
        1 + objects.len(),
        "snapshot frames: {frames:?}"
    );
    for (frame, (data, seq, page)) in frames[1..].iter().zip(objects.iter()) {
        match frame {
            CanvasMsg::ObjectCommitBroadcast {
                scope,
                author,
                local_seq,
                data: d,
                ..
            } => {
                assert_eq!(*scope, wb_scope(*page));
                assert_eq!(*author, a_id);
                assert_eq!(local_seq, seq);
                assert_eq!(d, data);
            }
            other => panic!("snapshot frame is not a commit broadcast: {other:?}"),
        }
    }
    assert!(
        canvas_state_msgs(&late[0])
            .iter()
            .any(|m| matches!(m, CanvasMsg::BoardStateBroadcast { open: true, .. })),
        "late joiner missed the standalone state broadcast: {:?}",
        late[0].received_dcs
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.wb_snapshots_sent >= 1 && s.wb_commits >= 4
        }),
        "stats never counted the snapshot/commits: wb_snapshots_sent={} wb_commits={}",
        handle.stats().wb_snapshots_sent,
        handle.stats().wb_commits
    );
    assert!(peers.iter().all(|p| p.connected) && late[0].connected);
}

/// Permission plus anti-spoofing: with drawing disabled by the owner,
/// B's commit/erase/clear are refused (counted, no broadcast, no
/// disconnect) while the owner's succeed; a client-forged commit
/// *broadcast* is dropped as a spoof; and once drawing is re-enabled
/// B's commits broadcast under B's SFU-stamped id, never A's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whiteboard_permission_and_anti_spoofing() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "wb-perm-room";

    let mut peers = vec![
        connect_dc_retrying(&handle, "pa", ROOM, &[DataChannelKind::Reliable]).await,
        connect_dc_retrying(&handle, "pb", ROOM, &[DataChannelKind::Reliable]).await,
    ];
    wait_dc_open(&mut peers, &["or-rel"], Duration::from_secs(20));
    let a_id = sender_id_for_participant("pa");
    let b_id = sender_id_for_participant("pb");

    assert!(peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        count_state(&ps[1], true) >= 1
    }));
    // A draws one object while drawing is still allowed for everyone.
    assert!(peers[0].send_dc(
        "or-rel",
        &encode_object_commit(wb_scope(0), 1, &wb_rect(10))
    ));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        count_commits(&ps[1]) >= 1
    }));
    // Owner disables participant drawing.
    assert!(peers[0].send_dc(
        "or-rel",
        &encode_board_control(BoardAction::SetAllowParticipantsDraw { allow: false })
    ));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        canvas_state_msgs(&ps[1]).iter().any(|m| {
            matches!(
                m,
                CanvasMsg::BoardStateBroadcast {
                    allow_participants_draw: false,
                    ..
                }
            )
        })
    }));

    let commits_b = count_commits(&peers[1]);
    // B's commit, erase and clear-page are all refused now.
    assert!(peers[1].send_dc(
        "or-rel",
        &encode_object_commit(wb_scope(0), 10, &wb_rect(20))
    ));
    assert!(peers[1].send_dc("or-rel", &encode_object_erase(wb_scope(0), a_id, 1)));
    assert!(peers[1].send_dc(
        "or-rel",
        &encode_board_clear(wb_scope(0), ClearMode::ClearPage)
    ));
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    assert_eq!(
        count_commits(&peers[1]),
        commits_b,
        "a refused commit still broadcast: {:?}",
        peers[1].received_dcs
    );
    assert!(
        canvas_msgs(&peers[1], "or-rel").iter().all(|m| !matches!(
            m,
            CanvasMsg::ObjectEraseBroadcast { .. } | CanvasMsg::BoardClearBroadcast { .. }
        )),
        "a refused erase/clear still broadcast"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.wb_rejected_permission >= 3
        }),
        "permission refusals not counted: wb_rejected_permission={}",
        handle.stats().wb_rejected_permission
    );

    // The owner's own commit still lands, stamped with the owner's id.
    assert!(peers[0].send_dc(
        "or-rel",
        &encode_object_commit(wb_scope(0), 2, &wb_rect(30))
    ));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        canvas_msgs(&ps[1], "or-rel").iter().any(|m| {
            matches!(
                m,
                CanvasMsg::ObjectCommitBroadcast { author, local_seq: 2, .. } if *author == a_id
            )
        })
    }));

    // Anti-spoofing: B forges a commit *broadcast* naming A. Dropped.
    assert!(peers[1].send_dc(
        "or-rel",
        &encode_object_commit_broadcast(wb_scope(0), a_id, 777, 999, 999, &wb_rect(40))
    ));
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    for p in &peers {
        assert!(
            canvas_msgs(p, "or-rel")
                .iter()
                .all(|m| !matches!(m, CanvasMsg::ObjectCommitBroadcast { local_seq: 777, .. })),
            "forged broadcast relayed to {}",
            p.label
        );
    }
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.wb_rejected_spoof >= 1
        }),
        "spoofed broadcast not counted: wb_rejected_spoof={}",
        handle.stats().wb_rejected_spoof
    );

    // Owner re-enables drawing; B's next commit broadcasts as B.
    assert!(peers[0].send_dc(
        "or-rel",
        &encode_board_control(BoardAction::SetAllowParticipantsDraw { allow: true })
    ));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        canvas_state_msgs(&ps[1]).iter().any(|m| {
            matches!(
                m,
                CanvasMsg::BoardStateBroadcast {
                    allow_participants_draw: true,
                    ..
                }
            )
        })
    }));
    assert!(peers[1].send_dc("or-rel", &encode_object_commit(wb_scope(0), 11, &wb_text())));
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            canvas_msgs(&ps[0], "or-rel").iter().any(|m| matches!(
                m,
                CanvasMsg::ObjectCommitBroadcast { author, local_seq: 11, .. } if *author == b_id
            ))
        }),
        "B's re-enabled commit never broadcast as B: {:?}",
        peers[0].received_dcs
    );
    assert!(
        peers.iter().all(|p| p.connected),
        "a refusal took a session down"
    );
}

/// Stage arbiter: authorizing a screen while the board is open closes
/// the board (broadcast, pages preserved); opening the board while the
/// screen is authorized is refused; releasing the screen lets the board
/// reopen with its objects intact (proved by a resync snapshot).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whiteboard_stage_arbiter_screen_closes_board() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "wb-stage-room";

    let mut peers = vec![
        connect_dc_retrying(&handle, "sa", ROOM, &[DataChannelKind::Reliable]).await,
        connect_dc_retrying(&handle, "sb", ROOM, &[DataChannelKind::Reliable]).await,
    ];
    wait_dc_open(&mut peers, &["or-rel"], Duration::from_secs(20));
    let a_id = sender_id_for_participant("sa");

    assert!(peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        count_state(&ps[1], true) >= 1
    }));
    assert!(peers[0].send_dc(
        "or-rel",
        &encode_object_commit(wb_scope(0), 1, &wb_rect(10))
    ));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        count_commits(&ps[1]) >= 1
    }));

    // Authorize the screen: the board must close for the whole room.
    handle.set_screen_sharing("sa", true);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            count_state(&ps[1], false) >= 1
        }),
        "screen authorization did not close the board: {:?}",
        peers[1].received_dcs
    );

    // Opening over the authorized screen is refused (counted, silent).
    let opens = count_state(&peers[1], true);
    assert!(peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)));
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(1200));
    assert_eq!(
        count_state(&peers[1], true),
        opens,
        "board reopened over an authorized screen"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.wb_rejected_stage >= 1
        }),
        "stage refusal not counted: wb_rejected_stage={}",
        handle.stats().wb_rejected_stage
    );

    // Release the screen; the board reopens.
    handle.set_screen_sharing("sa", false);
    assert!(peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)));
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        count_state(&ps[1], true) > opens
    }));

    // Pages survived the arbiter close: B's resync snapshot has the object.
    assert!(peers[1].send_dc("or-rel", &encode_resync_request(1)));
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && snapshot_frames(&peers[1]).is_none() {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let frames = snapshot_frames(&peers[1]).expect("resync snapshot never arrived");
    assert!(
        frames.iter().any(|m| matches!(
            m,
            CanvasMsg::ObjectCommitBroadcast { author, local_seq: 1, .. } if *author == a_id
        )),
        "pre-screen object lost across the arbiter close: {frames:?}"
    );
    assert!(peers.iter().all(|p| p.connected));
}

/// Twelve-peer whiteboard storm (12, not 50: fifty sequential str0m
/// connects plus this storm would blow the suite's bounded-runtime
/// budget on a loaded host; the 50-peer shape is already covered for
/// reactions in `fifty_peer_reaction_storm_rate_limited_over_pub_only`,
/// and twelve senders are enough to prove both limiters bind).
/// Every peer fires LaserMove + ObjectCommit rounds as fast as the
/// harness pumps: the realtime (60/s burst 15) and reliable (20/s
/// burst 10) limiters must drop the excess (counted), accepted traffic
/// stays far under the sent total, nothing disconnects, and the SFU
/// fans out healthy traffic afterwards. The 2000-object page cap
/// itself is a state-level bound unit-tested in the whiteboard module
/// (360 storm commits cannot reach it); here the cap's invariant is
/// that accepted commits never exceed what was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whiteboard_twelve_peer_storm_rate_limited() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "wb-storm-room";
    const PEERS: usize = 12;
    const ROUNDS: u16 = 40;

    let mut peers = connect_storm_seats(
        &handle,
        "ws",
        ROOM,
        PEERS,
        &[DataChannelKind::Realtime, DataChannelKind::Reliable],
    )
    .await;
    wait_dc_open(&mut peers, &["or-rt", "or-rel"], Duration::from_secs(20));

    // Peer 0 owns the board so drawing is allowed for the whole room.
    assert!(peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)));
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(900));

    // Write every round into every peer's SCTP queue first, then pump:
    // the sends then reach the SFU inside a few sweep stamps, so the
    // bursts (15 realtime / 10 reliable) bind before refill can -- the
    // same physics fifty_peer_reaction_storm relies on. Pumping between
    // rounds would spread arrivals over refill time and admit all.
    for (i, p) in peers.iter_mut().enumerate() {
        for round in 0..ROUNDS {
            let laser = encode_laser_move(
                wb_scope(0),
                round.wrapping_mul(1000).wrapping_add(i as u16),
                4242,
            );
            assert!(
                p.send_dc("or-rt", &laser),
                "storm peer {} could not write laser round {round}",
                p.label
            );
            let commit = encode_object_commit(wb_scope(0), u32::from(round), &wb_rect(10));
            assert!(
                p.send_dc("or-rel", &commit),
                "storm peer {} could not write commit round {round}",
                p.label
            );
        }
    }
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(2500));

    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(6), |s| {
            s.wb_rt_dropped_ratelimit > 0 && s.wb_rel_dropped_ratelimit > 0
        }),
        "storm was not rate limited on both tiers: rt={} rel={}",
        handle.stats().wb_rt_dropped_ratelimit,
        handle.stats().wb_rel_dropped_ratelimit
    );
    let stats = handle.stats();

    let lasers_at_0 = canvas_msgs(&peers[0], "or-rt")
        .iter()
        .filter(|m| matches!(m, CanvasMsg::LaserBroadcast { .. }))
        .count() as u64;
    let sent_each = PEERS as u64 * u64::from(ROUNDS);
    assert!(
        lasers_at_0 > 0 && lasers_at_0 < sent_each,
        "laser fan-out to peer0 was {lasers_at_0}, sent {sent_each} (unlimited would deliver all)"
    );
    let commits_at_0 = count_commits(&peers[0]) as u64;
    assert!(
        commits_at_0 > 0 && commits_at_0 < sent_each,
        "commit fan-out to peer0 was {commits_at_0}, sent {sent_each}"
    );
    assert!(
        stats.wb_commits > 0 && stats.wb_commits <= sent_each,
        "accepted commits {} outside (0, {sent_each}]",
        stats.wb_commits
    );
    assert_eq!(
        handle.stats().publishers,
        PEERS,
        "the storm reaped a publisher session"
    );

    // Still healthy afterwards: a fresh laser and commit from peer 3
    // (burst refilled over the drain) reach peer 0, stamped as peer 3.
    let p3_id = sender_id_for_participant("ws3");
    assert!(peers[3].send_dc("or-rt", &encode_laser_move(wb_scope(0), 54321, 12345)));
    assert!(peers[3].send_dc(
        "or-rel",
        &encode_object_commit(wb_scope(0), 9999, &wb_rect(50))
    ));
    // Pump every leg until peer0 sees both post-storm messages.
    let until = Instant::now() + Duration::from_secs(10);
    let mut saw_laser = false;
    let mut saw_commit = false;
    while Instant::now() < until && !(saw_laser && saw_commit) {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        saw_laser = canvas_msgs(&peers[0], "or-rt").iter().any(|m| {
            matches!(m, CanvasMsg::LaserBroadcast { x: 54321, sender_id, .. } if *sender_id == p3_id)
        });
        saw_commit = canvas_msgs(&peers[0], "or-rel").iter().any(|m| {
            matches!(m, CanvasMsg::ObjectCommitBroadcast { author, local_seq: 9999, .. } if *author == p3_id)
        });
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(saw_laser, "peer0 never saw the post-storm laser from peer3");
    assert!(
        saw_commit,
        "peer0 never saw the post-storm commit from peer3"
    );
    assert!(
        peers.iter().all(|p| p.connected),
        "the storm took a session down"
    );
}

// ---------------------------------------------------------------------------
// Screen-annotation tests: the SFU-stamped annotation layer over the same
// real loopback peers as the whiteboard tests above. The share is started by
// the screen gate (`set_screen_sharing`), not by a board control, and the
// "presenter" is the peer the room authorized for the screen -- the SFU has
// no host notion of its own (`crate::annotation`).
// ---------------------------------------------------------------------------

/// The wire scope of an annotation op on share `session`.
fn ann_scope(session: u32) -> CanvasScope {
    CanvasScope::ScreenAnnotation {
        share_session: session,
    }
}

/// Every `AnnotationStateBroadcast` this peer received on `or-rel`, as
/// `(active, share_session, presenter_id, allow_viewers_annotate, revision)`.
fn ann_states(peer: &Peer) -> Vec<(bool, u32, u64, bool, u64)> {
    canvas_msgs(peer, "or-rel")
        .into_iter()
        .filter_map(|m| match m {
            CanvasMsg::AnnotationStateBroadcast {
                active,
                share_session,
                presenter_id,
                allow_viewers_annotate,
                revision,
            } => Some((
                active,
                share_session,
                presenter_id,
                allow_viewers_annotate,
                revision,
            )),
            _ => None,
        })
        .collect()
}

/// Every `AnnotationControl` this peer received on `or-rel`, as its allow flag.
fn ann_controls(peer: &Peer) -> Vec<bool> {
    canvas_msgs(peer, "or-rel")
        .into_iter()
        .filter_map(|m| match m {
            CanvasMsg::AnnotationControl {
                allow_viewers_annotate,
            } => Some(allow_viewers_annotate),
            _ => None,
        })
        .collect()
}

/// Annotation-scoped `ObjectCommitBroadcast`s this peer received, as
/// `(author, local_seq, z_order, revision)`.
fn ann_commits(peer: &Peer) -> Vec<(u64, u32, u64, u64)> {
    canvas_msgs(peer, "or-rel")
        .into_iter()
        .filter_map(|m| match m {
            CanvasMsg::ObjectCommitBroadcast {
                scope: CanvasScope::ScreenAnnotation { .. },
                author,
                local_seq,
                z_order,
                revision,
                ..
            } => Some((author, local_seq, z_order, revision)),
            _ => None,
        })
        .collect()
}

/// Annotation-scoped `ObjectEraseBroadcast`s this peer received, as
/// `(target_author, target_seq)`.
fn ann_erases(peer: &Peer) -> Vec<(u64, u32)> {
    canvas_msgs(peer, "or-rel")
        .into_iter()
        .filter_map(|m| match m {
            CanvasMsg::ObjectEraseBroadcast {
                scope: CanvasScope::ScreenAnnotation { .. },
                target_author,
                target_seq,
                ..
            } => Some((target_author, target_seq)),
            _ => None,
        })
        .collect()
}

/// Annotation-scoped `BoardClearBroadcast`s this peer received, as
/// `(clear_mode, actor_id, revision)`.
fn ann_clears(peer: &Peer) -> Vec<(ClearMode, u64, u64)> {
    canvas_msgs(peer, "or-rel")
        .into_iter()
        .filter_map(|m| match m {
            CanvasMsg::BoardClearBroadcast {
                scope: CanvasScope::ScreenAnnotation { .. },
                clear_mode,
                actor_id,
                revision,
            } => Some((clear_mode, actor_id, revision)),
            _ => None,
        })
        .collect()
}

/// `LaserBroadcast`s this peer received on `or-rt`, as
/// `(scope, sender_id, x, y)`.
fn laser_broadcasts(peer: &Peer) -> Vec<(CanvasScope, u64, u16, u16)> {
    canvas_msgs(peer, "or-rt")
        .into_iter()
        .filter_map(|m| match m {
            CanvasMsg::LaserBroadcast {
                scope,
                sender_id,
                x,
                y,
                ..
            } => Some((scope, sender_id, x, y)),
            _ => None,
        })
        .collect()
}

/// Reassemble a peer's snapshot chunks grouped by `snapshot_id` and parse the
/// u16 length-prefixed frames, returning the newest complete stream with its
/// id. `snapshot_frames` groups by chunk index only, which is enough when one
/// stream is in flight; annotation tests can see several (the join snapshot
/// and an explicit resync), and chunks from different streams share indices,
/// so this helper keeps each stream whole instead of merging them.
fn snapshot_frames_by_id(peer: &Peer) -> Option<(u32, Vec<CanvasMsg>)> {
    type SnapshotGroups = Vec<(u32, Vec<(u16, u16, Vec<u8>)>)>;
    let mut groups: SnapshotGroups = Vec::new();
    for m in canvas_msgs(peer, "or-rel") {
        if let CanvasMsg::BoardSnapshotChunk {
            snapshot_id,
            chunk_idx,
            total_chunks,
            payload,
            ..
        } = m
        {
            match groups.iter_mut().find(|(id, _)| *id == snapshot_id) {
                Some((_, chunks)) => chunks.push((chunk_idx, total_chunks, payload)),
                None => groups.push((snapshot_id, vec![(chunk_idx, total_chunks, payload)])),
            }
        }
    }
    groups.sort_by_key(|(id, _)| *id);
    for (id, mut chunks) in groups.into_iter().rev() {
        chunks.sort_by_key(|c| c.0);
        let total = usize::from(chunks[0].1);
        if chunks.len() < total {
            continue;
        }
        if chunks
            .iter()
            .enumerate()
            .take(total)
            .any(|(want, (idx, _, _))| usize::from(*idx) != want)
        {
            continue;
        }
        let stream: Vec<u8> = chunks.iter().flat_map(|c| c.2.iter().copied()).collect();
        let mut frames = Vec::new();
        let mut pos = 0usize;
        let mut complete = true;
        while pos < stream.len() {
            if pos + 2 > stream.len() {
                complete = false;
                break;
            }
            let len = usize::from(u16::from_le_bytes([stream[pos], stream[pos + 1]]));
            pos += 2;
            if pos + len > stream.len() {
                complete = false;
                break;
            }
            match openroom_proto::canvas::decode(DataChannelKind::Reliable, &stream[pos..pos + len])
            {
                Ok(frame) => frames.push(frame),
                Err(_) => {
                    complete = false;
                    break;
                }
            }
            pos += len;
        }
        if complete {
            return Some((id, frames));
        }
    }
    None
}

/// The share lifecycle: authorizing the screen mints session 1 and broadcasts
/// it, stopping ends it (inactive, session 0), restarting mints session 2
/// (never reusing 1), and an op still tagged session 1 after the restart is a
/// stale-session drop: counted, mutating nothing, broadcasting nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn annotation_session_lifecycle_and_stale_session_rejected() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ann-lifecycle-room";

    let mut peers = vec![
        connect_dc_retrying(&handle, "ann-a", ROOM, &[DataChannelKind::Reliable]).await,
        connect_dc_retrying(&handle, "ann-b", ROOM, &[DataChannelKind::Reliable]).await,
    ];
    wait_dc_open(&mut peers, &["or-rel"], Duration::from_secs(20));
    let a_id = sender_id_for_participant("ann-a");

    // Authorizing the screen mints the room's first annotation share and
    // broadcasts it to every peer in the room (the presenter included).
    handle.set_screen_sharing("ann-a", true);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| {
                ann_states(p)
                    .iter()
                    .any(|(active, session, presenter, allow, _)| {
                        *active && *session == 1 && *presenter == a_id && !*allow
                    })
            })
        }),
        "both peers must see share session 1 start: a={:?} b={:?}",
        ann_states(&peers[0]),
        ann_states(&peers[1])
    );

    // Stopping the share ends it: inactive, session 0.
    handle.set_screen_sharing("ann-a", false);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| {
                ann_states(p)
                    .iter()
                    .any(|(active, session, ..)| !*active && *session == 0)
            })
        }),
        "the stop was not broadcast: a={:?} b={:?}",
        ann_states(&peers[0]),
        ann_states(&peers[1])
    );

    // A restart mints session 2: the last session is never reused, so a stale
    // client op naming 1 can be told apart from the live share.
    handle.set_screen_sharing("ann-a", true);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| {
                ann_states(p)
                    .iter()
                    .any(|(active, session, ..)| *active && *session == 2)
            })
        }),
        "the restart did not mint session 2: a={:?} b={:?}",
        ann_states(&peers[0]),
        ann_states(&peers[1])
    );

    // A commit still tagged with session 1 mutates nothing: counted as a
    // stale-session drop, and no broadcast reaches anyone.
    let commits_before: Vec<usize> = peers.iter().map(|p| ann_commits(p).len()).collect();
    assert!(
        peers[1].send_dc(
            "or-rel",
            &encode_object_commit(ann_scope(1), 1, &wb_rect(70))
        ),
        "the stale commit could not be written"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ann_stale_session_dropped >= 1
        }),
        "the stale-session commit was not counted: ann_stale_session_dropped={}",
        handle.stats().ann_stale_session_dropped
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    for (i, p) in peers.iter().enumerate() {
        assert_eq!(
            ann_commits(p).len(),
            commits_before[i],
            "a stale-session commit broadcast to {}: {:?}",
            p.label,
            p.received_dcs
        );
    }
}

/// The viewer permission matrix end to end: viewer annotation is off by
/// default (a viewer commit is refused and counted, silently), the presenter's
/// `AnnotationControl` grant turns it on (the viewer's commit then fans out
/// stamped with the viewer's SFU-derived id), a viewer still cannot erase the
/// presenter's object or clear the layer, its own object is its to erase, and
/// the presenter's `ClearViewers` removes exactly the viewer's objects --
/// proved by a resync snapshot, then by the z-order/revision of a fresh commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn annotation_viewer_permissions_default_off_then_on_and_clear_viewers() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ann-perm-room";

    let mut peers = vec![
        connect_dc_retrying(&handle, "ann-p", ROOM, &[DataChannelKind::Reliable]).await,
        connect_dc_retrying(&handle, "ann-v", ROOM, &[DataChannelKind::Reliable]).await,
    ];
    wait_dc_open(&mut peers, &["or-rel"], Duration::from_secs(20));
    let p_id = sender_id_for_participant("ann-p");
    let v_id = sender_id_for_participant("ann-v");

    handle.set_screen_sharing("ann-p", true);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_states(&ps[0])
                .iter()
                .any(|(active, session, ..)| *active && *session == 1)
        }),
        "the share did not start: {:?}",
        ann_states(&peers[0])
    );

    // The presenter draws while the layer is view-only for everyone else.
    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_object_commit(ann_scope(1), 1, &wb_rect(10))
        ),
        "the presenter could not commit"
    );
    assert!(pump_until(&mut peers, Duration::from_secs(10), |ps| {
        ann_commits(&ps[0])
            .iter()
            .any(|(author, seq, ..)| *author == p_id && *seq == 1)
    }));

    // The viewer's commit while allow is off is refused: counted, and no
    // broadcast reaches anyone (the presenter least of all).
    assert!(
        peers[1].send_dc(
            "or-rel",
            &encode_object_commit(ann_scope(1), 10, &wb_rect(20))
        ),
        "the viewer could not write its commit"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ann_permission_denied >= 1
        }),
        "the refused viewer commit was not counted: ann_permission_denied={}",
        handle.stats().ann_permission_denied
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    for p in &peers {
        assert!(
            ann_commits(p).iter().all(|(author, ..)| *author != v_id),
            "a refused viewer commit broadcast to {}: {:?}",
            p.label,
            p.received_dcs
        );
    }

    // The presenter grants viewer annotation; the grant broadcasts.
    assert!(
        peers[0].send_dc("or-rel", &encode_annotation_control(true)),
        "the presenter could not send AnnotationControl"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter()
                .all(|p| ann_controls(p).iter().any(|allow| *allow))
        }),
        "the allow grant did not broadcast: p={:?} v={:?}",
        ann_controls(&peers[0]),
        ann_controls(&peers[1])
    );

    // The same viewer commit now fans out, stamped with the viewer's id.
    assert!(
        peers[1].send_dc(
            "or-rel",
            &encode_object_commit(ann_scope(1), 11, &wb_text())
        ),
        "the viewer could not write its allowed commit"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_commits(&ps[0])
                .iter()
                .any(|(author, seq, ..)| *author == v_id && *seq == 11)
        }),
        "the allowed viewer commit never fanned out stamped as the viewer: {:?}",
        peers[0].received_dcs
    );

    // Still not a manager: the presenter's object is not the viewer's to erase.
    let denied = handle.stats().ann_permission_denied;
    assert!(
        peers[1].send_dc("or-rel", &encode_object_erase(ann_scope(1), p_id, 1)),
        "the viewer could not write the erase"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ann_permission_denied > denied
        }),
        "the refused viewer erase was not counted: ann_permission_denied={}",
        handle.stats().ann_permission_denied
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    assert!(
        ann_erases(&peers[0]).is_empty(),
        "a refused viewer erase broadcast: {:?}",
        peers[0].received_dcs
    );

    // Its own object is.
    assert!(
        peers[1].send_dc("or-rel", &encode_object_erase(ann_scope(1), v_id, 11)),
        "the viewer could not erase its own object"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_erases(&ps[0])
                .iter()
                .any(|(author, seq)| *author == v_id && *seq == 11)
        }),
        "the viewer's own erase did not broadcast: {:?}",
        peers[0].received_dcs
    );

    // One more viewer object, so the presenter's ClearViewers has something
    // to remove.
    assert!(
        peers[1].send_dc(
            "or-rel",
            &encode_object_commit(ann_scope(1), 12, &wb_rect(30))
        ),
        "the viewer could not write its second object"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_commits(&ps[0])
                .iter()
                .any(|(author, seq, ..)| *author == v_id && *seq == 12)
        }),
        "the viewer's second object did not broadcast"
    );
    let (v2_z, v2_rev) = ann_commits(&peers[0])
        .iter()
        .find(|(author, seq, ..)| *author == v_id && *seq == 12)
        .map(|(_, _, z, r)| (*z, *r))
        .expect("the viewer's second commit is missing");

    // ClearViewers is presenter-only even while allow is on.
    let denied = handle.stats().ann_permission_denied;
    assert!(
        peers[1].send_dc(
            "or-rel",
            &encode_board_clear(ann_scope(1), ClearMode::ClearViewers)
        ),
        "the viewer could not write the clear"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ann_permission_denied > denied
        }),
        "the refused viewer clear was not counted: ann_permission_denied={}",
        handle.stats().ann_permission_denied
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    assert!(
        ann_clears(&peers[0]).is_empty(),
        "a refused viewer clear broadcast: {:?}",
        peers[0].received_dcs
    );

    // The presenter's ClearViewers removes the viewer's objects and keeps its
    // own, verified against the authoritative snapshot.
    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_board_clear(ann_scope(1), ClearMode::ClearViewers)
        ),
        "the presenter could not clear the viewers"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_clears(&ps[0])
                .iter()
                .any(|(mode, actor, _)| *mode == ClearMode::ClearViewers && *actor == p_id)
        }),
        "the presenter's ClearViewers did not broadcast: {:?}",
        peers[0].received_dcs
    );
    assert!(
        peers[1].send_dc("or-rel", &encode_resync_request(2)),
        "the viewer could not ask for a resync"
    );
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && snapshot_frames_by_id(&peers[1]).is_none() {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
    }
    let (_, frames) = snapshot_frames_by_id(&peers[1]).expect("the resync snapshot never arrived");
    let snapshot_authors: Vec<u64> = frames
        .iter()
        .filter_map(|m| match m {
            CanvasMsg::ObjectCommitBroadcast { author, .. } => Some(*author),
            _ => None,
        })
        .collect();
    assert_eq!(
        snapshot_authors,
        vec![p_id],
        "ClearViewers must leave exactly the presenter's object: {frames:?}"
    );
    assert!(
        matches!(
            frames.first(),
            Some(CanvasMsg::AnnotationStateBroadcast {
                active,
                allow_viewers_annotate,
                ..
            }) if *active && *allow_viewers_annotate
        ),
        "the snapshot state frame is wrong: {frames:?}"
    );

    // And a fresh commit continues the z-order and revision: ClearViewers
    // rebuilt the index, it did not reset the layer's history.
    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_object_commit(ann_scope(1), 2, &wb_rect(40))
        ),
        "the presenter could not write the post-clear commit"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_commits(&ps[1])
                .iter()
                .any(|(author, seq, ..)| *author == p_id && *seq == 2)
        }),
        "the post-clear commit did not broadcast"
    );
    let (p2_z, p2_rev) = ann_commits(&peers[1])
        .iter()
        .find(|(author, seq, ..)| *author == p_id && *seq == 2)
        .map(|(_, _, z, r)| (*z, *r))
        .expect("the post-clear commit is missing");
    assert_eq!(
        p2_z,
        v2_z + 1,
        "ClearViewers reset the z-order counter ({v2_z} -> {p2_z})"
    );
    assert!(
        p2_rev > v2_rev,
        "ClearViewers reset the revision ({v2_rev} -> {p2_rev})"
    );
    assert!(peers.iter().all(|p| p.connected));
}

/// Late-joiner sync: the presenter draws two objects on the share, a third
/// peer joins afterwards, and the SFU hands it the standalone state broadcast
/// plus a snapshot chunk stream that reconstructs the same objects and
/// revision. An explicit domain-2 resync re-sends the identical layer under a
/// newer snapshot id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn annotation_late_joiner_snapshot_sync() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ann-snapshot-room";
    let both = [DataChannelKind::Realtime, DataChannelKind::Reliable];

    let mut peers = vec![
        connect_dc_retrying(&handle, "ann-p", ROOM, &both).await,
        connect_dc_retrying(&handle, "ann-f", ROOM, &both).await,
    ];
    wait_dc_open(&mut peers, &["or-rt", "or-rel"], Duration::from_secs(20));
    let p_id = sender_id_for_participant("ann-p");

    handle.set_screen_sharing("ann-p", true);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| {
                ann_states(p)
                    .iter()
                    .any(|(active, session, ..)| *active && *session == 1)
            })
        }),
        "the share did not start: {:?}",
        ann_states(&peers[0])
    );

    // Two objects on the layer, drawn by the presenter; the seated follower
    // receives them live.
    let objects: [(CanvasObjectData, u32); 2] = [(wb_rect(10), 1), (wb_pen(), 2)];
    for (i, (data, seq)) in objects.iter().enumerate() {
        assert!(
            peers[0].send_dc("or-rel", &encode_object_commit(ann_scope(1), *seq, data)),
            "the presenter could not commit object {i}"
        );
        let want = i + 1;
        assert!(
            pump_until(&mut peers, Duration::from_secs(10), |ps| {
                ann_commits(&ps[1]).len() >= want
            }),
            "the follower did not receive live commit {i}: {:?}",
            ann_commits(&peers[1])
        );
    }

    // Third peer joins after the layer exists. Opening its reliable channel
    // is the join trigger: the SFU sends the standalone state broadcast plus
    // the framed snapshot stream (state first, then every object in z-order).
    let mut late = vec![connect_dc_retrying(&handle, "ann-l", ROOM, &both).await];
    wait_dc_open(&mut late, &["or-rt", "or-rel"], Duration::from_secs(20));
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until && snapshot_frames_by_id(&late[0]).is_none() {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        let _ = late[0].pump();
    }
    let (join_snapshot_id, frames) = snapshot_frames_by_id(&late[0])
        .expect("the late joiner never got a complete annotation snapshot");
    assert!(
        ann_states(&late[0])
            .iter()
            .any(|(active, session, presenter, allow, _)| {
                *active && *session == 1 && *presenter == p_id && !*allow
            }),
        "the late joiner missed the standalone state broadcast: {:?}",
        ann_states(&late[0])
    );
    let revision = match frames.last() {
        Some(CanvasMsg::ObjectCommitBroadcast { revision, .. }) => *revision,
        other => panic!("the snapshot ends with {other:?}"),
    };
    assert_eq!(
        frames[0],
        CanvasMsg::AnnotationStateBroadcast {
            active: true,
            share_session: 1,
            presenter_id: p_id,
            allow_viewers_annotate: false,
            revision,
        },
        "the snapshot must start with the layer state"
    );
    assert_eq!(
        frames.len(),
        1 + objects.len(),
        "snapshot frames: {frames:?}"
    );
    for (i, (frame, (data, seq))) in frames[1..].iter().zip(objects.iter()).enumerate() {
        match frame {
            CanvasMsg::ObjectCommitBroadcast {
                scope,
                author,
                local_seq,
                z_order,
                data: d,
                ..
            } => {
                assert_eq!(*scope, ann_scope(1));
                assert_eq!(*author, p_id);
                assert_eq!(*local_seq, *seq);
                assert_eq!(*z_order, i as u64, "the snapshot must replay in z-order");
                assert_eq!(d, data);
            }
            other => panic!("a snapshot frame is not a commit broadcast: {other:?}"),
        }
    }

    // An explicit domain-2 resync re-sends the same layer: a newer snapshot
    // id, exactly the same frames.
    assert!(
        late[0].send_dc("or-rel", &encode_resync_request(2)),
        "the late joiner could not ask for a resync"
    );
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some((id, _)) = snapshot_frames_by_id(&late[0])
            && id > join_snapshot_id
        {
            break;
        }
        assert!(Instant::now() < until, "the resync snapshot never arrived");
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        let _ = late[0].pump();
    }
    let (resync_id, resync_frames) =
        snapshot_frames_by_id(&late[0]).expect("the resync snapshot vanished");
    assert!(
        resync_id > join_snapshot_id,
        "the resync reused snapshot id {resync_id}"
    );
    assert_eq!(
        resync_frames, frames,
        "the resync re-sent a different layer than the join snapshot"
    );
}

/// Laser relay accounting for both canvas scopes. A viewer's laser while
/// annotation is off is refused (counted as a permission denial, nothing
/// relayed); after the presenter's grant it relays as a `LaserBroadcast`
/// stamped with the viewer's id and `canvas_laser_relayed` grows. A
/// whiteboard-scope laser grows the same counter: `note_laser_relayed` runs
/// once per accepted move after the fan-out (sfu.rs), so the counter counts
/// relayed messages, not deliveries, and `> before` holds for any fan-out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn annotation_laser_relay_counted() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ann-laser-room";
    let both = [DataChannelKind::Realtime, DataChannelKind::Reliable];

    let mut peers = vec![
        connect_dc_retrying(&handle, "ann-p", ROOM, &both).await,
        connect_dc_retrying(&handle, "ann-v", ROOM, &both).await,
    ];
    wait_dc_open(&mut peers, &["or-rt", "or-rel"], Duration::from_secs(20));
    let v_id = sender_id_for_participant("ann-v");

    handle.set_screen_sharing("ann-p", true);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_states(&ps[0])
                .iter()
                .any(|(active, session, ..)| *active && *session == 1)
        }),
        "the share did not start: {:?}",
        ann_states(&peers[0])
    );

    // A viewer laser while viewer annotation is off is refused: counted as a
    // permission denial, never relayed.
    let relayed_before = handle.stats().canvas_laser_relayed;
    assert!(
        peers[1].send_dc("or-rt", &encode_laser_move(ann_scope(1), 11, 22)),
        "the viewer could not write its laser"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ann_permission_denied >= 1
        }),
        "the refused viewer laser was not counted: ann_permission_denied={}",
        handle.stats().ann_permission_denied
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    assert_eq!(
        handle.stats().canvas_laser_relayed,
        relayed_before,
        "a refused viewer laser was relayed and counted"
    );
    for p in &peers {
        assert!(
            laser_broadcasts(p).is_empty(),
            "a refused viewer laser reached {}: {:?}",
            p.label,
            p.received_dcs
        );
    }

    // The presenter grants annotation: the same laser now relays, stamped
    // with the viewer's SFU-derived id, to every peer (sender included).
    assert!(
        peers[0].send_dc("or-rel", &encode_annotation_control(true)),
        "the presenter could not grant annotation"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter()
                .all(|p| ann_controls(p).iter().any(|allow| *allow))
        }),
        "the grant did not broadcast"
    );
    let relayed_before = handle.stats().canvas_laser_relayed;
    assert!(
        peers[1].send_dc("or-rt", &encode_laser_move(ann_scope(1), 33, 44)),
        "the viewer could not write its allowed laser"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| {
                laser_broadcasts(p).iter().any(|(scope, sender, x, y)| {
                    *scope == ann_scope(1) && *sender == v_id && *x == 33 && *y == 44
                })
            })
        }),
        "the allowed viewer laser did not relay: p={:?} v={:?}",
        laser_broadcasts(&peers[0]),
        laser_broadcasts(&peers[1])
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.canvas_laser_relayed > relayed_before
        }),
        "the relayed annotation laser was not counted: canvas_laser_relayed={}",
        handle.stats().canvas_laser_relayed
    );

    // The counter covers the whiteboard scope too: with a board open, a
    // whiteboard laser relays and the same counter grows. A board cannot
    // open while the screen share is active (the stage arbiter refuses it),
    // so revoke the share first and wait for the stop broadcast before
    // opening.
    handle.set_screen_sharing("ann-p", false);
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ann_states(&ps[0])
                .iter()
                .any(|(active, session, ..)| !*active && *session == 0)
        }),
        "the share did not stop: {:?}",
        ann_states(&peers[0])
    );
    assert!(
        peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)),
        "the presenter could not open a board"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            count_state(&ps[1], true) >= 1
        }),
        "the board did not open: {:?}",
        peers[1].received_dcs
    );
    let relayed_before_wb = handle.stats().canvas_laser_relayed;
    assert!(
        peers[1].send_dc("or-rt", &encode_laser_move(wb_scope(0), 55, 66)),
        "the viewer could not write a whiteboard laser"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            laser_broadcasts(&ps[0])
                .iter()
                .any(|(scope, sender, x, y)| {
                    *scope == wb_scope(0) && *sender == v_id && *x == 55 && *y == 66
                })
        }),
        "the whiteboard laser did not relay: {:?}",
        laser_broadcasts(&peers[0])
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.canvas_laser_relayed > relayed_before_wb
        }),
        "the whiteboard laser was not counted: canvas_laser_relayed={}",
        handle.stats().canvas_laser_relayed
    );
    assert!(peers.iter().all(|p| p.connected));
}

// ---------------------------------------------------------------------------
// File-transfer tests: the SFU's file catalog and chunk relay, driven over the
// same real loopback peers as the whiteboard tests above. Control messages
// (offer / pull / abort / complete) ride `or-rel`, chunk data rides
// `or-files`, and every peer is a publisher leg -- the only leg the SFU writes
// data to.
// ---------------------------------------------------------------------------

/// Every file payload this peer received on `label`, decoded with that
/// channel's kind (chunks are legal only on `or-files`, the rest only on
/// `or-rel`). A payload that does not decode is not a file message the SFU
/// relayed, so it does not count here.
fn file_msgs(peer: &Peer, label: &str) -> Vec<FileMsg> {
    let kind = if label == "or-files" {
        DataChannelKind::Files
    } else {
        DataChannelKind::Reliable
    };
    peer.received_dcs
        .iter()
        .filter(|(l, _)| l == label)
        .filter_map(|(_, data)| decode_file(kind, data).ok())
        .collect()
}

/// The SFU's offer broadcasts this peer received on `or-rel`.
fn offer_broadcasts(peer: &Peer) -> Vec<FileMsg> {
    file_msgs(peer, "or-rel")
        .into_iter()
        .filter(|m| matches!(m, FileMsg::FileOfferBroadcast { .. }))
        .collect()
}

/// The first offer broadcast this peer holds, as `(file_id, sender_id)`.
fn first_offer(peer: &Peer) -> Option<(u64, u64)> {
    offer_broadcasts(peer).into_iter().find_map(|m| match m {
        FileMsg::FileOfferBroadcast {
            file_id, sender_id, ..
        } => Some((file_id, sender_id)),
        _ => None,
    })
}

/// The file chunks this peer received on `or-files`, as
/// `(chunk_idx, is_final, data)` in arrival order.
fn chunks_received(peer: &Peer) -> Vec<(u32, bool, Vec<u8>)> {
    file_msgs(peer, "or-files")
        .into_iter()
        .filter_map(|m| match m {
            FileMsg::FileChunk {
                chunk_idx,
                is_final,
                data,
                ..
            } => Some((chunk_idx, is_final, data)),
            _ => None,
        })
        .collect()
}

/// Inventory of a peer's raw `or-files` traffic for failure messages:
/// `(payload_len, decodes_as_chunk)` per payload. A relayed frame the peer
/// could not decode shows up as a length with `false`, which is told apart
/// from no traffic at all (empty) -- the difference between an SFU that drops
/// a chunk and one that relays bytes the client cannot parse.
fn files_inventory(peer: &Peer) -> Vec<(usize, bool)> {
    peer.received_dcs
        .iter()
        .filter(|(label, _)| label == "or-files")
        .map(|(_, data)| {
            (
                data.len(),
                matches!(
                    decode_file(DataChannelKind::Files, data),
                    Ok(FileMsg::FileChunk { .. })
                ),
            )
        })
        .collect()
}

/// A deterministic `len`-byte payload (an LCG), so a run is repeatable and
/// neighbouring chunks carry distinct data.
fn ft_payload(len: usize, seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut state = seed;
    while out.len() < len {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// SHA-256 of `data` (FIPS 180-4). Local to the test file: `openroom-media`
/// has no hash dependency, and the file protocol treats the digest as opaque
/// bytes, so the end-to-end test is the only place a real one is computed. It
/// is pinned to the published `"abc"` vector inside that test before its
/// verdict is trusted.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = (*slot).wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Lowercase hex of a 32-byte digest, for pinning [`sha256`] to a published
/// vector.
fn hex32(bytes: [u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// End-to-end unicast: three peers in one room, A offers a 1 MiB file, B pulls
/// it, and A streams all 32 chunks back. Only B receives file data -- C's
/// `or-files` channel stays empty even though C is seated and saw the offer,
/// proving the relay is targeted, not fanned out. The pull the sender sees is
/// stamped with B's authenticated id (not the payload's `peer_id: 0`), the
/// reassembled bytes equal the payload and hash to the offered digest, and B's
/// completion comes back to A stamped with B's id. The SFU's file counters
/// account for the whole run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_transfer_unicast_isolation_and_sha256_end_to_end() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ft-unicast-room";
    let rel_files = [DataChannelKind::Reliable, DataChannelKind::Files];

    let mut peers = vec![
        connect_dc_retrying(&handle, "fa", ROOM, &rel_files).await,
        connect_dc_retrying(&handle, "fb", ROOM, &rel_files).await,
        connect_dc_retrying(&handle, "fc", ROOM, &rel_files).await,
    ];
    wait_dc_open(&mut peers, &["or-rel", "or-files"], Duration::from_secs(20));
    let a_id = sender_id_for_participant("fa");
    let b_id = sender_id_for_participant("fb");

    // The digest helper is local, so pin it to the published FIPS 180-4
    // vector before trusting its verdict below: a wrong helper must fail here
    // instead of quietly agreeing with itself.
    assert_eq!(
        hex32(sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "the local SHA-256 does not match the FIPS 180-4 vector for \"abc\""
    );

    // A 1 MiB payload: exactly 32 chunks of FILE_CHUNK_SIZE.
    let payload = ft_payload(1024 * 1024, 0x5eed);
    let digest = sha256(&payload);
    let chunk = FILE_CHUNK_SIZE as usize;
    let total = payload.len().div_ceil(chunk);
    assert_eq!(total, 32);

    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_file_offer_send(
                1,
                payload.len() as u64,
                FILE_CHUNK_SIZE,
                digest,
                "t.bin",
                "application/octet-stream",
            )
        ),
        "A could not write the offer"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| !offer_broadcasts(p).is_empty())
        }),
        "every peer in the room must decode the offer broadcast"
    );

    // The SFU minted the id and stamped A's authenticated sender id; every
    // peer saw the same broadcast.
    let (file_id, sender_id) = first_offer(&peers[0]).expect("A's own offer broadcast");
    assert_eq!(sender_id, a_id);
    assert_ne!(file_id, 0, "the SFU minted the reserved no-file id");
    for p in &peers[1..] {
        assert_eq!(
            first_offer(p),
            Some((file_id, a_id)),
            "{} decoded a different offer broadcast",
            p.label
        );
    }

    // B pulls. The payload names peer_id 0 (a client that trusts nothing);
    // the SFU stamps the authenticated id of the puller.
    assert!(
        peers[1].send_dc("or-rel", &encode_file_pull_start(file_id, 7, 0, 8)),
        "B could not write the pull"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            file_msgs(&ps[0], "or-rel").iter().any(|m| matches!(
                m,
                FileMsg::FilePullStart { file_id: f, transfer_id: 7, peer_id, initial_credits: 8 }
                    if *f == file_id && *peer_id == b_id
            ))
        }),
        "A never received B's pull stamped with B's id: {:?}",
        file_msgs(&peers[0], "or-rel")
    );

    // A streams every chunk back on or-files. One in flight at a time keeps
    // the receiver's channel under its high-water mark, so no chunk is lost
    // to backpressure.
    for idx in 0..total {
        let start = idx * chunk;
        let end = (start + chunk).min(payload.len());
        assert!(
            peers[0].send_dc(
                "or-files",
                &encode_file_chunk(7, b_id, idx as u32, idx + 1 == total, &payload[start..end])
            ),
            "A could not write chunk {idx}"
        );
        assert!(
            pump_until(&mut peers, Duration::from_secs(10), |ps| {
                chunks_received(&ps[1]).len() > idx
            }),
            "B received {} of {} chunks; raw or-files at B: {:?}; \
             SFU ft_chunks_relayed={} ft_bytes_relayed={} ft_unauthorized_chunks_dropped={}",
            chunks_received(&peers[1]).len(),
            idx + 1,
            files_inventory(&peers[1]),
            handle.stats().ft_chunks_relayed,
            handle.stats().ft_bytes_relayed,
            handle.stats().ft_unauthorized_chunks_dropped
        );
    }

    // Unicast isolation: C is in the room and saw the offer, but not one
    // file-channel payload may reach it.
    assert!(
        peers[2]
            .received_dcs
            .iter()
            .all(|(label, _)| label != "or-files"),
        "C received file-channel payloads it was never a destination of"
    );

    // Reassemble and verify against the offered bytes and digest.
    let mut got = chunks_received(&peers[1]);
    got.sort_by_key(|(idx, _, _)| *idx);
    assert_eq!(got.len(), total, "B received {} chunks", got.len());
    for (i, (idx, is_final, data)) in got.iter().enumerate() {
        assert_eq!(*idx, i as u32, "chunk {i} arrived out of order");
        assert_eq!(*is_final, i + 1 == total, "wrong final flag on chunk {i}");
        assert_eq!(
            data.as_slice(),
            &payload[i * chunk..(i + 1) * chunk],
            "chunk {i} data differs from the payload"
        );
    }
    let assembled: Vec<u8> = got
        .iter()
        .flat_map(|(_, _, data)| data.iter().copied())
        .collect();
    assert_eq!(
        assembled, payload,
        "reassembled bytes differ from what was offered"
    );
    assert_eq!(
        sha256(&assembled),
        digest,
        "reassembled bytes do not hash to the offered digest"
    );

    // B completes: the SFU forwards it to A stamped with B's authoritative id.
    assert!(
        peers[1].send_dc("or-rel", &encode_file_complete(7, 0, digest)),
        "B could not write the completion"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            file_msgs(&ps[0], "or-rel").iter().any(|m| {
                matches!(
                    m,
                    FileMsg::FileComplete { transfer_id: 7, peer_id, verified_sha256 }
                        if *peer_id == b_id && *verified_sha256 == digest
                )
            })
        }),
        "A never received B's completion stamped with B's id: {:?}",
        file_msgs(&peers[0], "or-rel")
    );

    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ft_offers >= 1
                && s.ft_pulls >= 1
                && s.ft_chunks_relayed >= total as u64
                && s.ft_bytes_relayed >= payload.len() as u64
        }),
        "file counters missed the run: offers={} pulls={} chunks={} bytes={}",
        handle.stats().ft_offers,
        handle.stats().ft_pulls,
        handle.stats().ft_chunks_relayed,
        handle.stats().ft_bytes_relayed
    );
    assert!(
        peers.iter().all(|p| p.connected),
        "a file op took a session down"
    );
}

/// Late join plus sender departure. A offers a file; D joins afterwards and the
/// join drain replays the outstanding offer to it (the catalog, not the live
/// broadcast, is what a late joiner syncs from). B pulls and receives some
/// chunks; then A leaves the room for good (`drop_label`, the room-level
/// departure -- `drop_role` deliberately keeps file state for a transport
/// reconnect), which withdraws the offer as `SenderLeft` to the room and
/// aborts B's running transfer with a `SenderLeft` abort stamped with A's id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_transfer_late_joiner_catalog_and_sender_leave_withdraw() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ft-leave-room";
    let rel_files = [DataChannelKind::Reliable, DataChannelKind::Files];

    let mut peers = vec![
        connect_dc_retrying(&handle, "la", ROOM, &rel_files).await,
        connect_dc_retrying(&handle, "lb", ROOM, &rel_files).await,
    ];
    wait_dc_open(&mut peers, &["or-rel", "or-files"], Duration::from_secs(20));
    let a_id = sender_id_for_participant("la");
    let b_id = sender_id_for_participant("lb");

    let payload = ft_payload(256 * 1024, 0xbeef);
    let digest = sha256(&payload);
    let chunk = FILE_CHUNK_SIZE as usize;

    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_file_offer_send(
                1,
                payload.len() as u64,
                FILE_CHUNK_SIZE,
                digest,
                "late.bin",
                "application/octet-stream",
            )
        ),
        "A could not write the offer"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| !offer_broadcasts(p).is_empty())
        }),
        "the seated peers never decoded the offer broadcast"
    );
    let (file_id, _) = first_offer(&peers[0]).expect("the offer broadcast");

    // D joins after the offer exists. Opening its reliable channel is the
    // join trigger: the SFU replays every outstanding offer on it.
    peers.push(connect_dc_retrying(&handle, "ld", ROOM, &rel_files).await);
    wait_dc_open(
        &mut peers[2..],
        &["or-rel", "or-files"],
        Duration::from_secs(20),
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            first_offer(&ps[2]) == Some((file_id, a_id))
        }),
        "the late joiner never received the outstanding offer: {:?}",
        file_msgs(&peers[2], "or-rel")
    );

    // B starts a download and receives the first few chunks.
    assert!(
        peers[1].send_dc("or-rel", &encode_file_pull_start(file_id, 7, 0, 4)),
        "B could not write the pull"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            file_msgs(&ps[0], "or-rel").iter().any(|m| {
                matches!(
                    m,
                    FileMsg::FilePullStart { file_id: f, transfer_id: 7, peer_id, .. }
                        if *f == file_id && *peer_id == b_id
                )
            })
        }),
        "A never received B's pull: {:?}",
        file_msgs(&peers[0], "or-rel")
    );
    for idx in 0..4usize {
        let start = idx * chunk;
        assert!(
            peers[0].send_dc(
                "or-files",
                &encode_file_chunk(7, b_id, idx as u32, false, &payload[start..start + chunk])
            ),
            "A could not write chunk {idx}"
        );
        assert!(
            pump_until(&mut peers, Duration::from_secs(10), |ps| {
                chunks_received(&ps[1]).len() > idx
            }),
            "B received {} of {} chunks; raw or-files at B: {:?}; \
             SFU ft_chunks_relayed={} ft_bytes_relayed={} ft_unauthorized_chunks_dropped={}",
            chunks_received(&peers[1]).len(),
            idx + 1,
            files_inventory(&peers[1]),
            handle.stats().ft_chunks_relayed,
            handle.stats().ft_bytes_relayed,
            handle.stats().ft_unauthorized_chunks_dropped
        );
    }

    // A leaves the room for good: the SFU settles its file state immediately.
    handle.drop_label("la");
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            let b = file_msgs(&ps[1], "or-rel");
            let aborted = b.iter().any(|m| matches!(
                m,
                FileMsg::FileAbort { transfer_id: 7, peer_id, reason: FileAbortReason::SenderLeft }
                    if *peer_id == a_id
            ));
            let withdrawn = b.iter().any(|m| matches!(
                m,
                FileMsg::FileWithdrawBroadcast { file_id: f, sender_id, reason: WithdrawReason::SenderLeft }
                    if *f == file_id && *sender_id == a_id
            ));
            aborted && withdrawn
        }),
        "B missed the abort/withdraw after A left: {:?}",
        file_msgs(&peers[1], "or-rel")
    );
    // The withdrawal is room-wide: the late joiner hears it too.
    assert!(
        file_msgs(&peers[2], "or-rel").iter().any(|m| matches!(
            m,
            FileMsg::FileWithdrawBroadcast { file_id: f, sender_id, reason: WithdrawReason::SenderLeft }
                if *f == file_id && *sender_id == a_id
        )),
        "the late joiner missed the room-wide withdrawal: {:?}",
        file_msgs(&peers[2], "or-rel")
    );
}

/// The concurrency caps and the chunk triple. A offers one file; B, C and D
/// each pull it (the sender's 3-upload cap is now full); E's fourth pull is
/// refused as `Busy` before registration, so A never receives a fourth pull and
/// E receives nothing back (the refusal is counted on the SFU's cap counter).
/// Then C sends a chunk naming B's transfer and B as destination -- but C is
/// the authenticated sender, so the catalog's `(sender, dest, transfer)` triple
/// refuses it: B receives nothing and the SFU counts the drop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_transfer_concurrent_slot_cap_and_unauthorized_chunk_dropped() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ft-cap-room";

    // Five seats connected one at a time with the seated peers kept pumped:
    // the handshake retry helper's job, and the ICE consent of the first
    // seat must survive the four connects after it.
    let mut peers = connect_storm_seats(
        &handle,
        "cap",
        ROOM,
        5,
        &[DataChannelKind::Reliable, DataChannelKind::Files],
    )
    .await;
    wait_dc_open(&mut peers, &["or-rel", "or-files"], Duration::from_secs(30));
    let b_id = sender_id_for_participant("cap1");

    let payload = ft_payload(64 * 1024, 0xcafe);
    let digest = sha256(&payload);

    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_file_offer_send(
                1,
                payload.len() as u64,
                FILE_CHUNK_SIZE,
                digest,
                "cap.bin",
                "",
            )
        ),
        "A could not write the offer"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| !offer_broadcasts(p).is_empty())
        }),
        "the offer broadcast never reached every peer"
    );
    let (file_id, _) = first_offer(&peers[0]).expect("the offer broadcast");

    // Three downloads, each with its own receiver-chosen transfer id.
    for (i, transfer_id) in [(1usize, 7u64), (2, 8), (3, 9)] {
        assert!(
            peers[i].send_dc(
                "or-rel",
                &encode_file_pull_start(file_id, transfer_id, 0, 2)
            ),
            "peer {i} could not write its pull"
        );
    }
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            file_msgs(&ps[0], "or-rel")
                .iter()
                .filter(|m| matches!(m, FileMsg::FilePullStart { .. }))
                .count()
                == 3
        }),
        "A did not receive all three pulls: {:?}",
        file_msgs(&peers[0], "or-rel")
    );

    // E's fourth pull hits the sender's 3-upload cap: refused as Busy before
    // registration, so no frame reaches A and E gets nothing back.
    assert!(
        peers[4].send_dc("or-rel", &encode_file_pull_start(file_id, 10, 0, 2)),
        "E could not write its pull"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.wb_rejected_cap >= 1
        }),
        "the Busy refusal was not counted: wb_rejected_cap={}",
        handle.stats().wb_rejected_cap
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    assert_eq!(
        file_msgs(&peers[0], "or-rel")
            .iter()
            .filter(|m| matches!(m, FileMsg::FilePullStart { .. }))
            .count(),
        3,
        "the over-cap pull was registered and forwarded"
    );
    assert!(
        file_msgs(&peers[4], "or-rel")
            .iter()
            .all(|m| !matches!(m, FileMsg::FileAbort { .. } | FileMsg::FilePullStart { .. })),
        "the refused puller received a file frame: {:?}",
        file_msgs(&peers[4], "or-rel")
    );

    // C names B's transfer (7) and B as the destination, but C is the
    // authenticated sender: the triple check refuses it, nothing is relayed
    // to B, and the drop is counted.
    let b_chunks = chunks_received(&peers[1]).len();
    assert!(
        peers[2].send_dc(
            "or-files",
            &encode_file_chunk(7, b_id, 0, false, &payload[..1024])
        ),
        "C could not write the spoofed chunk"
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ft_unauthorized_chunks_dropped >= 1
        }),
        "the unauthorized chunk was not counted: ft_unauthorized_chunks_dropped={}",
        handle.stats().ft_unauthorized_chunks_dropped
    );
    pump_dc_for(&mut peers, Instant::now() + Duration::from_millis(300));
    assert_eq!(
        chunks_received(&peers[1]).len(),
        b_chunks,
        "B received a chunk C injected into its transfer"
    );

    // Positive control: the registered sender's next chunk still relays.
    assert!(
        peers[0].send_dc(
            "or-files",
            &encode_file_chunk(7, b_id, 0, false, &payload[..FILE_CHUNK_SIZE as usize])
        ),
        "A could not write its chunk"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            chunks_received(&ps[1]).len() == b_chunks + 1
        }),
        "the legitimate chunk after the drop was not relayed; raw or-files at B: {:?}; \
         SFU ft_chunks_relayed={} ft_unauthorized_chunks_dropped={}",
        files_inventory(&peers[1]),
        handle.stats().ft_chunks_relayed,
        handle.stats().ft_unauthorized_chunks_dropped
    );
}

/// No head-of-line blocking. While A streams a 2 MiB file to B on `or-files`
/// (chunks in batches, pumped across many iterations), reaction, laser and
/// object-commit traffic on `or-rel`/`or-rt` keeps arriving at B well before
/// the file completes: the channels are separate SCTP streams, so bulk data
/// cannot stall the interactive planes. The transfer also finishes intact --
/// every chunk, the exact bytes -- with no backpressure abort and no session
/// lost.
///
/// "Time went backwards" is a server-side str0m clock property that a
/// client-side test cannot observe, and the SFU stats expose no such counter,
/// so it is not asserted here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_transfer_zero_hol_blocking_with_reactions_and_canvas() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "ft-hol-room";
    let all = [
        DataChannelKind::Realtime,
        DataChannelKind::Reliable,
        DataChannelKind::Files,
    ];

    let mut peers = vec![
        connect_dc_retrying(&handle, "ha", ROOM, &all).await,
        connect_dc_retrying(&handle, "hb", ROOM, &all).await,
    ];
    wait_dc_open(
        &mut peers,
        &["or-rt", "or-rel", "or-files"],
        Duration::from_secs(20),
    );
    let a_id = sender_id_for_participant("ha");
    let b_id = sender_id_for_participant("hb");

    // A board must exist for laser and commit ops to be accepted.
    assert!(
        peers[0].send_dc("or-rel", &encode_board_control(BoardAction::Open)),
        "A could not open the board"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            canvas_msgs(&ps[1], "or-rel")
                .iter()
                .any(|m| matches!(m, CanvasMsg::BoardStateBroadcast { open: true, .. }))
        }),
        "the board never opened"
    );

    let payload = ft_payload(2 * 1024 * 1024, 0xd00d);
    let digest = sha256(&payload);
    let chunk = FILE_CHUNK_SIZE as usize;
    let total = payload.len().div_ceil(chunk);
    assert_eq!(total, 64);

    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_file_offer_send(
                1,
                payload.len() as u64,
                FILE_CHUNK_SIZE,
                digest,
                "stream.bin",
                "application/octet-stream",
            )
        ),
        "A could not write the offer"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| !offer_broadcasts(p).is_empty())
        }),
        "the offer broadcast never reached both peers"
    );
    let (file_id, _) = first_offer(&peers[0]).expect("the offer broadcast");

    assert!(
        peers[1].send_dc("or-rel", &encode_file_pull_start(file_id, 7, 0, 8)),
        "B could not write the pull"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            file_msgs(&ps[0], "or-rel")
                .iter()
                .any(|m| matches!(m, FileMsg::FilePullStart { transfer_id: 7, .. }))
        }),
        "A never received B's pull"
    );

    // The chunk count at which each interactive message first reached B.
    // The file stream is still in flight at each of those points (a message is
    // only sent in the middle of the loop, and the checks run before the next
    // batch), so each `Some(n)` with n < total is the no-HOL-blocking proof.
    let mut first_seen: [Option<usize>; 3] = [None; 3];
    let mut next_chunk = 0usize;
    let mut commit_seq = 0u32;
    while next_chunk < total {
        for _ in 0..4 {
            if next_chunk >= total {
                break;
            }
            let start = next_chunk * chunk;
            assert!(
                peers[0].send_dc(
                    "or-files",
                    &encode_file_chunk(
                        7,
                        b_id,
                        next_chunk as u32,
                        next_chunk + 1 == total,
                        &payload[start..start + chunk]
                    )
                ),
                "A could not write chunk {next_chunk}"
            );
            for p in peers.iter_mut() {
                let _ = p.pump();
            }
            next_chunk += 1;
        }
        if next_chunk == 8 || next_chunk == 24 || next_chunk == 44 {
            assert!(
                peers[0].send_dc("or-rel", &encode_reaction_send(ReactionKind::Heart)),
                "A could not write the reaction"
            );
            assert!(
                peers[0].send_dc(
                    "or-rt",
                    &encode_laser_move(wb_scope(0), (next_chunk * 7) as u16, 5678)
                ),
                "A could not write the laser"
            );
            commit_seq += 1;
            assert!(
                peers[0].send_dc(
                    "or-rel",
                    &encode_object_commit(wb_scope(0), commit_seq, &wb_rect(10))
                ),
                "A could not write the commit"
            );
        }
        // Drain until B holds every chunk sent so far.
        let deadline = Instant::now() + Duration::from_secs(10);
        while chunks_received(&peers[1]).len() < next_chunk && Instant::now() < deadline {
            for p in peers.iter_mut() {
                let _ = p.pump();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let have = chunks_received(&peers[1]).len();
        assert!(
            have >= next_chunk,
            "B received {have} of {next_chunk} chunks sent; raw or-files at B: {:?}; \
             SFU ft_chunks_relayed={} ft_aborts_backpressure={}",
            files_inventory(&peers[1]),
            handle.stats().ft_chunks_relayed,
            handle.stats().ft_aborts_backpressure
        );

        let reactions = peers[1].dc_broadcasts();
        if first_seen[0].is_none()
            && reactions
                .iter()
                .any(|m| matches!(m, DataChannelMsg::ReactionBroadcast { sender_id, .. } if *sender_id == a_id))
        {
            first_seen[0] = Some(have);
        }
        if first_seen[1].is_none()
            && laser_broadcasts(&peers[1])
                .iter()
                .any(|(scope, sender, ..)| *scope == wb_scope(0) && *sender == a_id)
        {
            first_seen[1] = Some(have);
        }
        if first_seen[2].is_none()
            && canvas_msgs(&peers[1], "or-rel").iter().any(
                |m| matches!(m, CanvasMsg::ObjectCommitBroadcast { author, .. } if *author == a_id),
            )
        {
            first_seen[2] = Some(have);
        }
    }

    for (i, name) in ["reaction", "laser", "object commit"].iter().enumerate() {
        match first_seen[i] {
            Some(at) => assert!(
                at < total,
                "{name} arrived only after all {total} chunks ({at})"
            ),
            None => panic!("{name} never reached B during the transfer"),
        }
    }

    // Every chunk arrived and reassembles to the offered bytes.
    let mut got = chunks_received(&peers[1]);
    got.sort_by_key(|(idx, _, _)| *idx);
    assert_eq!(
        got.len(),
        total,
        "B received {} of {total} chunks",
        got.len()
    );
    let assembled: Vec<u8> = got
        .iter()
        .flat_map(|(_, _, data)| data.iter().copied())
        .collect();
    assert_eq!(
        assembled, payload,
        "the streamed file reassembled differently"
    );
    assert_eq!(sha256(&assembled), digest);

    // No backpressure abort: the receiver kept draining, so nothing was
    // dropped or aborted on the way.
    assert!(
        file_msgs(&peers[1], "or-rel")
            .iter()
            .all(|m| !matches!(m, FileMsg::FileAbort { .. })),
        "B received an abort during the stream: {:?}",
        file_msgs(&peers[1], "or-rel")
    );
    assert!(
        pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
            s.ft_chunks_relayed >= total as u64
        }),
        "the file counters missed the stream: chunks={}",
        handle.stats().ft_chunks_relayed
    );
    let stats = handle.stats();
    assert_eq!(
        stats.ft_aborts_backpressure, 0,
        "the stream was aborted for backpressure"
    );
    assert_eq!(
        stats.dc_files_dropped_backpressure, 0,
        "a file chunk was dropped for backpressure"
    );
    assert!(
        peers.iter().all(|p| p.connected),
        "the stream took a session down"
    );
}

/// DTLS receive-queue regression (commit 3aaa06c): the SFU polls the RTC every
/// 16 datagrams so dimpl's fixed 30-record queue cannot overflow inside one
/// read batch. The sender is granted 8 credits -- the transfer's maximum
/// in-flight window -- and writes eight full 32 KiB file chunks back-to-back
/// with no pump between them. SCTP starts from a small congestion window
/// (~4380 bytes, about 4 DTLS records) and doubles per RTT, so the burst is
/// delivered over several rounds of growing batch size: about 240 DTLS
/// records in total, with the later rounds alone far past the 30-record
/// queue. The fixed SFU delivers all eight chunks intact and keeps the
/// session; an overflowing queue drops records mid-batch, which shows up as
/// missing chunks (or a dead session) within the bounded poll below.
///
/// The exact batch size is the kernel's and SCTP's to decide, so this pins the
/// observable outcome of the maximal burst a client can produce, not an
/// internal count: all eight chunks arrive, in order, byte-exact, with the
/// SFU's parse-error and parse-error-disconnect counters unchanged and both
/// peers still connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dtls_receive_queue_survives_max_credit_back_to_back_burst() {
    let _serial = serial().await;
    str0m::crypto::from_feature_flags().install_process_default();
    let (handle, _port) = spawn_sfu();
    const ROOM: &str = "dtls-queue-room";
    let rel_files = [DataChannelKind::Reliable, DataChannelKind::Files];

    let mut peers = vec![
        connect_dc_retrying(&handle, "qa", ROOM, &rel_files).await,
        connect_dc_retrying(&handle, "qb", ROOM, &rel_files).await,
    ];
    wait_dc_open(&mut peers, &["or-rel", "or-files"], Duration::from_secs(20));
    let b_id = sender_id_for_participant("qb");

    let chunk = FILE_CHUNK_SIZE as usize;
    // One full-size frame per credit: the most a transfer may have in flight.
    let total = usize::from(MAX_CREDITS_PER_TRANSFER);
    let payload = ft_payload(total * chunk, 0x0715);
    let digest = sha256(&payload);

    assert!(
        peers[0].send_dc(
            "or-rel",
            &encode_file_offer_send(
                1,
                payload.len() as u64,
                FILE_CHUNK_SIZE,
                digest,
                "dtls.bin",
                "application/octet-stream",
            )
        ),
        "A could not write the offer"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            ps.iter().all(|p| !offer_broadcasts(p).is_empty())
        }),
        "the offer broadcast never reached both peers"
    );
    let (file_id, _) = first_offer(&peers[0]).expect("the offer broadcast");

    assert!(
        peers[1].send_dc(
            "or-rel",
            &encode_file_pull_start(file_id, 7, 0, MAX_CREDITS_PER_TRANSFER)
        ),
        "B could not write the pull"
    );
    assert!(
        pump_until(&mut peers, Duration::from_secs(10), |ps| {
            file_msgs(&ps[0], "or-rel")
                .iter()
                .any(|m| matches!(m, FileMsg::FilePullStart { transfer_id: 7, .. }))
        }),
        "A never received B's pull"
    );

    // The burst and the drain run on a dedicated thread with a deep stack:
    // str0m's test-peer pump path recurses through SCTP/DTLS reassembly per
    // received record, and eight in-flight 32 KiB messages overflow the
    // default 2 MiB test-thread stack (measured: 2 MiB overflows, 4 MiB
    // passes). The SFU's own media thread is not the deep one -- it already
    // runs with an explicit 8 MiB stack -- so this only widens the harness
    // side, and 16 MiB leaves headroom over the measured pass. The burst is
    // unchanged: the same eight chunks, the same back-to-back writes, the
    // same assertions (a panic inside the closure propagates through the
    // join below).
    std::thread::Builder::new()
        .name("dtls-burst".to_string())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            // Wait for a stats snapshot that already includes the pull, so the
            // baseline below is current before the burst (no fixed drain window).
            assert!(
                pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
                    s.ft_pulls >= 1
                }),
                "the SFU never counted the pull: ft_pulls={}",
                handle.stats().ft_pulls
            );
            let before = handle.stats();

            // The burst: all eight full chunks queued with no pump in between,
            // so the sender flushes them as one run of DTLS records once it is
            // pumped.
            for idx in 0..total {
                let start = idx * chunk;
                assert!(
                    peers[0].send_dc(
                        "or-files",
                        &encode_file_chunk(
                            7,
                            b_id,
                            idx as u32,
                            idx + 1 == total,
                            &payload[start..start + chunk]
                        )
                    ),
                    "A could not write chunk {idx}"
                );
            }

            assert!(
                pump_until(&mut peers, Duration::from_secs(10), |ps| {
                    chunks_received(&ps[1]).len() == total
                }),
                "B received {} of {total} chunks; raw or-files at B: {:?}; \
                 SFU ft_chunks_relayed={} ft_unauthorized_chunks_dropped={}",
                chunks_received(&peers[1]).len(),
                files_inventory(&peers[1]),
                handle.stats().ft_chunks_relayed,
                handle.stats().ft_unauthorized_chunks_dropped
            );

            // All eight chunks arrived in order and byte-exact.
            let got = chunks_received(&peers[1]);
            assert_eq!(got.len(), total, "B received {} chunks", got.len());
            for (i, (idx, is_final, data)) in got.iter().enumerate() {
                assert_eq!(*idx, i as u32, "chunk {i} arrived out of order");
                assert_eq!(*is_final, i + 1 == total, "wrong final flag on chunk {i}");
                assert_eq!(
                    data.as_slice(),
                    &payload[i * chunk..(i + 1) * chunk],
                    "chunk {i} data differs"
                );
            }

            // The server survived the burst: wait past a stats refresh, then
            // compare the counters against the pre-burst snapshot.
            assert!(
                pump_until_stats(&mut peers, &handle, Duration::from_secs(5), |s| {
                    s.ft_chunks_relayed >= total as u64
                }),
                "the SFU never counted every relayed chunk: ft_chunks_relayed={}",
                handle.stats().ft_chunks_relayed
            );
            let after = handle.stats();
            assert_eq!(
                after.parse_errors, before.parse_errors,
                "the back-to-back burst produced parse errors ({} -> {})",
                before.parse_errors, after.parse_errors
            );
            assert_eq!(
                after.parse_error_disconnects, before.parse_error_disconnects,
                "the back-to-back burst disconnected a session ({} -> {})",
                before.parse_error_disconnects, after.parse_error_disconnects
            );
            assert!(
                peers.iter().all(|p| p.connected),
                "the burst took a session down"
            );
        })
        .expect("spawn the deep-stack burst thread")
        .join()
        .expect("the burst thread panicked");
}
