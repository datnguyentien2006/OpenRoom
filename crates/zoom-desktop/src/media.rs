//! The meeting's media thread: subscribe, decode, mix — and publish what it did.
//!
//! This is the app-side half of M2's "one unit". It owns a thread that runs the
//! whole receive pipeline ([`zoom_client_media::pipeline::Pipeline`]) against a
//! real room, and it is driven exactly as the rest of the app is: commands in
//! over a channel, events out over a channel that iced streams into the message
//! queue, frames published through a shared buffer rather than as messages
//! (25 tiles at 30 fps is 750 messages a second the UI does not need). The
//! meeting screen reads the shared frames on its own frame clock and the stats
//! snapshot whenever one arrives, so a stalled socket can never stall a frame.
//!
//! Three things are deliberate, and they mirror [`crate::net`]:
//!
//! - **No async runtime.** The thread blocks on a socket with a timeout; the
//!   only future in the app is the channel that wakes iced (ADR-0023).
//! - **Failure is a value.** A room the client cannot subscribe to, a base URL
//!   the transport refuses, an empty roster — each becomes [`Event::Failed`]
//!   with a sentence, shown to the user, rather than a panic on a worker thread.
//! - **The thread exits when the meeting does.** Dropping the [`Handle`] closes
//!   the command channel and the loop returns; there is no "stop" message to
//!   forget, though [`Command::Stop`] exists so a leave is immediate rather than
//!   at the next pump.
//!
//! The layer policy is *this thread's* job, not the screen's: the governor needs
//! the measured CPU and the decoders, both of which live here. The screen sets a
//! tile's priority and reads the policy's decision back out of the snapshot.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::futures::Stream;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};

use zoom_client_core::http::{Api, OfferKind, TcpTransport};
use zoom_client_core::secret::Secret;
use zoom_client_media::frame::YuvFrame;
use zoom_client_media::jitter::JitterConfig;
use zoom_client_media::pipeline::{Pipeline, Stats};
use zoom_client_media::playback::{NullDevice, Playback};
use zoom_client_media::policy::Priority;
use zoom_client_media::seat::Seat;
use zoom_client_media::session::{Signaller, Subscriber};

/// The mixer's rate and width on a machine with no device: what every Opus
/// stream decodes to and what the null sink accepts. With the `audio-device`
/// feature [`open_playback`] returns the real speaker instead, and the mixer
/// takes the device's own rate and width — resampling once, on the way in.
const MIX_RATE: u32 = 48_000;
const MIX_CHANNELS: u16 = 2;

/// The decode budget the governor holds this thread to, in cores (M2's
/// default). It is the pipeline's own CPU, not the process's (ADR-0027).
const BUDGET_CORES: f32 = 1.0;

/// The budget, overridable for a measurement run with `ZR_BUDGET_CORES`. The
/// product uses [`BUDGET_CORES`]; a harness that needs the governor to squeeze
/// on a host whose load would never reach the band can shrink the budget and
/// watch it step.
fn budget_cores() -> f32 {
    std::env::var("ZR_BUDGET_CORES")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|c| *c > 0.0 && c.is_finite())
        .unwrap_or(BUDGET_CORES)
}

/// The pinned decision level for a measurement run, from `ZR_GOVERNOR_PIN`.
///
/// `None` is the product: the governor follows the load. `Some(2)` holds the
/// table's `Visible → Throttle` row so a forced-Throttle run can be measured
/// without needing a host that actually overruns its budget.
fn governor_pin() -> Option<u8> {
    std::env::var("ZR_GOVERNOR_PIN").ok()?.parse().ok()
}

/// The jitter-buffer policy, overridable for a measurement run with
/// `ZR_AUDIO_JITTER`.
///
/// The product default is the mean-based adaptive target. The sweep's
/// alternative holds the observed p95 plus a margin:
///
/// - `mean` (or unset) — [`JitterConfig::lan`] unchanged.
/// - `p95` — the p95 floor with the default [`JitterConfig::p95_margin_frames`].
/// - `p95:<ms>` — the p95 floor with this margin in milliseconds.
///
/// Anything unrecognised falls back to the product default rather than failing a
/// meeting on a typo.
fn jitter_config() -> JitterConfig {
    let mut cfg = JitterConfig::lan();
    let Ok(raw) = std::env::var("ZR_AUDIO_JITTER") else {
        return cfg;
    };
    let raw = raw.trim();
    if raw == "mean" || raw.is_empty() {
        return cfg;
    }
    if let Some(rest) = raw.strip_prefix("p95") {
        let margin = rest
            .strip_prefix(':')
            .and_then(|ms| ms.trim().parse::<f64>().ok())
            .filter(|ms| *ms >= 0.0 && ms.is_finite())
            .map(|ms| (ms / 1000.0 * f64::from(zoom_client_media::jitter::RATE)).round() as usize)
            .unwrap_or(cfg.p95_margin_frames);
        cfg = cfg.with_p95_floor(margin);
    }
    cfg
}

/// The device-side lead, overridable for the ring-depth experiment with
/// `ZR_AUDIO_LEAD_MS`. The product default is the pacer's 80 ms; the value is
/// clamped by `Pipeline::with_lead_ms` to the legal 40–160 ms range.
fn lead_override_ms() -> Option<u64> {
    std::env::var("ZR_AUDIO_LEAD_MS").ok()?.parse().ok()
}

/// How long between stats snapshots. Half a second is a UI cadence, not a
/// measurement one: the probe measures per frame, the screen only has to look
/// alive.
const SNAPSHOT_EVERY: Duration = Duration::from_millis(500);

/// How long the loop blocks on the socket before checking its commands. Short
/// enough that a leave is prompt, long enough that an idle meeting is not a
/// spin.
const PUMP_WAIT: Duration = Duration::from_millis(20);

/// How often the process's CPU is sampled for the governor.
const LOAD_INTERVAL: Duration = Duration::from_millis(500);

/// How often the audio path is summarised in the log. A defect that takes
/// minutes to become audible must leave a series of measurements, not one
/// snapshot at the end.
const AUDIO_LOG_EVERY: Duration = Duration::from_secs(60);

/// The base for live tiles' texture ids, so they can never collide with the
/// synthetic grid's (which counts from one).
const LIVE_ID_BASE: u64 = 1 << 40;

/// Where the newest decoded picture for each slot lives, shared with the UI.
///
/// `(generation, frame)`: the generation is what tells the renderer the picture
/// changed, exactly as the synthetic grid's frame index does, so one tile is not
/// re-uploaded when only its neighbour moved.
pub type Frames = Arc<Mutex<Vec<Option<(u64, Arc<YuvFrame>)>>>>;

/// Everything the thread needs to start: the deployment, the room, who we are.
pub struct Start {
    /// The deployment's base URL (`http://host:port`).
    pub base: String,
    pub room: String,
    /// This client's own participant id, so it does not subscribe to itself.
    pub me: String,
    pub token: Secret,
}

/// What the UI asks the media thread to do.
///
/// `Priority` and `Gain` are not constructed yet: the screen controls that would
/// send them — a focused tile for the speaker, a per-participant volume — arrive
/// with the speaker view and the device half (M3). They are handled in the loop
/// below and the governor and mixer already act on them, so the seam exists and
/// is exercised by the media crate's own tests.
#[derive(Clone, Debug)]
pub enum Command {
    /// Leave now rather than at the next pump.
    Stop,
    /// This tile's stream is (or is no longer) the one the user is looking at.
    #[allow(dead_code)]
    Priority { slot: usize, priority: Priority },
    /// This participant's level, `0.0` for mute.
    #[allow(dead_code)]
    Gain { slot: usize, gain: f32 },
}

/// What came back.
#[derive(Clone, Debug)]
pub enum Event {
    /// Everything the screen shows about the media, as one value.
    Snapshot(Box<Stats>),
    /// The meeting could not be joined to the media at all, or the session is
    /// over. Either way the sentence is for the user.
    Failed(String),
    /// The session ended cleanly (a leave, or the SFU dropped us).
    Ended,
}

/// A cheap, shareable handle to the media thread, in the shape of
/// [`crate::net::Handle`] so the two subscriptions are installed the same way.
#[derive(Clone)]
pub struct Handle {
    commands: Sender<Command>,
    events: Arc<Mutex<Option<UnboundedReceiver<Event>>>>,
    frames: Frames,
    id: u64,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("media::Handle").finish_non_exhaustive()
    }
}

impl std::hash::Hash for Handle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Handle {
    /// Start the media thread for `start`.
    ///
    /// This never fails: a thread that cannot reach the room reports
    /// [`Event::Failed`] and exits, and the meeting screen shows the sentence
    /// while the grid stays synthetic. A spawn failure is the only thing that
    /// panics, and it means the OS could not give us a thread at all.
    pub fn start(start: Start, slots: usize) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (command_tx, command_rx) = mpsc::channel::<Command>();
        let (event_tx, event_rx) = iced::futures::channel::mpsc::unbounded::<Event>();
        let frames: Frames = Arc::new(Mutex::new(vec![None; slots]));

        let thread_frames = Arc::clone(&frames);
        std::thread::Builder::new()
            .name("zr-media".into())
            .spawn(move || run(start, command_rx, event_tx, thread_frames))
            .expect("the media thread could not be started");

        Self {
            commands: command_tx,
            events: Arc::new(Mutex::new(Some(event_rx))),
            frames,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// The shared newest-frame-per-slot buffer. The UI clones this, not the
    /// frames inside it.
    pub fn frames(&self) -> Frames {
        Arc::clone(&self.frames)
    }

    pub fn send(&self, command: Command) {
        // A closed channel means the thread has exited, which a leave does on
        // purpose; a command after that is not an error.
        let _ = self.commands.send(command);
    }

    /// Take the event stream once, without iced. Same single-consumer rule as
    /// [`crate::net::Handle::take_events`].
    #[cfg(test)]
    pub(crate) fn take_events(&self) -> Option<UnboundedReceiver<Event>> {
        self.events.lock().expect("event receiver lock").take()
    }
}

/// The subscription the app installs while a meeting is open.
pub fn subscription(handle: &Handle) -> iced::Subscription<Event> {
    iced::Subscription::run_with(handle.clone(), listen)
}

fn listen(handle: &Handle) -> impl Stream<Item = Event> + use<> {
    crate::stream_once::take_or_spent(handle.events.lock().expect("event receiver lock").take())
}

/// The signaller the media thread uses: `zoom-client-core`'s typed HTTP client.
///
/// It lives in the app rather than in `zoom-client-media` because it is the
/// app's token and the app's transport policy: the media crate learns the SDP
/// through the `Signaller` seam and never reads the credential itself for the
/// offer (the room socket reads it once, in `seat`), and the offer is a blocking
/// call the UI thread must not make — so the app owns the client and hands the
/// media thread only the seam.
struct Http {
    api: Api<TcpTransport>,
    room: String,
    token: Secret,
    /// Any address on the server, for the local-candidate route. The HTTP port
    /// is enough — only the route matters, not the port.
    server: Option<SocketAddr>,
}

impl Signaller for Http {
    fn offer(
        &self,
        sdp: serde_json::Value,
        wanted: &[String],
    ) -> Result<serde_json::Value, String> {
        self.api
            .offer(&self.room, OfferKind::Sub, &sdp, Some(wanted), &self.token)
            .map_err(|e| e.to_string())
    }

    fn server(&self) -> Option<SocketAddr> {
        self.server
    }
}

fn run(start: Start, commands: Receiver<Command>, events: UnboundedSender<Event>, frames: Frames) {
    match run_inner(start, &commands, &events, &frames) {
        Ok(()) => {}
        Err(message) => {
            let _ = events.unbounded_send(Event::Failed(message));
        }
    }
    let _ = events.unbounded_send(Event::Ended);
}

fn run_inner(
    start: Start,
    commands: &Receiver<Command>,
    events: &UnboundedSender<Event>,
    frames: &Frames,
) -> Result<(), String> {
    // The token has exactly one owner: it moves into the signaller, which is the
    // only thing that puts it on the wire. A copy would be a second place to leak
    // from, which is why `Secret` is not `Clone`.
    let Start {
        base,
        room,
        me,
        token,
    } = start;

    let transport = TcpTransport::parse(&base).map_err(|e| e.to_string())?;
    let api = Api::new(transport);

    // The room socket is the seat: `POST /join` only minted a ticket, and until
    // this socket attaches the roster and every offer are refused with 403.
    // Held for the life of the meeting; dropping it leaves the room.
    let seat = Seat::open(&base, &room, &token).map_err(|e| e.to_string())?;

    let roster = api
        .roster(&room, &token)
        .map_err(|e| format!("cannot read the room's roster: {e}"))?;
    // Everyone but us, in roster order. The order is the contract: the SFU
    // answers one video m-line per name, in this order, and `slot` indexes it.
    let publishers: Vec<String> = roster
        .members
        .iter()
        .map(|m| m.participant_id.clone())
        .filter(|id| *id != me)
        .collect();
    if publishers.is_empty() {
        return Err("nobody else is in the room yet".to_string());
    }

    let signaller = Http {
        api,
        room,
        token,
        server: route(&base),
    };
    let subscriber = Subscriber::connect(&publishers, &signaller).map_err(|e| e.to_string())?;

    // "Record everything" (spec 2.3): off unless ZR_RECORD is set. When it is,
    // the taps write the four stages plus the received RTP payloads and an
    // offline reference decode, under ZR_RECORD_DIR (a git-ignored zr-ear/ path).
    let recorder = zoom_client_media::record::Recorder::from_env();
    if let Some(r) = &recorder {
        // The measurement exit path calls `process::exit`, which skips this
        // thread's tail; register the finalizer so the taps and the offline
        // reference are still written. A normal exit finalizes here anyway.
        zoom_client_media::record::install_exit_hook(r.clone());
        tracing::warn!(dir = %r.dir().display(), "record mode on (ZR_RECORD)");
    }

    // The speaker, or the null sink. Opening it *before* the pipeline is what
    // lets the mixer run at the device's own rate and width instead of
    // resampling the sum downstream.
    let mut playback = open_playback();
    let mix_rate = playback.sample_rate();
    let mix_channels = playback.channels();
    let mut pipeline = Pipeline::new(subscriber, mix_rate, mix_channels, budget_cores())
        .map_err(|e| e.to_string())?
        .with_jitter(jitter_config())
        .with_recorder(recorder.clone());
    if let Some(ms) = lead_override_ms() {
        tracing::warn!(
            lead_ms = ms,
            "device-side lead pinned by ZR_AUDIO_LEAD_MS (measurement)"
        );
        pipeline = pipeline.with_lead_ms(ms);
    }
    if let Some(pressure) = governor_pin() {
        tracing::warn!(pressure, "governor pinned by ZR_GOVERNOR_PIN (measurement)");
        pipeline.pin_governor(pressure);
    }

    // One slot per publisher, in offer order.
    if let Ok(mut f) = frames.lock() {
        f.clear();
        f.resize(publishers.len(), None);
    } else {
        return Err("the frame buffer was poisoned".to_string());
    }

    let mut generation: u64 = 0;
    let mut last_snapshot = Instant::now();
    let mut last_load = Instant::now();
    let mut last_audio_log = Instant::now();
    let mut last_cpu = thread_ticks();

    loop {
        match commands.try_recv() {
            Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => break,
            Ok(Command::Priority { slot, priority }) => pipeline.set_priority(slot, priority),
            Ok(Command::Gain { slot, gain }) => pipeline.set_gain(slot, gain),
            Err(mpsc::TryRecvError::Empty) => {}
        }

        // The seat is the membership. If the server closed the room socket —
        // the meeting ended, or a host removed this member — there is nobody
        // left to receive from and every later call would be refused, so the
        // meeting is over; the screen shows the session-ended notice.
        if !seat.is_alive() {
            break;
        }

        let step = pipeline.step(PUMP_WAIT);

        if !step.frames.is_empty()
            && let Ok(mut f) = frames.lock()
        {
            for (slot, frame) in step.frames {
                generation += 1;
                if let Some(cell) = f.get_mut(slot) {
                    *cell = Some((generation, frame));
                }
            }
        }

        // The audio clock. Producing a device block per loop pass is the M2
        // defect: a loop that decodes on every datagram runs several times
        // faster than real time, and everything it produces is delay. The pacer
        // answers "how many blocks are due", with the speaker's own backlog as
        // its ceiling; one `mix_block` pulls one block out of every
        // participant's jitter buffer, so the jitter buffer is the only place
        // audio waits and it waits a bounded time.
        let now = Instant::now();
        let due = pipeline.audio_due(now, playback.queued_frames());
        // The speaker's own health, alongside its backlog: device xruns (a
        // callback that starved), backend errors, and ring frames the producer
        // could not fit. Cheap atomic reads, so they are current for the
        // per-minute line rather than only at the snapshot.
        pipeline.observe_device(
            playback.underruns(),
            playback.errors(),
            playback.dropped_frames(),
        );
        for _ in 0..due {
            // The device tap fires at the submission point: `rec` is a cheap
            // clone so it does not borrow the pipeline across `mix_block`.
            let rec = pipeline.recorder();
            match pipeline.mix_block() {
                Ok(block) => {
                    playback.write(block);
                    if let Some(r) = &rec {
                        r.tap_device(block, playback.sample_rate(), playback.channels());
                    }
                }
                Err(e) => tracing::warn!(error = %e, "the mixer rejected a block"),
            }
        }

        if !step.alive {
            break;
        }

        if now.duration_since(last_audio_log) >= AUDIO_LOG_EVERY {
            last_audio_log = now;
            log_audio(&pipeline);
        }

        // The governor: this thread's own CPU, averaged over the interval, in
        // cores. Not the process's: the policy's budget is the *decode* budget
        // (ADR-0027), and on a host without a GPU the process's CPU is mostly
        // the rasteriser, which no decode decision can reduce. Feeding it the
        // process total made it throttle every tile to protect a cost it could
        // not touch (measured: 79 % of the window in llvmpipe, 14 % here).
        if now.duration_since(last_load) >= LOAD_INTERVAL {
            if let Some(ticks) = thread_ticks()
                && let Some(previous) = last_cpu
            {
                let dt = now.duration_since(last_load);
                if dt.as_secs_f32() > 0.0 {
                    // USER_HZ is 100 on every Linux this runs on; the constant is
                    // stated rather than read with a libc call this crate avoids.
                    let cores = (ticks.saturating_sub(previous)) as f32 / 100.0 / dt.as_secs_f32();
                    pipeline.observe_load(cores, dt);
                }
            }
            last_cpu = thread_ticks();
            last_load = now;
        }

        if now.duration_since(last_snapshot) >= SNAPSHOT_EVERY {
            last_snapshot = now;
            let stats = pipeline.stats();
            tracing::debug!(report = %stats.report, pressure = stats.pressure, "media snapshot");
            if events
                .unbounded_send(Event::Snapshot(Box::new(stats)))
                .is_err()
            {
                break;
            }
        }
    }

    if let Some(r) = &recorder {
        let s = r.finish();
        let dropped: u64 = s.stages.iter().map(|st| st.dropped_blocks).sum();
        let capped: u64 = s.stages.iter().map(|st| st.capped_blocks).sum();
        tracing::warn!(
            dir = %s.dir.display(),
            rtp_packets = s.rtp_packets,
            rtp_dropped = s.rtp_dropped,
            reference_samples = s.reference_samples,
            dropped_blocks = dropped,
            capped_blocks = capped,
            "record mode finished: taps and the offline reference are on disk"
        );
    }
    Ok(())
}

/// Write the record-mode taps and the offline reference before the measurement
/// path calls `process::exit`. A no-op unless `ZR_RECORD` was on.
pub fn finish_record_on_exit() {
    zoom_client_media::record::finish_on_exit();
}

/// One line per minute of the audio path: every queue between the wire and the
/// speaker, the PLC rate, the drift ratio, the resyncs and the mouth-to-ear
/// estimate.
///
/// The stages no buffer of ours owns are named rather than faked: the network
/// shows as `arrival_delay_ms` (growth of `arrival - media`, which is what an
/// upstream queue produces), while the depacketiser and the decoder output hold
/// nothing — str0m hands up one whole unit per packet and the decode goes
/// straight into the jitter buffer.
///
/// Logged at `info`, through the process subscriber [`crate::logging::init`]
/// installs: stderr, and the rotating file beside it, so a defect that takes
/// minutes of real traffic to appear is readable after the meeting. It used to
/// be an `eprintln!` because the desktop app had no subscriber; now that it has
/// one, the line belongs on the same path as every other log line (and gets the
/// redaction pass for free).
fn log_audio(pipeline: &Pipeline) {
    let stats = pipeline.stats();
    let rate = f64::from(pipeline.sample_rate());
    tracing::info!(
        "audio device ring device_ms={:.1} blocks={} catchups={} resyncs={} capped={} \
dropped_frames={} xruns={} errors={} ring_dropped={}",
        f64::from(stats.device_queued_frames) / rate * 1000.0,
        stats.pacer.blocks,
        stats.pacer.catchups,
        stats.pacer.resyncs,
        stats.pacer.capped,
        stats.mix.dropped_frames,
        stats.device_underruns,
        stats.device_errors,
        stats.device_dropped_frames,
    );
    for slot in &stats.slots {
        let Some(a) = &slot.audio else {
            continue;
        };
        let jitter_rate = f64::from(zoom_client_media::jitter::RATE);
        tracing::info!(
            "audio path participant={} packets={} arrival_delay_ms={:.1} peak_arrival_ms={:.1} \
jitter_mean_ms={:.1} jitter_p50_ms={:.1} jitter_p95_ms={:.1} jitter_p99_ms={:.1} \
jitter_depth_ms={:.1} target_ms={:.1} mixer_ms={:.1} plc_frames={} plc_bursts={} \
concealed_frames={} forced_skip_frames={} talkspurts={} ratio={:.6} ratio_clamped={} \
resyncs={} path_underruns={} mouth_to_ear_ms={:.1}",
            slot.label,
            a.packets,
            a.jitter.arrival_delay_ms,
            a.jitter.peak_arrival_delay_ms,
            a.jitter.jitter_mean_ms,
            a.jitter.jitter_p50_ms,
            a.jitter.jitter_p95_ms,
            a.jitter.jitter_p99_ms,
            a.jitter_frames as f64 / jitter_rate * 1000.0,
            a.target_frames as f64 / jitter_rate * 1000.0,
            a.mixer_frames as f64 / rate * 1000.0,
            a.plc_frames,
            a.plc_bursts,
            a.jitter.concealed_frames,
            a.jitter.forced_skip_frames,
            a.talkspurts,
            a.jitter.ratio,
            a.jitter.ratio_clamped,
            a.jitter.resyncs,
            a.jitter.underruns,
            a.mouth_to_ear_ms,
        );
    }
}

/// The speaker this meeting plays through.
///
/// With the `audio-device` feature the machine's real output device is opened
/// and its own rate and width become the mixer's — so the mix is converted once,
/// on the way in, and the speaker gets the buffer it asked for. If the device
/// cannot be opened (no card, no sound server, a permission) the null sink takes
/// over and the meeting is silent rather than broken: the mixer still runs under
/// real timing and its counters still mean something, which is what a machine
/// that cannot make a sound needs. Without the feature the null sink is the
/// build's only option, and nothing about the default build changes.
fn open_playback() -> Box<dyn Playback> {
    #[cfg(feature = "audio-device")]
    match zoom_client_media::device::CpalPlayback::open() {
        Ok(device) => {
            tracing::info!(
                rate = device.sample_rate(),
                channels = device.channels(),
                "audio output device opened"
            );
            return Box::new(device);
        }
        Err(e) => {
            tracing::warn!(error = %e, "no audio output device; mixing to a null sink");
        }
    }
    Box::new(NullDevice::new(MIX_RATE, MIX_CHANNELS))
}

/// This thread's own CPU: `utime + stime` from `/proc/thread-self/stat`.
///
/// `thread-self` is the kernel's symlink to the calling thread's `/proc` entry,
/// so the number is the pipeline's cost — session pump, decoders, mixer — and
/// not the process's. That is what the governor's budget is in cores of, per
/// ADR-0027; see [`crate::procstat`] for the file format and the tick rate.
///
/// `None` on a host without `/proc` (Windows), where the governor has no
/// measurement and therefore does nothing — the honest behaviour.
fn thread_ticks() -> Option<u64> {
    crate::procstat::ticks("/proc/thread-self/stat")
}

/// The server's address, from the base URL. Only the route is used, so the HTTP
/// port is a fine stand-in for the SFU's UDP one.
fn route(base: &str) -> Option<SocketAddr> {
    let rest = base.strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    let hostport = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    hostport.to_socket_addrs().ok()?.next()
}

/// The texture id a live tile uses, so it cannot collide with the synthetic
/// grid's ids (which count from one).
pub fn live_id(slot: usize) -> u64 {
    LIVE_ID_BASE + slot as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_route_comes_from_the_base_url_not_a_guess() {
        assert_eq!(
            route("http://127.0.0.1:8080"),
            Some("127.0.0.1:8080".parse().unwrap())
        );
        // A base with a path prefix still routes by authority.
        assert_eq!(
            route("http://127.0.0.1:9000/zr"),
            Some("127.0.0.1:9000".parse().unwrap())
        );
        // https is not a base this client speaks; no route, no candidate.
        assert_eq!(route("https://meet.example"), None);
    }

    #[test]
    fn live_and_synthetic_tile_ids_cannot_collide() {
        // The synthetic grid allocates ids from one, incrementing; the live base
        // is far above any count of grids that could ever run.
        assert!(live_id(0) > 1_000_000);
        assert_ne!(live_id(0), live_id(1));
    }

    #[test]
    fn a_handle_that_cannot_start_still_reports_a_sentence() {
        // The base URL is refused by the transport, so the thread reports
        // `Failed` without ever opening a socket. This exercises the event
        // plumbing without a server.
        let handle = Handle::start(
            Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: Secret::new("tok_test"),
            },
            0,
        );
        let mut events = handle.take_events().expect("first taker owns the stream");
        let mut got = None;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && got.is_none() {
            if let Ok(event) = events.try_recv() {
                got = Some(event);
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        match got {
            Some(Event::Failed(message)) => {
                assert!(
                    message.contains("TLS") || message.contains("http"),
                    "{message}"
                )
            }
            other => panic!("expected a failure sentence, got {other:?}"),
        }
    }
}
