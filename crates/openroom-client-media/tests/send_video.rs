//! The video send path against the **real** SFU over loopback UDP.
//!
//! Nothing here is mocked at the media layer: `openroom_media::spawn` runs the
//! product SFU, [`Sender`] offers a `sendonly` video m-line with two simulcast
//! layers, a real [`Simulcast`] encodes the product's own H.264, the RIDs the
//! SFU's layer policy parses carry the access units, and the assertions are
//! about what a real [`Subscriber`] decoded after the SFU chose a layer.
//!
//! That is the Step 4 native half end to end — camera frame → scale → H.264
//! (`q`/`h`) → RTP with rid → the SFU's layer gate → RTP → H.264 decode — with
//! no device and no browser. The browser half is the `-Native` gate.
//!
//! What it proves that `send.rs` cannot: the SFU forwards each layer, a layer
//! switch is gated on a keyframe, and the keyframe is produced because a PLI
//! reached the publisher's shared mask (the same seam the meeting uses), not
//! because the test encoded an IDR by hand.

use std::future::Future;
use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use openroom_client_media::capture::Capture;
use openroom_client_media::decode::{OpenH264, VideoDecoder};
use openroom_client_media::frame::YuvFrame;
use openroom_client_media::publish::Sender;
use openroom_client_media::session::{Event, Kind, Signaller, Subscriber, VideoKind};
use openroom_client_media::simulcast::{KeyframeDebounce, Simulcast, VideoConfig};
use openroom_client_media::synthetic_send::CounterSource;
use openroom_media::sfu::{Layer as SfuLayer, SdpOffer};
use openroom_media::{Config, MediaHandle, Role};

// ---------------------------------------------------------------------------
// The SFU and the signaller, the same harness `send.rs` uses
// ---------------------------------------------------------------------------

fn spawn_sfu() -> MediaHandle {
    let probe = UdpSocket::bind("127.0.0.1:0").expect("probe bind");
    let addr = probe.local_addr().expect("probe addr");
    drop(probe);
    openroom_media::spawn(
        addr,
        addr.port(),
        Config {
            // The layer policy is the point here. `top_h: 0` keeps the ranker
            // from promoting this subscriber on its own, so the low layer is the
            // default and the test's explicit switch to `h` is the only one.
            top_h: 0,
            rank_period: Duration::from_secs(3600),
            ..Config::default()
        },
    )
    .expect("spawn the media thread")
}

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
        _video_kinds: &[VideoKind],
    ) -> Result<serde_json::Value, String> {
        let offer: SdpOffer = serde_json::from_value(sdp).map_err(|e| e.to_string())?;
        let wanted = if self.role == Role::Sub {
            wanted.to_vec()
        } else {
            Vec::new()
        };
        let answer = self
            .handle
            .accept_blocking(offer, self.role, self.label.clone(), wanted)?;
        serde_json::to_value(answer).map_err(|e| e.to_string())
    }
}

/// Poll a future without a runtime. The only future this test drives is
/// `MediaHandle::force_layer`, which awaits a oneshot the media thread completes;
/// a no-op waker plus a short sleep is enough and keeps this test off tokio.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    let mut future = Box::pin(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Drive both sessions until both have connected.
fn connect_both(sender: &mut Sender, subscriber: &mut Subscriber) {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && !(sender.is_connected() && subscriber.is_connected()) {
        assert!(
            sender.pump(Duration::from_millis(2)).alive,
            "the sender session died while connecting"
        );
        assert!(
            subscriber.pump(Duration::from_millis(2)).alive,
            "the subscriber session died while connecting"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(sender.is_connected(), "the sender never connected");
    assert!(subscriber.is_connected(), "the subscriber never connected");
}

/// A decoded picture and the layer the RTP said it came from.
struct Seen {
    rid: Option<String>,
    width: u32,
    height: u32,
    mean_luma: f64,
}

/// One encode-and-send step, mirroring the product's video thread: take the
/// shared keyframe mask, rate-limit it, encode both layers, and hand each access
/// unit to the session with the RID it belongs to.
struct Pump {
    simulcast: Simulcast,
    debounce: KeyframeDebounce,
    source: CounterSource,
    pli: Arc<AtomicU64>,
    rtp_ms: u64,
    pub keyframes: u64,
    pub frames: u64,
}

impl Pump {
    fn new(pli: Arc<AtomicU64>) -> Self {
        Self {
            // Ungoverned: this test's subject is the wire (RTP with a rid, the
            // SFU's layer gate, a PLI-driven keyframe). The encode-cost
            // governor is host-dependent — a debug build's `q` cost sits in its
            // dead band, so a shed `h` never comes back and the switch below
            // would never see an `h` keyframe — and the governor has its own
            // unit tests in `governor.rs`.
            simulcast: Simulcast::ungoverned(30, VideoConfig::default()).expect("simulcast"),
            debounce: KeyframeDebounce::new(),
            source: CounterSource::new(640, 360, 30, 0x5eed),
            pli,
            rtp_ms: 0,
            keyframes: 0,
            frames: 0,
        }
    }

    /// Encode one camera frame and write both layers, each with its RID.
    fn step(&mut self, sender: &mut Sender, elapsed: Duration) {
        let want = self.pli.swap(0, Ordering::AcqRel);
        let force = if want == 0 {
            0
        } else {
            self.debounce.admit(want, Instant::now())
        };
        let Some(frame) = self.source.frame(elapsed) else {
            return;
        };
        self.rtp_ms += 33;
        self.frames += 1;
        for send in self.simulcast.encode(&frame, force) {
            if send.encoded.keyframe {
                self.keyframes += 1;
            }
            let _ = sender.write_video(send.layer, &send.encoded.bytes, self.rtp_ms);
        }
    }
}

fn mean_luma(frame: &YuvFrame) -> f64 {
    frame.y.iter().map(|&b| f64::from(b)).sum::<f64>() / frame.y.len() as f64
}

/// Pump both sessions for `window`, decoding every video access unit the
/// subscriber receives into `seen`.
fn drive(
    sender: &mut Sender,
    subscriber: &mut Subscriber,
    pump: &mut Pump,
    decoder: &mut OpenH264,
    window: Duration,
    start: Instant,
    seen: &mut Vec<Seen>,
) {
    let until = Instant::now() + window;
    let mut next_frame = Instant::now();
    while Instant::now() < until {
        if Instant::now() >= next_frame {
            pump.step(sender, start.elapsed());
            next_frame += Duration::from_millis(33);
        }
        let _ = sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            let Event::Media(m) = event else { continue };
            if m.kind != Kind::Video {
                continue;
            }
            if let Ok(Some(frame)) = decoder.decode(&m.data) {
                seen.push(Seen {
                    rid: m.rid.clone(),
                    width: frame.width,
                    height: frame.height,
                    mean_luma: mean_luma(&frame),
                });
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[test]
fn a_native_publisher_sends_two_simulcast_layers_and_the_subscriber_decodes_both() {
    let handle = spawn_sfu();
    let pli = Arc::new(AtomicU64::new(0));
    let mut sender = Sender::connect_with_video(
        &Direct {
            handle: handle.clone(),
            label: "talker".to_string(),
            role: Role::Pub,
        },
        Arc::clone(&pli),
    )
    .expect("publisher session up");
    assert!(sender.has_video(), "the publisher offered no video m-line");
    let mut subscriber = Subscriber::connect(
        &["talker".to_string()],
        &Direct {
            handle: handle.clone(),
            label: "listener".to_string(),
            role: Role::Sub,
        },
    )
    .expect("subscriber session up");
    connect_both(&mut sender, &mut subscriber);

    let start = Instant::now();
    let mut pump = Pump::new(Arc::clone(&pli));
    let mut decoder = OpenH264::new().expect("H.264 decoder");

    // The SFU forwards the low layer by default. Give the first PLI (sent when
    // the subscriber connected) time to become a keyframe and the route to open,
    // then stop as soon as a 320x180 `q` picture decodes: a loaded host encodes
    // fewer frames per wall second, so a fixed 4 s window is a load-dependent
    // deadline rather than a property of the wire. The 15 s ceiling still fails
    // a route that never opens, and the luma assertion below is unchanged.
    let mut low: Vec<Seen> = Vec::new();
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until && !low.iter().any(|s| s.width == 320 && s.height == 180) {
        drive(
            &mut sender,
            &mut subscriber,
            &mut pump,
            &mut decoder,
            Duration::from_millis(250),
            start,
            &mut low,
        );
    }
    let q = low
        .iter()
        .find(|s| s.width == 320 && s.height == 180)
        .unwrap_or_else(|| {
            panic!(
                "no 320x180 `q` picture decoded; saw {:?}",
                low.iter()
                    .map(|s| (s.rid.clone(), s.width, s.height))
                    .collect::<Vec<_>>()
            )
        });
    assert!(
        q.mean_luma > 10.0 && q.mean_luma < 245.0,
        "the decoded q picture is black or blown out (mean luma {:.1})",
        q.mean_luma
    );

    // Promote the subscriber to `h`. The SFU gates the switch on a keyframe,
    // which it asks for with a PLI; the publisher's mask is the same seam the
    // meeting watches, so this also proves PLI → forced IDR end to end.
    let asked = Instant::now();
    let changed =
        block_on(handle.force_layer("listener", SfuLayer::High)).expect("force the high layer");
    assert!(changed >= 1, "the layer switch changed no route");

    let mut high = Vec::new();
    let mut switched_at = None;
    let until = Instant::now() + Duration::from_secs(4);
    while Instant::now() < until && switched_at.is_none() {
        let before = high.len();
        drive(
            &mut sender,
            &mut subscriber,
            &mut pump,
            &mut decoder,
            Duration::from_millis(150),
            start,
            &mut high,
        );
        if high[before..]
            .iter()
            .any(|s| s.width == 640 && s.height == 360)
        {
            switched_at = Some(asked.elapsed());
        }
    }
    let switch = switched_at.unwrap_or_else(|| {
        let s = handle.stats();
        panic!(
            "no 640x360 `h` picture after the switch; saw {:?}; \
             governor={:?} skipped={} plis={} sfu(kf_req={} switches={} \
             other_layer={} stalled={} no_rid={})",
            high.iter()
                .map(|s| (s.rid.clone(), s.width, s.height))
                .collect::<Vec<_>>(),
            pump.simulcast.stage(),
            pump.simulcast.skipped(),
            sender.stats().video_keyframe_requests,
            s.keyframe_requests,
            s.switches_total,
            s.skips.other_layer,
            s.skips.stalled,
            s.skips.no_rid,
        )
    });
    assert!(
        switch < Duration::from_secs(3),
        "the layer switch took {switch:?}"
    );

    // The switch was enabled by a keyframe the publisher produced *after* the
    // SFU asked for it — not by the test forcing an IDR by hand.
    let stats = sender.stats();
    assert!(
        stats.video_keyframe_requests > 0,
        "no PLI reached the publisher across the layer switch"
    );
    assert!(
        pump.keyframes > 0,
        "the publisher never produced a keyframe"
    );
    assert_eq!(
        stats.video_dropped, 0,
        "the sender dropped {} video access units after connecting",
        stats.video_dropped
    );
    assert!(
        stats.video_packets > 0,
        "the sender put no video on the wire"
    );
    assert_eq!(pump.simulcast.errors(), 0, "the encoder refused frames");

    // And the SFU's own accounting agrees a keyframe was relayed upstream.
    // `handle.stats()` is a snapshot the media thread refreshes on a 500 ms
    // cadence (`sfu.rs`), so the read can still be the snapshot taken before
    // `force_layer`'s PLI — the switch is on the wire before the counter is
    // published. Wait for the next refresh rather than asserting on a value the
    // PLI predates; a genuine zero still fails after the deadline.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut sfu = handle.stats();
    while sfu.keyframe_requests == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        sfu = handle.stats();
    }
    assert!(
        sfu.keyframe_requests > 0,
        "the SFU issued no keyframe request across the switch"
    );
}

#[test]
fn stopping_video_stops_the_packets_and_resuming_opens_a_fresh_keyframe() {
    // The camera-off half at the media level: with the publisher writing
    // nothing, the subscriber receives nothing; the first frame after resume is
    // a keyframe (the encoder starts a fresh reference chain), so a receiver
    // never waits on a delta it cannot decode.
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

    let start = Instant::now();
    let mut pump = Pump::new(Arc::clone(&pli));
    let mut decoder = OpenH264::new().expect("H.264 decoder");

    // A deadline, not a fixed window: the assertion is "video flowed", and a
    // loaded machine must not turn a slow start into a failure. It stops as
    // soon as one picture decodes, so a healthy run costs what it did before.
    let mut seen = Vec::new();
    let first_deadline = Instant::now() + Duration::from_secs(15);
    while seen.is_empty() && Instant::now() < first_deadline {
        drive(
            &mut sender,
            &mut subscriber,
            &mut pump,
            &mut decoder,
            Duration::from_millis(250),
            start,
            &mut seen,
        );
    }
    assert!(
        !seen.is_empty(),
        "no video was decoded before the camera-off"
    );

    // Camera off: no encodes and no writes, only the session's own pumping so
    // ICE consent and RTCP keep flowing.
    //
    // Two assertions, and the deterministic one is on the publisher: while off
    // it writes **nothing**. The subscriber side is a *quiescence* test instead
    // of a fixed-window count, because the RTP and SFU layers keep their own
    // queues and the datagrams accepted before the toggle keep draining after
    // it — a count over a fixed window measures those queues, not the
    // publisher. Drain to silence, then require the silence to hold.
    let packets_at_off = sender.stats().video_packets;
    let off_at = Instant::now();
    let mut last_video = off_at;
    // The same 3 s window was the other load-sensitive deadline: the queues
    // drain slower on a busy machine. The assertion below still requires the
    // silence, this only gives it time to arrive.
    while off_at.elapsed() < Duration::from_secs(15) {
        let _ = sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            if let Event::Media(m) = event
                && m.kind == Kind::Video
            {
                last_video = Instant::now();
            }
        }
        if last_video.elapsed() >= Duration::from_millis(400) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        last_video.elapsed() >= Duration::from_millis(300),
        "the subscriber never went quiet after the camera-off"
    );
    assert_eq!(
        sender.stats().video_packets,
        packets_at_off,
        "the publisher wrote video packets while the camera was off"
    );

    // And the silence holds: no picture arrives once the queues have drained.
    // Wait (bounded) for half a second with no video event at all instead of
    // counting a fixed slice: an isolated late retransmit resets the quiet
    // clock, while a camera-off that keeps leaking packets never reaches
    // 500 ms of silence inside the bound. The publisher-side assertion above
    // is deterministic; this re-checks it across the quiet hold.
    let quiet_at = Instant::now();
    while last_video.elapsed() < Duration::from_millis(500)
        && quiet_at.elapsed() < Duration::from_secs(5)
    {
        let _ = sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            if let Event::Media(m) = event
                && m.kind == Kind::Video
            {
                last_video = Instant::now();
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        last_video.elapsed() >= Duration::from_millis(500),
        "camera-off kept forwarding video: a packet landed {:?} ago after 5 s",
        last_video.elapsed()
    );
    assert_eq!(
        sender.stats().video_packets,
        packets_at_off,
        "the publisher wrote video packets while the camera was off (quiet window)"
    );

    // Camera on: a fresh frame and a fresh keyframe. The first decoded picture
    // after the gap must be an IDR the decoder can start from.
    let kf_before = pump.keyframes;
    let resumed = Instant::now();
    let mut after = Vec::new();
    let mut first_after = None;
    while resumed.elapsed() < Duration::from_secs(15) && first_after.is_none() {
        pump.step(&mut sender, start.elapsed());
        let _ = sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            let Event::Media(m) = event else { continue };
            if m.kind != Kind::Video {
                continue;
            }
            if let Ok(Some(frame)) = decoder.decode(&m.data) {
                if first_after.is_none() {
                    first_after = Some((frame.width, frame.height));
                }
                after.push((frame.width, frame.height));
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        first_after.is_some(),
        "video did not resume after the camera-on"
    );
    assert!(!after.is_empty());

    let stats = sender.stats();
    assert!(stats.video_packets > 0);
    // A keyframe was produced in the resumed run: the encoder was not left on a
    // reference chain whose earlier picture the receiver never got.
    assert!(
        pump.keyframes > kf_before,
        "no keyframe was produced after the camera resumed"
    );
}
