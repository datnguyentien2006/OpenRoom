//! The screen send path against the **real** SFU over loopback UDP.
//!
//! `send_video.rs` covers the camera's two simulcast layers. A screen share is
//! a different stream on the publisher: a single encode with no rid
//! ([`Sender::write_screen`]) and its own RTCP keyframe seam (the screen m-line's
//! mask, not a camera layer bit). This drives the product's `[Camera, Screen]`
//! offer into the real SFU, writes real screen access units, and asserts the
//! counters the meeting reads and that a keyframe request on the screen m-line
//! reaches the publisher's screen mask.
//!
//! It also pins the refusal half: a camera-only session offered no screen
//! m-line, so a screen write must be counted as dropped, not silently sent.

use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use openroom_client_media::capture::Capture;
use openroom_client_media::decode::{OpenH264, VideoDecoder};
use openroom_client_media::encode::{OpenH264Encoder, VideoEncoder};
use openroom_client_media::publish::Sender;
use openroom_client_media::session::{Event, Kind, Signaller, Subscriber, VideoKind};
use openroom_client_media::synthetic_send::CounterSource;
use openroom_media::sfu::SdpOffer;
use openroom_media::{Config, MediaHandle, Role};

fn spawn_sfu() -> MediaHandle {
    let probe = UdpSocket::bind("127.0.0.1:0").expect("probe bind");
    let addr = probe.local_addr().expect("probe addr");
    drop(probe);
    openroom_media::spawn(
        addr,
        addr.port(),
        Config {
            top_h: 0,
            rank_period: Duration::from_secs(3600),
            ..Config::default()
        },
    )
    .expect("spawn the media thread")
}

/// The client's signaller, pointed straight at the media thread, as in
/// `send_video.rs`.
struct Direct {
    handle: MediaHandle,
    label: String,
    role: Role,
}

impl Signaller for Direct {
    fn offer(
        &self,
        sdp: serde_json::Value,
        wanted: &[String],
        video_kinds: &[VideoKind],
    ) -> Result<serde_json::Value, String> {
        let offer: SdpOffer = serde_json::from_value(sdp).map_err(|e| e.to_string())?;
        let wanted = if self.role == Role::Sub {
            wanted.to_vec()
        } else {
            Vec::new()
        };
        // The tags are how the SFU binds the screen m-lines, both for a
        // subscriber's routes and for a publisher's own camera/screen split;
        // an empty list would treat every video m-line as the camera. The
        // media plane keeps its own copy of the enum, so map at this seam the
        // way `openroom-http` does.
        let kinds: Vec<openroom_media::VideoKind> = video_kinds
            .iter()
            .map(|k| match k {
                VideoKind::Camera => openroom_media::VideoKind::Camera,
                VideoKind::Screen => openroom_media::VideoKind::Screen,
            })
            .collect();
        let answer = self.handle.accept_blocking_kinds(
            offer,
            self.role,
            self.label.clone(),
            wanted,
            kinds,
        )?;
        serde_json::to_value(answer).map_err(|e| e.to_string())
    }
}

fn connect_both(sender: &mut Sender, subscriber: &mut Subscriber) {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && !(sender.is_connected() && subscriber.is_connected()) {
        assert!(
            sender.pump(Duration::from_millis(2)).alive,
            "the publisher session died while connecting"
        );
        assert!(
            subscriber.pump(Duration::from_millis(2)).alive,
            "the subscriber session died while connecting"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(sender.is_connected(), "the publisher never connected");
    assert!(subscriber.is_connected(), "the subscriber never connected");
}

#[test]
fn the_screen_send_path_writes_access_units_and_a_keyframe_request_reaches_its_mask() {
    let handle = spawn_sfu();
    // The screen is the presenter slot: until the room authorizes this
    // publisher, the SFU drops its screen and never asks it for a keyframe.
    handle.set_screen_sharing("talker", true);

    let camera_pli = Arc::new(AtomicU64::new(0));
    let screen_pli = Arc::new(AtomicU64::new(0));
    let mut sender = Sender::connect_with_video_and_screen(
        &Direct {
            handle: handle.clone(),
            label: "talker".to_string(),
            role: Role::Pub,
        },
        Some(Arc::clone(&camera_pli)),
        Arc::clone(&screen_pli),
    )
    .expect("publisher session up");
    assert!(sender.has_video(), "the publisher offered no camera m-line");
    assert!(
        sender.has_screen(),
        "the publisher offered no screen m-line"
    );

    let mut subscriber = Subscriber::connect_with_screen(
        &["talker".to_string()],
        &Direct {
            handle: handle.clone(),
            label: "listener".to_string(),
            role: Role::Sub,
        },
    )
    .expect("subscriber session up");
    connect_both(&mut sender, &mut subscriber);

    let mut source = CounterSource::new(640, 360, 30, 0x5eed);
    let mut encoder =
        OpenH264Encoder::screen_encoder(640, 360, 30, 1_500_000).expect("screen encoder");
    let mut decoder = OpenH264::new().expect("H.264 decoder");
    let start = Instant::now();
    let mut rtp_ms = 0u64;
    let mut next_frame = Instant::now();
    let mut first = true;
    let mut decoded = 0u32;
    let mut asked = false;

    // Drive the real send path: encode a screen picture, write it as one
    // access unit with no rid, pump both sessions, and decode what the
    // subscriber received. Once a picture lands, ask the publisher for a
    // fresh screen keyframe the way a receiver that lost its reference would;
    // the SFU relays it onto the publisher's screen m-line, which must set
    // the publisher's screen mask.
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        if Instant::now() >= next_frame {
            if let Some(frame) = source.frame(start.elapsed()) {
                // The opening picture is forced so the route's keyframe gate
                // clears on the first access unit; after that the rate
                // controller decides.
                let force = std::mem::take(&mut first);
                if let Some(au) = encoder.encode(&frame, force).expect("encode") {
                    rtp_ms += 33;
                    let _ = sender.write_screen(&au.bytes, rtp_ms);
                }
            }
            next_frame += Duration::from_millis(33);
        }
        let _ = sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            let Event::Media(m) = event else { continue };
            if m.kind != Kind::Video {
                continue;
            }
            if let Ok(Some(picture)) = decoder.decode(&m.data) {
                assert_eq!(
                    (picture.width, picture.height),
                    (640, 360),
                    "the decoded screen picture is not the encoded size"
                );
                decoded += 1;
            }
        }
        // The route is up and a picture landed: no receiver needs a keyframe
        // for the first frame, but this is exactly the request a frozen one
        // sends, and it is the seam under test.
        if !asked && decoded > 0 {
            subscriber
                .request_keyframe(1)
                .expect("ask the screen for a keyframe");
            asked = true;
        }
        // Both halves proven: a picture reached a peer, and a keyframe request
        // reached the screen mask.
        if decoded > 0 && asked && screen_pli.load(Ordering::Acquire) & 1 != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let stats = sender.stats();
    assert!(
        decoded > 0,
        "the subscriber decoded no screen picture (wrote {} screen access units)",
        stats.screen_packets
    );
    assert!(
        stats.screen_packets > 0,
        "the sender put no screen access unit on the wire"
    );
    assert!(
        stats.screen_bytes > 0,
        "the screen access units carried no bytes"
    );
    assert_eq!(
        stats.screen_dropped, 0,
        "the sender dropped {} screen access units after connecting",
        stats.screen_dropped
    );
    assert!(
        screen_pli.load(Ordering::Acquire) & 1 != 0,
        "no keyframe request reached the publisher's screen mask"
    );
    assert!(
        stats.screen_keyframe_requests > 0,
        "the sender counted no screen keyframe request"
    );
}

#[test]
fn a_camera_only_session_refuses_screen_access_units() {
    // The other half of `write_screen`: a session offered without a screen
    // m-line must refuse and count, never silently succeed.
    let handle = spawn_sfu();
    let pli = Arc::new(AtomicU64::new(0));
    let mut sender = Sender::connect_with_video(
        &Direct {
            handle: handle.clone(),
            label: "camera".to_string(),
            role: Role::Pub,
        },
        Arc::clone(&pli),
    )
    .expect("publisher session up");
    assert!(sender.has_video(), "the publisher offered no camera m-line");
    assert!(
        !sender.has_screen(),
        "a camera-only session claimed a screen m-line"
    );
    let mut subscriber = Subscriber::connect(
        &["camera".to_string()],
        &Direct {
            handle: handle.clone(),
            label: "viewer".to_string(),
            role: Role::Sub,
        },
    )
    .expect("subscriber session up");
    connect_both(&mut sender, &mut subscriber);

    assert!(
        !sender.write_screen(&[0x00, 0x00, 0x00, 0x01], 0),
        "a camera-only session wrote a screen access unit"
    );
    let stats = sender.stats();
    assert_eq!(stats.screen_packets, 0);
    assert_eq!(stats.screen_bytes, 0);
    assert_eq!(
        stats.screen_dropped, 1,
        "the refused screen write was not counted"
    );
}
