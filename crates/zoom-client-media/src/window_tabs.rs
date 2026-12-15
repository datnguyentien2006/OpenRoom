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
                return Ok("selection");
            }
        }
        // SAFETY: GetCurrentPatternAs with the documented pattern id.
        let invoke = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        };
        if let Ok(pattern) = invoke {
            // SAFETY: Invoke() on the live Invoke pattern above.
            if unsafe { pattern.Invoke() }.is_ok() {
                return Ok("invoke");
            }
        }
        Err(format!(
            "tab {tab_title:?} in window {hwnd:#x} exposes neither a working \
             SelectionItem nor Invoke pattern"
        ))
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
        // The foreground helper is a no-op off the real build, never a panic.
        bring_window_to_front(0x1234);
    }
}
