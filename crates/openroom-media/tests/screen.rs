//! Media-plane screen share, driven by real str0m endpoints over real loopback
//! UDP — the synthetic-peer harness `enforcement.rs` uses, extended with a
//! second, independent video m-line for the screen stream.
//!
//! The properties proved here are about the SFU's media plane, not the roster:
//!
//! * a publisher's camera and screen coexist and reach a subscriber on two
//!   different mids;
//! * screen RTP never leaves the SFU unless the publisher is the room's
//!   authorized presenter (the default is nobody);
//! * the camera layer policy does not touch the screen stream;
//! * audio is still forwarded under a screen burst;
//! * a subscriber's keyframe request on the screen mid is relayed upstream;
//! * revoking the screen authorization stops further screen forwarding.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use openroom_media::{Config, Layer, MediaHandle, Role, VideoKind};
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
    /// Sending side (a publisher): the mid it writes the camera on, the mid it
    /// writes the screen on, and the camera's simulcast rids.
    own_camera: Option<Mid>,
    own_screen: Option<Mid>,
    own_audio: Option<Mid>,
    own_rids: Vec<Rid>,
    /// Receiving side (a subscriber): the video mids it offered, in offer
    /// order. `camera_mids[k]` and `screen_mids[k]` are the two m-lines of the
    /// k-th wanted participant. The SFU binds its routes to these positionally,
    /// so counting per mid here is counting per stream.
    camera_mids: Vec<Mid>,
    screen_mids: Vec<Mid>,
    audio_mids: Vec<Mid>,
    camera_frames_in: u64,
    screen_frames_in: u64,
    audio_frames_in: u64,
    /// Keyframe requests the SFU sent on our own camera / screen m-line — the
    /// publisher's view of the PLIs a subscriber (or a retry) provoked.
    camera_kf_requests_in: u64,
    screen_kf_requests_in: u64,
    connected: bool,
    written: u64,
}

impl Peer {
    /// One sliding camera m-line (simulcast `q`/`h`) and one plain screen
    /// m-line per `slots` participant, then one audio m-line per participant.
    /// A publisher (`slots` = 1) offers [camera, screen, audio]; a subscriber
    /// (`slots` = wanted.len()) offers the same two video m-lines per wanted
    /// participant. `video_kinds` is built to match the offer's own order.
    async fn connect(
        handle: &MediaHandle,
        label: &str,
        role: Role,
        wanted: Vec<String>,
        two_video: bool,
    ) -> Peer {
        let slots = if role == Role::Sub { wanted.len() } else { 1 };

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

        let dir = if role == Role::Sub {
            Direction::RecvOnly
        } else {
            Direction::SendRecv
        };
        let mut change = rtc.sdp_api();
        let mut video_kinds: Vec<VideoKind> = Vec::new();
        let mut own_camera = None;
        let mut own_screen = None;
        let mut own_audio = None;
        let mut own_rids: Vec<Rid> = Vec::new();
        let mut camera_mids: Vec<Mid> = Vec::new();
        let mut screen_mids: Vec<Mid> = Vec::new();
        let mut audio_mids: Vec<Mid> = Vec::new();

        for _ in 0..slots {
            let sim = if role == Role::Pub {
                let mut s = Simulcast::new();
                s.add_send_layer(SimulcastLayer::new("q"));
                s.add_send_layer(SimulcastLayer::new("h"));
                Some(s)
            } else {
                None
            };
            let cam = change.add_media(MediaKind::Video, dir, None, None, sim);
            if role == Role::Pub {
                own_camera.get_or_insert(cam);
            }
            camera_mids.push(cam);
            video_kinds.push(VideoKind::Camera);
            if role == Role::Pub && own_rids.is_empty() {
                own_rids.push(Rid::from("q"));
                own_rids.push(Rid::from("h"));
            }
            if two_video {
                let scr = change.add_media(MediaKind::Video, dir, None, None, None);
                if role == Role::Pub {
                    own_screen.get_or_insert(scr);
                }
                screen_mids.push(scr);
                video_kinds.push(VideoKind::Screen);
            }
        }
        for _ in 0..slots {
            let a = change.add_media(MediaKind::Audio, dir, None, None, None);
            if role == Role::Pub {
                own_audio.get_or_insert(a);
            }
            audio_mids.push(a);
        }
        let (offer, pending) = change.apply().expect("offer changes");

        let answer = handle
            .accept_kinds(
                offer,
                role,
                label.to_string(),
                wanted,
                video_kinds,
                "testroom",
            )
            .await
            .expect("sfu accepted the offer");
        rtc.sdp_api()
            .accept_answer(pending, answer)
            .expect("accept answer");

        Peer {
            rtc,
            sock,
            label: label.to_string(),
            own_camera,
            own_screen,
            own_audio,
            own_rids,
            camera_mids,
            screen_mids,
            audio_mids,
            camera_frames_in: 0,
            screen_frames_in: 0,
            audio_frames_in: 0,
            camera_kf_requests_in: 0,
            screen_kf_requests_in: 0,
            connected: false,
            written: 0,
        }
    }

    /// One pump: socket -> rtc, clock forward, drain output (relaying transmits
    /// over UDP) and count forwarded frames per mid. Returns whether the
    /// session is still alive.
    fn pump(&mut self) -> bool {
        let mut buf = vec![0u8; 2048];
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(1)));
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
        // ticks, not one — `spikes/s6-load`'s Leg::pump does the same.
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
                            } else if self.camera_mids.contains(&d.mid) {
                                self.camera_frames_in += 1;
                            } else if self.screen_mids.contains(&d.mid) {
                                self.screen_frames_in += 1;
                            }
                        }
                        Event::Connected => self.connected = true,
                        Event::KeyframeRequest(req) => {
                            if self.own_camera == Some(req.mid) {
                                self.camera_kf_requests_in += 1;
                            } else if self.own_screen == Some(req.mid) {
                                self.screen_kf_requests_in += 1;
                            }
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
        let mut data = vec![0x48u8];
        data.resize(64, (seq * 31 % 251) as u8);
        if w.write(pt, Instant::now(), started.elapsed().into(), data)
            .is_ok()
        {
            self.written += 1;
        }
    }

    /// Write one Annex-B H.264 access unit into our sending camera mid, on every
    /// advertised simulcast rid. `keyframe` writes NAL type 5 (IDR), which is
    /// what clears a subscriber route's keyframe gate. Returns whether at least
    /// one rid accepted the write.
    fn write_camera(&mut self, seq: u64, keyframe: bool, started: Instant) -> bool {
        let Some(mid) = self.own_camera else {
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
        if wrote {
            self.written += 1;
        }
        wrote
    }

    /// Write one Annex-B H.264 access unit into our sending camera mid on a
    /// single rid, so a test can keep one simulcast layer silent while the other
    /// keeps producing. Returns whether the write was accepted.
    fn write_camera_rid(&mut self, rid: &str, seq: u64, keyframe: bool, started: Instant) -> bool {
        let Some(mid) = self.own_camera else {
            return false;
        };
        let Some(w) = self.rtc.writer(mid) else {
            return false;
        };
        let Some(pt) = w
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
        else {
            return false;
        };
        let data = h264_frame(seq, 1200, keyframe);
        let ok = w
            .rid(Rid::from(rid))
            .write(pt, Instant::now(), started.elapsed().into(), data)
            .is_ok();
        if ok {
            self.written += 1;
        }
        ok
    }

    /// Write one Annex-B H.264 access unit into our sending screen mid. A screen
    /// share is a single stream, so there is no rid to select.
    fn write_screen(&mut self, seq: u64, keyframe: bool, started: Instant) -> bool {
        let Some(mid) = self.own_screen else {
            return false;
        };
        let Some(w) = self.rtc.writer(mid) else {
            return false;
        };
        let Some(pt) = w
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
        else {
            return false;
        };
        let data = h264_frame(seq, 1400, keyframe);
        if w.write(pt, Instant::now(), started.elapsed().into(), data)
            .is_ok()
        {
            self.written += 1;
            true
        } else {
            false
        }
    }
}

/// One Annex-B H.264 access unit of roughly `target_bytes`, mirroring
/// `spikes/s6-load`'s `h264_frame` (the shape the SFU's own load test proves is
/// forwardable). A keyframe carries SPS and PPS before the IDR; filler never
/// emits a zero byte, so it cannot split on a bogus start code.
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

fn spawn_sfu() -> (MediaHandle, u16) {
    // Long rank period: the layer policy is not what most tests are about.
    spawn_sfu_with(Duration::from_secs(3600))
}

fn spawn_sfu_with(rank_period: Duration) -> (MediaHandle, u16) {
    let port = free_port();
    let advertise: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let cfg = Config {
        rank_period,
        ..Config::default()
    };
    let handle = openroom_media::spawn(advertise, port, cfg).expect("spawn sfu");
    (handle, port)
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

/// Pump every peer while `sender` writes a camera and a screen keyframe and an
/// audio unit every pass, for `dur`.
fn pump_sending(peers: &mut [Peer], sender: usize, dur: Duration, started: Instant) {
    let until = Instant::now() + dur;
    let mut seq = 0u64;
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        peers[sender].write_camera(seq, true, started);
        peers[sender].write_screen(seq, true, started);
        peers[sender].write_audio(seq, started);
        seq += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Pump every peer while `sender` writes the camera on one rid only - the other
/// simulcast encoding is deliberately kept silent, as a publisher that has
/// stopped producing it would - plus one audio unit per pass, for `dur`.
fn pump_one_rid(
    peers: &mut [Peer],
    sender: usize,
    rid: &str,
    seq: &mut u64,
    dur: Duration,
    started: Instant,
) {
    let until = Instant::now() + dur;
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        peers[sender].write_camera_rid(rid, *seq, true, started);
        peers[sender].write_audio(*seq, started);
        *seq += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A publisher with a camera and a screen and a subscriber that wants it. The
/// publisher's screen is authorized so the tests that are not about the gate
/// can focus on forwarding. Returns the peers and the handle.
async fn setup_authorized() -> (MediaHandle, Vec<Peer>) {
    setup_authorized_with(Duration::from_secs(3600)).await
}

/// As `setup_authorized`, but with an explicit rank period so a test can let the
/// layer policy tick inside its window.
async fn setup_authorized_with(rank_period: Duration) -> (MediaHandle, Vec<Peer>) {
    let (handle, _port) = spawn_sfu_with(rank_period);
    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![], true).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()], true).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));
    handle.set_screen_sharing("p1", true);
    // Let the gate job land before any measurement window opens.
    pump_sending(&mut peers, 0, Duration::from_millis(200), Instant::now());
    (handle, peers)
}

#[tokio::test(flavor = "multi_thread")]
async fn camera_and_screen_coexist_on_different_mids() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    pump_sending(&mut peers, 0, Duration::from_millis(1500), started);

    assert!(
        peers[1].camera_frames_in > 5,
        "the camera never flowed ({} frames)",
        peers[1].camera_frames_in
    );
    assert!(
        peers[1].screen_frames_in > 5,
        "the screen never flowed ({} frames)",
        peers[1].screen_frames_in
    );
    assert_ne!(
        peers[1].camera_mids[0], peers[1].screen_mids[0],
        "the camera and the screen were bound to the same mid"
    );
    let stats = handle.stats();
    assert_eq!(stats.publishers, 1);
    assert!(
        stats.per_pub.iter().any(|p| p.screen_frames > 0),
        "the SFU did not count the screen frames it received"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unauthorized_screen_rtp_never_leaves_the_sfu() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    // No `set_screen_sharing`: the default is that nobody may forward screen.
    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![], true).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()], true).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    pump_sending(&mut peers, 0, Duration::from_millis(1500), started);

    assert!(
        peers[1].camera_frames_in > 5,
        "the camera did not flow, so the test exercised nothing"
    );
    assert_eq!(
        peers[1].screen_frames_in, 0,
        "unauthorized screen frames reached a subscriber"
    );
    assert!(
        peers[0].written > 0,
        "the publisher never sent, so nothing was actually gated"
    );
    assert!(
        handle.stats().screen_gated_drops > 0,
        "the SFU forwarded or silently lost the unauthorized screen without counting it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gated_screen_is_never_asked_for_a_keyframe() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    // The default gate: nobody may forward screen, so no screen frame is ever
    // forwarded and the subscriber's screen route stays "waiting for its first
    // keyframe" for as long as the call lasts. The retry must not fire in that
    // state - an ungated retry would PLI the publisher every 1.2 s forever.
    let mut peers = vec![
        Peer::connect(&handle, "p1", Role::Pub, vec![], true).await,
        Peer::connect(&handle, "s1", Role::Sub, vec!["p1".into()], true).await,
    ];
    wait_connected(&mut peers, Duration::from_secs(10));

    // Warm up so the camera settles (its own retry stops once its first
    // forwarded keyframe clears `waiting_kf`).
    pump_sending(&mut peers, 0, Duration::from_millis(1200), started);
    assert_eq!(
        peers[1].screen_frames_in, 0,
        "the unauthorized screen reached a subscriber, so the gate was open"
    );
    let after_warmup = peers[0].screen_kf_requests_in;

    // A second window longer than the SCREEN_KF_HOLD (1.2 s) retry cadence: a
    // retry that never checks the gate fires here.
    pump_sending(&mut peers, 0, Duration::from_millis(1500), started);

    assert_eq!(
        peers[0].screen_kf_requests_in, after_warmup,
        "the SFU kept asking a gated publisher for screen keyframes \
         ({after_warmup} -> {})",
        peers[0].screen_kf_requests_in
    );
    assert!(
        handle.stats().screen_gated_drops > 0,
        "nothing was actually gated, so the test proved nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_screen_is_not_clamped_to_the_camera_layer() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Pin the camera to the low layer. The screen has no layer at all, so this
    // must not touch it: it keeps forwarding whole.
    let changed = handle
        .force_layer("s1", Layer::Low)
        .await
        .expect("the camera route was pinned");
    assert!(changed >= 1, "no route changed, so nothing was pinned");

    pump_sending(&mut peers, 0, Duration::from_millis(1500), started);

    assert!(
        peers[1].screen_frames_in > 5,
        "the screen stopped when the camera layer was pinned ({})",
        peers[1].screen_frames_in
    );
    assert!(
        peers[1].camera_frames_in > 5,
        "the camera never flowed under the pin"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_route_stuck_on_an_inactive_high_rid_stops_pliing() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Warm up on both rids so the camera route clears its first-keyframe gate
    // and the publisher has a real two-encoding simulcast history.
    pump_sending(&mut peers, 0, Duration::from_millis(1200), started);
    assert!(
        peers[1].camera_frames_in > 5,
        "the camera never flowed during warm-up"
    );

    // Pin low and settle, so both rids have just been produced and the layer the
    // next pin moves away from is unambiguous.
    handle
        .force_layer("s1", Layer::Low)
        .await
        .expect("the camera route was pinned to the low layer");
    pump_sending(&mut peers, 0, Duration::from_millis(400), started);

    // Stop the high rid: from here the publisher writes the low rid only, so `h`
    // goes quiet. Hold it long enough that the last high frame is older than the
    // retry's liveness window.
    let mut seq = 0u64;
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(1400),
        started,
    );

    // Promote to high now. `waiting_kf` is armed, but the publisher is no longer
    // producing `h`, so no high keyframe will ever arrive to clear it. Without a
    // liveness gate the retry re-arms a PLI every 300 ms forever.
    let changed = handle
        .force_layer("s1", Layer::High)
        .await
        .expect("the camera route was pinned to the high layer");
    assert!(changed >= 1, "no route was pinned to the high layer");

    // First window: the retry notices `h` has gone quiet and falls back to the
    // low rid that is still producing, so forwarding resumes.
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(900),
        started,
    );
    let plis_after_fallback = peers[0].camera_kf_requests_in;
    let frames_after_fallback = peers[1].camera_frames_in;

    // Second window, longer than the 300 ms retry cadence: a retry that never
    // checks the rid re-fires several times here.
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(1500),
        started,
    );

    assert_eq!(
        peers[0].camera_kf_requests_in, plis_after_fallback,
        "the SFU kept re-arming a PLI for an inactive high rid \
         ({plis_after_fallback} -> {})",
        peers[0].camera_kf_requests_in
    );
    assert!(
        peers[1]
            .camera_frames_in
            .saturating_sub(frames_after_fallback)
            > 5,
        "the route was silenced instead of falling back ({} -> {})",
        frames_after_fallback,
        peers[1].camera_frames_in
    );
}

/// The mirror of the test above: a route whose selected rid is `q` goes quiet
/// while `h` keeps producing, and must fall forward to `h` instead of re-firing
/// a PLI at the dead low rid every 300 ms.
#[tokio::test(flavor = "multi_thread")]
async fn a_route_stuck_on_an_inactive_low_rid_stops_pliing() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Warm up on both rids and pin high, so the layer the next pin moves away
    // from is unambiguous and both rids have been produced.
    pump_sending(&mut peers, 0, Duration::from_millis(1200), started);
    assert!(
        peers[1].camera_frames_in > 5,
        "the camera never flowed during warm-up"
    );
    handle
        .force_layer("s1", Layer::High)
        .await
        .expect("the camera route was pinned to the high layer");
    pump_sending(&mut peers, 0, Duration::from_millis(400), started);

    // Stop the low rid: the publisher writes `h` only, so `q` goes quiet past
    // the retry's liveness window.
    let mut seq = 0u64;
    pump_one_rid(
        &mut peers,
        0,
        "h",
        &mut seq,
        Duration::from_millis(1400),
        started,
    );

    // Move down to the low rid now that `q` is dead. `waiting_kf` is armed, and
    // no low keyframe will ever arrive to clear it, so without a liveness gate
    // the retry re-arms a PLI for `q` every 300 ms forever.
    let changed = handle
        .force_layer("s1", Layer::Low)
        .await
        .expect("the camera route was pinned to the low layer");
    assert!(changed >= 1, "no route was pinned to the low layer");

    // First window: the retry notices `q` is quiet and falls forward to the live
    // `h` rid, so forwarding resumes.
    pump_one_rid(
        &mut peers,
        0,
        "h",
        &mut seq,
        Duration::from_millis(900),
        started,
    );
    let plis_after_fallback = peers[0].camera_kf_requests_in;
    let frames_after_fallback = peers[1].camera_frames_in;

    // Second window, longer than the 300 ms retry cadence: a retry that never
    // checks the rid re-fires several times here.
    pump_one_rid(
        &mut peers,
        0,
        "h",
        &mut seq,
        Duration::from_millis(1500),
        started,
    );

    assert_eq!(
        peers[0].camera_kf_requests_in, plis_after_fallback,
        "the SFU kept re-arming a PLI for an inactive low rid \
         ({plis_after_fallback} -> {})",
        peers[0].camera_kf_requests_in
    );
    assert!(
        peers[1]
            .camera_frames_in
            .saturating_sub(frames_after_fallback)
            > 5,
        "the route was silenced instead of falling forward to `h` ({} -> {})",
        frames_after_fallback,
        peers[1].camera_frames_in
    );
}

/// A host pin is deferred, not discarded: a route pinned high that falls back
/// to the low rid while `h` is dead returns to high on its own once `h` is
/// producing again, even though the fallback cleared the first-keyframe gate.
#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_high_route_returns_to_high_when_the_rid_revives() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Warm up on both rids, then pin low so the route is deterministically on
    // `q` with a clean gate before `h` is taken away.
    pump_sending(&mut peers, 0, Duration::from_millis(1200), started);
    handle
        .force_layer("s1", Layer::Low)
        .await
        .expect("the camera route was pinned to the low layer");
    pump_sending(&mut peers, 0, Duration::from_millis(400), started);

    // `h` goes quiet, then pin high: the gate is armed but no high keyframe can
    // arrive, so the route falls back to `q` and keeps the receiver fed. Frames
    // during this `q`-only window prove the fallback happened - a route still on
    // the dead `h` would forward nothing.
    let mut seq = 0u64;
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(1400),
        started,
    );
    handle
        .force_layer("s1", Layer::High)
        .await
        .expect("the camera route was pinned to the high layer");
    // Let the pin reach the media thread. With the liveness gate the route falls
    // back to `q` here and keeps forwarding; without it the route sits on the
    // dead `h` and forwards nothing.
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(400),
        started,
    );
    let frames_before_fallback = peers[1].camera_frames_in;
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(1200),
        started,
    );
    let frames_on_low = peers[1].camera_frames_in;
    assert!(
        frames_on_low.saturating_sub(frames_before_fallback) > 5,
        "the route did not fall back to the live low rid \
         ({frames_before_fallback} -> {frames_on_low})"
    );

    // `h` comes back and `q` goes quiet. Video can keep arriving only if the
    // route returned to the high layer - one still on the now-dead `q` drops
    // everything.
    pump_one_rid(
        &mut peers,
        0,
        "h",
        &mut seq,
        Duration::from_millis(1600),
        started,
    );
    assert!(
        peers[1].camera_frames_in.saturating_sub(frames_on_low) > 5,
        "the pinned route did not return to high when `h` revived \
         ({frames_on_low} -> {})",
        peers[1].camera_frames_in
    );
}

/// Re-pinning a route while it is forwarding the fallback rid must follow the
/// host, not be mistaken for "already on that layer". Otherwise the superseded
/// pin survives and pulls the route back when the dead rid revives.
#[tokio::test(flavor = "multi_thread")]
async fn re_pinning_a_fallen_back_route_follows_the_host() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Deterministically on `q` with a clean gate.
    pump_sending(&mut peers, 0, Duration::from_millis(1200), started);
    handle
        .force_layer("s1", Layer::Low)
        .await
        .expect("the camera route was pinned to the low layer");
    pump_sending(&mut peers, 0, Duration::from_millis(400), started);

    // `h` goes quiet, then pin high: the route falls back to `q` and keeps
    // forwarding while the stored intent stays high.
    let mut seq = 0u64;
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(1400),
        started,
    );
    handle
        .force_layer("s1", Layer::High)
        .await
        .expect("the camera route was pinned to the high layer");
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(1200),
        started,
    );

    // The host now chooses the layer the route is already forwarding. That must
    // be accepted and must replace the high intent.
    let changed = handle
        .force_layer("s1", Layer::Low)
        .await
        .expect("re-pinning to the fallback layer must be accepted");
    assert!(changed >= 1, "the re-pin was silently ignored");

    // Both rids produce again. A route whose intent is still high would snap
    // back to `h`; the host's new low pin must hold.
    pump_sending(&mut peers, 0, Duration::from_millis(1200), started);
    let high_streams: usize = handle.stats().per_sub.iter().map(|s| s.high_streams).sum();
    assert_eq!(
        high_streams, 0,
        "the route returned to the superseded high pin"
    );
}

/// An unpinned route must not flap against the ranker. When the publisher emits
/// only the low rid, a policy tick that promoted the route onto the dead high rid
/// would be undone by the retry's liveness fallback on the next poll, and the
/// tick after that would promote it again - churning switches and PLIs forever.
/// The tick must not choose a rid the publisher is not producing.
#[tokio::test(flavor = "multi_thread")]
async fn an_unpinned_route_does_not_flap_on_a_dead_high_rid() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    // A short rank period so several policy ticks land inside the window.
    let (handle, mut peers) = setup_authorized_with(Duration::from_millis(300)).await;

    // The publisher emits only the low rid, so `h` goes quiet and no keyframe can
    // ever clear a route promoted onto it. The settle window is longer than the
    // retry's liveness window plus a few rank ticks, so the one-time fall back to
    // `q` is already done before the baseline and only churn would move it after.
    let mut seq = 0u64;
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(2200),
        started,
    );

    let switches_before = handle.stats().switches_total;
    let plis_before = peers[0].camera_kf_requests_in;
    let frames_before = peers[1].camera_frames_in;

    // Several rank ticks pass here.
    pump_one_rid(
        &mut peers,
        0,
        "q",
        &mut seq,
        Duration::from_millis(1800),
        started,
    );

    let stats = handle.stats();
    assert_eq!(
        stats.switches_total, switches_before,
        "the route flapped between the ranker and the retry ({} -> {})",
        switches_before, stats.switches_total
    );
    assert_eq!(
        peers[0].camera_kf_requests_in, plis_before,
        "the SFU re-armed a PLI for the dead high rid ({} -> {})",
        plis_before, peers[0].camera_kf_requests_in
    );
    assert!(
        peers[1].camera_frames_in.saturating_sub(frames_before) > 20,
        "the low rid stopped flowing ({} -> {})",
        frames_before,
        peers[1].camera_frames_in
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn audio_is_forwarded_under_a_heavy_screen_burst() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // A screen burst: several screen AUs plus one audio unit per pass, for the
    // whole window. The exact intra-pass order is not observable over UDP; what
    // is proved is that the screen burst does not starve the audio.
    let until = Instant::now() + Duration::from_millis(1500);
    let mut seq = 0u64;
    while Instant::now() < until {
        for p in peers.iter_mut() {
            let _ = p.pump();
        }
        for _ in 0..8 {
            peers[0].write_screen(seq, true, started);
            seq += 1;
        }
        peers[0].write_camera(seq, true, started);
        peers[0].write_audio(seq, started);
        seq += 1;
        std::thread::sleep(Duration::from_millis(2));
    }

    assert!(
        peers[1].audio_frames_in > 20,
        "audio was not forwarded under the screen burst ({} frames)",
        peers[1].audio_frames_in
    );
    assert!(
        peers[1].screen_frames_in > 0,
        "no screen frames were forwarded, so no burst was exercised"
    );
    assert_eq!(handle.stats().publishers, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_pli_on_the_screen_mid_is_relayed() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Warm up so the route exists and the screen is flowing.
    pump_sending(&mut peers, 0, Duration::from_millis(800), started);
    assert!(
        peers[1].screen_frames_in > 0,
        "the screen never flowed, so there is no screen route to key-frame"
    );

    let before = handle.stats().keyframe_relayed;
    let screen_mid = peers[1].screen_mids[0];
    {
        let mut w = peers[1]
            .rtc
            .writer(screen_mid)
            .expect("the subscriber has a writer on its screen mid");
        w.request_keyframe(None, KeyframeRequestKind::Pli)
            .expect("the PLI was sent");
    }
    // Pump so the PLI reaches the SFU and is relayed, then past a stats refresh.
    pump_sending(&mut peers, 0, Duration::from_millis(1000), started);

    let after = handle.stats();
    assert!(
        after.keyframe_relayed > before,
        "the subscriber's screen keyframe request was not relayed \
         (relayed {before} -> {})",
        after.keyframe_relayed
    );
}

/// A screen keyframe takes far longer to reach the wire than a camera's, so the
/// SFU holds a relayed screen PLI for `SCREEN_KF_HOLD`: a second subscriber PLI
/// inside that hold must not become a second IDR stacked behind the first, and
/// the next one after the hold must relay again. (The first relay is
/// `a_subscriber_pli_on_the_screen_mid_is_relayed`.)
#[tokio::test(flavor = "multi_thread")]
async fn a_second_screen_pli_inside_the_hold_is_dropped() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Warm up so the route exists and the screen flows. No PLI has been sent,
    // so `screen_last_pli_at` is still `None` and the first probe relays
    // unconditionally.
    pump_sending(&mut peers, 0, Duration::from_millis(800), started);
    assert!(
        peers[1].screen_frames_in > 0,
        "the screen never flowed, so there is no screen route to key-frame"
    );

    let screen_mid = peers[1].screen_mids[0];
    let pli = |peers: &mut [Peer]| {
        let mut w = peers[1]
            .rtc
            .writer(screen_mid)
            .expect("the subscriber has a writer on its screen mid");
        w.request_keyframe(None, KeyframeRequestKind::Pli)
            .expect("the PLI was sent");
    };
    // The stats snapshot refreshes every 500 ms, so each observation pumps past
    // one refresh rather than reading a stale count.
    let stats = || handle.stats().keyframe_relayed;

    let r0 = stats();
    pli(&mut peers);
    pump_sending(&mut peers, 0, Duration::from_millis(600), started);
    let r1 = stats();
    assert!(
        r1 > r0,
        "the first screen PLI after the hold was not relayed ({r0} -> {r1})"
    );

    // Inside the 1.2 s hold: the relay is suppressed.
    pli(&mut peers);
    pump_sending(&mut peers, 0, Duration::from_millis(600), started);
    let r2 = stats();
    assert_eq!(
        r2, r1,
        "a second screen PLI inside SCREEN_KF_HOLD was relayed ({r1} -> {r2})"
    );

    // Past the hold: the relay is spent again. 1500 ms leaves a clear margin
    // over the 1.2 s hold measured from the last relay.
    pump_sending(&mut peers, 0, Duration::from_millis(1500), started);
    pli(&mut peers);
    pump_sending(&mut peers, 0, Duration::from_millis(600), started);
    let r3 = stats();
    assert!(
        r3 > r2,
        "a screen PLI after the hold was not relayed ({r2} -> {r3})"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn camera_and_screen_plis_do_not_suppress_each_other() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    // Warm up so both routes exist and both streams are flowing.
    pump_sending(&mut peers, 0, Duration::from_millis(800), started);
    assert!(peers[1].screen_frames_in > 0, "the screen never flowed");
    assert!(peers[1].camera_frames_in > 0, "the camera never flowed");

    let before = handle.stats().keyframe_relayed;
    let camera_mid = peers[1].camera_mids[0];
    let screen_mid = peers[1].screen_mids[0];
    // A receiver that lost both references in one loss burst asks for both
    // within the same throttle window. They must relay on separate clocks: a
    // shared clock would drop whichever came second and leave one frozen.
    {
        let mut w = peers[1]
            .rtc
            .writer(camera_mid)
            .expect("the subscriber has a writer on its camera mid");
        w.request_keyframe(None, KeyframeRequestKind::Pli)
            .expect("the camera PLI was sent");
    }
    {
        let mut w = peers[1]
            .rtc
            .writer(screen_mid)
            .expect("the subscriber has a writer on its screen mid");
        w.request_keyframe(None, KeyframeRequestKind::Pli)
            .expect("the screen PLI was sent");
    }
    pump_sending(&mut peers, 0, Duration::from_millis(1000), started);

    let after = handle.stats();
    assert!(
        after.keyframe_relayed >= before + 2,
        "a camera PLI and a screen PLI inside one throttle window must both be \
         relayed: relayed {before} -> {}",
        after.keyframe_relayed
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_the_screen_gate_stops_screen_forwarding() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, mut peers) = setup_authorized().await;

    pump_sending(&mut peers, 0, Duration::from_millis(1000), started);
    assert!(
        peers[1].screen_frames_in > 0,
        "the screen never flowed, so the revoke cannot be tested"
    );
    let gated_before = handle.stats().screen_gated_drops;

    // The presenter stops (or leaves): revoke at the media plane. The publisher
    // keeps sending, so from here on the SFU must drop its screen RTP.
    handle.set_screen_sharing("p1", false);

    // Frames the SFU had already forwarded before the revoke are still draining
    // to the subscriber (str0m's send queue and the kernel socket), so pump
    // until the subscriber's screen count settles across a window before
    // measuring — otherwise the tail of the pre-revoke stream reads as
    // post-revoke forwarding. A gate that never closed keeps the count rising
    // and the final assertion below fails.
    let mut screen_baseline = peers[1].screen_frames_in;
    let mut stable = 0u32;
    for _ in 0..30 {
        pump_sending(&mut peers, 0, Duration::from_millis(150), started);
        let now = peers[1].screen_frames_in;
        if now == screen_baseline {
            stable += 1;
            if stable >= 3 {
                break;
            }
        } else {
            screen_baseline = now;
            stable = 0;
        }
    }
    let camera_baseline = peers[1].camera_frames_in;

    pump_sending(&mut peers, 0, Duration::from_millis(1000), started);

    assert_eq!(
        peers[1].screen_frames_in, screen_baseline,
        "screen frames were forwarded after the gate was revoked"
    );
    assert!(
        peers[1].camera_frames_in > camera_baseline,
        "the revoke stopped the camera too, so it was not scoped to the screen"
    );
    assert!(
        handle.stats().screen_gated_drops > gated_before,
        "the revoked gate dropped no screen RTP, so it never actually applied"
    );
}

/// The feedback lane to a publisher. The iter-1..4 investigation could only
/// infer the SFU's RTCP from Chrome's `remote-inbound-rtp` (and got a fabricated
/// zero when it tried); here it is asserted from the SFU's own egress counters.
/// A publishing session whose TWCC count stays 0 is one whose send-side
/// congestion control has nothing to ramp on, which is the shape of a sender
/// pinned at its 30 kbps floor.
#[tokio::test(flavor = "multi_thread")]
async fn the_sfu_sends_receiver_and_transport_cc_reports_to_a_publisher() {
    str0m::crypto::from_feature_flags().install_process_default();
    let started = Instant::now();
    let (handle, _port) = spawn_sfu();

    let mut peers = vec![Peer::connect(&handle, "p1", Role::Pub, vec![], true).await];
    wait_connected(&mut peers, Duration::from_secs(10));

    // Long enough for at least one receiver report (str0m's cadence is 1/s per
    // receive stream) and for many TWCC intervals (one per 100 ms).
    pump_sending(&mut peers, 0, Duration::from_secs(3), started);

    let stats = handle.stats();
    let p = stats
        .per_pub
        .iter()
        .find(|p| p.label == "p1")
        .expect("the publisher is in the stats");
    assert!(
        p.rtcp_twcc > 1,
        "the SFU sent the publisher {} transport-cc reports; a sender needs them \
         to raise its estimate above the initial one",
        p.rtcp_twcc
    );
    assert!(
        p.rtcp_rr > 0,
        "the SFU sent the publisher no receiver reports"
    );
    assert_eq!(
        p.gaps_in, 0,
        "the SFU saw ingress loss, so the feedback it sends reports loss"
    );
}
