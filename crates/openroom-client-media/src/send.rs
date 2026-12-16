//! The send path: microphone → fade-in → mute → echo cancellation → noise
//! suppression → Opus → RTP, with the optional system-audio mix
//! ([`crate::loopback`]) summed in just before the encode.
//!
//! This is the policy half of Step 3, and it has one job the transport and the
//! codec do not: deciding *whether* and *in what shape* each 20 ms frame leaves
//! the machine.
//!
//! - **Framing.** A capture device delivers whatever the sound card had, at the
//!   card's own rate and width; Opus wants 48 kHz mono in 960-sample frames.
//!   [`SendPath`] resamples (phase-carrying, per [`crate::resample`]), downmixes,
//!   and emits whole frames only — a partial frame stays buffered.
//! - **Mute.** [`crate::mic::MicPolicy`] is the single answer to "may the
//!   microphone send?": a self-mute or a host mute stops the frame before it is
//!   encoded. The policy is **stop sending**, not "send silence": a muted
//!   participant's audio never reaches the wire, and the RTP timestamp still
//!   advances on the media clock so an unmute resumes without a discontinuity.
//!   DTX is off by default, so while unmuted an actually-quiet room is still
//!   coded normally — the listener keeps its tone.
//! - **Echo.** [`crate::aec::EchoCanceller`] removes the far end's echo from the
//!   captured frame. The reference (what the speaker is playing) is pushed in
//!   mono at the same 48 kHz clock, one frame per fed frame, so the canceller's
//!   window is aligned by construction. The desktop app installs the pure-Rust
//!   AEC3 by default (Track 1B); the seam takes any canceller, and
//!   [`crate::aec::NoCanceller`] is the headset-only control behind
//!   `OPENROOM_AEC=off`/`headset-only`.
//! - **Noise.** [`crate::ns::Suppressor`] attenuates the stationary noise left in
//!   the frame, **after** the canceller and **before** the encoder and the
//!   recorder tap, so a listener hears the suppressed signal. The library
//!   default is [`crate::ns::NoSuppressor`]; the desktop app installs
//!   [`crate::ns::RnnoiseSuppressor`] unless the operator sets `OPENROOM_NS=off`, so a
//!   meeting runs suppressed by default.
//! - **Fade.** A [`crate::fade::StartupFade`] holds the first 250 ms silent and
//!   ramps the next 250 ms in, so the device's opening transient never reaches
//!   the wire; a short resume ramp after a mute removes the unmute edge.
//! - **System audio.** "Share system audio" sums the OS speaker output
//!   ([`crate::loopback`]) back into the frame **after** the mic's canceller and
//!   suppressor and **before** the encoder, so a share carries a video's sound
//!   without the music running through AEC/RNNoise or being silenced by a mic
//!   mute. With no share opt-in the stage is skipped entirely and the mic path
//!   is byte-identical.
//!
//! The pipeline never touches a socket: a [`PacketSink`] (the product's
//! [`crate::publish::Sender`]) owns the RTP session, and [`SendPath::pump`] hands
//! it finished packets. That split is what lets the mute, framing and encode
//! policy be tested on a virtual clock with no network, and the transport be
//! tested with no codec.

use std::collections::VecDeque;
use std::time::Instant;

use crate::aec::{DelayEstimator, EchoCanceller};
use crate::audio::{AudioEncoder, MAX_PACKET_BYTES, OPUS_RATE};
use crate::fade::{RESUME_RAMP_SAMPLES, StartupFade, resume_gain};
use crate::loopback::LoopbackMix;
use crate::mic::MicPolicy;
use crate::ns::{NoSuppressor, Suppressor};
use crate::playback::AudioCapture;
use crate::publish::Sender;
use crate::record::Recorder;
use crate::resample::Resampler;

/// How much captured audio may queue before the pipeline drops the oldest. Two
/// seconds at 48 kHz: a reader stalled longer than that is not keeping up, and
/// growing the buffer would only add latency to a live call.
const CAPTURE_QUEUE_CAP: usize = 2 * OPUS_RATE as usize;

/// How much far-end reference may queue, on the same reasoning as the capture
/// queue. It is drained one frame per captured frame.
const REFERENCE_QUEUE_CAP: usize = 2 * OPUS_RATE as usize;

/// How many interleaved samples one `read` pulls from the device. 20 ms of
/// stereo at 48 kHz is 1920; the buffer is twice that so a bursty card is
/// drained in one call, and the ring behind it is bounded anyway.
const READ_CHUNK: usize = 4096;

/// Pole radius of the always-on capture DC blocker: `exp(-2*pi*80/48000)`
/// for a 1-pole high-pass at fc = 80 Hz on the 48 kHz mono stream. The
/// one-pole form `y = x - x_prev + R*y_prev` removes DC and sub-80 Hz rumble
/// while passing speech (lowest fundamental ~85 Hz and up) essentially
/// untouched: about -0.1 dB at 440 Hz, far less at 1 kHz.
const DC_BLOCKER_R: f32 = 0.989_58;

/// The capture DC blocker: one pole of state, carried between reads so the
/// filter is continuous across read boundaries (the resampler already keeps
/// its own between-read phase the same way). Applied to every drained
/// sample regardless of which echo canceller is wired in.
#[derive(Clone, Copy, Debug, Default)]
struct DcBlocker {
    x_prev: f32,
    y_prev: f32,
}

impl DcBlocker {
    fn process(&mut self, x: f32) -> f32 {
        let y = x - self.x_prev + DC_BLOCKER_R * self.y_prev;
        self.x_prev = x;
        self.y_prev = y;
        y
    }
}

/// Ceiling of the send-path soft limiter: the rational shoulder from
/// `crate::mixer::soft_limit` (knee at [`crate::mixer::LIMIT_KNEE`], 0.9),
/// additionally capped just below 0.99 so a hot 2.0-amplitude sum lands
/// strictly below 0.99 rather than at the shoulder's 0.9917 creep.
/// `soft_limit` itself is private to the mixer, so the pattern is reused
/// here at the same knee instead of widening that module's API for one
/// caller.
const SEND_LIMIT_CEILING: f32 = 0.989;

/// One sample through the send soft limiter: identity at or below the 0.9
/// knee, the mixer's rational shoulder above it, symmetric and capped at
/// [`SEND_LIMIT_CEILING`].
fn send_soft_limit(v: f32) -> f32 {
    let knee = crate::mixer::LIMIT_KNEE;
    let a = v.abs();
    if a <= knee {
        return v;
    }
    let over = (a - knee) / (1.0 - knee);
    let shaped = knee + (1.0 - knee) * (over / (1.0 + over));
    shaped.min(SEND_LIMIT_CEILING).copysign(v)
}

/// Bend every sample of `frame` through [`send_soft_limit`].
fn apply_send_limiter(frame: &mut [f32]) {
    for s in frame.iter_mut() {
        *s = send_soft_limit(*s);
    }
}

/// One encoded video access unit on its way to the wire: the layer it belongs
/// to, the Annex-B bytes, its place on the 90 kHz video clock, and whether it is
/// a keyframe (for the PLI accounting the encoder thread keeps).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoPacket {
    pub layer: crate::simulcast::Layer,
    pub bytes: Vec<u8>,
    /// Place on the video media clock, in milliseconds. str0m rebases it to the
    /// negotiated 90 kHz clock when it packetises.
    pub rtp_ms: u64,
    pub keyframe: bool,
}

/// One encoded screen-share access unit on its way to the wire: the Annex-B
/// bytes, its place on the 90 kHz video clock, and whether it is a keyframe.
///
/// A screen share is a single stream, so there is no layer here — unlike
/// [`VideoPacket`], which names one of two simulcast layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenPacket {
    pub bytes: Vec<u8>,
    /// Place on the video media clock, in milliseconds.
    pub rtp_ms: u64,
    pub keyframe: bool,
}

/// Where finished Opus packets go. The product's is
/// [`crate::publish::Sender`] over a real UDP socket; a test counts packets and
/// their media clock without a peer.
pub trait PacketSink {
    /// Send one packet, stamped `rtp_ms` on the 48 kHz media clock. Returns
    /// whether it reached the wire; a `false` is the sink's own drop counter,
    /// not a pipeline failure.
    fn write_audio(&mut self, packet: &[u8], rtp_ms: u64) -> bool;

    /// Send one encoded video access unit on a simulcast layer. The default
    /// refuses, so an audio-only sink (every test double, and a meeting with no
    /// camera) is complete without implementing it.
    fn write_video(&mut self, _packet: &VideoPacket) -> bool {
        false
    }

    /// Send one encoded screen-share access unit. The default refuses, so a
    /// sink without a screen track (every test double, and a meeting that never
    /// shares) is complete without implementing it.
    fn write_screen(&mut self, _packet: &ScreenPacket) -> bool {
        false
    }
}

impl PacketSink for Sender {
    fn write_audio(&mut self, packet: &[u8], rtp_ms: u64) -> bool {
        Sender::write_audio(self, packet, rtp_ms)
    }

    fn write_video(&mut self, packet: &VideoPacket) -> bool {
        Sender::write_video(self, packet.layer, &packet.bytes, packet.rtp_ms)
    }

    fn write_screen(&mut self, packet: &ScreenPacket) -> bool {
        Sender::write_screen(self, &packet.bytes, packet.rtp_ms)
    }
}

/// What the send path has done. A report quotes this, so a drop is always a
/// counted number and never an absence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendStats {
    /// 20 ms frames assembled from the capture.
    pub frames: u64,
    /// Frames dropped because the microphone was muted (self or host).
    pub muted: u64,
    /// Frames the encoder produced a packet for (DTX-off means this is every
    /// unmuted frame; DTX-on may be fewer).
    pub encoded: u64,
    /// Frames the encoder refused. The stream continues; the frame is lost.
    pub encode_errors: u64,
    /// Packets handed to the transport that it put on the wire.
    pub sent: u64,
    /// Captured samples discarded at the front of a full queue. Non-zero means
    /// the caller is not pumping fast enough for the device.
    pub capture_overrun: u64,
    /// Samples the **device ring** discarded because the reader fell behind,
    /// since open (`AudioCapture::dropped_samples`). It is the queue *below*
    /// [`capture_overrun`](Self::capture_overrun): when the ring fills, the
    /// device drops the oldest audio and the caller's own counters stay at zero.
    /// A line that quotes only `capture_overrun` can therefore read clean while
    /// the microphone loses audio every period.
    pub device_dropped: u64,
    /// Summed capture-backlog age at each pump (milliseconds), and the largest
    /// single reading. Divided by `capture_drains` this is the mean age of the
    /// audio already in the device ring when the send path read it.
    pub capture_queue_ms_sum: u64,
    /// Largest capture backlog since open. It includes the pre-connect
    /// startup, when the device is already running and the send loop may not be
    /// yet, so one saturation there can mask the whole meeting's steady state.
    pub capture_queue_ms_max: u64,
    /// Largest capture backlog seen while the RTP session was connected
    /// ([`SendPath::set_connected`]). This is the number a runtime spike shows
    /// up in; the since-open peak above is what a startup burst can set.
    pub capture_queue_ms_max_connected: u64,
    /// Pumps on which the capture was drained (the divisor for the queue mean).
    pub capture_drains: u64,
    /// Summed age of a frame's oldest sample at the moment of the write
    /// (microseconds) and the largest single reading. This is the app-side
    /// capture-to-wire latency: device queue + framing wait.
    pub frame_age_us_sum: u64,
    pub frame_age_us_max: u64,
    /// Summed Opus encode time (microseconds), over `encoded` frames.
    pub encode_us_sum: u64,
    /// Summed noise-suppression time (microseconds), over `ns_frames`. Near zero
    /// with the shipped [`NoSuppressor`], which does no work.
    pub ns_us_sum: u64,
    /// Frames the suppressor processed: framed, **unmuted** frames. A muted
    /// frame takes the early `continue` in `pump` before the suppressor runs, so
    /// it is not counted; a suppressor is always in the path for an unmuted one.
    pub ns_frames: u64,
    /// Summed echo-cancellation time (microseconds) over `aec_frames`. The
    /// canceller runs on **every** framed frame, muted ones included, so this
    /// divisor is [`frames`](Self::frames), not the unmuted `encoded` count.
    pub aec_us_sum: u64,
    /// Frames the canceller processed: every framed frame, muted included. AEC3
    /// is stateful across the render+capture pair, so a muted frame must not be
    /// skipped (see [`SendPath::pump`]).
    pub aec_frames: u64,
}

/// The microphone-to-RTP pipeline for one participant.
pub struct SendPath {
    capture: Box<dyn AudioCapture>,
    encoder: Box<dyn AudioEncoder>,
    canceller: Box<dyn EchoCanceller>,
    /// The noise suppressor: the send path's last DSP stage before the encoder.
    /// [`NoSuppressor`] unless the app opts in (see [`crate::ns`]).
    suppressor: Box<dyn Suppressor>,
    /// The startup fade, applied to the capture as it is drained.
    fade: StartupFade,
    /// The always-on DC blocker state, reset with the device on a capture
    /// swap (a new device has a new offset).
    dc_blocker: DcBlocker,
    /// Samples left in the resume ramp after a mute; `0` in steady state.
    resume_ramp: usize,
    /// Whether the previous frame was sent, so the first frame after a mute is
    /// ramped up and a steady stream is left alone.
    was_sending: bool,
    mic: MicPolicy,
    resampler: Resampler,
    /// One reusable interleaved read buffer.
    scratch: Vec<f32>,
    /// Resampled mono, 48 kHz, waiting to be framed.
    mono: VecDeque<f32>,
    /// The far-end reference, mono, 48 kHz, one frame per captured frame.
    reference: VecDeque<f32>,
    /// One frame of reference, reused every frame: [`fill_reference_frame`]
    /// clears it and pushes one frame, so the canceller is fed without a
    /// per-frame allocation. Capacity is `frame_samples`, set in [`SendPath::new`].
    ///
    /// [`fill_reference_frame`]: SendPath::fill_reference_frame
    reference_frame: Vec<f32>,
    /// Samples per channel in one frame: the encoder's own frame size
    /// ([`crate::audio::ENCODE_FRAME_SAMPLES`] = 20 ms by default, half for the
    /// opt-in 10 ms). Framing, the RTP timestamp step and the reference pull all
    /// use it.
    frame_samples: usize,
    /// One frame, reused.
    frame: Vec<f32>,
    /// One Opus packet buffer, at the codec's ceiling.
    packet: Vec<u8>,
    /// The media clock in samples, advanced by one frame per frame whatever the
    /// mute state, so an unmute resumes at the right instant.
    rtp_samples: u64,
    /// Global index of the sample at the front of `mono`, so a frame can be
    /// matched to the read that captured it.
    mono_front_index: u64,
    /// Arrival instants of `mono`, one entry per successful read: the global
    /// index of the first sample that read produced, and when it was read. It is
    /// what makes "how old is this frame's oldest sample" a measurement rather
    /// than an assumption; a read is the unit the device actually delivers.
    stamps: VecDeque<(u64, Instant)>,
    /// Optional recording of what the encoder is fed (`tap.send.f32`), for the
    /// ear round. `None` outside OPENROOM_RECORD; the tap is a cheap clone otherwise.
    recorder: Option<Recorder>,
    /// The live play-to-capture delay estimate, fed the same reference the
    /// canceller sees. It is a *device-layer* measurement (see
    /// [`crate::aec::DelayEstimator`]), not the receive path's
    /// `mouth_to_ear_ms`.
    estimator: DelayEstimator,
    /// The delay the device layer reported at open (capture + output buffer),
    /// in frames; logged beside the estimate so a disagreement is visible.
    device_delay_frames: usize,
    /// The last estimate pushed into the canceller, so a settled value is
    /// applied once rather than every frame.
    applied_delay: Option<usize>,
    /// Resampler for the playback reference (device rate → 48 kHz mono), kept
    /// separate from the capture resampler because its source width is the
    /// speaker's, not the microphone's.
    playback_resampler: Resampler,
    /// Whether the RTP session is connected, as last set by the caller. It
    /// selects which capture-backlog peak is live: the since-open one that a
    /// startup burst can saturate, or the connected-only one a runtime spike
    /// shows up in.
    connected: bool,
    /// The system-audio (WASAPI process-loopback) mixer for a live share that
    /// opted in. `None` otherwise, so the microphone path is byte-identical
    /// when the feature is unused.
    loopback: Option<LoopbackMix>,
    /// Whether the loopback mix may contribute right now. `false` starts the
    /// mix's fade-out; the caller stops the capture once
    /// [`SendPath::loopback_gain`] has reached zero.
    loopback_allowed: bool,
    stats: SendStats,
}

impl SendPath {
    /// Build the pipeline around a capture source.
    ///
    /// The canceller is the product's choice, not this module's: the app
    /// installs the pure-Rust AEC3 by default, `Nlms` under `OPENROOM_AEC=nlms`, and
    /// [`NoCanceller`] under `OPENROOM_AEC=off`/`headset-only`.
    pub fn new(
        capture: Box<dyn AudioCapture>,
        encoder: Box<dyn AudioEncoder>,
        canceller: Box<dyn EchoCanceller>,
        mic: MicPolicy,
    ) -> Result<Self, String> {
        let channels = capture.channels();
        if channels != 1 && channels != 2 {
            return Err(format!(
                "audio capture has {channels} channels; the send path mixes 1 or 2"
            ));
        }
        if capture.sample_rate() == 0 {
            return Err("audio capture has no sample rate".into());
        }
        // One frame is one packet; the encoder's own frame size is the framing
        // clock, so a 10 ms encoder frames 10 ms and a 20 ms one frames 20 ms.
        let frame_samples = encoder.frame_samples().max(1);
        Ok(Self {
            capture,
            encoder,
            canceller,
            suppressor: Box::new(NoSuppressor),
            fade: StartupFade::new(),
            dc_blocker: DcBlocker::default(),
            resume_ramp: 0,
            was_sending: false,
            mic,
            resampler: Resampler::new(channels as usize),
            scratch: vec![0.0; READ_CHUNK],
            mono: VecDeque::with_capacity(CAPTURE_QUEUE_CAP),
            reference: VecDeque::with_capacity(REFERENCE_QUEUE_CAP),
            reference_frame: Vec::with_capacity(frame_samples),
            frame_samples,
            frame: Vec::with_capacity(frame_samples),
            packet: vec![0u8; MAX_PACKET_BYTES],
            rtp_samples: 0,
            mono_front_index: 0,
            stamps: VecDeque::new(),
            recorder: None,
            // A sane device window: 0–200 ms at 48 kHz, which covers a desktop
            // headset and the directive's synthetic sweep. WSLg's ~1 s output
            // buffer is deliberately outside it (an AEC through that buffer is
            // measuring the RDP leg, not this product's device path).
            estimator: DelayEstimator::new(0, 2 * OPUS_RATE as usize / 10),
            device_delay_frames: 0,
            applied_delay: None,
            playback_resampler: Resampler::new(1),
            connected: false,
            loopback: None,
            loopback_allowed: false,
            stats: SendStats::default(),
        })
    }

    /// Say whether the RTP session is connected. The send thread sets it from
    /// the transport every pass; only the capture-backlog peak uses it, so a
    /// sampler that never calls it keeps the since-open behaviour.
    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }

    /// Install (or, with `None`, drop) the system-audio mixer for a live share.
    /// The caller owns the capture - it starts it and hands the consumer end
    /// here - so the path only ever sees the ring's reader side.
    pub fn set_loopback(&mut self, mix: Option<LoopbackMix>) {
        self.loopback = mix;
    }

    /// Allow or refuse the system-audio mix. Refusing starts the mix's fade-out
    /// rather than cutting it, so a stop cannot click; frames keep contributing
    /// (`mix_into` returns `true`) until the gain reaches zero.
    pub fn set_loopback_allowed(&mut self, allowed: bool) {
        self.loopback_allowed = allowed;
    }

    /// The system-audio mix gain, `0.0` when no mixer is installed. The caller
    /// polls it to know a fade-out has drained and the capture can be stopped.
    pub fn loopback_gain(&self) -> f32 {
        self.loopback.as_ref().map_or(0.0, |mix| mix.gain())
    }

    /// Record the send path's pre-encode signal into `recorder`'s `tap.send.f32`.
    /// Silent while muted, so the recording is what the far end received. This is
    /// the ear round's artifact on the sender's own side; without `OPENROOM_RECORD` the
    /// app passes `None` and nothing changes.
    pub fn with_recorder(mut self, recorder: Option<Recorder>) -> Self {
        self.recorder = recorder;
        self
    }

    /// Set the device-layer delay in frames (capture callback plus output
    /// buffer). The call site refreshes it every send pass from the live device
    /// counters: at open neither stream has run a callback, so the value there is
    /// always `0` — a one-shot read at open is the bug that logged
    /// `aec_dev_delay_ms=0.0` beside a non-zero `dev_delay_ms`.
    pub fn set_device_delay(&mut self, frames: usize) {
        self.device_delay_frames = frames.min(48_000);
    }

    /// Set the initial device-layer delay. Kept for the open path, where the
    /// value may already be known; [`set_device_delay`](Self::set_device_delay)
    /// is what keeps it true while the meeting runs.
    pub fn with_device_delay(mut self, frames: usize) -> Self {
        self.set_device_delay(frames);
        self
    }

    /// Replace the capture device mid-meeting, for a live microphone switch.
    ///
    /// The microphone policy is deliberately **not** touched: the participant's
    /// own mute and the room's host mute are properties of the participant, not
    /// of the device, so a switch never unmutes a muted user. Everything that
    /// described the *old* device is re-seeded: the resampler is rebuilt for the
    /// new rate (a device may run at a different one), the startup fade and
    /// resume ramp restart, the frame queues and the play-to-capture delay
    /// estimate are cleared, and the noise suppressor is reset so it is not
    /// carrying the previous room's noise profile. The canceller is a parameter
    /// because the caller builds it for the new device's delay — the acoustic
    /// path changed, so its old alignment is meaningless.
    ///
    /// Returns an error without changing anything if the new capture cannot be
    /// mixed (an unsupported channel count, or no sample rate), the same checks
    /// [`SendPath::new`] makes.
    pub fn swap_capture(
        &mut self,
        capture: Box<dyn AudioCapture>,
        canceller: Box<dyn EchoCanceller>,
        device_delay_frames: usize,
    ) -> Result<(), String> {
        let channels = capture.channels();
        if channels != 1 && channels != 2 {
            return Err(format!(
                "audio capture has {channels} channels; the send path mixes 1 or 2"
            ));
        }
        if capture.sample_rate() == 0 {
            return Err("audio capture has no sample rate".into());
        }
        self.capture = capture;
        self.canceller = canceller;
        self.resampler = Resampler::new(channels as usize);
        self.fade = StartupFade::new();
        self.dc_blocker = DcBlocker::default();
        self.resume_ramp = 0;
        self.was_sending = false;
        self.mono.clear();
        self.mono_front_index = 0;
        self.stamps.clear();
        self.reference.clear();
        self.estimator = DelayEstimator::new(0, 2 * OPUS_RATE as usize / 10);
        self.device_delay_frames = 0;
        self.applied_delay = None;
        self.set_device_delay(device_delay_frames);
        self.suppressor.reset();
        Ok(())
    }

    /// The device-layer delay in milliseconds, as last refreshed by
    /// [`set_device_delay`](Self::set_device_delay). `0` only when the device
    /// reports no timestamps (a synthetic capture); a WSLg/Pulse capture reports
    /// tens of milliseconds.
    pub fn device_delay_ms(&self) -> f64 {
        self.device_delay_frames as f64 / f64::from(OPUS_RATE) * 1000.0
    }

    /// The live play-to-capture delay estimate in milliseconds, once there is
    /// one. A canceller with its **own** internal estimate (AEC3) is preferred;
    /// otherwise the signal [`DelayEstimator`] provides it. `None` means the far
    /// end is silent (or the participant is on a headset with no echo path), and
    /// a report says so rather than printing a stale number as fresh.
    pub fn estimated_delay_ms(&self) -> Option<f64> {
        self.canceller
            .estimated_delay_ms()
            .or_else(|| self.estimator.delay_ms(OPUS_RATE as usize).map(f64::from))
    }

    /// The microphone policy: the UI and the media thread read one answer from
    /// here, so a self-unmute in an `allow` room clears a host mute on both.
    pub fn mic(&self) -> &MicPolicy {
        &self.mic
    }

    pub fn mic_mut(&mut self) -> &mut MicPolicy {
        &mut self.mic
    }

    pub fn stats(&self) -> SendStats {
        self.stats
    }

    /// The capture's rate and width, for a report.
    pub fn capture_format(&self) -> (u32, u16) {
        (self.capture.sample_rate(), self.capture.channels())
    }

    /// Samples per channel in one sent frame: the encoder's framing, for a
    /// report line so a run states whether it was the 20 ms default or the 10 ms
    /// opt-in.
    pub fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    /// The device callback's period in frames, as last reported: the floor
    /// under the capture queue. `0` for a synthetic capture.
    pub fn capture_block_frames(&self) -> u32 {
        self.capture.block_frames()
    }

    /// The capture backend's mean capture-to-callback delay, microseconds, `0`
    /// when it reports none. It is the buffer below the ring.
    pub fn capture_delay_us_avg(&self) -> u64 {
        self.capture.capture_delay_us_avg()
    }

    /// Whether the capture backend has reported its device gone or the route
    /// moved. The send thread reads it to reopen the current selection rather
    /// than drain a handle that will never fill again.
    pub fn capture_lost(&self) -> bool {
        self.capture.device_lost()
    }

    /// The capture backend's capture-to-callback delay at percentile `p`, in
    /// `0.0..=1.0`, microseconds. The stable pair beside the swinging mean.
    pub fn capture_delay_us_pct(&self, p: f64) -> u64 {
        self.capture.capture_delay_us_pct(p)
    }

    /// Whether the delay above is the backend's own measurement (`true`) or a
    /// period-based floor because the backend reports none (`false`). WASAPI's
    /// shared-mode host reports none, so on Windows the number is one device
    /// period — a floor, not a measurement — and a report line that says so is
    /// not overclaiming.
    pub fn capture_delay_is_backend(&self) -> bool {
        self.capture.capture_delay_is_backend()
    }

    /// The echo canceller in use, by name.
    pub fn canceller_name(&self) -> &'static str {
        self.canceller.name()
    }

    /// Install a noise suppressor, replacing the default [`NoSuppressor`]. The
    /// desktop app passes [`crate::ns::RnnoiseSuppressor`] unless the operator
    /// sets `OPENROOM_NS=off`.
    pub fn with_suppressor(mut self, suppressor: Box<dyn Suppressor>) -> Self {
        self.suppressor = suppressor;
        self
    }

    /// The noise suppressor in use, by name.
    pub fn suppressor_name(&self) -> &'static str {
        self.suppressor.name()
    }

    /// The mean noise-suppression time per framed frame, in microseconds, or
    /// `0.0` before any frame has been processed.
    pub fn ns_us_avg(&self) -> f64 {
        if self.stats.ns_frames == 0 {
            0.0
        } else {
            self.stats.ns_us_sum as f64 / self.stats.ns_frames as f64
        }
    }

    /// The mean echo-cancellation time per processed framed frame, in
    /// microseconds, or `0.0` before any frame has been processed. A frame is
    /// counted whether it was muted or not: the canceller runs on both.
    pub fn aec_us_avg(&self) -> f64 {
        if self.stats.aec_frames == 0 {
            0.0
        } else {
            self.stats.aec_us_sum as f64 / self.stats.aec_frames as f64
        }
    }

    /// Whether the startup fade has completed.
    pub fn fadein_done(&self) -> bool {
        self.fade.is_done()
    }

    /// The startup fade remaining, in milliseconds (`0` once done).
    pub fn fadein_remaining_ms(&self) -> u64 {
        self.fade.remaining_ms()
    }

    /// Feed one pump's worth of far-end reference (the playback signal), mono at
    /// 48 kHz. It is consumed one frame per captured frame; supply it at the
    /// same rate as the capture is pumped, or the canceller's window drifts.
    ///
    /// Bounded like the capture: excess at the front is dropped, because a
    /// reference older than the oldest buffered microphone sample can only
    /// mislead the filter.
    pub fn push_reference(&mut self, mono_48k: &[f32]) {
        for &s in mono_48k {
            if self.reference.len() >= REFERENCE_QUEUE_CAP {
                self.reference.pop_front();
            }
            self.reference.push_back(s);
        }
    }

    /// Feed the playback block (the mix that was just written to the speaker) as
    /// the far-end reference, whatever rate and width the device runs at.
    ///
    /// This is the wiring F2 was missing: the app handed the mix straight to
    /// [`crate::playback::Playback::write`] and the send path never saw it, so
    /// the canceller (and the delay estimator) ran on an empty reference. The
    /// block is downmixed to mono and resampled to 48 kHz here, once, on the
    /// path the speaker already takes.
    pub fn push_playback(&mut self, interleaved: &[f32], rate: u32, channels: u16) {
        let channels = channels.max(1) as usize;
        if rate == OPUS_RATE && channels == 1 {
            self.push_reference(interleaved);
            return;
        }
        if self.playback_resampler.src_ch() != channels {
            self.playback_resampler = Resampler::new(channels);
        }
        let ratio = f64::from(rate.max(1)) / f64::from(OPUS_RATE);
        let mut mono = VecDeque::with_capacity(interleaved.len() / channels + 2);
        self.playback_resampler
            .push(interleaved, ratio, 1, &mut mono);
        let samples: Vec<f32> = mono.into_iter().collect();
        self.push_reference(&samples);
    }

    /// Read what the device has and send every whole 20 ms frame. Returns how
    /// many packets the sink put on the wire this call.
    ///
    /// Call it on the media thread's clock (every few milliseconds); a call with
    /// nothing captured is cheap and sends nothing.
    pub fn pump<S: PacketSink + ?Sized>(&mut self, sink: &mut S) -> usize {
        // The capture backlog at entry: samples the device already had waiting.
        // The ring is fed in real time, so backlog/rate is the age of the oldest
        // sample still unread — the one capture-side queue this code can see.
        let rate = self.capture.sample_rate().max(1);
        let backlog = self.capture.queued_frames();
        self.stats.capture_drains += 1;
        let queue_ms = u64::from(backlog) * 1000 / u64::from(rate);
        self.stats.capture_queue_ms_sum += queue_ms;
        self.stats.capture_queue_ms_max = self.stats.capture_queue_ms_max.max(queue_ms);
        if self.connected {
            self.stats.capture_queue_ms_max_connected =
                self.stats.capture_queue_ms_max_connected.max(queue_ms);
        }
        // The device ring's own drop counter, read here because this is the one
        // place the capture is inspected: a ring that fills discards audio the
        // app never sees, and the app-side `capture_overrun` stays zero.
        self.stats.device_dropped = self.capture.dropped_samples();

        self.drain_capture();

        let mut sent = 0;
        while self.mono.len() >= self.frame_samples {
            // Which read captured the frame's oldest sample, and when. Read
            // before the pop so the index names the front of this frame.
            let frame_captured = self.stamp_for(self.mono_front_index);
            self.mono_front_index += self.frame_samples as u64;

            self.frame.clear();
            for _ in 0..self.frame_samples {
                self.frame
                    .push(self.mono.pop_front().expect("the queue length was checked"));
            }
            self.stats.frames += 1;
            let rtp_ms = self.rtp_samples / (OPUS_RATE as u64 / 1000);
            self.rtp_samples += self.frame_samples as u64;

            // The reference must leave the queue whether or not the frame is
            // sent, or every mute would shift the canceller's window. It is
            // filled into the reusable buffer, so this costs no allocation.
            self.fill_reference_frame();

            // Track the device-layer play-to-capture delay on the same aligned
            // pair the canceller sees. An absent far end (an empty reference)
            // is a no-op, and a near-end-only block cannot clear the
            // estimator's `min_peak`, so a silent far end holds the last value
            // rather than reporting a fictional one.
            if !self.reference_frame.is_empty() {
                self.estimator.push(&self.reference_frame, &self.frame);
                if let Some(frames) = self.estimator.delay_frames()
                    && self.applied_delay != Some(frames)
                {
                    self.applied_delay = Some(frames);
                    self.canceller.set_delay(frames);
                }
            }

            // The canceller runs on EVERY framed frame, muted included, before
            // the mute `continue`. AEC3 is a stateful paired render+capture
            // filter: skipping a muted frame would desync its reference (the
            // speaker kept playing) and make the first unmuted frame burst. The
            // mic gate below still skips the suppressor and, with no system-audio
            // share, the encode and the wire. For the sent signal the order stays
            // capture → fade (applied as the capture drains) → canceller → NS →
            // encode; only the short resume ramp, a transmit edge rather than part
            // of the acoustic path, follows the canceller.
            let aec_start = Instant::now();
            self.canceller
                .process(&mut self.frame, &self.reference_frame);
            self.stats.aec_us_sum += aec_start.elapsed().as_micros() as u64;
            self.stats.aec_frames += 1;

            // The microphone's own half. The resume ramp and the suppressor are
            // mic stages, so they run only while the mic sends; the system-audio
            // mix below is added *after* them, so music never passes through AEC
            // or RNNoise and a mic mute silences the voice without muting the
            // share.
            let mic_sending = self.mic.sending();
            if mic_sending {
                // A resume after a mute ramps back up over a few samples, so the
                // first unmuted frame does not start mid-waveform (a click).
                // Armed once, on the first frame of the burst.
                if !self.was_sending {
                    self.resume_ramp = RESUME_RAMP_SAMPLES;
                    self.was_sending = true;
                }
                let ramp = self.frame.len().min(self.resume_ramp);
                let remaining = self.resume_ramp;
                for (i, s) in self.frame.iter_mut().take(ramp).enumerate() {
                    *s *= resume_gain(remaining, i);
                }
                self.resume_ramp -= ramp;

                // Noise suppression after the canceller; the tap and the encoder
                // both carry the post-AEC, post-NS signal.
                let ns_start = Instant::now();
                self.suppressor.process(&mut self.frame);
                self.stats.ns_us_sum += ns_start.elapsed().as_micros() as u64;
                self.stats.ns_frames += 1;
            } else {
                self.stats.muted += 1;
                // A mute ends the current send burst, so the next unmuted frame
                // is ramped up (above).
                self.was_sending = false;
                self.resume_ramp = 0;
                // The mic half of a muted frame is silence. It is zeroed rather
                // than skipped because a system-audio share still encodes this
                // frame; with no share opt-in the `continue` below keeps the old
                // "nothing on the wire while muted" behaviour.
                for s in self.frame.iter_mut() {
                    *s = 0.0;
                }
            }

            // The system-audio mix, after the mic's own DSP (above) and before
            // the encode (below). `contributed` stays `true` through a fade-out,
            // so a stop drains the ring rather than cutting the tail.
            let contributed = match self.loopback.as_mut() {
                Some(mix) => mix.mix_into(&mut self.frame, self.loopback_allowed),
                None => false,
            };
            if !mic_sending && !contributed {
                // Nothing to send: no microphone and no system audio. The
                // recording keeps the send path's timeline continuous, exactly
                // as it did before system audio existed.
                if let Some(r) = &self.recorder {
                    let silence = vec![0.0f32; self.frame_samples];
                    r.tap_send(&silence, OPUS_RATE, 1);
                }
                continue;
            }

            // Post-NS soft limiting (Phase 2): after the canceller, the
            // suppressor and any system-audio mix, immediately before the
            // recorder tap and the encoder, so a hot sum bends at the 0.9
            // knee instead of clipping inside Opus. Transparent below the
            // knee, so a well-levelled frame is bit-identical.
            apply_send_limiter(&mut self.frame);

            // The recorder tap carries the exact frame the far end hears: the
            // microphone burst plus (while sharing) the system audio.
            if let Some(r) = &self.recorder {
                r.tap_send(&self.frame, OPUS_RATE, 1);
            }

            // The frame's oldest sample to this write: device queue + framing
            // wait. It is the app-side capture-to-wire age, measured, not
            // estimated from the frame size.
            if let Some(captured) = frame_captured {
                let us = captured.elapsed().as_micros() as u64;
                self.stats.frame_age_us_sum += us;
                self.stats.frame_age_us_max = self.stats.frame_age_us_max.max(us);
            }

            let encode_start = Instant::now();
            let encoded = self.encoder.encode(&self.frame, &mut self.packet);
            self.stats.encode_us_sum += encode_start.elapsed().as_micros() as u64;
            match encoded {
                Ok(0) => {
                    // DTX decided this frame carries nothing.
                    self.stats.encoded += 1;
                }
                Ok(n) => {
                    self.stats.encoded += 1;
                    if sink.write_audio(&self.packet[..n], rtp_ms) {
                        self.stats.sent += 1;
                        sent += 1;
                    }
                }
                Err(_) => self.stats.encode_errors += 1,
            }
        }
        sent
    }

    /// Pull the device's samples, resample to 48 kHz mono, and queue them.
    ///
    /// Bounded by the queue, not by the device: a generator that never runs dry
    /// (the synthetic tone, a looped WAV) would otherwise make this loop forever,
    /// and a sound card producing faster than the consumer could be read forever
    /// while the queue grew. Once the queue is full the excess is dropped and
    /// counted, so the loop has a ceiling either way.
    fn drain_capture(&mut self) {
        let rate = self.capture.sample_rate();
        let ratio = rate as f64 / OPUS_RATE as f64;
        while self.mono.len() < CAPTURE_QUEUE_CAP {
            let n = self.capture.read(&mut self.scratch);
            if n == 0 {
                break;
            }
            let full = n == self.scratch.len();
            let before = self.mono.len();
            // The resampler keeps one source frame between calls so the next
            // interpolation starts exactly where this one stopped; the pipeline
            // is therefore one sample behind the device, forever, and never
            // drifts. That sample is why a capture of exactly one second frames
            // 49 whole packets, not 50: the 50th needs the next sample to
            // interpolate towards, and in a live call it arrives immediately.
            self.resampler
                .push(&self.scratch[..n], ratio, 1, &mut self.mono);
            let produced = self.mono.len().saturating_sub(before);
            if produced > 0 {
                // Every sample this read produced was captured at (about) this
                // instant; a frame tagged here can be aged at its write.
                self.stamps
                    .push_back((self.mono_front_index + before as u64, Instant::now()));
                // Always-on DC blocker (Phase 2): every appended sample passes
                // the one-pole 80 Hz high-pass before the fade and long before
                // the canceller, so a device DC offset never reaches the
                // encoder whatever canceller is wired in (`NoCanceller`
                // included). Unlike the fade loop below this runs on every
                // sample forever; it is two multiplies of state per sample.
                {
                    let len = self.mono.len();
                    for i in before..len {
                        let y = self.dc_blocker.process(self.mono[i]);
                        self.mono[i] = y;
                    }
                }
                // The startup fade: attenuate the samples this read just
                // appended, before the queue can trim them. Skipped once the fade
                // is done, so the steady state does no per-sample work.
                if !self.fade.is_done() {
                    let len = self.mono.len();
                    for i in before..len {
                        let g = self.fade.gain();
                        if let Some(s) = self.mono.get_mut(i) {
                            *s *= g;
                        }
                    }
                }
            }
            while self.mono.len() > CAPTURE_QUEUE_CAP {
                self.mono.pop_front();
                self.mono_front_index += 1;
                self.stats.capture_overrun += 1;
            }
            if !full {
                // The device had less than a full read: it is drained.
                break;
            }
        }
    }

    /// The capture instant of the read that produced global sample `index`,
    /// discarding boundaries older than it. Reads arrive about once per pump, so
    /// the queue holds only the last few; keeping the newest boundary at or
    /// before `index` lets a later frame in the same read reuse it instead of
    /// losing its timestamp.
    fn stamp_for(&mut self, index: u64) -> Option<Instant> {
        while self.stamps.len() >= 2 && self.stamps[1].0 <= index {
            self.stamps.pop_front();
        }
        match self.stamps.front() {
            Some(&(i, t)) if i <= index => Some(t),
            _ => None,
        }
    }

    /// Fill `reference_frame` with one frame of reference (the encoder's frame
    /// size), or leave it empty when the app has not supplied a whole frame — a
    /// test, or the headset-only canceller that ignores it either way.
    ///
    /// `reference_frame` is a field with capacity `frame_samples`, so this only
    /// clears and pushes; it never allocates on the media thread.
    fn fill_reference_frame(&mut self) {
        self.reference_frame.clear();
        if self.reference.len() < self.frame_samples {
            return;
        }
        for _ in 0..self.frame_samples {
            self.reference_frame.push(
                self.reference
                    .pop_front()
                    .expect("the queue length was checked"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aec::NoCanceller;
    use crate::aec3::Aec3Canceller;
    use crate::audio::{
        AudioDecoder, ENCODE_FRAME_SAMPLES, EncodeConfig, OpusPure, OpusPureEncoder, Pcm,
    };
    use crate::loopback::LoopbackRing;
    use crate::mic::MicMode;
    use crate::ns::{RnnoiseSuppressor, Suppressor};
    use crate::synthetic_send::ToneCapture;

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A capture that yields a fixed buffer once, then nothing, so a test feeds
    /// an exact number of samples.
    struct Burst {
        samples: Vec<f32>,
        rate: u32,
        channels: u16,
    }

    impl AudioCapture for Burst {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn channels(&self) -> u16 {
            self.channels
        }
        fn read(&mut self, out: &mut [f32]) -> usize {
            let n = out.len().min(self.samples.len());
            out[..n].copy_from_slice(&self.samples[..n]);
            self.samples.drain(..n);
            n
        }
        fn level(&self) -> f32 {
            0.0
        }
    }

    /// A sink that records what it was given. Returning `true` means "on the
    /// wire"; the encode and mute policy are what the pipeline tests check.
    #[derive(Default)]
    struct Counter {
        packets: Vec<(usize, u64)>,
        /// The full payload of each packet, so a test can decode what the far
        /// end would hear rather than only count it.
        payloads: Vec<Vec<u8>>,
        drop: bool,
    }

    impl PacketSink for Counter {
        fn write_audio(&mut self, packet: &[u8], rtp_ms: u64) -> bool {
            self.packets.push((packet.len(), rtp_ms));
            self.payloads.push(packet.to_vec());
            !self.drop
        }
    }

    fn encoder() -> Box<dyn AudioEncoder> {
        Box::new(OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder"))
    }

    fn pipeline(samples: Vec<f32>, channels: u16, mic: MicPolicy) -> SendPath {
        SendPath::new(
            Box::new(Burst {
                samples,
                rate: OPUS_RATE,
                channels,
            }),
            encoder(),
            Box::new(NoCanceller),
            mic,
        )
        .expect("pipeline")
    }

    #[test]
    fn one_second_is_framed_into_fifty_20ms_packets() {
        // One second plus one sample: the resampler needs the next sample to
        // interpolate the last one, so the extra sample is the live-call
        // condition, not a fudge.
        let mut p = pipeline(
            vec![0.1; OPUS_RATE as usize + ENCODE_FRAME_SAMPLES],
            1,
            MicPolicy::new(),
        );
        let mut sink = Counter::default();
        let sent = p.pump(&mut sink);
        assert_eq!(sent, 50, "one second at 20 ms per packet");
        assert_eq!(p.stats().frames, 50);
        assert_eq!(p.stats().muted, 0);
        assert_eq!(p.stats().encode_errors, 0);
        // The media clock stamps each packet 20 ms apart.
        assert_eq!(sink.packets.first().unwrap().1, 0);
        assert_eq!(sink.packets.last().unwrap().1, 980);
        assert!(sink.packets.iter().all(|(len, _)| *len > 0));
    }

    #[test]
    fn unmuted_silence_is_still_framed_because_dtx_is_off() {
        // The directive fixes DTX off: an unmuted but silent microphone still
        // sends a full-rate Opus packet every 20 ms, so the receiver never sees
        // a gap it has to conceal. A DTX-on encoder would return zero-length
        // packets here (or nothing), which the receiver would read as loss.
        let mut p = pipeline(
            vec![0.0; OPUS_RATE as usize + ENCODE_FRAME_SAMPLES],
            1,
            MicPolicy::new(),
        );
        let mut sink = Counter::default();
        let sent = p.pump(&mut sink);
        assert_eq!(sent, 50, "silence must not be thinned by DTX");
        assert_eq!(p.stats().muted, 0, "silence is not mute");
        assert_eq!(p.stats().encoded, 50);
        assert_eq!(p.stats().encode_errors, 0);
        assert!(
            sink.packets.iter().all(|(len, _)| *len > 0),
            "a DTX'd-away frame would encode to zero bytes"
        );
    }

    #[test]
    fn a_partial_frame_stays_buffered() {
        // One and a half frames (plus the resampler's held sample): one goes
        // out, the rest waits.
        let mut p = pipeline(
            vec![0.1; ENCODE_FRAME_SAMPLES + ENCODE_FRAME_SAMPLES / 2 + 2],
            1,
            MicPolicy::new(),
        );
        let mut sink = Counter::default();
        assert_eq!(p.pump(&mut sink), 1);
        assert!(
            !p.mono.is_empty() && p.mono.len() < ENCODE_FRAME_SAMPLES,
            "remainder is {}",
            p.mono.len()
        );
    }

    /// The opt-in 10 ms framing: the encoder's own frame size drives the send
    /// path, so one second is ~100 ten-ms packets (RTP stamps 10 ms apart), not
    /// the ~50 twenty-ms packets the default frames. This is the wiring the
    /// `OPENROOM_OPUS_FRAME_MS=10` benchmark measures; the product default is 20 ms.
    #[test]
    fn a_ten_ms_encoder_frames_twice_as_many_packets() {
        let cfg = EncodeConfig {
            frame_samples: OPUS_RATE as usize / 100, // 480 = 10 ms
            ..EncodeConfig::default()
        };
        let enc = Box::new(OpusPureEncoder::new(OPUS_RATE, 1, cfg).expect("encoder"));
        let mut p = SendPath::new(
            Box::new(Burst {
                samples: vec![0.1; OPUS_RATE as usize], // 1 s at 48 kHz
                rate: OPUS_RATE,
                channels: 1,
            }),
            enc,
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("pipeline");
        assert_eq!(p.frame_samples(), OPUS_RATE as usize / 100);
        let mut sink = Counter::default();
        let sent = p.pump(&mut sink);
        assert!((99..=100).contains(&sent), "sent {sent} 10 ms packets");
        let stamps: Vec<u64> = sink.packets.iter().map(|(_, ms)| *ms).collect();
        assert_eq!(&stamps[..3], &[0, 10, 20], "RTP stamps step by 10 ms");
    }

    #[test]
    fn stereo_is_downmixed_to_mono_before_framing() {
        let mut interleaved = Vec::with_capacity(1920 * 2);
        for i in 0..1920 {
            let s = (i as f32 * 0.01).sin();
            interleaved.push(s);
            interleaved.push(s);
        }
        let mut p = pipeline(interleaved, 2, MicPolicy::new());
        p.drain_capture();
        // 1920 frames in, one held for interpolation, 1919 out.
        assert!(
            (1918..=1920).contains(&p.mono.len()),
            "downmixed to {}",
            p.mono.len()
        );
    }

    #[test]
    fn a_44k1_capture_is_resampled_to_48k() {
        // 0.1 s at 44.1 kHz is 4410 frames; at 48 kHz that is 4800.
        let mut p = SendPath::new(
            Box::new(Burst {
                samples: vec![0.1; 4410],
                rate: 44_100,
                channels: 1,
            }),
            encoder(),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("pipeline");
        p.drain_capture();
        let got = p.mono.len();
        assert!(
            (got as i64 - 4800).abs() <= 2,
            "resampled to {got}, expected 4800"
        );
    }

    #[test]
    fn a_self_muted_frame_is_never_encoded_or_sent() {
        let mut mic = MicPolicy::new();
        mic.set_self_muted(true);
        let mut p = pipeline(vec![0.2; OPUS_RATE as usize + ENCODE_FRAME_SAMPLES], 1, mic);
        let mut sink = Counter::default();
        assert_eq!(p.pump(&mut sink), 0);
        assert!(sink.packets.is_empty());
        assert_eq!(p.stats().muted, 50);
        assert_eq!(p.stats().encoded, 0);
        assert_eq!(p.stats().frames, 50, "the clock still framed them");
    }

    /// The pump restructure W2-L6 introduced, pinned end to end. With system
    /// audio shared, a self-muted microphone must still put packets on the wire,
    /// because the loopback is summed *after* the mic's own DSP: a mic mute
    /// silences the voice without muting the share. Withdrawing the share — the
    /// mix disallowed at zero gain — must restore the old "nothing on the wire
    /// while muted" behaviour, and the recorder's send timeline must still
    /// advance so a recording does not develop a gap. A revert of the
    /// restructure fails this test; nothing else pins it.
    #[test]
    fn a_muted_mic_sends_the_shared_loopback_and_nothing_without_it() {
        let frame = ENCODE_FRAME_SAMPLES;

        // A recorder, so "the timeline still advances" is observed rather than
        // inferred from a counter.
        let dir = std::env::temp_dir().join(format!(
            "zr-send-loopback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let recorder = Recorder::create(dir.clone(), 8 * 1024 * 1024).expect("recorder");

        let mut mic = MicPolicy::new();
        mic.set_self_muted(true);
        let mut p =
            pipeline(vec![0.0; frame * 2 + 2], 1, mic).with_recorder(Some(recorder.clone()));

        // (i) Share allowed: seed the ring with known samples and install the
        // mix. The muted mic sends nothing on its own, so two packets can only
        // come from the loopback.
        let (mut producer, consumer) = LoopbackRing::new(4096).split();
        // A 440 Hz tone, not a DC constant: a real loopback signal. The Voip
        // encoder's SILK high-pass legitimately removes DC (decoded peak
        // 0.026 from a 0.25 DC seed), which says nothing about whether the
        // payload carries audio; a tone keeps that proof honest.
        let tone: Vec<f32> = (0..frame * 2)
            .map(|i| 0.25 * (std::f32::consts::TAU * 440.0 * i as f32 / OPUS_RATE as f32).sin())
            .collect();
        producer.push(&tone);
        p.set_loopback(Some(LoopbackMix::new(consumer)));
        p.set_loopback_allowed(true);

        let mut sink = Counter::default();
        assert_eq!(p.pump(&mut sink), 2, "the muted mic sent the loopback");
        assert_eq!(sink.packets.len(), 2);
        assert_eq!(p.stats().sent, 2);
        assert_eq!(p.stats().muted, 2, "both frames were muted");
        assert!(sink.packets.iter().all(|(len, _)| *len > 0));

        // The payloads carry real audio, not comfort noise: decode each and
        // require energy, which is what "the payload carries the loopback" means
        // on the wire.
        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut pcm = Pcm::new(OPUS_RATE, 1);
        for payload in &sink.payloads {
            let frames = decoder.decode(payload, &mut pcm).expect("decode");
            assert_eq!(frames, frame, "one 20 ms frame per packet");
            let peak = pcm.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.05, "the packet is silent: peak {peak}");
        }

        // (ii) Share withdrawn at zero gain: a fresh mix starts silent and is
        // never allowed, so it contributes nothing. The mic is still muted, so
        // no packet may reach the wire — the pre-W2-L6 behaviour — and the
        // recorder must still be fed so its timeline stays continuous.
        let (_, consumer) = LoopbackRing::new(4096).split();
        p.set_loopback(Some(LoopbackMix::new(consumer)));
        p.set_loopback_allowed(false);
        p.capture = Box::new(Burst {
            samples: vec![0.0; frame * 2 + 2],
            rate: OPUS_RATE,
            channels: 1,
        });

        let mut quiet = Counter::default();
        assert_eq!(p.pump(&mut quiet), 0, "nothing while muted and unshared");
        assert!(quiet.packets.is_empty());
        assert_eq!(p.stats().frames, 4, "the media clock still framed four");
        assert_eq!(p.stats().muted, 4);

        // The recorder saw all four frames — the two shared, then the two the
        // muted, unshared path still feeds as silence — so its timeline did not
        // stall when the wire went quiet.
        let send = recorder
            .finish()
            .stages
            .iter()
            .find(|s| s.name == "send")
            .map(|s| s.samples)
            .expect("the send stage exists");
        assert_eq!(send, (4 * frame) as u64, "the recorder timeline stalled");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unmute_resumes_at_the_media_clock_not_at_zero() {
        let mut p = pipeline(Vec::new(), 1, MicPolicy::new());
        let mut sink = Counter::default();
        // A second of muted audio first: the clock advances though nothing is
        // sent, so the first unmuted packet is stamped one second in — not 0,
        // which would tell the receiver time had gone backwards.
        p.mic_mut().set_self_muted(true);
        p.capture = Box::new(Burst {
            samples: vec![0.1; OPUS_RATE as usize + ENCODE_FRAME_SAMPLES],
            rate: OPUS_RATE,
            channels: 1,
        });
        p.pump(&mut sink);
        assert!(sink.packets.is_empty());
        p.mic_mut().set_self_muted(false);
        p.capture = Box::new(Burst {
            samples: vec![0.1; ENCODE_FRAME_SAMPLES + 2],
            rate: OPUS_RATE,
            channels: 1,
        });
        p.pump(&mut sink);
        assert!(!sink.packets.is_empty(), "the unmute sent nothing");
        assert_eq!(sink.packets[0].1, 1000, "resumed a second in, not at zero");
    }

    #[test]
    fn a_host_mute_in_an_allow_room_yields_to_a_self_unmute() {
        let mut mic = MicPolicy::new();
        mic.on_joined(MicMode::Allow);
        mic.on_host_mute(true, MicMode::Allow);
        let mut p = pipeline(vec![0.2; ENCODE_FRAME_SAMPLES + 2], 1, mic);
        let mut sink = Counter::default();
        assert_eq!(p.pump(&mut sink), 0, "host-muted");
        p.mic_mut().set_self_muted(false);
        p.capture = Box::new(Burst {
            samples: vec![0.2; ENCODE_FRAME_SAMPLES + 2],
            rate: OPUS_RATE,
            channels: 1,
        });
        assert_eq!(
            p.pump(&mut sink),
            1,
            "allow room: the self-unmute clears it"
        );
    }

    #[test]
    fn a_host_mute_in_a_strict_room_holds_against_a_self_unmute() {
        let mut mic = MicPolicy::new();
        mic.on_joined(MicMode::Strict);
        mic.on_host_mute(true, MicMode::Strict);
        let mut p = pipeline(vec![0.2; ENCODE_FRAME_SAMPLES + 2], 1, mic);
        p.mic_mut().set_self_muted(false);
        let mut sink = Counter::default();
        assert_eq!(p.pump(&mut sink), 0, "strict holds");
        assert_eq!(p.stats().muted, 1);
    }

    #[test]
    fn a_sink_that_drops_is_not_counted_as_sent() {
        let mut p = pipeline(vec![0.1; ENCODE_FRAME_SAMPLES + 2], 1, MicPolicy::new());
        let mut sink = Counter {
            drop: true,
            ..Counter::default()
        };
        assert_eq!(p.pump(&mut sink), 0);
        assert_eq!(p.stats().encoded, 1);
        assert_eq!(p.stats().sent, 0);
    }

    #[test]
    fn the_reference_queue_is_bounded() {
        let mut p = pipeline(Vec::new(), 1, MicPolicy::new());
        p.push_reference(&vec![0.05f32; REFERENCE_QUEUE_CAP + 500]);
        assert_eq!(p.reference.len(), REFERENCE_QUEUE_CAP);
    }

    #[test]
    fn the_reference_leaves_one_frame_per_frame_even_when_muted() {
        let mut mic = MicPolicy::new();
        mic.set_self_muted(true);
        let mut p = pipeline(vec![0.1; ENCODE_FRAME_SAMPLES * 2 + 2], 1, mic);
        p.push_reference(&vec![0.05f32; ENCODE_FRAME_SAMPLES * 2]);
        let mut sink = Counter::default();
        p.pump(&mut sink);
        assert!(p.reference.is_empty(), "the reference stayed aligned");
    }

    #[test]
    fn a_capture_with_three_channels_is_refused() {
        let err = SendPath::new(
            Box::new(Burst {
                samples: Vec::new(),
                rate: OPUS_RATE,
                channels: 3,
            }),
            encoder(),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .err()
        .expect("refused");
        assert!(err.contains("3 channels"), "{err}");
    }

    #[test]
    fn the_synthetic_tone_survives_framing_with_its_level() {
        // The real source, at the product rate: a tone is the one capture whose
        // level is known, so a framing bug that silenced or scaled it shows up.
        // Read past the 500 ms startup fade (whose opening is silent by design)
        // and measure the tail the product would actually send.
        let mut tone = ToneCapture::a440();
        let post_fade = 4_800;
        let mut p = SendPath::new(
            Box::new(Burst {
                samples: {
                    let mut buf = vec![0.0f32; crate::fade::FADE_TOTAL_SAMPLES + post_fade];
                    let n = tone.read(&mut buf);
                    buf.truncate(n);
                    buf
                },
                rate: tone.sample_rate(),
                channels: tone.channels(),
            }),
            encoder(),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("pipeline");
        p.drain_capture();
        assert!(p.mono.len() >= ENCODE_FRAME_SAMPLES);
        let start = p.mono.len().saturating_sub(post_fade);
        let tail: Vec<f32> = p.mono.iter().skip(start).copied().collect();
        let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(rms > 0.05, "the tone lost its level in framing: rms {rms}");
    }

    #[test]
    fn the_test_pipeline_uses_the_headset_only_control() {
        // The library seam takes any canceller; the `pipeline()` test helper
        // builds it with `NoCanceller`. The product default (pure-Rust AEC3) is
        // chosen in `openroom-desktop`, not here.
        let p = pipeline(Vec::new(), 1, MicPolicy::new());
        assert_eq!(p.canceller_name(), "headset-only");
    }

    /// A capture that hands out at most `step` samples per `read`, so each pump
    /// drains exactly one frame and a test can hold reference and capture in
    /// lockstep.
    struct Chunk {
        samples: Vec<f32>,
        rate: u32,
        channels: u16,
        step: usize,
    }

    impl AudioCapture for Chunk {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn channels(&self) -> u16 {
            self.channels
        }
        fn read(&mut self, out: &mut [f32]) -> usize {
            let n = out.len().min(self.step).min(self.samples.len());
            out[..n].copy_from_slice(&self.samples[..n]);
            self.samples.drain(..n);
            n
        }
        fn level(&self) -> f32 {
            0.0
        }
    }

    /// A capture that reports a fixed device backlog and ring-drop count, so the
    /// connected-only peak can be driven without a sound card.
    struct Backlog {
        queued: u32,
        dropped: u64,
    }

    impl AudioCapture for Backlog {
        fn sample_rate(&self) -> u32 {
            OPUS_RATE
        }
        fn channels(&self) -> u16 {
            1
        }
        fn read(&mut self, _out: &mut [f32]) -> usize {
            0
        }
        fn level(&self) -> f32 {
            0.0
        }
        fn queued_frames(&self) -> u32 {
            self.queued
        }
        fn dropped_samples(&self) -> u64 {
            self.dropped
        }
    }

    /// The device ring saturating *before* the session connects is a startup
    /// artefact — the audio it holds cannot be sent yet — so it must not set the
    /// connected-only peak a report reads for the runtime. The since-open peak
    /// still shows it, and the ring's own drop count is carried separately from
    /// the app queue's `capture_overrun`, which is the blind spot the new counter
    /// closes.
    #[test]
    fn a_pre_connect_capture_burst_does_not_set_the_connected_peak() {
        let mut p = SendPath::new(
            Box::new(Backlog {
                queued: 8192,
                dropped: 3,
            }),
            encoder(),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("pipeline");
        let mut sink = Counter::default();

        // Pre-connect: the whole 8192-frame ring is backlog. 8192/48000 = 170 ms.
        p.set_connected(false);
        p.pump(&mut sink);
        let before = p.stats();
        assert_eq!(
            before.capture_queue_ms_max, 170,
            "the since-open peak missed a full ring"
        );
        assert_eq!(
            before.capture_queue_ms_max_connected, 0,
            "a pre-connect burst leaked into the connected peak"
        );
        assert_eq!(before.device_dropped, 3);
        assert_eq!(
            before.capture_overrun, 0,
            "the app queue reported an overrun it did not have"
        );

        // Connected: the same backlog now counts as a runtime spike.
        p.set_connected(true);
        p.pump(&mut sink);
        let after = p.stats();
        assert_eq!(after.capture_queue_ms_max_connected, 170);
        assert_eq!(after.capture_queue_ms_max, 170);
    }

    #[test]
    fn the_device_delay_given_at_open_is_reported_in_ms() {
        let p = pipeline(Vec::new(), 1, MicPolicy::new()).with_device_delay(960);
        assert!((p.device_delay_ms() - 20.0).abs() < 0.001);
        // No estimate has been fed yet, and "none" is not "0 ms".
        assert_eq!(p.estimated_delay_ms(), None);
    }

    #[test]
    fn the_estimator_tracks_the_real_play_to_capture_delay_from_playback_reference() {
        // The pipeline-level form of F2: the speaker's mixed block is pushed back
        // as the reference (here as interleaved stereo, the product's shape),
        // the microphone returns it `delay` frames late, and the live estimate
        // must find that delay. Nothing is hard-coded.
        let frame = ENCODE_FRAME_SAMPLES;
        let delay = frame; // one 20 ms frame
        let seconds = 4;
        let reference = crate::aec::speech_like(OPUS_RATE as usize * seconds, 17);
        // Capture[frame n] holds the reference of frame n-1: a delay of one frame.
        let mut capture = vec![0.0f32; delay];
        capture.extend_from_slice(&reference);

        let mut p = SendPath::new(
            Box::new(Chunk {
                samples: capture,
                rate: OPUS_RATE,
                channels: 1,
                step: frame,
            }),
            encoder(),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("pipeline");
        let mut sink = Counter::default();
        let frames = reference.len() / frame;
        for i in 0..frames {
            // The played block, interleaved to two channels (downmix path).
            let mono = &reference[i * frame..(i + 1) * frame];
            let mut stereo = Vec::with_capacity(mono.len() * 2);
            for &s in mono {
                stereo.push(s);
                stereo.push(s);
            }
            p.push_playback(&stereo, OPUS_RATE, 2);
            p.pump(&mut sink);
        }
        let est = p.estimated_delay_ms().expect("no estimate after 4 s");
        let expected = delay as f64 / f64::from(OPUS_RATE) * 1000.0;
        assert!(
            (est - expected).abs() < 2.0,
            "estimated {est:.2} ms, expected {expected:.2} ms"
        );
    }

    #[test]
    fn a_silent_far_end_leaves_the_estimate_unset() {
        // Near-end only (or no far end at all): there is nothing to correlate
        // against, so the estimator must say "none" rather than invent a lag.
        let frame = ENCODE_FRAME_SAMPLES;
        let capture = crate::aec::speech_like(OPUS_RATE as usize * 2, 5);
        let mut p = SendPath::new(
            Box::new(Chunk {
                samples: capture,
                rate: OPUS_RATE,
                channels: 1,
                step: frame,
            }),
            encoder(),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("pipeline");
        let mut sink = Counter::default();
        for _ in 0..(2 * 50) {
            p.push_reference(&vec![0.0f32; frame]);
            p.pump(&mut sink);
        }
        assert_eq!(p.estimated_delay_ms(), None);
    }

    #[test]
    fn an_opt_in_canceller_is_re_aligned_from_the_live_estimate() {
        // The send path hands a settled estimate to whatever canceller is wired.
        // The default ignores it; an NLMS aligned to `delay` must report the new
        // value after the estimate settles, which is what "passed to any opt-in
        // canceller" means in code.
        let frame = ENCODE_FRAME_SAMPLES;
        let delay = frame;
        let reference = crate::aec::speech_like(OPUS_RATE as usize * 3, 3);
        let mut capture = vec![0.0f32; delay];
        capture.extend_from_slice(&reference);
        let mut p = SendPath::new(
            Box::new(Chunk {
                samples: capture,
                rate: OPUS_RATE,
                channels: 1,
                step: frame,
            }),
            encoder(),
            Box::new(crate::aec::Nlms::new(0, 32)),
            MicPolicy::new(),
        )
        .expect("pipeline");
        let mut sink = Counter::default();
        for i in 0..(reference.len() / frame) {
            p.push_reference(&reference[i * frame..(i + 1) * frame]);
            p.pump(&mut sink);
        }
        assert_eq!(p.canceller_name(), "nlms");
        // The estimator settled on ~20 ms; it must have reached the canceller.
        let est = p.estimated_delay_ms().expect("no estimate");
        assert!((est - 20.0).abs() < 2.0, "estimate {est:.2} ms");
        assert_eq!(p.canceller.delay_frames(), delay);
    }

    /// A canceller that records every sample it is handed, then adds a constant
    /// to each — so a spy suppressor downstream can prove it saw the canceller's
    /// output, not the capture.
    struct SpyCanceller {
        seen: Arc<Mutex<Vec<f32>>>,
    }

    impl EchoCanceller for SpyCanceller {
        fn name(&self) -> &'static str {
            "spy"
        }
        fn delay_frames(&self) -> usize {
            0
        }
        fn process(&mut self, mic: &mut [f32], _reference: &[f32]) {
            self.seen
                .lock()
                .expect("the spy is not poisoned")
                .extend_from_slice(mic);
            for s in mic.iter_mut() {
                *s += 0.25;
            }
        }
    }

    /// A mid-meeting microphone swap hands the send path a new device under the
    /// same meeting. Everything derived from the old device must follow it: the
    /// resampler's width, the canceller opened with it, the play-to-capture
    /// estimate (re-seeded, not inherited), and the fade-in. The participant's
    /// mute is not device state and must survive. A capture the path cannot mix
    /// is refused without disturbing the working one.
    #[test]
    fn a_swapped_capture_rebuilds_what_depends_on_the_device() {
        let mut path = SendPath::new(
            Box::new(Burst {
                samples: vec![0.0; 960],
                rate: 48_000,
                channels: 1,
            }),
            encoder(),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("send path");
        assert_eq!(path.capture_format(), (48_000, 1));
        assert_eq!(path.resampler.src_ch(), 1);
        path.mic_mut().set_self_muted(true);
        path.set_device_delay(480);

        let spy = Arc::new(Mutex::new(Vec::new()));
        path.swap_capture(
            Box::new(Burst {
                samples: vec![0.0; 960],
                rate: 44_100,
                channels: 2,
            }),
            Box::new(SpyCanceller {
                seen: Arc::clone(&spy),
            }),
            480,
        )
        .expect("a stereo 44.1 kHz capture is mixable");

        assert_eq!(path.capture_format(), (44_100, 2));
        assert_eq!(
            path.canceller_name(),
            "spy",
            "the canceller was not swapped"
        );
        assert_eq!(
            path.resampler.src_ch(),
            2,
            "the resampler still expects mono"
        );
        assert!(
            path.mic().self_muted(),
            "the swap cleared the participant's mute"
        );
        assert_eq!(path.device_delay_ms(), 10.0);
        assert_eq!(
            path.estimated_delay_ms(),
            None,
            "the old device's delay estimate survived the swap"
        );
        assert!(
            !path.fadein_done(),
            "the fade-in must restart on a fresh device"
        );

        // Refused: a width the send path cannot mix, and a device with no rate.
        // Neither may replace a capture that is working.
        let err = path
            .swap_capture(
                Box::new(Burst {
                    samples: Vec::new(),
                    rate: 48_000,
                    channels: 3,
                }),
                Box::new(NoCanceller),
                0,
            )
            .unwrap_err();
        assert!(err.contains("3 channels"), "{err}");
        let err = path
            .swap_capture(
                Box::new(Burst {
                    samples: Vec::new(),
                    rate: 0,
                    channels: 1,
                }),
                Box::new(NoCanceller),
                0,
            )
            .unwrap_err();
        assert!(err.contains("no sample rate"), "{err}");
        assert_eq!(
            path.capture_format(),
            (44_100, 2),
            "a refused swap replaced the working capture"
        );
        assert_eq!(path.canceller_name(), "spy");
    }

    /// A suppressor that records the first sample of every frame and changes
    /// nothing, so a test can read what the stage before it produced.
    #[derive(Default)]
    struct SpySuppressor {
        seen: Arc<Mutex<Vec<f32>>>,
    }

    impl Suppressor for SpySuppressor {
        fn name(&self) -> &'static str {
            "spy"
        }
        fn process(&mut self, frame: &mut [f32]) {
            // A bounded spin, so `Instant::elapsed` reads a nonzero number of
            // microseconds per frame: a no-op suppressor would leave the summed
            // time at zero and make a stats test unable to tell "timed" from
            // "never accumulated".
            let mut acc = frame[0];
            for _ in 0..20_000 {
                acc = std::hint::black_box(acc * 1.000_000_1 + 1.0e-9);
            }
            std::hint::black_box(acc);
            self.seen
                .lock()
                .expect("the spy is not poisoned")
                .push(frame[0]);
        }
    }

    /// Noise suppression runs after the canceller and before the encoder: the
    /// canceller sees the capture and the suppressor sees the canceller's
    /// output, so the order is the one a listener depends on.
    #[test]
    fn noise_suppression_runs_after_echo_cancellation() {
        let canceller_seen = Arc::new(Mutex::new(Vec::new()));
        let ns_seen = Arc::new(Mutex::new(Vec::new()));
        let mut p = SendPath::new(
            Box::new(Burst {
                samples: vec![0.1; 30_000],
                rate: OPUS_RATE,
                channels: 1,
            }),
            encoder(),
            Box::new(SpyCanceller {
                seen: canceller_seen.clone(),
            }),
            MicPolicy::new(),
        )
        .expect("pipeline")
        .with_suppressor(Box::new(SpySuppressor {
            seen: ns_seen.clone(),
        }));
        let mut sink = Counter::default();
        p.pump(&mut sink);

        // The last frame is past the 500 ms fade. The capture is a constant
        // 0.1, which the always-on DC blocker (Phase 2) has removed by then,
        // so the canceller sees ~0 before NS (this assertion was 0.1 before
        // the blocker existed; a constant is exactly what it removes).
        let pre = *canceller_seen
            .lock()
            .expect("not poisoned")
            .last()
            .expect("the canceller ran");
        assert!(
            pre.abs() < 1e-3,
            "the canceller saw {pre} before NS, want the DC-blocked constant ~0"
        );

        let post = *ns_seen
            .lock()
            .expect("not poisoned")
            .last()
            .expect("the suppressor ran");
        assert!(
            (post - 0.25).abs() < 1e-6,
            "the suppressor saw {post} after the AEC added 0.25 to ~0, want 0.25"
        );

        let calls = ns_seen.lock().expect("not poisoned").len() as u64;
        assert_eq!(calls, p.stats().frames, "one suppressor call per frame");
    }

    /// Past the startup fade a tone passes through the no-op canceller and
    /// suppressor untouched in level: the steady state is preserved. (A
    /// constant capture no longer qualifies as "untouched" since Phase 2:
    /// the always-on DC blocker removes it by design, which the DC tests
    /// below pin directly.)
    #[test]
    fn the_steady_state_passes_through_untouched() {
        let samples: Vec<f32> = (0..30_000)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / OPUS_RATE as f32).sin())
            .collect();
        let mut p = pipeline(samples, 1, MicPolicy::new());
        let mut sink = Counter::default();
        p.pump(&mut sink);
        assert_eq!(p.frame.len(), ENCODE_FRAME_SAMPLES);
        let rms = (p.frame.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>()
            / p.frame.len() as f64)
            .sqrt();
        let want = 0.5 / std::f64::consts::SQRT_2;
        let ratio_db = 20.0 * (rms / want).log10();
        assert!(
            ratio_db.abs() <= 1.0,
            "the last frame drifted from the capture level: {ratio_db:+.2} dB (rms {rms:.4}, want {want:.4})"
        );
        assert!(
            p.fadein_done(),
            "30000 samples is past the 24000-sample fade"
        );
    }

    /// The NS counters count suppressor calls and their summed time.
    #[test]
    fn the_ns_stats_count_suppressor_frames() {
        // A whole second, so there are many frames and `ns_us_avg` is a real
        // division rather than the trivially-equal `sum / 1`. The spy does
        // measurable work, so a sum of zero would mean the time was never
        // accumulated, not that the work was free.
        let mut p = pipeline(
            vec![0.1; OPUS_RATE as usize + ENCODE_FRAME_SAMPLES],
            1,
            MicPolicy::new(),
        )
        .with_suppressor(Box::new(SpySuppressor::default()));
        assert_eq!(p.suppressor_name(), "spy");

        let idle = p.stats();
        assert_eq!((idle.ns_frames, idle.ns_us_sum), (0, 0));

        let mut sink = Counter::default();
        let frames = p.pump(&mut sink);
        assert!(
            frames > 1,
            "the test needs more than one frame, got {frames}"
        );

        let s = p.stats();
        assert_eq!(s.ns_frames, frames as u64, "one suppressor call per frame");
        assert!(s.ns_us_sum > 0, "the suppressor's work was not timed");
        assert!(
            s.ns_us_sum >= idle.ns_us_sum,
            "the summed time went backwards"
        );
        assert_eq!(
            p.ns_us_avg(),
            s.ns_us_sum as f64 / s.ns_frames as f64,
            "the reported mean is the sum over the frames"
        );
    }

    /// The shipped default does no suppression work, so it reports no time.
    #[test]
    fn the_default_suppressor_is_off_and_free() {
        let p = pipeline(Vec::new(), 1, MicPolicy::new());
        assert_eq!(p.suppressor_name(), "off");
        assert_eq!(p.ns_us_avg(), 0.0);
    }

    /// The fade covers the first half second and then reports itself done.
    #[test]
    fn the_startup_fade_covers_the_first_half_second() {
        let mut p = pipeline(vec![0.5; 30_000], 1, MicPolicy::new());
        assert_eq!(p.fadein_remaining_ms(), 500);
        assert!(!p.fadein_done());
        let mut sink = Counter::default();
        p.pump(&mut sink);
        assert!(p.fadein_done());
        assert_eq!(p.fadein_remaining_ms(), 0);
    }

    /// A canceller that counts its calls, keeps the last reference it saw, and
    /// optionally does measurable bounded work, so the mute/order/stats tests do
    /// not depend on AEC3's own behaviour.
    #[derive(Clone, Default)]
    struct ProbeState {
        calls: Arc<AtomicUsize>,
        last_ref: Arc<Mutex<Vec<f32>>>,
    }

    struct ProbeCanceller {
        state: ProbeState,
        spin: bool,
    }

    impl EchoCanceller for ProbeCanceller {
        fn name(&self) -> &'static str {
            "probe"
        }
        fn delay_frames(&self) -> usize {
            0
        }
        fn process(&mut self, mic: &mut [f32], reference: &[f32]) {
            self.state.calls.fetch_add(1, Ordering::Relaxed);
            *self.state.last_ref.lock().expect("not poisoned") = reference.to_vec();
            if self.spin {
                // A bounded spin, so `Instant::elapsed` reads a nonzero number of
                // microseconds per frame — the same shape as `SpySuppressor`.
                let mut acc = mic.first().copied().unwrap_or(0.0);
                for _ in 0..20_000 {
                    acc = std::hint::black_box(acc * 1.000_000_1 + 1.0e-9);
                }
                std::hint::black_box(acc);
            }
        }
    }

    /// The canceller runs on every framed frame, including muted ones: AEC3 is
    /// stateful across the render+capture pair, so a mute must not skip it.
    #[test]
    fn the_canceller_runs_every_frame_even_when_muted() {
        let frame = ENCODE_FRAME_SAMPLES;
        let mut mic = MicPolicy::new();
        mic.set_self_muted(true);
        let state = ProbeState::default();
        let mut p = SendPath::new(
            Box::new(Burst {
                samples: vec![0.1; frame * 2 + 2],
                rate: OPUS_RATE,
                channels: 1,
            }),
            encoder(),
            Box::new(ProbeCanceller {
                state: state.clone(),
                spin: false,
            }),
            mic,
        )
        .expect("pipeline");
        let mut sink = Counter::default();
        p.pump(&mut sink);

        assert_eq!(p.stats().frames, 2, "two framed frames");
        assert_eq!(p.stats().muted, 2, "both were muted");
        assert_eq!(
            state.calls.load(Ordering::Relaxed),
            2,
            "the canceller must run on both muted frames"
        );
        assert_eq!(p.stats().aec_frames, 2, "both were counted");
    }

    /// Even while muted, the canceller is fed the far-end reference, so its
    /// window stays aligned with what the speaker kept playing.
    #[test]
    fn the_canceller_sees_the_reference_while_muted() {
        let frame = ENCODE_FRAME_SAMPLES;
        let mut mic = MicPolicy::new();
        mic.set_self_muted(true);
        let state = ProbeState::default();
        let mut p = SendPath::new(
            Box::new(Burst {
                samples: vec![0.1; frame * 2 + 2],
                rate: OPUS_RATE,
                channels: 1,
            }),
            encoder(),
            Box::new(ProbeCanceller {
                state: state.clone(),
                spin: false,
            }),
            mic,
        )
        .expect("pipeline");
        let mut sink = Counter::default();

        // Two distinct reference frames: the second must be the last one the
        // canceller saw, proving the reference flows on a muted frame too.
        p.push_reference(&vec![0.05f32; frame]);
        p.push_reference(&vec![0.07f32; frame]);
        p.pump(&mut sink);

        let last = state.last_ref.lock().expect("not poisoned").clone();
        assert_eq!(last.len(), frame, "the canceller saw no reference");
        assert!(
            last.iter().all(|&s| (s - 0.07).abs() < 1e-6),
            "the canceller did not see the pushed reference: {:?}",
            &last[..last.len().min(4)]
        );
    }

    /// The canceller is fed one reused reference buffer, not a fresh `Vec` per
    /// frame. The old `take_reference` allocated a `Vec` on every frame; the
    /// replacement clears and refills `reference_frame`, whose capacity is fixed
    /// at construction. A probe canceller records the address of the reference
    /// slice it receives, so a regression that allocates per frame moves that
    /// address — a media-thread allocation no other gate would catch, because
    /// the zero-alloc test calls `Aec3Canceller` directly and never enters
    /// `SendPath::pump`.
    #[test]
    fn the_reference_frame_buffer_is_reused_across_frames() {
        struct PtrProbe(Arc<Mutex<Vec<usize>>>);
        impl EchoCanceller for PtrProbe {
            fn name(&self) -> &'static str {
                "ptr-probe"
            }
            fn delay_frames(&self) -> usize {
                0
            }
            fn process(&mut self, _mic: &mut [f32], reference: &[f32]) {
                assert!(!reference.is_empty(), "the probe saw no reference");
                self.0
                    .lock()
                    .expect("not poisoned")
                    .push(reference.as_ptr() as usize);
            }
        }

        let frame = ENCODE_FRAME_SAMPLES;
        let frames = 4;
        let ptrs = Arc::new(Mutex::new(Vec::new()));
        let mut p = SendPath::new(
            // A capture long enough that one pump frames all `frames` frames, so
            // the probe sees several references on the media-thread path.
            Box::new(Burst {
                samples: vec![0.1; frame * frames],
                rate: OPUS_RATE,
                channels: 1,
            }),
            encoder(),
            Box::new(PtrProbe(Arc::clone(&ptrs))),
            MicPolicy::new(),
        )
        .expect("pipeline");

        assert!(
            p.reference_frame.capacity() >= frame,
            "the reference buffer was not pre-sized to a frame"
        );
        for _ in 0..=frames {
            p.push_reference(&vec![0.05f32; frame]);
        }

        let mut sink = Counter::default();
        p.pump(&mut sink);

        let ptrs = ptrs.lock().expect("not poisoned").clone();
        assert!(
            ptrs.len() >= 2,
            "the probe saw only {} frames, not enough to test reuse",
            ptrs.len()
        );
        assert!(
            ptrs.iter().all(|&q| q == ptrs[0]),
            "the reference buffer moved between frames: {ptrs:?}"
        );
        assert_eq!(
            p.reference_frame.as_ptr() as usize,
            ptrs[0],
            "the canceller was not fed the struct's own reference buffer"
        );
    }

    /// The AEC stats count every processed frame and time the canceller's work.
    #[test]
    fn aec_stats_count_processed_frames() {
        let state = ProbeState::default();
        let mut p = SendPath::new(
            Box::new(Burst {
                samples: vec![0.1; OPUS_RATE as usize + ENCODE_FRAME_SAMPLES],
                rate: OPUS_RATE,
                channels: 1,
            }),
            encoder(),
            Box::new(ProbeCanceller {
                state: state.clone(),
                spin: true,
            }),
            MicPolicy::new(),
        )
        .expect("pipeline");

        let idle = p.stats();
        assert_eq!((idle.aec_frames, idle.aec_us_sum), (0, 0));
        assert_eq!(p.aec_us_avg(), 0.0);

        let mut sink = Counter::default();
        p.pump(&mut sink);

        let s = p.stats();
        assert!(s.frames > 1, "need more than one frame, got {}", s.frames);
        assert_eq!(s.aec_frames, s.frames, "the canceller ran on every frame");
        assert_eq!(state.calls.load(Ordering::Relaxed), s.frames as usize);
        assert!(s.aec_us_sum > 0, "the canceller's work was not timed");
        assert_eq!(
            p.aec_us_avg(),
            s.aec_us_sum as f64 / s.aec_frames as f64,
            "the reported mean is the sum over the frames"
        );
    }

    /// A non-finite capture is sanitized by the AEC3 canceller before sonora
    /// sees it, so nothing non-finite reaches the encoder.
    #[test]
    fn a_non_finite_capture_is_sanitized() {
        let frame = ENCODE_FRAME_SAMPLES;
        let mut samples = vec![0.0f32; frame + 2];
        for (i, s) in samples.iter_mut().enumerate() {
            *s = match i % 4 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                2 => f32::NEG_INFINITY,
                _ => 0.2,
            };
        }
        let mut p = SendPath::new(
            Box::new(Burst {
                samples,
                rate: OPUS_RATE,
                channels: 1,
            }),
            encoder(),
            Box::new(Aec3Canceller::new(2_880)),
            MicPolicy::new(),
        )
        .expect("pipeline");
        // A matching reference so the canceller processes the whole frame.
        p.push_reference(&vec![0.1f32; frame]);
        let mut sink = Counter::default();
        p.pump(&mut sink);

        assert!(
            p.frame.iter().all(|s| s.is_finite()),
            "a non-finite sample reached the encoder: {:?}",
            p.frame.iter().find(|s| !s.is_finite())
        );
    }

    /// The two DSP stages run in order on the real AEC3 + RNNoise path: the
    /// canceller is `aec3`, the suppressor is `rnnoise`, and the signal survives
    /// both to the frame the encoder receives. Thresholds are loose on purpose.
    #[test]
    fn aec3_and_rnnoise_run_in_order() {
        let frame = ENCODE_FRAME_SAMPLES;
        let total = OPUS_RATE as usize * 2;
        let reference = crate::aec::speech_like(total, 21);
        let capture = crate::aec::speech_like(total, 22);

        let mut p = SendPath::new(
            Box::new(Chunk {
                samples: capture,
                rate: OPUS_RATE,
                channels: 1,
                step: frame,
            }),
            encoder(),
            Box::new(Aec3Canceller::new(2_880)),
            MicPolicy::new(),
        )
        .expect("pipeline")
        .with_suppressor(Box::new(RnnoiseSuppressor::new()));

        assert_eq!(p.canceller_name(), "aec3");
        assert_eq!(p.suppressor_name(), "rnnoise");

        let mut sink = Counter::default();
        let frames = total / frame;
        for i in 0..frames {
            p.push_reference(&reference[i * frame..(i + 1) * frame]);
            p.pump(&mut sink);
        }

        assert!(p.stats().frames > 0, "no frame was processed");
        assert!(
            p.frame.iter().any(|&s| s.is_finite() && s.abs() > 1e-6),
            "the last frame is silent: the signal did not survive the chain"
        );
    }

    #[test]
    fn the_dc_blocker_removes_dc_and_preserves_a_1khz_tone() {
        // DC offset: after the one-pole settles (tau is ~95 samples at
        // 80 Hz / 48 kHz), the tail must be down more than 20 dB.
        let mut dc = DcBlocker::default();
        let dc_out: Vec<f32> = (0..4_800).map(|_| dc.process(0.25)).collect();
        let tail_rms = |xs: &[f32]| -> f64 {
            (xs.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / xs.len() as f64).sqrt()
        };
        let tail = tail_rms(&dc_out[3_840..]);
        assert!(
            tail < 0.025,
            "DC tail rms {tail:.5} is not down 20 dB from the 0.25 offset"
        );
        // 1 kHz tone: settled RMS within 1 dB of the input sine RMS.
        let mut tone = DcBlocker::default();
        let tone_out: Vec<f32> = (0..4_800)
            .map(|i| {
                let s = 0.3
                    * (2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / OPUS_RATE as f32).sin();
                tone.process(s)
            })
            .collect();
        let got = tail_rms(&tone_out[2_400..]);
        let want = 0.3 / std::f64::consts::SQRT_2;
        let ratio_db = 20.0 * (got / want).log10();
        assert!(
            ratio_db.abs() < 1.0,
            "1 kHz tone moved {ratio_db:+.2} dB through the DC blocker"
        );
    }

    #[test]
    fn drain_capture_dc_blocks_regardless_of_the_canceller() {
        // Through the real drain with the headset-only canceller (the
        // helper pipeline): a DC offset under a 1 kHz tone must come out
        // as the tone alone in the settled tail. The startup fade is
        // over by then, so what remains is the blocker's doing.
        let samples: Vec<f32> = (0..OPUS_RATE as usize + ENCODE_FRAME_SAMPLES)
            .map(|i| {
                0.25 + 0.3
                    * (2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / OPUS_RATE as f32).sin()
            })
            .collect();
        let mut p = pipeline(samples, 1, MicPolicy::new());
        p.drain_capture();
        let len = p.mono.len();
        let tail: Vec<f32> = p.mono.iter().skip(len - 960).copied().collect();
        let mean: f32 = tail.iter().sum::<f32>() / tail.len() as f32;
        assert!(mean.abs() < 0.02, "DC survived the drain: mean {mean:.4}");
        let rms =
            (tail.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / tail.len() as f64).sqrt();
        let want = 0.3 / std::f64::consts::SQRT_2;
        let ratio_db = 20.0 * (rms / want).log10();
        assert!(
            ratio_db.abs() < 1.0,
            "the tone under the DC offset moved {ratio_db:+.2} dB in the drain"
        );
    }

    #[test]
    fn the_send_limiter_bends_hot_signals_and_leaves_speech_untouched() {
        // Function level: a 2.0-amplitude hot signal must come back below
        // 0.99 in magnitude, and a speech-level signal below the knee
        // must be bit-identical.
        let mut hot = vec![2.0f32, -2.0, 1.5, -1.2];
        apply_send_limiter(&mut hot);
        assert!(
            hot.iter().all(|s| s.abs() < 0.99),
            "hot samples not limited below 0.99: {hot:?}"
        );
        let speech = vec![0.0f32, 0.5, -0.5, 0.9, -0.9];
        let mut untouched = speech.clone();
        apply_send_limiter(&mut untouched);
        assert_eq!(untouched, speech, "below-knee samples must be identity");

        // Pump level: a hot 440 Hz capture reaches the encoder limited.
        // The last frame is past the startup fade, at full hot amplitude.
        let samples: Vec<f32> = (0..OPUS_RATE as usize + ENCODE_FRAME_SAMPLES)
            .map(|i| 2.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / OPUS_RATE as f32).sin())
            .collect();
        let mut p = pipeline(samples, 1, MicPolicy::new());
        let mut sink = Counter::default();
        p.pump(&mut sink);
        let peak = p.frame.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak < 0.99,
            "the frame handed to the encoder peaked at {peak} past the limiter"
        );
        assert!(
            peak > 0.9,
            "the limiter gutted the hot frame instead of bending it: peak {peak}"
        );
    }
}
