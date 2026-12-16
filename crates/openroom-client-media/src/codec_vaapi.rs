//! Linux VA-API capability probe — query only. No encode or decode path runs
//! through VA-API in this turn; [`crate::hw_codec`] stays on OpenH264 for
//! encode on Linux no matter what this probe finds, and says so in its
//! backend name. What lives here is the honest first half of a VA-API
//! backend: load libva at run time, open a DRM render node through
//! `vaGetDisplayDRM`, initialise, and read back which H.264 profiles and
//! entrypoints the driver advertises — without creating a single config or
//! surface.
//!
//! # Why `dlopen`, like the PipeWire camera
//!
//! The precedent is `camera_pipewire.rs`: a `OnceLock<Option<Lib>>` holding
//! resolved symbols (function pointers kept behind a `usize` handle so the
//! struct is trivially `Send + Sync`), a `sym` helper over `dlsym`, soname
//! fallbacks, and handles that are never `dlclose`d on success. No dev
//! package is needed to compile, and a host without libva simply probes
//! unavailable. One difference: this file declares its own `extern "C"`
//! block for `dlopen`/`dlsym`/`close` instead of using the `libc` crate,
//! because `libc` is an *optional* dependency of this crate (behind backend
//! features this probe must not pull in), while `dlopen`/`dlsym`/`close` are
//! already linked into every Linux binary through the platform C library;
//! the render node is opened with `OpenOptions` (the libc `open` is variadic
//! and must not be declared as a plain extern fn).
//!
//! # Constants, stated honestly
//!
//! `VAProfileH264Main = 6`, `VAProfileH264High = 7`,
//! `VAEntrypointEncSlice = 6` and `VAEntrypointVLD = 1` come from the public
//! `va.h` numbering and are recorded here as raw integers in the probe
//! result's `profiles` list, so a receipt taken on the target host shows the
//! driver's own values next to these names. They are high-confidence from
//! the header tradition but **unverified on a target host** in this turn —
//! which is one more reason no encode backend is selected from them yet.
//!
//! # Never panics
//!
//! Every failure — library absent, symbol missing, no render node, null
//! display, failed `vaInitialize`, failed query — degrades to
//! `available: false` (or partially empty fields after a successful
//! initialise). The probe is a question, not a gate.

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::OnceLock;

/// `RTLD_NOW` / `RTLD_LOCAL` from `<dlfcn.h>` (Linux values).
const RTLD_NOW: c_int = 2;
const RTLD_LOCAL: c_int = 0;
/// The raw integer ids this probe asks about (`va.h` numbering; see the
/// module note on confidence).
const VA_PROFILE_H264_MAIN: i32 = 6;
const VA_PROFILE_H264_HIGH: i32 = 7;
const VA_ENTRYPOINT_ENC_SLICE: i32 = 6;
const VA_ENTRYPOINT_VLD: i32 = 1;
/// Fixed reply-buffer size for the query calls, per the W2-L12 design: 64
/// profiles/entrypoints is far past any real driver's H.264-relevant list.
const QUERY_CAPACITY: usize = 64;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn close(fd: c_int) -> c_int;
}

type VaGetDisplayDRMFn = unsafe extern "C" fn(c_int) -> *mut c_void;
type VaInitializeFn = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
type VaTerminateFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type VaQueryConfigProfilesFn = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
type VaQueryConfigEntrypointsFn =
    unsafe extern "C" fn(*mut c_void, c_int, *mut c_int, *mut c_int) -> c_int;

/// What the probe found. `available` means a display initialised; the
/// `profiles` are the raw driver integers (so a receipt can be checked
/// against `va.h` on the target host), and `enc_slice`/`vld` are whether
/// any H.264 profile (Main/High) advertised the encode-slice / decode-VLD
/// entrypoint.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VaapiProbe {
    /// A render node opened and `vaInitialize` succeeded.
    pub available: bool,
    /// Raw `VAProfile` integers from `vaQueryConfigProfiles` (empty when
    /// the query failed or no display initialised).
    pub profiles: Vec<i32>,
    /// Some H.264 profile advertised `VAEntrypointEncSlice` (6).
    pub enc_slice: bool,
    /// Some H.264 profile advertised `VAEntrypointVLD` (1).
    pub vld: bool,
}

/// The resolved libva surface: `libva.so` for initialise/query,
/// `libva-drm.so` for `vaGetDisplayDRM`. Handles are kept as `usize` so the
/// struct is trivially `Send + Sync` in the `OnceLock`, and are never
/// `dlclose`d — the same one-refcount-for-process-life choice as the
/// PipeWire camera library.
struct Lib {
    _va_handle: usize,
    _drm_handle: usize,
    get_display_drm: VaGetDisplayDRMFn,
    initialize: VaInitializeFn,
    terminate: VaTerminateFn,
    query_profiles: VaQueryConfigProfilesFn,
    query_entrypoints: VaQueryConfigEntrypointsFn,
}

/// Resolve one symbol to a function pointer, or `None` if the library lacks
/// it. The `camera_pipewire.rs` pattern: `dlsym` returns a data pointer;
/// `transmute_copy` reinterprets it as the function type without a
/// `transmute` length check getting in the way.
unsafe fn sym<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    let p = unsafe { dlsym(handle, c.as_ptr()) };
    if p.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }
}

/// Open the first loadable soname in `names`, or `None`.
fn load_lib(names: &[&str]) -> Option<*mut c_void> {
    for name in names {
        let Ok(c) = CString::new(*name) else { continue };
        let handle = unsafe { dlopen(c.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if !handle.is_null() {
            return Some(handle);
        }
    }
    None
}

fn load() -> Option<Lib> {
    let va = load_lib(&["libva.so.2", "libva.so"])?;
    let drm = load_lib(&["libva-drm.so.2", "libva-drm.so"])?;
    unsafe {
        Some(Lib {
            _va_handle: va as usize,
            _drm_handle: drm as usize,
            get_display_drm: sym(drm, "vaGetDisplayDRM")?,
            initialize: sym(va, "vaInitialize")?,
            terminate: sym(va, "vaTerminate")?,
            query_profiles: sym(va, "vaQueryConfigProfiles")?,
            query_entrypoints: sym(va, "vaQueryConfigEntrypoints")?,
        })
    }
}

/// Load libva (and libva-drm) once for the process; `None` when either is
/// absent or too old to carry a symbol — the ordinary case on a host with
/// no VA-API (including WSL2's faux driver, where this honestly reports
/// unavailable and the caller stays on OpenH264).
fn get_lib() -> Option<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    LIB.get_or_init(load).as_ref()
}

/// Probe VA-API: open `/dev/dri/renderD128` (falling back through 129..=131
/// when a node is absent or refuses to initialise), build a DRM display,
/// initialise, and query profiles/entrypoints. Query-only — no config,
/// surface or buffer is ever created. Never panics; see the module note.
pub fn probe() -> VaapiProbe {
    let mut result = VaapiProbe::default();
    let Some(lib) = get_lib() else {
        return result;
    };

    for node in 128..=131u32 {
        // OpenOptions (read+write) instead of the variadic libc open: a
        // non-variadic extern declaration of a variadic function is UB.
        use std::os::unix::io::IntoRawFd;
        let fd = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/dev/dri/renderD{node}"))
        {
            Ok(file) => file.into_raw_fd(),
            Err(_) => continue,
        };
        let display = unsafe { (lib.get_display_drm)(fd) };
        if display.is_null() {
            unsafe { close(fd) };
            continue;
        }
        let (mut major, mut minor) = (0 as c_int, 0 as c_int);
        if unsafe { (lib.initialize)(display, &mut major, &mut minor) } != 0 {
            // Not initialised, so there is nothing to terminate.
            unsafe { close(fd) };
            continue;
        }

        let mut profiles = [0i32; QUERY_CAPACITY];
        let mut count = 0 as c_int;
        if unsafe { (lib.query_profiles)(display, profiles.as_mut_ptr(), &mut count) } == 0 {
            let count = count.clamp(0, QUERY_CAPACITY as c_int) as usize;
            result.profiles = profiles[..count].to_vec();
        }
        for profile in &result.profiles {
            if *profile != VA_PROFILE_H264_MAIN && *profile != VA_PROFILE_H264_HIGH {
                continue;
            }
            let mut entrypoints = [0i32; QUERY_CAPACITY];
            let mut entry_count = 0 as c_int;
            if unsafe {
                (lib.query_entrypoints)(
                    display,
                    *profile,
                    entrypoints.as_mut_ptr(),
                    &mut entry_count,
                )
            } == 0
            {
                let used = entry_count.clamp(0, QUERY_CAPACITY as c_int) as usize;
                result.enc_slice |= entrypoints[..used].contains(&VA_ENTRYPOINT_ENC_SLICE);
                result.vld |= entrypoints[..used].contains(&VA_ENTRYPOINT_VLD);
            }
        }

        unsafe { (lib.terminate)(display) };
        unsafe { close(fd) };
        result.available = true;
        return result;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_never_panics() {
        // The contract is "returns a struct", on any host: with libva
        // (available, entrypoints as the driver reports them), without it
        // (available: false), and on WSL2's faux driver in between.
        let found = probe();
        let _ = (
            found.available,
            found.enc_slice,
            found.vld,
            found.profiles.len(),
        );
    }
}
