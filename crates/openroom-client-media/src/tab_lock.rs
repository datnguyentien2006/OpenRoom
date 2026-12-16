//! The browser-tab lock: keep one tab selected in its browser window
//! while that window is shared, and say plainly when it stops being it.
//!
//! The gate (desktop side) asks on its hot path whether the shared
//! window still shows the locked tab. This module is the media-side
//! half of that: a pure state machine ([`TabLockStateMachine`]) fed by
//! probes, a lock-free shared snapshot ([`TabLockShared`]) the hot path
//! reads without ever touching UI Automation, and — on the real Windows
//! build — one guard thread that owns all of the COM/UIA work:
//! WinEvent hooks scoped to the browser pid signal "something changed",
//! a message pump wakes the guard, and the guard probes the tab strip
//! off the hot path. The hot path only ever CASes the shared state to
//! pending and signals the guard; it never calls UIA, never locks
//! anything but the verified-title snapshot, and never waits.
//!
//! # Threading
//!
//! [`start_tab_lock`] may be called from any thread. On the real build
//! it spawns the guard thread (`zr-tab-lock-guard`), which initialises
//! COM (MTA) on itself and is the only thread that ever touches UIA for
//! this lock. [`TabLockGuard::stop`] (or dropping the guard) signals
//! shutdown and joins it. Off the real build the guard owns no thread
//! and the machine/shared halves are everything.
//!
//! # Wakeup contract
//!
//! The WinEvent callback does no allocation, no locking and no UIA: it
//! bumps the selection epoch, sets `probe_needed` and signals the wake
//! event, then returns. All probing happens on the guard thread, in
//! [`TabLockStateMachine::on_probe`] verdicts mirrored back into the
//! shared snapshot.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Where a tab lock stands. `PendingVerify` is the hot path's word for
/// "the epoch moved; the guard has not confirmed yet" — it is not a
/// verdict on the tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabLockState {
    Active,
    PendingVerify,
    PausedWrongTab,
    TabClosed,
}

impl TabLockState {
    /// The stable `u8` form stored in [`TabLockShared`]'s atomic.
    pub fn as_u8(&self) -> u8 {
        match self {
            Self::Active => 0,
            Self::PendingVerify => 1,
            Self::PausedWrongTab => 2,
            Self::TabClosed => 3,
        }
    }

    /// Inverse of [`TabLockState::as_u8`]. An out-of-range byte (a torn
    /// or corrupt read) falls back to `Active`: the guard probes and
    /// corrects it, whereas a bogus `TabClosed` would strand the lock.
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::PendingVerify,
            2 => Self::PausedWrongTab,
            3 => Self::TabClosed,
            _ => Self::Active,
        }
    }

    /// The log name: `Active` / `PendingVerify` / `PausedWrongTab` /
    /// `TabClosed`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::PendingVerify => "PendingVerify",
            Self::PausedWrongTab => "PausedWrongTab",
            Self::TabClosed => "TabClosed",
        }
    }
}

/// What one probe of the tab strip concluded. The guard thread produces
/// these; the pure machine consumes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The locked tab is present and selected.
    TargetSelected,
    /// The locked tab is present but another tab is showing.
    TargetUnselected,
    /// The tab strip is there but the locked tab is not in it (closed,
    /// or its identity no longer matches anything).
    TargetMissing,
    /// No tab strip could be found (the window is showing something
    /// else, e.g. a settings page in place of the tab bar). The probe
    /// only returns this when the window is verified fullscreen; a
    /// missing strip in a non-fullscreen window is a
    /// [`ProbeOutcome::TransientError`] instead.
    TabStripHidden,
    /// The browser window is minimized; say nothing until it returns.
    WindowMinimized,
    /// The browser window no longer exists.
    WindowGone,
    /// The probe itself failed (UIA error); change nothing.
    TransientError,
}

/// Whether window rect `win` covers monitor rect `mon` (both
/// `(left, top, right, bottom)`), allowing a 2 px tolerance on every
/// edge. Chromium fullscreen windows report a height one pixel short
/// of the monitor (1080p vs 1079), which this tolerance absorbs; a
/// maximized-but-not-fullscreen window (taskbar excluded, e.g. bottom
/// at 1020 on a 1080p monitor) is well outside it. A zero-area or
/// inverted monitor rect never counts as covered.
#[cfg_attr(not(all(windows, feature = "screen-wgc")), allow(dead_code))] // the fullscreen guard in `imp` is its only production caller; unit tests exercise it on stub builds
pub(crate) fn rect_covers_monitor(win: (i32, i32, i32, i32), mon: (i32, i32, i32, i32)) -> bool {
    let mon_w = mon.2 - mon.0;
    let mon_h = mon.3 - mon.1;
    if mon_w <= 0 || mon_h <= 0 {
        return false;
    }
    win.0 <= mon.0 + 2 && win.1 <= mon.1 + 2 && win.2 >= mon.2 - 2 && win.3 >= mon.3 - 2
}

/// The pure lock policy: absolute time in, verdict state out.
///
/// Driven by verdicts from the guard thread's probes plus the hot
/// path's pending signal ([`TabLockStateMachine::note_hotpath_pending`]).
/// The matrix ([`TabLockStateMachine::on_probe`]) is deliberately
/// conservative in both directions: a single wrong-tab probe pauses
/// (recoverable), a vanished tab needs three probes spanning 400 ms
/// before it closes the lock (a browser mid-reload must not), and
/// `TabClosed` is terminal.
#[derive(Clone, Debug)]
pub struct TabLockStateMachine {
    state: TabLockState,
    consecutive_missing: u32,
    first_missing_at: Option<Instant>,
    pending_since: Option<Instant>,
}

impl TabLockStateMachine {
    /// A fresh machine: `Active`, no misses, nothing pending.
    pub fn new() -> Self {
        Self {
            state: TabLockState::Active,
            consecutive_missing: 0,
            first_missing_at: None,
            pending_since: None,
        }
    }

    /// The current verdict.
    pub fn state(&self) -> TabLockState {
        self.state
    }

    /// Consecutive `TargetMissing` probes since the last reset.
    pub fn consecutive_missing_probes(&self) -> u32 {
        self.consecutive_missing
    }

    /// When the current pending episode began, if it did.
    pub fn pending_since(&self) -> Option<Instant> {
        self.pending_since
    }

    /// Whether the guard should probe on a fast periodic cadence:
    /// every non-closed state except a stable `Active` with no
    /// outstanding misses. `TabClosed` never probes fast (the guard
    /// stops polling a closed lock entirely).
    pub fn needs_fast_periodic_probe(&self) -> bool {
        self.state != TabLockState::TabClosed
            && (self.state != TabLockState::Active || self.consecutive_missing > 0)
    }

    /// How often the guard re-probes on its periodic cadence: 150 ms
    /// while misses are outstanding, 500 ms in `PendingVerify` /
    /// `PausedWrongTab`, and a 2000 ms heartbeat for a stable
    /// `Active`. `TabClosed` also reports 2000 ms, harmlessly:
    /// the guard's periodic gate excludes the closed state, so the
    /// interval is never used there.
    pub fn periodic_probe_interval(&self) -> Duration {
        if self.state == TabLockState::TabClosed {
            return Duration::from_millis(2000);
        }
        if self.consecutive_missing > 0 {
            return Duration::from_millis(150);
        }
        if self.state != TabLockState::Active {
            return Duration::from_millis(500);
        }
        Duration::from_millis(2000)
    }

    /// The hot path saw a mismatch (selection epoch/title moved): move
    /// `Active` to `PendingVerify` and stamp it. A no-op in every other
    /// state — the guard mirrors the hot path's CAS, and a second
    /// mismatch while pending does not restart the episode.
    pub fn note_hotpath_pending(&mut self, now: Instant) {
        if self.state == TabLockState::Active {
            self.state = TabLockState::PendingVerify;
            self.pending_since = Some(now);
        }
    }

    /// Alias of [`TabLockStateMachine::note_hotpath_pending`].
    pub fn hotpath_mismatch(&mut self, now: Instant) {
        self.note_hotpath_pending(now);
    }

    /// Alias of [`TabLockStateMachine::note_hotpath_pending`]: sync the
    /// machine from the shared snapshot's pending word.
    pub fn sync_pending(&mut self, now: Instant) {
        self.note_hotpath_pending(now);
    }

    /// Fold one probe verdict in and return the resulting state.
    ///
    /// The exact matrix (with `TabClosed` terminal-checked first, so
    /// no outcome ever leaves it):
    ///
    /// - `WindowGone` → `TabClosed`.
    /// - `WindowMinimized` → reset the miss counter, state unchanged.
    /// - `TransientError` → completely unchanged.
    /// - `TabStripHidden` → reset misses; any state but
    ///   `PausedWrongTab` goes `Active` (a hidden strip says nothing
    ///   about the locked tab), a paused lock stays paused.
    /// - `TargetSelected` → `Active`, misses reset.
    /// - `TargetUnselected` → `PausedWrongTab`, misses reset.
    /// - `TargetMissing` → count it, fail-closed: an `Active` lock
    ///   drops to `PendingVerify` on the first miss (miss #1) so the
    ///   hot path stops trusting it while the guard re-probes at
    ///   150 ms; a paused lock stays paused on early misses. The
    ///   third consecutive miss at least 400 ms after the first
    ///   closes the lock.
    pub fn on_probe(&mut self, outcome: ProbeOutcome, now: Instant) -> TabLockState {
        if self.state == TabLockState::TabClosed {
            return self.state;
        }
        match outcome {
            ProbeOutcome::WindowGone => {
                self.state = TabLockState::TabClosed;
                self.pending_since = None;
            }
            ProbeOutcome::WindowMinimized => {
                self.consecutive_missing = 0;
                self.first_missing_at = None;
            }
            ProbeOutcome::TransientError => {}
            ProbeOutcome::TabStripHidden => {
                self.consecutive_missing = 0;
                self.first_missing_at = None;
                if self.state != TabLockState::PausedWrongTab {
                    self.state = TabLockState::Active;
                    self.pending_since = None;
                }
            }
            ProbeOutcome::TargetSelected => {
                self.consecutive_missing = 0;
                self.first_missing_at = None;
                self.state = TabLockState::Active;
                self.pending_since = None;
            }
            ProbeOutcome::TargetUnselected => {
                self.consecutive_missing = 0;
                self.first_missing_at = None;
                self.state = TabLockState::PausedWrongTab;
                self.pending_since = None;
            }
            ProbeOutcome::TargetMissing => {
                if self.consecutive_missing == 0 {
                    self.first_missing_at = Some(now);
                }
                self.consecutive_missing += 1;
                let missing_stale = self.consecutive_missing >= 3
                    && self.first_missing_at.is_some_and(|first| {
                        now.duration_since(first) >= Duration::from_millis(400)
                    });
                if missing_stale {
                    self.state = TabLockState::TabClosed;
                    self.pending_since = None;
                } else if self.state == TabLockState::Active {
                    self.state = TabLockState::PendingVerify;
                    self.pending_since = Some(now);
                }
            }
        }
        self.state
    }
}

impl Default for TabLockStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

/// The wake handle the guard thread waits on: a manual-reset-free,
/// auto-reset Win32 event on the real build (`0` when it could not
/// be created — the guard's timeouts cover that case), and a no-op
/// unit elsewhere. The handle lives in an `Arc` inner that closes
/// it on drop, so `set` (which borrows the inner for the call) can
/// never signal a closed handle from any thread — every early-exit
/// path simply drops its reference instead of closing explicitly.
#[cfg(all(windows, feature = "screen-wgc"))]
#[derive(Debug)]
struct WakeInner {
    handle: usize,
}

#[cfg(all(windows, feature = "screen-wgc"))]
impl Drop for WakeInner {
    fn drop(&mut self) {
        if self.handle != 0 {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};

            // SAFETY: `handle` is the event `imp::create_wake_event`
            // created for this single-purpose inner; Drop runs
            // exactly once, when the last `WakeEvent` clone goes away.
            let _ = unsafe { CloseHandle(HANDLE(self.handle as *mut core::ffi::c_void)) };
        }
    }
}

#[cfg(all(windows, feature = "screen-wgc"))]
#[derive(Clone, Debug)]
pub struct WakeEvent(std::sync::Arc<WakeInner>);

/// Off the real build there is no event to wait on.
#[cfg(not(all(windows, feature = "screen-wgc")))]
#[derive(Clone, Debug)]
pub struct WakeEvent;

#[cfg(all(windows, feature = "screen-wgc"))]
impl WakeEvent {
    /// The absent event: `set` no-ops, waits time out on their own.
    pub fn none() -> Self {
        Self(std::sync::Arc::new(WakeInner { handle: 0 }))
    }

    /// Wrap a raw handle value from `CreateEventW` (0 = absent).
    pub fn from_raw(value: usize) -> Self {
        Self(std::sync::Arc::new(WakeInner { handle: value }))
    }

    /// Signal the event, waking the guard thread if it is waiting.
    /// A no-op when the event is absent (or already closed).
    pub fn set(&self) {
        if self.0.handle != 0 {
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::Threading::SetEvent;

            // SAFETY: `self.0` is a live event handle created by
            // `start_tab_lock`; SetEvent only signals it and reports
            // failure through Result, ignored here.
            let _ = unsafe { SetEvent(HANDLE(self.0.handle as *mut core::ffi::c_void)) };
        }
    }

    /// The raw handle value for the guard's wait call (0 when absent).
    /// The caller keeps a `WakeEvent` alive for the wait's duration,
    /// so the value stays open across it.
    pub fn raw_handle(&self) -> usize {
        self.0.handle
    }
}

#[cfg(not(all(windows, feature = "screen-wgc")))]
impl WakeEvent {
    /// The absent event: `set` no-ops, waits time out on their own.
    pub fn none() -> Self {
        Self
    }

    /// Wrap a raw handle value from `CreateEventW` (0 = absent). Off
    /// the real build there is no handle to wrap.
    pub fn from_raw(value: usize) -> Self {
        let _ = value;
        Self
    }

    /// Signal the event. Off the real build there is nothing to wake.
    pub fn set(&self) {}

    /// The raw handle value for the guard's wait call (always 0 absent).
    pub fn raw_handle(&self) -> usize {
        0
    }
}
/// The lock-free snapshot the hot path reads and the guard thread
/// writes: state, epochs and the verified title, with no UIA and no
/// blocking lock on the read side beyond the title snapshot's own
/// short mutex (taken only when the title version moved).
pub struct TabLockShared {
    state: AtomicU8,
    selection_epoch: AtomicU64,
    verified_epoch: AtomicU64,
    title_version: AtomicU64,
    probe_needed: AtomicBool,
    verified_title: Mutex<Vec<u16>>,
    target_hwnd: u64,
    wake: WakeEvent,
    shutdown: AtomicBool,
}

impl TabLockShared {
    /// A fresh snapshot for `tab_hwnd`: `Active`, epochs and title
    /// version 0, no probe outstanding, and no wake event (the guard
    /// thread's event is installed by [`start_tab_lock`]; a snapshot
    /// built directly polls by timeout alone).
    pub fn new(tab_hwnd: u64, verified_title_utf16: Vec<u16>) -> Arc<Self> {
        Self::new_with_wake(tab_hwnd, verified_title_utf16, WakeEvent::none())
    }

    fn new_with_wake(tab_hwnd: u64, verified_title_utf16: Vec<u16>, wake: WakeEvent) -> Arc<Self> {
        Arc::new(Self {
            state: AtomicU8::new(TabLockState::Active.as_u8()),
            selection_epoch: AtomicU64::new(0),
            verified_epoch: AtomicU64::new(0),
            title_version: AtomicU64::new(0),
            probe_needed: AtomicBool::new(false),
            verified_title: Mutex::new(verified_title_utf16),
            target_hwnd: tab_hwnd,
            wake,
            shutdown: AtomicBool::new(false),
        })
    }

    /// The current lock state.
    pub fn state(&self) -> TabLockState {
        TabLockState::from_u8(self.state.load(Ordering::Acquire))
    }

    /// How many selection changes the WinEvent callback has seen.
    pub fn selection_epoch(&self) -> u64 {
        self.selection_epoch.load(Ordering::Acquire)
    }

    /// The selection epoch the verified title was confirmed against.
    pub fn verified_epoch(&self) -> u64 {
        self.verified_epoch.load(Ordering::Acquire)
    }

    /// The verified title's version: bumps on every [`TabLockShared::note_active`].
    pub fn verified_title_version(&self) -> u64 {
        self.title_version.load(Ordering::Acquire)
    }

    /// Alias of [`TabLockShared::verified_title_version`].
    pub fn title_version(&self) -> u64 {
        self.verified_title_version()
    }

    /// The locked tab's window handle.
    pub fn target_hwnd(&self) -> u64 {
        self.target_hwnd
    }

    /// Whether the guard has been asked to stop.
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    /// Ask the guard to stop and wake it so it notices at once.
    pub fn request_stop(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.wake.set();
    }

    /// Record that a probe is needed: flag it (Release) and wake the
    /// guard. The hot path's only signal.
    pub fn signal_probe(&self) {
        self.probe_needed.store(true, Ordering::Release);
        self.wake.set();
    }

    /// Take the probe flag, leaving it clear. Exactly one consumer
    /// (the guard) wins each signal.
    pub fn take_probe_needed(&self) -> bool {
        self.probe_needed.swap(false, Ordering::Acquire)
    }

    /// Whether a probe is currently flagged, without taking the
    /// flag: the guard's raced-probe check reads this after a probe
    /// to tell "signalled during the probe" from "already consumed".
    pub fn is_probe_needed(&self) -> bool {
        self.probe_needed.load(Ordering::Acquire)
    }

    /// The hot path's claim: `Active` → `PendingVerify`, returning
    /// whether this call made the transition. Only the winner signals
    /// a probe, so concurrent callers cannot stampede the guard.
    pub fn begin_pending(&self) -> bool {
        let transitioned = self
            .state
            .compare_exchange(
                TabLockState::Active.as_u8(),
                TabLockState::PendingVerify.as_u8(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if transitioned {
            self.signal_probe();
        }
        transitioned
    }

    /// Bump the selection epoch (the WinEvent callback's only write,
    /// besides the probe flag).
    #[cfg_attr(not(all(windows, feature = "screen-wgc")), allow(dead_code))] // the WinEvent callback is its only production caller; unit tests exercise it on stub builds
    pub(crate) fn bump_selection_epoch(&self) {
        self.selection_epoch.fetch_add(1, Ordering::Release);
    }

    /// Confirm the lock: install `title` as the verified title, bump
    /// its version, pin the verified epoch to the current selection
    /// epoch, and only then publish `Active`. The order is the
    /// contract — a reader that sees `Active` at a new epoch can trust
    /// the title it snapshots alongside.
    pub fn note_active(&self, title: Vec<u16>) {
        {
            let mut guard = self
                .verified_title
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = title;
        }
        self.title_version.fetch_add(1, Ordering::Release);
        let epoch = self.selection_epoch.load(Ordering::Acquire);
        self.verified_epoch.store(epoch, Ordering::Release);
        self.state
            .store(TabLockState::Active.as_u8(), Ordering::Release);
    }

    /// Publish `PendingVerify` from `Active` only (the guard's
    /// fail-closed mirror of a first miss): a CAS, never a blind
    /// store, so a paused or closed lock is never dragged back to
    /// pending. Unlike [`TabLockShared::begin_pending`] this does
    /// not signal a probe — the guard is already probing.
    pub fn note_pending(&self) {
        let _ = self.state.compare_exchange(
            TabLockState::Active.as_u8(),
            TabLockState::PendingVerify.as_u8(),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Publish `PausedWrongTab` (a probe found another tab showing).
    pub fn note_paused(&self) {
        self.state
            .store(TabLockState::PausedWrongTab.as_u8(), Ordering::Release);
    }

    /// Publish `TabClosed` (the window or the tab is gone for good).
    pub fn note_closed(&self) {
        self.state
            .store(TabLockState::TabClosed.as_u8(), Ordering::Release);
    }

    /// Whether the lock currently reads paused.
    pub fn is_paused(&self) -> bool {
        self.state() == TabLockState::PausedWrongTab
    }

    /// Whether the lock currently reads closed.
    pub fn is_closed(&self) -> bool {
        self.state() == TabLockState::TabClosed
    }

    /// Refresh `cache` from the verified title iff its version moved
    /// since the caller's `version`. Returns whether it refreshed —
    /// the common (unchanged) path is one atomic load.
    pub fn snapshot_verified_title(&self, cache: &mut Vec<u16>, version: &mut u64) -> bool {
        let current = self.title_version.load(Ordering::Acquire);
        if *version == current {
            return false;
        }
        *cache = self
            .verified_title
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        *version = current;
        true
    }
}

/// Owns the guard thread (when there is one). Dropping the guard
/// stops and joins the thread;
/// [`TabLockGuard::stop`] does the same eagerly. Dropping never
/// panics: a failed join is swallowed, because at drop time the
/// process is shutting the lock down either way.
pub struct TabLockGuard {
    handle: Option<JoinHandle<()>>,
    wake: WakeEvent,
    shared: Arc<TabLockShared>,
}

impl TabLockGuard {
    /// Signal shutdown, wake the guard thread and join it.
    pub fn stop(mut self) {
        self.shared.request_stop();
        self.wake.set();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TabLockGuard {
    fn drop(&mut self) {
        // Only a guard that was never stopped still owns a thread;
        // `stop` took the handle, so this cannot double-join.
        if self.handle.is_some() {
            self.shared.request_stop();
            self.wake.set();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

/// Start locking the tab `identity` names, seeded with its verified
/// title ([`crate::window_tabs::settle_verified_title`]'s output).
/// Returns the shared snapshot (for the hot path) and the guard that
/// owns the guard thread. On the real build the thread is named
/// `zr-tab-lock-guard` and is the only thread that touches UIA for
/// this lock; off it, no thread is spawned and the snapshot is inert
/// until the caller drives it.
pub fn start_tab_lock(
    identity: crate::window_tabs::TabLockIdentity,
    verified_title_utf16: Vec<u16>,
) -> (Arc<TabLockShared>, TabLockGuard) {
    let lock_mode = match identity.lock_mode {
        crate::window_tabs::TabLockMode::RuntimeId => "runtime_id",
        crate::window_tabs::TabLockMode::TitleFallback => "title_fallback",
    };
    tracing::info!(
        enabled = true,
        lock_mode = lock_mode,
        hwnd = format!("0x{:x}", identity.hwnd),
        pid = identity.pid,
        browser = %identity.browser_name,
        "tab-lock initialized"
    );
    #[cfg(all(windows, feature = "screen-wgc"))]
    let wake = imp::create_wake_event();
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    let wake = WakeEvent::none();
    let shared = TabLockShared::new_with_wake(identity.hwnd, verified_title_utf16, wake);
    #[cfg(all(windows, feature = "screen-wgc"))]
    let handle = {
        let thread_shared = Arc::clone(&shared);
        match std::thread::Builder::new()
            .name("zr-tab-lock-guard".to_string())
            .spawn(move || imp::run_guard(thread_shared, identity))
        {
            Ok(handle) => Some(handle),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    hwnd = format!("0x{:x}", shared.target_hwnd()),
                    "tab-lock guard thread failed to start"
                );
                None
            }
        }
    };
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    let handle: Option<JoinHandle<()>> = None;
    let guard = TabLockGuard {
        handle,
        wake: shared.wake.clone(),
        shared: Arc::clone(&shared),
    };
    (shared, guard)
}

#[cfg(all(windows, feature = "screen-wgc"))]
mod imp {
    use super::*;
    use crate::window_tabs::{TabLockIdentity, TabLockMode, normalize_tab_name};
    use std::cell::Cell;
    use std::collections::VecDeque;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, SAFEARRAY,
    };
    use windows::Win32::System::Ole::{
        SafeArrayAccessData, SafeArrayDestroy, SafeArrayUnaccessData,
    };
    use windows::Win32::System::Variant::VT_BOOL;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, HWINEVENTHOOK, IUIAutomation, IUIAutomationElement,
        IUIAutomationSelectionItemPattern, IUIAutomationTreeWalker, SetWinEventHook,
        TreeScope_Children, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
        UIA_NamePropertyId, UIA_PaneControlTypeId, UIA_RuntimeIdPropertyId,
        UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId, UIA_TabControlTypeId,
        UIA_TabItemControlTypeId, UnhookWinEvent,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SELECTION, GetWindowRect, GetWindowTextW, IsIconic,
        IsWindow, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };
    use windows::core::{HRESULT, IUnknown};

    // The windows crate gates `CreateEventW` behind its `Win32_Security`
    // feature, which this crate's feature list does not enable; the
    // kernel32 import is declared directly instead of widening the
    // crate's feature set from here (the primary owns Cargo.toml).
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            lp_event_attributes: *const core::ffi::c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut core::ffi::c_void;
    }

    /// Create the guard's auto-reset, initially-unset wake event, or
    /// the absent event (handle 0) when the OS refuses.
    pub(super) fn create_wake_event() -> WakeEvent {
        // SAFETY: null attributes and name; the returned handle is
        // owned by the caller and closed by the guard thread at exit.
        let handle = unsafe { CreateEventW(core::ptr::null(), 0, 0, core::ptr::null()) };
        if handle.is_null() {
            WakeEvent::none()
        } else {
            WakeEvent::from_raw(handle as usize)
        }
    }

    /// A thread's COM apartment, mirroring `window_tabs::imp`: S_FALSE
    /// (already initialised) and RPC_E_CHANGED_MODE (already up in
    /// another mode) are both usable and neither is ours to
    /// uninitialize, so the flag records whether this call did the init.
    struct ComApartment {
        uninit: bool,
    }

    impl ComApartment {
        fn init() -> Result<Self, String> {
            // SAFETY: CoInitializeEx on this thread with no pointer
            // argument; the HRESULT contract is the documented one
            // `window_tabs` uses.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == HRESULT(0x8001_0106u32 as i32) {
                // RPC_E_CHANGED_MODE: COM is already up on this thread
                // in another mode. Usable; not ours to uninitialize.
                return Ok(Self { uninit: false });
            }
            hr.ok().map_err(|e| e.to_string())?;
            Ok(Self {
                uninit: hr == HRESULT(0),
            })
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            if self.uninit {
                // SAFETY: balanced against this guard's own successful init.
                unsafe { CoUninitialize() }
            }
        }
    }

    /// The one `CUIAutomation` instance the guard thread creates.
    fn automation() -> Result<IUIAutomation, String> {
        // SAFETY: CoCreateInstance for the documented UIA coclass with
        // no outer unknown, in-proc server, on a COM-initialised thread.
        unsafe { CoCreateInstance(&CUIAutomation, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("creating UI Automation failed: {e}"))
    }

    thread_local! {
        /// The shared snapshot the WinEvent callback may touch. Set
        /// only on the guard thread, only while the hooks are live,
        /// and cleared before the thread exits; the `Arc` in
        /// `run_guard`'s frame (and the caller's guard) keeps it alive
        /// for the whole hooked period.
        static CTX: Cell<*const TabLockShared> = const { Cell::new(core::ptr::null()) };
    }

    /// The WinEvent callback: bump the selection epoch on selection
    /// events, flag a probe, wake the guard, return. No allocation,
    /// no locking, no UIA — COM objects are never touched here, and
    /// probing is never done from the callback.
    unsafe extern "system" fn win_event_callback(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _id_thread: u32,
        _ms_time: u32,
    ) {
        let shared_ptr = CTX.with(|ctx| ctx.get());
        if shared_ptr.is_null() || hwnd.0.is_null() {
            return;
        }
        // SAFETY: CTX is set only on this thread while the hooks are
        // installed, and the Arc that owns the pointee outlives the
        // hooked period in `run_guard`'s frame. The callback runs on
        // the guard thread (it pumps the messages), so the pointee
        // cannot be dropped mid-call.
        let shared = unsafe { &*shared_ptr };
        if hwnd.0 as usize as u64 != shared.target_hwnd() {
            return;
        }
        if event == EVENT_OBJECT_SELECTION {
            shared.bump_selection_epoch();
        }
        shared.signal_probe();
    }

    /// Drain the guard thread's message queue, translating and
    /// dispatching: this is what delivers the WinEvent callbacks.
    fn pump_messages() {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };

        let mut msg = MSG::default();
        // SAFETY: `msg` is a live writable MSG; PeekMessageW with
        // PM_REMOVE hands ownership of each retrieved message to us.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: `msg` holds the just-retrieved message.
            let _ = unsafe { TranslateMessage(&msg) };
            // SAFETY: as above.
            let _ = unsafe { DispatchMessageW(&msg) };
        }
    }

    /// Wait for the wake event (or queue input / timeout): 175 ms of
    /// fallback polling bounds the latency when no event exists.
    fn wait_for_wake(wake: usize, timeout_ms: u32) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::UI::WindowsAndMessaging::{
            MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
        };

        // SAFETY: the handle slice (when present) names the live wake
        // event; with none, the call waits on queue input alone.
        if wake == 0 {
            let _ = unsafe {
                MsgWaitForMultipleObjectsEx(None, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            };
        } else {
            let handles = [HANDLE(wake as *mut core::ffi::c_void)];
            let _ = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    timeout_ms,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
        }
    }

    fn element_control_type(element: &IUIAutomationElement) -> i32 {
        // SAFETY: CurrentControlType is the documented property read.
        unsafe { element.CurrentControlType() }
            .map(|control| control.0)
            .unwrap_or_default()
    }

    fn element_class_name(element: &IUIAutomationElement) -> String {
        // SAFETY: CurrentClassName is the documented property read.
        unsafe { element.CurrentClassName() }
            .map(|name| name.to_string())
            .unwrap_or_default()
    }

    /// Copy a `GetRuntimeId` SAFEARRAY of `i32` into a `Vec`, then
    /// destroy it. Duplicated from `window_tabs::imp` rather than
    /// widening that module's visibility for one helper.
    fn read_runtime_id(element: &IUIAutomationElement) -> Vec<i32> {
        // SAFETY: GetRuntimeId returns an owned SAFEARRAY the caller
        // must destroy; the null case is checked in `read_safearray_i32`.
        let psa = match unsafe { element.GetRuntimeId() } {
            Ok(psa) => psa,
            Err(_) => return Vec::new(),
        };
        read_safearray_i32(psa)
    }

    fn read_safearray_i32(psa: *mut SAFEARRAY) -> Vec<i32> {
        if psa.is_null() {
            return Vec::new();
        }
        // SAFETY: `psa` is the live, caller-owned SAFEARRAY from
        // GetRuntimeId. Reading its descriptor fields is sound until
        // the SafeArrayDestroy below, which runs on every path out.
        let (dims, cb_elements, count) = unsafe {
            (
                (*psa).cDims,
                (*psa).cbElements,
                (*psa).rgsabound[0].cElements,
            )
        };
        if dims != 1 || cb_elements != 4 || count == 0 || count > 64 {
            let _ = unsafe { SafeArrayDestroy(psa) };
            return Vec::new();
        }
        let mut pv: *mut core::ffi::c_void = core::ptr::null_mut();
        // SAFETY: `psa` is the live owned array above; SafeArrayAccessData
        // locks it and hands back a pointer to its contiguous data.
        let accessed = unsafe { SafeArrayAccessData(psa, &mut pv) };
        if accessed.is_err() || pv.is_null() {
            let _ = unsafe { SafeArrayDestroy(psa) };
            return Vec::new();
        }
        // SAFETY: access succeeded, so `pv` points at `count` contiguous
        // i32 (cbElements == 4 and count == rgsabound[0].cElements, both
        // read from the live descriptor above), valid until the
        // SafeArrayUnaccessData below. The copy completes before unlocking.
        let values =
            unsafe { std::slice::from_raw_parts(pv as *const i32, count as usize) }.to_vec();
        let _ = unsafe { SafeArrayUnaccessData(psa) };
        let _ = unsafe { SafeArrayDestroy(psa) };
        values
    }

    /// Whether a cached TabItem is selected: its cached SelectionItem
    /// pattern first, the cached IsSelected property (VARIANT bool)
    /// second. `None` means neither could be read.
    fn cached_is_selected(element: &IUIAutomationElement) -> Option<bool> {
        // SAFETY: GetCachedPatternAs with the documented pattern id.
        if let Ok(pattern) = unsafe {
            element
                .GetCachedPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        } {
            // SAFETY: CurrentIsSelected on the live cached pattern above.
            if let Ok(selected) = unsafe { pattern.CurrentIsSelected() } {
                return Some(selected.as_bool());
            }
        }
        // SAFETY: GetCachedPropertyValue returns an owned VARIANT.
        if let Ok(variant) =
            unsafe { element.GetCachedPropertyValue(UIA_SelectionItemIsSelectedPropertyId) }
        {
            // SAFETY: the VARIANT above is live and owned here; its
            // `vt` discriminant decides which union member is valid.
            let vt = unsafe { variant.Anonymous.Anonymous.vt };
            if vt == VT_BOOL {
                // SAFETY: vt == VT_BOOL makes `boolVal` the live member.
                let bool_val = unsafe { variant.Anonymous.Anonymous.Anonymous.boolVal };
                return Some(bool_val.0 != 0);
            }
        }
        None
    }

    /// The window's current title as raw UTF-16 (no NUL), one direct
    /// read: the verified title the guard installs on `Active`.
    fn read_window_title_utf16(hwnd: u64) -> Vec<u16> {
        let window = HWND(hwnd as usize as *mut core::ffi::c_void);
        let mut buffer = [0u16; 512];
        // SAFETY: `window` is the locked tab's handle and `buffer` is a
        // writable 512-unit array the call fills; the return is the
        // character count written.
        let written = unsafe { GetWindowTextW(window, &mut buffer) };
        if written <= 0 {
            return Vec::new();
        }
        buffer[..(written as usize).min(buffer.len())].to_vec()
    }

    /// Diagnostic side-channel from one probe: how many tab items the
    /// strip walk actually saw, and whether the BFS that locates the
    /// tab strip ran out of its node/deadline budget (in which case
    /// an absent strip proves nothing and reads as transient). Early
    /// returns before the walk carry the defaults.
    #[derive(Clone, Copy, Debug, Default)]
    #[allow(dead_code)] // budget_exhausted is part of the diagnostics the probe returns; the guard currently logs tab_items_seen
    struct ProbeDiag {
        tab_items_seen: usize,
        budget_exhausted: bool,
    }

    /// Whether `window` covers its whole monitor: the window rect
    /// against the nearest monitor's `rcMonitor`, with
    /// [`rect_covers_monitor`]'s 2 px tolerance. Any failed query
    /// reads as not fullscreen, so a missing tab strip then stays a
    /// transient probe failure rather than a hidden-strip verdict.
    fn is_window_fullscreen(window: HWND) -> bool {
        let mut rect = RECT::default();
        // SAFETY: `window` is the locked tab's handle, passed in by
        // the caller, and `rect` is a live writable local the call
        // fills; the query only reads the window.
        if unsafe { GetWindowRect(window, &mut rect) }.is_err() {
            return false;
        }
        // SAFETY: `window` is the same live handle as above;
        // MonitorFromWindow only queries which monitor it overlaps
        // (nearest wins outside every monitor), and the returned
        // HMONITOR is a borrowed query result, never closed here.
        let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `monitor` is the handle the call above returned
        // and `info` is a live, correctly sized local the call
        // fills; GetMonitorInfoW only reads monitor state.
        if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            return false;
        }
        let mon = info.rcMonitor;
        rect_covers_monitor(
            (rect.left, rect.top, rect.right, rect.bottom),
            (mon.left, mon.top, mon.right, mon.bottom),
        )
    }

    /// Probe the locked tab strip once and report what it shows. Every
    /// COM object here (root, cache request, condition, tab control,
    /// items, elements) is scoped inside this call and drops with it;
    /// nothing UIA touches escapes to another thread.
    fn probe_once(
        automation: &IUIAutomation,
        walker: &IUIAutomationTreeWalker,
        identity: &TabLockIdentity,
    ) -> (ProbeOutcome, ProbeDiag) {
        let window = HWND(identity.hwnd as usize as *mut core::ffi::c_void);
        // SAFETY: `window` is the locked tab's handle; both calls only
        // read it, and a handle naming no window reports false.
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            return (ProbeOutcome::WindowGone, ProbeDiag::default());
        }
        if unsafe { IsIconic(window) }.as_bool() {
            return (ProbeOutcome::WindowMinimized, ProbeDiag::default());
        }
        // SAFETY: ElementFromHandle is the documented way to root a
        // UIA walk at a window handle.
        let root = match unsafe { automation.ElementFromHandle(window) } {
            Ok(root) => root,
            Err(_) => return (ProbeOutcome::TransientError, ProbeDiag::default()),
        };
        // SAFETY: CreateCacheRequest on the live automation instance.
        let cache = match unsafe { automation.CreateCacheRequest() } {
            Ok(cache) => cache,
            Err(_) => return (ProbeOutcome::TransientError, ProbeDiag::default()),
        };
        // SAFETY: AddProperty/AddPattern on the live cache request.
        // ControlType is cached too so CachedControlType can filter
        // the strip without a live read per item.
        for property in [
            UIA_NamePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_RuntimeIdPropertyId,
            UIA_ControlTypePropertyId,
        ] {
            if unsafe { cache.AddProperty(property) }.is_err() {
                return (ProbeOutcome::TransientError, ProbeDiag::default());
            }
        }
        if unsafe { cache.AddPattern(UIA_SelectionItemPatternId) }.is_err() {
            return (ProbeOutcome::TransientError, ProbeDiag::default());
        }
        // Bounded BFS for the TabControl, like `walk_tabs`: depth 14,
        // 600 nodes, 300 ms deadline, document/render-pane pruning.
        let deadline = Instant::now() + Duration::from_millis(300);
        let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
        queue.push_back((root, 0));
        let mut visited = 0usize;
        let mut budget_exhausted = false;
        let mut tab_control: Option<IUIAutomationElement> = None;
        'locate: while let Some((element, depth)) = queue.pop_front() {
            if visited >= 600 || Instant::now() >= deadline {
                budget_exhausted = true;
                break;
            }
            visited += 1;
            let control_type = element_control_type(&element);
            if control_type == UIA_TabControlTypeId.0 {
                tab_control = Some(element);
                break;
            }
            if control_type == UIA_DocumentControlTypeId.0 {
                continue;
            }
            if control_type == UIA_PaneControlTypeId.0 {
                let class_name = element_class_name(&element);
                if matches!(
                    class_name.as_str(),
                    "Chrome_RenderWidgetHostHWND" | "Intermediate D3D Window"
                ) {
                    continue;
                }
            }
            if control_type == UIA_TabItemControlTypeId.0 || depth >= 14 {
                continue;
            }
            // SAFETY: GetFirstChildElement/GetNextSiblingElement are
            // the documented ControlViewWalker traversals; Err ends
            // the level.
            let mut child = match unsafe { walker.GetFirstChildElement(&element) } {
                Ok(child) => child,
                Err(_) => continue,
            };
            loop {
                if visited + queue.len() >= 600 || Instant::now() >= deadline {
                    budget_exhausted = true;
                    break 'locate;
                }
                queue.push_back((child.clone(), depth + 1));
                // SAFETY: as above, the next-sibling traversal.
                match unsafe { walker.GetNextSiblingElement(&child) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
        let Some(tab_control) = tab_control else {
            if budget_exhausted {
                tracing::debug!(
                    hwnd = format!("0x{:x}", identity.hwnd),
                    "tab-lock probe BFS budget exhausted; treating as transient"
                );
                return (
                    ProbeOutcome::TransientError,
                    ProbeDiag {
                        tab_items_seen: 0,
                        budget_exhausted,
                    },
                );
            }
            if is_window_fullscreen(window) {
                return (
                    ProbeOutcome::TabStripHidden,
                    ProbeDiag {
                        tab_items_seen: 0,
                        budget_exhausted,
                    },
                );
            }
            tracing::debug!(
                hwnd = format!("0x{:x}", identity.hwnd),
                "tab-lock probe found no tab strip in a non-fullscreen window; treating as transient"
            );
            return (
                ProbeOutcome::TransientError,
                ProbeDiag {
                    tab_items_seen: 0,
                    budget_exhausted,
                },
            );
        };
        // SAFETY: CreateTrueCondition on the live automation instance.
        let condition = match unsafe { automation.CreateTrueCondition() } {
            Ok(condition) => condition,
            Err(_) => {
                return (
                    ProbeOutcome::TransientError,
                    ProbeDiag {
                        tab_items_seen: 0,
                        budget_exhausted,
                    },
                );
            }
        };
        // SAFETY: FindAllBuildCache on the live tab control with the
        // cache request above; Err is a transient probe failure.
        let items = match unsafe {
            tab_control.FindAllBuildCache(TreeScope_Children, &condition, &cache)
        } {
            Ok(items) => items,
            Err(_) => {
                return (
                    ProbeOutcome::TransientError,
                    ProbeDiag {
                        tab_items_seen: 0,
                        budget_exhausted,
                    },
                );
            }
        };
        // SAFETY: Length on the live element array.
        let length = match unsafe { items.Length() } {
            Ok(length) => length,
            Err(_) => {
                return (
                    ProbeOutcome::TransientError,
                    ProbeDiag {
                        tab_items_seen: 0,
                        budget_exhausted,
                    },
                );
            }
        };
        if length <= 0 {
            let diag = ProbeDiag {
                tab_items_seen: 0,
                budget_exhausted,
            };
            return if is_window_fullscreen(window) {
                (ProbeOutcome::TabStripHidden, diag)
            } else {
                (ProbeOutcome::TransientError, diag)
            };
        }
        let mut tab_items_seen = 0usize;
        for index in 0..length {
            // SAFETY: GetElement on the live array within its Length.
            let element = match unsafe { items.GetElement(index) } {
                Ok(element) => element,
                Err(_) => {
                    return (
                        ProbeOutcome::TransientError,
                        ProbeDiag {
                            tab_items_seen,
                            budget_exhausted,
                        },
                    );
                }
            };
            // SAFETY: CachedControlType on the element the cache
            // request above built; CurrentControlType is the fallback
            // when the cached value is unavailable. Both failing is a
            // hard error mid-iteration: fail closed (transient).
            let control_type = match unsafe { element.CachedControlType() } {
                Ok(control) => control.0,
                Err(_) => match unsafe { element.CurrentControlType() } {
                    Ok(control) => control.0,
                    Err(_) => {
                        return (
                            ProbeOutcome::TransientError,
                            ProbeDiag {
                                tab_items_seen,
                                budget_exhausted,
                            },
                        );
                    }
                },
            };
            if control_type != UIA_TabItemControlTypeId.0 {
                continue;
            }
            tab_items_seen += 1;
            let runtime_id = read_runtime_id(&element);
            // SAFETY: CachedName on the cached element; CurrentName is
            // the fallback, and a double failure reads as no name.
            let name = match unsafe { element.CachedName() } {
                Ok(name) => name.to_string(),
                Err(_) => match unsafe { element.CurrentName() } {
                    Ok(name) => name.to_string(),
                    Err(_) => String::new(),
                },
            };
            let is_match = match identity.lock_mode {
                TabLockMode::RuntimeId => identity
                    .runtime_id
                    .as_ref()
                    .is_some_and(|want| !want.is_empty() && runtime_id == *want),
                TabLockMode::TitleFallback => {
                    normalize_tab_name(&name) == identity.normalized_tab_name
                }
            };
            if !is_match {
                continue;
            }
            // The matching item: an unreadable selection state is a
            // transient failure (fail closed), never a guess.
            return (
                match cached_is_selected(&element) {
                    Some(true) => ProbeOutcome::TargetSelected,
                    Some(false) => ProbeOutcome::TargetUnselected,
                    None => ProbeOutcome::TransientError,
                },
                ProbeDiag {
                    tab_items_seen,
                    budget_exhausted,
                },
            );
        }
        let diag = ProbeDiag {
            tab_items_seen,
            budget_exhausted,
        };
        if tab_items_seen == 0 {
            if is_window_fullscreen(window) {
                (ProbeOutcome::TabStripHidden, diag)
            } else {
                (ProbeOutcome::TransientError, diag)
            }
        } else {
            (ProbeOutcome::TargetMissing, diag)
        }
    }

    /// The guard thread's body: COM up, hooks in, pump-and-probe until
    /// shutdown, then the teardown order — unhook, clear CTX, drop
    /// automation (probe-scoped objects already dropped per probe),
    /// uninitialize COM, and drop this thread's wake reference
    /// (the event closes when the last reference drops).
    pub(super) fn run_guard(shared: Arc<TabLockShared>, identity: TabLockIdentity) {
        let _com = match ComApartment::init() {
            Ok(com) => com,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    hwnd = format!("0x{:x}", identity.hwnd),
                    "tab-lock guard COM init failed"
                );
                return;
            }
        };
        let automation = match automation() {
            Ok(automation) => automation,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    hwnd = format!("0x{:x}", identity.hwnd),
                    "tab-lock guard automation unavailable"
                );
                return;
            }
        };
        // SAFETY: ControlViewWalker on the live automation instance.
        let walker = match unsafe { automation.ControlViewWalker() } {
            Ok(walker) => walker,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    hwnd = format!("0x{:x}", identity.hwnd),
                    "tab-lock guard walker unavailable"
                );
                return;
            }
        };
        CTX.with(|ctx| ctx.set(Arc::as_ptr(&shared)));
        // SAFETY: SetWinEventHook with this thread's callback, scoped
        // to the browser pid, out-of-context (delivered through this
        // thread's queue, which the pump below drains).
        let selection_hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SELECTION,
                EVENT_OBJECT_SELECTION,
                None,
                Some(win_event_callback),
                identity.pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if selection_hook.0.is_null() {
            tracing::warn!(
                hwnd = format!("0x{:x}", identity.hwnd),
                pid = identity.pid,
                "tab-lock selection hook unavailable; polling fallback"
            );
        }
        // SAFETY: as above, for title changes.
        let name_hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_NAMECHANGE,
                EVENT_OBJECT_NAMECHANGE,
                None,
                Some(win_event_callback),
                identity.pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if name_hook.0.is_null() {
            tracing::warn!(
                hwnd = format!("0x{:x}", identity.hwnd),
                pid = identity.pid,
                "tab-lock name hook unavailable; polling fallback"
            );
        }
        let mut machine = TabLockStateMachine::new();
        let mut last_probe: Option<Instant> = None;
        let mut initial_probe = true;
        loop {
            if shared.is_shutdown() {
                break;
            }
            if shared.state() == TabLockState::PendingVerify
                && machine.state() == TabLockState::Active
            {
                machine.note_hotpath_pending(Instant::now());
            }
            let probe_needed = shared.take_probe_needed();
            let need_probe = initial_probe
                || probe_needed
                || (machine.state() != TabLockState::TabClosed
                    && last_probe
                        .is_some_and(|at| at.elapsed() >= machine.periodic_probe_interval()));
            if need_probe {
                // Coalesce a burst of signals: give hooks a 20 ms
                // beat to settle, then probe once.
                if last_probe.is_some_and(|at| at.elapsed() < Duration::from_millis(20)) {
                    wait_for_wake(shared.wake.raw_handle(), 20);
                    pump_messages();
                    if shared.is_shutdown() {
                        break;
                    }
                }
                let epoch_before = shared.selection_epoch();
                let title_before = read_window_title_utf16(identity.hwnd);
                let (outcome, diag) = probe_once(&automation, &walker, &identity);
                last_probe = Some(Instant::now());
                initial_probe = false;
                let epoch_after = shared.selection_epoch();
                let title_after = read_window_title_utf16(identity.hwnd);
                let raced = epoch_after != epoch_before
                    || title_after != title_before
                    || shared.is_probe_needed()
                    || (machine.state() == TabLockState::Active
                        && shared.state() == TabLockState::PendingVerify);
                if raced
                    && matches!(
                        outcome,
                        ProbeOutcome::TargetSelected | ProbeOutcome::TabStripHidden
                    )
                {
                    if shared.state() == TabLockState::PendingVerify
                        && machine.state() == TabLockState::Active
                    {
                        machine.note_hotpath_pending(Instant::now());
                    }
                    shared.signal_probe();
                    tracing::debug!(
                        reason = ?outcome,
                        hwnd = format!("0x{:x}", identity.hwnd),
                        "tab-lock probe raced with window/selection change; re-probing"
                    );
                    continue;
                }
                let from = machine.state();
                let to = machine.on_probe(outcome, Instant::now());
                match to {
                    TabLockState::Active => {
                        if to != from
                            || outcome == ProbeOutcome::TargetSelected
                            || outcome == ProbeOutcome::TabStripHidden
                        {
                            shared.note_active(title_before);
                        }
                    }
                    TabLockState::PausedWrongTab => shared.note_paused(),
                    TabLockState::TabClosed => shared.note_closed(),
                    TabLockState::PendingVerify => shared.note_pending(),
                }
                if to != from {
                    tracing::info!(
                        from = %from.name(),
                        to = %to.name(),
                        reason = ?outcome,
                        hwnd = format!("0x{:x}", identity.hwnd),
                        "tab-lock state changed"
                    );
                }
                if outcome == ProbeOutcome::TargetMissing {
                    tracing::info!(
                        consecutive_missing = machine.consecutive_missing_probes(),
                        tab_items_seen = diag.tab_items_seen,
                        state = %to.name(),
                        hwnd = format!("0x{:x}", identity.hwnd),
                        lock_mode = match identity.lock_mode {
                            TabLockMode::RuntimeId => "runtime_id",
                            TabLockMode::TitleFallback => "title_fallback",
                        },
                        "tab-lock probe: locked tab not found in strip"
                    );
                }
            } else {
                let wait_ms = if machine.consecutive_missing_probes() > 0 {
                    150
                } else {
                    175
                };
                wait_for_wake(shared.wake.raw_handle(), wait_ms);
                pump_messages();
            }
        }
        // SAFETY: both hooks are this thread's, installed above;
        // unhooking stops any further callback delivery.
        if !selection_hook.0.is_null() {
            let _ = unsafe { UnhookWinEvent(selection_hook) };
        }
        if !name_hook.0.is_null() {
            let _ = unsafe { UnhookWinEvent(name_hook) };
        }
        CTX.with(|ctx| ctx.set(core::ptr::null()));
        drop(walker);
        drop(automation);
        drop(_com);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Instant {
        // A fixed epoch plus an offset: tests drive the machine on a
        // virtual clock, never on wall time.
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let epoch = EPOCH.get_or_init(Instant::now);
        *epoch + Duration::from_millis(ms)
    }

    #[test]
    fn state_names_and_u8_roundtrip() {
        for (state, byte, name) in [
            (TabLockState::Active, 0u8, "Active"),
            (TabLockState::PendingVerify, 1u8, "PendingVerify"),
            (TabLockState::PausedWrongTab, 2u8, "PausedWrongTab"),
            (TabLockState::TabClosed, 3u8, "TabClosed"),
        ] {
            assert_eq!(state.as_u8(), byte);
            assert_eq!(TabLockState::from_u8(byte), state);
            assert_eq!(state.name(), name);
        }
        assert_eq!(TabLockState::from_u8(99), TabLockState::Active);
    }

    #[test]
    fn hotpath_pending_moves_active_to_pending_only() {
        let mut machine = TabLockStateMachine::new();
        machine.note_hotpath_pending(at(0));
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_eq!(machine.pending_since(), Some(at(0)));
        // A second mismatch while pending does not restart the episode.
        machine.hotpath_mismatch(at(50));
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_eq!(machine.pending_since(), Some(at(0)));
        // Nor does the sync alias from Paused.
        let mut paused = TabLockStateMachine::new();
        paused.on_probe(ProbeOutcome::TargetUnselected, at(0));
        paused.sync_pending(at(10));
        assert_eq!(paused.state(), TabLockState::PausedWrongTab);
    }

    #[test]
    fn pending_then_target_selected_returns_to_active() {
        let mut machine = TabLockStateMachine::new();
        machine.note_hotpath_pending(at(0));
        assert_eq!(
            machine.on_probe(ProbeOutcome::TargetSelected, at(10)),
            TabLockState::Active
        );
        assert_eq!(machine.pending_since(), None);
    }

    #[test]
    fn pending_then_target_unselected_pauses() {
        let mut machine = TabLockStateMachine::new();
        machine.note_hotpath_pending(at(0));
        assert_eq!(
            machine.on_probe(ProbeOutcome::TargetUnselected, at(10)),
            TabLockState::PausedWrongTab
        );
    }

    #[test]
    fn paused_then_target_selected_returns_to_active() {
        let mut machine = TabLockStateMachine::new();
        machine.on_probe(ProbeOutcome::TargetUnselected, at(0));
        assert_eq!(machine.state(), TabLockState::PausedWrongTab);
        assert_eq!(
            machine.on_probe(ProbeOutcome::TargetSelected, at(10)),
            TabLockState::Active
        );
    }

    #[test]
    fn tabstrip_hidden_unpauses_only_non_paused_states() {
        let mut active = TabLockStateMachine::new();
        assert_eq!(
            active.on_probe(ProbeOutcome::TabStripHidden, at(0)),
            TabLockState::Active
        );
        let mut pending = TabLockStateMachine::new();
        pending.note_hotpath_pending(at(0));
        assert_eq!(
            pending.on_probe(ProbeOutcome::TabStripHidden, at(10)),
            TabLockState::Active
        );
        assert_eq!(pending.pending_since(), None);
        let mut paused = TabLockStateMachine::new();
        paused.on_probe(ProbeOutcome::TargetUnselected, at(0));
        assert_eq!(
            paused.on_probe(ProbeOutcome::TabStripHidden, at(10)),
            TabLockState::PausedWrongTab
        );
    }

    #[test]
    fn one_or_two_misses_do_not_close() {
        let mut machine = TabLockStateMachine::new();
        machine.on_probe(ProbeOutcome::TargetMissing, at(0));
        assert_eq!(machine.consecutive_missing_probes(), 1);
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        machine.on_probe(ProbeOutcome::TargetMissing, at(500));
        assert_eq!(machine.consecutive_missing_probes(), 2);
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_ne!(machine.state(), TabLockState::TabClosed);
    }

    #[test]
    fn a_selected_probe_resets_the_miss_counter() {
        let mut machine = TabLockStateMachine::new();
        machine.on_probe(ProbeOutcome::TargetMissing, at(0));
        machine.on_probe(ProbeOutcome::TargetMissing, at(100));
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        machine.on_probe(ProbeOutcome::TargetSelected, at(150));
        assert_eq!(machine.consecutive_missing_probes(), 0);
        assert_eq!(machine.state(), TabLockState::Active);
        machine.on_probe(ProbeOutcome::TargetMissing, at(1000));
        machine.on_probe(ProbeOutcome::TargetMissing, at(1100));
        assert_eq!(machine.consecutive_missing_probes(), 2);
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_ne!(machine.state(), TabLockState::TabClosed);
    }

    #[test]
    fn three_misses_spanning_400ms_close_on_the_third() {
        let mut machine = TabLockStateMachine::new();
        machine.on_probe(ProbeOutcome::TargetMissing, at(0));
        machine.on_probe(ProbeOutcome::TargetMissing, at(100));
        assert_eq!(
            machine.on_probe(ProbeOutcome::TargetMissing, at(450)),
            TabLockState::TabClosed
        );
    }

    #[test]
    fn three_misses_within_400ms_do_not_close_but_the_next_after_does() {
        let mut machine = TabLockStateMachine::new();
        machine.on_probe(ProbeOutcome::TargetMissing, at(0));
        machine.on_probe(ProbeOutcome::TargetMissing, at(100));
        machine.on_probe(ProbeOutcome::TargetMissing, at(200));
        assert_eq!(machine.consecutive_missing_probes(), 3);
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_ne!(machine.state(), TabLockState::TabClosed);
        assert_eq!(
            machine.on_probe(ProbeOutcome::TargetMissing, at(450)),
            TabLockState::TabClosed
        );
    }

    #[test]
    fn minimized_resets_misses_and_never_closes() {
        let mut machine = TabLockStateMachine::new();
        machine.on_probe(ProbeOutcome::TargetMissing, at(0));
        machine.on_probe(ProbeOutcome::TargetMissing, at(100));
        // Fail-closed: the misses moved Active to PendingVerify, and
        // a minimized window resets the counter without moving the
        // state back to Active.
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_eq!(
            machine.on_probe(ProbeOutcome::WindowMinimized, at(150)),
            TabLockState::PendingVerify
        );
        assert_eq!(machine.consecutive_missing_probes(), 0);
        machine.on_probe(ProbeOutcome::TargetMissing, at(1000));
        machine.on_probe(ProbeOutcome::TargetMissing, at(1100));
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_ne!(machine.state(), TabLockState::TabClosed);
        for step in 0..5 {
            machine.on_probe(ProbeOutcome::WindowMinimized, at(1200 + step * 100));
        }
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_eq!(machine.consecutive_missing_probes(), 0);
        assert_ne!(machine.state(), TabLockState::TabClosed);
        assert_eq!(
            machine.on_probe(ProbeOutcome::TargetSelected, at(1800)),
            TabLockState::Active
        );
        let mut pending = TabLockStateMachine::new();
        pending.note_hotpath_pending(at(0));
        pending.on_probe(ProbeOutcome::WindowMinimized, at(10));
        assert_eq!(pending.state(), TabLockState::PendingVerify);
    }

    #[test]
    fn target_missing_fails_closed_immediately_from_active() {
        let mut machine = TabLockStateMachine::new();
        assert_eq!(
            machine.on_probe(ProbeOutcome::TargetMissing, at(0)),
            TabLockState::PendingVerify
        );
        assert_eq!(machine.state(), TabLockState::PendingVerify);
        assert_eq!(machine.consecutive_missing_probes(), 1);
        assert_eq!(machine.pending_since(), Some(at(0)));
        assert!(machine.needs_fast_periodic_probe());
        assert_eq!(
            machine.periodic_probe_interval(),
            Duration::from_millis(150)
        );
        // A paused lock stays paused on an early miss.
        let mut paused = TabLockStateMachine::new();
        paused.on_probe(ProbeOutcome::TargetUnselected, at(0));
        assert_eq!(
            paused.on_probe(ProbeOutcome::TargetMissing, at(10)),
            TabLockState::PausedWrongTab
        );
        assert_eq!(paused.consecutive_missing_probes(), 1);
    }

    #[test]
    fn active_machine_still_has_heartbeat_interval_and_closed_stops_fast_probe() {
        let active = TabLockStateMachine::new();
        assert!(!active.needs_fast_periodic_probe());
        assert_eq!(
            active.periodic_probe_interval(),
            Duration::from_millis(2000)
        );

        let mut paused = TabLockStateMachine::new();
        paused.on_probe(ProbeOutcome::TargetUnselected, at(0));
        assert_eq!(paused.state(), TabLockState::PausedWrongTab);
        assert!(paused.needs_fast_periodic_probe());
        assert_eq!(paused.periodic_probe_interval(), Duration::from_millis(500));
        // An outstanding miss takes precedence over the paused cadence.
        paused.on_probe(ProbeOutcome::TargetMissing, at(10));
        assert_eq!(paused.state(), TabLockState::PausedWrongTab);
        assert_eq!(paused.periodic_probe_interval(), Duration::from_millis(150));

        let mut pending = TabLockStateMachine::new();
        pending.note_hotpath_pending(at(0));
        assert!(pending.needs_fast_periodic_probe());
        assert_eq!(
            pending.periodic_probe_interval(),
            Duration::from_millis(500)
        );

        let mut missing = TabLockStateMachine::new();
        missing.on_probe(ProbeOutcome::TargetMissing, at(0));
        assert!(missing.needs_fast_periodic_probe());
        assert_eq!(
            missing.periodic_probe_interval(),
            Duration::from_millis(150)
        );

        let mut closed = TabLockStateMachine::new();
        closed.on_probe(ProbeOutcome::WindowGone, at(0));
        assert_eq!(closed.state(), TabLockState::TabClosed);
        assert!(!closed.needs_fast_periodic_probe());
        assert_eq!(
            closed.periodic_probe_interval(),
            Duration::from_millis(2000)
        );
    }

    #[test]
    fn transient_errors_change_nothing_in_pending() {
        let mut machine = TabLockStateMachine::new();
        machine.note_hotpath_pending(at(0));
        for step in 0..10 {
            assert_eq!(
                machine.on_probe(ProbeOutcome::TransientError, at(step * 100)),
                TabLockState::PendingVerify
            );
        }
        assert_eq!(machine.consecutive_missing_probes(), 0);
        assert_eq!(machine.pending_since(), Some(at(0)));
    }
    #[test]
    fn window_gone_closes_from_active_pending_and_paused() {
        let mut active = TabLockStateMachine::new();
        assert_eq!(
            active.on_probe(ProbeOutcome::WindowGone, at(0)),
            TabLockState::TabClosed
        );
        let mut pending = TabLockStateMachine::new();
        pending.note_hotpath_pending(at(0));
        assert_eq!(
            pending.on_probe(ProbeOutcome::WindowGone, at(10)),
            TabLockState::TabClosed
        );
        assert_eq!(pending.pending_since(), None);
        let mut paused = TabLockStateMachine::new();
        paused.on_probe(ProbeOutcome::TargetUnselected, at(0));
        assert_eq!(
            paused.on_probe(ProbeOutcome::WindowGone, at(10)),
            TabLockState::TabClosed
        );
    }

    #[test]
    fn closed_is_terminal_for_every_outcome() {
        let mut machine = TabLockStateMachine::new();
        machine.on_probe(ProbeOutcome::WindowGone, at(0));
        for outcome in [
            ProbeOutcome::TargetSelected,
            ProbeOutcome::TargetUnselected,
            ProbeOutcome::TargetMissing,
            ProbeOutcome::TabStripHidden,
            ProbeOutcome::WindowMinimized,
            ProbeOutcome::WindowGone,
            ProbeOutcome::TransientError,
        ] {
            assert_eq!(
                machine.on_probe(outcome, at(100)),
                TabLockState::TabClosed,
                "{outcome:?} must not reopen a closed lock"
            );
        }
        machine.note_hotpath_pending(at(200));
        assert_eq!(machine.state(), TabLockState::TabClosed);
    }

    #[test]
    fn begin_pending_cas_only_wins_from_active() {
        let shared = TabLockShared::new(0x10, vec![65]);
        assert!(shared.begin_pending());
        assert_eq!(shared.state(), TabLockState::PendingVerify);
        assert!(
            !shared.begin_pending(),
            "only the Active winner transitions"
        );
        shared.note_active(vec![66]);
        assert!(shared.begin_pending(), "Active again after note_active");
        shared.note_paused();
        assert!(!shared.begin_pending(), "Paused never begins pending");
        shared.note_closed();
        assert!(!shared.begin_pending(), "Closed never begins pending");
    }

    #[test]
    fn note_active_bumps_version_and_epoch_and_snapshot_refreshes() {
        let shared = TabLockShared::new(0x10, vec![65]);
        let mut cache: Vec<u16> = Vec::new();
        let mut version = 0u64;
        assert!(
            !shared.snapshot_verified_title(&mut cache, &mut version),
            "version 0 already matches the initial snapshot"
        );
        shared.bump_selection_epoch();
        shared.note_active(vec![66, 67]);
        assert_eq!(shared.verified_title_version(), 1);
        assert_eq!(shared.verified_epoch(), shared.selection_epoch());
        assert_eq!(shared.state(), TabLockState::Active);
        assert!(
            shared.snapshot_verified_title(&mut cache, &mut version),
            "a moved version must refresh the cache"
        );
        assert_eq!(cache, vec![66, 67]);
        assert_eq!(version, 1);
        assert!(
            !shared.snapshot_verified_title(&mut cache, &mut version),
            "an unmoved version must not refresh again"
        );
    }

    #[test]
    fn note_pending_only_transitions_from_active() {
        let shared = TabLockShared::new(0x10, vec![]);
        shared.note_pending();
        assert_eq!(shared.state(), TabLockState::PendingVerify);
        assert!(
            !shared.is_probe_needed(),
            "note_pending must not signal a probe"
        );
        shared.note_pending();
        assert_eq!(shared.state(), TabLockState::PendingVerify);
        shared.signal_probe();
        assert!(shared.is_probe_needed());
        assert!(shared.take_probe_needed());
        assert!(!shared.is_probe_needed());

        let paused = TabLockShared::new(0x10, vec![]);
        paused.note_paused();
        paused.note_pending();
        assert_eq!(paused.state(), TabLockState::PausedWrongTab);

        let closed = TabLockShared::new(0x10, vec![]);
        closed.note_closed();
        closed.note_pending();
        assert_eq!(closed.state(), TabLockState::TabClosed);
    }

    #[test]
    fn signal_and_take_probe_needed_hand_off_exactly_once() {
        let shared = TabLockShared::new(0x10, vec![]);
        assert!(!shared.take_probe_needed());
        shared.signal_probe();
        assert!(shared.take_probe_needed());
        assert!(!shared.take_probe_needed(), "the signal is consumed once");
        assert!(shared.begin_pending(), "begin_pending also signals");
        assert!(shared.take_probe_needed());
    }

    #[test]
    fn shared_paused_and_closed_read_back() {
        let shared = TabLockShared::new(0x10, vec![]);
        assert_eq!(shared.target_hwnd(), 0x10);
        assert!(!shared.is_paused() && !shared.is_closed());
        shared.note_paused();
        assert!(shared.is_paused());
        shared.note_closed();
        assert!(shared.is_closed());
        assert_eq!(shared.state(), TabLockState::TabClosed);
    }

    #[test]
    fn rect_covers_monitor_handles_exact_chromium_minus_one_and_normal_window() {
        assert!(rect_covers_monitor((0, 0, 1920, 1080), (0, 0, 1920, 1080)));
        assert!(rect_covers_monitor((0, 0, 1920, 1079), (0, 0, 1920, 1080)));
        assert!(!rect_covers_monitor((0, 0, 1920, 1020), (0, 0, 1920, 1080)));
        assert!(!rect_covers_monitor(
            (100, 100, 800, 600),
            (0, 0, 1920, 1080)
        ));
        assert!(!rect_covers_monitor((0, 0, 1920, 1080), (0, 0, 0, 0)));
        assert!(rect_covers_monitor(
            (-1920, 0, 0, 1079),
            (-1920, 0, 0, 1080)
        ));
    }

    #[test]
    fn guard_stop_requests_shutdown_and_joins_nothing() {
        let shared = TabLockShared::new(0x10, vec![]);
        let guard = TabLockGuard {
            handle: None,
            wake: shared.wake.clone(),
            shared: Arc::clone(&shared),
        };
        guard.stop();
        assert!(shared.is_shutdown());
    }

    #[cfg(not(all(windows, feature = "screen-wgc")))]
    #[test]
    fn start_tab_lock_on_a_stub_build_spawns_nothing() {
        let identity =
            crate::window_tabs::TabLockIdentity::new(0x10, 7, "Chrome", "Inbox", vec![1]);
        let (shared, guard) = start_tab_lock(identity, vec![73]);
        assert_eq!(shared.state(), TabLockState::Active);
        assert_eq!(shared.target_hwnd(), 0x10);
        guard.stop();
        assert!(shared.is_shutdown());
    }
}
