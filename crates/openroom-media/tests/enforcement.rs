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
use str0m::format::Codec;
use str0m::media::{
    Direction, KeyframeRequestKind, MediaKind, Mid, Rid, Simulcast, SimulcastLayer,
};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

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
    /// Every video and audio mid this peer offered. The SFU binds a subscriber's
    /// wanted list to these m-lines, but the order the browser-shaped offer
    /// serialises them in is not the order `add_media` was called, so receive
    /// accounting classifies by membership rather than by "the first slot".
    video_mids: Vec<Mid>,
    audio_mids: Vec<Mid>,
}

impl Peer {
    /// Offer [Video, Audio] (the shape every participant offers) and complete
    /// signalling directly against the media thread — no HTTP in these tests.
    async fn connect(handle: &MediaHandle, label: &str, role: Role, wanted: Vec<String>) -> Peer {
        Peer::connect_with(handle, label, role, wanted, false, 1).await
    }

    /// The same offer, optionally with two simulcast video rids (`q`, `h` — the
    /// names `openroom-media`'s policy selects by) and `slots` video/audio m-lines.
    /// A simulcast publisher is what a subscriber's video route forwards, so a
    /// test that needs video to move at all needs that shape; a subscriber that
    /// wants N publishers must offer N video and N audio m-lines, because the
    /// SFU binds the wanted list to the offer positionally.
    async fn connect_with(
        handle: &MediaHandle,
        label: &str,
        role: Role,
        wanted: Vec<String>,
        simulcast: bool,
        slots: usize,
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
        let (offer, pending) = change.apply().expect("offer changes");

        let answer = handle
            .accept(offer, role, label.to_string(), wanted)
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
            video_mids,
            audio_mids,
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

fn wait_connected(peers: &mut [Peer], timeout: Duration) {
    let until = Instant::now() + timeout;
    while Instant::now() < until && peers.iter().any(|p| !p.connected) {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for p in peers.iter() {
        assert!(p.connected, "peer {} never connected", p.label);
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

#[tokio::test(flavor = "multi_thread")]
async fn a_host_muted_publisher_audio_is_dropped_at_the_sfu() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![]).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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

#[tokio::test(flavor = "multi_thread")]
async fn releasing_the_gate_after_a_self_unmute_forwards_audio_again() {
    // ADR-0018 allow mode, media half: the room accepts the guest's own
    // unmute and the WS layer clears the gate with it. This pins the SFU side
    // — the gate was the only thing stopping the audio, so releasing it
    // resumes forwarding with no renegotiation and no new subscription.
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![]).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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

#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_video_payload_costs_one_frame_not_the_session() {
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
        Peer::connect(&handle, "p1", Role::Pub, vec![]).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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

    let stats = handle.stats();
    assert_eq!(
        stats.parse_errors, 1,
        "the malformed access unit was not counted"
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

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_publisher_session_is_torn_down_and_forwarding_stops() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![]).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_keeps_sending_malformed_frames_is_disconnected() {
    // S6's follow-up: one bad frame must cost one frame, but a client that
    // never stops sending them must not be able to spend the room's CPU
    // forever. The budget is per session, and three bad access units inside
    // the window are tolerated; the fourth ends the session.
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu_with(Config {
        rank_period: Duration::from_secs(3600),
        parse_error_limit: 3,
        ..Config::default()
    });

    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![]).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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
    // rejects. Three are inside the budget.
    for n in 0..3 {
        let mut bad = vec![0x00, 0x00, 0x00, 0x01, 0x1b];
        bad.resize(300, 0x5a + n as u8);
        assert!(peers[0].write_video_raw(bad, started));
        pump_for(
            &mut peers,
            Instant::now() + Duration::from_millis(150),
            true,
            started,
        );
    }
    // The stats snapshot is refreshed every 500 ms; wait past one refresh so
    // the last write is definitely in the count.
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(700),
        false,
        started,
    );
    let within = handle.stats();
    assert_eq!(within.parse_errors, 3, "the three frames were not counted");
    assert_eq!(
        within.parse_error_disconnects, 0,
        "a session inside its budget was disconnected"
    );
    assert_eq!(within.publishers, 1, "the publisher was reaped too early");

    // The fourth crosses the limit.
    let mut bad = vec![0x00, 0x00, 0x00, 0x01, 0x1b];
    bad.resize(300, 0x7f);
    assert!(peers[0].write_video_raw(bad, started));
    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(800),
        true,
        started,
    );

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

#[tokio::test(flavor = "multi_thread")]
async fn malformed_payloads_and_packets_cost_at_most_the_frame() {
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
        Peer::connect(&handle, "p1", Role::Pub, vec![]).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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
#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_offer_that_does_not_match_its_wanted_list_is_refused() {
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
    change.apply().expect("offer changes").0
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
#[tokio::test(flavor = "multi_thread")]
async fn a_fifty_seat_subscriber_offer_fits_the_media_section_cap() {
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
        .accept_kinds(offer, Role::Sub, "s50".into(), wanted.clone(), video_kinds)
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
#[tokio::test(flavor = "multi_thread")]
async fn an_audio_flood_does_not_starve_another_publishers_video() {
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
        Peer::connect_with(&handle, "vid", Role::Pub, vec![], true, 1).await,
        Peer::connect(&handle, "flood", Role::Pub, vec![]).await,
        Peer::connect_with(
            &handle,
            "s1",
            Role::Sub,
            vec!["vid".into(), "flood".into()],
            false,
            2,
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
#[tokio::test(flavor = "multi_thread")]
async fn a_video_disabled_publisher_is_never_asked_for_a_camera_keyframe() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    // The room reports the camera off before the subscriber exists, as the WS
    // join sync does.
    handle.set_video_disabled("p1", true);

    let mut peers = vec![
        Peer::connect_with(&handle, "p1", Role::Pub, vec![], true, 1).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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
#[tokio::test(flavor = "multi_thread")]
async fn releasing_the_video_gate_lets_a_camera_keyframe_request_through() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();
    handle.set_video_disabled("p1", true);

    let mut peers = vec![
        Peer::connect_with(&handle, "p1", Role::Pub, vec![], true, 1).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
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
#[tokio::test(flavor = "multi_thread")]
async fn a_camera_pli_is_gated_while_the_room_reports_the_camera_off() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        Peer::connect_with(&handle, "p1", Role::Pub, vec![], true, 1).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    // Warm up until a keyframe reaches the subscriber, so the route leaves
    // `waiting_kf` and the 300 ms retry arm goes quiet. From here on a relayed
    // camera PLI can only be the subscriber's own request.
    let until = Instant::now() + Duration::from_millis(900);
    let mut seq = 0u64;
    while Instant::now() < until {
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
    let until = Instant::now() + Duration::from_millis(700);
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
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
