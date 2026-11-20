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

/// Free loopback port for the SFU socket. Probe-bind, then hand the port on.
fn free_port() -> u16 {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap().port()
}

fn spawn_sfu_with(cfg: Config) -> (MediaHandle, u16) {
    let port = free_port();
    let advertise: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let handle = zoom_media::spawn(advertise, port, cfg).expect("spawn sfu");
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
fn offer_with(video: usize, audio: usize) -> zoom_media::sfu::SdpOffer {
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
/// to the wrong slots. `zoom-http` checks the count first; this proves the check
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
