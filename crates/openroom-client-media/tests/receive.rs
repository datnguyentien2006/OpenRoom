//! The receive session, against the **real** SFU over loopback UDP.
//!
//! What is worth testing here is not our own bookkeeping but agreement with the
//! server: this client's offer, its ICE agent and its RTP demux against the
//! answer the SFU actually produces. So nothing is mocked — `openroom_media::spawn`
//! runs the product media thread, a synthetic publisher sends real H.264-shaped
//! access units through real DTLS/SRTP, and the assertions are about what reached
//! [`Subscriber::pump`].
//!
//! Everything here is synchronous, like the client itself (ADR-0023): the media
//! thread is a plain thread and the session is a blocking object, so the test
//! needs no runtime — only `accept_blocking` on the SFU's handle.
//!
//! The payloads are synthetic: SPS + PPS + an IDR NAL with filler bytes, which is
//! what the S5 spike used and what the SFU's depayloader accepts as a keyframe.
//! They are *not* decodable video; decoding is the next M2 step and its own test,
//! so a transport bug cannot hide behind a codec here, or a codec bug behind
//! packet loss.

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid, Rid, Simulcast, SimulcastLayer};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc};

use openroom_client_media::session::{Event, Kind, SessionError, Signaller, Subscriber, VideoKind};
use openroom_client_media::synthetic::SyntheticSource;
use openroom_client_media::{
    audio, audio::AudioDecoder, audio::OpusPure, audio::Pcm, decode::DecodePath, decode::OpenH264,
    decode::VideoDecoder, frame::YuvFrame, pipeline::Pipeline, policy::DecodeAction,
    policy::Priority, report::DecodeReport,
};
use openroom_media::sfu::SdpOffer;
use openroom_media::{Config, MediaHandle, Role};

const RID_Q: &str = "q";

// ---------------------------------------------------------------------------
// Synthetic H.264, the shapes the SFU's depayloader recognises
// ---------------------------------------------------------------------------

const SPS: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x1f, 0x1a, 0x32, 0x35, 0x01, 0x40, 0x7a, 0x40, 0x3c,
    0x22, 0x11, 0xa8,
];
const PPS: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x68, 0x1a, 0x34, 0xe3, 0xc8];

/// An Annex-B access unit of exactly `target` bytes. The filler is derived from
/// `seed`, so two publishers' payloads are distinguishable by content as well as
/// by size.
fn h264_frame(seed: u64, target: usize, keyframe: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(target + 32);
    if keyframe {
        v.extend_from_slice(SPS);
        v.extend_from_slice(PPS);
    }
    v.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    v.push(if keyframe { 0x65 } else { 0x41 });
    let mut state = seed | 1;
    while v.len() < target {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        v.push((state >> 33) as u8);
    }
    v
}

// ---------------------------------------------------------------------------
// The SFU
// ---------------------------------------------------------------------------

fn spawn_sfu() -> (MediaHandle, SocketAddr) {
    // Probe-bind for a free port, then hand it to the SFU.
    //
    // The SFU binds with `SO_REUSEADDR`, which on Windows lets a second socket
    // bind a port that is already live and then silently split the datagrams
    // between them — the tests would time out on "the publisher never connected"
    // for no visible reason. The probe-drop-to-bind window is what makes that
    // possible between two tests in this binary, so serialise it: no other
    // `spawn_sfu` can be inside the window while this one is.
    static SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serialised = SPAWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (addr, handle) = {
        let probe = UdpSocket::bind("127.0.0.1:0").expect("probe bind");
        let addr = probe.local_addr().expect("probe addr");
        drop(probe);
        let handle = openroom_media::spawn(
            addr,
            addr.port(),
            Config {
                // The layer policy is not what this test is about: keep every route
                // on the low layer, so "which rid arrived" is a fact and not a race
                // against the ranker and its bandwidth estimator.
                top_h: 0,
                rank_period: Duration::from_secs(3600),
                ..Config::default()
            },
        )
        .expect("spawn the media thread");
        (addr, handle)
    };
    (handle, addr)
}

// ---------------------------------------------------------------------------
// A publisher: real str0m, synthetic frames
// ---------------------------------------------------------------------------

struct Publisher {
    rtc: Rtc,
    sock: UdpSocket,
    local: SocketAddr,
    video: Mid,
    audio: Mid,
    connected: bool,
    keyframe_requests: u64,
    /// Present so the coded test can send a real picture. A fresh IDR is forced
    /// per frame, so the encoder's rate control and reference frames never enter
    /// the assertions.
    encoder: openh264::encoder::Encoder,
    /// The video MediaTime source, 30 fps of wallclock.
    seq: u64,
    /// The audio encoder and its own MediaTime source (20 ms packets).
    audio_encoder: opus_pure::OpusEncoder,
    audio_seq: u64,
}

impl Publisher {
    fn connect(handle: &MediaHandle, label: &str) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind");
        let local = sock.local_addr().expect("local");
        sock.set_read_timeout(Some(Duration::from_millis(1)))
            .expect("timeout");

        let mut rtc = Rtc::builder().build();
        rtc.add_local_candidate(Candidate::host(local, "udp").expect("candidate"));

        let mut change = rtc.sdp_api();
        let mut simulcast = Simulcast::new();
        simulcast.add_send_layer(SimulcastLayer::new(RID_Q));
        let video = change.add_media(
            MediaKind::Video,
            Direction::SendOnly,
            Some(format!("{label}-v")),
            Some(format!("{label}-v")),
            Some(simulcast),
        );
        // The audio m-line exists so the offer is the shape every participant
        // sends; the coded test sends a real Opus tone on it.
        let audio = change.add_media(
            MediaKind::Audio,
            Direction::SendOnly,
            Some(format!("{label}-a")),
            Some(format!("{label}-a")),
            None,
        );
        let (offer, pending) = change.apply().expect("offer");

        let answer = handle
            .accept_blocking(offer, Role::Pub, label.to_string(), Vec::new())
            .expect("the SFU accepted the publisher");
        rtc.sdp_api()
            .accept_answer(pending, answer)
            .expect("accept answer");

        Self {
            rtc,
            sock,
            local,
            video,
            audio,
            connected: false,
            keyframe_requests: 0,
            encoder: openh264::encoder::Encoder::new().expect("encoder"),
            seq: 0,
            audio_encoder: opus_pure::OpusEncoder::new(
                openroom_client_media::audio::OPUS_RATE as i32,
                1,
                opus_pure::Application::Audio,
            )
            .expect("audio encoder"),
            audio_seq: 0,
        }
    }

    /// One round: receive what is pending, advance the clock, send what str0m
    /// queued.
    fn pump(&mut self) {
        let mut buf = [0u8; 2048];
        while let Ok((n, source)) = self.sock.recv_from(&mut buf) {
            if let Ok(contents) = buf[..n].try_into() {
                let _ = self.rtc.handle_input(Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.local,
                        contents,
                    },
                ));
            }
        }
        let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(_)) => break,
                Ok(Output::Transmit(t)) => {
                    let _ = self.sock.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(RtcEvent::Connected)) => self.connected = true,
                Ok(Output::Event(RtcEvent::KeyframeRequest(_))) => self.keyframe_requests += 1,
                Ok(Output::Event(_)) => {}
                Err(_) => break,
            }
        }
    }

    /// Write one video access unit on the low layer.
    fn send_video(&mut self, seq: u64, seed: u64, target: usize, keyframe: bool) {
        let Some(writer) = self.rtc.writer(self.video) else {
            return;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
        else {
            return;
        };
        // 30 fps as wallclock and RTP time: str0m converts the fraction to the
        // codec's 90 kHz clock.
        let time: MediaTime = Duration::from_millis(seq * 33).into();
        let _ = writer.rid(Rid::from(RID_Q)).write(
            pt,
            Instant::now(),
            time,
            h264_frame(seed, target, keyframe),
        );
    }

    /// Encode one real picture and send it: a decodable access unit, not a
    /// shaped one. This is what makes the decode test end-to-end — the same
    /// encoder, the same RTP path and the same SFU as the synthetic frames.
    fn send_picture(&mut self, source: &YuvFrame) {
        let Some(writer) = self.rtc.writer(self.video) else {
            return;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
        else {
            return;
        };
        self.encoder.force_intra_frame();
        let Ok(bitstream) = self.encoder.encode(source) else {
            return;
        };
        let time: MediaTime = Duration::from_millis(self.seq * 33).into();
        self.seq += 1;
        let _ = writer
            .rid(Rid::from(RID_Q))
            .write(pt, Instant::now(), time, bitstream.to_vec());
    }

    /// Like send_picture but without forcing an intra frame: a delta chain
    /// the receiving decoder can only resume from after a fresh IDR.
    fn send_picture_delta(&mut self, source: &YuvFrame) {
        let Some(writer) = self.rtc.writer(self.video) else {
            return;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
        else {
            return;
        };
        let Ok(bitstream) = self.encoder.encode(source) else {
            return;
        };
        let time: MediaTime = Duration::from_millis(self.seq * 33).into();
        self.seq += 1;
        let _ = writer
            .rid(Rid::from(RID_Q))
            .write(pt, Instant::now(), time, bitstream.to_vec());
    }

    /// Encode and send one Opus packet: `frames` samples per channel of mono
    /// `f32`. A real codec, so the audio test proves the SFU's audio relay and
    /// the client's decoder agree, not only that bytes moved.
    fn send_audio(&mut self, samples: &[f32], frames: usize) {
        let Some(writer) = self.rtc.writer(self.audio) else {
            return;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::Opus)
            .map(|p| p.pt())
        else {
            return;
        };
        let mut packet = vec![0u8; opus_pure::MAX_PACKET_BYTES];
        let Ok(n) = self.audio_encoder.encode(samples, frames, &mut packet) else {
            return;
        };
        // 20 ms on the 48 kHz audio clock, str0m's conversion from wallclock.
        let time: MediaTime = Duration::from_millis(self.audio_seq * 20).into();
        self.audio_seq += 1;
        let _ = writer.write(pt, Instant::now(), time, packet[..n].to_vec());
    }
}

// ---------------------------------------------------------------------------
// The client's signaller, pointed straight at the media thread
// ---------------------------------------------------------------------------

struct Direct {
    handle: MediaHandle,
    label: String,
}

impl Signaller for Direct {
    fn offer(
        &self,
        sdp: serde_json::Value,
        wanted: &[String],
        _video_kinds: &[VideoKind],
    ) -> Result<serde_json::Value, String> {
        let offer: SdpOffer = serde_json::from_value(sdp).map_err(|e| e.to_string())?;
        let answer =
            self.handle
                .accept_blocking(offer, Role::Sub, self.label.clone(), wanted.to_vec())?;
        serde_json::to_value(answer).map_err(|e| e.to_string())
    }
}

/// Drive the publisher and the client until both have connected, or fail.
fn connect_both(publisher: &mut Publisher, subscriber: &mut Subscriber) {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && !(publisher.connected && subscriber.is_connected()) {
        publisher.pump();
        let pump = subscriber.pump(Duration::from_millis(2));
        assert!(pump.alive, "the subscriber session died while connecting");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(publisher.connected, "the publisher never connected");
    assert!(subscriber.is_connected(), "the subscriber never connected");
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[test]
fn a_subscriber_receives_what_the_sfu_forwards_and_can_ask_for_a_keyframe() {
    let (handle, _addr) = spawn_sfu();
    let signaller = Direct {
        handle: handle.clone(),
        label: "watcher".to_string(),
    };
    let wanted = vec!["camera".to_string()];

    let mut publisher = Publisher::connect(&handle, "camera");
    let mut subscriber = Subscriber::connect(&wanted, &signaller).expect("session up");
    assert_eq!(subscriber.slots().len(), 1);
    assert_eq!(subscriber.slots()[0].label, "camera");

    connect_both(&mut publisher, &mut subscriber);

    // Every fifth frame is a keyframe; the SFU forwards nothing until it has
    // seen one, which is why the first frames are expected to be dropped.
    let until = Instant::now() + Duration::from_secs(4);
    let mut video: Vec<(Vec<u8>, bool, Option<String>, usize)> = Vec::new();
    let mut seq = 0u64;
    while Instant::now() < until && video.is_empty() {
        publisher.send_video(seq, 0xc0ffee, 400, seq.is_multiple_of(5));
        publisher.pump();
        for event in subscriber.pump(Duration::from_millis(2)).events {
            if let Event::Media(m) = event
                && m.kind == Kind::Video
            {
                video.push((m.data, m.keyframe, m.rid, m.slot));
            }
        }
        seq += 1;
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(!video.is_empty(), "no video reached the client");
    let first = &video[0];
    assert!(first.1, "the first unit a receiver gets must be a keyframe");
    // The SFU forwards one stream per subscription with no rid of its own —
    // layer selection happens upstream, and the receiver sees a plain stream.
    assert_eq!(first.2, None, "the forwarded stream carries no rid");
    assert_eq!(first.3, 0, "slot 0 is the only participant asked for");
    assert_eq!(
        first.0.len(),
        400,
        "the access unit is the publisher's, byte for byte"
    );
    assert!(
        first.0.windows(4).any(|w| w == [0, 0, 0, 1]),
        "an Annex-B start code survived the relay"
    );

    assert!(
        subscriber.slots()[0].stats.frames >= video.len() as u64,
        "the counters saw at least what the events described"
    );
    assert!(
        subscriber.slots()[0].stats.bytes >= first.0.len() as u64,
        "bytes are counted"
    );

    // A receiver's PLI reaches the publisher through the SFU.
    let before = publisher.keyframe_requests;
    subscriber.request_keyframe(0).expect("PLI sent");
    assert_eq!(subscriber.slots()[0].stats.keyframe_requests, 1);
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until && publisher.keyframe_requests == before {
        subscriber.pump(Duration::from_millis(2));
        publisher.pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        publisher.keyframe_requests > before,
        "the publisher never saw the keyframe request"
    );
}

#[test]
fn the_answer_maps_mids_to_the_order_the_client_asked_in() {
    let (handle, _addr) = spawn_sfu();
    // Deliberately not roster order: the client names the two participants in
    // reverse, and its slots must follow *its* list, not the server's.
    let wanted = vec!["second".to_string(), "first".to_string()];
    let signaller = Direct {
        handle: handle.clone(),
        label: "watcher".to_string(),
    };
    let mut a = Publisher::connect(&handle, "first");
    let mut b = Publisher::connect(&handle, "second");
    let mut subscriber = Subscriber::connect(&wanted, &signaller).expect("session up");
    assert_eq!(subscriber.slots()[0].label, "second");
    assert_eq!(subscriber.slots()[1].label, "first");

    // Connect all three: each publisher needs pumping for ICE to finish.
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && !(a.connected && b.connected && subscriber.is_connected()) {
        a.pump();
        b.pump();
        let pump = subscriber.pump(Duration::from_millis(2));
        assert!(pump.alive, "the subscriber session died while connecting");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(a.connected && b.connected, "a publisher never connected");
    assert!(subscriber.is_connected(), "the subscriber never connected");

    // `second` is b (800-byte frames) and `first` is a (400), and the client
    // asked for them in that order: slot 0 must be `second`, slot 1 `first`.
    // That is the whole claim — the answer's m-lines follow the client's list,
    // not the server's roster order (which is `first`, `second`).
    //
    // Every size each slot carried is recorded and asserted once at the end.
    // Asserting per frame fails on the first mismatch and reports one number,
    // which cannot tell a *swap* (slot 0 is only ever 400) from *crosstalk*
    // (slot 0 carries both) from *silence and then a swap*. The table below
    // tells them apart, and this test has flaked before, so the distinction is
    // the difference between "routing is wrong" and "routing is right and the
    // frames are wrong".
    let mut sizes: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
    let until = Instant::now() + Duration::from_secs(5);
    let mut seq = 0u64;
    while Instant::now() < until && (sizes[0].is_empty() || sizes[1].is_empty()) {
        a.send_video(seq, 0xaaaa, 400, seq.is_multiple_of(5));
        b.send_video(seq, 0xbbbb, 800, seq.is_multiple_of(5));
        a.pump();
        b.pump();
        for event in subscriber.pump(Duration::from_millis(2)).events {
            let Event::Media(m) = event else { continue };
            if m.kind != Kind::Video {
                continue;
            }
            match m.slot {
                0 | 1 => sizes[m.slot].push(m.data.len()),
                other => panic!("media arrived for an unoffered slot {other}"),
            }
        }
        seq += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    // A tally like "800x37" — distinct sizes with counts, in first-seen order.
    fn tally(sizes: &[usize]) -> String {
        let mut seen: Vec<(usize, usize)> = Vec::new();
        for &s in sizes {
            match seen.iter_mut().find(|(len, _)| *len == s) {
                Some((_, count)) => *count += 1,
                None => seen.push((s, 1)),
            }
        }
        if seen.is_empty() {
            return "nothing".to_string();
        }
        seen.iter()
            .map(|(len, count)| format!("{len}x{count}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
    assert!(
        !sizes[0].is_empty()
            && !sizes[1].is_empty()
            && sizes[0].iter().all(|&s| s == 800)
            && sizes[1].iter().all(|&s| s == 400),
        "each publisher's video must arrive on the slot it was asked for:\n\
         \x20 slot 0 = `second` (want 800): {}\n\
         \x20 slot 1 = `first`  (want 400): {}",
        tally(&sizes[0]),
        tally(&sizes[1])
    );
}

#[test]
fn what_the_sfu_forwards_decodes_into_the_publishers_picture() {
    let (handle, _addr) = spawn_sfu();
    let signaller = Direct {
        handle: handle.clone(),
        label: "watcher".to_string(),
    };
    let mut publisher = Publisher::connect(&handle, "camera");
    let mut subscriber =
        Subscriber::connect(&["camera".to_string()], &signaller).expect("session up");
    connect_both(&mut publisher, &mut subscriber);

    // A synthetic source rather than a camera: real I420 structure (a moving
    // gradient per tile seed), no device, and identical on every machine.
    let source = SyntheticSource::new(96, 64, 30, 0x51ed);
    let picture = source.frame_at(0);
    let mut decoder = OpenH264::new().expect("decoder");

    let mut decoded = None;
    let until = Instant::now() + Duration::from_secs(6);
    let mut units = 0u32;
    let mut report = DecodeReport::default();
    while Instant::now() < until && decoded.is_none() {
        publisher.send_picture(&picture);
        publisher.pump();
        for event in subscriber.pump(Duration::from_millis(2)).events {
            let Event::Media(m) = event else { continue };
            if m.kind != Kind::Video {
                continue;
            }
            units += 1;
            // A unit that does not decode is a dropped frame, not a failed
            // stream: keep going until the deadline, exactly as the app will.
            if let Some(frame) = report.record_video(decoder.path(), decoder.decode(&m.data)) {
                decoded = Some(frame);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let frame = decoded.unwrap_or_else(|| panic!("no picture came out of {units} access units"));
    assert_eq!(
        (frame.width, frame.height),
        (picture.width, picture.height),
        "the decoded picture is the publisher's geometry"
    );
    assert_eq!(frame.y.len(), picture.luma_len());
    assert_eq!(frame.u.len(), picture.chroma_len());

    // Not byte-equal — H.264 is lossy and the encoder chose its own quantiser —
    // but the source's structure has to be there. A decoder returning black
    // fails the spread; a sheared conversion fails the column comparison.
    let lo = *frame.y.iter().min().expect("non-empty");
    let hi = *frame.y.iter().max().expect("non-empty");
    assert!(hi > lo + 20, "luma came back flat: {lo}..{hi}");

    let row = 8 * frame.width as usize;
    let left: u32 = frame.y[row..row + 16].iter().map(|&b| u32::from(b)).sum();
    let right: u32 = frame.y[row + 32..row + 48]
        .iter()
        .map(|&b| u32::from(b))
        .sum();
    assert!(
        left.abs_diff(right) > 40,
        "the horizontal structure did not survive: left {left}, right {right}"
    );

    // M2's gate, measured on real pictures rather than assumed: every unit that
    // reached the decoder is accounted for on the path the decoder reported, and
    // that path is software because no hardware decoder exists. The report is
    // what will make "we added a hardware path" checkable later.
    assert_eq!(
        report.video_frames(),
        1,
        "one picture, then the loop stopped"
    );
    assert_eq!(
        report.video_on(DecodePath::Software).units + report.video_on(DecodePath::Hardware).units,
        u64::from(units),
        "the report accounted for every unit the transport delivered"
    );
    assert_eq!(report.hardware_share(), 0.0);
}

#[test]
fn what_the_sfu_forwards_decodes_into_the_publishers_tone() {
    let (handle, _addr) = spawn_sfu();
    let signaller = Direct {
        handle: handle.clone(),
        label: "listener".to_string(),
    };
    let mut publisher = Publisher::connect(&handle, "speaker");
    let mut subscriber =
        Subscriber::connect(&["speaker".to_string()], &signaller).expect("session up");
    connect_both(&mut publisher, &mut subscriber);

    // A 440 Hz tone on the publisher, decoded back on the client. The crossings
    // survive the codec where sample equality would not (Opus is lossy and
    // delays by its lookahead), and they fail a decoder that returned silence.
    let mut decoder = OpusPure::new(audio::OPUS_RATE, 1).expect("decoder");
    let mut pcm = Pcm::new(audio::OPUS_RATE, 1);

    let mut phase = 0usize;
    let mut decoded: Vec<f32> = Vec::new();
    let want = audio::OPUS_RATE as usize / 5; // 200 ms
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until && decoded.len() < want {
        let block: Vec<f32> = (0..960)
            .map(|i| {
                (2.0 * std::f32::consts::PI * 440.0 * (phase + i) as f32 / 48_000.0).sin() * 0.5
            })
            .collect();
        phase += 960;
        publisher.send_audio(&block, 960);
        publisher.pump();
        for event in subscriber.pump(Duration::from_millis(2)).events {
            let Event::Media(m) = event else { continue };
            if m.kind != Kind::Audio {
                continue;
            }
            if let Ok(frames) = decoder.decode(&m.data, &mut pcm) {
                decoded.extend_from_slice(&pcm.samples[..frames]);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(!decoded.is_empty(), "no audio reached the client");
    let seconds = decoded.len() as f32 / audio::OPUS_RATE as f32;
    let got = decoded
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count() as f32;
    let expected = 2.0 * 440.0 * seconds;
    assert!(
        (got - expected).abs() / expected < 0.25,
        "the tone did not survive the relay: {got} crossings over {seconds}s, expected {expected}"
    );
    let rms = (decoded.iter().map(|s| s * s).sum::<f32>() / decoded.len() as f32).sqrt();
    assert!(rms > 0.1, "decoded audio is near-silent: rms {rms}");
}

#[test]
fn an_offer_for_nobody_is_refused_before_a_socket_is_opened() {
    let err = match Subscriber::connect(&[], &Unused) {
        Ok(_) => panic!("no publishers, no session"),
        Err(e) => e,
    };
    assert!(matches!(err, SessionError::NoPublishers), "{err}");
}

struct Unused;

impl Signaller for Unused {
    fn offer(
        &self,
        _sdp: serde_json::Value,
        _wanted: &[String],
        _video_kinds: &[VideoKind],
    ) -> Result<serde_json::Value, String> {
        panic!("the signaller must not be reached");
    }
}

/// The whole M2 pipeline in one test: a real SFU, a real publisher, the
/// session, the decoders, the mixer and the governor, driven exactly as the
/// meeting screen drives them. This is the "one unit" the milestone asks for,
/// and it is asserted end to end rather than piecewise.
#[test]
fn the_pipeline_turns_one_session_into_pictures_a_mix_and_a_policy_decision() {
    let (handle, _addr) = spawn_sfu();
    let signaller = Direct {
        handle: handle.clone(),
        label: "watcher".to_string(),
    };
    let mut publisher = Publisher::connect(&handle, "camera");
    let subscriber = Subscriber::connect(&["camera".to_string()], &signaller).expect("session up");
    let mut pipeline = Pipeline::new(subscriber, 48_000, 1, 1.0).expect("pipeline");
    assert_eq!(pipeline.slots().len(), 1);
    assert_eq!(pipeline.slots()[0].label, "camera");

    // Connect: the pipeline owns the session now, so it pumps it; the publisher
    // pumps itself. `connected` comes from the pipeline's own report.
    let until = Instant::now() + Duration::from_secs(10);
    let mut connected = false;
    while Instant::now() < until && !(publisher.connected && connected) {
        publisher.pump();
        let step = pipeline.step(Duration::from_millis(2));
        connected = step.connected;
        assert!(step.alive, "the pipeline died while connecting");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(connected, "the pipeline never connected");

    // A real picture and a real tone, driven through the pipeline.
    let source = SyntheticSource::new(96, 64, 30, 0x0f0f);
    let picture = source.frame_at(0);
    let mut frames = 0u64;
    let mut mixed = false;
    let mut phase = 0usize;
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until && frames == 0 {
        publisher.send_picture(&picture);
        let block: Vec<f32> = (0..960)
            .map(|i| {
                (2.0 * std::f32::consts::PI * 440.0 * (phase + i) as f32 / 48_000.0).sin() * 0.5
            })
            .collect();
        phase += 960;
        publisher.send_audio(&block, 960);
        publisher.pump();

        let step = pipeline.step(Duration::from_millis(2));
        frames += step.frames.len() as u64;
        assert!(
            step.frames.is_empty() || step.frames[0].0 == 0,
            "wrong slot"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // The tone, driven the way the device drives it: one 20 ms block sent per
    // device block pulled, with the clock advancing between pulls. Pulling in a
    // tight loop without the sender would drain a buffer that is still priming
    // and read silence — which is a fault in the test, not in the pipeline.
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until && !mixed {
        let block: Vec<f32> = (0..960)
            .map(|i| {
                (2.0 * std::f32::consts::PI * 440.0 * (phase + i) as f32 / 48_000.0).sin() * 0.5
            })
            .collect();
        phase += 960;
        publisher.send_audio(&block, 960);
        publisher.pump();
        // Pumping the session here can also deliver the picture the publisher
        // sent above, so those frames are counted into the same tally the report
        // is checked against.
        let step = pipeline.step(Duration::from_millis(2));
        frames += step.frames.len() as u64;
        // The device clock: what is due now, from the speaker's own backlog (the
        // test has no speaker, so zero, and the wall clock paces it).
        let _ = pipeline.audio_due(Instant::now(), 0);
        let mix = pipeline.mix_block().expect("the mixer takes its own block");
        if mix.iter().any(|s| s.abs() > 1e-4) {
            mixed = true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(mixed, "the mixer produced silence from decoded audio");

    let stats = pipeline.stats();
    assert!(frames > 0, "no picture came out of the pipeline");
    assert_eq!(
        stats.report.video_frames(),
        frames,
        "the report's picture count is the pipeline's"
    );
    assert_eq!(stats.report.hardware_share(), 0.0);
    assert!(stats.report.audio_frames() > 0, "no audio decoded");
    assert!(mixed, "the mixer never saw a decoded packet");
    assert_eq!(
        stats.slots[0].action,
        DecodeAction::Full,
        "an idle policy decodes"
    );

    // Now the governor: demote the tile and hold the load over budget. The
    // policy steps down to `Skip` and the pipeline stops decoding — the tile
    // holds its last picture, which is the whole point of the degradation.
    pipeline.set_priority(0, Priority::Hidden);
    for _ in 0..8 {
        pipeline.observe_load(9.0, Duration::from_secs(3));
    }
    assert_eq!(pipeline.stats().slots[0].action, DecodeAction::Skip);

    let frames_before = pipeline.stats().report.video_frames();
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        publisher.send_picture(&picture);
        publisher.pump();
        let step = pipeline.step(Duration::from_millis(2));
        assert!(step.frames.is_empty(), "a skipped tile decoded a picture");
        std::thread::sleep(Duration::from_millis(5));
    }
    let after = pipeline.stats();
    assert_eq!(
        after.report.video_frames(),
        frames_before,
        "the governor skipped but frames still decoded"
    );
    assert!(after.slots[0].skipped > 0, "the skip was not counted");
    // The counters the throttle report needs: `Skip` refuses whole GOPs, so the
    // skips include keyframes, and every step that refused one left the tile on
    // the picture it already had. Without these two, `skipped` alone cannot
    // distinguish "the governor acted" from "the publisher stopped".
    assert!(
        after.slots[0].skipped_gops > 0,
        "no skipped GOP was counted: {} skips over {} units",
        after.slots[0].skipped,
        after.slots[0].offered
    );
    // W2-L13: a Hidden slot is skipped by design, so it is counted as
    // hidden_decode_skipped instead of frozen -- its held picture is the
    // pagination demotion, not a decode fault.
    assert!(
        after.slots[0].hidden_decode_skipped > 0,
        "hidden skips were not counted as hidden_decode_skipped"
    );
    assert_eq!(after.pressure, 4, "the policy did not reach full pressure");
}

/// W2-L13: gallery pagination demotion over the loopback SFU. 25 publishers
/// register camera routes and the subscriber takes the camera-only shape
/// (25 slots, one per publisher; the loopback SFU refuses the 50-m-line
/// screen shape at this count). Cameras 9..25 go Hidden. Only publisher 0
/// drives traffic: a hidden slot 0 must stay undecoded with no new keyframe
/// requests, and unhiding it must resume decoding behind a rising
/// keyframe-request count. The Stage exemption (a presenter screen slot is
/// Focused, never Hidden) is covered by the policy/media ranking tests.
#[test]
fn hidden_slots_skip_without_keyframe_requests_until_unhidden() {
    let (handle, _addr) = spawn_sfu();
    let signaller = Direct {
        handle: handle.clone(),
        label: "gallery25".to_string(),
    };
    const N: usize = 25;
    let wanted: Vec<String> = (0..N).map(|i| format!("cam{i}")).collect();
    // All 25 publishers register routes; only publisher 0 pumps traffic below,
    // so the subscription shape is the real 25-publisher one.
    let mut publishers: Vec<Publisher> = wanted
        .iter()
        .map(|label| Publisher::connect(&handle, label))
        .collect();

    // Camera-only subscription: the loopback SFU answers exactly one video
    // m-line per participant (the screen shape's 50-m-line offer is refused
    // positionally at this participant count). Stage exemption is proven by
    // policy::stage_priorities (stage slot Focused/Full) and the media
    // overlay, not here; slots are cameras 0..25 in publisher order.
    let subscriber = Subscriber::connect(&wanted, &signaller).expect("session up");
    assert_eq!(
        subscriber.slots().len(),
        25,
        "the SFU did not accept 25 camera subscriptions"
    );
    let mut pipeline = Pipeline::new(subscriber, 48_000, 1, 1.0).expect("pipeline");

    // Pagination page 1: cameras 9..25 hidden, cameras 0..9 visible.
    for i in 9..N {
        pipeline.set_priority(i, Priority::Hidden);
    }

    let stats = pipeline.stats();
    assert_eq!(stats.slots.len(), 25);
    assert_eq!(pipeline.hidden_slots(), 16, "cameras 9..25 paginated away");
    for (i, slot) in stats.slots.iter().enumerate() {
        let want = if i < 9 {
            Priority::Visible
        } else {
            Priority::Hidden
        };
        assert_eq!(slot.priority, want, "slot {i} priority");
        let want_action = if want == Priority::Hidden {
            DecodeAction::Skip
        } else {
            DecodeAction::Full
        };
        assert_eq!(slot.action, want_action, "slot {i} action at pressure 0");
    }

    let source = SyntheticSource::new(96, 64, 30, 0x13);
    let picture = source.frame_at(0);
    let until = Instant::now() + Duration::from_secs(10);
    let mut connected = false;
    while Instant::now() < until && !(publishers[0].connected && connected) {
        publishers[0].pump();
        connected = pipeline.step(Duration::from_millis(2)).connected;
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(connected, "the pipeline never connected");

    // Phase 1: slot 0 Visible decodes.
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && pipeline.stats().slots[0].pictures == 0 {
        publishers[0].send_picture(&picture);
        publishers[0].pump();
        let _ = pipeline.step(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        pipeline.stats().slots[0].pictures > 0,
        "slot 0 never decoded while Visible"
    );

    // Phase 2: hide slot 0 for ~2 s. Offered units must be skipped as hidden,
    // no new picture may appear, and -- the W2-L13 point -- the keyframe
    // request total must not grow: a hidden tile must not PLI its publisher.
    let before = pipeline.stats();
    let pictures_before = before.slots[0].pictures;
    let requests_before = before.report.keyframe_requests;
    pipeline.set_priority(0, Priority::Hidden);
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        publishers[0].send_picture(&picture);
        publishers[0].pump();
        let step = pipeline.step(Duration::from_millis(2));
        assert!(step.frames.is_empty(), "a hidden slot decoded a picture");
        std::thread::sleep(Duration::from_millis(2));
    }
    let hidden = pipeline.stats();
    assert_eq!(
        hidden.slots[0].pictures, pictures_before,
        "a hidden slot produced a picture"
    );
    assert!(
        hidden.slots[0].hidden_decode_skipped > 0,
        "hidden skips were not counted: offered={} skipped={}",
        hidden.slots[0].offered,
        hidden.slots[0].skipped
    );
    assert_eq!(
        hidden.report.keyframe_requests, requests_before,
        "keyframe requests grew from a hidden slot ({requests_before} -> {})",
        hidden.report.keyframe_requests
    );

    // Drain whatever phase 2 left in flight (sent while hidden, still
    // arriving): an overdue IDR processed after the unhide would clear the
    // armed want before the sweep runs -- recovery, but not the PLI this
    // phase pins. Half a second of send-free stepping settles the queue.
    let settle_until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < settle_until {
        publishers[0].pump();
        let _ = pipeline.step(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(2));
    }

    // Phase 3: unhide. The transition arms a resync due immediately, so
    // the very next step's sweep must PLI before any new media is sent
    // (sending first could let an arriving IDR clear the want ahead of the
    // sweep, which is encoder-dependent and masked the PLI on Linux). Step
    // once with publishers pumping so nothing is queued ahead of it.
    let requests_at_unhide = pipeline.stats().report.keyframe_requests;
    pipeline.set_priority(0, Priority::Visible);
    publishers[0].pump();
    let _ = pipeline.step(Duration::from_millis(2));
    publishers[0].pump();
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until && pipeline.stats().report.keyframe_requests == requests_at_unhide
    {
        publishers[0].send_picture_delta(&picture);
        publishers[0].pump();
        let _ = pipeline.step(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(2));
    }
    let resumed = pipeline.stats();
    assert!(
        resumed.report.keyframe_requests > requests_at_unhide,
        "unhiding did not request a keyframe ({requests_at_unhide} -> {})",
        resumed.report.keyframe_requests
    );
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until && pipeline.stats().slots[0].pictures == pictures_before {
        publishers[0].send_picture(&picture);
        publishers[0].pump();
        let _ = pipeline.step(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        pipeline.stats().slots[0].pictures > pictures_before,
        "the unhidden slot never resumed decoding"
    );
}

/// A speaker switch re-targets the mixer while the meeting runs: the next block
/// must be exactly what the new device's `Playback::write` expects (its rate and
/// width), and a format the mixer cannot express must leave the working one in
/// place rather than half-converted.
#[test]
fn retargeting_the_output_rebuilds_the_mixer_at_the_device_format() {
    let (handle, _addr) = spawn_sfu();
    let signaller = Direct {
        handle: handle.clone(),
        label: "retarget".to_string(),
    };
    let subscriber = Subscriber::connect(&["camera".to_string()], &signaller).expect("session up");
    let mut pipeline = Pipeline::new(subscriber, 48_000, 1, 1.0).expect("pipeline");
    assert_eq!(pipeline.sample_rate(), 48_000);
    assert_eq!(pipeline.channels(), 1);
    assert_eq!(pipeline.block_frames(), 960);

    pipeline
        .retarget_output(44_100, 2)
        .expect("44.1 kHz stereo is mixable");
    assert_eq!(pipeline.sample_rate(), 44_100);
    assert_eq!(pipeline.channels(), 2);
    assert_eq!(pipeline.block_frames(), 882, "20 ms at 44.1 kHz");
    let block = pipeline
        .mix_block()
        .expect("an empty mixer still fills a block");
    assert_eq!(
        block.len(),
        882 * 2,
        "the block is not the new device's shape"
    );

    // A format the mixer cannot express is refused; the running mixer and block
    // size stay the ones the current device asked for.
    assert!(pipeline.retarget_output(0, 2).is_err());
    assert!(pipeline.retarget_output(48_000, 3).is_err());
    assert_eq!(pipeline.sample_rate(), 44_100);
    assert_eq!(pipeline.channels(), 2);
    assert_eq!(pipeline.block_frames(), 882);
}

#[test]
fn the_step_budget_defers_a_queued_burst_without_dropping_it() {
    let (handle, _addr) = spawn_sfu();
    let signaller = Direct {
        handle: handle.clone(),
        label: "burst".to_string(),
    };
    let mut publisher = Publisher::connect(&handle, "camera");
    let subscriber = Subscriber::connect(&["camera".to_string()], &signaller).expect("session up");
    // A zero wall budget makes the deferral deterministic instead of dependent
    // on this host's decode speed: each step admits exactly one unit (the
    // first-unit exception) and defers the rest — the shape a host slower than
    // the budget sees, without having to build one.
    let mut pipeline = Pipeline::new(subscriber, 48_000, 1, 1.0)
        .expect("pipeline")
        .with_step_budget(Duration::ZERO);

    let until = Instant::now() + Duration::from_secs(10);
    let mut connected = false;
    while Instant::now() < until && !(publisher.connected && connected) {
        publisher.pump();
        connected = pipeline.step(Duration::from_millis(2)).connected;
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(connected, "the pipeline never connected");

    let source = SyntheticSource::new(96, 64, 30, 0x51ed);
    let picture = source.frame_at(0);
    // Generous windows: the SFU's forwarding pace on this host occasionally
    // stalls for seconds at a time (the pre-existing `connect_both` flake), and
    // the subject here is the budget, not the harness's timing.
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until && pipeline.stats().report.video_frames() == 0 {
        publisher.send_picture(&picture);
        publisher.pump();
        let _ = pipeline.step(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        pipeline.stats().report.video_frames() > 0,
        "the first picture never decoded"
    );

    // Publish a burst without stepping, then let the SFU forward it, so the next
    // step finds several access units already queued in one pump.
    // The SFU forwards a publish cycle's units only as the publisher keeps
    // pumping, so a fixed sleep is not enough under a loaded test run: pump for
    // up to two seconds and let the socket queue the burst before the single
    // step below reads it. Four units is all the assertion needs.
    const BURST: usize = 4;
    for _ in 0..BURST {
        publisher.send_picture(&picture);
        publisher.pump();
    }
    for _ in 0..200 {
        publisher.pump();
        std::thread::sleep(Duration::from_millis(10));
    }

    let before = pipeline.stats();
    let _ = pipeline.step(Duration::from_millis(2));
    let after = pipeline.stats();
    let offered = after.slots[0].offered - before.slots[0].offered;
    let decoded = after.report.video_frames() - before.report.video_frames();
    assert!(
        offered >= 2,
        "the burst did not queue up: {offered} unit(s) reached the pipeline (need one to decode and one to defer)"
    );
    assert_eq!(
        decoded, 1,
        "a step past its wall budget decodes exactly the first unit; it decoded {decoded} of {offered}"
    );
    assert_eq!(
        after.slots[0].skipped, before.slots[0].skipped,
        "a deferred unit was dropped instead of queued"
    );

    // Drain exactly what arrived in that step (`offered`), not the burst size:
    // the count is the harness's truth, so a short arrival fails at the guard
    // above instead of surfacing here as a bogus "never drained".
    let target = before.slots[0].pictures + offered;
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until && pipeline.stats().slots[0].pictures < target {
        let _ = pipeline.step(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(1));
    }
    let done = pipeline.stats();
    assert!(
        done.slots[0].pictures >= target,
        "the deferred backlog never drained: {} of {target} pictures",
        done.slots[0].pictures
    );
    assert_eq!(
        done.slots[0].skipped, before.slots[0].skipped,
        "draining the deferred backlog skipped a unit"
    );
}

/// W2-L16: a dropped subscriber transport rejoins over loopback and the SFU
/// ends with exactly one subscriber leg for the label. The signaller here
/// mirrors the product HTTP hook (openroom-http api.rs): drop_role(label, Sub)
/// before accepting the fresh offer, so the ghost leg is evicted instead of
/// lingering until ICE expiry. Without that eviction the stats poll below
/// would report 2 subscribers until expiry reaps the dead one.
#[test]
fn a_dropped_subscriber_rejoins_without_ghost_peers() {
    struct EvictingDirect {
        handle: MediaHandle,
        label: String,
    }

    impl Signaller for EvictingDirect {
        fn offer(
            &self,
            sdp: serde_json::Value,
            wanted: &[String],
            _video_kinds: &[VideoKind],
        ) -> Result<serde_json::Value, String> {
            self.handle.drop_role(&self.label, Role::Sub);
            let offer: SdpOffer = serde_json::from_value(sdp).map_err(|e| e.to_string())?;
            let answer = self.handle.accept_blocking(
                offer,
                Role::Sub,
                self.label.clone(),
                wanted.to_vec(),
            )?;
            serde_json::to_value(answer).map_err(|e| e.to_string())
        }
    }

    let (handle, _addr) = spawn_sfu();
    let mut publisher = Publisher::connect(&handle, "cam0");
    let signaller = EvictingDirect {
        handle: handle.clone(),
        label: "sub0".to_string(),
    };
    let wanted = vec!["cam0".to_string()];
    let subscriber = Subscriber::connect(&wanted, &signaller).expect("session up");
    let mut pipeline = Pipeline::new(subscriber, 48_000, 1, 1.0).expect("pipeline");
    let source = SyntheticSource::new(96, 64, 30, 0x13);
    let picture = source.frame_at(0);

    let drive_until_pictures = |pipeline: &mut Pipeline,
                                publisher: &mut Publisher,
                                target: u64,
                                budget: Duration|
     -> u64 {
        let until = Instant::now() + budget;
        while Instant::now() < until {
            publisher.send_picture(&picture);
            publisher.pump();
            let _ = pipeline.step(Duration::from_millis(2));
            let pics = pipeline.stats().slots[0].pictures;
            if pics >= target {
                return pics;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        pipeline.stats().slots[0].pictures
    };

    // First session: media flows.
    let first = drive_until_pictures(&mut pipeline, &mut publisher, 3, Duration::from_secs(10));
    assert!(first >= 3, "the first session never decoded (got {first})");
    // The stats snapshot is refreshed by the media thread; poll briefly
    // instead of asserting the instant accept returns.
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && handle.stats().subscribers != 1 {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(handle.stats().subscribers, 1, "one subscriber leg expected");

    // Drop the transport (the Tier-2 trigger in production: pipeline dead).
    drop(pipeline);

    // Rejoin with the same label through the evicting signaller.
    let subscriber2 = Subscriber::connect(&wanted, &signaller).expect("rejoin session up");
    let mut pipeline2 = Pipeline::new(subscriber2, 48_000, 1, 1.0).expect("pipeline2");
    let second = drive_until_pictures(&mut pipeline2, &mut publisher, 3, Duration::from_secs(10));
    assert!(
        second >= 3,
        "media never resumed after rejoin (got {second} pictures)"
    );

    // No ghost leg: exactly one subscriber session for the label survives.
    let until = Instant::now() + Duration::from_secs(5);
    let mut subs = handle.stats().subscribers;
    while Instant::now() < until && subs != 1 {
        std::thread::sleep(Duration::from_millis(20));
        subs = handle.stats().subscribers;
    }
    assert_eq!(
        subs, 1,
        "ghost subscriber legs linger after rejoin (stats.subscribers={subs})"
    );
    assert_eq!(
        handle.stats().publishers,
        1,
        "the publisher leg must be untouched by the subscriber rejoin"
    );
}
