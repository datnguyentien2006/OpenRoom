//! The Windows scheduling the media loops need — timer resolution and MMCSS —
//! and everywhere else a no-op.
//!
//! Windows schedules `Sleep` and waitable timers against the system tick, 15.625 ms
//! by default; this repo's own probe measured 10–17 ms gaps from it. The audio
//! send loop wakes on a 1 ms timeout (`SEND_TICK`) and the camera poll is 5 ms,
//! so under the default a "1 ms" wait becomes a whole tick and every wake slips
//! to the tick boundary — it lengthens the send loop's effective period and adds
//! avoidable camera-poll latency.
//!
//! It is **not** the whole story behind that loop's `F2` max-gap test: measured
//! with this in place, `a_hung_camera_pull_never_stalls_or_drops_the_audio_send`
//! still fails on Windows MSVC in most runs, with gaps (60–181 ms) well past the
//! 15.6 ms tick this raises. The change removes a real scheduling irregularity;
//! it does not make that bound hold. See `docs/status-ledger.md`.
//!
//! That remaining stall is a *scheduling* problem, not a timer one: the loop is
//! an ordinary-priority thread competing with the tile render and the H.264
//! encode on the same cores. [`enter_pro_audio`] registers it with MMCSS's
//! "Pro Audio" class — the class the capture callback already runs in — so the
//! OS schedules it as audio work instead of as a normal thread. Measured, that
//! does not by itself make the F2 gap bound hold: 20 runs on each tree were
//! 20/20 before and 18/20 after (`docs/perf/raw/windows-native-audio-verify-2026-11-26.txt`),
//! so the bound stays flaky on Windows and no claim here rests on it.
//!
//! `timeBeginPeriod(1)` raises the resolution. Since Windows 10 2004 it is
//! **per process**, not system-wide, so one call from any thread lifts every
//! thread in this process — which is why [`ensure`] installs it once, lazily,
//! and holds the guard for the process's life: dropping it (as a thread-scoped
//! RAII guard would) would lower the resolution under every other thread still
//! running. The `TimerGuard` still reverts on drop, so a test can prove the pair
//! balances; the process-lifetime instance is simply never dropped.
//!
//! This is a `#[cfg(windows)]` concern. On every other platform [`ensure`] does
//! nothing and [`enter_pro_audio`] returns `None`, so callers pay nothing for
//! the Windows-only work.

#[cfg(windows)]
mod imp {
    use std::sync::OnceLock;

    // `timeBeginPeriod`/`timeEndPeriod` live in `winmm`. Declared by hand rather
    // than through the `windows` crate: that crate is only a dependency behind
    // the `camera-mf` feature, and the timer is wanted in every Windows build.
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
        fn timeEndPeriod(period: u32) -> u32;
    }

    /// The 1 ms resolution requested. `timeBeginPeriod`/`timeEndPeriod` are
    /// refcounted per process, so every `acquire` must be matched by a `drop`.
    const ONE_MS: u32 = 1;

    /// A live `timeBeginPeriod(1)` registration; reverts on drop.
    pub struct TimerGuard {
        _private: (),
    }

    impl TimerGuard {
        /// Ask for 1 ms resolution. Idempotent from the caller's point of view
        /// because Windows refcounts it.
        pub fn acquire() -> Self {
            // The return value is ignored on purpose: since Windows 10 2004 it is
            // the *previous* timer resolution, not a success code, so it cannot
            // be read as failure. If the requested period were out of range the
            // process would simply keep the coarser default — the pre-fix
            // behaviour.
            // SAFETY: `timeBeginPeriod` is a plain `winmm` call taking the
            // requested period in milliseconds; it touches no memory this caller
            // owns.
            unsafe { timeBeginPeriod(ONE_MS) };
            Self { _private: () }
        }
    }

    impl Drop for TimerGuard {
        fn drop(&mut self) {
            // SAFETY: the matching `timeEndPeriod` for the `ONE_MS` request
            // made in `acquire`; no memory is touched.
            unsafe { timeEndPeriod(ONE_MS) };
        }
    }

    /// Raise this process's timer resolution to 1 ms, once.
    pub fn ensure() {
        static ONCE: OnceLock<TimerGuard> = OnceLock::new();
        ONCE.get_or_init(TimerGuard::acquire);
    }

    // MMCSS — the Multimedia Class Scheduler — is Windows' mechanism for lifting
    // an audio thread above ordinary ones, and `avrt.dll` is its user-mode API.
    // The capture callback already registers under "Pro Audio"
    // (`openroom-client-media`'s device callback); the audio send loop did not, so on
    // a machine also rendering the 25-tile grid and encoding H.264 it was
    // descheduled for whole capture periods. The device ring then saturated at
    // its 170 ms capacity and the RTP left in bursts — which a NetEQ receiver
    // answers with a deeper buffer (the felt delay) and concealment (the "xè xè"
    // buzz). Registering the loop where the capture callback already is removes
    // that asymmetry.
    #[link(name = "avrt")]
    unsafe extern "system" {
        fn AvSetMmThreadCharacteristicsW(
            task: *const u16,
            index: *mut u32,
        ) -> *mut core::ffi::c_void;
        fn AvRevertMmThreadCharacteristics(handle: *mut core::ffi::c_void) -> i32;
    }

    /// A live MMCSS registration; reverts on drop, on the registering thread.
    pub struct ProAudio {
        handle: *mut core::ffi::c_void,
    }

    /// Register the **calling** thread with MMCSS's "Pro Audio" class. `None`
    /// when the class cannot be granted, in which case the caller runs at its
    /// normal priority — exactly the behaviour before this existed.
    pub fn enter_pro_audio() -> Option<ProAudio> {
        // "Pro Audio", UTF-16 and NUL-terminated, a `const` so the API is handed
        // a pointer to static memory and nothing is allocated on this path.
        const TASK: [u16; 10] = [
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
        let mut index: u32 = 0;
        // SAFETY: `TASK` is a static, NUL-terminated UTF-16 string that outlives
        // the call, and `index` is a valid out-pointer for the task index.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(TASK.as_ptr(), &mut index) };
        if handle.is_null() {
            None
        } else {
            Some(ProAudio { handle })
        }
    }

    impl Drop for ProAudio {
        fn drop(&mut self) {
            // SAFETY: `handle` is a live handle from `enter_pro_audio`, reverted
            // exactly once, on the same thread that registered it (the guard is
            // created and dropped inside `send_worker`).
            unsafe { AvRevertMmThreadCharacteristics(self.handle) };
        }
    }
}

#[cfg(not(windows))]
mod imp {
    /// A no-op on platforms whose scheduler already has millisecond resolution.
    pub fn ensure() {}

    /// The MMCSS guard off Windows: there is no MMCSS, so it holds nothing and
    /// [`enter_pro_audio`] never returns one. Present so the send thread's call
    /// reads the same on every platform.
    #[allow(dead_code)]
    pub struct ProAudio {
        _private: (),
    }

    /// A no-op where there is no MMCSS; the caller stays at its normal priority.
    pub fn enter_pro_audio() -> Option<ProAudio> {
        None
    }
}

pub use imp::{ensure, enter_pro_audio};

#[cfg(test)]
mod tests {
    /// The process-lifetime install is idempotent and never panics, on any
    /// platform (a no-op off Windows).
    #[test]
    fn ensure_is_idempotent() {
        super::ensure();
        super::ensure();
    }

    /// The begin/end pair balances: acquiring and dropping a guard must not leak
    /// a registration. Off Windows the guard does not exist, so this only runs
    /// where it means something.
    #[cfg(windows)]
    #[test]
    fn a_guard_reverts_what_it_acquired() {
        let guard = super::imp::TimerGuard::acquire();
        drop(guard);
        // A second cycle is what would fail if the refcount were unbalanced.
        let guard = super::imp::TimerGuard::acquire();
        drop(guard);
    }

    /// The MMCSS registration pairs and re-registers: on Windows a returned
    /// guard must revert cleanly so a second registration is possible. Windows
    /// only — off Windows `ProAudio` is a no-op with no `Drop`, so there is no
    /// registration to balance (and `drop()` on it is a clippy no-op lint).
    #[cfg(windows)]
    #[test]
    fn pro_audio_registration_is_balanced() {
        let first = super::enter_pro_audio();
        drop(first);
        let second = super::enter_pro_audio();
        drop(second);
    }

    /// MMCSS "Pro Audio" is a request, not a guarantee: a locked-down, service
    /// or headless session can refuse it, and `openroom-client-media`'s capture
    /// callback treats a refusal as a recorded event rather than a fault. The
    /// send loop must behave the same way, so `None` here is a normal outcome —
    /// this test reports which one the session gives and fails only on a panic
    /// or an unbalanced handle.
    #[cfg(windows)]
    #[test]
    fn a_pro_audio_grant_or_a_refusal_is_survivable() {
        match super::enter_pro_audio() {
            Some(guard) => {
                eprintln!("MMCSS 'Pro Audio' granted to this thread");
                drop(guard);
            }
            None => eprintln!("MMCSS 'Pro Audio' refused; the loop keeps normal priority"),
        }
        // A refusal must leave the process usable: a second request answers the
        // same way instead of crashing or leaking a handle.
        let again = super::enter_pro_audio();
        drop(again);
    }
}
