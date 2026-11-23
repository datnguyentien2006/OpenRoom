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
//! # UNVERIFIED
//!
//! There is no Windows venue in this project (`docs/desktop-rust-inventory.md`,
//! ADR-0023): no `cfg(windows)` binary has ever *executed* here. This file is
//! `cargo check --target x86_64-pc-windows-gnu`-ed from WSL. Compiling it against
//! real MSVC and the real SDK headers is **prepared** — the `camera-mf` step in
//! `.github/workflows/windows.yml` enables this feature, which no other step
//! does — but that workflow is **dispatch-only and has never run**, so this
//! adapter has **not** met MSVC. Do not claim otherwise until a run exists (how
//! to read that run is in `docs/desktop-manual-checklist.md` §4). Opening a real
//! device is a manual step on the operator's list; the frame-size and stride
//! assumptions in particular are unproven against hardware.
//!
//! # A known limit in this first version: `ReadSample` is synchronous
//!
//! With no `IMFSourceReaderCallback` the reader blocks until the next sample
//! arrives — a frame interval on a healthy device, indefinitely on a stalled
//! one. That is longer than [`Capture`] prefers, so this adapter must not be
//! pulled straight from the render thread; the async form of `ReadSample` is
//! the fix when the camera is wired to the tile, and it is not attempted here
//! because none of it can be executed on this host.

use std::ffi::c_void;
use std::time::Duration;

use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaSource, IMFSample, IMFSourceReader,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromMediaSource,
    MFEnumDeviceSources, MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_NV12,
    MFVideoFormat_YUY2,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{HRESULT, Result as WinResult};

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
        // because `S_FALSE` (already initialized) is meaningful: it means this
        // call did not increment the apartment count, so it must not be
        // balanced by a `CoUninitialize`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == HRESULT(0x8001_0106u32 as i32) {
            // RPC_E_CHANGED_MODE: COM is already up on this thread in another
            // mode. Usable; not ours to uninitialize.
            return Ok(Self { uninit: false });
        }
        hr.ok()?;
        // S_OK (0) means we initialized it; S_FALSE (1) means it was already up.
        Ok(Self {
            uninit: hr == HRESULT(0),
        })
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

/// A Windows camera, open and producing frames.
pub struct MfCamera {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    format: MfFormat,
    open: bool,
    /// The timestamp of the last frame handed out, so a repeated read is not a
    /// repeated frame.
    last_ts: Option<i64>,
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
        let com = ComApartment::init()?;
        // MFStartup before anything else MF, and the guard shuts it down on
        // every return path — including the errors below.
        let mf = MfSession::start()?;

        // Enumerate video capture devices.
        let enum_attrs = unsafe { new_attributes(1)? };
        unsafe {
            enum_attrs.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )?;
        }
        let mut count: u32 = 0;
        let mut devices: *mut Option<IMFActivate> = std::ptr::null_mut();
        unsafe { MFEnumDeviceSources(&enum_attrs, &mut devices, &mut count)? };
        if count == 0 || devices.is_null() {
            unsafe { CoTaskMemFree(Some(devices as *const c_void)) };
            return Err(not_found());
        }
        let activate = unsafe { (*devices.add(index.min(count as usize - 1))).clone() };
        unsafe { CoTaskMemFree(Some(devices as *const c_void)) };
        let activate = activate.ok_or_else(not_found)?;

        // Activate the device into a media source, then wrap it in a reader.
        let source: IMFMediaSource = unsafe { activate.ActivateObject()? };

        let reader_attrs = unsafe { new_attributes(1)? };
        unsafe { reader_attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)? };

        let reader = unsafe { MFCreateSourceReaderFromMediaSource(&source, &reader_attrs)? };

        // Try YUY2, then NV12 — the two formats the shared converters know.
        let mut chosen = None;
        for (subtype, format) in [
            (MFVideoFormat_YUY2, MfFormat::Yuy2),
            (MFVideoFormat_NV12, MfFormat::Nv12),
        ] {
            let media_type = unsafe { MFCreateMediaType()? };
            let size = ((u64::from(width)) << 32) | u64::from(height);
            unsafe {
                media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                media_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                media_type.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            }
            if unsafe { reader.SetCurrentMediaType(video_stream(), None, &media_type) }.is_ok() {
                chosen = Some(format);
                break;
            }
        }
        let format = match chosen {
            Some(f) => f,
            None => return Err(no_usable_format()),
        };

        // The size the reader settled on, which may differ from the request.
        let media_type = unsafe { reader.GetCurrentMediaType(video_stream())? };
        let packed = unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE)? };
        let (out_w, out_h) = ((packed >> 32) as u32, packed as u32);

        Ok(Self {
            reader,
            width: out_w.max(2),
            height: out_h.max(2),
            format,
            open: true,
            last_ts: None,
            _mf: mf,
            _com: com,
        })
    }

    /// The first camera.
    pub fn first(width: u32, height: u32) -> WinResult<Self> {
        Self::open(0, width, height)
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
        let mut actual: u32 = 0;
        let mut flags: u32 = 0;
        let mut ts: i64 = 0;
        let mut sample: Option<IMFSample> = None;
        let read = unsafe {
            self.reader.ReadSample(
                video_stream(),
                0,
                Some(&mut actual),
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            )
        };
        if read.is_err() {
            // A device that errors is finished, not merely slow. Leaving `open`
            // true would make every later pull return `None` — indistinguishable
            // from "nothing yet", which is exactly the lie the trait warns about.
            self.open = false;
            return None;
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            self.open = false;
            return None;
        }
        // A stream tick carries no sample: it is "nothing yet", not a frame.
        let sample = sample?;
        if self.last_ts == Some(ts) {
            return None;
        }
        self.last_ts = Some(ts);

        let buffer = unsafe { sample.ConvertToContiguousBuffer().ok()? };
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut max_len: u32 = 0;
        let mut cur_len: u32 = 0;
        unsafe {
            buffer
                .Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))
                .ok()?
        };
        // SAFETY: `Lock` filled `ptr` with the buffer's own bytes and `cur_len`
        // with how many are valid; the slice does not outlive the unlock below.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
        let frame = match self.format {
            MfFormat::Yuy2 => packed_yuyv_to_i420(bytes, self.width, self.height),
            // MF's NV12 buffer is tightly packed for the negotiated size, so
            // the luma stride is the width. Unproven on hardware.
            MfFormat::Nv12 => nv12_to_i420(bytes, self.width, self.height, self.width),
        };
        unsafe {
            let _ = buffer.Unlock();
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
        if !enabled {
            self.last_ts = None;
        }
    }
}
