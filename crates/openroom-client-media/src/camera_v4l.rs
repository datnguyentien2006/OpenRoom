//! The Linux camera: V4L2 through the kernel UAPI, with nothing to install.
//!
//! The plan's inventory row for this adapter is "`v4l2` (kernel UAPI) — kernel
//! headers, syscalls only", and the pre-flight left one question open: the
//! `v4l`/`nokhwa` crates reach `v4l2-sys-mit`, whose `build.rs` runs `bindgen`
//! unconditionally, so they need `libclang.so` (`libclang-dev`) before they
//! compile at all. This workspace has **no sudo** (`docs/system-changes.md` row
//! 8), so that package cannot be installed here, and this module takes the
//! other branch the pre-flight named: **a hand-written ioctl binding over
//! `libc`**, which builds with the kernel headers already on the machine and
//! adds no system package.
//!
//! The risk of hand-written FFI is a layout that disagrees with the kernel
//! without saying so, so the layouts are not transcribed by eye: every struct
//! here is checked against the machine's own `<linux/videodev2.h>` by the
//! `const` assertions below, and the ioctl request numbers are *computed* from
//! those sizes with the kernel's own `_IOC` encoding rather than pasted in — a
//! wrong size then produces a wrong request number, which the assertions catch.
//!
//! # What it does, and what it does not
//!
//! It opens a device, negotiates `V4L2_PIX_FMT_YUV420` (native, no conversion)
//! or `V4L2_PIX_FMT_YUYV` (packed, converted to I420 here), maps four
//! `V4L2_MEMORY_MMAP` buffers, streams, and dequeues one frame per call. It is
//! deliberately single-planar and pull-based, matching [`Capture`]: it owns no
//! thread and blocks on nothing — the device is `O_NONBLOCK`, so "no frame yet"
//! is `None`, which is what the trait asks for.
//!
//! **UNVERIFIED.** WSL2 has no webcam, so nothing in this file has ever been
//! executed. It compiles (`cargo check --features camera-v4l`) and its pure
//! parts are tested, but opening a real device is a manual step on the
//! operator's list (`docs/desktop-manual-checklist.md`).
//!
//! **One target only.** The measured header is x86_64 Linux's, so `src/lib.rs`
//! gates this module to `target_arch = "x86_64"` and emits a `compile_error!`
//! on any other architecture (or OS) that enables the feature: a wrong layout
//! must be a build error, never a silently wrong ioctl size.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::io::FromRawFd;
use std::time::Duration;

use crate::camera::{packed_yuyv_to_i420, planar_yuv420_to_i420};
use crate::capture::{Capture, Switchable};
use crate::frame::YuvFrame;

// -- the ioctl request encoding (asm-generic/ioctl.h) ------------------------

const IOC_NRSHIFT: u64 = 0;
const IOC_TYPESHIFT: u64 = 8;
const IOC_SIZESHIFT: u64 = 16;
const IOC_DIRSHIFT: u64 = 30;
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;

/// `_IOC(dir, type, nr, size)` — the kernel's own encoding, so a request number
/// is derived from the struct it carries rather than written down.
const fn ioc(dir: u64, ty: u64, nr: u64, size: u64) -> u64 {
    (dir << IOC_DIRSHIFT) | (ty << IOC_TYPESHIFT) | (nr << IOC_NRSHIFT) | (size << IOC_SIZESHIFT)
}
const fn ior(ty: u64, nr: u64, size: u64) -> u64 {
    ioc(IOC_READ, ty, nr, size)
}
const fn iow(ty: u64, nr: u64, size: u64) -> u64 {
    ioc(IOC_WRITE, ty, nr, size)
}
const fn iowr(ty: u64, nr: u64, size: u64) -> u64 {
    ioc(IOC_READ | IOC_WRITE, ty, nr, size)
}

/// The ioctl type letter for video devices: `'V'`.
const V: u64 = b'V' as u64;

const VIDIOC_QUERYCAP: u64 = ior(V, 0, size_of::<V4l2Capability>() as u64);
const VIDIOC_S_FMT: u64 = iowr(V, 5, size_of::<V4l2Format>() as u64);
const VIDIOC_REQBUFS: u64 = iowr(V, 8, size_of::<V4l2RequestBuffers>() as u64);
const VIDIOC_QUERYBUF: u64 = iowr(V, 9, size_of::<V4l2Buffer>() as u64);
const VIDIOC_QBUF: u64 = iowr(V, 15, size_of::<V4l2Buffer>() as u64);
const VIDIOC_DQBUF: u64 = iowr(V, 17, size_of::<V4l2Buffer>() as u64);
const VIDIOC_STREAMON: u64 = iow(V, 18, size_of::<libc::c_int>() as u64);
const VIDIOC_STREAMOFF: u64 = iow(V, 19, size_of::<libc::c_int>() as u64);
const VIDIOC_ENUM_FRAMESIZES: u64 = iowr(V, 74, size_of::<V4l2FrmSizeEnum>() as u64);

// -- the UAPI structs ---------------------------------------------------------
//
// Field-for-field mirrors of `<linux/videodev2.h>`'s single-planar capture
// subset. The unions the C keeps unnamed become unions here so the sizes match
// exactly; the sizes and the offsets that follow are asserted against the
// measured header, so a drift is a compile error, not a runtime surprise.

/// `v4l2_capability` — 104 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

/// `v4l2_pix_format` — 48 bytes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

/// `v4l2_format` — 208 bytes: a 4-byte type, 4 bytes of padding to the union's
/// 8-byte alignment, the 48-byte `pix` member, and the union's remaining 152
/// bytes (`raw_data[200]` less `pix`). Only `pix` is ever read or written.
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Format {
    type_: u32,
    _pad: u32,
    pix: V4l2PixFormat,
    _tail: [u64; 19],
}

/// `v4l2_requestbuffers` — 20 bytes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    reserved: [u8; 4],
}

/// `v4l2_timecode` — 16 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Timecode {
    type_: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

/// The `m` union of `v4l2_buffer`: one 8-byte slot holding an offset, a
/// user pointer, a plane pointer or a file descriptor. `MMAP` uses `offset`.
#[repr(C)]
#[derive(Clone, Copy)]
union V4l2BufferM {
    offset: u32,
    userptr: libc::c_ulong,
    planes: *mut c_void,
    fd: i32,
}

/// `v4l2_buffer` — 88 bytes on a 64-bit target.
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferM,
    length: u32,
    reserved2: u32,
    reserved: u32,
}

/// `v4l2_frmsize_discrete` - one supported frame size.
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2FrmSizeDiscrete {
    width: u32,
    height: u32,
}

/// `v4l2_frmsize_stepwise` - a range of supported frame sizes.
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2FrmSizeStepwise {
    min_width: u32,
    max_width: u32,
    step_width: u32,
    min_height: u32,
    max_height: u32,
    step_height: u32,
}

/// The unnamed union of `v4l2_frmsizeenum`: a discrete size or a stepwise range.
#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FrmSize {
    discrete: V4l2FrmSizeDiscrete,
    stepwise: V4l2FrmSizeStepwise,
}

/// `v4l2_frmsizeenum` - 44 bytes: index, pixel format, size type, the union and
/// two reserved words. Used to walk the sizes a format supports.
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2FrmSizeEnum {
    index: u32,
    pixel_format: u32,
    type_: u32,
    u: V4l2FrmSize,
    reserved: [u32; 2],
}

// The measured header, enforced. `docs/perf/raw/m3-v4l2-abi-2026-11-23.txt` is
// the C program's output these numbers come from.
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<V4l2Capability>() == 104);
    assert!(size_of::<V4l2PixFormat>() == 48);
    assert!(size_of::<V4l2Format>() == 208);
    assert!(size_of::<V4l2RequestBuffers>() == 20);
    assert!(size_of::<V4l2Buffer>() == 88);
    assert!(offset_of!(V4l2Format, pix) == 8);
    assert!(offset_of!(V4l2Buffer, timestamp) == 24);
    assert!(offset_of!(V4l2Buffer, sequence) == 56);
    assert!(offset_of!(V4l2Buffer, memory) == 60);
    assert!(offset_of!(V4l2Buffer, m) == 64);
    assert!(offset_of!(V4l2Buffer, length) == 72);
    assert!(offset_of!(V4l2Buffer, reserved2) == 76);
    assert!(size_of::<V4l2FrmSizeEnum>() == 44);
    assert!(size_of::<V4l2FrmSizeDiscrete>() == 8);
    assert!(size_of::<V4l2FrmSizeStepwise>() == 24);
    assert!(offset_of!(V4l2FrmSizeEnum, type_) == 8);
    assert!(offset_of!(V4l2FrmSizeEnum, u) == 12);
    assert!(offset_of!(V4l2FrmSizeEnum, reserved) == 36);
    // And the request numbers the kernel's encoding produces from those sizes.
    assert!(VIDIOC_QUERYCAP == 0x8068_5600);
    assert!(VIDIOC_S_FMT == 0xc0d0_5605);
    assert!(VIDIOC_REQBUFS == 0xc014_5608);
    assert!(VIDIOC_QUERYBUF == 0xc058_5609);
    assert!(VIDIOC_QBUF == 0xc058_560f);
    assert!(VIDIOC_DQBUF == 0xc058_5611);
    assert!(VIDIOC_STREAMON == 0x4004_5612);
    assert!(VIDIOC_STREAMOFF == 0x4004_5613);
    assert!(VIDIOC_ENUM_FRAMESIZES == 0xc02c_564a);
    // The capability bit `is_capture_node` rejects: linux/videodev2.h:475
    // `#define V4L2_CAP_META_CAPTURE 0x00800000`, not the 0x00002000 that is
    // `V4L2_CAP_VIDEO_OUTPUT_MPLANE` and must never refuse a capture node.
    assert!(CAP_META_CAPTURE == 0x0080_0000);
};

// -- the enumerations and formats this adapter uses ---------------------------

/// `v4l2_fourcc(a, b, c, d)`.
const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

const PIX_FMT_YUV420: u32 = fourcc(b'Y', b'U', b'1', b'2');
const PIX_FMT_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
const PIX_FMT_YUYV: u32 = fourcc(b'Y', b'U', b'Y', b'V');

/// The capture formats to try, best first: native planar I420 (no CPU work),
/// then semi-planar NV12 (one de-interleave pass), then packed YUYV (a full
/// conversion). `prepare` walks this in order with `S_FMT`.
const PREFERRED_FORMATS: [u32; 3] = [PIX_FMT_YUV420, PIX_FMT_NV12, PIX_FMT_YUYV];

const BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const MEMORY_MMAP: u32 = 1;
const FIELD_NONE: u32 = 1;
const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
/// `V4L2_CAP_META_CAPTURE`: a metadata node, not a video node. A UVC camera
/// exposes one alongside its capture node, and it must never be listed or
/// opened as a camera.
const CAP_META_CAPTURE: u32 = 0x0080_0000;
const CAP_STREAMING: u32 = 0x0400_0000;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;

/// `V4L2_FRMSIZE_TYPE_DISCRETE`: one fixed size. (`_CONTINUOUS`=2 and
/// `_STEPWISE`=3 are the other two; only discrete sizes are scored here.)
const FRMSIZE_TYPE_DISCRETE: u32 = 1;

/// How many mmap buffers to ask for. Four is the smallest count that keeps one
/// buffer free for the driver while one is held by the caller and one is being
/// filled — fewer and a pull that arrives during a fill sees nothing ready.
const BUF_COUNT: u32 = 4;

/// How many times a `DQBUF` interrupted by a signal is retried before the call
/// is treated as an empty deque.
const DQBUF_RETRIES: u32 = 3;

// -- node classification ------------------------------------------------------

/// True when `caps` is a node that can capture video and stream it, and does
/// not advertise the metadata function. This is the one predicate both
/// `enumerate` and `prepare` use, so a node that fails it is never treated as a
/// camera.
///
/// A UVC camera exposes its metadata through a second node whose `device_caps`
/// carry `META_CAPTURE` and not `VIDEO_CAPTURE`; rejecting `META_CAPTURE`
/// outright (rather than only when `VIDEO_CAPTURE` is absent) also refuses the
/// improbable node that advertises both, so a metadata function is never opened
/// as a camera.
pub fn is_capture_node(caps: u32) -> bool {
    caps & CAP_VIDEO_CAPTURE != 0 && caps & CAP_STREAMING != 0 && caps & CAP_META_CAPTURE == 0
}

// -- errors -------------------------------------------------------------------

/// Why a camera could not be opened, or stopped producing frames.
#[derive(Debug)]
pub enum CameraError {
    /// The device node could not be opened.
    Open(io::Error),
    /// An ioctl failed. `what` names the step so a report is actionable.
    Ioctl {
        what: &'static str,
        source: io::Error,
    },
    /// The device is a video node but cannot capture, or cannot stream.
    NotACamera { capabilities: u32 },
    /// The device would not accept any pixel format this adapter converts.
    NoUsableFormat,
    /// The device's buffer geometry is not what a capture buffer must be.
    BadGeometry(String),
}

impl std::fmt::Display for CameraError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(e) => write!(f, "opening the camera: {e}"),
            Self::Ioctl { what, source } => write!(f, "camera ioctl {what} failed: {source}"),
            Self::NotACamera { capabilities } => {
                write!(
                    f,
                    "not a video-capture device (capabilities {capabilities:#x})"
                )
            }
            Self::NoUsableFormat => write!(f, "device offers no YUV420 or YUYV capture format"),
            Self::BadGeometry(m) => write!(f, "unusable capture geometry: {m}"),
        }
    }
}

impl std::error::Error for CameraError {}

// -- mode negotiation ---------------------------------------------------------

/// A capture mode: a size and a frame rate, as a camera advertises them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Score `m` against a target size: lower is better.
///
/// The buckets, in order of preference, are the exact target size (0), any mode
/// with the target's aspect ratio (1), then everything else (2). Within a
/// bucket the pixel-area distance from the target decides, and among equal
/// sizes the frame rate closest to 30 wins. Remaining ties score equal and are
/// broken by the caller's stable selection, so the first candidate wins.
pub fn score_mode(m: &Mode, target_w: u32, target_h: u32) -> i64 {
    const AREA_WEIGHT: i64 = 1 << 20;
    const BUCKET_WEIGHT: i64 = 1 << 60;
    // Above any real camera's pixel count, so the buckets never collide.
    const AREA_CAP: u64 = (1 << 40) - 1;

    let exact = m.width == target_w && m.height == target_h;
    let same_aspect = (m.width as u64) * (target_h as u64) == (m.height as u64) * (target_w as u64);
    let bucket = if exact {
        0
    } else if same_aspect {
        1
    } else {
        2
    };

    let area = m.width as u64 * m.height as u64;
    let target_area = target_w as u64 * target_h as u64;
    let area_dist = area.abs_diff(target_area).min(AREA_CAP) as i64;
    let fps_dist = (m.fps as i64 - 30).abs();

    bucket * BUCKET_WEIGHT + area_dist * AREA_WEIGHT + fps_dist
}

/// The index of the best mode in `modes` for the target size, or `None` if the
/// list is empty. Stable: the first mode wins a tie.
pub fn choose_mode(modes: &[Mode], target_w: u32, target_h: u32) -> Option<usize> {
    modes
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| score_mode(m, target_w, target_h))
        .map(|(index, _)| index)
}

// -- dequeue classification ---------------------------------------------------

/// How a `DQBUF` failure should be handled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dequeue {
    /// A frame was dequeued. `classify_dequeue` only classifies failures, so it
    /// never returns this; the variant exists so a caller can match exhaustively.
    Frame,
    /// Nothing is ready yet.
    Empty,
    /// The call was interrupted; it is worth retrying.
    Retry,
    /// The device is gone; the source must be closed.
    Lost,
}

/// Classify a `DQBUF` `errno`: `EAGAIN` is an empty deque, `EINTR` is a signal
/// worth retrying, and `ENODEV`/`EIO`/`EBADF`/`EPIPE` mean the device is gone.
/// Anything unrecognised is treated as lost — closing the source is the safe
/// reading of an error we do not understand.
pub fn classify_dequeue(errno: i32) -> Dequeue {
    if errno == libc::EAGAIN {
        Dequeue::Empty
    } else if errno == libc::EINTR {
        Dequeue::Retry
    } else {
        // ENODEV/EIO/EBADF/EPIPE, and anything unrecognised: the device is gone.
        Dequeue::Lost
    }
}

/// True when an `S_FMT` failure means this pixel format is not offered
/// (`EINVAL`/`ENOTSUP`): the caller tries the next preferred format instead of
/// aborting the whole open.
fn format_is_unsupported(errno: Option<i32>) -> bool {
    matches!(errno, Some(e) if e == libc::EINVAL || e == libc::ENOTSUP)
}

/// True when `seq` repeats the last handed-out sequence. Sequence 0 is never
/// a duplicate: some drivers always report 0, and treating that as a repeat
/// would drop every frame after the first.
fn is_duplicate_sequence(last: Option<u32>, seq: u32) -> bool {
    seq != 0 && last == Some(seq)
}

/// How many mapped bytes a dequeued buffer claims to hold, clamped to the
/// mapping so a bogus `bytesused` cannot slice past it.
fn buffer_used_len(bytesused: u32, buffer_len: usize) -> usize {
    (bytesused as usize).min(buffer_len)
}

/// The stride to assume when the driver reports `bytesperline == 0`: planar
/// and semi-planar formats pack rows at `width`, but packed YUYV packs
/// `width * 2` bytes per row (its converter refuses anything smaller, so
/// the planar fallback would open `open` yet convert `None` forever).
/// `None` only when the packed row width overflows `u32`.
fn fallback_stride(pixelformat: u32, width: u32) -> Option<u32> {
    if pixelformat == PIX_FMT_YUYV {
        width.checked_mul(2)
    } else {
        Some(width)
    }
}

// -- the device ---------------------------------------------------------------

/// One mapped capture buffer: a pointer and the length it was mapped for.
struct Mapped {
    ptr: *mut c_void,
    len: usize,
}

/// RAII guard for the buffers `prepare` maps one by one: dropping it unmaps
/// everything mapped so far, so every early error path in the mapping loop
/// (QUERYBUF failure, zero length, mmap or QBUF failure) releases them.
/// Transferred ownership disarms it: on success the buffers move into the
/// camera, whose `Drop` unmaps them exactly once.
struct BufferGuard {
    buffers: Vec<Mapped>,
    armed: bool,
}

impl BufferGuard {
    fn new(capacity: usize) -> Self {
        Self {
            buffers: Vec::with_capacity(capacity),
            armed: true,
        }
    }
}

impl Drop for BufferGuard {
    fn drop(&mut self) {
        if self.armed {
            unmap(&self.buffers);
        }
    }
}

/// A Linux camera, open and streaming.
pub struct V4l2Camera {
    /// The single owner of the device fd: it closes exactly once when this
    /// camera drops, on every path (the RAII transfer in `prepare` removed
    /// the old manual close that could run twice after a streaming failure).
    fd: OwnedFd,
    fourcc: u32,
    width: u32,
    height: u32,
    /// The luma stride the driver reported; chroma uses half of it.
    stride: u32,
    buffers: Vec<Mapped>,
    open: bool,
    streaming: bool,
    /// Set when streaming stopped (`STREAMOFF` dequeues every buffer): the
    /// next enable must re-queue all mapped buffers before `STREAMON`.
    needs_requeue: bool,
    /// The sequence number of the last frame handed out, so a re-queue cannot
    /// show the same frame twice.
    last_seq: Option<u32>,
}

impl V4l2Camera {
    /// Open `path` (`/dev/video0`) and negotiate a capture format close to
    /// `width × height`.
    ///
    /// The driver may hand back a different size — most cameras snap to a
    /// supported mode — and the size it actually chose is what
    /// [`Capture::dimensions`] then reports, so a caller lays out tiles from
    /// the truth rather than the request.
    pub fn open(path: &str, width: u32, height: u32) -> Result<Self, CameraError> {
        let cpath = std::ffi::CString::new(path)
            .map_err(|_| CameraError::BadGeometry(format!("path has a NUL: {path:?}")))?;
        let raw = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        if raw < 0 {
            return Err(CameraError::Open(io::Error::last_os_error()));
        }
        // SAFETY: `raw` is a fresh fd from the successful open above, owned
        // by nobody yet; wrapping it makes `prepare` (and then the camera)
        // its single owner, so every failure path closes it exactly once.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Self::prepare(fd, width, height)
    }

    /// The first enumerated capture device that opens, in enumeration order.
    pub fn first(width: u32, height: u32) -> Result<Self, CameraError> {
        let mut last_err: Option<CameraError> = None;
        for (path, _label, _is_default) in enumerate() {
            match Self::open(&path, width, height) {
                Ok(camera) => return Ok(camera),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            CameraError::Open(io::Error::new(
                io::ErrorKind::NotFound,
                "no V4L2 capture device found (scanned /dev/video0 to /dev/video31)",
            ))
        }))
    }

    /// Open the capture node at `path`, the id [`enumerate`] returned.
    ///
    /// A V4L2 node *is* its path, so this is exactly [`open`](Self::open): the
    /// method exists so a caller holding an inventory entry can open it without
    /// knowing that the id and the open argument are the same string.
    pub fn open_selected(path: &str, width: u32, height: u32) -> Result<Self, CameraError> {
        Self::open(path, width, height)
    }

    fn prepare(fd: OwnedFd, width: u32, height: u32) -> Result<Self, CameraError> {
        // Capability: the node must be able to capture and to stream.
        let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
        ioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap).map_err(|source| CameraError::Ioctl {
            what: "VIDIOC_QUERYCAP",
            source,
        })?;
        let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 {
            cap.device_caps
        } else {
            cap.capabilities
        };
        if !is_capture_node(caps) {
            return Err(CameraError::NotACamera { capabilities: caps });
        }

        // Format: try each in preference order — native planar I420, then
        // semi-planar NV12, then the packed YUYV a great many UVC webcams
        // prefer — and take the first the driver accepts unchanged. For each
        // format, score the sizes the driver publishes and ask for the one
        // nearest the request (exact → same aspect ratio → nearest area), so the
        // driver is asked for a size it supports rather than snapping a
        // one-size request. A driver that will not enumerate falls back to the
        // requested size.
        let mut chosen = None;
        for fourcc in PREFERRED_FORMATS {
            let modes = enumerate_modes(fd.as_raw_fd(), fourcc);
            let (want_w, want_h) = match choose_mode(&modes, width, height) {
                Some(best) => (modes[best].width, modes[best].height),
                None => (width, height),
            };
            let mut fmt = V4l2Format {
                type_: BUF_TYPE_VIDEO_CAPTURE,
                _pad: 0,
                pix: V4l2PixFormat {
                    width: want_w,
                    height: want_h,
                    pixelformat: fourcc,
                    field: FIELD_NONE,
                    ..Default::default()
                },
                _tail: [0; 19],
            };
            // A format the driver does not offer (`EINVAL`/`ENOTSUP`) is a
            // refusal of this candidate only: try the next preferred format
            // instead of aborting the open. Other failures still abort.
            match ioctl(fd.as_raw_fd(), VIDIOC_S_FMT, &mut fmt) {
                Ok(()) => {}
                Err(source) if format_is_unsupported(source.raw_os_error()) => continue,
                Err(source) => {
                    return Err(CameraError::Ioctl {
                        what: "VIDIOC_S_FMT",
                        source,
                    });
                }
            }
            // The driver reports what it actually accepted; a substitution is
            // a refusal of the requested format.
            if fmt.pix.pixelformat == fourcc {
                chosen = Some(fmt.pix);
                break;
            }
        }
        let pix = chosen.ok_or(CameraError::NoUsableFormat)?;
        if pix.width == 0 || pix.height == 0 {
            return Err(CameraError::BadGeometry(format!(
                "driver reported {}x{}",
                pix.width, pix.height
            )));
        }
        if pix.width % 2 != 0 || pix.height % 2 != 0 {
            return Err(CameraError::BadGeometry(format!(
                "I420 needs even dimensions, driver reported {}x{}",
                pix.width, pix.height
            )));
        }
        let stride = if pix.bytesperline == 0 {
            match fallback_stride(pix.pixelformat, pix.width) {
                Some(stride) => stride,
                None => {
                    return Err(CameraError::BadGeometry(format!(
                        "packed row width overflows u32 for width {}",
                        pix.width
                    )));
                }
            }
        } else {
            pix.bytesperline
        };

        // Four mmap buffers.
        let mut req = V4l2RequestBuffers {
            count: BUF_COUNT,
            type_: BUF_TYPE_VIDEO_CAPTURE,
            memory: MEMORY_MMAP,
            capabilities: 0,
            reserved: [0; 4],
        };
        ioctl(fd.as_raw_fd(), VIDIOC_REQBUFS, &mut req).map_err(|source| CameraError::Ioctl {
            what: "VIDIOC_REQBUFS",
            source,
        })?;
        if req.count == 0 {
            return Err(CameraError::BadGeometry("driver granted 0 buffers".into()));
        }

        // Map each, then queue each. The guard unmaps whatever is already
        // mapped on every early error below (QUERYBUF, zero length, mmap,
        // QBUF), and is disarmed when the buffers move into the camera.
        let mut guard = BufferGuard::new(req.count as usize);
        for index in 0..req.count {
            let mut buf = new_buffer(index);
            ioctl(fd.as_raw_fd(), VIDIOC_QUERYBUF, &mut buf).map_err(|source| {
                CameraError::Ioctl {
                    what: "VIDIOC_QUERYBUF",
                    source,
                }
            })?;
            let length = buf.length as usize;
            if length == 0 {
                return Err(CameraError::BadGeometry(format!(
                    "buffer {index} has no length"
                )));
            }
            let offset = unsafe { buf.m.offset } as libc::off_t;
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd.as_raw_fd(),
                    offset,
                )
            };
            if ptr == libc::MAP_FAILED {
                let e = io::Error::last_os_error();
                return Err(CameraError::Ioctl {
                    what: "mmap",
                    source: e,
                });
            }
            guard.buffers.push(Mapped { ptr, len: length });

            let mut q = new_buffer(index);
            if let Err(source) = ioctl(fd.as_raw_fd(), VIDIOC_QBUF, &mut q) {
                return Err(CameraError::Ioctl {
                    what: "VIDIOC_QBUF",
                    source,
                });
            }
        }
        let buffers = std::mem::take(&mut guard.buffers);
        guard.armed = false;

        let mut cam = Self {
            fd,
            fourcc: pix.pixelformat,
            width: pix.width,
            height: pix.height,
            stride,
            buffers,
            open: true,
            streaming: false,
            needs_requeue: false,
            last_seq: None,
        };
        cam.start_streaming()?;
        Ok(cam)
    }

    fn start_streaming(&mut self) -> Result<(), CameraError> {
        if self.streaming {
            return Ok(());
        }
        let mut ty = BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
        ioctl(self.fd.as_raw_fd(), VIDIOC_STREAMON, &mut ty).map_err(|source| {
            CameraError::Ioctl {
                what: "VIDIOC_STREAMON",
                source,
            }
        })?;
        self.streaming = true;
        Ok(())
    }

    fn stop_streaming(&mut self) {
        if self.streaming {
            let mut ty = BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
            if let Err(e) = ioctl(self.fd.as_raw_fd(), VIDIOC_STREAMOFF, &mut ty) {
                tracing::warn!("camera_v4l: VIDIOC_STREAMOFF failed: {e}");
            }
            self.streaming = false;
            // STREAMOFF dequeues every buffer; re-enabling must re-queue them.
            self.needs_requeue = true;
        }
    }

    /// The bytes of buffer `index`, as the mapped region.
    fn buffer_bytes(&self, index: u32) -> Option<&[u8]> {
        let b = self.buffers.get(index as usize)?;
        Some(unsafe { std::slice::from_raw_parts(b.ptr as *const u8, b.len) })
    }

    /// Turn one dequeued buffer into an I420 frame, or `None` if it is short.
    fn convert(&self, buf: &V4l2Buffer) -> Option<YuvFrame> {
        let all = self.buffer_bytes(buf.index)?;
        let bytes = &all[..buffer_used_len(buf.bytesused, all.len())];
        match self.fourcc {
            PIX_FMT_YUV420 => planar_yuv420_to_i420(bytes, self.width, self.height, self.stride),
            PIX_FMT_NV12 => {
                crate::camera::nv12_to_i420(bytes, self.width, self.height, self.stride)
            }
            PIX_FMT_YUYV => packed_yuyv_to_i420(bytes, self.width, self.height, self.stride),
            _ => None,
        }
    }
}

/// Enumerate capture nodes as `(path id, card name, is_default)`; the first
/// capture node is the default.
///
/// Scans `/dev/video0`..=`/dev/video31` — the range the kernel's default
/// `video_nr` allocation stays well inside — and keeps a node only if it opens
/// and reports itself a streaming capture device, using the same `device_caps`
/// preference [`prepare`](V4l2Camera) uses. The label is the driver's `card`
/// string, trimmed of its NUL padding; a blank one is named by its id downstream.
/// The fd is closed before moving on, so a listing holds no device. A node that
/// will not open or is not a camera is skipped, never an error: a machine with no
/// webcam lists no cameras, which is the truth.
pub fn enumerate() -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    for index in 0..32 {
        let path = format!("/dev/video{index}");
        let Ok(cpath) = std::ffi::CString::new(path.as_str()) else {
            continue;
        };
        let raw = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        if raw < 0 {
            continue;
        }
        // SAFETY: fresh fd from the open above; this loop iteration is its
        // only owner and it closes on drop at the explicit drop below.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
        let queried = ioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap).is_ok();
        drop(fd);
        if !queried {
            continue;
        }
        let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 {
            cap.device_caps
        } else {
            cap.capabilities
        };
        if !is_capture_node(caps) {
            continue;
        }
        let label = card_label(&cap.card);
        let is_default = out.is_empty();
        out.push((path, label, is_default));
    }
    out
}

/// The `card` field as a trimmed, lossy UTF-8 string: the kernel pads it with
/// NULs and the name is whatever the driver wrote before the first one.
fn card_label(card: &[u8; 32]) -> String {
    let end = card.iter().position(|&b| b == 0).unwrap_or(card.len());
    String::from_utf8_lossy(&card[..end]).into_owned()
}

/// The frame sizes the driver offers for `fourcc`, as [`Mode`]s at a neutral
/// 30 fps. A driver that will not enumerate (returns `EINVAL`) yields an empty
/// list, and the caller falls back to the requested size - the behaviour before
/// scoring existed.
///
/// Only discrete sizes are listed: a stepwise range describes a continuum with
/// no single size, and asking `S_FMT` for the requested size within it is what
/// the driver handles anyway.
fn enumerate_modes(fd: libc::c_int, fourcc: u32) -> Vec<Mode> {
    let mut modes = Vec::new();
    let mut index = 0u32;
    loop {
        let mut e: V4l2FrmSizeEnum = unsafe { std::mem::zeroed() };
        e.index = index;
        e.pixel_format = fourcc;
        if ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &mut e).is_err() {
            break;
        }
        if e.type_ != FRMSIZE_TYPE_DISCRETE {
            break;
        }
        let size = unsafe { e.u.discrete };
        if size.width > 0 && size.height > 0 {
            modes.push(Mode {
                width: size.width,
                height: size.height,
                fps: 30,
            });
        }
        index += 1;
        if index >= 256 {
            // A driver that never returns `EINVAL` would spin forever; the bound
            // is far above any real camera's size count.
            break;
        }
    }
    modes
}

fn new_buffer(index: u32) -> V4l2Buffer {
    V4l2Buffer {
        index,
        type_: BUF_TYPE_VIDEO_CAPTURE,
        bytesused: 0,
        flags: 0,
        field: FIELD_NONE,
        timestamp: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        timecode: V4l2Timecode {
            type_: 0,
            flags: 0,
            frames: 0,
            seconds: 0,
            minutes: 0,
            hours: 0,
            userbits: [0; 4],
        },
        sequence: 0,
        memory: MEMORY_MMAP,
        m: V4l2BufferM { offset: 0 },
        length: 0,
        reserved2: 0,
        reserved: 0,
    }
}

fn unmap(buffers: &[Mapped]) {
    for b in buffers {
        unsafe { libc::munmap(b.ptr, b.len) };
    }
}

/// One ioctl, returning the kernel's error as an [`io::Error`].
fn ioctl<T>(fd: libc::c_int, request: u64, arg: &mut T) -> io::Result<()> {
    let r = unsafe { libc::ioctl(fd, request as libc::c_ulong, arg as *mut T) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Capture for V4l2Camera {
    fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
        // The device clock, not the caller's: the trait's `now` is the app's
        // render clock and a camera is pulled, not driven by it. `O_NONBLOCK`
        // means a deque with nothing ready is `EAGAIN`, which is `None`.
        if !self.open || !self.streaming {
            return None;
        }
        let mut buf = new_buffer(0);
        let mut retries = 0;
        loop {
            match ioctl(self.fd.as_raw_fd(), VIDIOC_DQBUF, &mut buf) {
                Ok(()) => break,
                Err(e) => match classify_dequeue(e.raw_os_error().unwrap_or(0)) {
                    Dequeue::Empty => return None,
                    // A signal interrupted the deque; retry it a bounded number
                    // of times before treating it as no frame yet.
                    Dequeue::Retry if retries < DQBUF_RETRIES => {
                        retries += 1;
                        continue;
                    }
                    Dequeue::Retry => return None,
                    // `Lost` — or, defensively, any other classification — means
                    // the device went away: stop and close the source. A closed
                    // device that keeps reporting frames is the bug the trait
                    // warns about.
                    Dequeue::Lost | Dequeue::Frame => {
                        self.stop_streaming();
                        self.open = false;
                        return None;
                    }
                },
            }
        }
        if is_duplicate_sequence(self.last_seq, buf.sequence) {
            // Already handed out; still re-queue, but do not show it twice.
            let mut q = new_buffer(buf.index);
            if let Err(e) = ioctl(self.fd.as_raw_fd(), VIDIOC_QBUF, &mut q) {
                tracing::warn!("camera_v4l: VIDIOC_QBUF (duplicate frame) failed: {e}");
            }
            return None;
        }
        self.last_seq = Some(buf.sequence);

        let frame = self.convert(&buf);

        // Re-queue whatever happened: the driver owns the buffer again.
        let mut q = new_buffer(buf.index);
        if let Err(e) = ioctl(self.fd.as_raw_fd(), VIDIOC_QBUF, &mut q) {
            tracing::warn!("camera_v4l: VIDIOC_QBUF failed: {e}");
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

impl Switchable for V4l2Camera {
    /// `false` stops the stream (the camera light goes out); `true` starts it
    /// again. Closing the device entirely is `Drop`.
    fn set_enabled(&mut self, enabled: bool) {
        if !self.open {
            return;
        }
        if enabled {
            if !self.streaming {
                // STREAMOFF dequeued every buffer: re-queue all of them
                // before STREAMON, or the driver has nothing to fill.
                if self.needs_requeue {
                    for index in 0..self.buffers.len() {
                        let mut q = new_buffer(index as u32);
                        if let Err(e) = ioctl(self.fd.as_raw_fd(), VIDIOC_QBUF, &mut q) {
                            tracing::warn!(
                                "camera_v4l: VIDIOC_QBUF (re-enable buffer {index}) failed: {e}"
                            );
                        }
                    }
                    self.needs_requeue = false;
                }
                if let Err(e) = self.start_streaming() {
                    tracing::warn!("camera_v4l: VIDIOC_STREAMON (re-enable) failed: {e}");
                }
            }
        } else {
            self.stop_streaming();
            self.last_seq = None;
        }
    }
}

impl Drop for V4l2Camera {
    fn drop(&mut self) {
        self.stop_streaming();
        unmap(&self.buffers);
        self.buffers.clear();
        // The OwnedFd field closes the device exactly once as this struct's
        // fields drop after this body; no manual close here.
        self.open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_numbers_match_the_measured_header() {
        // Belt and braces over the const assertions: the same numbers the C
        // prober printed from <linux/videodev2.h>.
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600);
        assert_eq!(VIDIOC_S_FMT, 0xc0d0_5605);
        assert_eq!(VIDIOC_REQBUFS, 0xc014_5608);
        assert_eq!(VIDIOC_QUERYBUF, 0xc058_5609);
        assert_eq!(VIDIOC_QBUF, 0xc058_560f);
        assert_eq!(VIDIOC_DQBUF, 0xc058_5611);
        assert_eq!(VIDIOC_STREAMON, 0x4004_5612);
        assert_eq!(VIDIOC_STREAMOFF, 0x4004_5613);
    }

    #[test]
    fn the_struct_sizes_match_the_measured_header() {
        use std::mem::size_of;
        assert_eq!(size_of::<V4l2Capability>(), 104);
        assert_eq!(size_of::<V4l2PixFormat>(), 48);
        assert_eq!(size_of::<V4l2Format>(), 208);
        assert_eq!(size_of::<V4l2RequestBuffers>(), 20);
        assert_eq!(size_of::<V4l2Buffer>(), 88);
    }

    #[test]
    fn the_fourcc_codes_match_the_header() {
        assert_eq!(PIX_FMT_YUV420, 0x3231_5559);
        assert_eq!(PIX_FMT_YUYV, 0x5659_5559);
    }

    /// The driver's `card` field is a 32-byte buffer the kernel NUL-pads; the
    /// label is only the bytes before the first NUL, so a trailing padding run
    /// does not leak into the picker.
    #[test]
    fn the_card_label_stops_at_the_first_nul() {
        let mut card = [0u8; 32];
        card[..10].copy_from_slice(b"USB Webcam");
        assert_eq!(card_label(&card), "USB Webcam");
        assert_eq!(card_label(&[0u8; 32]), "");
    }

    #[test]
    fn nv12_is_a_preferred_format_after_yuv420() {
        assert_eq!(PIX_FMT_NV12, 0x3231_564e);
        assert_eq!(
            PREFERRED_FORMATS,
            [PIX_FMT_YUV420, PIX_FMT_NV12, PIX_FMT_YUYV]
        );
    }

    #[test]
    fn a_metadata_node_is_never_a_camera() {
        // A UVC metadata node: META_CAPTURE set, VIDEO_CAPTURE clear.
        assert!(!is_capture_node(CAP_META_CAPTURE));
        assert!(!is_capture_node(CAP_META_CAPTURE | CAP_STREAMING));
        // A capture node: VIDEO_CAPTURE and STREAMING, no META_CAPTURE.
        assert!(is_capture_node(CAP_VIDEO_CAPTURE | CAP_STREAMING));
        // A node that advertises both is refused: a metadata function is not a
        // camera even when a capture function shares the node.
        assert!(!is_capture_node(
            CAP_VIDEO_CAPTURE | CAP_STREAMING | CAP_META_CAPTURE
        ));
        // A node that cannot stream is not a capture node.
        assert!(!is_capture_node(CAP_VIDEO_CAPTURE));
    }

    #[test]
    fn choose_mode_prefers_the_exact_target_size() {
        let modes = [
            Mode {
                width: 1280,
                height: 720,
                fps: 10,
            },
            Mode {
                width: 640,
                height: 480,
                fps: 30,
            },
            Mode {
                width: 640,
                height: 360,
                fps: 30,
            },
        ];
        assert_eq!(choose_mode(&modes, 640, 360), Some(2));
    }

    #[test]
    fn choose_mode_with_a_single_option_returns_it() {
        let modes = [Mode {
            width: 640,
            height: 480,
            fps: 15,
        }];
        assert_eq!(choose_mode(&modes, 640, 360), Some(0));
    }

    #[test]
    fn choose_mode_on_an_empty_list_is_none() {
        assert_eq!(choose_mode(&[], 640, 360), None);
    }

    #[test]
    fn the_frame_rate_closest_to_thirty_wins_a_size_tie() {
        let modes = [
            Mode {
                width: 640,
                height: 360,
                fps: 15,
            },
            Mode {
                width: 640,
                height: 360,
                fps: 30,
            },
        ];
        assert_eq!(choose_mode(&modes, 640, 360), Some(1));
    }

    #[test]
    fn a_zero_sequence_is_never_a_duplicate() {
        // Drivers that always report sequence 0 must not drop every frame
        // after the first; a genuine repeat of a nonzero sequence is skipped.
        assert!(!is_duplicate_sequence(Some(0), 0));
        assert!(!is_duplicate_sequence(None, 0));
        assert!(!is_duplicate_sequence(Some(7), 0));
        assert!(is_duplicate_sequence(Some(7), 7));
        assert!(!is_duplicate_sequence(Some(7), 8));
        assert!(!is_duplicate_sequence(None, 7));
    }

    #[test]
    fn einval_and_enotsup_mean_the_format_is_not_offered() {
        assert!(format_is_unsupported(Some(libc::EINVAL)));
        assert!(format_is_unsupported(Some(libc::ENOTSUP)));
        assert!(!format_is_unsupported(Some(libc::EBUSY)));
        assert!(!format_is_unsupported(Some(libc::EIO)));
        assert!(!format_is_unsupported(None));
    }

    #[test]
    fn the_used_length_is_clamped_to_the_mapping() {
        assert_eq!(buffer_used_len(4, 16), 4);
        assert_eq!(buffer_used_len(16, 16), 16);
        assert_eq!(buffer_used_len(64, 16), 16);
        assert_eq!(buffer_used_len(0, 16), 0);
    }

    #[test]
    fn the_zero_bytesperline_fallback_is_packed_width_for_yuyv() {
        // Planar/semi-planar rows pack at width; packed YUYV at width*2,
        // and its converter refuses any smaller stride outright.
        assert_eq!(fallback_stride(PIX_FMT_YUYV, 640), Some(1280));
        assert_eq!(fallback_stride(PIX_FMT_YUV420, 640), Some(640));
        assert_eq!(fallback_stride(PIX_FMT_NV12, 640), Some(640));
        // A width whose packed row would overflow is refused, not wrapped.
        assert_eq!(fallback_stride(PIX_FMT_YUYV, u32::MAX), None);
        assert_eq!(fallback_stride(PIX_FMT_YUYV, u32::MAX / 2 + 1), None);
    }

    #[test]
    fn dequeue_errors_classify_by_errno() {
        assert_eq!(classify_dequeue(libc::EAGAIN), Dequeue::Empty);
        assert_eq!(classify_dequeue(libc::EINTR), Dequeue::Retry);
        assert_eq!(classify_dequeue(libc::ENODEV), Dequeue::Lost);
        assert_eq!(classify_dequeue(libc::EIO), Dequeue::Lost);
        assert_eq!(classify_dequeue(libc::EBADF), Dequeue::Lost);
        assert_eq!(classify_dequeue(libc::EPIPE), Dequeue::Lost);
        assert_eq!(classify_dequeue(0), Dequeue::Lost);
    }
}
