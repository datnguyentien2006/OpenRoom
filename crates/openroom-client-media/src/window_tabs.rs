//! Browser tabs, by UI Automation: which tabs a browser window has, and
//! activating one of them.
//!
//! A picker row that says "Chrome — Gmail" is a window share with a tab
//! activated first: Windows Graphics Capture captures the window, and the
//! tab is the browser's own choice inside it. This module is the media-side
//! half of that — enumerate the open tabs of the browser windows the picker
//! already found, and select one on request. The pure half
//! ([`browser_name_for`], `pick_tab`) is ungated and tested everywhere; the
//! UIA half is real only under `#[cfg(all(windows, feature = "screen-wgc"))]`
//! (the same gate as `crate::screen_wgc`) and a stub (empty / `Err`)
//! everywhere else.
//!
//! # Threading
//!
//! [`enumerate_browser_tabs`] spawns its own worker thread and joins it, so
//! the caller may be any thread — but it must **not** be called on the UI
//! thread: the join blocks the caller for the walk (bounded, below), and the
//! desktop calls it through its perform/background path instead.
//! [`activate_browser_tab`] is synchronous on the caller's thread and its
//! contract is the mirror image: call it from a background thread, never the
//! UI thread.
//!
//! # Budgets and pruning
//!
//! UIA walks are cross-process calls into the browser; an unbounded walk of a
//! web page's accessibility tree would hang a picker. Enumeration therefore
//! runs a ControlViewWalker BFS per window with a 200 ms per-window deadline,
//! a 600 ms total deadline, `MAX_DEPTH` 14 and 600 nodes per window (counted
//! as popped plus queued, checked between nodes). Document elements and the
//! render-widget panes (`Chrome_RenderWidgetHostHWND`, `Intermediate D3D
//! Window`) are pruned — a page's contents are never descended into — and a
//! collected TabItem's children are never descended into either. Activation
//! re-walks with the same pruning under a 1000 ms deadline. A window whose
//! element cannot be opened is skipped silently.

/// One open tab of one browser window, as the picker rows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserTabInfo {
    /// The browser window's handle (the same `hwnd` the input carried).
    pub hwnd: u64,
    /// The browser's display name ([`browser_name_for`]'s result).
    pub browser_name: String,
    /// The window's title, as handed in.
    pub window_title: String,
    /// The tab's own title (its UIA `CurrentName`), one line as read.
    pub tab_title: String,
    /// The tab's order among the collected tabs of this window, 0-based.
    pub tab_index: usize,
    /// The tab element's UIA runtime id, or empty when it could not be read.
    /// This is the stable identity [`activate_browser_tab`] matches first.
    pub runtime_id: Vec<i32>,
    /// Whether the browser shows this tab now (SelectionItem `IsSelected`).
    pub is_active: bool,
}

/// The browser a window belongs to, from its process and class names.
///
/// The process name decides first, case-insensitively, on the executable
/// file name: `chrome.exe` → "Chrome", `brave.exe` → "Brave", `msedge.exe`
/// → "Edge", `vivaldi.exe` → "Vivaldi", `opera.exe` → "Opera", `arc.exe` →
/// "Arc", `chromium.exe` → "Chromium", `firefox.exe` → "Firefox", `zen.exe`
/// → "Zen", `librewolf.exe` → "LibreWolf", `waterfox.exe` → "Waterfox".
/// A full image path also matches (only its file name is compared).
///
/// The class name is only a fallback, and only when the process name
/// identified no browser (empty — the backend's "could not learn it" — or
/// unrecognised): `Chrome_WidgetWin_1` → "Chrome",
/// `MozillaWindowClass` → "Firefox". A known process always wins over the
/// class, so a Firefox window is never mislabelled Chrome by a shared class.
pub fn browser_name_for(process_name: &str, class_name: &str) -> Option<&'static str> {
    let base = process_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(process_name);
    let by_process = match base.to_ascii_lowercase().as_str() {
        "chrome.exe" => Some("Chrome"),
        "brave.exe" => Some("Brave"),
        "msedge.exe" => Some("Edge"),
        "vivaldi.exe" => Some("Vivaldi"),
        "opera.exe" => Some("Opera"),
        "arc.exe" => Some("Arc"),
        "chromium.exe" => Some("Chromium"),
        "firefox.exe" => Some("Firefox"),
        "zen.exe" => Some("Zen"),
        "librewolf.exe" => Some("LibreWolf"),
        "waterfox.exe" => Some("Waterfox"),
        _ => None,
    };
    match by_process {
        Some(name) => Some(name),
        None => match class_name {
            "Chrome_WidgetWin_1" => Some("Chrome"),
            "MozillaWindowClass" => Some("Firefox"),
            _ => None,
        },
    }
}

/// Which candidate tab matches the wanted identity, in fallback order:
/// exact runtime id first, then tab index, then title. Returns the
/// candidate's position in `tabs`.
///
/// `tabs` is `(tab_index, title, runtime_id, payload)` per candidate; the
/// payload is generic so the real walk can carry its UIA element and a test
/// can carry a plain marker. An empty wanted runtime id never matches —
/// an unread runtime id is "unknown", not an identity several tabs share —
/// so the pick falls through to index and title.
#[cfg_attr(not(all(windows, feature = "screen-wgc")), allow(dead_code))] // imp::activate is its only production caller; the ungated unit test exercises it on stub builds
pub(crate) fn pick_tab<T>(
    tabs: &[(usize, &str, &[i32], T)],
    runtime_id: &[i32],
    tab_index: usize,
    tab_title: &str,
) -> Option<usize> {
    let by_runtime = if runtime_id.is_empty() {
        None
    } else {
        tabs.iter().position(|(_, _, rid, _)| *rid == runtime_id)
    };
    if let Some(pos) = by_runtime {
        return Some(pos);
    }
    if let Some(pos) = tabs.iter().position(|(index, _, _, _)| *index == tab_index) {
        return Some(pos);
    }
    tabs.iter().position(|(_, title, _, _)| *title == tab_title)
}

/// The tabs open in each browser window among `windows`, in input order.
///
/// Each input is `(hwnd, title, process_name, class_name)` — a window row's
/// facts. Windows [`browser_name_for`] does not recognise are filtered out
/// before any thread is spawned. This spawns **one** worker thread for the
/// whole enumeration (COM is initialised there, MTA) and joins it; the
/// budgets in the module doc bound the walk, checked between nodes.
///
/// **Must not be called on the UI thread** — the join blocks the caller.
pub fn enumerate_browser_tabs(windows: &[(u64, String, String, String)]) -> Vec<BrowserTabInfo> {
    let filtered: Vec<(u64, String, &'static str)> = windows
        .iter()
        .filter_map(|(hwnd, title, process_name, class_name)| {
            browser_name_for(process_name, class_name)
                .map(|browser| (*hwnd, title.clone(), browser))
        })
        .collect();
    if filtered.is_empty() {
        return Vec::new();
    }
    #[cfg(all(windows, feature = "screen-wgc"))]
    {
        imp::enumerate_filtered(filtered)
    }
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    {
        let _ = filtered;
        Vec::new()
    }
}

/// Activate one browser tab: select it in its window.
///
/// Synchronous — call this from a background thread, never the UI thread.
/// The window is re-walked under the module doc's pruning and budgets
/// (1000 ms deadline), the wanted tab is picked by `pick_tab`'s fallback
/// order (runtime id, then index, then title), and its SelectionItem
/// pattern is asked to `Select()` first, its Invoke pattern to `Invoke()`
/// second. Returns `"selection"` or `"invoke"` naming the pattern that
/// worked.
pub fn activate_browser_tab(
    hwnd: u64,
    runtime_id: &[i32],
    tab_index: usize,
    tab_title: &str,
) -> Result<&'static str, String> {
    #[cfg(all(windows, feature = "screen-wgc"))]
    {
        imp::activate(hwnd, runtime_id, tab_index, tab_title)
    }
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    {
        let _ = (hwnd, runtime_id, tab_index, tab_title);
        Err("browser tab activation needs a Windows build with the `screen-wgc` feature".into())
    }
}

/// How a locked tab is recognised again after it stops being the active one.
///
/// A runtime id is the strong identity (it names one tab element, not a
/// title two tabs can share); a normalized title is the fallback for when
/// enumeration could not read one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabLockMode {
    /// Match by the tab element's UIA runtime id.
    RuntimeId,
    /// Match by normalized tab title ([`normalize_tab_name`]).
    TitleFallback,
}

/// The identity a tab lock guards: one tab of one browser window.
///
/// Built once from the enumeration row ([`BrowserTabInfo`]) plus the
/// window's pid, then handed to the lock ([`crate::tab_lock`]) and to
/// [`reactivate_locked_tab`]. `runtime_id` is `Some` exactly in
/// [`TabLockMode::RuntimeId`] mode; `normalized_tab_name` is the title
/// fallback's comparison form, computed once here so a re-walk compares
/// like with like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabLockIdentity {
    pub hwnd: u64,
    pub pid: u32,
    pub browser_name: String,
    pub runtime_id: Option<Vec<i32>>,
    pub lock_mode: TabLockMode,
    pub initial_tab_name: String,
    pub normalized_tab_name: String,
}

impl TabLockIdentity {
    /// Build an identity from an enumeration row. A non-empty
    /// `runtime_id` selects [`TabLockMode::RuntimeId`] (stored as
    /// `Some`); an empty one selects [`TabLockMode::TitleFallback`].
    pub fn new(
        hwnd: u64,
        pid: u32,
        browser_name: &str,
        tab_title: &str,
        runtime_id: Vec<i32>,
    ) -> Self {
        let (runtime_id, lock_mode) = if runtime_id.is_empty() {
            (None, TabLockMode::TitleFallback)
        } else {
            (Some(runtime_id), TabLockMode::RuntimeId)
        };
        Self {
            hwnd,
            pid,
            browser_name: browser_name.to_string(),
            runtime_id,
            lock_mode,
            initial_tab_name: tab_title.to_string(),
            normalized_tab_name: normalize_tab_name(tab_title),
        }
    }
}

/// A tab title with Chromium's trailing dynamic annotations stripped.
///
/// Browsers append state to the tab title — " - Audio playing", " - Audio
/// muted", Vietnamese " - Phát âm thanh" / " - Đã tắt tiếng", and memory
/// reports like " - Memory usage - 123 MB" / " - High memory usage - 2048
/// MB". A lock comparing titles across time must not see those as a
/// different tab, so this repeatedly strips a trailing annotation
/// (case-insensitively) until none remains, then trims whitespace and any
/// dangling " -" remnant. A title that merely contains "Memory" mid-string
/// is untouched: the memory form only strips when the string ends with
/// "… - NNN MB" after the memory phrase.
pub fn normalize_tab_name(name: &str) -> String {
    let mut result = name.trim().to_string();
    loop {
        // Lowercase with a per-char offset map: lowercasing can
        // change byte lengths (U+212A KELVIN SIGN -> 'k', 3 -> 1
        // byte), so cuts found in the lowercase copy must be
        // translated back to `result` offsets — applying them
        // directly would eat real characters.
        let mut lower = String::with_capacity(result.len());
        let mut lower_starts: Vec<usize> = Vec::new();
        let mut orig_starts: Vec<usize> = Vec::new();
        for (orig_pos, ch) in result.char_indices() {
            lower_starts.push(lower.len());
            orig_starts.push(orig_pos);
            lower.extend(ch.to_lowercase());
        }
        let result_len = result.len();
        let orig_at = |lower_pos: usize| -> usize {
            match lower_starts.binary_search(&lower_pos) {
                Ok(i) => orig_starts[i],
                // End of string, or inside one char's lowercase
                // expansion: the containing char's original offset
                // (end when past the last char).
                Err(i) if i >= orig_starts.len() => result_len,
                Err(i) => orig_starts[i],
            }
        };
        let mut stripped = false;
        for phrase in [" - memory usage - ", " - high memory usage - "] {
            if let Some(pos) = lower.rfind(phrase) {
                let tail = lower[pos + phrase.len()..].trim_end();
                if tail.ends_with("mb") {
                    result.truncate(orig_at(pos));
                    stripped = true;
                    break;
                }
            }
        }
        if stripped {
            result = result.trim_end().to_string();
            continue;
        }
        for suffix in [
            " - audio playing",
            " - audio muted",
            " - phát âm thanh",
            " - đã tắt tiếng",
        ] {
            if lower.ends_with(suffix) {
                result.truncate(orig_at(lower.len() - suffix.len()));
                stripped = true;
                break;
            }
        }
        if stripped {
            result = result.trim_end().to_string();
            continue;
        }
        break;
    }
    loop {
        let trimmed = result.trim_end();
        match trimmed.strip_suffix('-') {
            Some(without_dash) => result = without_dash.trim_end().to_string(),
            None => {
                result = trimmed.to_string();
                break;
            }
        }
    }
    result.trim().to_string()
}

/// Parse a `OPENROOM_TAB_LOCK` value: whether the tab lock is on. Pure, beside
/// the other env seams, so the gate is unit-tested without touching the
/// process environment. Only the explicit off spellings (`0`, `false`,
/// `no`, `off`, any case, padded) disable it; unset, empty, `1`, `true`,
/// `yes`, `on`, and anything else keep the shipped default of enabled.
pub fn parse_tab_lock_enabled(value: Option<&str>) -> bool {
    let Some(raw) = value else {
        return true;
    };
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Whether the tab lock is currently enabled, read from the process
/// environment (see [`parse_tab_lock_enabled`]).
pub fn tab_lock_enabled_from_env() -> bool {
    parse_tab_lock_enabled(std::env::var("OPENROOM_TAB_LOCK").ok().as_deref())
}

/// The process that owns `hwnd` (`GetWindowThreadProcessId`), or 0 when
/// the handle names no window or this build has no Win32 backend. The tab
/// lock scopes its WinEvent hooks to this pid.
pub fn pid_for_hwnd(hwnd: u64) -> u32 {
    #[cfg(all(windows, feature = "screen-wgc"))]
    {
        imp::pid_for_hwnd(hwnd)
    }
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    {
        let _ = hwnd;
        0
    }
}

/// The window's verified title as raw UTF-16 (no NUL): poll
/// `GetWindowTextW` every 10-15 ms until two consecutive reads agree or
/// ~120 ms elapse, then return the last read. The settle absorbs a title
/// the browser is still rewriting at share-open time, so the lock's
/// verified title is the stable one. Off the real build this is empty.
pub fn settle_verified_title(hwnd: u64) -> Vec<u16> {
    #[cfg(all(windows, feature = "screen-wgc"))]
    {
        imp::settle_verified_title(hwnd)
    }
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    {
        let _ = hwnd;
        Vec::new()
    }
}

/// Re-select the locked tab in its window (the recovery verb): re-walk
/// the window's tabs, pick by runtime id in [`TabLockMode::RuntimeId`]
/// mode or by normalized title otherwise, ask it to `Select()` (Invoke
/// fallback), then bring the window to the front (see
/// [`bring_window_to_front`]). Returns whether the tab was selected and
/// the window raised. Synchronous — call from a background thread only,
/// never the UI thread (it opens COM and walks UIA). Off the real build
/// this is `false`.
pub fn reactivate_locked_tab(identity: &TabLockIdentity) -> bool {
    #[cfg(all(windows, feature = "screen-wgc"))]
    {
        imp::reactivate_locked_tab(identity)
    }
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    {
        let _ = identity;
        false
    }
}
/// Bring a window to the front: restore it when minimized, raise it above
/// its peers and put it in the foreground. Synchronous, like
/// activate_browser_tab — call it from a background thread, never the
/// UI thread. A handle that names no window is simply ignored by the
/// platform calls. Off the real build this is a no-op.
pub fn bring_window_to_front(hwnd: u64) {
    #[cfg(all(windows, feature = "screen-wgc"))]
    {
        imp::bring_to_front(hwnd);
    }
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    {
        let _ = hwnd;
    }
}

/// The real UIA walk. Present only under the same gate as `screen_wgc`.
#[cfg(all(windows, feature = "screen-wgc"))]
mod imp {
    use super::*;
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    /// How deep the UIA walk descends below a browser window's root element.
    const MAX_DEPTH: usize = 14;
    /// The most nodes one window's walk visits (popped plus queued).
    const MAX_NODES_PER_WINDOW: usize = 600;
    /// The per-window walk deadline in `enumerate_browser_tabs`.
    const PER_WINDOW_BUDGET: Duration = Duration::from_millis(200);
    /// The whole-enumeration deadline in `enumerate_browser_tabs`.
    const TOTAL_BUDGET: Duration = Duration::from_millis(600);
    /// The re-walk deadline in `activate_browser_tab`.
    const ACTIVATE_BUDGET: Duration = Duration::from_millis(1000);

    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, SAFEARRAY,
    };
    use windows::Win32::System::Ole::{
        SafeArrayAccessData, SafeArrayDestroy, SafeArrayUnaccessData,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
        IUIAutomationSelectionItemPattern, IUIAutomationTreeWalker, UIA_DocumentControlTypeId,
        UIA_InvokePatternId, UIA_PaneControlTypeId, UIA_SelectionItemPatternId,
        UIA_TabItemControlTypeId,
    };
    use windows::core::{HRESULT, IUnknown};

    /// A thread's COM apartment, mirroring `screen_wgc::ComApartment`:
    /// S_FALSE (already initialised) and RPC_E_CHANGED_MODE (already up in
    /// another mode) are both usable and neither is ours to uninitialize, so
    /// the flag records whether this call did the init.
    struct ComApartment {
        uninit: bool,
    }

    impl ComApartment {
        fn init() -> Result<Self, String> {
            // SAFETY: CoInitializeEx on this thread with no pointer argument;
            // the HRESULT contract is the documented one `screen_wgc` uses.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == HRESULT(0x8001_0106u32 as i32) {
                // RPC_E_CHANGED_MODE: COM is already up on this thread in
                // another mode. Usable; not ours to uninitialize.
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

    /// The one `CUIAutomation` instance a walk creates.
    fn automation() -> Result<IUIAutomation, String> {
        // SAFETY: CoCreateInstance for the documented UIA coclass with no
        // outer unknown, in-proc server, on a COM-initialised thread.
        // SAFETY: as above.
        unsafe { CoCreateInstance(&CUIAutomation, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("creating UI Automation failed: {e}"))
    }

    /// A tab as the walk collects it, element attached for activation.
    struct RawTab {
        element: IUIAutomationElement,
        title: String,
        tab_index: usize,
        runtime_id: Vec<i32>,
        is_active: bool,
    }

    fn element_name(element: &IUIAutomationElement) -> String {
        // SAFETY: CurrentName is the documented property read; a failure is
        // an empty name, which the caller treats as "not a usable tab".
        unsafe { element.CurrentName() }
            .map(|name| name.to_string())
            .unwrap_or_default()
    }

    fn element_class_name(element: &IUIAutomationElement) -> String {
        // SAFETY: CurrentClassName is the documented property read.
        unsafe { element.CurrentClassName() }
            .map(|name| name.to_string())
            .unwrap_or_default()
    }

    fn element_control_type(element: &IUIAutomationElement) -> i32 {
        // SAFETY: CurrentControlType is the documented property read.
        unsafe { element.CurrentControlType() }
            .map(|control| control.0)
            .unwrap_or_default()
    }

    /// Whether this tab is the browser's active one, via its SelectionItem
    /// pattern. Any failure (no pattern, a dead element) is "not active":
    /// the label simply does not claim a tab the browser did not name.
    fn tab_is_active(element: &IUIAutomationElement) -> bool {
        // SAFETY: GetCurrentPatternAs with the documented SelectionItem
        // pattern id; the returned interface is owned by `pattern`.
        let pattern = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            )
        };
        match pattern {
            // SAFETY: CurrentIsSelected on the live pattern interface above.
            Ok(pattern) => unsafe { pattern.CurrentIsSelected() }
                .map(|selected| selected.as_bool())
                .unwrap_or(false),
            Err(_) => false,
        }
    }

    /// Copy a `GetRuntimeId` SAFEARRAY of `i32` into a `Vec`, then destroy it.
    ///
    /// The array must be one-dimensional with 4-byte elements
    /// (`cbElements == 4`); anything else — or an access failure — yields an
    /// empty id. The count is also capped: a runtime id is a handful of
    /// ints, and a corrupt descriptor must not steer a copy off the array.
    fn read_runtime_id(element: &IUIAutomationElement) -> Vec<i32> {
        // SAFETY: GetRuntimeId returns an owned SAFEARRAY the caller must
        // destroy; the null case is checked in `read_safearray_i32`.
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
        // GetRuntimeId. Reading its descriptor fields is sound until the
        // SafeArrayDestroy below, which runs on every path out of here.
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
        // i32 (cbElements == 4 and count == rgsabound[0].cElements, both read
        // from the live descriptor above), valid until the
        // SafeArrayUnaccessData below. The copy completes before unlocking.
        let values =
            unsafe { std::slice::from_raw_parts(pv as *const i32, count as usize) }.to_vec();
        let _ = unsafe { SafeArrayUnaccessData(psa) };
        let _ = unsafe { SafeArrayDestroy(psa) };
        values
    }

    /// Ask a tab element to become the active tab: SelectionItem
    /// `Select()` first, Invoke pattern `Invoke()` second. Returns
    /// `"selection"` or `"invoke"` naming the pattern that worked, or
    /// `None` when neither did. [`activate`] reports that name to its
    /// caller; [`reactivate_locked_tab`](super::reactivate_locked_tab)'s
    /// body only needs the verdict, through [`select_element`].
    fn select_element_kind(element: &IUIAutomationElement) -> Option<&'static str> {
        // SelectionItem first: it is the tab strip's own verb.
        // SAFETY: GetCurrentPatternAs with the documented pattern id.
        let selection = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            )
        };
        if let Ok(pattern) = selection {
            // SAFETY: Select() on the live SelectionItem pattern above.
            if unsafe { pattern.Select() }.is_ok() {
                return Some("selection");
            }
        }
        // SAFETY: GetCurrentPatternAs with the documented pattern id.
        let invoke = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        };
        if let Ok(pattern) = invoke {
            // SAFETY: Invoke() on the live Invoke pattern above.
            if unsafe { pattern.Invoke() }.is_ok() {
                return Some("invoke");
            }
        }
        None
    }

    /// Whether [`select_element_kind`] selected the tab (either pattern).
    fn select_element(element: &IUIAutomationElement) -> bool {
        select_element_kind(element).is_some()
    }
    /// Walk one browser window's control view (BFS) collecting its tabs.
    ///
    /// See the module doc for the pruning and budgets. The deadline and node
    /// budget are checked between nodes — including between siblings — so a
    /// single cross-process call is the worst overshoot, never an unbounded
    /// walk. Returns whatever tabs were collected before a budget ran out.
    fn walk_tabs(
        automation: &IUIAutomation,
        walker: &IUIAutomationTreeWalker,
        hwnd: u64,
        deadline: Instant,
    ) -> Vec<RawTab> {
        // SAFETY: `hwnd` is the picker's window handle; ElementFromHandle is
        // the documented way to root a UIA walk at it.
        let root = match unsafe {
            automation.ElementFromHandle(HWND(hwnd as usize as *mut core::ffi::c_void))
        } {
            Ok(root) => root,
            Err(_) => return Vec::new(),
        };
        let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
        queue.push_back((root, 0));
        let mut tabs: Vec<RawTab> = Vec::new();
        let mut visited = 0usize;
        'walk: while let Some((element, depth)) = queue.pop_front() {
            if visited >= MAX_NODES_PER_WINDOW || Instant::now() >= deadline {
                break;
            }
            visited += 1;
            let control_type = element_control_type(&element);
            // Prune: never descend into a web document.
            if control_type == UIA_DocumentControlTypeId.0 {
                continue;
            }
            // Prune the render surface: a page's pixels have no tabs.
            if control_type == UIA_PaneControlTypeId.0 {
                let class_name = element_class_name(&element);
                if matches!(
                    class_name.as_str(),
                    "Chrome_RenderWidgetHostHWND" | "Intermediate D3D Window"
                ) {
                    continue;
                }
            }
            if control_type == UIA_TabItemControlTypeId.0 {
                let title = element_name(&element);
                if !title.trim().is_empty() {
                    let tab_index = tabs.len();
                    tabs.push(RawTab {
                        runtime_id: read_runtime_id(&element),
                        is_active: tab_is_active(&element),
                        element,
                        title,
                        tab_index,
                    });
                }
                // Never descend into a TabItem's children.
                continue;
            }
            if depth >= MAX_DEPTH {
                continue;
            }
            // SAFETY: GetFirstChildElement/GetNextSiblingElement are the
            // documented ControlViewWalker traversals; Err ends the level.
            let mut child = match unsafe { walker.GetFirstChildElement(&element) } {
                Ok(child) => child,
                Err(_) => continue,
            };
            loop {
                if visited + queue.len() >= MAX_NODES_PER_WINDOW || Instant::now() >= deadline {
                    break 'walk;
                }
                queue.push_back((child.clone(), depth + 1));
                // SAFETY: as above, the next-sibling traversal.
                match unsafe { walker.GetNextSiblingElement(&child) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
        tabs
    }

    /// [`enumerate_browser_tabs`]'s walk, on its spawned thread: COM up
    /// (MTA), one automation instance, per-window and total deadlines.
    pub(super) fn enumerate_filtered(
        filtered: Vec<(u64, String, &'static str)>,
    ) -> Vec<BrowserTabInfo> {
        std::thread::spawn(move || {
            let total_deadline = Instant::now() + TOTAL_BUDGET;
            let Ok(_com) = ComApartment::init() else {
                return Vec::new();
            };
            let automation = match automation() {
                Ok(automation) => automation,
                Err(_) => return Vec::new(),
            };
            // SAFETY: ControlViewWalker on the live automation instance.
            let walker = match unsafe { automation.ControlViewWalker() } {
                Ok(walker) => walker,
                Err(_) => return Vec::new(),
            };
            let mut out = Vec::new();
            for (hwnd, window_title, browser_name) in filtered {
                if Instant::now() >= total_deadline {
                    break;
                }
                let window_deadline = (Instant::now() + PER_WINDOW_BUDGET).min(total_deadline);
                for tab in walk_tabs(&automation, &walker, hwnd, window_deadline) {
                    out.push(BrowserTabInfo {
                        hwnd,
                        browser_name: browser_name.to_string(),
                        window_title: window_title.clone(),
                        tab_title: tab.title,
                        tab_index: tab.tab_index,
                        runtime_id: tab.runtime_id,
                        is_active: tab.is_active,
                    });
                }
            }
            out
        })
        .join()
        .unwrap_or_default()
    }

    /// [`activate_browser_tab`]'s body, on the caller's (background) thread.
    pub(super) fn activate(
        hwnd: u64,
        runtime_id: &[i32],
        tab_index: usize,
        tab_title: &str,
    ) -> Result<&'static str, String> {
        let _com = ComApartment::init()?;
        let automation = automation()?;
        // SAFETY: ControlViewWalker on the live automation instance.
        let walker = unsafe { automation.ControlViewWalker() }
            .map_err(|e| format!("creating the UIA control walker failed: {e}"))?;
        let deadline = Instant::now() + ACTIVATE_BUDGET;
        let tabs = walk_tabs(&automation, &walker, hwnd, deadline);
        let candidates: Vec<(usize, &str, &[i32], usize)> = tabs
            .iter()
            .enumerate()
            .map(|(pos, tab)| {
                (
                    tab.tab_index,
                    tab.title.as_str(),
                    tab.runtime_id.as_slice(),
                    pos,
                )
            })
            .collect();
        let Some(pos) = super::pick_tab(&candidates, runtime_id, tab_index, tab_title) else {
            return Err(format!(
                "no browser tab {tab_title:?} (index {tab_index}) in window {hwnd:#x}"
            ));
        };
        let element = tabs[pos].element.clone();
        match select_element_kind(&element) {
            Some(kind) => Ok(kind),
            None => Err(format!(
                "tab {tab_title:?} in window {hwnd:#x} exposes neither a working \
                 SelectionItem nor Invoke pattern"
            )),
        }
    }

    /// bring_window_to_front's body, on the caller's (background) thread.
    pub(super) fn bring_to_front(hwnd: u64) {
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
        };
        let window = HWND(hwnd as usize as *mut core::ffi::c_void);
        // SAFETY: window is the handle the caller picked to share; the
        // calls below only read or rearrange that window, and a handle
        // naming no window is refused by each of them.
        if unsafe { IsIconic(window) }.as_bool() {
            // SAFETY: SW_RESTORE un-minimizes the window so it can be
            // raised and captured; the BOOL reply is advisory only.
            let _ = unsafe { ShowWindow(window, SW_RESTORE) };
        }
        // SAFETY: raising the caller's own picked window; in the windows
        // 0.62 projection this call reports through Result, whose verdict
        // changes nothing here.
        let _ = unsafe { BringWindowToTop(window) };
        // SAFETY: putting the caller's picked window in the foreground;
        // the BOOL reply is advisory only.
        let _ = unsafe { SetForegroundWindow(window) };
    }
    /// [`super::pid_for_hwnd`]'s body, on the caller's thread.
    pub(super) fn pid_for_hwnd(hwnd: u64) -> u32 {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

        let window = HWND(hwnd as usize as *mut core::ffi::c_void);
        let mut process_id: u32 = 0;
        // SAFETY: `window` is the caller's handle and `process_id` is a
        // live out-parameter; a handle naming no window leaves it 0.
        unsafe { GetWindowThreadProcessId(window, Some(&mut process_id)) };
        process_id
    }

    /// [`super::settle_verified_title`]'s body, on the caller's thread.
    pub(super) fn settle_verified_title(hwnd: u64) -> Vec<u16> {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

        let window = HWND(hwnd as usize as *mut core::ffi::c_void);
        let started = Instant::now();
        let mut previous: Option<Vec<u16>> = None;
        loop {
            let mut buffer = [0u16; 512];
            // SAFETY: `window` is the caller's handle and `buffer` is a
            // writable 512-unit array the call fills (NUL-terminated);
            // the return is the character count written.
            let written = unsafe { GetWindowTextW(window, &mut buffer) };
            let count = if written <= 0 {
                0
            } else {
                (written as usize).min(buffer.len())
            };
            let current = buffer[..count].to_vec();
            if previous.as_deref() == Some(current.as_slice()) {
                return current;
            }
            previous = Some(current);
            if started.elapsed() >= Duration::from_millis(120) {
                return previous.unwrap_or_default();
            }
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    /// [`super::reactivate_locked_tab`]'s body, on the caller's
    /// (background) thread.
    pub(super) fn reactivate_locked_tab(identity: &TabLockIdentity) -> bool {
        let Ok(_com) = ComApartment::init() else {
            return false;
        };
        let automation = match automation() {
            Ok(automation) => automation,
            Err(_) => return false,
        };
        // SAFETY: ControlViewWalker on the live automation instance.
        let walker = match unsafe { automation.ControlViewWalker() } {
            Ok(walker) => walker,
            Err(_) => return false,
        };
        let deadline = Instant::now() + ACTIVATE_BUDGET;
        let tabs = walk_tabs(&automation, &walker, identity.hwnd, deadline);
        let found = tabs.iter().find(|tab| match identity.lock_mode {
            TabLockMode::RuntimeId => identity
                .runtime_id
                .as_ref()
                .is_some_and(|want| !want.is_empty() && tab.runtime_id == *want),
            TabLockMode::TitleFallback => {
                normalize_tab_name(&tab.title) == identity.normalized_tab_name
            }
        });
        let Some(tab) = found else {
            return false;
        };
        if !select_element(&tab.element) {
            return false;
        }
        bring_to_front(identity.hwnd);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_name_for_matches_the_exe_table_case_insensitively() {
        for (exe, name) in [
            ("chrome.exe", "Chrome"),
            ("brave.exe", "Brave"),
            ("msedge.exe", "Edge"),
            ("vivaldi.exe", "Vivaldi"),
            ("opera.exe", "Opera"),
            ("arc.exe", "Arc"),
            ("chromium.exe", "Chromium"),
            ("firefox.exe", "Firefox"),
            ("zen.exe", "Zen"),
            ("librewolf.exe", "LibreWolf"),
            ("waterfox.exe", "Waterfox"),
        ] {
            assert_eq!(browser_name_for(exe, ""), Some(name), "{exe}");
            assert_eq!(
                browser_name_for(&exe.to_ascii_uppercase(), ""),
                Some(name),
                "uppercase {exe}"
            );
        }
        // A full image path matches on its file name.
        assert_eq!(
            browser_name_for(r"C:\Program Files\Google\Chrome\Application\chrome.exe", ""),
            Some("Chrome")
        );
        assert_eq!(
            browser_name_for("C:/Program Files/Mozilla Firefox/firefox.exe", ""),
            Some("Firefox")
        );
    }

    #[test]
    fn browser_name_for_falls_back_to_class_only_for_an_unknown_process() {
        // Empty process name (the backend's "could not learn it"): class decides.
        assert_eq!(browser_name_for("", "Chrome_WidgetWin_1"), Some("Chrome"));
        assert_eq!(browser_name_for("", "MozillaWindowClass"), Some("Firefox"));
        // An unrecognised process also falls back to the class.
        assert_eq!(
            browser_name_for("somefork.exe", "Chrome_WidgetWin_1"),
            Some("Chrome")
        );
        // A known process always wins over the class — no mislabelling.
        assert_eq!(
            browser_name_for("firefox.exe", "Chrome_WidgetWin_1"),
            Some("Firefox")
        );
        assert_eq!(
            browser_name_for("chrome.exe", "MozillaWindowClass"),
            Some("Chrome")
        );
        // Neither side recognises the window.
        assert_eq!(browser_name_for("notepad.exe", "Notepad"), None);
        assert_eq!(browser_name_for("", ""), None);
    }

    #[test]
    fn pick_tab_prefers_runtime_id_then_index_then_title() {
        let rid_a = [1, 2, 3];
        let rid_b = [4, 5];
        let rid_empty: [i32; 0] = [];
        // (tab_index, title, runtime_id, payload)
        let tabs: Vec<(usize, &str, &[i32], usize)> = vec![
            (0, "Inbox", &rid_a, 100),
            (1, "Calendar", &rid_b, 101),
            (2, "Docs", &rid_empty, 102),
        ];
        // Runtime id beats both a contradicting index and title.
        assert_eq!(pick_tab(&tabs, &rid_b, 0, "Inbox"), Some(1));
        // An unknown runtime falls through to the index.
        assert_eq!(pick_tab(&tabs, &[9, 9], 2, "Inbox"), Some(2));
        // An unknown runtime and index fall through to the title.
        assert_eq!(pick_tab(&tabs, &[9, 9], 7, "Calendar"), Some(1));
        // An empty wanted runtime never matches the empty-runtime candidate
        // by identity; the index decides instead.
        assert_eq!(pick_tab(&tabs, &[], 0, "Docs"), Some(0));
        // Nothing matches.
        assert_eq!(pick_tab(&tabs, &[9], 7, "Nope"), None);
        assert_eq!(pick_tab(&tabs, &[], 7, "Nope"), None);
    }

    #[test]
    fn normalize_tab_name_strips_chromium_annotations() {
        assert_eq!(normalize_tab_name("Docs - Memory usage - 123 MB"), "Docs");
        assert_eq!(
            normalize_tab_name("Sheet - High memory usage - 2048 MB"),
            "Sheet"
        );
        assert_eq!(normalize_tab_name("Song - Audio playing"), "Song");
        assert_eq!(normalize_tab_name("Song - Audio muted"), "Song");
        assert_eq!(normalize_tab_name("Video - Phát âm thanh"), "Video");
        assert_eq!(normalize_tab_name("Cuộc họp - Đã tắt tiếng"), "Cuộc họp");
        assert_eq!(
            normalize_tab_name("Tabs - Memory usage - 10 MB - Audio playing"),
            "Tabs"
        );
        assert_eq!(normalize_tab_name("Weekly notes"), "Weekly notes");
        assert_eq!(
            normalize_tab_name("The Memory usage guide"),
            "The Memory usage guide"
        );
        assert_eq!(
            normalize_tab_name("Memory lane to Oxford"),
            "Memory lane to Oxford"
        );
    }

    #[test]
    fn tab_lock_identity_picks_its_mode_from_the_runtime_id() {
        let by_runtime =
            TabLockIdentity::new(0x10, 7, "Chrome", "Inbox - Audio playing", vec![1, 2]);
        assert_eq!(by_runtime.lock_mode, TabLockMode::RuntimeId);
        assert_eq!(by_runtime.runtime_id, Some(vec![1, 2]));
        assert_eq!(by_runtime.normalized_tab_name, "Inbox");
        assert_eq!(by_runtime.initial_tab_name, "Inbox - Audio playing");
        assert_eq!(by_runtime.hwnd, 0x10);
        assert_eq!(by_runtime.pid, 7);
        assert_eq!(by_runtime.browser_name, "Chrome");
        let by_title = TabLockIdentity::new(0x20, 8, "Brave", "Docs - Memory usage - 9 MB", vec![]);
        assert_eq!(by_title.lock_mode, TabLockMode::TitleFallback);
        assert_eq!(by_title.runtime_id, None);
        assert_eq!(by_title.normalized_tab_name, "Docs");
    }

    #[test]
    fn normalize_keeps_a_kelvin_sign_title_whole_when_stripping_suffixes() {
        // U+212A KELVIN SIGN lowercases to 'k' (3 bytes -> 1): cuts
        // computed in the lowercase copy must not eat real characters.
        assert_eq!(
            normalize_tab_name("\u{212A}TV - Audio playing"),
            "\u{212A}TV"
        );
        assert_eq!(
            normalize_tab_name("\u{212A}TV - Memory usage - 332 MB"),
            "\u{212A}TV"
        );
        assert_eq!(normalize_tab_name("\u{212A}"), "\u{212A}");
    }

    #[test]
    fn parse_tab_lock_enabled_defaults_on_and_only_explicit_off_disables() {
        for value in [
            None,
            Some(""),
            Some("1"),
            Some("true"),
            Some("yes"),
            Some("on"),
            Some("TRUE"),
            Some(" On "),
            Some("banana"),
        ] {
            assert!(
                parse_tab_lock_enabled(value),
                "{value:?} must keep the tab lock enabled"
            );
        }
        for value in [
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
            Some("FALSE"),
            Some(" Off "),
        ] {
            assert!(
                !parse_tab_lock_enabled(value),
                "{value:?} must disable the tab lock"
            );
        }
    }
    #[cfg(not(all(windows, feature = "screen-wgc")))]
    #[test]
    fn off_the_real_walk_enumerate_and_activate_are_stubs() {
        let windows = vec![(
            0x1234u64,
            "Inbox - Gmail".to_string(),
            "chrome.exe".to_string(),
            "Chrome_WidgetWin_1".to_string(),
        )];
        assert!(
            enumerate_browser_tabs(&windows).is_empty(),
            "the stub must not invent tabs"
        );
        assert!(activate_browser_tab(0x1234, &[1], 0, "Inbox").is_err());
        let identity = TabLockIdentity::new(0x1234, 42, "Chrome", "Inbox", vec![1]);
        assert!(!reactivate_locked_tab(&identity));
        assert_eq!(pid_for_hwnd(0x1234), 0);
        assert!(settle_verified_title(0x1234).is_empty());
        // The foreground helper is a no-op off the real build, never a panic.
        bring_window_to_front(0x1234);
    }
}
