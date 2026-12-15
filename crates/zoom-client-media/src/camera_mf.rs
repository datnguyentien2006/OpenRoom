//! The Windows camera: Media Foundation behind the [`Capture`] seam.
//!
//! Media Foundation is an OS component, so this adapter adds no redistributable
//! and no build-time package: the `windows` crate is a Rust projection of the
//! SDK headers (no `bindgen`), and MF itself ships with Windows. That is the
//! Windows half of the same decision `camera_v4l` records for Linux — reach the
//! platform through its own header-declared interface, and install nothing.
//!
//! # Shape
//!
//! It initializes a COM apartment, starts MF, enumerates video-capture devices,
//! activates the chosen one, and drives an `IMFSourceReader` — the standard
//! "capture one webcam" recipe. The reader is asked for `YUY2` first and `NV12`
//! second, the two packed/semi-planar formats the shared converters in
//! [`crate::camera`] understand; video processing is enabled on the reader so
//! the frame size can be requested and the pixel format converted by MF rather
//! than by a device-specific path.
//!
//! # `ReadSample` is asynchronous, so a pull never blocks
//!
//! The reader is created with `MF_SOURCE_READER_ASYNC_CALLBACK`, so
//! `ReadSample` returns at once and the framed data arrives through
//! `IMFSourceReaderCallback::OnReadSample` on a thread MF owns. The callback
//! converts the sample to a [`YuvFrame`] — the conversion runs where the sample
//! is valid — and leaves it in a slot that [`Capture::frame`] drains without
//! taking a lock while the device is stalled. One `ReadSample` request is kept
//! outstanding; the pull re-arms it after taking a frame.
//!
//! The point is the failure mode: on a stalled camera the synchronous form
//! blocked every pull for as long as the device hung. Here a stalled device
//! simply never fills the slot, so [`Capture::frame`] returns `None` and the
//! supervisor's bounded shutdown is a formality — it can drop the reader, and
//! MF cancels the outstanding request. No thread is left in a blocking call
//! that only ends when the device does. The one thing the callback cannot do is
//! reach back into the reader: it holds only the slot, never the reader, so
//! there is no reference cycle and no MF interface on a second thread.
//!
//! # A second process on the camera
//!
//! The reader does not open the camera itself: Media Foundation reaches the
//! device through the Windows Frame Server, the broker the whole system's
//! capture APIs share. Whether two applications may be on one camera at the same
//! time is the driver's decision, surfaced through that broker — MF neither
//! requires sharing nor promises it, and a driver may hand the camera to the
//! first opener alone. On this host it did not share: with a device already held
//! by another process the open failed. So a busy camera is a real, named failure
//! here — [`describe_open_error`] says another application is using the camera —
//! not a silent retry that pretends the device is merely slow.
//!
//! # Partly verified on this host's device
//!
//! There is no Windows venue in CI (`docs/desktop-rust-inventory.md`, ADR-0023).
//! The native bring-up (2026-11-26) built and ran this on real MSVC and the real
//! SDK headers, and `camera_probe` opened **this host's camera** through the
//! asynchronous reader: `YUY2` was negotiated at every size and samples were
//! delivered and converted (receipt:
//! `docs/perf/raw/windows-native-2026-11-26.txt`). What is still unproven is the
//! rest of what a camera has to do: the device is slow (~8 fps) and its picture
//! is a near-flat gray, so a moving, textured scene, the **NV12** path (this
//! device chose `YUY2`, so the stride assumption never ran) and unplug/replug
//! have not been exercised. `.github/workflows/windows.yml` remains dispatch-only
//! and has never run.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaEvent, IMFMediaSource, IMFSample, IMFSourceReader,
    IMFSourceReaderCallback, IMFSourceReaderCallback_Impl, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_E_NOTACCEPTING,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ASYNC_CALLBACK, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromMediaSource,
    MFEnumDeviceSources, MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_NV12,
    MFVideoFormat_YUY2,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, HRESULT, PWSTR, Ref, Result as WinResult, implement};

use crate::camera::{nv12_to_i420, packed_yuyv_to_i420};
use crate::capture::{Capture, Switchable};
use crate::frame::YuvFrame;

/// The stream index of the first video stream: `MF_SOURCE_READER_FIRST_VIDEO_STREAM`
/// is `-4` in the SDK, cast to the unsigned `DWORD` the API takes.
fn video_stream() -> u32 {
    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32
}

/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)` — a named failure when no camera matches.
fn not_found() -> windows::core::Error {
    windows::core::Error::from_hresult(HRESULT(0x8007_0490u32 as i32))
}

/// `MF_E_INVALIDMEDIATYPE` — the device would not give a format we convert.
fn no_usable_format() -> windows::core::Error {
    windows::core::Error::from_hresult(HRESULT(0xc00d_36bcu32 as i32))
}

/// `E_ACCESSDENIED` — the Frame Server refused the open, which is what a camera
/// already held by another process reports.
fn access_denied() -> HRESULT {
    HRESULT(0x8007_0005u32 as i32)
}

/// `MF_E_VIDEO_RECORDING_DEVICE_IN_USE` — Media Foundation's own "camera busy".
fn device_in_use() -> HRESULT {
    HRESULT(0xc00d_3704u32 as i32)
}

/// Name a failed open step in words fit for the supervisor's log.
///
/// The `step` wrapper has already put the failing call into `e`'s message; here
/// the two codes a *user* can act on get a plain sentence — the camera is
/// held by another application — and everything else keeps the step and the raw
/// `HRESULT` in hex, because "open failed" with no code is not actionable. The
/// code also appears again from [`windows::core::Error`]'s `Display`, which the
/// desktop's `map_err` formats, so the string the supervisor keeps carries the
/// hex twice; a repeated code is a small price for one that can never be lost on
/// the way to the log.
pub fn describe_open_error(e: &windows::core::Error) -> String {
    let code = e.code();
    let hex = code.0 as u32;
    if code == access_denied() || code == device_in_use() {
        format!(
            "{} — another application is using the camera (HRESULT {hex:#010X})",
            e.message()
        )
    } else {
        format!("{} (HRESULT {hex:#010X})", e.message())
    }
}

/// Run one fallible MF/COM step, adding the call's name and the raw `HRESULT` to
/// the error it returns.
///
/// Every step in [`MfCamera::open`] goes through this rather than a bare `?`, so
/// a failure leaves behind "which call" and "which code" instead of collapsing
/// into a faceless "the camera did not open" — the whole point of the W-B fix.
fn step<T>(what: &str, r: WinResult<T>) -> WinResult<T> {
    r.map_err(|e| {
        let labeled = windows::core::Error::new(e.code(), format!("{what}: {}", e.message()));
        windows::core::Error::new(e.code(), describe_open_error(&labeled))
    })
}

/// Enumerate the machine's video-capture devices as
/// `(stable id, friendly name, is_default)`.
///
/// The stable id is the device's Media Foundation **symbolic link**
/// (`MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK`) — the same string
/// [`MfCamera::open_selected`] matches, stable across a replug and a reboot. The
/// first device is the default, matching [`MfCamera::first`]. A device whose
/// symbolic link cannot be read is skipped: a handle nothing can reopen is not a
/// device. A device whose friendly name cannot be read is kept with a blank
/// label, which the selection model's `sanitize_devices` names by its id.
///
/// COM is initialized and MF started for the enumeration and torn down again
/// before this returns, so merely listing devices holds neither. A machine where
/// either will not start yields an empty list rather than a panic — no cameras is
/// the truth there.
pub fn enumerate() -> Vec<(String, String, bool)> {
    let Ok(_com) = ComApartment::init() else {
        return Vec::new();
    };
    let Ok(_mf) = MfSession::start() else {
        return Vec::new();
    };
    let Ok(activates) = enumerate_activates() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(activates.len());
    for activate in &activates {
        let id = read_attr_string(
            activate,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
        )
        .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let label =
            read_attr_string(activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_default();
        let is_default = out.is_empty();
        out.push((id, label, is_default));
    }
    out
}

/// The machine's video-capture devices as Media Foundation activation objects.
///
/// The caller must hold an MF session open across both this call and the use of
/// the returned `IMFActivate`s: they are MF objects, and `MFShutdown` (which a
/// dropped [`MfSession`] performs) must not happen under them. The device array
/// MF allocates is freed here; the activation objects are moved out of it into
/// the vector and owned by the caller.
fn enumerate_activates() -> WinResult<Vec<IMFActivate>> {
    let enum_attrs = step("MFCreateAttributes", unsafe { new_attributes(1) })?;
    step("SetGUID", unsafe {
        enum_attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )
    })?;
    let mut count: u32 = 0;
    let mut devices: *mut Option<IMFActivate> = std::ptr::null_mut();
    step("MFEnumDeviceSources", unsafe {
        MFEnumDeviceSources(&enum_attrs, &mut devices, &mut count)
    })?;
    if devices.is_null() || count == 0 {
        unsafe { CoTaskMemFree(Some(devices as *const c_void)) };
        return Ok(Vec::new());
    }
    let mut activates = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        // SAFETY: MFEnumDeviceSources filled each of the `count` slots with
        // an interface reference owned by that slot; moving it out with
        // ptr::read exactly once transfers that reference to the vector.
        // CoTaskMemFree below frees only the array memory, never the moved
        // references, so nothing is cloned, leaked, or released twice.
        let activate = unsafe { std::ptr::read(devices.add(index)) };
        if let Some(activate) = activate {
            activates.push(activate);
        }
    }
    unsafe { CoTaskMemFree(Some(devices as *const c_void)) };
    Ok(activates)
}

/// Read one string attribute from `attrs`, copying it out and freeing the
/// `CoTaskMem` buffer MF allocated.
///
/// `None` when the attribute is absent or its value is not valid UTF-16; the
/// caller decides whether that is a skip (an id) or a blank label (a name).
fn read_attr_string(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut value = PWSTR::null();
    let mut len: u32 = 0;
    if unsafe { attrs.GetAllocatedString(key, &mut value, &mut len) }.is_err() || value.is_null() {
        return None;
    }
    let text = unsafe { value.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(value.as_ptr() as *const c_void)) };
    text
}

/// A thread's COM apartment, held for as long as the camera needs it.
///
/// `MFStartup` requires COM to be up. If the thread already initialized it in
/// another mode, `CoInitializeEx` returns `RPC_E_CHANGED_MODE`; that is usable
/// and must **not** be balanced by a `CoUninitialize`, so the flag records it.
struct ComApartment {
    uninit: bool,
}

impl ComApartment {
    fn init() -> WinResult<Self> {
        // `CoInitializeEx` returns a bare `HRESULT` rather than a `Result`,
        // because RPC_E_CHANGED_MODE (already initialized in another mode) is
        // usable-but-not-ours, distinct from both success codes.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == HRESULT(0x8001_0106u32 as i32) {
            // RPC_E_CHANGED_MODE: COM is already up on this thread in another
            // mode. Usable; this call did not increment the count, so it must
            // not be balanced by a CoUninitialize.
            tracing::warn!(
                "camera_mf: COM already initialized in another mode (RPC_E_CHANGED_MODE); using the existing apartment"
            );
            return Ok(Self { uninit: false });
        }
        hr.ok()?;
        // Both S_OK and S_FALSE are successes that increment this thread's
        // COM reference count (S_FALSE only means the apartment already
        // existed in this mode), so both must be balanced by exactly one
        // CoUninitialize from this guard's Drop.
        Ok(Self { uninit: true })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() }
        }
    }
}

/// A Media Foundation session: `MFStartup` on construction, `MFShutdown` on
/// drop.
///
/// A separate guard, because the *order* is the point: a struct's fields drop in
/// declaration order, and [`MfCamera`] declares the reader before this, so the
/// reader's MF objects are released before the platform shuts down. Calling
/// `MFShutdown` from `MfCamera::drop`'s body would shut the platform down while
/// the reader (and its source) were still alive — the one ordering the SDK
/// forbids.
struct MfSession;

impl MfSession {
    fn start() -> WinResult<Self> {
        unsafe { MFStartup(MF_VERSION, 0)? };
        Ok(Self)
    }
}

impl Drop for MfSession {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// Which pixel format the reader gave us, so a frame knows how to unpack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MfFormat {
    /// Packed `YUY2`, each pair `Y0 U0 Y1 V0`.
    Yuy2,
    /// Semi-planar `NV12`: a luma plane, then interleaved `UV`.
    Nv12,
}

/// The negotiated geometry, copied into the callback once at open and read when
/// a sample is converted.
#[derive(Clone, Copy, Debug)]
struct Geometry {
    width: u32,
    height: u32,
    format: MfFormat,
    /// The settled media type's default stride (bytes per row). Always
    /// positive: open rejects a negative (bottom-up) stride outright.
    stride: i32,
}

impl Geometry {
    /// The stride to hand a converter: the negotiated stride when positive,
    /// else the tightly packed row width for the format.
    fn stride_u32(&self) -> u32 {
        if self.stride > 0 {
            self.stride as u32
        } else {
            match self.format {
                MfFormat::Nv12 => self.width,
                MfFormat::Yuy2 => self.width.saturating_mul(2),
            }
        }
    }
}

/// What the callback fills and the pull drains.
///
/// Shared across two threads — MF's callback thread and the camera's own — so it
/// holds plain Rust, never a COM interface: `YuvFrame` is `Send`, and the
/// `IMFSourceReader`/`IMFSample` types are `!Send` and stay where they are. The
/// sample is converted to a frame on the callback thread, before the callback
/// returns and the sample becomes invalid.
struct Shared {
    /// The newest converted frame, taken by the next pull.
    frame: Mutex<Option<YuvFrame>>,
    /// The size and format the reader settled on, published before the first
    /// `ReadSample` and read by every callback after it.
    geometry: Mutex<Option<Geometry>>,
    /// True while one `ReadSample` request is outstanding. MF answers exactly
    /// one callback per request, and a second request while one is pending is
    /// rejected, so the pull and the open share this flag.
    pending: AtomicBool,
    /// True from the moment a flush is asked for until MF's `OnFlush` answers
    /// it. A flush is asynchronous — it cancels the outstanding request and
    /// refuses a new `ReadSample` with `MF_E_NOTACCEPTING` until `OnFlush`
    /// lands — so the pull must not arm one while this is set, or a late
    /// `OnFlush` would clear `pending` out from under the new request.
    flush_pending: AtomicBool,
    /// Set by the callback when the device reports an error or end of stream.
    /// The next pull closes rather than reporting a frame forever.
    failed: AtomicBool,
}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            frame: Mutex::new(None),
            geometry: Mutex::new(None),
            pending: AtomicBool::new(false),
            flush_pending: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        })
    }

    /// Convert a delivered sample and leave it as the newest frame.
    ///
    /// Runs on MF's callback thread while the sample is still valid. A short or
    /// locked buffer is a dropped frame, not a failure; the next request will
    /// bring another.
    fn publish(&self, sample: &IMFSample) {
        let geometry = *self.geometry.lock().unwrap_or_else(|e| e.into_inner());
        let Some(geometry) = geometry else { return };

        let Ok(buffer) = (unsafe { sample.ConvertToContiguousBuffer() }) else {
            return;
        };
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut max_len: u32 = 0;
        let mut cur_len: u32 = 0;
        if unsafe { buffer.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len)) }.is_err() {
            return;
        }
        let frame = if ptr.is_null() {
            None
        } else {
            // SAFETY: `Lock` filled `ptr` with the buffer's own bytes and
            // `cur_len` with how many are valid; the converters copy out of the
            // slice before the unlock below, so it never outlives the lock.
            let bytes = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
            match geometry.format {
                MfFormat::Yuy2 => packed_yuyv_to_i420(
                    bytes,
                    geometry.width,
                    geometry.height,
                    geometry.stride_u32(),
                ),
                MfFormat::Nv12 => nv12_to_i420(
                    bytes,
                    geometry.width,
                    geometry.height,
                    geometry.stride_u32(),
                ),
            }
        };
        unsafe {
            let _ = buffer.Unlock();
        }
        if let Some(frame) = frame {
            *self.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(frame);
        }
    }
}

/// The `IMFSourceReaderCallback` that delivers samples.
///
/// MF holds one of these for as long as the reader lives and calls it on a
/// thread it owns. It holds only [`Shared`] — never the reader — so there is no
/// reference cycle, and because nothing here is a COM interface it can live
/// behind an `Arc` without an `unsafe impl Send`.
#[implement(IMFSourceReaderCallback)]
struct SampleSink {
    shared: Arc<Shared>,
}

impl IMFSourceReaderCallback_Impl for SampleSink_Impl {
    fn OnReadSample(
        &self,
        hrstatus: HRESULT,
        _stream: u32,
        flags: u32,
        _timestamp: i64,
        sample: Ref<IMFSample>,
    ) -> WinResult<()> {
        // A completion that lands while a flush is in flight answers a request
        // the flush has cancelled (or one racing it): it must not touch the
        // handshake — `OnFlush` owns clearing `pending` — and a cancelled
        // request's status is not a device failure.
        if self.shared.flush_pending.load(Ordering::Acquire) {
            return Ok(());
        }
        // `pending` is cleared LAST, at the very end of every non-flush
        // path: a pull that sees pending == false is then guaranteed to
        // also see the failed flag or the published frame this callback
        // sets, never a window where the request looks answered but its
        // outcome is not yet visible.
        if hrstatus.is_err() || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            self.shared.failed.store(true, Ordering::Release);
            self.shared.pending.store(false, Ordering::Release);
            return Ok(());
        }
        // The asynchronous callback also fires for a stream tick, whose sample
        // is null: nothing new this time, and not a failure.
        if let Some(sample) = sample.cloned() {
            self.shared.publish(&sample);
        }
        self.shared.pending.store(false, Ordering::Release);
        Ok(())
    }

    fn OnFlush(&self, _stream: u32) -> WinResult<()> {
        // A flush answers the outstanding request by discarding it. Drop the
        // frame first, then clear the request flag, then the flush marker last:
        // a pull that reads `flush_pending == false` is guaranteed to also see
        // `pending == false` and an empty slot, so it can arm the next request
        // without the flush clearing state out from under it.
        *self.shared.frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.pending.store(false, Ordering::Release);
        self.shared.flush_pending.store(false, Ordering::Release);
        Ok(())
    }

    fn OnEvent(&self, _stream: u32, _event: Ref<IMFMediaEvent>) -> WinResult<()> {
        Ok(())
    }
}

/// A Windows camera, open and producing frames.
pub struct MfCamera {
    reader: IMFSourceReader,
    shared: Arc<Shared>,
    width: u32,
    height: u32,
    open: bool,
    /// Declared after `reader`: drop order is declaration order, so the reader
    /// releases its MF objects before the session shuts the platform down.
    _mf: MfSession,
    _com: ComApartment,
}

impl MfCamera {
    /// Open the camera at `index` (`0` is the first) and negotiate a format and
    /// size as close to `width × height` as the device allows.
    ///
    /// The size actually agreed is what [`Capture::dimensions`] reports, since
    /// MF may pick a supported mode near the request rather than the request.
    pub fn open(index: usize, width: u32, height: u32) -> WinResult<Self> {
        let com = step("ComApartment::init", ComApartment::init())?;
        // MFStartup before anything else MF, and the guard shuts it down on
        // every return path — including the errors below.
        let mf = step("MfSession::start", MfSession::start())?;
        let activates = enumerate_activates()?;
        if activates.is_empty() {
            return Err(not_found());
        }
        // The index is clamped, so asking for camera 3 of 2 opens the last.
        let last = activates.len() - 1;
        let activate = activates
            .into_iter()
            .nth(index.min(last))
            .ok_or_else(not_found)?;
        Self::open_activate(mf, com, activate, width, height)
    }

    /// Open the camera whose Media Foundation symbolic link is `id`.
    ///
    /// The id is one [`enumerate`] returned. When no device matches — the camera
    /// was unplugged between the list and the open — the first camera is opened
    /// instead, which is the graceful fallback the picker's selection model asks
    /// for; an empty device list is [`not_found`].
    pub fn open_selected(id: &str, width: u32, height: u32) -> WinResult<Self> {
        let com = step("ComApartment::init", ComApartment::init())?;
        let mf = step("MfSession::start", MfSession::start())?;
        let activates = enumerate_activates()?;
        if activates.is_empty() {
            return Err(not_found());
        }
        // First exact match wins; the first device is remembered so a gone id
        // still opens a camera rather than failing.
        let mut fallback = None;
        let mut chosen = None;
        for (index, activate) in activates.iter().enumerate() {
            let link = read_attr_string(
                activate,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            )
            .unwrap_or_default();
            if link == id {
                chosen = Some(activate.clone());
                break;
            }
            if index == 0 {
                fallback = Some(activate.clone());
            }
        }
        let activate = chosen.or(fallback).ok_or_else(not_found)?;
        Self::open_activate(mf, com, activate, width, height)
    }

    /// Build a camera from an already-activated device source: the source
    /// reader, the format negotiation and the first armed request, all under a
    /// live MF session.
    ///
    /// The `mf`/`com` guards are passed in rather than made here because the
    /// `IMFActivate` the caller selected was created while that same session was
    /// open: releasing them and starting a second session would leave the
    /// activation object dangling across an `MFShutdown`, which the SDK forbids.
    /// They are declared *before* `activate` so that, on every return path, the
    /// activation object is released first and `MFShutdown` runs last — the order
    /// the SDK requires (parameters drop in reverse declaration order).
    fn open_activate(
        mf: MfSession,
        com: ComApartment,
        activate: IMFActivate,
        width: u32,
        height: u32,
    ) -> WinResult<Self> {
        // Activate the device into a media source, then wrap it in a reader.
        let source: IMFMediaSource = step("ActivateObject", unsafe { activate.ActivateObject() })?;

        // The reader is asynchronous: `ReadSample` returns at once and samples
        // arrive through `SampleSink`. The callback is handed over here, before
        // the reader exists, which is the only time MF accepts it.
        let shared = Shared::new();
        let sink: IMFSourceReaderCallback = SampleSink {
            shared: Arc::clone(&shared),
        }
        .into();

        let reader_attrs = step("MFCreateAttributes", unsafe { new_attributes(2) })?;
        step("SetUINT32", unsafe {
            reader_attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
        })?;
        step("SetUnknown", unsafe {
            reader_attrs.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &sink)
        })?;

        let reader = step("MFCreateSourceReaderFromMediaSource", unsafe {
            MFCreateSourceReaderFromMediaSource(&source, &reader_attrs)
        })?;

        // Try YUY2, then NV12 — the two formats the shared converters know. A
        // refusal means the device will not give that format, so the next is
        // tried; the last refusal is kept so the failure names the call and the
        // code that produced it rather than a bare "no format".
        let mut chosen = None;
        let mut refusal = None;
        for (subtype, format) in [
            (MFVideoFormat_YUY2, MfFormat::Yuy2),
            (MFVideoFormat_NV12, MfFormat::Nv12),
        ] {
            let media_type = step("MFCreateMediaType", unsafe { MFCreateMediaType() })?;
            let size = ((u64::from(width)) << 32) | u64::from(height);
            step("SetGUID", unsafe {
                media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            })?;
            step("SetGUID", unsafe {
                media_type.SetGUID(&MF_MT_SUBTYPE, &subtype)
            })?;
            step("SetUINT64", unsafe {
                media_type.SetUINT64(&MF_MT_FRAME_SIZE, size)
            })?;
            match step("SetCurrentMediaType", unsafe {
                reader.SetCurrentMediaType(video_stream(), None, &media_type)
            }) {
                Ok(()) => {
                    chosen = Some(format);
                    break;
                }
                Err(e) => refusal = Some(e),
            }
        }
        let format = match chosen {
            Some(f) => f,
            None => return Err(refusal.unwrap_or_else(no_usable_format)),
        };

        // The size the reader settled on, which may differ from the request.
        let media_type = step("GetCurrentMediaType", unsafe {
            reader.GetCurrentMediaType(video_stream())
        })?;
        let packed = step("MF_MT_FRAME_SIZE", unsafe {
            media_type.GetUINT64(&MF_MT_FRAME_SIZE)
        })?;
        let (out_w, out_h) = ((packed >> 32) as u32, packed as u32);
        // I420 needs even dimensions of at least 2x2. Anything else is a
        // format this adapter refuses, never a clamped size reported as a
        // successful open (the old max(2) clamp invented geometry).
        if out_w < 2 || out_h < 2 || out_w % 2 != 0 || out_h % 2 != 0 {
            return Err(no_usable_format());
        }
        // The settled type's default stride, bit-cast from the unsigned
        // attribute read. Absent or zero falls back to the tightly packed
        // row width for the format. A NEGATIVE stride means a bottom-up
        // image: rather than publish scrambled rows (no row-flip is
        // attempted here), the open is refused cleanly as no usable format.
        let stride_raw = unsafe { media_type.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.unwrap_or(0);
        let stride_signed = stride_raw as i32;
        if stride_signed < 0 {
            return Err(no_usable_format());
        }
        let stride = if stride_signed == 0 {
            match format {
                MfFormat::Nv12 => i32::try_from(out_w).unwrap_or(i32::MAX),
                MfFormat::Yuy2 => i32::try_from(out_w.saturating_mul(2)).unwrap_or(i32::MAX),
            }
        } else {
            stride_signed
        };

        // Publish the geometry before arming the first read, so the first
        // callback that lands always finds it.
        *shared.geometry.lock().unwrap_or_else(|e| e.into_inner()) = Some(Geometry {
            width: out_w,
            height: out_h,
            format,
            stride,
        });

        let camera = Self {
            reader,
            shared,
            width: out_w,
            height: out_h,
            open: true,
            _mf: mf,
            _com: com,
        };
        // Arm the first request. A failure here is a device that will never
        // produce a frame, so the open fails rather than yielding an idle
        // camera that reports `open`.
        step("arm", camera.arm())?;
        Ok(camera)
    }

    /// The first camera.
    pub fn first(width: u32, height: u32) -> WinResult<Self> {
        Self::open(0, width, height)
    }

    /// Ask for the next sample unless one is already outstanding or a flush is
    /// in flight. Never blocks.
    ///
    /// One request is kept in flight so a frame is waiting when the pull asks;
    /// the caller re-arms after taking it. MF accepts only one outstanding
    /// request, so the `pending` flag is the queue. While a flush is in flight
    /// MF answers the outstanding request with `OnFlush` and refuses a new one
    /// with `MF_E_NOTACCEPTING`, so a pull that lands in that window defers to
    /// the next tick instead of mistaking the refusal for a dead device.
    fn arm(&self) -> WinResult<()> {
        if self.shared.flush_pending.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.shared.pending.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        // Asynchronous mode: the four out-parameters must be null and the sample
        // arrives through the callback.
        let read = unsafe {
            self.reader
                .ReadSample(video_stream(), 0, None, None, None, None)
        };
        if let Err(e) = &read {
            self.shared.pending.store(false, Ordering::Release);
            // A flush that started after the check above is not a device error:
            // its `OnFlush` clears the flush marker and the next pull arms.
            if e.code() == MF_E_NOTACCEPTING {
                return Ok(());
            }
        }
        read
    }
}

/// `MFCreateAttributes`, unwrapped — every caller here wants the attributes.
unsafe fn new_attributes(initial: u32) -> WinResult<IMFAttributes> {
    let mut attrs: Option<IMFAttributes> = None;
    unsafe { MFCreateAttributes(&mut attrs, initial)? };
    Ok(attrs.expect("MFCreateAttributes gave no attributes"))
}

impl Capture for MfCamera {
    fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
        if !self.open {
            return None;
        }
        if self.shared.failed.load(Ordering::Acquire) {
            // A device that errored is finished, not merely slow. Leaving `open`
            // true would make every later pull return `None` — indistinguishable
            // from "nothing yet", which is exactly the lie the trait warns about.
            self.open = false;
            return None;
        }
        let frame = self
            .shared
            .frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // Keep exactly one request in flight. If the reader refuses one while
        // none should be outstanding, the device is gone; report the frame we
        // have (if any) and close on the next pull.
        if self.arm().is_err() {
            self.open = false;
        }
        frame
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl Drop for MfCamera {
    fn drop(&mut self) {
        // Cancel an outstanding `ReadSample` so the reader can be released at
        // once instead of waiting on a stalled device. The callback object is
        // released with the reader; the `Arc<Shared>` it holds outlives this
        // object safely because the callback touches nothing else.
        unsafe {
            let _ = self.reader.Flush(video_stream());
        }
    }
}

impl Switchable for MfCamera {
    /// MF's equivalent of a camera light: deselect the stream so the reader
    /// stops producing frames, and select it again to resume.
    fn set_enabled(&mut self, enabled: bool) {
        if !self.open {
            return;
        }
        unsafe {
            let _ = self.reader.SetStreamSelection(video_stream(), enabled);
        }
        if enabled {
            // The flush from a preceding switch-off may still be completing; if
            // so `arm` defers and the first pull after `OnFlush` lands re-arms.
            // A real refusal here is a device error, not a race, so close.
            if self.arm().is_err() {
                self.open = false;
            }
        } else {
            // Deselecting stops new samples; flush cancels the request already
            // in flight and drops any frame captured while on, so a paused
            // camera hands the pull nothing. Mark the flush pending *before*
            // asking for it, so a pull in the window cannot arm a request that
            // the flush's `OnFlush` would then clear `pending` under.
            self.shared.flush_pending.store(true, Ordering::Release);
            let flushed = unsafe { self.reader.Flush(video_stream()) };
            if flushed.is_err() {
                // A flush that never started delivers no `OnFlush`, so the
                // marker has to be cleared here; and a reader that refuses a
                // flush is one the next pull should report as closed.
                self.shared.flush_pending.store(false, Ordering::Release);
                self.shared.failed.store(true, Ordering::Release);
            }
            *self.shared.frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}
