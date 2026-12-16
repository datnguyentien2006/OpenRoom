//! Real audio devices behind the playback and capture seams (M2 item 2).
//!
//! This module is the cpal backend: the same traits the rest of the crate
//! already talks to ([`crate::playback::Playback`] and
//! [`crate::playback::AudioCapture`]), implemented with the machine's actual
//! sound system. It is compiled only with the `audio-device` feature, because
//! on Linux cpal needs `libasound2-dev` and `pkg-config` at build time and the
//! headless machines this project measures on do not have them.
//!
//! On this operator's WSL box there is no ALSA sound *card*; audio reaches the
//! Windows host through WSLg's PulseAudio server, and the `pulse` ALSA plugin
//! (`libasound2-plugins`) bridges cpal's ALSA host to it. That bridge is a
//! user-level `~/.asoundrc`, not a system change — see `docs/system-changes.md`.
//!
//! # The ring: bounded, lock-free, single producer and single consumer
//!
//! A device callback runs on the audio thread and must return quickly. The
//! media thread is the only producer and the callback the only consumer, which
//! is exactly the shape a single-producer/single-consumer ring is for: two
//! atomics for ownership, no lock to priority-invert against the device thread,
//! and no allocation in either direction.
//!
//! The ring is **bounded** and drops its oldest samples rather than growing. An
//! unbounded ring fed by a network loop is the M2 defect: the loop wrote a
//! block per datagram, the callback consumed one per period, and the difference
//! accumulated into minutes of delay. The producer is now paced
//! ([`crate::pacing::AudioPacer`]) and the ring is the backstop, with the drop
//! counted so a full ring is a measurement rather than a silence.
//!
//! The counters the measurement needs live on the shared value: an
//! **underrun** is one callback that wanted more frames than the ring held (the
//! device played silence early), a **recovered xrun** is one `Xrun` cpal
//! reported and then repaired with `prepare()` (the stream kept running), a
//! **stream error** is any other backend error, a **stall** is a transient
//! position-query failure the stream survived, and **dropped** frames are the
//! ones the producer could not fit. The backend counters are kept apart: a clean
//! run must not read as a fault storm because cpal recovers by itself and the
//! pulse shim's `avail_delay` EIO is a stall, not a fault.
//!
//! # The start-up stalls and I/O errors on WSLg
//!
//! `tone` mode used to print about 38 `snd_pcm_avail_delay` I/O errors in the
//! first second and none afterwards. That is the pulse ALSA plugin's start-up
//! transient: the stream is started by cpal and the plugin polls the sink
//! before PulseAudio has moved it to RUNNING, so the first few polls return
//! `EIO` and ALSA's recover path re-arms the stream. It is not a mixer or ring
//! fault — `mix` mode, whose first write is delayed by generating twenty
//! streams, shows none — and it is handled here as what it is: a **stall**,
//! counted out of the `errors` counter, logged once per [`ERROR_LOG_EVERY`],
//! never fatal. `docs/audio-listening-checklist.md` §2 records the reproduction.
//!
//! # What the callback is allowed to do
//!
//! The output callback copies, and nothing else: no allocation (both buffers are
//! sized at open against [`MAX_CALLBACK_FRAMES`] and a longer buffer is
//! processed in chunks), no lock, no logging, no `getenv`, no `Instant::now` on
//! the hot path except the trace timestamp which is measurement-only and
//! lock-free. The one syscall it makes is the single realtime request at its
//! first invocation — `pthread_setschedparam` on unix, MMCSS "Pro Audio" on
//! Windows — whose result is reported from a separate thread.
//!
//! A shortfall is concealed rather than zero-filled (see [`BoundaryConceal`]),
//! and conversion to an integer device format is dithered with TPDF at one LSB,
//! because truncating a quiet decaying tail to 16 bits is exactly the correlated
//! error that reads as a buzz.

use std::cell::UnsafeCell;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

use crate::callback::{Tpdf, next_chunk};
use crate::conceal::BoundaryConceal;
use crate::device_select::DeviceSelection;
use crate::playback::{AudioCapture, Playback};

/// The ring's depth in device blocks. Four blocks is the pacer's cap (80 ms at
/// 20 ms); eight is twice that, so the policy stops production before the ring
/// has to discard.
const RING_BLOCKS: usize = 8;

/// The largest device buffer the callback will see, per channel. cpal's periods
/// are milliseconds; half a second is two orders of magnitude past any of them,
/// and it is preallocated so the callback can never allocate.
const MAX_CALLBACK_FRAMES: usize = 24_000;

/// The realtime priority asked of the audio thread when the kernel allows it.
/// Under SCHED_OTHER the request is refused with EPERM; that is reported, never
/// forced, because forcing it needs root and this project does not use sudo.
///
/// Unix-only: the request itself is `pthread_setschedparam`, and Windows has no
/// equivalent asked here.
#[cfg(unix)]
const RT_PRIORITY: i32 = 10;

/// [`Shared::rt_state`] when the platform has no `pthread_setschedparam` at all.
/// Distinct from any negated errno (>= -4095) so the two cannot be confused.
const RT_NOT_ATTEMPTED: i32 = i32::MIN;

/// The MMCSS task the audio callbacks register under, as the UTF-16, NUL-terminated
/// string `"Pro Audio"` that `AvSetMmThreadCharacteristicsW` wants. A `const`
/// array rather than a runtime `encode_utf16` so the callback hands the API a
/// pointer to static memory and allocates nothing (see [`Shared::try_realtime`]).
#[cfg(windows)]
const MMCSS_TASK_W: [u16; 10] = [
    b'P' as u16,
    b'r' as u16,
    b'o' as u16,
    b' ' as u16,
    b'A' as u16,
    b'u' as u16,
    b'd' as u16,
    b'i' as u16,
    b'o' as u16,
    0,
];

// MMCSS — the Multimedia Class Scheduler — is Windows' mechanism for lifting an
// audio thread above ordinary ones, and `avrt.dll` is its user-mode API.
//
// Declared here rather than taken from the `windows` crate, which this crate
// only carries behind `camera-mf`: a Windows `audio-device` build must not need
// the camera feature. `AvSetMmThreadCharacteristicsW` returns a non-zero handle
// on success and `0` on failure (the reason then sits in the thread's last-error
// slot); `AvRevertMmThreadCharacteristics` releases a handle.
#[cfg(windows)]
#[link(name = "avrt")]
unsafe extern "system" {
    fn AvSetMmThreadCharacteristicsW(taskname: *const u16, taskindex: *mut u32) -> isize;
    fn AvRevertMmThreadCharacteristics(handle: isize) -> i32;
}

// The code behind a failed Win32 call, so a report can print the OS error
// instead of a bare failure. `AvSetMmThreadCharacteristicsW` leaves it in the
// thread's last-error slot; declared the same raw way as the `avrt` calls above.
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLastError() -> u32;
}

/// The last [`TRACE_SLOTS`] ring underruns, for the measurement instrument.
///
/// Logging from a device callback means taking stderr's lock inside the audio
/// period. The callback therefore only records three relaxed atomics and a
/// drainer thread prints the rows in the same format the drill parses. 256 rows
/// is far more than the tens per hour this host shows, and the drainer runs
/// every 200 ms, so it does not lap the table in practice; if it ever did, it
/// says so rather than printing a stale timestamp.
const TRACE_SLOTS: usize = 256;

struct UnderrunTrace {
    n: [AtomicU64; TRACE_SLOTS],
    unix_ms: [AtomicU64; TRACE_SLOTS],
    since_ms: [AtomicU64; TRACE_SLOTS],
    /// Rows published. Single writer (the callback); stored after the row.
    written: AtomicU64,
}

impl UnderrunTrace {
    fn new() -> Self {
        Self {
            n: std::array::from_fn(|_| AtomicU64::new(0)),
            unix_ms: std::array::from_fn(|_| AtomicU64::new(0)),
            since_ms: std::array::from_fn(|_| AtomicU64::new(0)),
            written: AtomicU64::new(0),
        }
    }

    fn record(&self, n: u64, unix_ms: u64, since_ms: u64) {
        let idx = self.written.load(Ordering::Relaxed);
        let slot = (idx as usize) % TRACE_SLOTS;
        self.n[slot].store(n, Ordering::Relaxed);
        self.unix_ms[slot].store(unix_ms, Ordering::Relaxed);
        self.since_ms[slot].store(since_ms, Ordering::Relaxed);
        self.written.store(idx + 1, Ordering::Release);
    }

    fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    fn read(&self, idx: u64) -> (u64, u64, u64) {
        let slot = (idx as usize) % TRACE_SLOTS;
        (
            self.n[slot].load(Ordering::Relaxed),
            self.unix_ms[slot].load(Ordering::Relaxed),
            self.since_ms[slot].load(Ordering::Relaxed),
        )
    }
}

/// The last [`DELAY_SLOTS`] per-callback capture-to-callback delays (µs), so a
/// report can quote a percentile instead of a mean.
///
/// The mean alone is misleading on this host: the gap between a sample's capture
/// and its callback (`InputCallbackInfo`) is bimodal — it tracks the ALSA→pulse
/// plugin's fragment *and* the latency with which the WSLg RDP source delivers a
/// burst — so six-second means of identical configurations were observed from
/// 4 ms to 63 ms. A percentile over a bounded window is stable where the mean is
/// not. 4096 slots is ~27 s at the 6.7 ms period this host grants, which is more
/// than the once-a-minute report needs.
const DELAY_SLOTS: usize = 4096;

struct DelayRing {
    us: [AtomicU32; DELAY_SLOTS],
    /// Samples published. Single writer (the callback); stored after the slot.
    written: AtomicU64,
}

impl DelayRing {
    fn new() -> Self {
        Self {
            us: std::array::from_fn(|_| AtomicU32::new(0)),
            written: AtomicU64::new(0),
        }
    }

    fn record(&self, us: u64) {
        let idx = self.written.load(Ordering::Relaxed);
        let slot = (idx as usize) % DELAY_SLOTS;
        self.us[slot].store(us.min(u64::from(u32::MAX)) as u32, Ordering::Relaxed);
        self.written.store(idx + 1, Ordering::Release);
    }

    /// The samples so far, oldest first. Reads every slot once, so a slot
    /// overwritten mid-snapshot contributes a fresh sample rather than a torn
    /// one; the window is only a report input, not a contract.
    fn snapshot(&self) -> Vec<u32> {
        let written = self.written.load(Ordering::Acquire);
        let n = written.min(DELAY_SLOTS as u64) as usize;
        let start = written.saturating_sub(n as u64);
        (0..n)
            .map(|k| self.us[((start + k as u64) as usize) % DELAY_SLOTS].load(Ordering::Relaxed))
            .collect()
    }
}

/// Nearest-rank percentile of a delay snapshot, microseconds. Zero for an empty
/// snapshot.
fn delay_pct(snapshot: &mut [u32], p: f64) -> u64 {
    if snapshot.is_empty() {
        return 0;
    }
    snapshot.sort_unstable();
    let rank = ((snapshot.len() as f64 - 1.0) * p).round() as usize;
    u64::from(snapshot[rank.min(snapshot.len() - 1)])
}

/// One device period in microseconds: the physical latency floor under a
/// capture callback, `block_frames / sample_rate`. `0` before the first callback
/// has fixed the period, or with an unknown rate.
///
/// This is the honest number on Windows, where cpal's WASAPI shared-mode host
/// does not populate `InputCallbackInfo`'s capture instant: rather than quote a
/// bare `0` for a stream that clearly has latency, the accessors quote one
/// period. It is a **floor**, not a measurement — the real sample age is at
/// least this long, never less.
fn capture_period_us(block_frames: u32, rate: u32) -> u64 {
    if rate == 0 || block_frames == 0 {
        return 0;
    }
    u64::from(block_frames) * 1_000_000 / u64::from(rate)
}

/// The capture-to-callback delay a report should quote: the backend's own
/// measurement when it reported one, otherwise the period-based floor.
///
/// Split out from the device so the choice is a pure decision a test can pin
/// without a sound card: the accessors below feed it `capture_delay_backend`,
/// the summed backend mean, and [`capture_period_us`].
fn capture_delay_us_effective(backend_reported: bool, backend_us: u64, period_us: u64) -> u64 {
    if backend_reported {
        backend_us
    } else {
        period_us
    }
}

/// How often a backend error may be logged. The first one is always logged; the
/// rest are counted and summarised at this interval.
const ERROR_LOG_EVERY: Duration = Duration::from_secs(10);

/// Something went wrong opening or driving a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceError(pub String);

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "audio device: {}", self.0)
    }
}

impl std::error::Error for DeviceError {}

/// Enumerate the machine's input (capture) devices as `(id, label, is_default)`.
///
/// The id is cpal's own device-id string ([`cpal::DeviceId`]'s `Display`), which
/// [`crate::device_select::DeviceId`] carries opaquely and hands straight back to
/// [`open_input`]. The list is the host's own order, unmodified, so the picker
/// shows the user the order the OS does. A device whose id cannot be read is
/// skipped rather than shown as an unopenable row; a device whose friendly name
/// cannot be read is kept with a blank label, which
/// [`crate::device_select::sanitize_devices`] then names by its id.
///
/// On Linux the ALSA host also lists plugin and loopback-monitor names, which
/// `crate::audio_linux::filter_inputs` drops from the returned list, preserving
/// the host's order; every other host's list is the enumeration exactly as the
/// OS gave it.
pub fn enumerate_input() -> Vec<(String, String, bool)> {
    let host = cpal::default_host();
    let default_id = host.default_input_device().and_then(|d| d.id().ok());
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    let rows: Vec<(String, String, bool)> = devices
        .filter_map(|device| {
            let id = device.id().ok()?;
            let label = device
                .description()
                .map(|d| d.name().to_owned())
                .unwrap_or_default();
            let is_default = default_id.as_ref() == Some(&id);
            Some((id.to_string(), label, is_default))
        })
        .collect();
    // The ALSA host lists plugin and loopback-monitor names beside the real
    // cards, and a picker must not offer `null` or a monitor of our own speaker
    // as a mic. Every other host enumerates only real devices, so its list is
    // returned exactly as the OS gave it.
    #[cfg(target_os = "linux")]
    let rows = crate::audio_linux::filter_inputs(rows);
    rows
}

/// Enumerate the machine's output (playback) devices as `(id, label, is_default)`.
/// The mirror of [`enumerate_input`] for the speaker side, with the same rules.
///
/// On Linux the ALSA plugin names are dropped from the returned list by
/// `crate::audio_linux::filter_outputs`, order preserved; every other host's
/// list is the enumeration exactly as the OS gave it.
pub fn enumerate_output() -> Vec<(String, String, bool)> {
    let host = cpal::default_host();
    let default_id = host.default_output_device().and_then(|d| d.id().ok());
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    let rows: Vec<(String, String, bool)> = devices
        .filter_map(|device| {
            let id = device.id().ok()?;
            let label = device
                .description()
                .map(|d| d.name().to_owned())
                .unwrap_or_default();
            let is_default = default_id.as_ref() == Some(&id);
            Some((id.to_string(), label, is_default))
        })
        .collect();
    // The ALSA host lists the `null` sink and the rate-converting and mixing
    // plugins beside the real cards, and none of them is a speaker. Every other
    // host enumerates only real devices, so its list is returned exactly as the
    // OS gave it.
    #[cfg(target_os = "linux")]
    let rows = crate::audio_linux::filter_outputs(rows);
    rows
}

/// Resolve a [`DeviceSelection::Default`] pick to a concrete, specific device.
///
/// cpal opens its `Default` handle through `ActivateAudioInterfaceAsync`, which
/// fails with `RPC_E_CHANGED_MODE` (0x80010106) once the process is an MTA and
/// cpal's own endpoint-notification callbacks have turned Windows thread-pool
/// threads into an STA (upstream `RustAudio/cpal#1402`). Reading the *current* OS
/// default's id and reopening it through `device_by_id` keeps the "follow the OS
/// default, re-resolved on every open" contract while every open goes through
/// `IMMDevice::Activate`, which is apartment-agnostic.
///
/// `direction` (`"input"`/`"output"`) only names the device in the error, which
/// keeps the strings the callers' `Default` arms used before.
fn resolve_default(
    direction: &str,
    default: Option<cpal::Device>,
    by_id: impl FnOnce(&cpal::DeviceId) -> Option<cpal::Device>,
) -> Result<cpal::Device, DeviceError> {
    let default = default.ok_or_else(|| DeviceError(format!("no default {direction} device")))?;
    let id = default
        .id()
        .map_err(|e| DeviceError(format!("default {direction} device id: {e}")))?;
    by_id(&id).ok_or_else(|| DeviceError(format!("no default {direction} device")))
}

/// The concrete input device `sel` names: the OS default, or the device whose
/// cpal id the selection carries.
fn input_device_for(sel: &DeviceSelection) -> Result<cpal::Device, DeviceError> {
    let host = cpal::default_host();
    match sel {
        DeviceSelection::Default => resolve_default("input", host.default_input_device(), |id| {
            host.device_by_id(id)
        }),
        DeviceSelection::Specific(id) => {
            let parsed = id
                .as_str()
                .parse::<cpal::DeviceId>()
                .map_err(|e| DeviceError(format!("invalid input device id {id}: {e}")))?;
            host.device_by_id(&parsed)
                .ok_or_else(|| DeviceError(format!("input device not found: {id}")))
        }
    }
}

/// The concrete output device `sel` names: the OS default, or the device whose
/// cpal id the selection carries.
fn output_device_for(sel: &DeviceSelection) -> Result<cpal::Device, DeviceError> {
    let host = cpal::default_host();
    match sel {
        DeviceSelection::Default => resolve_default("output", host.default_output_device(), |id| {
            host.device_by_id(id)
        }),
        DeviceSelection::Specific(id) => {
            let parsed = id
                .as_str()
                .parse::<cpal::DeviceId>()
                .map_err(|e| DeviceError(format!("invalid output device id {id}: {e}")))?;
            host.device_by_id(&parsed)
                .ok_or_else(|| DeviceError(format!("output device not found: {id}")))
        }
    }
}

/// Open the microphone selected by `sel`; [`DeviceSelection::Default`] opens the
/// OS default device, resolved live.
pub fn open_input(sel: &DeviceSelection) -> Result<CpalCapture, DeviceError> {
    let device = input_device_for(sel)?;
    CpalCapture::open_on(device)
}

/// Open the speaker selected by `sel`; [`DeviceSelection::Default`] opens the OS
/// default device, resolved live.
pub fn open_output(sel: &DeviceSelection) -> Result<CpalPlayback, DeviceError> {
    let device = output_device_for(sel)?;
    CpalPlayback::open_on(device)
}

/// One producer, one consumer, no lock.
///
/// `head` is where the producer writes next, `tail` where the consumer reads
/// next; both are free-running counters, masked into `buf`. The producer
/// publishes with a release store on `head`, the consumer consumes with a
/// release store on `tail`, and each side reads the other with acquire — the
/// standard SPSC argument. The buffer is `UnsafeCell` because the two sides
/// write and read disjoint slots by construction; it is never aliased.
struct Ring {
    buf: Box<[UnsafeCell<f32>]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

// SAFETY: the ring is single-producer/single-consumer. The producer writes only
// slots from `head` forward that the consumer has not published as read; the
// consumer reads only slots before `head` that the producer has published. The
// two never touch the same slot concurrently.
unsafe impl Sync for Ring {}

/// Samples that must be discarded so `data_len` new ones fit in a `cap`-slot
/// ring of which `unread` are still occupied. The consumer can free slots
/// between the producer's passes, which lowers this, so the producer re-derives
/// it each iteration instead of trusting the first count.
fn discard_needed(data_len: usize, cap: usize, unread: usize) -> usize {
    data_len.saturating_sub(cap.saturating_sub(unread.min(cap)))
}

impl Ring {
    fn with_capacity(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(2);
        Self {
            buf: (0..cap).map(|_| UnsafeCell::new(0.0)).collect(),
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn len(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        head.wrapping_sub(tail).min(self.mask + 1)
    }

    /// Samples the producer discarded because the ring was full, since open.
    /// Monotonic; a report prints it, a test reads the delta.
    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Append `data`, discarding the oldest samples if it does not fit.
    ///
    /// Discarding the oldest rather than refusing the newest is deliberate: the
    /// device is playing from the front, so the newest samples are the ones
    /// closest to live. A full ring therefore shortens the delay instead of
    /// extending the silence.
    fn push(&self, data: &[f32]) {
        self.push_impl(data, || {});
    }

    /// [`push`](Self::push), with a hook run at the top of every discard pass,
    /// just before the CAS. Production passes a no-op; a test uses it to advance
    /// the consumer between a pass's count and its CAS, which is the interleaving
    /// the re-derivation below exists for.
    fn push_impl(&self, data: &[f32], mut before_cas: impl FnMut()) {
        let cap = self.mask + 1;
        let head = self.head.load(Ordering::Relaxed);
        let mut tail = self.tail.load(Ordering::Acquire);
        let mut used = head.wrapping_sub(tail).min(cap);
        let drop = discard_needed(data.len(), cap, used);
        if drop > 0 {
            // The consumer may advance `tail` concurrently; a CAS loop keeps the
            // discard exact without a lock. Re-derive the count every pass: a slot
            // the consumer freed is no longer ours to discard, so a stale count
            // would both over-report `dropped` and push `tail` too far, leaving the
            // ring under-filled.
            let mut remaining = drop;
            while remaining > 0 {
                let current = tail;
                let unread = head.wrapping_sub(current).min(cap);
                remaining = discard_needed(data.len(), cap, unread);
                if remaining == 0 {
                    break;
                }
                let step = remaining.min(unread);
                if step == 0 {
                    break;
                }
                before_cas();
                match self.tail.compare_exchange_weak(
                    current,
                    current.wrapping_add(step),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        self.dropped.fetch_add(step as u64, Ordering::Relaxed);
                        tail = current.wrapping_add(step);
                    }
                    Err(now) => tail = now,
                }
            }
            used = head.wrapping_sub(tail).min(cap);
        }
        let write = data.len().min(cap - used);
        for (i, &sample) in data[..write].iter().enumerate() {
            // SAFETY: `head..head+write` is past every published sample and
            // within the capacity we just proved free.
            unsafe {
                *self.buf[head.wrapping_add(i) & self.mask].get() = sample;
            }
        }
        self.head.store(head.wrapping_add(write), Ordering::Release);
        if write < data.len() {
            self.dropped
                .fetch_add((data.len() - write) as u64, Ordering::Relaxed);
        }
    }

    /// Copy up to `out.len()` samples out, zero-filling the rest. Returns how
    /// many were real.
    fn pop_into(&self, out: &mut [f32]) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Relaxed);
        let available = head.wrapping_sub(tail).min(self.mask + 1);
        let n = available.min(out.len());
        for (i, slot) in out.iter_mut().take(n).enumerate() {
            // SAFETY: every slot before `head` was written before the release
            // store that published it, and the consumer owns it until `tail`
            // moves past it.
            *slot = unsafe { *self.buf[tail.wrapping_add(i) & self.mask].get() };
        }
        if n < out.len() {
            out[n..].fill(0.0);
        }
        // Only the consumer moves `tail` normally, but the producer also moves
        // it forward when it discards a stale block. If that happened while we
        // were copying, `tail` is already ahead and must not be moved back:
        // leave it, and the block we just read is simply a stale one.
        let _ = self.tail.compare_exchange(
            tail,
            tail.wrapping_add(n),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        n
    }
}

/// State shared with a device callback.
struct Shared {
    /// Interleaved `f32`, device format, bounded (see [`Ring`]).
    ring: Ring,
    /// Device callbacks that starved (wanted frames the ring did not hold).
    underruns: AtomicU64,
    /// Errors the backend reported and did not recover from (the kinds above
    /// [`ErrorKind::Xrun`](cpal::ErrorKind::Xrun)).
    errors: AtomicU64,
    /// Xrun recoveries the backend performed. cpal reports an `Xrun` through
    /// the same error callback as a fault, then calls `prepare()` and keeps the
    /// stream running; counted separately so a clean run does not read as a
    /// wall of errors.
    recoveries: AtomicU64,
    /// Whether the backend ever reported the device gone (`DeviceNotAvailable`)
    /// or the route moved (`DeviceChanged`). Latched once set. A caller reads
    /// this to decide it should reopen the selection — on a loss to fall back to
    /// another device, on a route change to follow the new default — rather than
    /// keep trusting the counters it polls. An `Xrun` is a recovery and
    /// deliberately does not set it (see [`note_backend`](Shared::note_backend)).
    lost: AtomicBool,
    /// The pulse ALSA shim's transient `snd_pcm_avail_delay` EIO (`I/O error
    /// (5)`), which the stream survives. On WSLg the `RDPSink` is a moving
    /// target — `pactl` measured its latency at 578 692 µs and 582 301 µs five
    /// seconds apart
    /// (`docs/perf/raw/step4-defect3-sink-latency-2026-11-25.txt`) — and the
    /// plugin returns EIO from the position query while the server re-negotiates
    /// it. The callbacks resume immediately, so these are stalls, not faults:
    /// counted here, out of [`errors`](Self::errors). The Step 4 manual check
    /// saw a long run of them in the first minute while playback never stopped
    /// (same receipt).
    backend_stalls: AtomicU64,
    /// The most recent input block's RMS, as `f32` bits.
    level_bits: AtomicU32,
    /// Frames in the most recent capture callback: the device's period, which
    /// is the floor under the send path's capture queue. Measurement only.
    last_block_frames: AtomicU32,
    /// Capture callbacks since open. A send-path report divides the queue by the
    /// period to say what the device is holding.
    callbacks: AtomicU64,
    /// The summed capture-to-callback delay the backend reports, in
    /// microseconds, over all callbacks: the gap between the instant a sample
    /// was captured and the instant the callback ran (`InputCallbackInfo`'s
    /// timestamp). Divided by `callbacks` it is the mean buffer *below* the ring
    /// — the ALSA/pulse staging the app cannot see in `queued_frames` — and the
    /// device-reported delay this host's F2 wiring will read. `0` while the
    /// backend reports none.
    capture_delay_us_sum: AtomicU64,
    /// Whether the backend ever reported a non-zero capture-to-callback delay.
    /// This is the flag that separates a real backend measurement from the
    /// period-based floor the accessors quote otherwise: cpal's WASAPI
    /// shared-mode host leaves `InputCallbackInfo`'s capture instant unset, so
    /// every delta is `0` there and this stays `false`.
    capture_delay_backend: AtomicBool,
    /// The same delay as a bounded sample window, so a report quotes a
    /// percentile beside the mean (see [`DelayRing`]).
    delay_ring: DelayRing,
    /// The summed output-buffer delay the backend reports, in microseconds,
    /// over all output callbacks: the gap between the instant the callback ran
    /// and the instant its block is played (`OutputCallbackInfo`'s timestamp).
    /// The render half of the play-to-capture delay.
    output_delay_us_sum: AtomicU64,
    /// Output callbacks that contributed a delay, the divisor for the mean.
    output_callbacks: AtomicU64,
    /// When this device was opened, for the error log's rate limit.
    birth: Instant,
    /// Milliseconds since `birth` at the last logged error, `u64::MAX` for none.
    last_error_log_ms: AtomicU64,
    /// Log every ring underrun with its timestamp. Measurement only
    /// (`OPENROOM_DEVICE_TRACE=1`), for aligning underruns with a scheduling probe.
    trace: bool,
    /// Where the callback records those timestamps; a drainer thread prints them.
    trace_buf: UnderrunTrace,
    /// The one-time realtime attempt: `0` not tried, `1` granted on either
    /// platform, `-errno` (unix) or `-OS error` (Windows) refused, and
    /// [`RT_NOT_ATTEMPTED`] when the platform has no such call.
    rt_state: AtomicI32,
    /// The scheduling policy read back after the unix attempt (SCHED_FIFO,
    /// SCHED_OTHER, ...). A `pthread` concept, so the field only exists where the
    /// call does.
    #[cfg(unix)]
    rt_policy: AtomicI32,
    /// On unix the priority read back after the attempt; on Windows the MMCSS
    /// task index `AvSetMmThreadCharacteristicsW` returned. Only the platforms
    /// that make the request have it.
    #[cfg(any(unix, windows))]
    rt_prio: AtomicI32,
    /// The attempt happens once, on the audio thread, at its first callback.
    rt_tried: AtomicBool,
    /// The MMCSS registration handle `AvSetMmThreadCharacteristicsW` returned,
    /// `0` until granted. Held so the registration can be released on drop (see
    /// the Windows `Drop` impl).
    #[cfg(windows)]
    mmcss_handle: std::sync::atomic::AtomicIsize,
    /// The thread that registered with MMCSS. The registration is per-thread, so
    /// the handle may only be reverted from this thread; a `OnceLock` stores the
    /// id from the audio callback without allocating, and the one-shot `rt_tried`
    /// guard means its internal once-state never has a second caller to contend
    /// with.
    #[cfg(windows)]
    mmcss_thread: std::sync::OnceLock<std::thread::ThreadId>,
}

impl Shared {
    fn new(ring_samples: usize) -> Arc<Self> {
        // Read once, at open: the audio callback must not call `getenv`.
        let trace = std::env::var("OPENROOM_DEVICE_TRACE").is_ok_and(|v| v == "1");
        Arc::new(Self {
            ring: Ring::with_capacity(ring_samples),
            underruns: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            recoveries: AtomicU64::new(0),
            lost: AtomicBool::new(false),
            backend_stalls: AtomicU64::new(0),
            level_bits: AtomicU32::new(0.0f32.to_bits()),
            last_block_frames: AtomicU32::new(0),
            callbacks: AtomicU64::new(0),
            capture_delay_us_sum: AtomicU64::new(0),
            capture_delay_backend: AtomicBool::new(false),
            delay_ring: DelayRing::new(),
            output_delay_us_sum: AtomicU64::new(0),
            output_callbacks: AtomicU64::new(0),
            birth: Instant::now(),
            last_error_log_ms: AtomicU64::new(u64::MAX),
            trace,
            trace_buf: UnderrunTrace::new(),
            rt_state: AtomicI32::new(0),
            #[cfg(unix)]
            rt_policy: AtomicI32::new(-1),
            #[cfg(any(unix, windows))]
            rt_prio: AtomicI32::new(0),
            rt_tried: AtomicBool::new(false),
            #[cfg(windows)]
            mmcss_handle: std::sync::atomic::AtomicIsize::new(0),
            #[cfg(windows)]
            mmcss_thread: std::sync::OnceLock::new(),
        })
    }

    /// Ask the OS for a realtime priority, once, from the audio thread.
    ///
    /// On unix that is `pthread_setschedparam`; without CAP_SYS_NICE or an rtkit
    /// daemon it returns EPERM, which is the normal outcome for an unprivileged
    /// process. On Windows it is MMCSS: `AvSetMmThreadCharacteristicsW` asks the
    /// scheduler to run this thread under the "Pro Audio" class, which is how a
    /// WASAPI callback stays ahead of ordinary threads. Either result is recorded
    /// for [`spawn_instrument_threads`] to report. Not realtime-safe in the strict
    /// sense, which is why it runs exactly once and asynchronously to the audio it
    /// plays: the call either returns immediately or not at all.
    fn try_realtime(&self) {
        if self.rt_tried.swap(true, Ordering::Relaxed) {
            return;
        }
        #[cfg(unix)]
        unsafe {
            let mut want: libc::sched_param = std::mem::zeroed();
            want.sched_priority = RT_PRIORITY;
            // POSIX `pthread_*` calls return the error number directly and do
            // not set `errno`; reading `errno` here would report a stale value.
            let rc = libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &want);
            let mut policy = 0;
            let mut got: libc::sched_param = std::mem::zeroed();
            let read = libc::pthread_getschedparam(libc::pthread_self(), &mut policy, &mut got);
            self.rt_policy
                .store(if read == 0 { policy } else { -1 }, Ordering::Relaxed);
            self.rt_prio.store(
                if read == 0 { got.sched_priority } else { 0 },
                Ordering::Relaxed,
            );
            self.rt_state.store(
                if rc == 0 { 1 } else { -rc.abs().max(1) },
                Ordering::Relaxed,
            );
        }
        #[cfg(windows)]
        unsafe {
            // One call on the audio thread's first callback: it returns the
            // handle MMCSS uses to recognise the thread, or 0 on failure. The
            // task name is static memory and the out index is a stack slot, so
            // nothing is allocated and no lock is taken (see the module header).
            let mut task_index: u32 = 0;
            let handle = AvSetMmThreadCharacteristicsW(MMCSS_TASK_W.as_ptr(), &mut task_index);
            if handle == 0 {
                // Capture the reason before any other call could reset it, and
                // keep it non-zero so the sign is the only "refused" marker.
                let err = GetLastError();
                let code = err.max(1).min(i32::MAX as u32) as i32;
                self.rt_prio.store(0, Ordering::Relaxed);
                self.rt_state.store(-code, Ordering::Relaxed);
            } else {
                self.mmcss_handle.store(handle, Ordering::Relaxed);
                // Registration is per-thread; remember which thread so the drop
                // path only reverts where that is valid.
                let _ = self.mmcss_thread.set(std::thread::current().id());
                self.rt_prio.store(task_index as i32, Ordering::Relaxed);
                self.rt_state.store(1, Ordering::Relaxed);
            }
        }
        #[cfg(not(any(unix, windows)))]
        self.rt_state.store(RT_NOT_ATTEMPTED, Ordering::Relaxed);
    }

    /// One line for the log: what priority the audio thread actually got.
    fn realtime_summary(&self) -> String {
        match self.rt_state.load(Ordering::Relaxed) {
            0 => "audio thread priority: not measured (no callback ran)".to_owned(),
            1 => self.realtime_granted_line(),
            RT_NOT_ATTEMPTED => "audio thread priority: not attempted on this platform".to_owned(),
            refused => self.realtime_refused_line(refused),
        }
    }

    /// The line for a granted realtime request, worded for the platform's API.
    #[cfg(unix)]
    fn realtime_granted_line(&self) -> String {
        format!(
            "audio thread priority: SCHED_FIFO {} granted by the kernel",
            self.rt_prio.load(Ordering::Relaxed)
        )
    }

    /// The line for a granted realtime request, worded for the platform's API.
    #[cfg(windows)]
    fn realtime_granted_line(&self) -> String {
        format!(
            "audio thread priority: MMCSS \"Pro Audio\" granted (task index {})",
            self.rt_prio.load(Ordering::Relaxed)
        )
    }

    /// The line for a granted realtime request on a platform with no realtime
    /// API at all.
    #[cfg(not(any(unix, windows)))]
    fn realtime_granted_line(&self) -> String {
        "audio thread priority: request granted".to_owned()
    }

    /// The line for a refused realtime request, worded for the platform's API.
    /// `refused` is the negated `errno` (unix) or OS error (Windows).
    #[cfg(unix)]
    fn realtime_refused_line(&self, refused: i32) -> String {
        format!(
            "audio thread priority: policy {} priority {} (realtime refused with errno {}); \
             the callback runs at the OS default, which is the normal unprivileged outcome",
            self.rt_policy.load(Ordering::Relaxed),
            self.rt_prio.load(Ordering::Relaxed),
            -refused
        )
    }

    /// The line for a refused realtime request, worded for the platform's API.
    /// `refused` is the negated OS error.
    #[cfg(windows)]
    fn realtime_refused_line(&self, refused: i32) -> String {
        format!(
            "audio thread priority: MMCSS \"Pro Audio\" refused with OS error {}; \
             the callback runs at the WASAPI thread default priority",
            -refused
        )
    }

    /// The line for a refused realtime request on a platform with no realtime
    /// API at all.
    #[cfg(not(any(unix, windows)))]
    fn realtime_refused_line(&self, refused: i32) -> String {
        format!("audio thread priority: request refused ({})", -refused)
    }

    /// Classify one backend error. An `Xrun` is a *recovery*: cpal's ALSA host
    /// calls this callback, then `prepare()`s and keeps the stream running, so
    /// counting it with the faults made a clean two-minute run read
    /// `errors=258` (the user's log) while the audio never stopped. Everything
    /// else is a real backend error.
    ///
    /// A `DeviceNotAvailable` or `DeviceChanged` latches [`lost`](Shared::lost):
    /// the device is gone, or the route moved to another one, so the app should
    /// reopen its selection rather than assume this handle still names the
    /// intended device. The event is still counted below, so the counters keep
    /// their meaning.
    fn note_backend(&self, kind: cpal::ErrorKind, message: &str) {
        if kind == cpal::ErrorKind::Xrun {
            self.recoveries.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if kind == cpal::ErrorKind::DeviceNotAvailable || kind == cpal::ErrorKind::DeviceChanged {
            self.lost.store(true, Ordering::Release);
        }
        // The pulse shim behind WSLg reports `snd_pcm_avail_delay` as EIO while
        // the server re-negotiates the sink; the callbacks resume, so it is a
        // stall and not a fault (see `backend_stalls`). Counting it as an error
        // is what made a working call's `errors` counter climb.
        if is_avail_delay_stall(message) {
            let n = self.backend_stalls.fetch_add(1, Ordering::Relaxed) + 1;
            self.log_once("audio device stall", n, message, "stall");
            return;
        }
        self.note_error(message);
    }

    /// Count one backend error, and log it at most once per [`ERROR_LOG_EVERY`].
    fn note_error(&self, message: &str) {
        let count = self.errors.fetch_add(1, Ordering::Relaxed) + 1;
        self.log_once("audio device error", count, message, "non-fatal");
    }

    /// Log one backend event, rate-limited to one per [`ERROR_LOG_EVERY`], from
    /// a caller that already incremented its counter.
    fn log_once(&self, what: &str, count: u64, message: &str, note: &str) {
        let now = self.birth.elapsed().as_millis() as u64;
        let last = self.last_error_log_ms.load(Ordering::Relaxed);
        let due = match last {
            u64::MAX => true,
            last if now.saturating_sub(last) >= ERROR_LOG_EVERY.as_millis() as u64 => true,
            _ => false,
        };
        if due
            && self
                .last_error_log_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            eprintln!("{what} #{count} ({note}): {message}");
        }
    }
}

/// Release the MMCSS registration, but only on the thread that made it.
///
/// MMCSS registration is per-thread and `AvRevertMmThreadCharacteristics` is
/// only valid from the registering thread. In the normal teardown the callback
/// thread is cpal's own WASAPI thread and it ends with the stream, while the
/// `Shared` value is dropped from the app thread that closed the device — so the
/// thread check below usually leaves the registration alone, which is correct:
/// the thread's exit releases it. The revert exists for the case where the
/// registering thread is the one dropping the value, where skipping it would
/// leak the registration until the process ends.
#[cfg(windows)]
impl Drop for Shared {
    fn drop(&mut self) {
        let handle = self.mmcss_handle.load(Ordering::Relaxed);
        if handle == 0 {
            return;
        }
        if self.mmcss_thread.get() != Some(&std::thread::current().id()) {
            return;
        }
        // SAFETY: `handle` came from a successful
        // `AvSetMmThreadCharacteristicsW` on this same thread and is reverted
        // exactly once, here.
        unsafe {
            AvRevertMmThreadCharacteristics(handle);
        }
    }
}

/// Whether a backend message is the pulse ALSA shim's transient
/// `snd_pcm_avail_delay` EIO rather than a fault.
///
/// ALSA's own `avail_delay` contract does not reserve EIO for this, but the
/// pulse plugin returns it from the position query while the server
/// re-negotiates the stream, and the Step 4 manual check showed the symptom
/// outliving it (a long run of these with audio still playing; see
/// [`Shared::backend_stalls`]). Matching both the function and the errno keeps a
/// genuine `writei` EIO counting as an error.
fn is_avail_delay_stall(message: &str) -> bool {
    message.contains("snd_pcm_avail_delay") && message.contains("I/O error (5)")
}

/// Report the audio thread's scheduling and drain the underrun trace from
/// ordinary threads, so the device callback never logs.
///
/// Both threads hold a `Weak`: when the playback value is dropped the streams
/// stop and the threads end within one sleep interval.
fn spawn_instrument_threads(shared: &Arc<Shared>) {
    let weak = Arc::downgrade(shared);
    let _ = std::thread::Builder::new()
        .name("audio-rt-report".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            if let Some(s) = weak.upgrade() {
                eprintln!("{}", s.realtime_summary());
            }
        });

    if !shared.trace {
        return;
    }
    let weak = Arc::downgrade(shared);
    let _ = std::thread::Builder::new()
        .name("audio-underrun-log".into())
        .spawn(move || {
            let mut read = 0u64;
            while let Some(s) = weak.upgrade() {
                let written = s.trace_buf.written();
                if written.saturating_sub(read) as usize > TRACE_SLOTS {
                    let lost = written - read - TRACE_SLOTS as u64;
                    eprintln!("audio device underrun trace: {lost} rows lost (drainer behind)");
                    read = written - TRACE_SLOTS as u64;
                }
                while read < written {
                    let (n, unix_ms, since_ms) = s.trace_buf.read(read);
                    eprintln!(
                        "audio device underrun #{n} unix_ms={unix_ms} since_open_ms={since_ms}"
                    );
                    read += 1;
                }
                drop(s);
                std::thread::sleep(Duration::from_millis(200));
            }
        });
}

/// The ring size a device needs: [`RING_BLOCKS`] periods at its own format,
/// rounded up to a power of two by [`Ring::with_capacity`].
fn ring_samples(rate: u32, channels: u16) -> usize {
    let period = (rate / 50) as usize; // 20 ms
    period * usize::from(channels) * RING_BLOCKS
}

/// The capture period the client asks the backend for, in milliseconds, when
/// `OPENROOM_CAPTURE_PERIOD_MS` is unset. 10 ms is the measured sweet spot: it halves
/// the backend's capture-to-callback delay against the plugin's own choice while
/// leaving the ring a full pump to absorb scheduling jitter (see
/// `docs/perf/send-latency.md`). `OPENROOM_CAPTURE_PERIOD_MS=0` restores the
/// backend's choice.
const DEFAULT_CAPTURE_PERIOD_MS: u32 = 10;

/// A live output device, implementing [`Playback`].
pub struct CpalPlayback {
    /// Kept alive for the life of the value: dropping the stream stops audio.
    _stream: cpal::Stream,
    rate: u32,
    channels: u16,
    shared: Arc<Shared>,
}

impl CpalPlayback {
    /// Open the default output device at its own default configuration.
    ///
    /// The device's rate and width are the mixer's target format: opening at
    /// the device's native config is what avoids a second resample downstream.
    pub fn open() -> Result<Self, DeviceError> {
        open_output(&DeviceSelection::Default)
    }

    /// Open `device` at its own default configuration. Shared by the OS-default
    /// path and a specific pick, so a selected device is opened exactly as the
    /// default would have been.
    fn open_on(device: cpal::Device) -> Result<Self, DeviceError> {
        let supported = device
            .default_output_config()
            .map_err(|e| DeviceError(format!("default output config: {e}")))?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.config();
        let shared = Shared::new(ring_samples(config.sample_rate, config.channels));
        let stream = build_output(&device, &config, format, shared.clone())?;
        stream
            .play()
            .map_err(|e| DeviceError(format!("play: {e}")))?;
        spawn_instrument_threads(&shared);
        Ok(Self {
            _stream: stream,
            rate: config.sample_rate,
            channels: config.channels,
            shared,
        })
    }

    /// Whether the backend has reported this device gone or the route moved.
    /// Once true, a caller reopens the selection (`open_output`) rather than
    /// reusing this value, which still names the old device.
    pub fn device_lost(&self) -> bool {
        self.shared.lost.load(Ordering::Relaxed)
    }

    /// The device name and format, for a report.
    pub fn describe() -> Result<String, DeviceError> {
        // Same reason as `output_device_for`: open the current default as a
        // specific `IMMDevice` rather than cpal's async `Default` handle, which
        // fails with `RPC_E_CHANGED_MODE` in an MTA process (RustAudio/cpal#1402).
        let device = output_device_for(&DeviceSelection::Default)?;
        let name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "<unnamed>".into());
        let supported = device
            .default_output_config()
            .map_err(|e| DeviceError(format!("default output config: {e}")))?;
        Ok(format!(
            "{name}: {} Hz, {} ch, {:?}",
            supported.sample_rate(),
            supported.channels(),
            supported.sample_format()
        ))
    }

    /// Device callbacks that starved.
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    /// Errors the backend reported.
    pub fn errors(&self) -> u64 {
        self.shared.errors.load(Ordering::Relaxed)
    }

    /// Backend xruns the backend recovered from (`prepare()` and continue).
    pub fn recoveries(&self) -> u64 {
        self.shared.recoveries.load(Ordering::Relaxed)
    }

    /// Transient backend position-query failures the stream survived
    /// (`snd_pcm_avail_delay` EIO while the WSLg sink re-negotiates). Not
    /// faults: see [`Shared::backend_stalls`](Shared).
    pub fn stalls(&self) -> u64 {
        self.shared.backend_stalls.load(Ordering::Relaxed)
    }

    /// Samples the ring discarded because the producer outran the device.
    pub fn dropped_frames(&self) -> u64 {
        let dropped = self.shared.ring.dropped.load(Ordering::Relaxed);
        dropped / u64::from(self.channels.max(1))
    }

    /// The ring's capacity in frames.
    pub fn capacity_frames(&self) -> u32 {
        ((self.shared.ring.mask + 1) / usize::from(self.channels.max(1))) as u32
    }

    /// The backend's mean output-buffer delay in microseconds, `0` before a
    /// callback has reported one. `playback - callback` from the output
    /// timestamp: the render half of the play-to-capture delay.
    pub fn output_delay_us_avg(&self) -> u64 {
        let n = self.shared.output_callbacks.load(Ordering::Relaxed);
        if n == 0 {
            return 0;
        }
        self.shared.output_delay_us_sum.load(Ordering::Relaxed) / n
    }
}

impl Playback for CpalPlayback {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn write(&mut self, samples: &[f32]) {
        self.shared.ring.push(samples);
    }

    fn queued_frames(&self) -> u32 {
        (self.shared.ring.len() / usize::from(self.channels.max(1))) as u32
    }

    fn device_lost(&self) -> bool {
        CpalPlayback::device_lost(self)
    }

    fn output_delay_us(&self) -> u64 {
        self.output_delay_us_avg()
    }

    fn dropped_frames(&self) -> u64 {
        self.dropped_frames()
    }

    fn underruns(&self) -> u64 {
        self.underruns()
    }

    fn errors(&self) -> u64 {
        self.errors()
    }

    fn recovered_xruns(&self) -> u64 {
        self.recoveries()
    }

    fn backend_stalls(&self) -> u64 {
        self.stalls()
    }
}

/// A live input device, implementing [`AudioCapture`].
pub struct CpalCapture {
    _stream: cpal::Stream,
    rate: u32,
    channels: u16,
    shared: Arc<Shared>,
}

impl CpalCapture {
    /// Open the default input device at its own default configuration.
    pub fn open() -> Result<Self, DeviceError> {
        open_input(&DeviceSelection::Default)
    }

    /// Open `device` at its own default configuration, with the capture-side
    /// period pinned to the product's default. Shared by the OS-default path and
    /// a specific pick.
    fn open_on(device: cpal::Device) -> Result<Self, DeviceError> {
        let supported = device
            .default_input_config()
            .map_err(|e| DeviceError(format!("default input config: {e}")))?;
        let format = supported.sample_format();
        let mut config: cpal::StreamConfig = supported.config();
        // The capture period is the one capture-side buffer this code chooses.
        // With `BufferSize::Default` the ALSA `pulse` plugin picks its own
        // fragment, and the backend's stated capture-to-callback delay
        // (`capture_delay_us_avg`) averaged ~27 ms on this host. Pinning the small
        // default period below is measured to cut that to single digits with no
        // capture overrun (`docs/perf/raw/send-latency-*.txt`), and it is the
        // only capture-side latency term the app owns. `OPENROOM_CAPTURE_PERIOD_MS`
        // overrides it; `0` restores the backend's own choice, which is the
        // pre-fix behaviour the "before" receipt runs.
        let period_ms = std::env::var("OPENROOM_CAPTURE_PERIOD_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(DEFAULT_CAPTURE_PERIOD_MS);
        if period_ms > 0 {
            let frames = (u64::from(config.sample_rate) * u64::from(period_ms) / 1000) as u32;
            config.buffer_size = cpal::BufferSize::Fixed(frames.max(1));
        }
        // The capture side has no producer paced against it yet; the ring is
        // bounded so a stalled reader drops old audio instead of accumulating
        // it. AEC (M3) will be the reader that keeps up.
        let shared = Shared::new(ring_samples(config.sample_rate, config.channels));
        let stream = build_input(&device, &config, format, shared.clone())?;
        stream
            .play()
            .map_err(|e| DeviceError(format!("play: {e}")))?;
        Ok(Self {
            _stream: stream,
            rate: config.sample_rate,
            channels: config.channels,
            shared,
        })
    }

    /// Whether the backend has reported this device gone or the route moved.
    /// Once true, a caller reopens the selection (`open_input`) rather than
    /// reusing this value, which still names the old device.
    pub fn device_lost(&self) -> bool {
        self.shared.lost.load(Ordering::Relaxed)
    }

    /// The device name and format, for a report.
    pub fn describe() -> Result<String, DeviceError> {
        // Same reason as `input_device_for`: open the current default as a
        // specific `IMMDevice` rather than cpal's async `Default` handle, which
        // fails with `RPC_E_CHANGED_MODE` in an MTA process (RustAudio/cpal#1402).
        let device = input_device_for(&DeviceSelection::Default)?;
        let name = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_else(|_| "<unnamed>".into());
        let supported = device
            .default_input_config()
            .map_err(|e| DeviceError(format!("default input config: {e}")))?;
        Ok(format!(
            "{name}: {} Hz, {} ch, {:?}",
            supported.sample_rate(),
            supported.channels(),
            supported.sample_format()
        ))
    }
    /// The device callback's period in frames, as its most recent block sized
    /// it. `0` until the first callback.
    pub fn block_frames(&self) -> u32 {
        self.shared.last_block_frames.load(Ordering::Relaxed)
    }

    /// Capture callbacks since open.
    pub fn callbacks(&self) -> u64 {
        self.shared.callbacks.load(Ordering::Relaxed)
    }

    /// Whether the backend has reported at least one non-zero
    /// capture-to-callback delay.
    ///
    /// `false` means the delay accessors below are a **period-based floor**, not
    /// a backend measurement: cpal's WASAPI shared-mode host leaves
    /// `InputCallbackInfo`'s capture instant unset, so the device never reports a
    /// gap and the code quotes one period instead. A report can use this to say
    /// which of the two it is quoting.
    pub fn capture_delay_is_backend(&self) -> bool {
        self.shared.capture_delay_backend.load(Ordering::Relaxed)
    }

    /// One device period in microseconds: the physical latency floor under a
    /// capture callback (`block_frames / sample_rate`). This is what the delay
    /// accessors quote when the backend reports no capture instant. `0` only
    /// before the first callback fixes the period.
    fn period_floor_us(&self) -> u64 {
        capture_period_us(
            self.shared.last_block_frames.load(Ordering::Relaxed),
            self.rate,
        )
    }

    /// The capture-to-callback delay in microseconds: the mean of the delays the
    /// **backend** reported, or — when it reported none — the **period-based
    /// estimate** one device period long (`block_frames / sample_rate`).
    ///
    /// This is the device-layer delay F2 reads for the canceller's alignment; it
    /// is the buffer *below* the ring. On Windows the WASAPI shared-mode host
    /// reports no capture instant, so the value here is the period floor — a
    /// floor, not a measurement; [`Self::capture_delay_is_backend`] tells the two
    /// apart.
    pub fn capture_delay_us_avg(&self) -> u64 {
        let n = self.shared.callbacks.load(Ordering::Relaxed).max(1);
        let backend_us = self.shared.capture_delay_us_sum.load(Ordering::Relaxed) / n;
        capture_delay_us_effective(
            self.capture_delay_is_backend(),
            backend_us,
            self.period_floor_us(),
        )
    }

    /// The p50 and p95 of the backend capture-to-callback delay over the last
    /// [`DELAY_SLOTS`] callbacks, microseconds. The mean above swings with the
    /// RDP source's burstiness; these are the stable pair a report should quote.
    ///
    /// When the backend reports none (Windows' WASAPI shared-mode host) this is
    /// the period-based floor too, so a report is non-zero there rather than a
    /// bare `0`; it is a floor, not a measurement (see
    /// [`Self::capture_delay_is_backend`]).
    pub fn capture_delay_us_pct(&self, p: f64) -> u64 {
        if self.capture_delay_is_backend() {
            let mut s = self.shared.delay_ring.snapshot();
            delay_pct(&mut s, p)
        } else {
            self.period_floor_us()
        }
    }

    /// Frames waiting in the capture ring right now. This is the only queue on
    /// the capture side the app can see; divided by the device rate it is the
    /// age of the oldest sample not yet read.
    pub fn queued_frames(&self) -> u32 {
        (self.shared.ring.len() / usize::from(self.channels.max(1))) as u32
    }

    /// Interleaved samples the device ring discarded because the reader fell
    /// behind, since open. It is the queue *below* `queued_frames`: when the
    /// ring fills, the producer drops the oldest samples and the audio has a
    /// hole, but no app-side counter moves. A report that quotes
    /// `capture_overrun=0` alone can therefore miss a device that is throwing
    /// audio away every period.
    pub fn dropped_samples(&self) -> u64 {
        self.shared.ring.dropped()
    }

    /// The ring's capacity in frames: the most the device can hold before it
    /// starts discarding. `queued_frames` can never exceed it, so a reported
    /// queue at this value is a saturated ring, not a long queue.
    pub fn ring_frames(&self) -> u32 {
        ((self.shared.ring.mask + 1) / usize::from(self.channels.max(1))) as u32
    }
}

impl AudioCapture for CpalCapture {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        self.shared.ring.pop_into(out)
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.shared.level_bits.load(Ordering::Relaxed))
    }

    fn queued_frames(&self) -> u32 {
        CpalCapture::queued_frames(self)
    }

    fn block_frames(&self) -> u32 {
        CpalCapture::block_frames(self)
    }

    fn capture_delay_us_avg(&self) -> u64 {
        CpalCapture::capture_delay_us_avg(self)
    }

    fn capture_delay_us_pct(&self, p: f64) -> u64 {
        CpalCapture::capture_delay_us_pct(self, p)
    }

    fn capture_delay_is_backend(&self) -> bool {
        CpalCapture::capture_delay_is_backend(self)
    }

    fn dropped_samples(&self) -> u64 {
        CpalCapture::dropped_samples(self)
    }

    fn device_lost(&self) -> bool {
        CpalCapture::device_lost(self)
    }
}

/// The capture side's samples, appended by the callback and drained by `read`.
///
/// It is the same bounded ring as playback's, but with the roles reversed: the
/// device is the producer and the consumer is the app's `read`. A block the app
/// did not drain in time is dropped at the oldest end and counted, so a stalled
/// reader cannot grow the microphone's latency either.
fn push_capture(shared: &Shared, samples: &[f32]) {
    shared.ring.push(samples);
}

// -- stream builders, generic over the device's sample format -----------------

fn build_output(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, DeviceError> {
    // One LSB of the device format: the dither amplitude before conversion. A
    // float device needs none.
    let lsb = match format {
        SampleFormat::I16 | SampleFormat::U16 => 1.0 / 32_768.0,
        SampleFormat::I32 | SampleFormat::U32 => 1.0 / 2_147_483_648.0,
        _ => 0.0,
    };
    match format {
        SampleFormat::F32 => output_typed::<f32>(device, config, shared, lsb),
        SampleFormat::I16 => output_typed::<i16>(device, config, shared, lsb),
        SampleFormat::U16 => output_typed::<u16>(device, config, shared, lsb),
        SampleFormat::I32 => output_typed::<i32>(device, config, shared, lsb),
        other => Err(DeviceError(format!(
            "unsupported output sample format {other:?}"
        ))),
    }
}

fn output_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
    dither_lsb: f32,
) -> Result<cpal::Stream, DeviceError>
where
    T: SizedSample + FromSample<f32>,
{
    let s = Arc::clone(&shared);
    let errs = Arc::clone(&shared);
    let channels = usize::from(config.channels);
    // Allocated once, before the stream runs: the callback below only copies,
    // and a cpal buffer larger than this is processed in whole-frame chunks.
    let mut scratch: Vec<f32> = vec![0.0; MAX_CALLBACK_FRAMES * channels];
    let mut conceal = BoundaryConceal::new(channels);
    // The dither generator, seeded once, outside the callback (`callback.rs`).
    let mut dither = Tpdf::new();
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                // The one-time scheduling request, and nothing else, besides
                // copying: no allocation, no lock, no logging, no getenv.
                s.try_realtime();
                // The render half of the play-to-capture delay, from the
                // backend's own timestamps: when this callback ran against when
                // its block reaches the speaker. Cheap atomics only.
                let ts = info.timestamp();
                let delay = ts.playback.duration_since(ts.callback);
                s.output_delay_us_sum
                    .fetch_add(delay.as_micros() as u64, Ordering::Relaxed);
                s.output_callbacks.fetch_add(1, Ordering::Relaxed);
                let mut done = 0usize;
                while done < data.len() {
                    let take = next_chunk(data.len() - done, channels, scratch.len());
                    if take == 0 {
                        break;
                    }
                    let buf = &mut scratch[..take];
                    let got = s.ring.pop_into(buf);
                    if got < take {
                        let n = s.underruns.fetch_add(1, Ordering::Relaxed) + 1;
                        if s.trace {
                            let unix_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0);
                            s.trace_buf
                                .record(n, unix_ms, s.birth.elapsed().as_millis() as u64);
                        }
                    }
                    // A shortfall is concealed by decaying the last real sample
                    // across the gap and fading the next buffer back in; a hard
                    // zero fill here is the click at the start of playback.
                    conceal.render(buf, got, channels);
                    for (out, &sample) in data[done..done + take].iter_mut().zip(buf.iter()) {
                        // Dither before truncating to an integer format, so the
                        // quantisation error does not correlate with a quiet
                        // tone; a float format adds exactly zero.
                        *out = T::from_sample(sample + dither.step(dither_lsb));
                    }
                    done += take;
                }
            },
            move |e| {
                errs.note_backend(e.kind(), &e.to_string());
            },
            None,
        )
        .map_err(|e| DeviceError(format!("build output stream: {e}")))
}

fn build_input(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, DeviceError> {
    match format {
        SampleFormat::F32 => input_typed::<f32>(device, config, shared),
        SampleFormat::I16 => input_typed::<i16>(device, config, shared),
        SampleFormat::U16 => input_typed::<u16>(device, config, shared),
        SampleFormat::I32 => input_typed::<i32>(device, config, shared),
        other => Err(DeviceError(format!(
            "unsupported input sample format {other:?}"
        ))),
    }
}

fn input_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, DeviceError>
where
    T: SizedSample + Sample,
    f32: FromSample<T>,
{
    let s = Arc::clone(&shared);
    let errs = Arc::clone(&shared);
    let channels = usize::from(config.channels).max(1);
    // Preallocated for the same reason as playback's: no allocation while the
    // stream runs. A device buffer longer than this is truncated, which cannot
    // happen with a millisecond-scale period and is counted by the ring as a
    // dropped block if it ever did.
    let mut block: Vec<f32> = vec![0.0; MAX_CALLBACK_FRAMES * channels];
    device
        .build_input_stream(
            *config,
            move |data: &[T], info: &cpal::InputCallbackInfo| {
                s.try_realtime();
                let n = data.len().min(block.len());
                let mut sum = 0.0f64;
                for (slot, &sample) in block[..n].iter_mut().zip(data.iter()) {
                    let v = f32::from_sample(sample);
                    *slot = v;
                    sum += f64::from(v) * f64::from(v);
                }
                push_capture(&s, &block[..n]);
                // The period and callback count: a send-path report reads these
                // to say what the device holds and how it is scheduled.
                s.callbacks.fetch_add(1, Ordering::Relaxed);
                s.last_block_frames
                    .store((n / channels) as u32, Ordering::Relaxed);
                // The backend's own capture-to-callback gap, when it reports one
                // (ALSA via `snd_pcm_status`): the buffer below the ring. cpal's
                // WASAPI shared-mode host does not populate the capture instant,
                // so there it stays 0 = "not reported"; the first non-zero value
                // flags that the backend is the source, and until then the
                // accessors quote the period floor (see `capture_period_us`).
                let ts = info.timestamp();
                let delay_us = ts.callback.duration_since(ts.capture).as_micros() as u64;
                if delay_us > 0 {
                    s.capture_delay_backend.store(true, Ordering::Relaxed);
                }
                s.capture_delay_us_sum
                    .fetch_add(delay_us, Ordering::Relaxed);
                s.delay_ring.record(delay_us);
                // RMS of this block, so a meter reads the device's level even
                // before anything drains the ring.
                let rms = (sum / n.max(1) as f64).sqrt() as f32;
                s.level_bits.store(rms.to_bits(), Ordering::Relaxed);
            },
            move |e| {
                errs.note_backend(e.kind(), &e.to_string());
            },
            None,
        )
        .map_err(|e| DeviceError(format!("build input stream: {e}")))
}

// -- the WASAPI default-device apartment regression (Windows) -----------------

/// The fix's load-bearing property, checked on the real call site: a
/// [`DeviceSelection::Default`] pick opens a **specific** `IMMDevice` (resolved
/// through `device_by_id`), never cpal's virtual `Default` handle.
///
/// cpal's `Default` handle is activated through `ActivateAudioInterfaceAsync`,
/// which fails with `RPC_E_CHANGED_MODE` (0x80010106) once the process is an MTA
/// and cpal's endpoint-notification callbacks have turned Windows thread-pool
/// threads into an STA (RustAudio/cpal#1402); the specific `IMMDevice::Activate`
/// path is apartment-agnostic. The poisoning is not reproducible on every host -
/// it depends on which pool thread the async activation lands on - so this test
/// asserts the deterministic invariant the fix guarantees, the handle kind,
/// which is exactly what makes the error unreachable. (The pool-thread
/// reproduction was probed on this host and does not reproduce in isolation.)
///
/// Red-on-revert: restoring `host.default_input_device()` as the `Default` arm
/// makes the debug form carry `DefaultInput` instead of `Specific`, and fails.
/// A host with no default endpoint in either direction fails the test too, so a
/// revert cannot silently no-op by skipping every check.
#[cfg(all(windows, feature = "audio-device"))]
#[test]
fn a_default_pick_opens_a_specific_device_not_cpal_async_default_handle() {
    // cpal's WASAPI `Device` debug form prints its `DeviceHandle`:
    // `Specific(IMMDevice(..))`, `DefaultInput`, or `DefaultOutput`.
    let mut checked = false;
    if let Ok(device) = input_device_for(&DeviceSelection::Default) {
        checked = true;
        let dbg = format!("{device:?}");
        assert!(
            dbg.contains("Specific"),
            "input Default did not resolve to a specific IMMDevice: {dbg}"
        );
        assert!(
            !dbg.contains("DefaultInput"),
            "input Default took cpal's async Default handle: {dbg}"
        );
    }
    if let Ok(device) = output_device_for(&DeviceSelection::Default) {
        checked = true;
        let dbg = format!("{device:?}");
        assert!(
            dbg.contains("Specific"),
            "output Default did not resolve to a specific IMMDevice: {dbg}"
        );
        assert!(
            !dbg.contains("DefaultOutput"),
            "output Default took cpal's async Default handle: {dbg}"
        );
    }
    // The invariant is only vouched for when a default endpoint actually opened;
    // otherwise every assertion above was skipped and the test must not pass.
    assert!(
        checked,
        "no default audio endpoint on this host; the apartment invariant was not \
         exercised, so this test cannot vouch for the fix"
    );
}

/// `true` when an error string is the COM apartment bug: cpal renders it as
/// `RPC_E_CHANGED_MODE` and/or `Cannot change thread mode after it is set.
/// (os error -2147417850)`, so match the name, the hex and signed forms, and
/// the phrase. Used by the apartment regression tests.
#[cfg(test)]
fn is_rpc(e: &str) -> bool {
    e.contains("RPC_E_CHANGED_MODE")
        || e.contains("80010106")
        || e.contains("-2147417850")
        || e.to_ascii_lowercase().contains("thread mode")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The WSLg pulse shim's `snd_pcm_avail_delay` EIO must not read as a fault:
    /// the Step 4 manual check counted a long run of them in the first minute of
    /// a call whose audio kept playing. The exact message is what cpal's error
    /// callback printed. A genuine backend fault still counts as one.
    #[test]
    fn the_avail_delay_eio_is_a_stall_and_a_real_fault_is_an_error() {
        let s = Shared::new(1024);
        s.note_backend(
            cpal::ErrorKind::BackendError,
            "ALSA function 'snd_pcm_avail_delay' failed with error 'I/O error (5)'",
        );
        assert_eq!(s.errors.load(Ordering::Relaxed), 0);
        assert_eq!(s.backend_stalls.load(Ordering::Relaxed), 1);
        assert_eq!(s.recoveries.load(Ordering::Relaxed), 0);

        s.note_backend(cpal::ErrorKind::DeviceNotAvailable, "device disconnected");
        assert_eq!(s.errors.load(Ordering::Relaxed), 1);
        assert_eq!(s.backend_stalls.load(Ordering::Relaxed), 1);

        // An xrun still lands in the recovery counter, not either of these.
        s.note_backend(cpal::ErrorKind::Xrun, "buffer underrun");
        assert_eq!(s.recoveries.load(Ordering::Relaxed), 1);
        assert_eq!(s.errors.load(Ordering::Relaxed), 1);
        assert_eq!(s.backend_stalls.load(Ordering::Relaxed), 1);
    }

    /// A producer that outruns the reader makes `push` discard the **oldest**
    /// samples, and the discarded count is what a report must quote: the app-side
    /// `capture_overrun` counts a *different* queue and stays at zero while the
    /// device ring throws audio away. This is the number `dropped_samples()`
    /// surfaces, proven without a sound card.
    #[test]
    fn a_producer_that_outruns_the_reader_drops_the_oldest_and_counts_them() {
        let cap = 8192;
        let ring = Ring::with_capacity(cap);
        assert_eq!(ring.dropped(), 0);

        // Exactly full: nothing discarded yet.
        ring.push(&vec![0.25f32; cap]);
        assert_eq!(ring.len(), cap);
        assert_eq!(ring.dropped(), 0, "a full but unwrapped ring drops nothing");

        // One more sample with no pop: the oldest is discarded to make room, and
        // the ring stays at capacity rather than growing.
        ring.push(&[0.5f32]);
        assert_eq!(ring.dropped(), 1, "the overflow was not counted");
        assert_eq!(ring.len(), cap, "the ring grew past its capacity");

        // The newest sample survived; the oldest is the one that went.
        let mut out = vec![0.0f32; cap];
        assert_eq!(ring.pop_into(&mut out), cap);
        assert_eq!(out[0], 0.25, "the second-oldest sample moved to the front");
        assert_eq!(
            out[cap - 1],
            0.5,
            "the newest sample is kept, the oldest gone"
        );
    }

    /// A slot the consumer frees while the producer is choosing what to discard
    /// is no longer discarded. Re-deriving the count each pass is what keeps
    /// `dropped` exact and the ring full when producer and consumer overlap; a
    /// stale count over-reports the discard and under-fills the ring.
    #[test]
    fn the_discard_count_shrinks_when_the_consumer_frees_a_slot() {
        // The decision function. Six new samples into an eight-slot ring already
        // holding six: discard four so the newest six plus the newest two fit.
        assert_eq!(discard_needed(6, 8, 6), 4);
        // The consumer freed one slot first, so only three are discarded.
        assert_eq!(discard_needed(6, 8, 5), 3);
        // Room already available: nothing to discard.
        assert_eq!(discard_needed(6, 8, 2), 0);
        // A burst larger than the ring keeps the newest `cap`, discarding the
        // rest of the burst as well as everything unread.
        assert_eq!(discard_needed(20, 8, 4), 16);

        // The loop that uses it, with the consumer advancing between the first
        // pass's count and its CAS — the interleaving the strong test above
        // cannot reach. Six new samples into an eight-slot ring holding six:
        // four would be discarded, but a pop frees one slot before the CAS, so
        // exactly three are. Reverting the per-pass re-derivation over-counts
        // `dropped` and under-fills the ring, so the two assertions below fail
        // then; the exact stale figure depends on how the revert is written.
        let ring = Ring::with_capacity(8);
        ring.push(&[1.0f32; 6]);
        let mut freed = false;
        ring.push_impl(&[2.0f32; 6], || {
            if !freed {
                freed = true;
                let mut one = [0.0f32; 1];
                assert_eq!(ring.pop_into(&mut one), 1, "the hook freed one slot");
            }
        });
        assert_eq!(
            ring.dropped(),
            3,
            "the freed slot was still counted as dropped"
        );
        assert_eq!(ring.len(), 8, "the ring was under-filled");
    }

    /// A `writei` EIO is not the position query: it must stay an error.
    #[test]
    fn only_the_position_query_eio_is_a_stall() {
        assert!(!is_avail_delay_stall(
            "ALSA function 'snd_pcm_writei' failed with error 'I/O error (5)'"
        ));
        assert!(!is_avail_delay_stall(
            "ALSA function 'snd_pcm_avail_delay' failed with error 'Broken pipe (32)'"
        ));
        assert!(is_avail_delay_stall(
            "ALSA function 'snd_pcm_avail_delay' failed with error 'I/O error (5)'"
        ));
    }

    /// The underrun trace publishes a whole row before the writer's counter
    /// moves: a drainer reading `written` never sees a half-written timestamp.
    #[test]
    fn the_underrun_trace_publishes_rows_in_order() {
        let t = UnderrunTrace::new();
        for k in 0..(TRACE_SLOTS as u64 + 3) {
            t.record(k + 1, 1_000 + k, k);
        }
        let written = t.written();
        assert_eq!(written, TRACE_SLOTS as u64 + 3);
        let (n, unix_ms, since_ms) = t.read(written - 1);
        assert_eq!(
            (n, unix_ms, since_ms),
            (written, 1_000 + written - 1, written - 1)
        );
        // The table is a ring: the oldest rows are the ones overwritten, and the
        // reader is told how many were lost by comparing `written` with its own
        // cursor rather than by reading a slot twice.
        let (n, _, _) = t.read(written - TRACE_SLOTS as u64);
        assert_eq!(n, written - TRACE_SLOTS as u64 + 1);
    }

    /// The delay window keeps the newest `DELAY_SLOTS` samples in order, and the
    /// percentile reads a percentile: a bimodal window's p50 and p95 land in
    /// their two modes rather than in the mean between them.
    #[test]
    fn the_delay_window_keeps_the_newest_samples_and_percentiles_them() {
        let r = DelayRing::new();
        // Fill more than the window: only the last DELAY_SLOTS survive.
        for k in 0..(DELAY_SLOTS as u64 + 500) {
            r.record(k);
        }
        let s = r.snapshot();
        assert_eq!(s.len(), DELAY_SLOTS);
        assert_eq!(s[0], 500);
        assert_eq!(*s.last().unwrap(), (DELAY_SLOTS as u64 + 499) as u32);

        // 90 x 2 ms (2000 us) then 10 x 60 ms (60000 us): the mean is pulled up,
        // the median stays in the low mode, the p95 lands in the high one.
        let r = DelayRing::new();
        for _ in 0..90 {
            r.record(2_000);
        }
        for _ in 0..10 {
            r.record(60_000);
        }
        let mut s = r.snapshot();
        assert_eq!(delay_pct(&mut s, 0.50), 2_000);
        assert_eq!(delay_pct(&mut s, 0.95), 60_000);
        assert_eq!(delay_pct(&mut s, 1.0), 60_000);
        assert_eq!(delay_pct(&mut [], 0.50), 0);
    }

    /// cpal's ALSA host reports an `Xrun` through the error callback and then
    /// recovers the stream; the user's clean two-minute run read `errors=258`
    /// because those recoveries were counted as faults. Keep them apart.
    #[test]
    fn a_recovered_xrun_is_not_a_backend_error() {
        let s = Shared::new(64);
        s.note_backend(
            cpal::ErrorKind::Xrun,
            "a buffer underrun or overrun occurred",
        );
        s.note_backend(
            cpal::ErrorKind::Xrun,
            "a buffer underrun or overrun occurred",
        );
        assert_eq!(s.recoveries.load(Ordering::Relaxed), 2);
        assert_eq!(s.errors.load(Ordering::Relaxed), 0);

        s.note_backend(cpal::ErrorKind::DeviceNotAvailable, "device disconnected");
        assert_eq!(s.recoveries.load(Ordering::Relaxed), 2);
        assert_eq!(s.errors.load(Ordering::Relaxed), 1);
    }

    /// The Windows defect: cpal's WASAPI shared-mode host leaves
    /// `InputCallbackInfo`'s capture instant unset, so every backend delta is 0
    /// and the report printed `dev_delay_ms=0.0` for a device that plainly has
    /// latency. The accessors must quote the period floor instead — a truthful
    /// non-zero — and a backend-reported delta, when there is one, must win over
    /// it. The two halves are pure, so no sound card is needed.
    #[test]
    fn the_capture_delay_falls_back_to_one_period_when_the_backend_reports_none() {
        // A 320-frame period at 48 kHz is 6666 us: one period, non-zero.
        let floor = capture_period_us(320, 48_000);
        assert_eq!(floor, 6_666);

        // A stream that always reports 0 (no capture instant): the floor, not 0.
        assert!(floor > 0);
        assert_eq!(capture_delay_us_effective(false, 0, floor), floor);

        // A backend-reported delta wins over the floor.
        assert_eq!(capture_delay_us_effective(true, 27_400, floor), 27_400);

        // Before a callback fixes the period there is nothing honest to quote.
        assert_eq!(capture_period_us(0, 48_000), 0);
        assert_eq!(capture_period_us(320, 0), 0);
    }

    /// A `DeviceNotAvailable` or `DeviceChanged` latches `lost`; an `Xrun` does
    /// not. The flag is what tells a caller the handle is dead, so it must not be
    /// confused with a recoverable buffer event the stream survives.
    #[test]
    fn a_lost_device_sets_the_flag_and_an_xrun_does_not() {
        let s = Shared::new(64);
        assert!(!s.lost.load(Ordering::Relaxed));
        s.note_backend(
            cpal::ErrorKind::Xrun,
            "a buffer underrun or overrun occurred",
        );
        assert!(
            !s.lost.load(Ordering::Relaxed),
            "an xrun is recovered by the stream and is not a device loss"
        );
        s.note_backend(cpal::ErrorKind::DeviceChanged, "the default device changed");
        assert!(s.lost.load(Ordering::Relaxed));
    }

    /// [`resolve_default`] reads the current OS default's id and reopens it
    /// through the caller's `device_by_id` lookup — the helper half of the
    /// apartment fix (RustAudio/cpal#1402). The Windows test below pins the same
    /// property on the real `input_device_for`/`output_device_for` call sites,
    /// where the red-on-revert lives; this one runs wherever a default input
    /// enumerates and checks the helper does not bypass the lookup.
    #[test]
    fn a_default_pick_resolves_through_the_specific_device_lookup() {
        let host = cpal::default_host();
        let Some(default) = host.default_input_device() else {
            // No input endpoint on this host: nothing to resolve. The
            // Windows open-path test still exercises the rest.
            return;
        };
        let want = default.id().ok();
        let mut asked: Option<cpal::DeviceId> = None;
        let resolved = resolve_default("input", Some(default), |id| {
            asked = Some(id.clone());
            host.device_by_id(id)
        });
        assert_eq!(
            asked, want,
            "Default did not resolve through device_by_id (it took cpal's async Default handle)"
        );
        if let Err(e) = &resolved {
            assert!(!is_rpc(&e.0), "a default open hit the apartment bug: {e}");
        }
    }
}
