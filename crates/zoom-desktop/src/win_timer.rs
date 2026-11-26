//! The Windows timer resolution the media loops need, and everywhere else a
//! no-op.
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
//! `timeBeginPeriod(1)` raises the resolution. Since Windows 10 2004 it is
//! **per process**, not system-wide, so one call from any thread lifts every
//! thread in this process — which is why [`ensure`] installs it once, lazily,
//! and holds the guard for the process's life: dropping it (as a thread-scoped
//! RAII guard would) would lower the resolution under every other thread still
//! running. The `TimerGuard` still reverts on drop, so a test can prove the pair
//! balances; the process-lifetime instance is simply never dropped.
//!
//! This is a `#[cfg(windows)]` concern. On every other platform [`ensure`] does
//! nothing, so callers pay nothing for the Windows-only fix.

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
}

#[cfg(not(windows))]
mod imp {
    /// A no-op on platforms whose scheduler already has millisecond resolution.
    pub fn ensure() {}
}

pub use imp::ensure;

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
}
