//! Media-plane enforcement, driven by real str0m endpoints over real loopback
//! UDP — the same synthetic-peer harness the S1/S5 spikes used, pointed at the
//! product SFU (`zoom_media::spawn`) instead of the spike's.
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

use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use zoom_media::{Config, MediaHandle, Role};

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
    audio_frames_in: u64,
    video_frames_in: u64,
    written: u64,
    connected: bool,
}

impl Peer {
    /// Offer [Video, Audio] (the shape every participant offers) and complete
    /// signalling directly against the media thread — no HTTP in these tests.
    async fn connect(handle: &MediaHandle, label: &str, role: Role, wanted: Vec<String>) -> Peer {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind loopback");
        let local = sock.local_addr().unwrap();

        let mut rtc = Rtc::builder().build();
        let cand = Candidate::host(local, "udp").expect("host candidate");
        rtc.add_local_candidate(cand);

        let mut change = rtc.sdp_api();
        let mut own_audio = None;
        let mut own_video = None;
        for kind in [MediaKind::Video, MediaKind::Audio] {
            let mid = change.add_media(kind, Direction::SendRecv, None, None, None);
            if kind.is_audio() {
                own_audio = Some(mid);
            } else {
                own_video = Some(mid);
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
            audio_frames_in: 0,
            video_frames_in: 0,
            written: 0,
            connected: false,
        }
    }

    /// One pump: socket -> rtc, clock forward, drain output (relaying
    /// transmits over UDP). Returns whether the session is still alive.
    fn pump(&mut self) -> bool {
        let mut buf = vec![0u8; 2048];
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(1)));
        if let Ok((n, source)) = self.sock.recv_from(&mut buf)
            && let Ok(contents) = buf[..n].try_into()
        {
            let input = Input::Receive(
                Instant::now(),
                Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: self.sock.local_addr().unwrap(),
                    contents,
                },
            );
            if self.rtc.handle_input(input).is_err() {
                return false;
            }
        }
        if self
            .rtc
            .handle_input(Input::Timeout(Instant::now()))
            .is_err()
        {
            return false;
        }
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(_)) => break,
                Ok(Output::Transmit(t)) => {
                    let _ = self.sock.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(e)) => match e {
                    Event::MediaData(d) => {
                        if Some(d.mid) == self.own_audio {
                            self.audio_frames_in += 1;
                        } else if Some(d.mid) == self.own_video {
                            self.video_frames_in += 1;
                        }
                    }
                    Event::Connected => self.connected = true,
                    _ => {}
                },
                Err(_) => return false,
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

/// Free loopback port for the SFU socket. Probe-bind, then hand the port on.
fn free_port() -> u16 {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap().port()
}

fn spawn_sfu() -> (MediaHandle, u16) {
    let port = free_port();
    let advertise: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let cfg = Config {
        // Long rank period: the layer policy is not what these tests are
        // about, and a mid-test re-rank would only add noise to the counts.
        rank_period: Duration::from_secs(3600),
        ..Config::default()
    };
    let handle = zoom_media::spawn(advertise, port, cfg).expect("spawn sfu");
    (handle, port)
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

#[tokio::test(flavor = "multi_thread")]
async fn a_host_muted_publisher_audio_is_dropped_at_the_sfu() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![]).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into(), "p1".into()]).await,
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
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into(), "p1".into()]).await,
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
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into(), "p1".into()]).await,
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
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into(), "p1".into()]).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    pump_for(
        &mut peers,
        Instant::now() + Duration::from_millis(1200),
        true,
        started,
    );
    assert!(peers[1].audio_frames_in > 20, "audio never flowed");

    // The removal path (zoom-http) drops the removed member's label first.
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
