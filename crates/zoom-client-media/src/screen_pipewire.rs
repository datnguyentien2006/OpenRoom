//! The Linux screen on PipeWire, reached through `dlopen` and an XDG portal.
//!
//! A screen share on a Wayland desktop is not a device open. The compositor
//! owns the display, and the sanctioned way to read it is an XDG desktop
//! portal's `ScreenCast` session: the portal asks the user, the compositor
//! captures, and the client is handed a *remote* — an already-connected socket
//! FD plus the node id of the stream to consume. This file is the client half
//! of that hand: given the portal's FD and node, it pulls [`YuvFrame`]s the way
//! `camera_pipewire` pulls a camera, and the shared converter in
//! [`crate::screen`] turns each packed desktop pixel into I420 for the H.264
//! screen encoder.
//!
//! # Why `dlopen`, and not a link
//!
//! A link-time binding needs `libpipewire-0.3-dev` at *compile* time, and this
//! workspace has no sudo (`docs/system-changes.md`) — the same constraint that
//! keeps the V4L2 and camera adapters on hand-written bindings. `dlopen`
//! resolves the client library at run time and needs no dev package, no header
//! and no new crate (it reuses `libc`), so `cargo deny`/`cargo audit` and the
//! gate are unchanged, and a host without PipeWire simply reports
//! [`PipeWireScreen::available`] false instead of failing to build.
//!
//! # The FD path, not `pw_stream_new_simple`
//!
//! The camera can let `pw_stream_new_simple` build its own remote because the
//! daemon's socket sits at a well-known path. A portal stream is not there: the
//! FD handed over by `org.freedesktop.portal.ScreenCast` *is* the connection,
//! and the node id names one stream inside it. So this file assembles the same
//! objects `pw_stream_new_simple` would have assembled — a `pw_thread_loop`, its
//! `pw_loop`, a `pw_context` created on it, `pw_context_connect_fd`, and a
//! `pw_stream` — and connects to the portal's node. Nothing here talks to the
//! portal itself; the caller owns that half (the request object, the user's
//! consent, and the two replies carrying the node id and the descriptor).
//!
//! # FD ownership (UNVERIFIED)
//!
//! `pw_context_connect_fd` is treated as a transfer of ownership: from that call
//! on PipeWire holds the FD and closes it when the context is destroyed, so this
//! file never calls `close` on it — doing so would double-close a descriptor the
//! library still owns. The failure path assumes the same thing (the context is
//! destroyed, which is expected to close it even when the connect was rejected),
//! because the published header states the transfer but not its exact failure
//! semantics. That assumption is **unverified**: there is no PipeWire daemon or
//! compositor at this venue to observe it against.
//!
//! # What is UNVERIFIED
//!
//! This venue has no portal, no compositor and no PipeWire daemon, so nothing in
//! this file has been executed against a live stream. It is compile-checked
//! against the 0.3.85 headers and its pure parts (the format pod, the pod
//! parser, the format-to-pixel-order map, the closed-source behaviour) are
//! tested. The `spa_hook` storage is sized from `spa/utils/hook.h` rather than
//! asserted against a local header, and the negotiated-format parser is the same
//! one the camera path uses. Opening a real share is a manual step
//! (`docs/desktop-manual-checklist.md`), and a failure there falls back to the
//! synthetic picture exactly as any other missing screen backend does.
//!
//! # Layouts
//!
//! Every struct is a field-for-field mirror of the published PipeWire 0.3 ABI
//! (`pipewire/stream.h`, `pipewire/context.h`, `spa/include/spa/buffer/buffer.h`,
//! `spa/include/spa/pod/pod.h`, `spa/include/spa/param/*`), with the constants
//! kept in their published C spelling so each line can be diffed against its
//! header. The stream-events block is filled at `PW_VERSION_STREAM_EVENTS`;
//! every callback the library reads sits before that version's end.

use std::ffi::{CStr, CString};
use std::os::fd::RawFd;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::capture::Capture;
use crate::frame::YuvFrame;
use crate::screen::{PixelOrder, packed_to_i420_fit};

// -- SPA / PipeWire constants (spa/utils/type.h, spa/param/*, pipewire/*) ------
//
// The constants keep their published C spelling, mixed case and all, so each
// line can be diffed against its header; the allow is scoped to this one block.
#[allow(non_upper_case_globals)]
mod abi {
    use std::os::raw::c_int;

    pub const SPA_TYPE_Id: u32 = 3;
    pub const SPA_TYPE_Rectangle: u32 = 10;
    pub const SPA_TYPE_Fraction: u32 = 11;
    pub const SPA_TYPE_Object: u32 = 15;
    pub const SPA_TYPE_Choice: u32 = 19;

    pub const SPA_TYPE_OBJECT_Format: u32 = 0x0004_0003;

    pub const SPA_PARAM_EnumFormat: u32 = 3;
    pub const SPA_PARAM_Format: u32 = 4;

    pub const SPA_FORMAT_mediaType: u32 = 1;
    pub const SPA_FORMAT_mediaSubtype: u32 = 2;
    pub const SPA_FORMAT_VIDEO_format: u32 = 0x0002_0001;
    pub const SPA_FORMAT_VIDEO_size: u32 = 0x0002_0003;
    pub const SPA_FORMAT_VIDEO_framerate: u32 = 0x0002_0004;

    pub const SPA_MEDIA_TYPE_video: u32 = 2;
    pub const SPA_MEDIA_SUBTYPE_raw: u32 = 1;

    // The packed 32-bit layouts a compositor hands out for a screen. The `x`
    // variants leave the fourth byte undefined; the `A` variants carry alpha,
    // which the converter ignores. Both are requested because either is native
    // on some compositor, and the server picks one from the list.
    pub const SPA_VIDEO_FORMAT_RGBx: u32 = 7;
    pub const SPA_VIDEO_FORMAT_BGRx: u32 = 8;
    pub const SPA_VIDEO_FORMAT_RGBA: u32 = 11;
    pub const SPA_VIDEO_FORMAT_BGRA: u32 = 12;

    pub const SPA_CHOICE_Range: u32 = 1;
    pub const SPA_CHOICE_Enum: u32 = 3;

    pub const PW_DIRECTION_INPUT: c_int = 0;
    pub const PW_STREAM_FLAG_AUTOCONNECT: c_int = 1 << 0;
    pub const PW_STREAM_FLAG_MAP_BUFFERS: c_int = 1 << 2;
    pub const PW_STREAM_STATE_UNCONNECTED: c_int = 0;
    pub const PW_STREAM_STATE_STREAMING: c_int = 3;
    pub const PW_STREAM_STATE_ERROR: c_int = -1;

    /// The stream-events block this file fills. It matches `PW_VERSION_STREAM_EVENTS`
    /// in PipeWire 0.3.85; the library reads only fields up to the version it knows,
    /// and every field set here precedes that end for the versions this targets.
    pub const PW_VERSION_STREAM_EVENTS: u32 = 2;
}
use abi::*;

// -- the C ABI ----------------------------------------------------------------

#[repr(C)]
struct SpaPod {
    size: u32,
    type_: u32,
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct SpaData {
    type_: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut c_void,
    datas: *mut SpaData,
}

#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
    user_data: *mut c_void,
    size: u64,
    requested: u64,
}

type DestroyFn = unsafe extern "C" fn(*mut c_void);
type StateChangedFn = unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char);
type ControlInfoFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void);
type IoChangedFn = unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32);
type ParamChangedFn = unsafe extern "C" fn(*mut c_void, u32, *const SpaPod);
type BufferFn = unsafe extern "C" fn(*mut c_void, *mut PwBuffer);
type ProcessFn = unsafe extern "C" fn(*mut c_void);
type CommandFn = unsafe extern "C" fn(*mut c_void, *const c_void);

/// `struct pw_stream_events` (12 fields: `u32 version` then eleven callbacks).
#[repr(C)]
struct PwStreamEvents {
    version: u32,
    destroy: Option<DestroyFn>,
    state_changed: Option<StateChangedFn>,
    control_info: Option<ControlInfoFn>,
    io_changed: Option<IoChangedFn>,
    param_changed: Option<ParamChangedFn>,
    add_buffer: Option<BufferFn>,
    remove_buffer: Option<BufferFn>,
    process: Option<ProcessFn>,
    drained: Option<ProcessFn>,
    command: Option<CommandFn>,
    trigger_done: Option<ProcessFn>,
}

// -- the resolved client library ----------------------------------------------

type PwInitFn = unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char);
type PwLibraryVersionFn = unsafe extern "C" fn() -> *const c_char;
type PwThreadLoopNewFn = unsafe extern "C" fn(*const c_char, *const c_void) -> *mut c_void;
type PwThreadLoopGetLoopFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type PwThreadLoopStartFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type PwThreadLoopStopFn = unsafe extern "C" fn(*mut c_void);
type PwThreadLoopDestroyFn = unsafe extern "C" fn(*mut c_void);
type PwThreadLoopLockFn = unsafe extern "C" fn(*mut c_void);
type PwContextNewFn = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void;
type PwContextConnectFdFn =
    unsafe extern "C" fn(*mut c_void, c_int, *mut c_void, usize) -> *mut c_void;
type PwContextDestroyFn = unsafe extern "C" fn(*mut c_void);
type PwStreamNewFn = unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> *mut c_void;
type PwStreamAddListenerFn =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *const PwStreamEvents, *mut c_void) -> c_int;
type PwStreamConnectFn =
    unsafe extern "C" fn(*mut c_void, c_int, u32, c_int, *const *const SpaPod, u32) -> c_int;
type PwStreamDisconnectFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type PwStreamDestroyFn = unsafe extern "C" fn(*mut c_void);
type PwStreamDequeueFn = unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer;
type PwStreamQueueFn = unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int;
type PwStreamSetActiveFn = unsafe extern "C" fn(*mut c_void, bool) -> c_int;

/// The client library, loaded once and kept for the process's life.
///
/// `handle` is a `void*` kept as `usize` so the whole struct stays trivially
/// `Send + Sync` and lives in a `OnceLock` without an `unsafe impl`. The handle
/// is never `dlclose`d: `pw_init` has process-global state, so a later camera or
/// a second share must not find a torn-down library. The leak is one `dlopen`
/// refcount for the life of the process, which is the intended lifetime here.
struct Lib {
    _handle: usize,
    pw_init: PwInitFn,
    library_version: PwLibraryVersionFn,
    thread_loop_new: PwThreadLoopNewFn,
    thread_loop_get_loop: PwThreadLoopGetLoopFn,
    thread_loop_start: PwThreadLoopStartFn,
    thread_loop_stop: PwThreadLoopStopFn,
    thread_loop_destroy: PwThreadLoopDestroyFn,
    thread_loop_lock: PwThreadLoopLockFn,
    thread_loop_unlock: PwThreadLoopLockFn,
    context_new: PwContextNewFn,
    context_connect_fd: PwContextConnectFdFn,
    context_destroy: PwContextDestroyFn,
    stream_new: PwStreamNewFn,
    stream_add_listener: PwStreamAddListenerFn,
    stream_connect: PwStreamConnectFn,
    stream_disconnect: PwStreamDisconnectFn,
    stream_destroy: PwStreamDestroyFn,
    stream_dequeue: PwStreamDequeueFn,
    stream_queue: PwStreamQueueFn,
    stream_set_active: PwStreamSetActiveFn,
}

/// Resolve one symbol to a function pointer, or `None` if the library lacks it.
unsafe fn sym<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    // SAFETY: `handle` is a live `dlopen` handle and `c` is NUL-terminated for
    // the length of this call; `dlsym` returns either null or a symbol address.
    let p = unsafe { libc::dlsym(handle, c.as_ptr()) };
    if p.is_null() {
        None
    } else {
        // SAFETY: the caller names the symbol and supplies its published
        // signature; every `T` here is a function-pointer type, and a non-null
        // `dlsym` result is exactly one function address, so the bit-for-bit
        // copy is the same conversion `transmute` would make.
        Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }
}

impl Lib {
    /// Fill the table from `handle`, or `None` if any symbol is missing.
    unsafe fn from_handle(handle: *mut c_void) -> Option<Self> {
        // SAFETY: `handle` came from `dlopen`; each `sym` call only reads it.
        unsafe {
            Some(Self {
                _handle: handle as usize,
                pw_init: sym(handle, "pw_init")?,
                library_version: sym(handle, "pw_get_library_version")?,
                thread_loop_new: sym(handle, "pw_thread_loop_new")?,
                thread_loop_get_loop: sym(handle, "pw_thread_loop_get_loop")?,
                thread_loop_start: sym(handle, "pw_thread_loop_start")?,
                thread_loop_stop: sym(handle, "pw_thread_loop_stop")?,
                thread_loop_destroy: sym(handle, "pw_thread_loop_destroy")?,
                thread_loop_lock: sym(handle, "pw_thread_loop_lock")?,
                thread_loop_unlock: sym(handle, "pw_thread_loop_unlock")?,
                context_new: sym(handle, "pw_context_new")?,
                context_connect_fd: sym(handle, "pw_context_connect_fd")?,
                context_destroy: sym(handle, "pw_context_destroy")?,
                stream_new: sym(handle, "pw_stream_new")?,
                stream_add_listener: sym(handle, "pw_stream_add_listener")?,
                stream_connect: sym(handle, "pw_stream_connect")?,
                stream_disconnect: sym(handle, "pw_stream_disconnect")?,
                stream_destroy: sym(handle, "pw_stream_destroy")?,
                stream_dequeue: sym(handle, "pw_stream_dequeue_buffer")?,
                stream_queue: sym(handle, "pw_stream_queue_buffer")?,
                stream_set_active: sym(handle, "pw_stream_set_active")?,
            })
        }
    }
}

/// Load `libpipewire-0.3.so.0`, then the unversioned soname, and resolve the
/// client subset this file uses. `None` when the library is absent or too old to
/// carry a symbol, which is the ordinary case on a machine without PipeWire.
fn get_lib() -> Option<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    LIB.get_or_init(|| {
        for name in ["libpipewire-0.3.so.0", "libpipewire-0.3.so"] {
            let Ok(c) = CString::new(name) else { continue };
            // SAFETY: `c` is a NUL-terminated soname; `RTLD_NOW` resolves every
            // symbol eagerly and `RTLD_LOCAL` keeps them out of other lookups.
            let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if h.is_null() {
                continue;
            }
            // SAFETY: `h` is the non-null handle this loop just opened.
            match unsafe { Lib::from_handle(h) } {
                Some(lib) => return Some(lib),
                None => {
                    // SAFETY: `h` is the handle this loop just opened and the
                    // table was not kept, so the refcount is balanced here.
                    unsafe { libc::dlclose(h) };
                }
            }
        }
        None
    })
    .as_ref()
}

/// A version string like `0.3.85` is at least `0.3`. Parsing stops at the first
/// non-numeric component, so a suffixed version (`0.3.85-r1`) still reads.
fn version_at_least_0_3(v: &str) -> bool {
    let mut parts = v.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    major > 0 || minor >= 3
}

// -- the format pod -----------------------------------------------------------
//
// A `SPA_PARAM_EnumFormat` parameter is a `spa_pod_object`: a two-word header,
// the object's type and id, then a series of properties. Each property is a key,
// some flags, and a `spa_pod` value whose body follows its own header. The
// builders below emit those bytes directly; the layout is pinned by the tests at
// the bottom of the file, the same way the camera's pod is.

/// A pod header (`size` is the body length, excluding this header) plus its body.
fn pod(type_: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&type_.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// An `Id` value pod: `spa_pod { 4, SPA_TYPE_Id }` then a `u32`.
fn id_pod(value: u32) -> Vec<u8> {
    pod(SPA_TYPE_Id, &value.to_le_bytes())
}

/// A `Rectangle` value pod: two `u32`s. Only the tests build a value pod with a
/// header; the format builder needs the bare body inside a choice.
#[cfg(test)]
fn rect_pod(width: u32, height: u32) -> Vec<u8> {
    pod(SPA_TYPE_Rectangle, &rect_body(width, height))
}

/// A `Choice` value pod.
///
/// The body is the choice type and flags, then a child pod header
/// (`child_size`, `child_type`), then the values: the first is the
/// current/default and the rest are the alternatives. `child_size` is the size
/// of one value's body. That is the field order of `struct spa_pod_choice_body`
/// in `spa/pod/pod.h` (`type`, `flags`, `child`) — a server reads the choice
/// type at body offset 0, not the child header.
fn choice_pod(choice_type: u32, value_type: u32, value_body: Vec<u8>, rest: &[Vec<u8>]) -> Vec<u8> {
    let value_size = value_body.len() as u32;
    let mut body = Vec::new();
    body.extend_from_slice(&choice_type.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes()); // choice flags
    body.extend_from_slice(&value_size.to_le_bytes());
    body.extend_from_slice(&value_type.to_le_bytes());
    body.extend_from_slice(&value_body);
    for value in rest {
        body.extend_from_slice(value);
    }
    pod(SPA_TYPE_Choice, &body)
}

/// A property record: key, flags (always 0 here), then the value pod.
fn prop(key: u32, value: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + value.len());
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&value);
    out
}

/// The body of a `Rectangle` value (no header): width then height.
fn rect_body(width: u32, height: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(8);
    b.extend_from_slice(&width.to_le_bytes());
    b.extend_from_slice(&height.to_le_bytes());
    b
}

/// The body of a `Fraction` value (no header): numerator then denominator.
fn frac_body(num: u32, denom: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(8);
    b.extend_from_slice(&num.to_le_bytes());
    b.extend_from_slice(&denom.to_le_bytes());
    b
}

/// The `SPA_PARAM_EnumFormat` pod asking for raw video in one of the four
/// packed desktop layouts at `fallback_w`×`fallback_h` and 30 fps.
///
/// `BGRx` is requested first: it is the desktop's native order on the
/// compositors this targets, so the common case needs no channel swap, and the
/// other three are alternatives the server may pin instead. The size is a
/// `Range` with the fallback as its default, so a server that cannot match it
/// exactly still connects at its nearest supported mode rather than refusing the
/// stream, and the negotiated value arrives in `param_changed`.
fn screen_format_pod(fallback_w: u32, fallback_h: u32) -> Vec<u8> {
    let fmt = choice_pod(
        SPA_CHOICE_Enum,
        SPA_TYPE_Id,
        SPA_VIDEO_FORMAT_BGRx.to_le_bytes().to_vec(),
        &[
            SPA_VIDEO_FORMAT_BGRA.to_le_bytes().to_vec(),
            SPA_VIDEO_FORMAT_RGBx.to_le_bytes().to_vec(),
            SPA_VIDEO_FORMAT_RGBA.to_le_bytes().to_vec(),
        ],
    );
    let size = choice_pod(
        SPA_CHOICE_Range,
        SPA_TYPE_Rectangle,
        rect_body(fallback_w.max(2), fallback_h.max(2)),
        &[rect_body(2, 2), rect_body(7680, 4320)],
    );
    let fps = choice_pod(
        SPA_CHOICE_Range,
        SPA_TYPE_Fraction,
        frac_body(30, 1),
        &[frac_body(0, 1), frac_body(1000, 1)],
    );

    let mut body = Vec::new();
    body.extend_from_slice(&SPA_TYPE_OBJECT_Format.to_le_bytes());
    body.extend_from_slice(&SPA_PARAM_EnumFormat.to_le_bytes());
    body.extend_from_slice(&prop(SPA_FORMAT_mediaType, id_pod(SPA_MEDIA_TYPE_video)));
    body.extend_from_slice(&prop(
        SPA_FORMAT_mediaSubtype,
        id_pod(SPA_MEDIA_SUBTYPE_raw),
    ));
    body.extend_from_slice(&prop(SPA_FORMAT_VIDEO_format, fmt));
    body.extend_from_slice(&prop(SPA_FORMAT_VIDEO_size, size));
    body.extend_from_slice(&prop(SPA_FORMAT_VIDEO_framerate, fps));
    pod(SPA_TYPE_Object, &body)
}

// -- reading the negotiated format --------------------------------------------

/// The size and pixel format the server actually fixed on.
#[derive(Clone, Copy, Debug)]
struct Negotiated {
    width: u32,
    height: u32,
    format: u32,
}

fn u32_at(bytes: &[u8], off: usize) -> Option<u32> {
    bytes
        .get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Read an `Id` value, unwrapping a `Choice` of ids to its current value.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_TYPE_* constants
fn value_id(bytes: &[u8]) -> Option<u32> {
    let type_ = u32_at(bytes, 4)?;
    let body = 8;
    match type_ {
        SPA_TYPE_Id => u32_at(bytes, body),
        SPA_TYPE_Choice => {
            // spa_pod_choice_body: type, flags, child.size, child.type, values.
            if u32_at(bytes, body + 12)? == SPA_TYPE_Id {
                u32_at(bytes, body + 16)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Read a `Rectangle` value, unwrapping a `Choice` of rectangles.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_TYPE_* constants
fn value_rect(bytes: &[u8]) -> Option<(u32, u32)> {
    let type_ = u32_at(bytes, 4)?;
    let body = 8;
    match type_ {
        SPA_TYPE_Rectangle => Some((u32_at(bytes, body)?, u32_at(bytes, body + 4)?)),
        SPA_TYPE_Choice => {
            // spa_pod_choice_body: type, flags, child.size, child.type, values.
            if u32_at(bytes, body + 12)? == SPA_TYPE_Rectangle {
                Some((u32_at(bytes, body + 16)?, u32_at(bytes, body + 20)?))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parse a `SPA_TYPE_OBJECT_Format` param into its video size and format.
///
/// Walks the property list by each property's own size, so an unknown property
/// (`modifier`, `colorMatrix`, …) is skipped rather than misread. A pod this
/// parser cannot read leaves the previous negotiation in place, which is why
/// every conversion also has the fallback size to fall back on.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_FORMAT_VIDEO_* constants
fn parse_format(bytes: &[u8]) -> Option<Negotiated> {
    if u32_at(bytes, 4)? != SPA_TYPE_Object || u32_at(bytes, 8)? != SPA_TYPE_OBJECT_Format {
        return None;
    }
    let total = 8usize.checked_add(u32_at(bytes, 0)? as usize)?;
    if bytes.len() < total {
        return None;
    }
    let mut off = 16; // pod header + object type/id
    let (mut width, mut height, mut format) = (None, None, None);
    while off + 16 <= total {
        let key = u32_at(bytes, off)?;
        let value = &bytes[off + 8..];
        let value_size = u32_at(bytes, off + 8)? as usize;
        match key {
            SPA_FORMAT_VIDEO_size => {
                if let Some((w, h)) = value_rect(value) {
                    width = Some(w);
                    height = Some(h);
                }
            }
            SPA_FORMAT_VIDEO_format => format = value_id(value),
            _ => {}
        }
        off = off.checked_add(16 + value_size)?;
    }
    Some(Negotiated {
        width: width?,
        height: height?,
        format: format?,
    })
}

/// Which packed byte order a negotiated SPA video format carries.
///
/// The two families differ only in the first three bytes of each pixel: `BGR*`
/// is blue-green-red, `RGB*` is red-green-blue, and the fourth byte (undefined
/// in `x`, alpha in `A`) is ignored by the converter either way. `None` for any
/// other format — a server that pins `I420` or `NV12` did not honour the
/// request, and converting it as if it were packed would produce wrong colours
/// rather than an honest dropped frame.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_VIDEO_FORMAT_* constants
pub(crate) fn order_for_format(format: u32) -> Option<PixelOrder> {
    match format {
        SPA_VIDEO_FORMAT_BGRx | SPA_VIDEO_FORMAT_BGRA => Some(PixelOrder::Bgr),
        SPA_VIDEO_FORMAT_RGBx | SPA_VIDEO_FORMAT_RGBA => Some(PixelOrder::Rgb),
        _ => None,
    }
}

// -- the shared state ---------------------------------------------------------

/// What the event callbacks and the pull half share.
struct Shared {
    /// The stream, published after `pw_stream_new`; the callbacks read it and
    /// skip while it is null (before the connect, and after teardown).
    stream: AtomicPtr<c_void>,
    /// The negotiated format, replaced on every `param_changed` so a display
    /// mode change mid-share is picked up rather than converted at the old size.
    format: Mutex<Option<Negotiated>>,
    /// The latest converted frame, taken by [`Capture::frame`].
    frame: Mutex<Option<YuvFrame>>,
    /// Whether the stream is currently delivering frames.
    open: AtomicBool,
    /// Set once, before teardown, so a callback that has not started yet does no
    /// work while the stream is being unloaded.
    stop: AtomicBool,
    /// The requested output size, packed as `(w << 32) | h`; 0 means "none".
    /// Packed into one atomic so the stream thread reads the pair without a lock
    /// and cannot see half of a resize.
    target: AtomicU64,
}

impl Shared {
    fn new() -> Self {
        Self {
            stream: AtomicPtr::new(std::ptr::null_mut()),
            format: Mutex::new(None),
            frame: Mutex::new(None),
            open: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            target: AtomicU64::new(0),
        }
    }
}

/// The target size, if one was set.
fn target_size(shared: &Shared) -> Option<(u32, u32)> {
    let packed = shared.target.load(Ordering::Relaxed);
    if packed == 0 {
        None
    } else {
        Some(((packed >> 32) as u32, packed as u32))
    }
}

// -- the callbacks ------------------------------------------------------------

unsafe extern "C" fn on_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    _error: *const c_char,
) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` is the `*const Shared` handed to `pw_stream_add_listener`,
    // and the box it points into outlives the stream and every callback.
    let shared = unsafe { &*(data as *const Shared) };
    match state {
        PW_STREAM_STATE_STREAMING => {
            shared.open.store(true, Ordering::Release);
        }
        PW_STREAM_STATE_ERROR | PW_STREAM_STATE_UNCONNECTED => {
            // An OS-initiated stop — the user pressing the compositor's "Stop
            // sharing" — arrives as an error or as a drop back to unconnected,
            // not as a frame that says goodbye.
            shared.open.store(false, Ordering::Release);
        }
        _ => {}
    }
}

unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    if data.is_null() || param.is_null() || id != SPA_PARAM_Format {
        return;
    }
    // SAFETY: `param` is a live pod owned by the library for the duration of
    // this callback; `size` is its body length, so `8 + size` is the whole pod
    // and the slice stays inside it.
    let size = unsafe { (*param).size } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(param as *const u8, 8 + size) };
    if let Some(format) = parse_format(bytes) {
        // SAFETY: `data` is the `Shared` handed to the listener, as above.
        let shared = unsafe { &*(data as *const Shared) };
        if let Ok(mut slot) = shared.format.lock() {
            // Replacing, not merging: a new negotiation means the previous
            // size and layout are gone, and the next `process` must use these.
            *slot = Some(format);
        }
    }
}

unsafe extern "C" fn on_process(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` is the `*const Shared` handed to the listener.
    let shared = unsafe { &*(data as *const Shared) };
    if shared.stop.load(Ordering::Acquire) {
        // Teardown has begun: do not dequeue anything, so there is no buffer
        // held while the stream is disconnected.
        return;
    }
    let stream = shared.stream.load(Ordering::Acquire);
    if stream.is_null() {
        return;
    }
    let Some(lib) = get_lib() else { return };
    // SAFETY: `stream` was published by this file and is destroyed only after
    // the loop is stopped, so a callback cannot see a freed handle.
    let buffer = unsafe { (lib.stream_dequeue)(stream) };
    if buffer.is_null() {
        return;
    }
    if let Some(neg) = shared.format.lock().ok().and_then(|f| *f) {
        // SAFETY: `pw_stream_dequeue_buffer` returned a buffer this side owns
        // until it is queued back below; with `MAP_BUFFERS` its `buffer` and
        // `datas` describe the mapping PipeWire made for this stream.
        let spa_buffer = unsafe { (*buffer).buffer };
        if !spa_buffer.is_null() && unsafe { (*spa_buffer).n_datas } >= 1 {
            // SAFETY: `n_datas >= 1` means `datas` is a live array of at least
            // one `spa_data`, and the first element lives as long as the buffer.
            let datas = unsafe { (*spa_buffer).datas };
            let plane = unsafe { &*datas };
            let chunk = plane.chunk;
            if !chunk.is_null() && !plane.data.is_null() {
                let max = plane.maxsize as usize;
                if max > 0 {
                    // SAFETY: these read the offset, size and stride of the
                    // chunk PipeWire wrote for this plane. `spa_chunk`'s
                    // contract takes the offset modulo the data's `maxsize` and
                    // clamps the size to what is left, so the slice below cannot
                    // run past the mapping even for a short or odd buffer.
                    let offset = (unsafe { (*chunk).offset } as usize) % max;
                    let len = (unsafe { (*chunk).size } as usize).min(max - offset);
                    let stride_raw = unsafe { (*chunk).stride };
                    // A non-positive stride means "tightly packed"; a screen is
                    // four bytes per pixel.
                    let stride = if stride_raw > 0 {
                        stride_raw as u32
                    } else {
                        neg.width.saturating_mul(4)
                    };
                    // SAFETY: `plane.data` is the mapping's base and the range
                    // above was clamped to `maxsize`, so the slice is inside it.
                    let bytes = unsafe {
                        std::slice::from_raw_parts((plane.data as *const u8).add(offset), len)
                    };
                    let convert = |out_w: u32, out_h: u32| -> Option<YuvFrame> {
                        let order = order_for_format(neg.format)?;
                        packed_to_i420_fit(
                            bytes, neg.width, neg.height, stride, out_w, out_h, order,
                        )
                    };
                    // Same shape as the Windows readback: the box average at the
                    // encode size while the pixels are still packed, and a
                    // native even-size conversion when the target cannot be met
                    // (a display mode that changed under it, or one smaller than
                    // the target). The fallback is what keeps a share alive
                    // instead of going quiet; the caller rescales that frame.
                    let converted = match target_size(shared) {
                        Some((tw, th)) => convert(tw, th)
                            .or_else(|| convert((neg.width & !1).max(2), (neg.height & !1).max(2))),
                        None => convert(neg.width, neg.height),
                    };
                    if let Some(frame) = converted
                        && let Ok(mut slot) = shared.frame.lock()
                    {
                        *slot = Some(frame);
                    }
                }
            }
        }
    }
    // SAFETY: `buffer` is the buffer dequeued above — this side still owns it
    // and `stream` is the live stream handle — and this is the one place it is
    // handed back.
    //
    // Always hand the buffer back: one that is dequeued and never queued stalls
    // the stream once the driver's pool runs out, whether or not the frame was
    // readable. A converter that answered `None` is a dropped frame, not a
    // reason to leak the buffer (or panic).
    let _ = unsafe { (lib.stream_queue)(stream, buffer) };
}

static EVENTS: PwStreamEvents = PwStreamEvents {
    version: PW_VERSION_STREAM_EVENTS,
    destroy: None,
    state_changed: Some(on_state_changed),
    control_info: None,
    io_changed: None,
    param_changed: Some(on_param_changed),
    add_buffer: None,
    remove_buffer: None,
    process: Some(on_process),
    drained: None,
    command: None,
    trigger_done: None,
};

// -- the listener storage -----------------------------------------------------

/// `struct spa_hook` is four members — a `spa_list` (two pointers), a
/// `spa_callbacks` (two pointers), a callbacks pointer and a data pointer, 48
/// bytes on a 64-bit target — but its layout is not an exported ABI this file
/// can name, so it is kept as an over-sized aligned block the library treats as
/// opaque. The spare bytes are never read here.
const HOOK_BYTES: usize = 64;

#[repr(C, align(8))]
struct HookStorage {
    /// Opaque bytes the library writes; never read by this file.
    _opaque: [u8; HOOK_BYTES],
}

// -- teardown -----------------------------------------------------------------

/// Tear down in the library's own order: stop the stream under the loop lock,
/// then stop and join the loop, then destroy the context (which closes the core
/// and the portal's FD), then destroy the loop.
///
/// # Safety
///
/// Every pointer must be null or a handle created through `lib`, and no other
/// thread may still be dispatching on them: this runs from `Drop` after the stop
/// flag is set, and from the open failure paths before the loop starts.
unsafe fn release(
    lib: &Lib,
    thread_loop: *mut c_void,
    context: *mut c_void,
    stream: *mut c_void,
    loop_started: bool,
) {
    // SAFETY: the pointers are live handles from `lib` (see the doc above), and
    // the lock is recursive, so taking it here cannot deadlock against the
    // callback that may hold it.
    unsafe {
        if !thread_loop.is_null() {
            (lib.thread_loop_lock)(thread_loop);
        }
        if !stream.is_null() {
            // Stop the producer before freeing the stream. `pw_stream_disconnect`
            // would do it too; the explicit deactivate makes the order readable.
            let _ = (lib.stream_set_active)(stream, false);
            (lib.stream_disconnect)(stream);
            (lib.stream_destroy)(stream);
        }
        if !thread_loop.is_null() {
            (lib.thread_loop_unlock)(thread_loop);
        }
        if loop_started && !thread_loop.is_null() {
            // Joins the loop thread; must be called without the lock.
            (lib.thread_loop_stop)(thread_loop);
        }
        if !context.is_null() {
            // Disconnects the core and, with it, closes the portal's FD.
            (lib.context_destroy)(context);
        }
        if !thread_loop.is_null() {
            (lib.thread_loop_destroy)(thread_loop);
        }
    }
}

// -- the stream ---------------------------------------------------------------

/// A Linux screen open on a portal-supplied PipeWire stream.
pub struct PipeWireScreen {
    lib: Option<&'static Lib>,
    thread_loop: *mut c_void,
    context: *mut c_void,
    stream: *mut c_void,
    shared: Box<Shared>,
    /// The `spa_hook` the library fills; boxed so its address survives the move
    /// of `Self` back to the caller after the connect. The field is storage,
    /// never read: the pointer was taken from it before `Self` was built.
    _hook: Box<HookStorage>,
    /// The size `dimensions` reports before a negotiation has happened.
    fallback: (u32, u32),
    /// The format pod, kept alive for the stream's life because the connect may
    /// keep referring to it after `pw_stream_connect` returns.
    _pod: Vec<u8>,
    /// Whether `pw_thread_loop_start` succeeded, so teardown only stops a loop
    /// that is actually running.
    loop_started: bool,
}

impl PipeWireScreen {
    /// Open a screen stream from the portal's remote FD and node id.
    ///
    /// `fallback_w`/`fallback_h` are the size `dimensions` reports until the
    /// server negotiates one, and the default size the `EnumFormat` pod asks
    /// for. `remote_fd` ownership transfers to PipeWire at
    /// `pw_context_connect_fd`; see the module note.
    pub fn open_from_portal(
        remote_fd: RawFd,
        node_id: u32,
        fallback_w: u32,
        fallback_h: u32,
    ) -> Result<Self, String> {
        let Some(lib) = get_lib() else {
            return Err("libpipewire-0.3 is not loaded".into());
        };
        // SAFETY: `pw_init` takes optional argc/argv pointers and both are
        // null; it has process-global state and is safe to call more than once,
        // which is why the camera calls it the same way.
        unsafe { (lib.pw_init)(std::ptr::null_mut(), std::ptr::null_mut()) };

        let name = CString::new("zr-screen")
            .map_err(|e| format!("the screen stream name is not a C string: {e}"))?;
        // SAFETY: `name` is NUL-terminated and the props argument is null, which
        // the header allows (it means "default properties").
        let thread_loop = unsafe { (lib.thread_loop_new)(name.as_ptr(), std::ptr::null()) };
        if thread_loop.is_null() {
            return Err("pw_thread_loop_new failed".into());
        }
        // SAFETY: `thread_loop` is the live loop just created.
        let loop_ = unsafe { (lib.thread_loop_get_loop)(thread_loop) };
        if loop_.is_null() {
            // SAFETY: nothing else owns the loop yet.
            unsafe { (lib.thread_loop_destroy)(thread_loop) };
            return Err("pw_thread_loop_get_loop returned no loop".into());
        }
        // SAFETY: `loop_` is the loop's own `pw_loop`, and null props / 0 user
        // data are the header's ordinary arguments.
        let context = unsafe { (lib.context_new)(loop_, std::ptr::null_mut(), 0) };
        if context.is_null() {
            // SAFETY: the context never existed; the loop is still ours alone.
            unsafe { (lib.thread_loop_destroy)(thread_loop) };
            return Err("pw_context_new failed".into());
        }
        // The portal's FD is handed over here and PipeWire owns it from this
        // call on (module note: it is closed by `pw_context_destroy`).
        // SAFETY: `context` is the live context and `remote_fd` is the portal's
        // socket; the props/user-data arguments are the null/0 form.
        let core = unsafe { (lib.context_connect_fd)(context, remote_fd, std::ptr::null_mut(), 0) };
        if core.is_null() {
            // SAFETY: the core failed to exist; the context and loop are live
            // and owned by nothing else. Destroying the context is also what is
            // assumed to close the FD.
            unsafe {
                (lib.context_destroy)(context);
                (lib.thread_loop_destroy)(thread_loop);
            }
            return Err(format!(
                "pw_context_connect_fd failed for the portal's fd {remote_fd}"
            ));
        }

        let shared = Box::new(Shared::new());
        let data = &*shared as *const Shared as *mut c_void;
        let mut hook = Box::new(HookStorage {
            _opaque: [0u8; HOOK_BYTES],
        });
        let pod = screen_format_pod(fallback_w, fallback_h);
        let params = [pod.as_ptr() as *const SpaPod];
        let flags = PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS;

        // `pw_stream_new`, `pw_stream_add_listener` and `pw_stream_connect` all
        // touch objects owned by the loop, so they are made under the loop lock
        // (the W2-L7 lesson): without it the library warns "called from wrong
        // context" and the connect races the loop. The lock is recursive, and it
        // is released before `pw_thread_loop_stop`, which must be lock-free.
        let stream: *mut c_void;
        let mut stage = "pw_stream_new";
        let mut rc: c_int;
        // The stream's properties are null (the header's "defaults"): the portal
        // node plus the `EnumFormat` pod are what select this stream, and a
        // `pw_properties_new` table here would add a variadic symbol this build
        // cannot check without a header, for keys the server does not need to
        // route a connection it was already told the node id of.
        //
        // SAFETY: every handle used is live and owned by this function; `hook`
        // and `shared` are boxes, so their addresses stay put while the library
        // holds the pointers passed here. The library is the only reader/writer
        // of the opaque hook storage.
        unsafe {
            (lib.thread_loop_lock)(thread_loop);
            stream = (lib.stream_new)(core, name.as_ptr(), std::ptr::null_mut());
            if stream.is_null() {
                rc = -1;
            } else {
                shared.stream.store(stream, Ordering::Release);
                stage = "pw_stream_add_listener";
                rc = (lib.stream_add_listener)(
                    stream,
                    hook.as_mut() as *mut HookStorage as *mut c_void,
                    &EVENTS,
                    data,
                );
                if rc == 0 {
                    stage = "pw_stream_connect";
                    rc = (lib.stream_connect)(
                        stream,
                        PW_DIRECTION_INPUT,
                        node_id,
                        flags,
                        params.as_ptr(),
                        1,
                    );
                }
            }
            (lib.thread_loop_unlock)(thread_loop);
        }

        if stream.is_null() || rc < 0 {
            // SAFETY: the loop was never started, so nothing is dispatching
            // callbacks; every handle passed is live and this call's own.
            unsafe { release(lib, thread_loop, context, stream, false) };
            return Err(format!(
                "{stage} failed for the portal's screen node {node_id}: {rc}"
            ));
        }

        // SAFETY: the loop, context and stream are all live and connected.
        let started = unsafe { (lib.thread_loop_start)(thread_loop) };
        if started < 0 {
            // SAFETY: the same handles as above; start failed, so the loop is
            // not running and teardown needs no `pw_thread_loop_stop`.
            unsafe { release(lib, thread_loop, context, stream, false) };
            return Err(format!("pw_thread_loop_start failed: {started}"));
        }

        // The stream is ours from here: `is_open` reports it the way the camera
        // and the Windows capture session do, so the caller does not read the
        // async CONNECTING -> STREAMING window as a closed device. A later
        // STREAM_STATE_ERROR/UNCONNECTED clears it.
        shared.open.store(true, Ordering::Release);
        Ok(Self {
            lib: Some(lib),
            thread_loop,
            context,
            stream,
            shared,
            _hook: hook,
            fallback: (fallback_w, fallback_h),
            _pod: pod,
            loop_started: true,
        })
    }

    /// Whether the PipeWire client library loads and reports >= 0.3.
    ///
    /// No daemon-socket probe, unlike the camera's: a portal stream's connection
    /// is the FD the portal hands over, not `$PIPEWIRE_REMOTE`, so the socket
    /// the camera looks for says nothing about whether a share can open.
    pub fn available() -> bool {
        let Some(lib) = get_lib() else { return false };
        // SAFETY: `pw_get_library_version` returns a pointer to a static string
        // owned by the library, which outlives this call (never `dlclose`d).
        let v = unsafe { (lib.library_version)() };
        if v.is_null() {
            return false;
        }
        // SAFETY: the pointer is the library's own NUL-terminated version string.
        let version = unsafe { CStr::from_ptr(v) }.to_string_lossy();
        version_at_least_0_3(&version)
    }
}

impl Capture for PipeWireScreen {
    fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
        // The stream is pushed by the loop thread; this side only takes the most
        // recent frame, the way the trait asks a pull source to behave. A stream
        // that stopped (the compositor's own "Stop sharing") answers `None` even
        // if one last frame is still in the slot.
        if !self.is_open() {
            return None;
        }
        self.shared
            .frame
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    fn dimensions(&self) -> (u32, u32) {
        // Before a target is set this is the negotiated (or fallback) size, which
        // is what the caller fits into its box; afterwards it is the size frames
        // come back at, which is what the caller compares a frame against.
        if let Some(size) = target_size(&self.shared) {
            return size;
        }
        match self.shared.format.lock().ok().and_then(|f| *f) {
            Some(f) => (f.width, f.height),
            None => self.fallback,
        }
    }

    fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Acquire) && !self.shared.stop.load(Ordering::Acquire)
    }

    fn set_target_size(&mut self, width: u32, height: u32) {
        // Packed into one atomic so the stream thread reads the pair together.
        let packed = (u64::from(width) << 32) | u64::from(height);
        self.shared.target.store(packed, Ordering::Release);
    }
}

impl Drop for PipeWireScreen {
    fn drop(&mut self) {
        // Flip both flags before taking the loop lock: a `process` callback that
        // has not started yet returns without converting or dequeuing, so the
        // wait for the lock is at most the conversion already in flight. What
        // follows is the library's own bounded shutdown — stop the stream, join
        // the loop, destroy the context — none of which waits on the compositor
        // for a frame, so the whole teardown is well inside the 500 ms a share
        // stop allows.
        self.shared.stop.store(true, Ordering::Release);
        self.shared.open.store(false, Ordering::Release);
        if let Some(lib) = self.lib.take() {
            // SAFETY: every handle was created through this `lib` and is still
            // live; `take` makes a second call a no-op. `loop_started` keeps
            // `pw_thread_loop_stop` off a loop that never started.
            unsafe {
                release(
                    lib,
                    self.thread_loop,
                    self.context,
                    self.stream,
                    self.loop_started,
                );
            }
            // Idempotence: with the handles cleared, a later call would find
            // nulls and touch nothing.
            self.thread_loop = std::ptr::null_mut();
            self.context = std::ptr::null_mut();
            self.stream = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
impl PipeWireScreen {
    /// A source with no stream, for the paths that must work on a host with no
    /// PipeWire daemon: `frame` is `None`, `dimensions` is the fallback, and
    /// `Drop` takes the null guards instead of calling into a handle.
    fn closed_for_test(width: u32, height: u32) -> Self {
        Self {
            lib: None,
            thread_loop: std::ptr::null_mut(),
            context: std::ptr::null_mut(),
            stream: std::ptr::null_mut(),
            shared: Box::new(Shared::new()),
            _hook: Box::new(HookStorage {
                _opaque: [0u8; HOOK_BYTES],
            }),
            fallback: (width, height),
            _pod: Vec::new(),
            loop_started: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The named property's value pod (header included), or `None` if the object
    /// pod does not carry it. Walks by each property's own size, like the parser.
    fn find_property(pod: &[u8], key: u32) -> Option<&[u8]> {
        let total = 8 + u32_at(pod, 0)? as usize;
        let mut off = 16;
        while off + 16 <= total {
            let k = u32_at(pod, off)?;
            let value_size = u32_at(pod, off + 8)? as usize;
            let end = off + 16 + value_size;
            if k == key {
                return pod.get(off + 8..end);
            }
            off = end;
        }
        None
    }

    /// The probe answers a bool and never panics on a host without PipeWire.
    #[test]
    fn probing_without_pipewire_is_false_not_a_panic() {
        let _: bool = PipeWireScreen::available();
    }

    /// The four requested layouts map to their byte order; anything else — an
    /// `I420` (2) a server pinned instead — is refused rather than misread.
    #[test]
    fn the_published_layouts_map_to_a_pixel_order_and_nothing_else_does() {
        assert!(matches!(
            order_for_format(SPA_VIDEO_FORMAT_BGRx),
            Some(PixelOrder::Bgr)
        ));
        assert!(matches!(
            order_for_format(SPA_VIDEO_FORMAT_BGRA),
            Some(PixelOrder::Bgr)
        ));
        assert!(matches!(
            order_for_format(SPA_VIDEO_FORMAT_RGBx),
            Some(PixelOrder::Rgb)
        ));
        assert!(matches!(
            order_for_format(SPA_VIDEO_FORMAT_RGBA),
            Some(PixelOrder::Rgb)
        ));
        assert!(order_for_format(2).is_none(), "I420 is not a packed format");
        assert!(order_for_format(0).is_none());
    }

    /// The version gate accepts the 0.3 line and refuses older ones.
    #[test]
    fn only_the_0_3_line_and_newer_is_accepted() {
        assert!(version_at_least_0_3("0.3.85"));
        assert!(version_at_least_0_3("0.3.0"));
        assert!(version_at_least_0_3("0.4.0"));
        assert!(!version_at_least_0_3("0.2.9"));
        assert!(!version_at_least_0_3(""));
    }

    /// The EnumFormat pod opens with the format object's type and id, then the
    /// media type as its first property, so the server can read it directly.
    #[test]
    fn the_enum_format_pod_declares_video_raw_first() {
        let pod = screen_format_pod(1920, 1080);
        assert_eq!(u32_at(&pod, 4), Some(SPA_TYPE_Object));
        assert_eq!(u32_at(&pod, 8), Some(SPA_TYPE_OBJECT_Format));
        assert_eq!(u32_at(&pod, 12), Some(SPA_PARAM_EnumFormat));
        // First property: SPA_FORMAT_mediaType, flags 0, then an Id pod for video.
        assert_eq!(u32_at(&pod, 16), Some(SPA_FORMAT_mediaType));
        assert_eq!(u32_at(&pod, 20), Some(0));
        assert_eq!(value_id(&pod[24..]), Some(SPA_MEDIA_TYPE_video));
    }

    /// The format choice lists the desktop layouts in preference order, `BGRx`
    /// first, and its child header names an `Id` (a choice of format ids).
    #[test]
    fn the_format_choice_prefers_the_desktop_layouts_in_order() {
        let pod = screen_format_pod(1920, 1080);
        let fmt = find_property(&pod, SPA_FORMAT_VIDEO_format).expect("a format property");
        assert_eq!(u32_at(fmt, 4), Some(SPA_TYPE_Choice));
        assert_eq!(u32_at(fmt, 8), Some(SPA_CHOICE_Enum));
        assert_eq!(u32_at(fmt, 12), Some(0)); // choice flags
        assert_eq!(u32_at(fmt, 16), Some(4)); // child.size (one Id)
        assert_eq!(u32_at(fmt, 20), Some(SPA_TYPE_Id)); // child.type
        assert_eq!(u32_at(fmt, 24), Some(SPA_VIDEO_FORMAT_BGRx));
        assert_eq!(u32_at(fmt, 28), Some(SPA_VIDEO_FORMAT_BGRA));
        assert_eq!(u32_at(fmt, 32), Some(SPA_VIDEO_FORMAT_RGBx));
        assert_eq!(u32_at(fmt, 36), Some(SPA_VIDEO_FORMAT_RGBA));
    }

    /// The pod reads back through the same parser the `param_changed` callback
    /// uses, defaulting to the fallback size and `BGRx`.
    #[test]
    fn the_enum_pod_round_trips_to_its_default_size_and_format() {
        let pod = screen_format_pod(2560, 1440);
        let got = parse_format(&pod).expect("the enum pod parses");
        assert_eq!(
            (got.width, got.height, got.format),
            (2560, 1440, SPA_VIDEO_FORMAT_BGRx)
        );

        let size = find_property(&pod, SPA_FORMAT_VIDEO_size).expect("a size property");
        assert_eq!(u32_at(size, 4), Some(SPA_TYPE_Choice));
        assert_eq!(u32_at(size, 8), Some(SPA_CHOICE_Range));
        assert_eq!(u32_at(size, 20), Some(SPA_TYPE_Rectangle)); // child.type
        assert_eq!(u32_at(size, 24), Some(2560)); // default width
        assert_eq!(u32_at(size, 28), Some(1440)); // default height
    }

    /// A *configured* format pod — what the server sends in `param_changed` —
    /// parses its fixed size and layout.
    #[test]
    fn a_configured_format_pod_parses_its_size_and_layout() {
        let mut body = Vec::new();
        body.extend_from_slice(&SPA_TYPE_OBJECT_Format.to_le_bytes());
        body.extend_from_slice(&SPA_PARAM_Format.to_le_bytes());
        body.extend_from_slice(&prop(
            SPA_FORMAT_VIDEO_format,
            id_pod(SPA_VIDEO_FORMAT_RGBA),
        ));
        body.extend_from_slice(&prop(SPA_FORMAT_VIDEO_size, rect_pod(3440, 1440)));
        let pod = pod(SPA_TYPE_Object, &body);
        let got = parse_format(&pod).expect("a configured format parses");
        assert_eq!(
            (got.width, got.height, got.format),
            (3440, 1440, SPA_VIDEO_FORMAT_RGBA)
        );
        assert!(matches!(
            order_for_format(got.format),
            Some(PixelOrder::Rgb)
        ));
    }

    /// A source with no stream is closed, never frames, and reports the fallback
    /// size — the contract a caller sees for a share that has gone away.
    #[test]
    fn a_closed_source_reports_the_fallback_size_and_no_frame() {
        let mut screen = PipeWireScreen::closed_for_test(1920, 1080);
        assert!(
            !screen.is_open(),
            "a source with no stream must report closed"
        );
        assert_eq!(screen.dimensions(), (1920, 1080));
        assert!(screen.frame(Duration::ZERO).is_none());
        assert!(screen.frame(Duration::from_millis(40)).is_none());
    }

    /// A target is the size frames are produced at, so `dimensions` reports it
    /// once it is set, exactly as the Windows leaf does.
    #[test]
    fn a_target_wins_over_the_fallback_size_once_it_is_set() {
        let mut screen = PipeWireScreen::closed_for_test(1920, 1080);
        screen.set_target_size(1280, 720);
        assert_eq!(screen.dimensions(), (1280, 720));
    }

    /// Dropping a partially-open source takes the null guards: no library, no
    /// loop, no context, no stream — and nothing to call them on.
    #[test]
    fn a_partially_open_source_tears_down_without_touching_a_null_handle() {
        let screen = PipeWireScreen::closed_for_test(640, 360);
        drop(screen);
    }
}
