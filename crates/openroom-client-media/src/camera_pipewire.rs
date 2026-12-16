//! The Linux camera on PipeWire, reached through `dlopen` and nothing else.
//!
//! PipeWire is the preferred Linux camera transport because it is the layer that
//! already owns the device: on a Wayland/PipeWire desktop the session manager's
//! `v4l2`/`libcamera` monitor may hold `/dev/video*` exclusively, and a direct
//! V4L2 open then fails with `EBUSY`. Talking to PipeWire is the way to a camera
//! such a desktop will actually hand out.
//!
//! # Why `dlopen`, and not a link
//!
//! A link-time binding (`#[link(name = "pipewire-0.3")]`) needs
//! `libpipewire-0.3-dev` to be present when the crate is *compiled*, and this
//! workspace has no sudo (`docs/system-changes.md`) — the same constraint that
//! pushed the V4L2 adapter to a hand-written UAPI binding instead of the
//! `v4l`/`nokhwa` crates. A `dlopen` binding needs no dev package: it resolves
//! the client library at run time and degrades to V4L2 when the library or the
//! daemon is absent, so a host without PipeWire is simply unaffected. This adds
//! **no crate** (it reuses `libc`) and therefore leaves `cargo deny`/`cargo
//! audit` unchanged.
//!
//! # What this does, and what it does not
//!
//! It exposes [`available`], a run-time probe of the client library, its version
//! and the daemon socket; [`enumerate`], the machine's cameras for the picker;
//! and [`open_selected`], which opens a camera as a [`Capture`]. Capture uses the
//! "simple" stream API (`pw_stream_new_simple`), which manages the core and the
//! remote for us, on a `pw_thread_loop` of its own; the `process` event copies
//! one dequeued buffer into an I420 [`YuvFrame`]. The requested format is a
//! `SPA_PARAM_EnumFormat` object asking for `I420` or `NV12`, both of which the
//! shared conversions in [`crate::camera`] already turn into I420 with a stride.
//!
//! It does **not** enumerate or target a *specific* PipeWire node. PipeWire's
//! node registry is reached through `pw_core_get_registry`, which its header
//! defines `static inline` — there is no exported symbol to resolve with
//! `dlsym`, and no `libpipewire-0.3-dev` header on this host to compile the
//! client's `spa_interface` method dispatch against. So the picker's list is the
//! kernel capture nodes ([`crate::camera_v4l::enumerate`]) — the very nodes the
//! PipeWire monitor exposes — and a `Specific(id)` pick is opened through V4L2,
//! while only the system-default camera rides PipeWire. That asymmetry is
//! deliberate and honest: it is the shape the exported ABI supports.
//!
//! # Layouts
//!
//! Every struct here is a field-for-field mirror of the published PipeWire 0.3
//! ABI (`src/pipewire/stream.h`, `spa/include/spa/buffer/buffer.h`,
//! `spa/include/spa/pod/pod.h`, `spa/include/spa/param/*`, fetched 2026-12-08).
//! Unlike the V4L2 adapter, these layouts are **not** asserted against a local
//! header, because there is none to assert against. The stream-events block is
//! filled at `PW_VERSION_STREAM_EVENTS` and every field the library reads sits
//! before [`PW_VERSION_STREAM_EVENTS`]'s end, so a library older than the struct
//! reads only fields this file set.
//!
//! **UNVERIFIED.** This venue has no PipeWire daemon and no camera, so nothing in
//! this file has been executed; it is compile-checked (`--features
//! camera-pipewire`, no dev package) and its pure parts are tested. Opening a
//! real camera is a manual step on the operator's list
//! (`docs/desktop-manual-checklist.md`). Any failure here falls back to V4L2, so
//! the product still opens a camera.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::capture::{Capture, Switchable};
use crate::frame::YuvFrame;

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

    pub const SPA_VIDEO_FORMAT_I420: u32 = 2;
    pub const SPA_VIDEO_FORMAT_NV12: u32 = 23;

    pub const SPA_CHOICE_Range: u32 = 1;
    pub const SPA_CHOICE_Enum: u32 = 3;

    pub const PW_DIRECTION_INPUT: c_int = 0;
    pub const PW_ID_ANY: u32 = 0xffff_ffff;
    pub const PW_STREAM_FLAG_AUTOCONNECT: c_int = 1 << 0;
    pub const PW_STREAM_FLAG_MAP_BUFFERS: c_int = 1 << 2;
    pub const PW_STREAM_STATE_STREAMING: c_int = 3;
    pub const PW_STREAM_STATE_ERROR: c_int = -1;
    pub const PW_STREAM_STATE_UNCONNECTED: c_int = 0;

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
type PwStreamNewSimpleFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *mut c_void,
    *const PwStreamEvents,
    *mut c_void,
) -> *mut c_void;
type PwStreamConnectFn =
    unsafe extern "C" fn(*mut c_void, c_int, u32, c_int, *const *const SpaPod, u32) -> c_int;
type PwStreamDisconnectFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type PwStreamDestroyFn = unsafe extern "C" fn(*mut c_void);
type PwStreamDequeueFn = unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer;
type PwStreamQueueFn = unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int;
type PwStreamSetActiveFn = unsafe extern "C" fn(*mut c_void, bool) -> c_int;
// `pw_properties_new` is variadic: (key, value, ...) pairs terminated by NULL.
type PwPropertiesNewFn = unsafe extern "C" fn(*const c_char, ...) -> *mut c_void;
type PwPropertiesSetFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int;
type PwPropertiesFreeFn = unsafe extern "C" fn(*mut c_void);

/// The client library, loaded once and kept for the process's life.
///
/// `handle` is a `void*` kept as `usize` so the whole struct stays trivially
/// `Send + Sync` and lives in a `OnceLock` without an `unsafe impl`. The handle
/// is never `dlclose`d: `pw_init` has process-global state, so a later camera must
/// not find a torn-down library. The leak is one `dlopen` refcount for the life
/// of the process, which is the intended lifetime here.
#[allow(dead_code)] // properties_free is resolved for completeness; the keep-alive ownership policy in make_stream_properties deliberately never calls it yet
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
    stream_new_simple: PwStreamNewSimpleFn,
    stream_connect: PwStreamConnectFn,
    stream_disconnect: PwStreamDisconnectFn,
    stream_destroy: PwStreamDestroyFn,
    stream_dequeue: PwStreamDequeueFn,
    stream_queue: PwStreamQueueFn,
    stream_set_active: PwStreamSetActiveFn,
    // Optional: resolved without requiring them, so a library lacking the
    // properties API still opens a stream with null properties as before.
    properties_new: Option<PwPropertiesNewFn>,
    properties_set: Option<PwPropertiesSetFn>,
    properties_free: Option<PwPropertiesFreeFn>,
}

/// Resolve one symbol to a function pointer, or `None` if the library lacks it.
unsafe fn sym<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    let p = unsafe { libc::dlsym(handle, c.as_ptr()) };
    if p.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }
}

impl Lib {
    unsafe fn from_handle(handle: *mut c_void) -> Option<Self> {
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
                stream_new_simple: sym(handle, "pw_stream_new_simple")?,
                stream_connect: sym(handle, "pw_stream_connect")?,
                stream_disconnect: sym(handle, "pw_stream_disconnect")?,
                stream_destroy: sym(handle, "pw_stream_destroy")?,
                stream_dequeue: sym(handle, "pw_stream_dequeue_buffer")?,
                stream_queue: sym(handle, "pw_stream_queue_buffer")?,
                stream_set_active: sym(handle, "pw_stream_set_active")?,
                properties_new: sym(handle, "pw_properties_new"),
                properties_set: sym(handle, "pw_properties_set"),
                properties_free: sym(handle, "pw_properties_free"),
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
            let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if h.is_null() {
                continue;
            }
            match unsafe { Lib::from_handle(h) } {
                Some(lib) => return Some(lib),
                None => {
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

/// Whether the PipeWire daemon's socket is present for the configured remote.
///
/// Mirrors the native-protocol client's lookup
/// (`module-protocol-native/local-socket.c`): the remote is `$PIPEWIRE_REMOTE`
/// (default `pipewire-0`); a remote that starts with `/` is used as an absolute
/// socket path, while any other name is resolved under the runtime dir chain
/// (`$PIPEWIRE_RUNTIME_DIR`, else `$XDG_RUNTIME_DIR`, else `$USERPROFILE`), then
/// the conventional `/run/user/<uid>`, then the system dir `/run/pipewire`.
fn daemon_socket_present() -> bool {
    let name = std::env::var("PIPEWIRE_REMOTE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "pipewire-0".to_string());
    if name.starts_with('/') {
        return std::path::Path::new(&name).exists();
    }
    let mut dirs: Vec<String> = Vec::new();
    if let Some(dir) = std::env::var("PIPEWIRE_RUNTIME_DIR")
        .ok()
        .or_else(|| std::env::var("XDG_RUNTIME_DIR").ok())
        .or_else(|| std::env::var("USERPROFILE").ok())
    {
        dirs.push(dir);
    }
    dirs.push(format!("/run/user/{}", unsafe { libc::getuid() }));
    dirs.push("/run/pipewire".to_string());
    dirs.iter()
        .any(|dir| std::path::Path::new(dir).join(&name).exists())
}

/// Whether the PipeWire client library and daemon look usable right now.
///
/// Pure of device state: it looks only at the library, its version and the
/// daemon socket, so it is cheap enough for the picker's probe and touches no
/// camera.
pub fn available() -> bool {
    let Some(lib) = get_lib() else { return false };
    let v = unsafe { (lib.library_version)() };
    if v.is_null() {
        return false;
    }
    let version = unsafe { CStr::from_ptr(v) }.to_string_lossy();
    version_at_least_0_3(&version) && daemon_socket_present()
}

/// The machine's cameras for the picker, as `(id, label, is_default)` rows.
///
/// These are the kernel capture nodes — the devices the PipeWire monitor itself
/// exposes — because a PipeWire node list needs the registry ABI this build does
/// not bind (see the module note). The ids are `/dev/videoN`, which a
/// [`crate::camera_backend::open_selected`] pick can be handed straight back:
/// this module's own `open_selected` refuses a specific id, and the orchestrator
/// catches that refusal and serves the node through V4L2.
pub fn enumerate() -> Vec<(String, String, bool)> {
    crate::camera_v4l::enumerate()
}

/// Open the camera `sel` names: the PipeWire default camera, or a specific
/// kernel node through V4L2.
///
/// A specific pick is refused here and served by the caller's V4L2 fallback,
/// because targeting one PipeWire node needs the registry ABI this build does
/// not bind; the refusal is a sentence, not a panic, so the fallback is a
/// one-line recovery. The default camera is opened on PipeWire.
pub fn open_selected(id: Option<&str>, width: u32, height: u32) -> Result<PipeWireCamera, String> {
    if let Some(id) = id {
        return Err(format!(
            "PipeWire opens the default camera here; the selected device {id} is opened through V4L2"
        ));
    }
    PipeWireCamera::open_default(width, height)
}

// -- the format pod -----------------------------------------------------------
//
// A `SPA_PARAM_EnumFormat` parameter is a `spa_pod_object`: a two-word header,
// the object's type and id, then a series of properties. Each property is a key,
// some flags, and a `spa_pod` value whose own body follows its header. The
// builders below emit those bytes directly; the layout is pinned by the tests at
// the bottom of the file.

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

/// A `Rectangle` value pod: two `u32`s. Only the tests build a value pod with
/// a header; the format builder needs the bare body in a choice.
#[cfg(test)]
fn rect_pod(width: u32, height: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(8);
    body.extend_from_slice(&width.to_le_bytes());
    body.extend_from_slice(&height.to_le_bytes());
    pod(SPA_TYPE_Rectangle, &body)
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
    // The child pod describes the value type and one value's body size.
    body.extend_from_slice(&value_size.to_le_bytes());
    body.extend_from_slice(&value_type.to_le_bytes());
    body.extend_from_slice(&value_body);
    for value in rest {
        body.extend_from_slice(value);
    }
    pod(SPA_TYPE_Choice, &body)
}

/// A property record: key, flags (always 0 here), then the value pod, padded to
/// the 8-byte boundary the SPA iterator steps by.
///
/// `spa_pod_prop_next` advances `SPA_ROUND_UP_N(SPA_POD_PROP_SIZE, 8)`
/// (`spa/pod/iter.h`), where `SPA_POD_PROP_SIZE` is this 8-byte key/flags prefix
/// plus the value pod's 8-byte header and its body - so a 4-byte `Id` value makes
/// the record 20 bytes and it must be padded to 24, or the next property starts
/// unaligned and every key after the first is read from the wrong offset.
fn prop(key: u32, value: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + value.len());
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&value);
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    out
}

/// The `SPA_PARAM_EnumFormat` pod asking for raw video, `I420` or `NV12`, around
/// `width`×`height` at 30 fps.
///
/// `I420` is requested first (no CPU conversion), also listed as the first
/// alternative, and `NV12` second (one shared conversion): three entries
/// (default, alt0, alt1) per the SPA choice-enum convention. Both reduce to
/// I420 through [`crate::camera`]. The size is a range
/// with `width`×`height` as the default so the server fixes to it when it can and
/// to its nearest supported mode otherwise, rather than refusing the stream.
fn format_pod(width: u32, height: u32) -> Vec<u8> {
    let fmt = choice_pod(
        SPA_CHOICE_Enum,
        SPA_TYPE_Id,
        SPA_VIDEO_FORMAT_I420.to_le_bytes().to_vec(),
        &[
            SPA_VIDEO_FORMAT_I420.to_le_bytes().to_vec(),
            SPA_VIDEO_FORMAT_NV12.to_le_bytes().to_vec(),
        ],
    );
    let size = choice_pod(
        SPA_CHOICE_Range,
        SPA_TYPE_Rectangle,
        rect_body(width, height),
        &[rect_body(1, 1), rect_body(4096, 4096)],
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

// -- reading the negotiated format --------------------------------------------

/// The size, stride and pixel format the server actually fixed on.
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
/// Walks the property list by each property's own 8-byte-aligned size, so an unknown property
/// (`modifier`, `colorMatrix`, …) is skipped rather than misread.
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
        // `spa_pod_prop_next` steps `SPA_ROUND_UP_N(16 + value.size, 8)`
        // (spa/pod/iter.h): an unaligned `Id` value makes the record 20 bytes
        // and the next key would otherwise land mid-property.
        off = off
            .checked_add(16)?
            .checked_add(value_size)?
            .next_multiple_of(8);
    }
    Some(Negotiated {
        width: width?,
        height: height?,
        format: format?,
    })
}

// -- the stream ---------------------------------------------------------------

/// What the event callbacks and the pull half share.
struct Shared {
    /// The stream, published after `pw_stream_new_simple`; the callbacks read it
    /// and skip while it is null (before connect, and after teardown).
    stream: AtomicPtr<c_void>,
    /// The negotiated format, set from `param_changed`.
    format: Mutex<Option<Negotiated>>,
    /// The latest converted frame, taken by [`Capture::frame`].
    frame: Mutex<Option<YuvFrame>>,
    /// Whether the stream is currently delivering frames.
    open: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            stream: AtomicPtr::new(std::ptr::null_mut()),
            format: Mutex::new(None),
            frame: Mutex::new(None),
            open: AtomicBool::new(false),
        }
    }
}

/// Reclaim the Arc<Shared> clone leaked into the C userdata pointer by
/// Arc::into_raw in open_default.
///
/// SAFETY (caller): must be called exactly once per into_raw, and only
/// after the thread loop has been stopped and destroyed and the stream
/// destroyed, so no callback can still borrow the Shared. The success
/// path calls it from Drop; the open error paths call it after their
/// loop teardown, never before.
unsafe fn reclaim_shared(data: *mut c_void) {
    if !data.is_null() {
        // SAFETY: paired with the into_raw above per the caller contract.
        drop(unsafe { Arc::from_raw(data as *const Shared) });
    }
}

/// Create the stream properties (media type/category/role), or null when the
/// properties symbols are unavailable (the pre-existing null-properties
/// behaviour, which pw_stream_new_simple accepts).
///
/// Ownership after a successful call is deliberately not resolved here:
/// whether pw_stream_new_simple copies the properties or takes ownership
/// of them is not certain from the headers available in this build, so the
/// caller keeps the pointer alive in the camera struct and never frees it
/// (freeing after a stream-side destroy would double-free if ownership was
/// transferred; not freeing leaks one small object if it was copied). That
/// leak-safe choice is the documented policy for this pointer.
fn make_stream_properties(lib: &Lib) -> *mut c_void {
    let (Some(new_fn), Some(set_fn)) = (lib.properties_new, lib.properties_set) else {
        return std::ptr::null_mut();
    };
    // SAFETY: pw_properties_new takes (key, value) vararg pairs terminated
    // by NULL; an immediately-null pair creates an empty property set.
    let props = unsafe { new_fn(std::ptr::null(), std::ptr::null::<c_char>()) };
    if props.is_null() {
        return props;
    }
    for (key, value) in [
        (c"media.type".as_ptr(), c"Video".as_ptr()),
        (c"media.category".as_ptr(), c"Capture".as_ptr()),
        (c"media.role".as_ptr(), c"Camera".as_ptr()),
    ] {
        // SAFETY: props is a live property set owned by this call until it
        // is handed to the stream; the key/value strings are static literals.
        if unsafe { set_fn(props, key, value) } < 0 {
            tracing::warn!("camera_pipewire: pw_properties_set failed for a stream property");
        }
    }
    props
}

/// Copy a strided plane into tight rows of dst, or None when any row
/// would read past src (checked per row, so a final row short of full
/// padding is still accepted when its samples fit).
fn copy_plane_rows(
    dst: &mut [u8],
    src: &[u8],
    dst_width: usize,
    rows: usize,
    src_stride: usize,
) -> Option<()> {
    if dst_width == 0 || src_stride < dst_width || dst.len() < dst_width.checked_mul(rows)? {
        return None;
    }
    for row in 0..rows {
        let start = row.checked_mul(src_stride)?;
        let end = start.checked_add(dst_width)?;
        if end > src.len() {
            return None;
        }
        dst[row * dst_width..(row + 1) * dst_width].copy_from_slice(&src[start..end]);
    }
    Some(())
}

/// Build an I420 frame from three separately described planes (PipeWire
/// n_datas >= 3), each with its own stride. Pure over byte slices so it is
/// testable without a daemon; None on odd geometry or a short plane.
#[allow(clippy::too_many_arguments)]
fn i420_from_planes(
    y: &[u8],
    u: &[u8],
    v: &[u8],
    width: u32,
    height: u32,
    y_stride: u32,
    u_stride: u32,
    v_stride: u32,
) -> Option<YuvFrame> {
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w / 2, h / 2);
    let mut frame = YuvFrame::pooled(width, height);
    copy_plane_rows(&mut frame.y, y, w, h, y_stride as usize)?;
    copy_plane_rows(&mut frame.u, u, cw, ch, u_stride as usize)?;
    copy_plane_rows(&mut frame.v, v, cw, ch, v_stride as usize)?;
    Some(frame)
}

/// Build an I420 frame from separate luma and interleaved-UV planes
/// (PipeWire NV12 with n_datas >= 2), each with its own stride.
fn nv12_from_planes(
    y: &[u8],
    uv: &[u8],
    width: u32,
    height: u32,
    y_stride: u32,
    uv_stride: u32,
) -> Option<YuvFrame> {
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w / 2, h / 2);
    let uv_stride = uv_stride as usize;
    if uv_stride < w {
        return None;
    }
    let mut frame = YuvFrame::pooled(width, height);
    copy_plane_rows(&mut frame.y, y, w, h, y_stride as usize)?;
    for row in 0..ch {
        let start = row.checked_mul(uv_stride)?;
        let end = start.checked_add(w)?;
        if end > uv.len() {
            return None;
        }
        let src_row = &uv[start..end];
        for pair in 0..cw {
            frame.u[row * cw + pair] = src_row[pair * 2];
            frame.v[row * cw + pair] = src_row[pair * 2 + 1];
        }
    }
    Some(frame)
}

/// One plane of a dequeued buffer as a bounded slice plus its stride.
///
/// SAFETY (caller): datas must point to at least index + 1 valid SpaData
/// entries for as long as the returned slice is used (in on_process that
/// is until the buffer is queued back), and each entry's data/chunk must
/// follow the SPA contract the existing single-plane path already relied
/// on. The offset-modulo-maxsize and size-clamp guards are the same ones
/// that path used, applied per plane here.
unsafe fn plane_slice<'a>(
    datas: *const SpaData,
    index: usize,
    fallback_stride: u32,
) -> Option<(&'a [u8], u32)> {
    if datas.is_null() {
        return None;
    }
    let plane = unsafe { &*datas.add(index) };
    let chunk = plane.chunk;
    if chunk.is_null() || plane.data.is_null() || plane.maxsize == 0 {
        return None;
    }
    let max = plane.maxsize as usize;
    let offset = (unsafe { (*chunk).offset } as usize) % max;
    let len = (unsafe { (*chunk).size } as usize).min(max - offset);
    let stride_raw = unsafe { (*chunk).stride };
    let stride = if stride_raw > 0 {
        stride_raw as u32
    } else {
        fallback_stride
    };
    let bytes = unsafe { std::slice::from_raw_parts((plane.data as *const u8).add(offset), len) };
    Some((bytes, stride))
}

/// Convert one contiguous dequeued buffer into an I420 frame, or None if
/// the format is one this build does not read or the buffer is short.
fn convert(format: u32, bytes: &[u8], width: u32, height: u32, stride: u32) -> Option<YuvFrame> {
    match format {
        SPA_VIDEO_FORMAT_I420 => crate::camera::planar_yuv420_to_i420(bytes, width, height, stride),
        SPA_VIDEO_FORMAT_NV12 => crate::camera::nv12_to_i420(bytes, width, height, stride),
        _ => None,
    }
}

unsafe extern "C" fn on_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    _error: *const c_char,
) {
    if data.is_null() {
        return;
    }
    let shared = unsafe { &*(data as *const Shared) };
    match state {
        PW_STREAM_STATE_STREAMING => {
            shared.open.store(true, Ordering::Release);
        }
        PW_STREAM_STATE_ERROR | PW_STREAM_STATE_UNCONNECTED => {
            shared.open.store(false, Ordering::Release);
        }
        _ => {}
    }
}

unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    if data.is_null() || param.is_null() || id != SPA_PARAM_Format {
        return;
    }
    let size = unsafe { (*param).size } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(param as *const u8, 8 + size) };
    if let Some(format) = parse_format(bytes) {
        let shared = unsafe { &*(data as *const Shared) };
        if let Ok(mut slot) = shared.format.lock() {
            *slot = Some(format);
        }
    }
}

unsafe extern "C" fn on_process(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    let shared = unsafe { &*(data as *const Shared) };
    let stream = shared.stream.load(Ordering::Acquire);
    if stream.is_null() {
        return;
    }
    let Some(lib) = get_lib() else { return };
    let buffer = unsafe { (lib.stream_dequeue)(stream) };
    if buffer.is_null() {
        return;
    }
    // Convert before queueing the buffer back: the slices borrow the
    // dequeued buffer, and the pooled frame copies out of them. A plane
    // whose chunk is null or out of bounds skips the frame (no panic);
    // the buffer is still queued back below.
    let mut frame: Option<YuvFrame> = None;
    if let Some(format) = shared.format.lock().ok().and_then(|f| *f) {
        let spa_buffer = unsafe { (*buffer).buffer };
        if !spa_buffer.is_null() {
            let n_datas = unsafe { (*spa_buffer).n_datas };
            let datas = unsafe { (*spa_buffer).datas };
            if !datas.is_null() {
                // SAFETY: datas holds n_datas entries while this buffer is
                // dequeued (until the queue call below), which is the
                // caller contract of plane_slice for every index used.
                if format.format == SPA_VIDEO_FORMAT_I420 && n_datas >= 3 {
                    let y = unsafe { plane_slice(datas, 0, format.width) };
                    let u = unsafe { plane_slice(datas, 1, format.width / 2) };
                    let v = unsafe { plane_slice(datas, 2, format.width / 2) };
                    if let (Some((y, ys)), Some((u, us)), Some((v, vs))) = (y, u, v) {
                        frame = i420_from_planes(y, u, v, format.width, format.height, ys, us, vs);
                    }
                } else if format.format == SPA_VIDEO_FORMAT_NV12 && n_datas >= 2 {
                    let y = unsafe { plane_slice(datas, 0, format.width) };
                    let uv = unsafe { plane_slice(datas, 1, format.width) };
                    if let (Some((y, ys)), Some((uv, uvs))) = (y, uv) {
                        frame = nv12_from_planes(y, uv, format.width, format.height, ys, uvs);
                    }
                } else if n_datas >= 1
                    && let Some((bytes, stride)) = unsafe { plane_slice(datas, 0, format.width) }
                {
                    frame = convert(format.format, bytes, format.width, format.height, stride);
                }
            }
        }
    }
    if let Some(frame) = frame
        && let Ok(mut slot) = shared.frame.lock()
    {
        *slot = Some(frame);
    }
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

/// A Linux camera open on a PipeWire stream.
pub struct PipeWireCamera {
    lib: &'static Lib,
    thread_loop: *mut c_void,
    stream: *mut c_void,
    shared: Arc<Shared>,
    width: u32,
    height: u32,
    /// The format pod, kept alive while the stream is connected.
    _pod: Vec<u8>,
    /// Stream properties handed to pw_stream_new_simple, kept alive (and
    /// deliberately never freed: see make_stream_properties for the
    /// ownership uncertainty this avoids double-freeing on).
    _stream_properties: *mut c_void,
    enabled: bool,
}

impl PipeWireCamera {
    fn open_default(width: u32, height: u32) -> Result<Self, String> {
        let Some(lib) = get_lib() else {
            return Err("libpipewire-0.3 is not loaded".into());
        };
        // `pw_init` has process-global state and is safe to call more than once.
        unsafe { (lib.pw_init)(std::ptr::null_mut(), std::ptr::null_mut()) };

        let name = CString::new("openroom-desktop-camera").map_err(|e| e.to_string())?;
        let thread_loop = unsafe { (lib.thread_loop_new)(name.as_ptr(), std::ptr::null()) };
        if thread_loop.is_null() {
            return Err("pw_thread_loop_new failed".into());
        }
        if unsafe { (lib.thread_loop_start)(thread_loop) } < 0 {
            unsafe { (lib.thread_loop_destroy)(thread_loop) };
            return Err("pw_thread_loop_start failed".into());
        }

        let shared = Arc::new(Shared::new());
        // The clone leaked into the C userdata is reclaimed exactly once:
        // by Drop after the loop is stopped and destroyed, or by the open
        // error paths below after their loop teardown (reclaim_shared).
        let data = Arc::into_raw(Arc::clone(&shared)) as *mut c_void;
        let loop_ = unsafe { (lib.thread_loop_get_loop)(thread_loop) };
        // `pw_stream_new_simple` (it builds the context and connects the core)
        // and `pw_stream_connect` both touch objects owned by the loop, and the
        // loop already runs on its own thread, so both are made under the loop
        // lock. The lock is recursive, and it is released before the failure
        // paths below call `pw_thread_loop_stop` (which must be lock-free).
        let properties = make_stream_properties(lib);
        let stream = unsafe {
            (lib.thread_loop_lock)(thread_loop);
            let stream = (lib.stream_new_simple)(loop_, name.as_ptr(), properties, &EVENTS, data);
            if !stream.is_null() {
                shared.stream.store(stream, Ordering::Release);
            }
            (lib.thread_loop_unlock)(thread_loop);
            stream
        };
        if stream.is_null() {
            unsafe {
                (lib.thread_loop_stop)(thread_loop);
                (lib.thread_loop_destroy)(thread_loop);
                // No callback can borrow Shared now (loop stopped and
                // destroyed, no stream was created): reclaim the into_raw
                // clone exactly once. The properties pointer is not freed
                // (see make_stream_properties); it leaks on this path.
                reclaim_shared(data);
            }
            return Err("pw_stream_new_simple failed".into());
        }
        let pod = format_pod(width, height);
        let params = [pod.as_ptr() as *const SpaPod];
        let flags = PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS;
        let rc = unsafe {
            (lib.thread_loop_lock)(thread_loop);
            // Mark open BEFORE connect, while holding the loop lock: an
            // ERROR callback delivered immediately after connect must be
            // able to overwrite this with false, never the other way round.
            shared.open.store(true, Ordering::Release);
            let rc = (lib.stream_connect)(
                stream,
                PW_DIRECTION_INPUT,
                PW_ID_ANY,
                flags,
                params.as_ptr(),
                1,
            );
            (lib.thread_loop_unlock)(thread_loop);
            rc
        };
        if rc < 0 {
            unsafe {
                // Same teardown order as `Drop`: take the loop lock so the two
                // stream calls are made in the loop's own context, free the
                // stream under it, then release the lock before `stop` joins.
                (lib.thread_loop_lock)(thread_loop);
                shared.stream.store(std::ptr::null_mut(), Ordering::Release);
                (lib.stream_disconnect)(stream);
                (lib.stream_destroy)(stream);
                (lib.thread_loop_unlock)(thread_loop);
                (lib.thread_loop_stop)(thread_loop);
                (lib.thread_loop_destroy)(thread_loop);
                // Exactly-once reclaim of the into_raw clone (see the
                // stream-null path); properties are not freed here either.
                reclaim_shared(data);
            }
            return Err(format!("pw_stream_connect failed: {rc}"));
        }

        // The stream is ours from here: is_open reports that we hold it, the
        // way the V4L2 and MF cameras report their open handle, so the
        // supervisor does not read the async CONNECTING -> STREAMING window as
        // a device that closed itself. A later STREAM_STATE_ERROR clears it.
        // (open was already set true before pw_stream_connect, above, so an
        // immediate ERROR callback is never overwritten back to true.)
        Ok(Self {
            lib,
            thread_loop,
            stream,
            shared,
            width,
            height,
            _pod: pod,
            _stream_properties: properties,
            enabled: true,
        })
    }
}

impl Capture for PipeWireCamera {
    fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
        // The stream is pushed by its own thread; this side only takes the most
        // recent frame, the way the trait asks a pull source to behave.
        self.shared
            .frame
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    fn dimensions(&self) -> (u32, u32) {
        match self.shared.format.lock().ok().and_then(|f| *f) {
            Some(f) => (f.width, f.height),
            None => (self.width, self.height),
        }
    }

    fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Acquire)
    }
}

impl Switchable for PipeWireCamera {
    fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        // A paused stream releases the device; resuming re-acquires it. Failures
        // surface as a state change the supervisor already understands. The
        // stream belongs to the thread loop, so the call is made with the loop
        // lock held: the loop holds the lock while it dispatches callbacks, and
        // the lock is recursive, so holding it here cannot deadlock.
        let _ = unsafe {
            (self.lib.thread_loop_lock)(self.thread_loop);
            let rc = (self.lib.stream_set_active)(self.stream, enabled);
            (self.lib.thread_loop_unlock)(self.thread_loop);
            rc
        };
    }
}

impl Drop for PipeWireCamera {
    fn drop(&mut self) {
        unsafe {
            // Free the stream with the loop lock held: the lock is what puts
            // `pw_stream_disconnect`/`pw_stream_destroy` in the loop's own
            // context (without it PipeWire warns "called from wrong context"),
            // and because the loop holds the same recursive lock while it
            // dispatches, holding it also guarantees no callback is mid-flight
            // when the stream is freed. `pw_thread_loop_stop` joins the loop
            // thread and must be called *without* the lock, so it comes after
            // the unlock — by then no callback can load the stream pointer again.
            if !self.thread_loop.is_null() {
                (self.lib.thread_loop_lock)(self.thread_loop);
            }
            // Publish the null stream so any callback that somehow still reads
            // it no-ops.
            self.shared
                .stream
                .store(std::ptr::null_mut(), Ordering::Release);
            if !self.stream.is_null() {
                (self.lib.stream_disconnect)(self.stream);
                (self.lib.stream_destroy)(self.stream);
            }
            if !self.thread_loop.is_null() {
                (self.lib.thread_loop_unlock)(self.thread_loop);
                (self.lib.thread_loop_stop)(self.thread_loop);
                (self.lib.thread_loop_destroy)(self.thread_loop);
            }
            self.shared.open.store(false, Ordering::Release);
        }
        // The loop thread has been stopped and destroyed and the stream
        // destroyed, so no callback can borrow Shared: reclaim the clone
        // leaked into the C userdata exactly once here. The Arc field
        // itself drops (and frees) after this body.
        unsafe { reclaim_shared(Arc::as_ptr(&self.shared) as *mut c_void) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `Id` pod is its header then the value, little-endian: the exact bytes a
    /// `spa_pod_id` occupies.
    #[test]
    fn an_id_pod_matches_the_spa_layout() {
        assert_eq!(id_pod(4), vec![4, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
    }

    /// A rectangle carrying 640×360 is a header of type 10 then the two words.
    #[test]
    fn a_rectangle_pod_matches_the_spa_layout() {
        assert_eq!(
            rect_pod(640, 360),
            vec![8, 0, 0, 0, 10, 0, 0, 0, 0x80, 0x02, 0, 0, 0x68, 0x01, 0, 0]
        );
    }

    /// The format pod opens with the format object's type and id, then the media
    /// type as its first property, so the server can read it without guessing.
    #[test]
    fn the_format_pod_declares_video_raw_first() {
        let pod = format_pod(640, 360);
        assert_eq!(u32_at(&pod, 4), Some(SPA_TYPE_Object));
        assert_eq!(u32_at(&pod, 8), Some(SPA_TYPE_OBJECT_Format));
        assert_eq!(u32_at(&pod, 12), Some(SPA_PARAM_EnumFormat));
        // First property: SPA_FORMAT_mediaType, flags 0, then an Id pod for video.
        assert_eq!(u32_at(&pod, 16), Some(SPA_FORMAT_mediaType));
        assert_eq!(u32_at(&pod, 20), Some(0));
        assert_eq!(value_id(&pod[24..]), Some(SPA_MEDIA_TYPE_video));
        // The format property (third property, at offset 64) is a Choice of
        // Ids with THREE entries: default I420, then alt I420, then alt NV12.
        // Choice body at 80: type, flags, child.size, child.type, values.
        assert_eq!(u32_at(&pod, 64), Some(SPA_FORMAT_VIDEO_format));
        assert_eq!(u32_at(&pod, 76), Some(SPA_TYPE_Choice));
        assert_eq!(u32_at(&pod, 80), Some(SPA_CHOICE_Enum));
        assert_eq!(u32_at(&pod, 84), Some(0));
        assert_eq!(u32_at(&pod, 88), Some(4)); // child.size: one Id body
        assert_eq!(u32_at(&pod, 92), Some(SPA_TYPE_Id)); // child.type
        assert_eq!(u32_at(&pod, 96), Some(SPA_VIDEO_FORMAT_I420)); // default
        assert_eq!(u32_at(&pod, 100), Some(SPA_VIDEO_FORMAT_I420)); // alt0
        assert_eq!(u32_at(&pod, 104), Some(SPA_VIDEO_FORMAT_NV12)); // alt1
    }

    /// A parsed `EnumFormat` pod reads back the media that was written.
    #[test]
    fn a_format_pod_round_trips_through_the_parser() {
        // Write a *configured* format pod by hand: the same object, id
        // SPA_PARAM_Format, with a fixed size and format.
        let mut body = Vec::new();
        body.extend_from_slice(&SPA_TYPE_OBJECT_Format.to_le_bytes());
        body.extend_from_slice(&SPA_PARAM_Format.to_le_bytes());
        body.extend_from_slice(&prop(
            SPA_FORMAT_VIDEO_format,
            id_pod(SPA_VIDEO_FORMAT_NV12),
        ));
        body.extend_from_slice(&prop(SPA_FORMAT_VIDEO_size, rect_pod(1280, 720)));
        let pod = pod(SPA_TYPE_Object, &body);
        let got = parse_format(&pod).expect("a configured format parses");
        assert_eq!(
            (got.width, got.height, got.format),
            (1280, 720, SPA_VIDEO_FORMAT_NV12)
        );
        // The builder's own EnumFormat pod also round-trips: its Choice
        // default is I420 at the requested size (the 3-entry layout above).
        let built = parse_format(&format_pod(640, 360)).expect("built format parses");
        assert_eq!(
            (built.width, built.height, built.format),
            (640, 360, SPA_VIDEO_FORMAT_I420)
        );
    }

    /// A real server `SPA_PARAM_Format` for raw `NV12` at 1280x720, hard-coded
    /// from the 8-byte-aligned layout `spa_pod_builder` produces (properties at
    /// offsets 16, 40, 64 and 88). It comes from no builder in this file, so a
    /// walk that does not round a property up to 8 reads no size or pixel
    /// format - the desync the naive stride hides.
    #[rustfmt::skip]
    const REAL_SERVER_FORMAT: [u8; 112] = [
        0x68, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x04, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
        0x17, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x08, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x00, 0x00,
        0x00, 0x05, 0x00, 0x00, 0xd0, 0x02, 0x00, 0x00,
    ];

    #[test]
    fn parse_format_reads_a_real_server_pod() {
        let got = parse_format(&REAL_SERVER_FORMAT).expect("a real format parses");
        assert_eq!(
            (got.width, got.height, got.format),
            (1280, 720, SPA_VIDEO_FORMAT_NV12)
        );
    }

    /// The choice body is `type, flags, child`, the field order of `struct
    /// spa_pod_choice_body`: a server reads the choice type at body offset 0, so
    /// the child header must come after it, not before.
    #[test]
    fn a_choice_pod_puts_type_and_flags_before_the_child() {
        let choice = choice_pod(
            SPA_CHOICE_Range,
            SPA_TYPE_Rectangle,
            rect_body(640, 360),
            &[rect_body(1, 1), rect_body(4096, 4096)],
        );
        assert_eq!(u32_at(&choice, 4), Some(SPA_TYPE_Choice));
        assert_eq!(u32_at(&choice, 8), Some(SPA_CHOICE_Range)); // body.type
        assert_eq!(u32_at(&choice, 12), Some(0)); // body.flags
        assert_eq!(u32_at(&choice, 16), Some(8)); // child.size (one Rectangle)
        assert_eq!(u32_at(&choice, 20), Some(SPA_TYPE_Rectangle)); // child.type
        assert_eq!(u32_at(&choice, 24), Some(640)); // first value
        assert_eq!(u32_at(&choice, 28), Some(360));
        assert_eq!(value_rect(&choice), Some((640, 360)));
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

    /// The probe never panics on a host without PipeWire, and the picker's list
    /// is always a list rather than a crash.
    #[test]
    fn probing_without_pipewire_is_false_not_a_panic() {
        let _ = available();
        let _ = enumerate();
    }

    #[test]
    fn i420_from_planes_copies_each_plane_with_its_own_stride() {
        // 4x2: Y stride 6, U/V planes are 2x1 with stride 3.
        let y = [1u8, 2, 3, 4, 99, 99, 5, 6, 7, 8, 99, 99];
        let u = [10u8, 20, 99];
        let v = [30u8, 40, 99];
        let f = i420_from_planes(&y, &u, &v, 4, 2, 6, 3, 3).expect("i420 planes");
        assert_eq!(f.y, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(f.u, vec![10, 20]);
        assert_eq!(f.v, vec![30, 40]);
        // A short plane and odd geometry are dropped frames, not panics.
        assert!(i420_from_planes(&y, &[10], &v, 4, 2, 6, 3, 3).is_none());
        assert!(i420_from_planes(&y, &u, &v, 3, 2, 6, 3, 3).is_none());
        assert!(i420_from_planes(&y, &u, &v, 4, 2, 3, 3, 3).is_none());
    }

    #[test]
    fn nv12_from_planes_deinterleaves_with_separate_strides() {
        // 4x2: Y stride 6, UV one row of (U,V) pairs at stride 6.
        let y = [1u8, 2, 3, 4, 99, 99, 5, 6, 7, 8, 99, 99];
        let uv = [10u8, 30, 20, 40, 99, 99];
        let f = nv12_from_planes(&y, &uv, 4, 2, 6, 6).expect("nv12 planes");
        assert_eq!(f.y, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(f.u, vec![10, 20]);
        assert_eq!(f.v, vec![30, 40]);
        assert!(nv12_from_planes(&y, &[10, 30], 4, 2, 6, 6).is_none());
        assert!(nv12_from_planes(&y, &uv, 4, 3, 6, 6).is_none());
    }

    /// A specific pick is refused here with a sentence, so the caller falls back
    /// to the V4L2 node that names it.
    #[test]
    fn a_specific_pick_is_refused_for_the_v4l2_fallback() {
        let err = match open_selected(Some("/dev/video2"), 640, 360) {
            Err(e) => e,
            Ok(_) => panic!("a pick must not open here"),
        };
        assert!(
            err.contains("/dev/video2"),
            "the refusal names the pick: {err}"
        );
    }
}
