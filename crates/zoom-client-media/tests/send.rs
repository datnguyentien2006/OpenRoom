//! The audio send path against the **real** SFU over loopback UDP.
//!
//! Nothing here is mocked at the media layer: `zoom_media::spawn` runs the
//! product SFU, [`Sender`] offers its `sendonly` audio m-line through a real
//! `accept_blocking`, a real [`SendPath`] frames a real (synthetic) microphone,
//! the codec is the product's Opus encoder, and the assertions are about what a
//! real [`Subscriber`] decoded. That is the Step 3 path end to end — capture →
//! mute → AEC → Opus → RTP → the SFU → RTP → decode — with no device, no
//! browser, and no test double in the middle.
//!
//! What it cannot prove: that a *browser* receives it. That is the smoke gate
//! (`scripts/e2e.ps1 -Native`) and the operator's ear round; this test proves
//! the native half is correct so a failure there is a browser or harness fault.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use zoom_client_media::aec::NoCanceller;
use zoom_client_media::audio::{
    AudioDecoder, EncodeConfig, OPUS_RATE, OpusPure, OpusPureEncoder, Pcm,
};
use zoom_client_media::mic::MicPolicy;
use zoom_client_media::playback::AudioCapture;
use zoom_client_media::publish::Sender;
use zoom_client_media::send::SendPath;
use zoom_client_media::session::{Event, Kind, Signaller, Subscriber};
use zoom_client_media::synthetic_send::ToneCapture;
use zoom_media::sfu::SdpOffer;
use zoom_media::{Config, MediaHandle, Role};

// ---------------------------------------------------------------------------
// The SFU
// ---------------------------------------------------------------------------

fn spawn_sfu() -> MediaHandle {
    let probe = UdpSocket::bind("127.0.0.1:0").expect("probe bind");
    let addr = probe.local_addr().expect("probe addr");
    drop(probe);
    zoom_media::spawn(
        addr,
        addr.port(),
        Config {
            // The layer policy is about video; keep the ranker out of the way.
            top_h: 0,
            rank_period: Duration::from_secs(3600),
            ..Config::default()
        },
    )
    .expect("spawn the media thread")
}

/// The client's signaller, pointed straight at the media thread. The role is the
/// only difference between publishing and subscribing here; the app's HTTP
/// signaller makes the same distinction with `OfferBody::kind`.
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

/// Drive the sender and the subscriber until both have connected, or fail.
fn connect_both(sender: &mut Sender, subscriber: &mut Subscriber) {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && !(sender.is_connected() && subscriber.is_connected()) {
        let pump = sender.pump(Duration::from_millis(2));
        assert!(pump.alive, "the sender session died while connecting");
        let pump = subscriber.pump(Duration::from_millis(2));
        assert!(pump.alive, "the subscriber session died while connecting");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(sender.is_connected(), "the sender never connected");
    assert!(subscriber.is_connected(), "the subscriber never connected");
}

/// A capture that yields only the audio real time has produced, the way a sound
/// card does. [`ToneCapture`] can generate instantly; a live device cannot, and
/// the mute assertions below are about a *live* sender — a source that can be
/// drained a second at a time would flood the socket with a backlog the SFU then
/// relays after the mute, which is a test artefact and not the product's
/// behaviour.
struct Live {
    inner: ToneCapture,
    /// Unread seconds of audio, in samples.
    budget: f64,
    last: Instant,
}

impl Live {
    fn new(inner: ToneCapture) -> Self {
        Self {
            inner,
            budget: 0.0,
            last: Instant::now(),
        }
    }
}

impl AudioCapture for Live {
    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.budget += elapsed * self.inner.sample_rate() as f64 * self.inner.channels() as f64;
        let n = (self.budget as usize).min(out.len());
        if n == 0 {
            return 0;
        }
        let got = self.inner.read(&mut out[..n]);
        self.budget -= got as f64;
        got
    }

    fn level(&self) -> f32 {
        self.inner.level()
    }
}

fn pipeline() -> SendPath {
    SendPath::new(
        Box::new(Live::new(ToneCapture::a440())),
        Box::new(OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder")),
        Box::new(NoCanceller),
        MicPolicy::new(),
    )
    .expect("pipeline")
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[test]
fn a_native_sender_publishes_a_tone_the_native_subscriber_decodes() {
    let handle = spawn_sfu();
    let mut sender = Sender::connect(&Direct {
        handle: handle.clone(),
        label: "talker".to_string(),
        role: Role::Pub,
    })
    .expect("publisher session up");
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

    let mut pipeline = pipeline();
    let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
    let mut pcm = Pcm::new(OPUS_RATE, 1);

    let mut decoded: Vec<f32> = Vec::new();
    let mut seqs: Vec<u64> = Vec::new();
    let mut noncontiguous = 0usize;
    let want = OPUS_RATE as usize / 5; // 200 ms
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until && decoded.len() < want {
        pipeline.pump(&mut sender);
        sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            let Event::Media(m) = event else { continue };
            if m.kind != Kind::Audio {
                continue;
            }
            seqs.push(m.seq);
            if !m.contiguous {
                noncontiguous += 1;
            }
            if let Ok(frames) = decoder.decode(&m.data, &mut pcm) {
                decoded.extend_from_slice(&pcm.samples[..frames]);
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }

    assert!(!decoded.is_empty(), "no audio reached the subscriber");
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "audio arrived out of order: {seqs:?}"
    );
    assert!(
        (noncontiguous as f64) / (seqs.len() as f64) < 0.2,
        "a concealment storm on loopback: {noncontiguous} of {} packets gapped",
        seqs.len()
    );

    // The pitch survived the codec and the relay. Sample equality would not
    // (Opus is lossy and delays by its lookahead); crossings fail a decoder that
    // returned silence or the wrong mode.
    let seconds = decoded.len() as f32 / OPUS_RATE as f32;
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
    assert!(rms > 0.05, "decoded audio is near-silent: rms {rms}");

    // And the sender's own accounting agrees: packets went out, and none were
    // dropped on the way in.
    let stats = sender.stats();
    assert!(
        stats.audio_packets > 0,
        "the sender put nothing on the wire"
    );
    assert_eq!(
        stats.audio_dropped, 0,
        "the sender dropped {} packets after connecting",
        stats.audio_dropped
    );
    assert!(pipeline.stats().sent > 0);
    assert_eq!(pipeline.stats().encode_errors, 0);
    assert_eq!(pipeline.canceller_name(), "headset-only");
}

#[test]
fn a_muted_native_sender_stops_the_sfu_forwarding_audio() {
    let handle = spawn_sfu();
    let mut sender = Sender::connect(&Direct {
        handle: handle.clone(),
        label: "mutee".to_string(),
        role: Role::Pub,
    })
    .expect("publisher session up");
    let mut subscriber = Subscriber::connect(
        &["mutee".to_string()],
        &Direct {
            handle: handle.clone(),
            label: "audience".to_string(),
            role: Role::Sub,
        },
    )
    .expect("subscriber session up");
    connect_both(&mut sender, &mut subscriber);

    let mut pipeline = pipeline();
    let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
    let mut pcm = Pcm::new(OPUS_RATE, 1);

    // Unmuted first: prove audio is flowing at all.
    let mut heard = 0usize;
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && heard == 0 {
        pipeline.pump(&mut sender);
        sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            if let Event::Media(m) = event
                && m.kind == Kind::Audio
            {
                heard += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(heard > 0, "nothing reached the subscriber before the mute");

    // Mute: the pipeline stops writing, so the SFU has nothing to forward. Drain
    // what was already in flight, then assert nothing new arrives.
    pipeline.mic_mut().set_self_muted(true);
    let drain_until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < drain_until {
        sender.pump(Duration::from_millis(2));
        let _ = subscriber.pump(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(2));
    }

    let mut during_mute = 0usize;
    let mute_until = Instant::now() + Duration::from_millis(700);
    while Instant::now() < mute_until {
        pipeline.pump(&mut sender);
        sender.pump(Duration::from_millis(2));
        for event in subscriber.pump(Duration::from_millis(2)).events {
            if let Event::Media(m) = event
                && m.kind == Kind::Audio
                && decoder.decode(&m.data, &mut pcm).is_ok()
            {
                during_mute += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        during_mute, 0,
        "a muted sender's audio still reached the subscriber"
    );
    assert!(
        pipeline.stats().muted > 0,
        "the pipeline never saw a muted frame"
    );
}
