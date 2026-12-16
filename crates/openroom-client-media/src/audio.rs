//! Audio coding: one Opus packet in, one PCM buffer out — and back again.
//!
//! The transport hands over Opus packets exactly as the publisher sent them,
//! one per RTP timestamp (WebRTC carries 20 ms frames; 10 and 60 ms are legal).
//! Turning those into samples is a separate step from receiving them, with its
//! own failure modes, so — as with video — it has its own module, trait and
//! tests: a transport bug must not be mistakable for a codec bug. The send path
//! is the same boundary in reverse: [`AudioEncoder`] turns a captured 20 ms
//! frame into one Opus packet, and the two traits share the [`opus_pure`] codec
//! and its fixed [`OPUS_RATE`].
//!
//! # Why a pure-Rust codec, and not libopus
//!
//! Opus is Xiph's format and libopus is its reference; the M0 inventory
//! therefore listed `libopus` (via `audiopus`) as the expected M2 dependency and
//! said "no mature pure-Rust Opus decoder; re-check before linking". The
//! re-check answered differently: [`opus_pure`] is a complete Opus codec —
//! encoder and decoder for SILK, CELT and hybrid, every frame size — written in
//! Rust, with no C, no `build.rs`, no FFI and no dependencies at all, and its
//! own tests hold it byte-exact against libopus 1.6.1 where the format allows.
//! Its licence is BSD-3, the same class as libopus's, so nothing about the
//! licence argument changes. What changes is the cost of shipping: libopus is a
//! system library this project would have to require (and a `pkg-config` step,
//! and a native entry in the inventory), while this crate is one line in
//! `Cargo.toml` that cross-compiles wherever Rust does. That is worth more here
//! than the last few percent of libopus's decode speed, and it is the one
//! dependency M2 expected to have to link natively that it now does not.
//!
//! # One decoder per stream
//!
//! Opus decoder state — the SILK LPC history, the CELT overlap — belongs to a
//! *stream*, not to a session. A [`AudioDecoder`] therefore belongs to one
//! participant's audio, and sharing one across two participants would decode
//! garbage the moment their packets interleaved. The same property the video
//! decoder has, for the same reason.
//!
//! # Loss is not an error
//!
//! Audio is self-contained per packet: there is no keyframe, so a lost packet
//! does not poison the stream the way a lost video reference does. Opus has
//! packet-loss concealment built in — decode an *empty* slice and the decoder
//! extrapolates from its history — so [`AudioDecoder::decode`] treats an empty
//! packet as concealment and returns samples, not an error. The caller's job is
//! to notice the gap (the session reports `contiguous`) and pass `&[]`.

use opus_pure::{
    Application, Bandwidth, Error as PureError, OpusDecoder as Pure, OpusEncoder as PureEncoder,
    RateControl, Signal,
};

/// The largest packet an Opus encoder can produce. A send-path packet buffer is
/// allocated at this size once and reused, so the hot path never grows a `Vec`.
pub use opus_pure::MAX_PACKET_BYTES;

use crate::decode::DecodePath;

/// The rate every Opus stream is decoded at. Opus decodes to whatever the caller
/// asks for regardless of the encoder's rate, and 48 kHz — the rate WebRTC
/// negotiates — is always a safe answer, so the client does not resample and the
/// mixer sees one rate from every participant.
pub const OPUS_RATE: u32 = 48_000;

/// The most audio one Opus packet may carry: 120 ms at [`OPUS_RATE`]. It is the
/// ceiling handed to the decoder, which returns how much the packet actually
/// held (2.5–120 ms); a caller sizing a buffer needs this, not the packet.
pub const MAX_FRAME_SAMPLES: usize = 120 * (OPUS_RATE as usize / 1000);

/// One packet of this product's Opus stream: 20 ms at [`OPUS_RATE`]. A *real*
/// packet says its own duration and the decoder returns exactly that; an empty
/// packet carries no duration, so concealment uses this.
///
/// It matters more than it looks. Concealment was asked for [`MAX_FRAME_SAMPLES`]
/// (the output buffer's ceiling) and the decoder obliged: one call for a lost
/// 20 ms packet synthesised 120 ms of extrapolation — six times the hole. Three
/// PLC calls per loss became 360 ms of decaying buzz, and across a talkspurt it
/// was the sound the operator described. Concealment is one packet, so it asks
/// the decoder for one packet.
pub const CONCEAL_FRAMES: usize = OPUS_RATE as usize / 50;

/// Decoded audio: interleaved `f32` samples, at a known rate and width.
///
/// This is the shape the device wants and the shape [`crate::mixer::Mixer::push`]
/// takes, so the decoded packet can be handed straight on without a conversion
/// step in between that would be one more place for a channel or a rate to be
/// wrong.
#[derive(Clone, Debug, PartialEq)]
pub struct Pcm {
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved: `frames() * channels` values, nominal range −1.0…1.0. The
    /// codec may ring slightly past it — [`crate::mixer`] is the one place that
    /// matters, and it counts the samples it clamps.
    pub samples: Vec<f32>,
}

impl Pcm {
    /// An empty buffer for `sample_rate`/`channels`, for a decoder to fill.
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            channels,
            samples: Vec::new(),
        }
    }

    /// Frames per channel currently held — the number a device clock counts in.
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }
}

/// Why a packet could not be decoded.
#[derive(Debug)]
pub enum AudioError {
    /// The decoder could not be created — a bad rate or channel count, which is
    /// a construction fault rather than anything that arrived on the wire.
    Unavailable(String),
    /// The packet was rejected: truncated, self-inconsistent, or too long to be
    /// Opus. One bad packet is not a dead stream; the caller drops it and lets
    /// concealment cover the gap.
    Packet(String),
    /// The output buffer does not match the decoder — a caller bug, since both
    /// are built from the same rate and channel count.
    Shape(String),
    /// The encoder refused a frame — a truncated input or a fault inside the
    /// codec. The frame is dropped; the stream and the encoder stay usable.
    Encode(String),
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(e) => write!(f, "no audio decoder: {e}"),
            Self::Packet(e) => write!(f, "undecodable Opus packet: {e}"),
            Self::Shape(e) => write!(f, "unusable audio buffer: {e}"),
            Self::Encode(e) => write!(f, "unencodable audio frame: {e}"),
        }
    }
}

impl std::error::Error for AudioError {}

/// One stream's audio decoder.
pub trait AudioDecoder {
    /// Which path this implementation uses, for the same software/hardware split
    /// the video decoder reports through [`DecodePath`].
    fn path(&self) -> DecodePath;

    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;

    /// Decode one Opus packet into `out`, replacing its contents, and return the
    /// frames per channel produced.
    ///
    /// An empty `packet` is a lost packet: the decoder conceals it and returns
    /// samples rather than an error. `out` must have this decoder's rate and
    /// channel count — one [`Pcm`] per stream, kept between calls so the hot
    /// path does not allocate at 50 packets a second per participant.
    fn decode(&mut self, packet: &[u8], out: &mut Pcm) -> Result<usize, AudioError>;

    /// Recover the packet *before* `packet` from `packet`'s in-band FEC, into
    /// `out`, returning the frames per channel produced.
    ///
    /// `packet` is the first packet received after a loss, not the lost one:
    /// an Opus packet may carry a low-rate copy of the previous frame, and
    /// decoding that copy reconstructs the lost frame far better than
    /// concealment extrapolates it. The following [`decode`](Self::decode) of
    /// the same `packet` then yields its own frame, exactly as libopus's
    /// `opus_decode_fec` + `opus_decode` pairing does. A packet with no
    /// redundant copy (CELT-only, or FEC not coded) falls back to concealment
    /// inside the codec, so this is always safe to attempt after a loss. The
    /// default implementation conceals, for a decoder with no FEC path.
    fn decode_fec(&mut self, _packet: &[u8], out: &mut Pcm) -> Result<usize, AudioError> {
        self.decode(&[], out)
    }

    /// Drop the codec's history, as at a new talkspurt after a long silence.
    ///
    /// Concealment is extrapolation: it is right for the 20 ms after a lost
    /// packet and wrong across ten seconds of silence, where the decoder would
    /// continue the last syllable as a buzz. Resetting is the alternative, and
    /// the default is a no-op for a decoder that has no history to drop.
    fn reset(&mut self) -> Result<(), AudioError> {
        Ok(())
    }
}

/// The pure-Rust Opus decoder.
pub struct OpusPure {
    inner: Pure,
    sample_rate: u32,
    channels: u16,
    /// Frames per channel of the last successful non-empty packet, so PLC
    /// (an empty packet) asks for exactly one packet of this stream's own
    /// size (a 10 ms stream conceals 480, a 20 ms stream 960) instead of
    /// always the 20 ms default. Starts, and resets, at CONCEAL_FRAMES.
    last_frame_size: usize,
}

impl OpusPure {
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, AudioError> {
        let inner = Pure::new(sample_rate as i32, channels as usize)
            .map_err(|e| AudioError::Unavailable(e.to_string()))?;
        Ok(Self {
            inner,
            sample_rate,
            channels,
            last_frame_size: CONCEAL_FRAMES,
        })
    }

    /// Shared decode path for `decode` (`fec == false`) and `decode_fec`
    /// (`fec == true`): same shape checks, buffer handling and error mapping,
    /// differing only in which codec entry point runs and what frame size is
    /// requested. FEC asks for one packet (the lost frame's size, as PLC
    /// does); a normal packet asks for the ceiling and is trimmed to what
    /// the codec produced.
    fn decode_inner(
        &mut self,
        packet: &[u8],
        fec: bool,
        out: &mut Pcm,
    ) -> Result<usize, AudioError> {
        if out.sample_rate != self.sample_rate || out.channels != self.channels {
            return Err(AudioError::Shape(format!(
                "buffer is {} Hz/{}ch, decoder is {} Hz/{}ch",
                out.sample_rate, out.channels, self.sample_rate, self.channels
            )));
        }
        // The decoder is handed the *ceiling* and returns the packet's real
        // duration; the buffer is trimmed to that afterwards, so a caller that
        // reuses one `Pcm` sees a correct `frames()` every time. An empty packet
        // is concealment and carries no duration, so the request is one packet:
        // asking for the ceiling would synthesise 120 ms for a 20 ms hole. FEC
        // likewise asks for exactly the lost frame (`last_frame_size`).
        let want = MAX_FRAME_SAMPLES * self.channels as usize;
        let frame_size = if packet.is_empty() || fec {
            self.last_frame_size
        } else {
            MAX_FRAME_SAMPLES
        };
        out.samples.resize(want, 0.0);
        let decoded = if fec {
            self.inner.decode_fec(packet, frame_size, &mut out.samples)
        } else {
            self.inner.decode(packet, frame_size, &mut out.samples)
        };
        let frames = match decoded {
            Ok(frames) => frames,
            Err(e) => {
                // A rejected packet leaves no samples behind: a caller
                // reusing this buffer must never read the resized garbage
                // as audio.
                out.samples.clear();
                return Err(match e {
                    // A channel or rate mismatch is a construction fault on
                    // our side, not a bad packet; everything else is the wire.
                    PureError::InvalidArgument(m) => AudioError::Shape(m.to_string()),
                    other => AudioError::Packet(other.to_string()),
                });
            }
        };
        // The codec returns frames per channel (see the truncate below), so
        // a successful real packet sizes the next concealment. An FEC frame
        // sizes nothing: the packet it came from still has its own decode to
        // come, and that decode updates the size.
        if !fec && !packet.is_empty() && frames > 0 {
            self.last_frame_size = frames;
        }
        out.samples.truncate(frames * self.channels as usize);
        Ok(frames)
    }
}

impl AudioDecoder for OpusPure {
    fn path(&self) -> DecodePath {
        // Opus has no hardware path anywhere the product runs; the split exists
        // so that a platform decoder, if one is ever wired, is a new impl.
        DecodePath::Software
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn decode(&mut self, packet: &[u8], out: &mut Pcm) -> Result<usize, AudioError> {
        self.decode_inner(packet, false, out)
    }

    fn decode_fec(&mut self, packet: &[u8], out: &mut Pcm) -> Result<usize, AudioError> {
        self.decode_inner(packet, true, out)
    }

    fn reset(&mut self) -> Result<(), AudioError> {
        self.inner = Pure::new(self.sample_rate as i32, self.channels as usize)
            .map_err(|e| AudioError::Unavailable(e.to_string()))?;
        self.last_frame_size = CONCEAL_FRAMES;
        Ok(())
    }
}

/// The Opus frame this product *sends*: 20 ms at [`OPUS_RATE`]. One frame is one
/// packet, so the packetiser never has to accumulate. [`EncodeConfig::frame_samples`]
/// may lower it to 10 ms (the `OPENROOM_OPUS_FRAME_MS` opt-in), which halves the
/// framing wait at the cost of double the packet rate; the default is this.
pub const ENCODE_FRAME_SAMPLES: usize = OPUS_RATE as usize / 50;

/// What the encoder is told to do, from config.
///
/// The directive fixes the *product* defaults: **20 ms frames, DTX off, in-band
/// FEC on**, and a bitrate that comes from configuration rather than a constant.
/// DTX is off because a VAD-gated stream that drops to comfort-noise packets
/// loses the low-level room tone a listener uses to tell "silent" from "cut
/// off", and because the SFU's own host-mute gate already stops a muted sender.
/// FEC is on because one lost 20 ms packet is audible as a click and the
/// redundant copy costs a few kbit/s; at this bitrate the trade is worth it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeConfig {
    /// Target rate in bits per second, across all channels. Opus's own ceiling
    /// per channel is ~510 kbit/s; voice is well served at 24–64 kbit/s.
    pub bitrate_bps: i32,
    /// Discontinuous transmission. Off by default (see the type doc).
    pub dtx: bool,
    /// In-band FEC: a low-rate copy of the previous frame inside each packet.
    pub fec: bool,
    /// Samples per channel in one encoded frame: [`ENCODE_FRAME_SAMPLES`] (20 ms)
    /// by default, or half that (10 ms) for the opt-in lower-latency framing.
    /// One frame is one packet, so this is also the RTP timestamp step.
    pub frame_samples: usize,
}

impl Default for EncodeConfig {
    /// The product's starting point: 64 kbit/s mono, DTX off, FEC on, 20 ms
    /// frames — Phase 2 "clean audio": double the previous target so speech
    /// detail is not starved at the encoder, still intelligible under loss.
    fn default() -> Self {
        Self {
            bitrate_bps: 64_000,
            dtx: false,
            fec: true,
            frame_samples: ENCODE_FRAME_SAMPLES,
        }
    }
}

/// One stream's audio encoder: one Opus frame of PCM in, one Opus packet out.
///
/// State belongs to a stream, like [`AudioDecoder`]: the SILK LPC history and
/// the range coder carry between packets, so one encoder serves one participant
/// for the life of the call and must be fed frames in order.
pub trait AudioEncoder {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;

    /// Encode one frame — exactly [`ENCODE_FRAME_SAMPLES`] frames per channel of
    /// interleaved PCM, or [`frame_samples`](Self::frame_samples) when the
    /// encoder was built for a different framing — into `out`, returning the
    /// packet's length in bytes.
    ///
    /// `out` must be at least [`MAX_PACKET_BYTES`]; a shorter buffer is
    /// [`AudioError::Shape`]. A frame DTX'd to silence returns `Ok(0)`: nothing
    /// to put on the wire.
    fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, AudioError>;

    /// Samples per channel this encoder consumes per frame. [`ENCODE_FRAME_SAMPLES`]
    /// unless it was built for the 10 ms opt-in; the send path frames to this.
    fn frame_samples(&self) -> usize {
        ENCODE_FRAME_SAMPLES
    }

    /// The settings this encoder was built with, for a report or a log line.
    fn config(&self) -> EncodeConfig;

    /// Drop the codec's history, as at a new talkspurt after a self-mute. The
    /// default is a no-op for an encoder that keeps no history worth dropping.
    fn reset(&mut self) -> Result<(), AudioError> {
        Ok(())
    }
}

/// The pure-Rust Opus encoder, configured for this product's send path.
pub struct OpusPureEncoder {
    inner: PureEncoder,
    config: EncodeConfig,
    sample_rate: u32,
    channels: u16,
}

impl OpusPureEncoder {
    /// Build an encoder for `channels` at `sample_rate` (always [`OPUS_RATE`] in
    /// this product) with `config` applied. The settings are fields on the codec
    /// type and are re-read every packet, so they can be changed later by
    /// rebuilding — there is nothing to flush.
    pub fn new(sample_rate: u32, channels: u16, config: EncodeConfig) -> Result<Self, AudioError> {
        // The legal Opus frame sizes at 48 kHz (2.5 ms to 60 ms). Anything
        // else would only fail later, per packet in encode, after the send
        // path had already framed to it; refuse it at construction.
        if !matches!(config.frame_samples, 120 | 240 | 480 | 960 | 1920 | 2880) {
            return Err(AudioError::Unavailable(format!(
                "invalid frame_samples {}: a 48 kHz Opus frame is 120, 240, 480, 960, 1920 or 2880 samples",
                config.frame_samples
            )));
        }
        let mut inner = PureEncoder::new(sample_rate as i32, channels as usize, Application::Voip)
            .map_err(|e| AudioError::Unavailable(e.to_string()))?;
        apply(&mut inner, config);
        Ok(Self {
            inner,
            config,
            sample_rate,
            channels,
        })
    }
}

/// Push `config` onto the codec's public fields.
fn apply(enc: &mut PureEncoder, config: EncodeConfig) {
    enc.bitrate_bps = config.bitrate_bps;
    enc.use_dtx = config.dtx;
    enc.use_inband_fec = config.fec;
    // Phase 2 clean-audio pins, set explicitly on the codec's public fields
    // (opus-pure 0.2.3, encoder.rs): `signal_type` biases mode selection to
    // speech (SILK/hybrid, where in-band FEC exists) instead of leaving the
    // content analysis to decide; `complexity` 9 is opus-pure's own default,
    // pinned so a future library default change cannot silently narrow the
    // coded bandwidth; constrained VBR holds a reservoir so short windows
    // stay near the target rate on a metered network; and the bandwidth cap
    // stays at fullband (the encoder still chooses per packet below it).
    // `force_bandwidth` is deliberately left `None` (automatic).
    enc.signal_type = Some(Signal::Voice);
    enc.complexity = 9;
    enc.rate_control = RateControl::ConstrainedVbr;
    enc.max_bandwidth = Bandwidth::Fullband;
    // In-band FEC in opus-pure 0.2.3 (inspected in the cargo-registry source:
    // encoder.rs decide_fec, config.rs Application): decide_fec returns
    // false when packet_loss_perc == 0, regardless of use_inband_fec or
    // Application, and FEC only exists in SILK/hybrid packets, never
    // CeltOnly. The encoder also defaults packet_loss_perc to 0, so
    // use_inband_fec alone previously coded no redundant copy at all.
    // Pairing the flag with a nonzero expected-loss estimate lets decide_fec
    // spend bits on LBRR when the rate affords it. The estimate is 3 percent
    // (Phase 2): at 64 kbit/s the LBRR threshold is comfortably cleared, and
    // the receiver now actually recovers the copy (`decode_fec`, wired in
    // the pipeline loss path), so 3 percent is spent on recoverable bits
    // rather than padding an unrecoverable claim. opus-pure's docs warn an
    // estimate far above the real loss rate is not a safe default. The Voip
    // application in new()/reset() completes this: its mode threshold is 8000 bit/s higher
    // and its default voice estimate is 115 against Audio's 48
    // (compute_mode_threshold / compute_voice_est), so at voice bitrates
    // speech stays SILK/hybrid -- where FEC exists -- instead of crossing
    // into CeltOnly. Audio does not gate decide_fec directly; the
    // packet-loss gate above was the unconditional suppressor.
    enc.packet_loss_perc = if config.fec { 3 } else { 0 };
}

impl AudioEncoder for OpusPureEncoder {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, AudioError> {
        let frame = self.config.frame_samples;
        let want = frame * self.channels as usize;
        if pcm.len() < want {
            return Err(AudioError::Shape(format!(
                "frame is {} samples, encoder needs {want} ({frame} frames × {}ch)",
                pcm.len(),
                self.channels
            )));
        }
        if out.len() < MAX_PACKET_BYTES {
            return Err(AudioError::Shape(format!(
                "packet buffer is {} bytes, Opus needs up to {MAX_PACKET_BYTES}",
                out.len()
            )));
        }
        // `want`, not `pcm.len()`: the slice may be longer (a caller reusing one
        // buffer), and the encoder reads exactly one frame.
        self.inner
            .encode(&pcm[..want], frame, out)
            .map_err(|e| AudioError::Encode(e.to_string()))
    }

    fn frame_samples(&self) -> usize {
        self.config.frame_samples
    }

    fn config(&self) -> EncodeConfig {
        self.config
    }

    fn reset(&mut self) -> Result<(), AudioError> {
        let mut inner = PureEncoder::new(
            self.sample_rate as i32,
            self.channels as usize,
            Application::Voip,
        )
        .map_err(|e| AudioError::Unavailable(e.to_string()))?;
        apply(&mut inner, self.config);
        self.inner = inner;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, Bandwidth, MAX_PACKET_BYTES, OpusEncoder, RateControl, Signal};

    /// A sine at `hz`: the one thing a lossy codec must not lose is the pitch,
    /// and a zero-crossing count measures pitch without needing the encoder's
    /// delay, which a sample-for-sample comparison would trip over.
    fn tone(hz: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| {
                let t = i as f32 / OPUS_RATE as f32;
                (2.0 * std::f32::consts::PI * hz * t).sin() * 0.5
            })
            .collect()
    }

    /// Zero crossings of a signal: 2 per cycle, so `crossings` halves to a
    /// frequency once divided by the duration.
    fn crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count()
    }

    /// Encode `frames` frames of a mono tone, returning the packets.
    fn encode_tone(hz: f32, frames: usize) -> Vec<Vec<u8>> {
        let mut encoder =
            OpusEncoder::new(OPUS_RATE as i32, 1, Application::Audio).expect("encoder");
        let pcm = tone(hz, frames);
        let mut packets = Vec::new();
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        for block in pcm.as_chunks::<960>().0 {
            let n = encoder.encode(block, 960, &mut packet).expect("encode");
            packets.push(packet[..n].to_vec());
        }
        packets
    }

    #[test]
    fn a_tone_survives_encode_and_decode() {
        // 200 ms of a 440 Hz tone: 10 packets of 20 ms.
        let packets = encode_tone(440.0, OPUS_RATE as usize / 5);
        assert_eq!(packets.len(), 10, "ten 20 ms packets");

        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        assert_eq!(decoder.path(), DecodePath::Software);
        assert_eq!(decoder.channels(), 1);

        let mut pcm = Pcm::new(OPUS_RATE, 1);
        let mut decoded = Vec::new();
        for packet in &packets {
            let frames = decoder.decode(packet, &mut pcm).expect("decode");
            assert_eq!(frames, 960, "a 20 ms packet is 960 frames at 48 kHz");
            assert_eq!(pcm.frames(), 960);
            decoded.extend_from_slice(&pcm.samples);
        }

        // 440 Hz over 200 ms is 88 cycles, i.e. 176 zero crossings. The encoder's
        // delay shifts the signal but cannot change its pitch, so a wide ±20 %
        // window still fails a decoder that returned silence or the wrong mode.
        let got = crossings(&decoded);
        let expected = 2.0 * 440.0 * 0.2;
        let err = (got as f32 - expected).abs() / expected;
        assert!(err < 0.20, "crossing rate is off: {got} vs {expected}");

        // And the signal has real amplitude, not just the right shape of noise.
        let rms = (decoded.iter().map(|s| s * s).sum::<f32>() / decoded.len() as f32).sqrt();
        assert!(rms > 0.1, "decoded audio is near-silent: rms {rms}");
    }

    #[test]
    fn stereo_round_trips_at_the_buffer_width_the_mixer_wants() {
        let mut encoder =
            OpusEncoder::new(OPUS_RATE as i32, 2, Application::Audio).expect("encoder");
        let mono = tone(660.0, 960);
        // Interleave the same tone into both channels.
        let stereo: Vec<f32> = mono.iter().flat_map(|&s| [s, s]).collect();
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let n = encoder.encode(&stereo, 960, &mut packet).expect("encode");

        let mut decoder = OpusPure::new(OPUS_RATE, 2).expect("decoder");
        assert_eq!(decoder.channels(), 2);
        let mut pcm = Pcm::new(OPUS_RATE, 2);
        let frames = decoder.decode(&packet[..n], &mut pcm).expect("decode");
        assert_eq!(frames, 960);
        assert_eq!(pcm.samples.len(), 960 * 2, "interleaved stereo");
        assert_eq!(pcm.frames(), 960);
    }

    #[test]
    fn a_lost_packet_is_concealed_rather_than_refused() {
        let packets = encode_tone(300.0, 960);
        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut pcm = Pcm::new(OPUS_RATE, 1);

        decoder.decode(&packets[0], &mut pcm).expect("first packet");
        // The packet in the gap never arrived: an empty slice asks for
        // concealment, which must produce a frame, not an error.
        let frames = decoder.decode(&[], &mut pcm).expect("concealment");
        assert!(frames > 0, "concealment produced nothing");
        assert_eq!(pcm.frames(), frames);
        // And the stream continues afterwards.
        assert_eq!(decoder.decode(&packets[0], &mut pcm).expect("resume"), 960);
    }

    /// Concealment is exactly one packet, not the output buffer's ceiling.
    ///
    /// An empty packet carries no duration, so the decoder conceals whatever it
    /// is asked for. This was asked for [`MAX_FRAME_SAMPLES`] — 120 ms — and one
    /// lost 20 ms packet became six times its hole of extrapolated buzz; three
    /// per loss was 360 ms of it. The request is now [`CONCEAL_FRAMES`].
    #[test]
    fn one_lost_packet_conceals_one_packet_not_the_buffer_ceiling() {
        let packets = encode_tone(300.0, 960);
        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut pcm = Pcm::new(OPUS_RATE, 1);
        decoder.decode(&packets[0], &mut pcm).expect("first packet");
        let frames = decoder.decode(&[], &mut pcm).expect("concealment");
        assert_eq!(frames, CONCEAL_FRAMES, "concealment longer than the hole");
        const _: () = assert!(MAX_FRAME_SAMPLES > CONCEAL_FRAMES);
    }

    #[test]
    fn a_bad_packet_is_an_error_rather_than_a_panic() {
        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut pcm = Pcm::new(OPUS_RATE, 1);
        // 0xFF begins an Opus frame-length field that cannot be satisfied, and
        // 200 bytes of it is not a valid packet by any reading.
        let junk = vec![0xffu8; 200];
        match decoder.decode(&junk, &mut pcm) {
            Err(AudioError::Packet(_)) => {}
            other => panic!("garbage decoded: {other:?}"),
        }
        // One bad packet does not poison the stream.
        let packets = encode_tone(880.0, 960);
        assert_eq!(decoder.decode(&packets[0], &mut pcm).expect("recover"), 960);
    }

    #[test]
    fn a_buffer_of_the_wrong_shape_is_refused() {
        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let packets = encode_tone(440.0, 960);
        // The caller built the buffer for stereo; handing it to a mono decoder
        // is a bug on our side and has to be said so, not decoded into garbage.
        let mut stereo = Pcm::new(OPUS_RATE, 2);
        match decoder.decode(&packets[0], &mut stereo) {
            Err(AudioError::Shape(_)) => {}
            other => panic!("mismatched buffer accepted: {other:?}"),
        }
        let mut wrong_rate = Pcm::new(24_000, 1);
        assert!(matches!(
            decoder.decode(&packets[0], &mut wrong_rate),
            Err(AudioError::Shape(_))
        ));
    }

    #[test]
    fn an_impossible_decoder_is_refused_at_construction() {
        // 44100 is not an Opus rate.
        let err = OpusPure::new(44_100, 1).err().expect("refused");
        assert!(matches!(err, AudioError::Unavailable(_)), "{err}");
    }

    // -- the send path's encoder ---------------------------------------------

    #[test]
    fn the_encoder_round_trips_a_tone_through_the_decoder() {
        let mut encoder =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        assert_eq!(encoder.sample_rate(), OPUS_RATE);
        assert_eq!(encoder.channels(), 1);

        // 200 ms of 440 Hz, ten 20 ms frames, exactly the shape the send path
        // feeds it.
        let pcm = tone(440.0, OPUS_RATE as usize / 5);
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let mut packets = Vec::new();
        for frame in pcm.as_chunks::<ENCODE_FRAME_SAMPLES>().0 {
            let n = encoder.encode(frame, &mut packet).expect("encode");
            assert!(n > 0, "a tone must not be DTX'd away");
            packets.push(packet[..n].to_vec());
        }
        assert_eq!(packets.len(), 10, "ten 20 ms packets");

        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut out = Pcm::new(OPUS_RATE, 1);
        let mut decoded = Vec::new();
        for packet in &packets {
            assert_eq!(decoder.decode(packet, &mut out).expect("decode"), 960);
            decoded.extend_from_slice(&out.samples);
        }
        let got = crossings(&decoded);
        let expected = 2.0 * 440.0 * 0.2;
        let err = (got as f32 - expected).abs() / expected;
        assert!(err < 0.20, "crossing rate is off: {got} vs {expected}");
        let rms = (decoded.iter().map(|s| s * s).sum::<f32>() / decoded.len() as f32).sqrt();
        assert!(rms > 0.1, "the round trip lost the signal: rms {rms}");
    }

    #[test]
    fn the_encoder_reports_the_config_it_was_built_with() {
        let config = EncodeConfig {
            bitrate_bps: 24_000,
            dtx: false,
            fec: true,
            frame_samples: ENCODE_FRAME_SAMPLES,
        };
        let encoder = OpusPureEncoder::new(OPUS_RATE, 1, config).expect("encoder");
        assert_eq!(encoder.config(), config);
        // The product default is the directive's: DTX off, FEC on, 64 kbit/s.
        assert!(!EncodeConfig::default().dtx);
        assert!(EncodeConfig::default().fec);
        assert_eq!(EncodeConfig::default().bitrate_bps, 64_000);
    }

    #[test]
    fn a_frame_shorter_than_the_encode_size_is_refused() {
        let mut encoder =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        // 19.9 ms is not a frame; a caller passing one has a clock bug, and the
        // codec must say so rather than encode whatever bytes it got.
        let short = tone(440.0, ENCODE_FRAME_SAMPLES - 1);
        match encoder.encode(&short, &mut packet) {
            Err(AudioError::Shape(_)) => {}
            other => panic!("short frame accepted: {other:?}"),
        }
    }

    #[test]
    fn a_packet_buffer_below_the_codec_ceiling_is_refused() {
        let mut encoder =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        let frame = tone(440.0, ENCODE_FRAME_SAMPLES);
        let mut small = vec![0u8; 16];
        match encoder.encode(&frame, &mut small) {
            Err(AudioError::Shape(_)) => {}
            other => panic!("undersized packet buffer accepted: {other:?}"),
        }
    }

    #[test]
    fn reset_rebuilds_an_encoder_identical_to_a_fresh_one() {
        let mut encoder =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        // Pollute the codec state with a different signal over several frames.
        let junk = tone(880.0, ENCODE_FRAME_SAMPLES * 3);
        for frame in junk.as_chunks::<ENCODE_FRAME_SAMPLES>().0 {
            encoder.encode(frame, &mut packet).expect("encode");
        }
        encoder.reset().expect("reset");

        let pcm = tone(440.0, ENCODE_FRAME_SAMPLES * 3);
        let mut after_reset = Vec::new();
        for frame in pcm.as_chunks::<ENCODE_FRAME_SAMPLES>().0 {
            let n = encoder.encode(frame, &mut packet).expect("encode");
            after_reset.push(packet[..n].to_vec());
        }

        let mut fresh =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("fresh encoder");
        let mut fresh_packets = Vec::new();
        for frame in pcm.as_chunks::<ENCODE_FRAME_SAMPLES>().0 {
            let n = fresh.encode(frame, &mut packet).expect("encode");
            fresh_packets.push(packet[..n].to_vec());
        }
        assert_eq!(after_reset, fresh_packets);
    }

    #[test]
    fn concealment_after_a_10ms_packet_conceals_10ms_not_20ms() {
        let config = EncodeConfig {
            frame_samples: 480,
            ..EncodeConfig::default()
        };
        let mut encoder = OpusPureEncoder::new(OPUS_RATE, 1, config).expect("encoder");
        let pcm = tone(440.0, 480);
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let n = encoder.encode(&pcm, &mut packet).expect("encode");

        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut out = Pcm::new(OPUS_RATE, 1);
        assert_eq!(decoder.decode(&packet[..n], &mut out).expect("decode"), 480);
        assert_eq!(
            decoder.decode(&[], &mut out).expect("concealment"),
            480,
            "PLC after a 10 ms packet must ask for 10 ms"
        );
        assert_eq!(out.frames(), 480);
    }

    #[test]
    fn a_corrupt_packet_leaves_the_output_buffer_empty() {
        let packets = encode_tone(440.0, 960);
        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut pcm = Pcm::new(OPUS_RATE, 1);
        decoder.decode(&packets[0], &mut pcm).expect("first packet");
        assert!(!pcm.samples.is_empty());

        let junk = vec![0xffu8; 200];
        match decoder.decode(&junk, &mut pcm) {
            Err(AudioError::Packet(_)) => {}
            other => panic!("garbage decoded: {other:?}"),
        }
        assert!(
            pcm.samples.is_empty(),
            "corrupt packet left {} samples behind",
            pcm.samples.len()
        );
    }

    #[test]
    fn impossible_frame_samples_is_refused_at_construction() {
        for frame_samples in [0usize, 500] {
            let config = EncodeConfig {
                frame_samples,
                ..EncodeConfig::default()
            };
            match OpusPureEncoder::new(OPUS_RATE, 1, config) {
                Err(AudioError::Unavailable(_)) => {}
                Err(e) => panic!("frame_samples {frame_samples} gave {e}"),
                Ok(_) => panic!("frame_samples {frame_samples} accepted"),
            }
        }
        for frame_samples in [120usize, 240, 480, 960, 1920, 2880] {
            let config = EncodeConfig {
                frame_samples,
                ..EncodeConfig::default()
            };
            OpusPureEncoder::new(OPUS_RATE, 1, config).expect("legal frame size");
        }
    }

    #[test]
    fn the_encoder_pins_voice_complexity_vbr_and_bandwidth() {
        // Phase 2 clean-audio pins on the codec's public fields: the test
        // module is inside the audio module, so it can read the built
        // encoder's fields directly and pin what apply set.
        let encoder = OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        assert_eq!(encoder.inner.signal_type, Some(Signal::Voice));
        assert_eq!(encoder.inner.complexity, 9);
        assert_eq!(encoder.inner.rate_control, RateControl::ConstrainedVbr);
        assert_eq!(encoder.inner.max_bandwidth, Bandwidth::Fullband);
        assert_eq!(encoder.inner.force_bandwidth, None);
        assert_eq!(encoder.inner.packet_loss_perc, 3);
        assert_eq!(encoder.inner.bitrate_bps, 64_000);
        // FEC off must not leave a stale loss estimate behind: with no
        // redundant copy coded, a nonzero estimate would only dull the
        // quantiser for packets that do arrive.
        let no_fec = OpusPureEncoder::new(
            OPUS_RATE,
            1,
            EncodeConfig {
                fec: false,
                ..EncodeConfig::default()
            },
        )
        .expect("encoder");
        assert!(!no_fec.inner.use_inband_fec);
        assert_eq!(no_fec.inner.packet_loss_perc, 0);
    }

    /// A speech-like chirp: a sweeping fundamental with harmonics under a slow
    /// amplitude envelope, so no two frames are alike and a lag search has an
    /// unambiguous best alignment.
    fn chirp(frames: usize) -> Vec<f32> {
        let mut phase = 0.0f32;
        let mut out = Vec::with_capacity(frames * ENCODE_FRAME_SAMPLES);
        for i in 0..frames * ENCODE_FRAME_SAMPLES {
            let t = i as f32 / OPUS_RATE as f32;
            let f = 120.0 + 700.0 * t;
            phase += 2.0 * std::f32::consts::PI * f / OPUS_RATE as f32;
            let env = 0.7 + 0.3 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            out.push(
                env * (0.35 * phase.sin()
                    + 0.15 * (2.0 * phase).sin()
                    + 0.07 * (3.0 * phase).sin()),
            );
        }
        out
    }

    #[test]
    fn a_multitone_round_trip_at_64k_is_clean_and_exact() {
        // Phase 2 round trip: a multi-tone speech-like signal through the
        // 64 kbit/s default encoder and back. Exact 960-sample frames, no
        // clipping, and a time-domain SNR (best-lag aligned, since the codec
        // delay is not caller-visible) above 15 dB in the measured window.
        let source = chirp(50);
        let mut encoder =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let mut packets = Vec::new();
        for frame in source.as_chunks::<ENCODE_FRAME_SAMPLES>().0 {
            let n = encoder.encode(frame, &mut packet).expect("encode");
            assert!(n > 0, "a voiced frame must not be DTX'd away");
            packets.push(packet[..n].to_vec());
        }
        assert_eq!(packets.len(), 50);
        let mut decoder = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut out = Pcm::new(OPUS_RATE, 1);
        let mut decoded = Vec::with_capacity(source.len());
        for p in &packets {
            assert_eq!(
                decoder.decode(p, &mut out).expect("decode"),
                ENCODE_FRAME_SAMPLES,
                "every packet must decode to exactly one 20 ms frame"
            );
            decoded.extend_from_slice(&out.samples);
        }
        assert_eq!(decoded.len(), source.len());
        let peak = decoded.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak < 0.99, "decoded signal clipped: peak {peak}");

        // Best-lag SNR over a settled window (past encoder warm-up): the
        // codec's lookahead shifts the signal, and a sample-aligned SNR
        // would measure that shift, not the coding error.
        let seg_start = 9_600usize;
        let seg_len = 9_600usize;
        let sig_energy: f64 = source[seg_start..seg_start + seg_len]
            .iter()
            .map(|s| f64::from(*s) * f64::from(*s))
            .sum();
        let mut best_snr = f32::NEG_INFINITY;
        for lag in 0..=1_920usize {
            let err: f64 = (0..seg_len)
                .map(|i| {
                    let d = f64::from(decoded[seg_start + lag + i]);
                    let s = f64::from(source[seg_start + i]);
                    (d - s) * (d - s)
                })
                .sum();
            let snr = 10.0 * (sig_energy / err.max(1e-18)).log10() as f32;
            if snr > best_snr {
                best_snr = snr;
            }
        }
        assert!(
            best_snr > 15.0,
            "round-trip SNR {best_snr:.1} dB is at or below the 15 dB bar"
        );
    }

    #[test]
    fn decode_fec_recovers_a_lost_frame_better_than_concealment() {
        // The receiver half of in-band FEC: encode with the product default
        // (FEC on, 3 percent loss estimate), drop one frame, and recover it
        // from the next packet's redundant copy. Aggregated over three loss
        // positions so a single frame's coding luck cannot decide the
        // verdict; the FEC error energy must beat concealment's.
        let source = chirp(32);
        let mut encoder =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let mut packets = Vec::new();
        for frame in source.as_chunks::<ENCODE_FRAME_SAMPLES>().0 {
            let n = encoder.encode(frame, &mut packet).expect("encode");
            packets.push(packet[..n].to_vec());
        }
        // Clean reference: what each frame decodes to with nothing lost.
        let mut clean = OpusPure::new(OPUS_RATE, 1).expect("decoder");
        let mut out = Pcm::new(OPUS_RATE, 1);
        let mut reference = Vec::new();
        for p in &packets {
            assert_eq!(
                clean.decode(p, &mut out).expect("decode"),
                ENCODE_FRAME_SAMPLES
            );
            reference.push(out.samples.clone());
        }

        let energy = |xs: &[f32]| -> f64 { xs.iter().map(|s| f64::from(*s) * f64::from(*s)).sum() };
        let (mut sig_e, mut fec_e, mut plc_e) = (0.0f64, 0.0f64, 0.0f64);
        for &lost in &[8usize, 16, 24] {
            // FEC path: decode the prefix, recover the lost frame from the
            // next packet, then decode that packet for its own frame.
            let mut fec_dec = OpusPure::new(OPUS_RATE, 1).expect("decoder");
            for p in &packets[..lost] {
                fec_dec.decode(p, &mut out).expect("prefix");
            }
            assert_eq!(
                fec_dec
                    .decode_fec(&packets[lost + 1], &mut out)
                    .expect("fec recovery"),
                ENCODE_FRAME_SAMPLES
            );
            let fec_frame = out.samples.clone();
            assert_eq!(
                fec_dec
                    .decode(&packets[lost + 1], &mut out)
                    .expect("decode after fec"),
                ENCODE_FRAME_SAMPLES,
                "the packet carrying the FEC copy must still decode its own frame"
            );
            // PLC path: same prefix, then concealment for the lost frame.
            let mut plc_dec = OpusPure::new(OPUS_RATE, 1).expect("decoder");
            for p in &packets[..lost] {
                plc_dec.decode(p, &mut out).expect("prefix");
            }
            assert_eq!(
                plc_dec.decode(&[], &mut out).expect("concealment"),
                ENCODE_FRAME_SAMPLES
            );
            let plc_frame = out.samples.clone();

            let want = &reference[lost];
            sig_e += energy(want);
            let err_energy = |got: &[f32]| -> f64 {
                got.iter()
                    .zip(want.iter())
                    .map(|(g, w)| {
                        let d = f64::from(*g) - f64::from(*w);
                        d * d
                    })
                    .sum()
            };
            fec_e += err_energy(&fec_frame);
            plc_e += err_energy(&plc_frame);
        }
        let fec_snr = 10.0 * (sig_e / fec_e.max(1e-18)).log10();
        let plc_snr = 10.0 * (sig_e / plc_e.max(1e-18)).log10();
        assert!(
            fec_e < plc_e,
            "FEC recovery (SNR {fec_snr:.1} dB) did not beat concealment ({plc_snr:.1} dB)"
        );
        assert!(
            fec_snr > 10.0,
            "FEC recovery SNR {fec_snr:.1} dB is at or below the 10 dB bar"
        );
    }
}
