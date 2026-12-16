//! The Linux system-audio loopback on PipeWire, reached through `dlopen` and
//! nothing else.
//!
//! "Share system audio" means capture what this machine is *playing*. On
//! Windows that is process loopback, which excludes our own process tree so the
//! meeting's audio is never recaptured (`crate::loopback_win`). PipeWire's
//! simple stream API exposes no equivalent per-process exclusion, so this
//! backend does the closest thing it has: a capture stream with
//! `stream.capture.sink=true`, which PipeWire links to the default sink's
//! monitor — the mix of everything rendering into that sink, **including this
//! client's own playback**. The echo that follows is documented, not enforced:
//! this file cannot subtract our own output, so a screen share that plays the
//! meeting's audio back will recapture it. That is a real, known limit of the
//! exported ABI, not an oversight.
//!
//! # Why `dlopen`, and not a link
//!
//! A link-time binding needs `libpipewire-0.3-dev` to be present when the crate
//! is *compiled*, and this workspace has no sudo (`docs/system-changes.md`) —
//! the same constraint that pushed the camera backend
//! (`crate::camera_pipewire`) to `dlopen`. Resolving the client library at run
//! time needs no dev package and lets a host without PipeWire fall back
//! cleanly: [`spawn_capture`] returns a sentence and `Loopback::start` reports
//! an `Err` rather than a panic. This adds **no crate** (it reuses `libc`), so
//! `cargo deny`/`cargo audit` are unchanged.
//!
//! # What it does
//!
//! [`spawn_capture`] opens a system-audio capture on a `pw_thread_loop` of its
//! own and pumps it into the shared 48 kHz mono ring ([`crate::loopback`]) until
//! the caller's stop flag is set. The negotiated format is read from the
//! `SPA_PARAM_Format` pod and decoded by [`crate::spa_audio::AudioDecoder`]:
//! captured PCM is decoded, downmixed to mono and resampled to 48 kHz, so the
//! ring sees exactly the mono 48 kHz the mixer and the Windows backend already
//! speak.
//!
//! # Layouts
//!
//! Every C struct here is a field-for-field mirror of the published PipeWire
//! 0.3 ABI (`src/pipewire/stream.h`, `spa/include/spa/buffer/buffer.h`,
//! `spa/include/spa/pod/pod.h`, fetched 2026-12-08). Unlike the V4L2 adapter
//! these layouts are **not** asserted against a local header, because there is
//! none to assert against. The stream-events block is filled at
//! `PW_VERSION_STREAM_EVENTS` and every callback set precedes that end, so a
//! library older than the struct reads only fields this file set.
//!
//! **UNVERIFIED.** This venue has no PipeWire daemon and no audio device, so
//! nothing in this file has been executed; it is compile-checked
//! (`--features audio-pipewire`, no dev package) and its pure parts are tested.
//! Opening a real sink monitor is a manual step
//! (`docs/desktop-manual-checklist.md`, row 30).
//!
//! Like every other platform backend in this crate the module is gated only at
//! its `mod` declaration in `lib.rs` (`all(target_os = "linux",
//! target_arch = "x86_64", feature = "audio-pipewire")`), not by an inner
//! attribute here.

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::loopback::LoopbackProducer;
use crate::spa_audio::{self, AudioDecoder, SPA_PARAM_Format};

// -- PipeWire constants (src/pipewire/stream.h, spa/utils/type.h) --------------
//
// The constants keep their published C spelling, mixed case and all, so each
// line can be diffed against its header; the allow is scoped to this one block.
#[allow(non_upper_case_globals)]
mod abi {
    use std::os::raw::c_int;

    /// `enum pw_direction`: `PW_DIRECTION_INPUT = SPA_DIRECTION_INPUT = 0`. A
    /// capture stream *consumes* from PipeWire, so it is an `INPUT` stream.
    pub const PW_DIRECTION_INPUT: c_int = 0;
    pub const PW_ID_ANY: u32 = 0xffff_ffff;
    pub const PW_STREAM_FLAG_AUTOCONNECT: c_int = 1 << 0;
    pub const PW_STREAM_FLAG_MAP_BUFFERS: c_int = 1 << 2;
    pub const PW_STREAM_STATE_ERROR: c_int = -1;

    /// The stream-events block this file fills. It matches
    /// `PW_VERSION_STREAM_EVENTS` in PipeWire 0.3.85; the library reads only
    /// fields up to the version it knows, and every field set here precedes
    /// that end for the versions this targets.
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
type PwThreadLoopNewFn = unsafe extern "C" fn(*const c_char, *const c_void) -> *mut c_void;
type PwThreadLoopGetLoopFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type PwThreadLoopStartFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type PwThreadLoopStopFn = unsafe extern "C" fn(*mut c_void);
type PwThreadLoopDestroyFn = unsafe extern "C" fn(*mut c_void);
type PwThreadLoopLockFn = unsafe extern "C" fn(*mut c_void);
type PwPropertiesNewStringFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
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

/// The client library, loaded once and kept for the process's life.
///
/// `handle` is a `void*` kept as `usize` so the whole struct stays trivially
/// `Send + Sync` and lives in a `OnceLock` without an `unsafe impl`. The handle
/// is never `dlclose`d: `pw_init` has process-global state, so a later call must
/// not find a torn-down library. The leak is one `dlopen` refcount for the life
/// of the process, which is the intended lifetime here.
///
/// `pw_properties_free` is deliberately **not** resolved: `pw_stream_new_simple`
/// takes ownership of the properties it is handed and frees them itself (on
/// success through the stream, on failure in its own cleanup —
/// `src/pipewire/stream.c`), so the caller must never free them. Resolving a
/// symbol whose only correct use is "never call it" would be a trap, not a
/// convenience.
struct Lib {
    _handle: usize,
    pw_init: PwInitFn,
    thread_loop_new: PwThreadLoopNewFn,
    thread_loop_get_loop: PwThreadLoopGetLoopFn,
    thread_loop_start: PwThreadLoopStartFn,
    thread_loop_stop: PwThreadLoopStopFn,
    thread_loop_destroy: PwThreadLoopDestroyFn,
    thread_loop_lock: PwThreadLoopLockFn,
    thread_loop_unlock: PwThreadLoopLockFn,
    properties_new_string: PwPropertiesNewStringFn,
    stream_new_simple: PwStreamNewSimpleFn,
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
                thread_loop_new: sym(handle, "pw_thread_loop_new")?,
                thread_loop_get_loop: sym(handle, "pw_thread_loop_get_loop")?,
                thread_loop_start: sym(handle, "pw_thread_loop_start")?,
                thread_loop_stop: sym(handle, "pw_thread_loop_stop")?,
                thread_loop_destroy: sym(handle, "pw_thread_loop_destroy")?,
                thread_loop_lock: sym(handle, "pw_thread_loop_lock")?,
                thread_loop_unlock: sym(handle, "pw_thread_loop_unlock")?,
                properties_new_string: sym(handle, "pw_properties_new_string")?,
                stream_new_simple: sym(handle, "pw_stream_new_simple")?,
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

/// Whether the PipeWire client library is loadable with the symbols this file
/// needs. Pure of device state: it does not open a stream and does not probe the
/// daemon, so it is cheap enough for the picker's probe.
pub fn available() -> bool {
    get_lib().is_some()
}

/// One sentence for the picker when [`available`] is false. The only reason
/// `available` is false is the client library, so the message names it.
pub fn unavailable_reason() -> String {
    if get_lib().is_some() {
        "system audio capture over PipeWire is available".to_string()
    } else {
        "system audio capture is not available: the PipeWire client library (libpipewire-0.3) could not be loaded"
            .to_string()
    }
}

// -- the stream ---------------------------------------------------------------

/// What the stream callbacks and the opening thread share.
///
/// `stream` is atomic because the opening thread publishes/clears it while the
/// callback thread reads it; the three audio members are `UnsafeCell` because
/// only the PipeWire callback thread ever touches them, and it is serialized:
/// `on_param_changed` and `on_process` are dispatched one after the other on that
/// one loop thread (the stream is opened without `PW_STREAM_FLAG_RT_PROCESS`, so
/// no callback runs on the data thread), and the opening thread does not reach
/// them. That is the invariant the callbacks rely on, and it is why no lock is
/// taken on the callback path. The buffers are reused across calls, so after the
/// first chunks warm them up a steady-state `on_process` allocates nothing.
struct Shared {
    /// The stream, published after `pw_stream_new_simple`; the callbacks read it
    /// and skip while it is null (before connect, and after teardown).
    stream: AtomicPtr<c_void>,
    /// The streaming decoder for the negotiated format.
    decoder: UnsafeCell<AudioDecoder>,
    /// The capture ring's write end.
    producer: UnsafeCell<LoopbackProducer>,
    /// One chunk's 48 kHz mono output, reused per `on_process`.
    scratch: UnsafeCell<Vec<f32>>,
}

impl Shared {
    fn new(producer: LoopbackProducer) -> Self {
        Self {
            stream: AtomicPtr::new(std::ptr::null_mut()),
            decoder: UnsafeCell::new(AudioDecoder::new()),
            producer: UnsafeCell::new(producer),
            // A generous one-chunk capacity (8 Ki samples, ~170 ms of mono 48 kHz)
            // up front, so the scratch buffer does not grow on the callback thread.
            scratch: UnsafeCell::new(Vec::with_capacity(8 * 1024)),
        }
    }
}

/// Report a stream that went to `PW_STREAM_STATE_ERROR`, and nothing else.
///
/// There is no channel from a callback back to the caller, so a failed
/// negotiation can only be logged; the ring then underruns and the mixer renders
/// silence, the same shape as a device that would not open on Windows.
unsafe extern "C" fn on_state_changed(
    _data: *mut c_void,
    _old: c_int,
    state: c_int,
    error: *const c_char,
) {
    if state != PW_STREAM_STATE_ERROR {
        return;
    }
    let detail = if error.is_null() {
        String::from("(no detail)")
    } else {
        unsafe { CStr::from_ptr(error) }
            .to_string_lossy()
            .into_owned()
    };
    eprintln!("system-audio capture: PipeWire stream error: {detail}");
}

/// Read the server's negotiated `SPA_PARAM_Format` pod into the decoder.
unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    if data.is_null() || param.is_null() || id != SPA_PARAM_Format {
        return;
    }
    // SAFETY: `param` is a live `spa_pod` header; its `size` bounds the body, so
    // the slice is exactly the pod the server passed.
    let size = unsafe { (*param).size } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(param as *const u8, 8 + size) };
    if let Some(format) = spa_audio::parse_format(bytes) {
        let shared = unsafe { &*(data as *const Shared) };
        // SAFETY: the stream's callbacks all run on the one loop thread and are
        // serialized, so this exclusive borrow of the decoder cannot overlap
        // `on_process`.
        unsafe { (*shared.decoder.get()).set_format(format) };
    }
}

/// Dequeue one captured buffer, decode it to mono 48 kHz, push it into the ring,
/// and give the buffer back.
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
    // SAFETY: only the stream's callback thread reaches here; the decoder,
    // producer and scratch are exclusively ours for the duration of this call,
    // and the pointers below are the buffer PipeWire just handed us.
    unsafe {
        let decoder = &mut *shared.decoder.get();
        let producer = &mut *shared.producer.get();
        let scratch = &mut *shared.scratch.get();
        let spa_buffer = (*buffer).buffer;
        if !spa_buffer.is_null() && (*spa_buffer).n_datas >= 1 {
            let plane = &*(*spa_buffer).datas;
            let chunk = plane.chunk;
            if !chunk.is_null() && !plane.data.is_null() {
                // `spa_chunk`'s contract: the offset is taken modulo the data's
                // `maxsize` and the size is clamped to what is left, so a driver
                // that reports a chunk past the mapped region cannot build a
                // slice that runs off it.
                let max = plane.maxsize as usize;
                if max > 0 {
                    let offset = ((*chunk).offset as usize) % max;
                    let len = ((*chunk).size as usize).min(max - offset);
                    let bytes =
                        std::slice::from_raw_parts((plane.data as *const u8).add(offset), len);
                    decoder.pump(bytes, scratch);
                    if !scratch.is_empty() {
                        producer.push(scratch.as_slice());
                    }
                }
            }
        }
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

/// The stream properties: an audio capture of the screen-share role, linked to
/// the sink monitor. `pw_properties_new_string` parses the `key=value` list;
/// `pw_stream_new_simple` takes ownership of the result.
const PROPS: &str =
    "media.type=Audio media.category=Capture media.role=Screen stream.capture.sink=true";

// -- the seam -----------------------------------------------------------------

/// Start the capture thread and hand back its handle immediately.
///
/// If the client library is not loadable this is the graceful "unavailable"
/// path: `Err` with a sentence, so `Loopback::start` reports the error instead of
/// panicking. Otherwise opening happens on the new thread (it blocks), exactly
/// like the Windows backend, and the only error this function itself returns is
/// a thread that could not be spawned.
pub(crate) fn spawn_capture(
    producer: LoopbackProducer,
    stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, String> {
    if get_lib().is_none() {
        return Err(unavailable_reason());
    }
    std::thread::Builder::new()
        .name("zr-loopback-capture".into())
        .spawn(move || capture_thread(producer, stop))
        .map_err(|e| format!("could not spawn the system-audio capture thread: {e}"))
}

/// The capture thread's body: open the stream, capture, and report (never
/// propagate) a failure.
fn capture_thread(producer: LoopbackProducer, stop: Arc<AtomicBool>) {
    if let Err(e) = run_capture(producer, stop) {
        // `Loopback::start` has long since returned `Ok`; a device that would not
        // open is a warning and a silent (underrunning) ring, not a crash.
        eprintln!("system-audio capture: {e}");
    }
}

/// Open a system-audio capture on a thread loop of its own, pump it until `stop`
/// is set, then tear it down and return.
fn run_capture(producer: LoopbackProducer, stop: Arc<AtomicBool>) -> Result<(), String> {
    let Some(lib) = get_lib() else {
        return Err(unavailable_reason());
    };
    // `pw_init` has process-global state and is safe to call more than once.
    unsafe { (lib.pw_init)(std::ptr::null_mut(), std::ptr::null_mut()) };

    let name = CString::new("openroom-desktop-loopback").map_err(|e| e.to_string())?;
    let props = CString::new(PROPS).map_err(|e| e.to_string())?;
    let thread_loop = unsafe { (lib.thread_loop_new)(name.as_ptr(), std::ptr::null()) };
    if thread_loop.is_null() {
        return Err("pw_thread_loop_new failed".into());
    }
    if unsafe { (lib.thread_loop_start)(thread_loop) } < 0 {
        unsafe { (lib.thread_loop_destroy)(thread_loop) };
        return Err("pw_thread_loop_start failed".into());
    }

    let shared = Box::new(Shared::new(producer));
    let data = &*shared as *const Shared as *mut c_void;
    let loop_ = unsafe { (lib.thread_loop_get_loop)(thread_loop) };
    // `pw_stream_new_simple` (it builds the context and connects the core) and
    // `pw_stream_connect` both touch objects owned by the loop, and the loop
    // already runs on its own thread, so both are made under the loop lock. The
    // lock is recursive, and it is released before the failure paths below call
    // `pw_thread_loop_stop` (which must be lock-free).
    let stream = unsafe {
        (lib.thread_loop_lock)(thread_loop);
        // `pw_stream_new_simple` takes ownership of `stream_props` on both its
        // success and its failure, so there is no `pw_properties_free` here.
        let stream_props = (lib.properties_new_string)(props.as_ptr());
        let stream = (lib.stream_new_simple)(loop_, name.as_ptr(), stream_props, &EVENTS, data);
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
        }
        return Err("pw_stream_new_simple failed".into());
    }

    // The format pod lives until the stream is torn down; PipeWire marshals the
    // params during the call, but keeping the bytes alive costs nothing and
    // removes any doubt about a later re-read.
    let pod = spa_audio::enum_format_pod();
    let params = [pod.as_ptr() as *const SpaPod];
    // Deliberately *not* PW_STREAM_FLAG_RT_PROCESS: with it, `process` runs on
    // the realtime data thread while `param_changed`, `state_changed` and the
    // teardown all run on the loop thread, so format negotiation and decode would
    // touch Shared's non-atomic members from two threads. Without it every
    // callback is dispatched on the one loop thread, which is the serialization
    // the `UnsafeCell` fields rely on and why no lock is needed here.
    let flags = PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS;
    let rc = unsafe {
        (lib.thread_loop_lock)(thread_loop);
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
            // Same teardown order as the stop path: free the stream with the loop
            // lock held, then release the lock before `pw_thread_loop_stop`
            // (which must be called without it) joins the loop thread.
            (lib.thread_loop_lock)(thread_loop);
            shared.stream.store(std::ptr::null_mut(), Ordering::Release);
            (lib.stream_disconnect)(stream);
            (lib.stream_destroy)(stream);
            (lib.thread_loop_unlock)(thread_loop);
            (lib.thread_loop_stop)(thread_loop);
            (lib.thread_loop_destroy)(thread_loop);
        }
        return Err(format!("pw_stream_connect failed: {rc}"));
    }

    // Hold the stream open until the caller asks to stop. The callback thread is
    // pushing captured audio into the ring this whole time; this thread only
    // watches the flag, so it never contends for the audio members.
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(10));
    }

    unsafe {
        // Stop the stream, then free it — both with the loop lock held, which is
        // what puts the calls in the loop's own context (PipeWire warns "called
        // from wrong context" otherwise) and guarantees no callback is mid-flight
        // when the stream is freed. `pw_thread_loop_stop` joins the loop thread
        // and must be called *without* the lock, so it comes after the unlock.
        (lib.thread_loop_lock)(thread_loop);
        // Publish the null stream so a callback that somehow still reads it
        // no-ops, then deactivate before disconnecting so the graph stops pulling
        // before the node is freed.
        shared.stream.store(std::ptr::null_mut(), Ordering::Release);
        let _ = (lib.stream_set_active)(stream, false);
        (lib.stream_disconnect)(stream);
        (lib.stream_destroy)(stream);
        (lib.thread_loop_unlock)(thread_loop);
        (lib.thread_loop_stop)(thread_loop);
        (lib.thread_loop_destroy)(thread_loop);
    }
    // No callback can run now, so freeing `Shared` cannot race the callback thread.
    // `pod` outlives the stream it was negotiated for and drops with the scope.
    drop(shared);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loopback::{LoopbackRing, RING_CAPACITY};

    /// The probe is a bool on a host without PipeWire, never a panic.
    #[test]
    fn probing_without_pipewire_is_false_not_a_panic() {
        if get_lib().is_none() {
            assert!(!available());
            assert!(!unavailable_reason().is_empty());
        }
    }

    /// With no library to load, starting the capture is an `Err` that names the
    /// missing piece, not a thread and not a panic.
    #[test]
    fn spawn_capture_without_the_library_returns_an_error() {
        if get_lib().is_some() {
            // A host with PipeWire cannot exercise the missing-library path;
            // skip rather than open a real sink monitor here.
            return;
        }
        let (producer, _consumer) = LoopbackRing::new(RING_CAPACITY).split();
        let stop = Arc::new(AtomicBool::new(false));
        let err = match spawn_capture(producer, stop) {
            Err(e) => e,
            Ok(_) => panic!("spawn_capture must not start without libpipewire"),
        };
        assert!(!err.is_empty());
        assert!(
            err.contains("available"),
            "the error mentions availability: {err}"
        );
    }
}
