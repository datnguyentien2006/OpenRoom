//! The Windows screen: Windows Graphics Capture (WGC) behind the [Capture]
//! seam.
//!
//! WGC is the modern display path. The compositor hands over a Direct3D 11
//! texture, so this adapter never reads the desktop through GDI and never makes
//! a tearing copy. The price is that the frame arrives on the GPU while the
//! encoder is on the CPU: each pull copies the texture into a STAGING texture
//! and maps it once. That readback is the unavoidable cost of a CPU encoder,
//! and it is the reason the screen profile's frame budget (ADR-0009) is the
//! number to watch when this backend is wired into the send path.
//!
//! # Shape
//!
//! [WgcScreen::open_target] initializes COM (MTA), creates a BGRA-capable
//! D3D11 device, wraps it as the WinRT IDirect3DDevice WGC requires, resolves
//! the chosen monitor to a GraphicsCaptureItem, and starts a free-threaded
//! frame pool. [Capture::frame] asks the pool for the next frame, copies it to
//! the staging texture, converts BGRA to I420 ([crate::screen]), and closes
//! the frame so the pool can reuse it.
//!
//! [display_targets] enumerates the attached monitors with
//! `EnumDisplayMonitors`, labels each with its size and primary flag, and
//! orders the primary first; [window_targets] enumerates the top-level
//! application windows with `EnumWindows` and keeps the shareable ones
//! ([`crate::window_list::is_shareable_window`]); [share_targets] is the two
//! lists a picker shows. [WgcScreen::open_target] addresses each row by its own
//! handle (`CreateForMonitor` for a display, `CreateForWindow` for a window), so
//! the row a picker shows is the target a share opens.
//!
//! A window share carries no hall of mirrors: WGC reads that window's own
//! surface, so the sharing client's Stage is never inside the picture. The
//! monitor route keeps its `WDA_EXCLUDEFROMCAPTURE` exclusion (the desktop's
//! `affinity.rs`) for exactly that reason.
//!
//! Free-threaded matters: the pool is pulled from the media thread, not from a
//! dispatcher thread, and WGC delivers into it from its own. Each frame is
//! closed after the pull because an unclosed frame pins one of the pool's two
//! buffers; two leaks and the pool starves.
//!
//! # What is not here
//!
//! - The capture border. WGC draws it by default (SetIsBorderRequired is the
//!   API that removes it, Windows 11 22H2+), and it captures the cursor by
//!   default, which is what a shared screen wants.
//!
//! Size changes mid-share are handled, not left to a reopen: a frame whose
//! `ContentSize` differs from the pool's is dropped, and once the same new
//! size is seen twice in a row the pool is `Recreate`d at it and the next
//! frame is converted there — a lone sighting is a resize in flight, not a
//! settled size, and recreating on it would churn the pool through every
//! intermediate size of a drag. Three consecutive failed pool recreates
//! schedule a full re-attach instead of closing the share: the capture is
//! torn down and rebuilt ([`crate::wgc_reattach`] carries the retry budget),
//! and only a budget exhausted over both attempts and wall-clock time closes
//! the share.
//!
//! A capture item that closes mid-share — the ALT+TAB fullscreen drop is the
//! common case — flips an atomic the next pull turns into that same
//! re-attach, rather than ending the share on the spot. `is_open` no longer
//! folds the closed flag in: a genuinely closed window is the one zero-delay
//! end (`IsWindow`), and every other death gets the re-attach budget first.
//! A minimized window is the exception that burns no budget: while it is
//! iconified the pull answers `None` and the budget state is cleared, so
//! restoring it resumes on a fresh ladder — dropping the capture only if its
//! own `Closed` flag fired.
//!
//! # Verification
//!
//! WGC and D3D11 are components of Windows, so this adapter adds no
//! redistributable and no build-time package. The gate has no Windows runner,
//! but examples/screen_probe.rs opened this host's primary display on 2026-12-02
//! and pulled real 1920x1080 frames through the code below; its recorded output
//! is the device proof (docs/perf/raw/screen-wgc-2026-12-02.txt).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::{IDirect3DDevice, IDirect3DSurface};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{CloseHandle, HMODULE, HWND, LPARAM, POINT, RECT, TRUE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HRESULT, HSTRING, IInspectable, Interface, Result as WinResult};

use crate::capture::Capture;
use crate::frame::YuvFrame;
use crate::screen::{bgra_to_i420_fit, drain_to_latest};
use crate::screen_source::{CaptureTarget, TargetLabel};
use crate::wgc_reattach::{reattach_backoff, reattach_exhausted};
use crate::window_list::{RejectionRule, TITLE_MAX, WindowFacts, clean_title, rejection_rule};

/// A named failure for the cases the API reports as a bare E_FAIL.
fn fail(message: &str) -> windows::core::Error {
    windows::core::Error::new(HRESULT(0x8000_4005u32 as i32), message)
}

/// The displays a share can open, in a fixed order, for the dock's picker.
///
/// Each entry pairs the handle [`WgcScreen::open_target`] opens with the
/// [`TargetLabel`] the dock turns into a sentence: the monitor's size from
/// `GetMonitorInfoW`, and the `MONITORINFOF_PRIMARY` flag on the one that is
/// primary. The primary is put first and paired with [`CaptureTarget::Primary`],
/// so the default share and the picker's first row name the same display even
/// if the driver enumerates another monitor first. The order is stable while no
/// display is attached or removed, which is the window a picker occupies.
pub fn display_targets() -> Vec<(CaptureTarget, TargetLabel)> {
    ordered_monitors()
        .into_iter()
        .enumerate()
        .map(|(index, monitor)| {
            // Index 0 is the display a no-choice share opens, so it is paired
            // with `Primary`; every later row is addressed by this same ordered
            // index. `open_target` resolves through `ordered_monitors` too, so
            // the row a picker hands back is the monitor a share opens.
            let target = if index == 0 {
                CaptureTarget::Primary
            } else {
                CaptureTarget::Monitor(index as u32)
            };
            (target, monitor_label(index, monitor))
        })
        .collect()
}

/// How many enumerated windows each rejection rule kept out, for one
/// enumeration's log line. Counted in [`window_targets`] from
/// [`rejection_rule`] — the same first-failed-guard order
/// `is_shareable_window` decides by — so the counts and the filter cannot
/// drift apart.
#[derive(Default)]
struct RejectionCounts {
    hidden: usize,
    zero_area: usize,
    cloaked: usize,
    tool_window: usize,
    owned: usize,
    empty_title: usize,
    own_process: usize,
    invalid: usize,
}

impl RejectionCounts {
    fn add(&mut self, rule: RejectionRule) {
        match rule {
            RejectionRule::Hidden => self.hidden += 1,
            RejectionRule::ZeroArea => self.zero_area += 1,
            RejectionRule::Cloaked => self.cloaked += 1,
            RejectionRule::ToolWindow => self.tool_window += 1,
            RejectionRule::Owned => self.owned += 1,
            RejectionRule::EmptyTitle => self.empty_title += 1,
            RejectionRule::OwnProcess => self.own_process += 1,
        }
    }
}

/// The shareable top-level application windows, as picker rows.
///
/// `EnumWindows` visits windows in Z-order (the most recently used first), and
/// each handle is filtered by `is_shareable_window` from its own Win32 facts:
/// hidden, zero-area (unless minimized), DWM-cloaked, tool, owned, untitled and
/// this-client's-own windows are excluded; a minimized window is kept with its
/// rect as-is and tagged Minimized by its label. The row's handle is the same
/// `HWND` [`WgcScreen::open_target`] resolves through `CreateForWindow`, so the
/// window a picker shows is the one a share captures. Once per enumeration
/// this logs the kept count and the rejection counts by rule at INFO, so a
/// window missing from the picker can be attributed to a rule from the log.
pub fn window_targets() -> Vec<(CaptureTarget, TargetLabel)> {
    let mut rows = Vec::new();
    let mut rejected = RejectionCounts::default();
    for window in enumerate_windows() {
        if window.is_invalid() {
            rejected.invalid += 1;
            continue;
        }
        let facts = window_facts(window);
        match rejection_rule(&facts) {
            Some(rule) => rejected.add(rule),
            None => rows.push(window_row(window, &facts)),
        }
    }
    tracing::info!(
        "enumerated share sources windows_kept={} rejected{{hidden:{}, zero_area:{}, cloaked:{}, tool_window:{}, owned:{}, empty_title:{}, own_process:{}, invalid:{}}}",
        rows.len(),
        rejected.hidden,
        rejected.zero_area,
        rejected.cloaked,
        rejected.tool_window,
        rejected.owned,
        rejected.empty_title,
        rejected.own_process,
        rejected.invalid
    );
    rows
}

/// Every row a share picker shows: the displays first (primary first), then the
/// shareable windows. The order matters only for the initial selection, which
/// is [`CaptureTarget::Primary`].
pub fn share_targets() -> Vec<(CaptureTarget, TargetLabel)> {
    let mut rows = display_targets();
    rows.extend(window_targets());
    rows
}

/// The handles `EnumWindows` offers, un-filtered and in Z-order.
fn enumerate_windows() -> Vec<HWND> {
    /// Collects one window per callback into the `Vec` the caller passed as
    /// `dwdata`. The OS calls this on the enumerating thread, one window at a
    /// time, before `EnumWindows` returns.
    unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the address of the live `Vec<HWND>` in
        // `enumerate_windows`, which outlives the whole enumeration call and is
        // not touched elsewhere while the OS is calling this.
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        list.push(window);
        TRUE
    }

    let mut windows: Vec<HWND> = Vec::new();
    let data = LPARAM(&mut windows as *mut Vec<HWND> as isize);
    // A failing enumeration leaves whatever the OS delivered; an empty list is
    // handled by the caller.
    let _ = unsafe { EnumWindows(Some(collect), data) };
    windows
}

/// One window's facts, from the Win32 queries `is_shareable_window` decides on.
/// A query that fails leaves its field at the value that keeps the window out
/// of the picker: a window this backend cannot measure is not one to share.
fn window_facts(window: HWND) -> WindowFacts {
    // The dimensions come from the DWM's extended frame bounds, which is the
    // rectangle the compositor actually shows (no invisible resize border); a
    // window whose frame DWM cannot describe falls back to `GetWindowRect`.
    let (mut width, mut height) = (0i32, 0i32);
    let mut bounds = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut bounds as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if dwm.is_ok() {
        width = bounds.right - bounds.left;
        height = bounds.bottom - bounds.top;
    } else {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(window, &mut rect) }.is_ok() {
            width = rect.right - rect.left;
            height = rect.bottom - rect.top;
        }
    }

    let mut cloaked: u32 = 0;
    let cloaked_ok = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok();

    let ex_style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 };

    let mut process_id: u32 = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut process_id)) };

    WindowFacts {
        visible: unsafe { IsWindowVisible(window) }.as_bool(),
        // A minimized window's rect above is reported as-is (typically
        // tiny/offscreen); the picker tags it Minimized from this flag.
        is_minimized: unsafe { IsIconic(window) }.as_bool(),
        width,
        height,
        // A failed read is treated as not-cloaked: the other guards still
        // apply, and a window the DWM cannot describe is rare.
        cloaked: cloaked_ok && cloaked != 0,
        tool_window: ex_style & WS_EX_TOOLWINDOW.0 != 0,
        app_window: ex_style & WS_EX_APPWINDOW.0 != 0,
        // `GetWindow(hwnd, GW_OWNER)` is an error exactly when there is no
        // owner: a window with one is an owned popup or dialog.
        owned: unsafe { GetWindow(window, GW_OWNER) }.is_ok(),
        title: clean_title(&window_title(window), TITLE_MAX).unwrap_or_default(),
        process_id,
        own_process_id: std::process::id(),
        process_name: process_name_for(process_id),
        class_name: class_name_for(window),
    }
}

/// The owning process's executable file name, lowercased, extracted from its
/// full image path — or `""` when the process cannot be opened or queried
/// (an elevated or protected process, a process that exited mid-enumeration).
/// Failure is not fatal: the metadata only badges the picker row.
fn process_name_for(process_id: u32) -> String {
    if process_id == 0 {
        return String::new();
    }
    // SAFETY: OpenProcess with PROCESS_QUERY_LIMITED_INFORMATION on a live
    // pid from GetWindowThreadProcessId; the returned HANDLE is owned here
    // and closed below on every path past the open.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) };
    let Ok(handle) = handle else {
        return String::new();
    };
    let mut buffer = vec![0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: `handle` is the open process above, `buffer` is a writable
    // 1024-unit PWSTR, and `size` in/out is its capacity then the written
    // character count (excluding the NUL) on success.
    let queried = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    };
    let _ = unsafe { CloseHandle(handle) };
    if queried.is_err() {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buffer[..(size as usize).min(buffer.len())]);
    let file_name = path.rsplit(['\\', '/']).next().unwrap_or("");
    file_name.to_ascii_lowercase()
}

/// A window's Win32 class name, or `""` when it cannot be read.
fn class_name_for(window: HWND) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: `window` is a live enumerated handle and `buffer` is a writable
    // UTF-16 array the call fills; the return is the character count written.
    let written = unsafe { GetClassNameW(window, &mut buffer) };
    if written <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..(written as usize).min(buffer.len())])
}

/// A window's own title, or the empty string when it has none.
fn window_title(window: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(window) };
    if len <= 0 {
        return String::new();
    }
    // One extra unit for the terminating NUL the API writes.
    let mut buffer = vec![0u16; len as usize + 1];
    let written = unsafe { GetWindowTextW(window, &mut buffer) };
    let written = written.max(0) as usize;
    String::from_utf16_lossy(&buffer[..written.min(buffer.len())])
}

/// A picker row for a window whose facts already passed
/// `is_shareable_window`: the target carries the facts as metadata, the
/// label carries the badge subset (`process_name`, `minimized`) beside the
/// title.
fn window_row(window: HWND, facts: &WindowFacts) -> (CaptureTarget, TargetLabel) {
    (
        CaptureTarget::Window {
            hwnd: window.0 as usize as u64,
            process_name: facts.process_name.clone(),
            class_name: facts.class_name.clone(),
            minimized: facts.is_minimized,
            width: facts.width,
            height: facts.height,
        },
        TargetLabel::Window {
            title: facts.title.clone(),
            process_name: facts.process_name.clone(),
            minimized: facts.is_minimized,
        },
    )
}

/// `MONITORINFOF_PRIMARY` from WinUser.h, the bit `GetMonitorInfoW` sets on the
/// primary monitor's `MONITORINFO::dwFlags`. The symbolic constant lives in the
/// `Win32_UI_WindowsAndMessaging` feature, which this crate does not enable for
/// a display read; naming the documented value keeps the primary flag the
/// picker's label carries honest without widening the build.
const MONITORINFOF_PRIMARY: u32 = 1;

/// The host's monitor handles with the primary moved to the front.
///
/// Both [`display_targets`] and [`WgcScreen::open_target`] address monitors by
/// their position here, so a picker row's index is exactly the display a share
/// opens. `EnumDisplayMonitors` does not promise the primary first, so the
/// ordering is imposed rather than assumed.
fn ordered_monitors() -> Vec<HMONITOR> {
    let mut monitors = enumerate_monitors();
    if let Some(primary) = monitors.iter().position(|monitor| is_primary(*monitor)) {
        monitors.swap(0, primary);
    }
    monitors
}

/// Whether `monitor` is the host's primary display.
fn is_primary(monitor: HMONITOR) -> bool {
    monitor_info(monitor).is_some_and(|info| info.dwFlags & MONITORINFOF_PRIMARY != 0)
}

/// `GetMonitorInfoW`'s fill for one monitor, or `None` if the call fails (a
/// monitor unplugged between the enumeration and this read).
fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rcWork: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dwFlags: 0,
    };
    // SAFETY: `monitor` is a live handle from `EnumDisplayMonitors`, and `info`
    // is a correctly sized `MONITORINFO` the call fills in.
    let ok = unsafe { GetMonitorInfoW(monitor, &mut info) };
    ok.as_bool().then_some(info)
}

/// What the dock needs to label one monitor: its 1-based row number, its size,
/// and whether it is primary.
///
/// A `GetMonitorInfoW` failure is not fatal: the row still names its display by
/// number, it just cannot show a size.
fn monitor_label(index: usize, monitor: HMONITOR) -> TargetLabel {
    let info = monitor_info(monitor);
    TargetLabel::Monitor {
        number: (index + 1) as u32,
        size: info.map(|info| {
            (
                (info.rcMonitor.right - info.rcMonitor.left) as u32,
                (info.rcMonitor.bottom - info.rcMonitor.top) as u32,
            )
        }),
        primary: info.is_some_and(|info| info.dwFlags & MONITORINFOF_PRIMARY != 0),
    }
}

/// The monitor handles the host enumerates, in display-driver order.
fn enumerate_monitors() -> Vec<HMONITOR> {
    /// Collects one monitor per callback into the `Vec` the caller passed as
    /// `dwdata`. The OS calls this on the enumerating thread, one monitor at a
    /// time, before `EnumDisplayMonitors` returns.
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` is the address of the live `Vec<HMONITOR>` in
        // `enumerate_monitors`, which outlives the whole enumeration call and
        // is not touched elsewhere while the OS is calling this.
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(monitor);
        TRUE
    }

    let mut monitors: Vec<HMONITOR> = Vec::new();
    let data = LPARAM(&mut monitors as *mut Vec<HMONITOR> as isize);
    // A returning FALSE leaves `monitors` with whatever the OS had delivered up
    // to that point; an empty list is handled by the caller.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect), data) };
    monitors
}

/// A thread's COM apartment, held for as long as the capture needs it.
///
/// This mirrors the guard in camera_mf: the two backends are compiled behind
/// separate features and must not depend on each other, so a twenty-line
/// platform guard is duplicated rather than turning one backend into the
/// other's dependency. S_FALSE (already initialized) must not be balanced by
/// CoUninitialize, so the flag records whether this call did the init.
struct ComApartment {
    uninit: bool,
}

impl ComApartment {
    fn init() -> WinResult<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == HRESULT(0x8001_0106u32 as i32) {
            // RPC_E_CHANGED_MODE: COM is already up on this thread in another
            // mode. Usable; not ours to uninitialize.
            return Ok(Self { uninit: false });
        }
        hr.ok()?;
        Ok(Self {
            uninit: hr == HRESULT(0),
        })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() }
        }
    }
}

/// The CPU-readable copy of the GPU frame, kept between pulls.
///
/// Recreated only when the frame's geometry or format changes, so a steady
/// monitor reuses one staging texture instead of allocating one per frame.
struct Staging {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: i32,
}

/// One live capture: the item, its free-threaded pool and the session pulling
/// from it, plus the `Closed` flag that item's handler sets.
///
/// Extracted from `WgcScreen` so a re-attach can drop and rebuild exactly this
/// bundle — handler detached, session and pool closed — without touching the
/// device, the staging texture or the caller's target size. Dropping it is the
/// teardown the old `WgcScreen::drop` did for the whole share.
struct ActiveCapture {
    pool: Direct3D11CaptureFramePool,
    /// The item whose `Closed` event signals mid-share death. Kept so the
    /// handler can be removed on drop, and so a monitor/window closed
    /// mid-share is observable.
    item: GraphicsCaptureItem,
    /// The token `GraphicsCaptureItem::Closed` returned, for `RemoveClosed`.
    closed_token: i64,
    /// Set from the item's `Closed` event: the system retired the item (the
    /// ALT+TAB fullscreen drop) or the window went away. `frame` turns this
    /// into a re-attach; it no longer ends the share on its own.
    closed: Arc<AtomicBool>,
    session: GraphicsCaptureSession,
    /// The frame size the pool currently delivers. A frame of another size is
    /// the signal to `Recreate` the pool before converting.
    pool_size: (i32, i32),
}

impl Drop for ActiveCapture {
    fn drop(&mut self) {
        // Detach the closed handler before tearing the item down, then end
        // capture before the pool goes away. All best effort on the way out;
        // a failure here has no caller to report to.
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// A display (whichever [`WgcScreen::open_target`] opened), producing frames.
pub struct WgcScreen {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// The live capture bundle, if one is built. `None` between a death and
    /// its re-attach (or while a budget wait is counting down), and the
    /// re-attach gate in `frame` is what rebuilds it.
    // Boxed: the capture's WinRT handles are large, and an inline Option
    // pushed `WgcScreen` past clippy's large-enum-variant threshold in
    // `ScreenSource::Wgc`.
    capture: Option<Box<ActiveCapture>>,
    /// The target this share opened, kept so a re-attach rebuilds the same
    /// monitor or window that died rather than whatever is primary now.
    // Boxed with the capture: `CaptureTarget`'s BrowserTab variant is
    // over 100 bytes of strings/vec, and inline it kept `WgcScreen`
    // past clippy's large-enum-variant threshold in `ScreenSource::Wgc`.
    capture_target: Box<CaptureTarget>,
    /// A re-attach is owed: the pool recreates or the readbacks failed three
    /// (resp. five) times in a row, so the next pull rebuilds the capture
    /// even if its item never reported `Closed`.
    needs_reattach: bool,
    /// Re-attach attempts made in the current death episode. Reset on a
    /// successful re-attach and while the target window is minimized.
    reattach_attempts: u32,
    /// When the current death episode's first re-attach failed; the budget's
    /// wall-clock half measures from here.
    reattach_started_at: Option<Instant>,
    /// The earliest instant the next re-attach attempt may run. `frame` never
    /// sleeps: a pull before this instant simply answers `None`.
    next_reattach_at: Option<Instant>,
    /// Consecutive readback failures. Reset by a successful frame; at five
    /// the capture is dropped and a re-attach scheduled.
    readback_failures: u32,
    /// The WinRT device the pool was created with. `Recreate` needs it again
    /// when a window (or a display whose mode changed) changes size mid-share.
    winrt_device: IDirect3DDevice,
    /// A mismatched size seen once and not yet acted on: the resize
    /// coalescing half of `frame`'s resize handling. A second consecutive
    /// frame at this size is the settled size worth recreating the pool for;
    /// a frame back at `pool_size` clears it.
    pending_size: Option<(u32, u32)>,
    /// Consecutive failed pool recreates for a settled new size. Reset by a
    /// successful recreate or a successful re-attach; at three the capture is
    /// dropped and a full re-attach scheduled instead of closing the share.
    recreate_failures: u32,
    staging: Option<Staging>,
    width: u32,
    height: u32,
    /// The size the caller wants frames converted at, when it is smaller than
    /// the display. The conversion then averages the downscale rather than
    /// handing the caller a native frame to resample. `None` converts at the
    /// display's own size.
    target: Option<(u32, u32)>,
    open: bool,
    /// Measurement only: the last frame's GPU copy+map cost and CPU
    /// conversion cost, so the stage bench can report them apart. Four clock
    /// reads per frame (two `Instant::now()` plus two `elapsed()`) — negligible
    /// against the copy and the convert; the capture path never reads them.
    last_copy: Duration,
    last_convert: Duration,
    /// Declared last so it drops last: the WinRT objects are released before
    /// the apartment they were created in is torn down.
    _com: ComApartment,
}

impl WgcScreen {
    /// Open the primary monitor.
    ///
    /// The size is the monitor's at open; [Capture::dimensions] reports what
    /// the first frame actually carried if it differs.
    pub fn open_primary() -> WinResult<Self> {
        Self::open_target(CaptureTarget::Primary)
    }

    /// Open the target `target` names: the primary, the `index`-th monitor in
    /// [`display_targets`]'s order, or a top-level window by its handle
    /// (`CreateForWindow`). A handle that no longer maps to an attached display
    /// or a live window is an error, not a silent fall back to the primary: a
    /// picker that opened a different target would look like it worked.
    pub fn open_target(target: CaptureTarget) -> WinResult<Self> {
        let com = ComApartment::init()?;

        // IsSupported is the documented gate: WGC can be absent on a Windows
        // Server or a stripped build. It is a static on the session factory.
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err(fail(
                "Windows Graphics Capture is not supported on this Windows build",
            ));
        }

        // Hardware first; a remote or GPU-less session falls back to WARP, whose
        // BGRA surface WGC accepts for capture even though its readback is slow.
        let (device, context) = Self::create_device(D3D_DRIVER_TYPE_HARDWARE)
            .or_else(|_| Self::create_device(D3D_DRIVER_TYPE_WARP))?;

        // WGC takes the WinRT projection of the device, which is a QI away from
        // the DXGI device the D3D11 device already is.
        let dxgi: IDXGIDevice = device.cast()?;
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        let capture = Self::build_capture(&winrt_device, &target)?;
        let (width, height) = capture.pool_size;

        Ok(Self {
            device,
            context,
            capture: Some(Box::new(capture)),
            capture_target: Box::new(target),
            needs_reattach: false,
            reattach_attempts: 0,
            reattach_started_at: None,
            next_reattach_at: None,
            readback_failures: 0,
            winrt_device,
            pending_size: None,
            recreate_failures: 0,
            staging: None,
            width: width as u32,
            height: height as u32,
            target: None,
            open: true,
            last_copy: Duration::ZERO,
            last_convert: Duration::ZERO,
            _com: com,
        })
    }

    /// The window handle behind a Window/BrowserTab target, if this share has
    /// one. Monitors have no HWND to poll, so they answer `None` and their
    /// deaths are only ever the `Closed` flag and the re-attach budget.
    fn target_hwnd(&self) -> Option<HWND> {
        match &*self.capture_target {
            CaptureTarget::Window { hwnd, .. } | CaptureTarget::BrowserTab { hwnd, .. } => {
                Some(HWND(*hwnd as usize as *mut std::ffi::c_void))
            }
            _ => None,
        }
    }

    /// Build the whole live capture for `target` against `winrt_device`: the
    /// item (monitor by handle, window by `CreateForWindow`), a free-threaded
    /// pool at the item's size, a session, its `Closed` handler, and
    /// `StartCapture`.
    ///
    /// Shared by `open_target` (the first build, whose errors propagate
    /// unchanged) and `try_reattach` (the rebuild after a mid-share death), so
    /// the two paths can never drift into creating subtly different captures.
    fn build_capture(
        winrt_device: &IDirect3DDevice,
        target: &CaptureTarget,
    ) -> WinResult<ActiveCapture> {
        let interop: IGraphicsCaptureItemInterop = unsafe {
            RoGetActivationFactory(&HSTRING::from(
                "Windows.Graphics.Capture.GraphicsCaptureItem",
            ))
        }?;
        // A monitor opens by handle; a window opens by its own `HWND` through
        // the same interop factory (`CreateForWindow`). Both produce the same
        // `GraphicsCaptureItem`, so everything below is one path.
        let item: GraphicsCaptureItem = match target {
            // The primary monitor is the one containing the desktop origin.
            CaptureTarget::Primary => {
                let monitor =
                    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
                if monitor.is_invalid() {
                    return Err(fail("the requested monitor was not found"));
                }
                unsafe { interop.CreateForMonitor(monitor) }?
            }
            CaptureTarget::Monitor(index) => {
                // The same ordered list the picker drew, so the index it handed
                // back names the monitor that opens here.
                let monitors = ordered_monitors();
                let monitor = *monitors
                    .get(*index as usize)
                    .ok_or_else(|| fail("the chosen display is no longer attached"))?;
                if monitor.is_invalid() {
                    return Err(fail("the requested monitor was not found"));
                }
                unsafe { interop.CreateForMonitor(monitor) }?
            }
            CaptureTarget::Window { hwnd, .. } => Self::item_for_window(&interop, *hwnd)?,
            // A browser tab captures its window (the caller activated the tab
            // first); the item is the window's, exactly as the Window arm.
            CaptureTarget::BrowserTab { hwnd, .. } => Self::item_for_window(&interop, *hwnd)?,
        };

        let size = item.Size()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(fail("the requested target reports a non-positive size"));
        }

        // Two buffers is the minimum and enough: the pull closes each frame
        // before asking for the next.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;

        // The item's `Closed` event is the one signal a window share cannot
        // poll for: a closed window delivers no frame and no error, so without
        // this the capture thread would sit on a dead item until the user
        // pressed Stop. The flag is read by `frame`'s re-attach gate on every
        // pull; the handler also names the target it was built for, so a death
        // in the log says which share died.
        let closed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed);
        let closed_hwnd: u64 = match target {
            CaptureTarget::Window { hwnd, .. } | CaptureTarget::BrowserTab { hwnd, .. } => *hwnd,
            _ => 0,
        };
        let closed_target = format!("{target:?}");
        let handler =
            TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_sender, _args| {
                tracing::warn!(
                    hwnd = format!("0x{:x}", closed_hwnd),
                    target = %closed_target,
                    "wgc capture item closed"
                );
                flag.store(true, Ordering::Release);
                Ok(())
            });
        let closed_token = item.Closed(&handler)?;

        session.StartCapture()?;

        Ok(ActiveCapture {
            pool,
            item,
            closed_token,
            closed,
            session,
            pool_size: (size.Width, size.Height),
        })
    }

    /// Rebuild the capture after a mid-share death (the item closed, the pool
    /// would not recreate, or the readbacks failed five times in a row).
    ///
    /// The dead capture goes first, so a build failure leaves `capture: None`
    /// for the next attempt rather than a half-dead pool. If the D3D11 device
    /// itself was removed (the driver reset behind an ALT+TAB), the device and
    /// its WinRT projection are recreated too and the staging texture dropped
    /// with the old device. On success every failure counter and the caller's
    /// size target reset — the rebuilt capture is a fresh share at its native
    /// size — and the attempt count that recovery took is logged.
    fn try_reattach(&mut self) -> WinResult<()> {
        self.capture = None;

        // SAFETY: `self.device` is a live (if possibly removed) D3D11 device
        // this share owns; the query only reports its removal reason. In
        // windows 0.62 the probe is `Result<()>`: `Err` is exactly a reason
        // other than S_OK.
        let removed = unsafe { self.device.GetDeviceRemovedReason() }.is_err();
        if removed {
            let (device, context) = Self::create_device(D3D_DRIVER_TYPE_HARDWARE)
                .or_else(|_| Self::create_device(D3D_DRIVER_TYPE_WARP))?;
            let dxgi: IDXGIDevice = device.cast()?;
            // SAFETY: `dxgi` is the just-created live device's DXGI
            // interface; the projection only QIs it into WinRT form.
            let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?;
            let winrt_device: IDirect3DDevice = inspectable.cast()?;
            self.device = device;
            self.context = context;
            self.winrt_device = winrt_device;
            self.staging = None;
        }

        let new_capture = Self::build_capture(&self.winrt_device, &self.capture_target)?;
        let (width, height) = new_capture.pool_size;
        let attempts = self.reattach_attempts;
        self.capture = Some(Box::new(new_capture));
        self.needs_reattach = false;
        self.reattach_attempts = 0;
        self.reattach_started_at = None;
        self.next_reattach_at = None;
        self.recreate_failures = 0;
        self.readback_failures = 0;
        self.pending_size = None;
        self.target = None;
        self.width = width as u32;
        self.height = height as u32;
        tracing::info!(
            attempts = attempts,
            width = width,
            height = height,
            "wgc capture recovered via re-attach"
        );
        Ok(())
    }

    /// The capture item for a top-level window handle (`CreateForWindow`), shared
    /// by the Window and BrowserTab arms: a tab share captures its window's
    /// surface. The handle is the `HWND` the picker row carried; a window
    /// closed between the picker and this call is refused rather than silently
    /// swapped for another target.
    fn item_for_window(
        interop: &IGraphicsCaptureItemInterop,
        handle: u64,
    ) -> WinResult<GraphicsCaptureItem> {
        let window = HWND(handle as usize as *mut std::ffi::c_void);
        if window.is_invalid() {
            return Err(fail("the chosen window is no longer open"));
        }
        // SAFETY: `interop` is the live activation factory `open_target`
        // resolved, and `window` is the picker's handle checked above.
        unsafe { interop.CreateForWindow(window) }
            .map_err(|_| fail("the chosen window is no longer open"))
    }

    /// Create a D3D11 device and its immediate context, asking for BGRA support
    /// because that is the format WGC delivers.
    fn create_device(driver: D3D_DRIVER_TYPE) -> WinResult<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }?;
        let device = device.ok_or_else(|| fail("D3D11CreateDevice returned no device"))?;
        let context = context.ok_or_else(|| fail("D3D11CreateDevice returned no context"))?;
        Ok((device, context))
    }

    /// The staging texture for this frame geometry, reusing the previous one.
    fn staging_texture(
        &mut self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> WinResult<ID3D11Texture2D> {
        if let Some(staging) = &self.staging
            && staging.width == width
            && staging.height == height
            && staging.format == format.0
        {
            return Ok(staging.texture.clone());
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
        let texture = texture.ok_or_else(|| fail("CreateTexture2D returned no texture"))?;
        self.staging = Some(Staging {
            texture: texture.clone(),
            width,
            height,
            format: format.0,
        });
        Ok(texture)
    }

    /// Copy the frame's texture to the staging texture, map it, and convert.
    fn readback(&mut self, frame: &Direct3D11CaptureFrame) -> WinResult<YuvFrame> {
        let surface: IDirect3DSurface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let (width, height) = (desc.Width, desc.Height);
        if width < 2 || height < 2 {
            return Err(fail("the captured frame is degenerate"));
        }
        // The pool is created for BGRA8, so a different format means the
        // compositor ignored the request; converting it as if it were BGRA
        // would produce wrong colours rather than an error.
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(fail("the captured frame is not BGRA8"));
        }

        let staging = self.staging_texture(width, height, desc.Format)?;
        let dst: &ID3D11Resource = &staging;
        let src: &ID3D11Resource = &texture;
        let copy_started = std::time::Instant::now();
        unsafe {
            self.context.CopyResource(dst, src);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: std::ptr::null_mut(),
            RowPitch: 0,
            DepthPitch: 0,
        };
        unsafe {
            self.context
                .Map(dst, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }?;
        self.last_copy = copy_started.elapsed();
        let convert_started = std::time::Instant::now();
        let len = (mapped.RowPitch as usize).saturating_mul(height as usize);
        // SAFETY: Map filled pData with the staging texture's own bytes and
        // RowPitch with its row stride; the converter copies out of the slice
        // before the Unmap below, so the slice never outlives the mapping.
        let converted = if mapped.pData.is_null() || len == 0 {
            None
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, len) };
            match self.target {
                // The box average runs here, while the pixels are still BGRA:
                // a 4K desktop sent at 1080p keeps its text and cursor edges
                // instead of dropping three of every four pixels. A target the
                // frame cannot satisfy (a display mode that changed mid-share)
                // falls back to a native conversion floored to even, and the
                // caller rescales; the floor is what keeps an odd mode from
                // failing the share, since I420 cannot hold an odd axis.
                Some((tw, th)) => bgra_to_i420_fit(bytes, width, height, mapped.RowPitch, tw, th)
                    .or_else(|| {
                        bgra_to_i420_fit(
                            bytes,
                            width,
                            height,
                            mapped.RowPitch,
                            (width & !1).max(2),
                            (height & !1).max(2),
                        )
                    }),
                // No caller target: floor the native size to even through the
                // fit conversion instead of `bgra_to_i420`, which refuses an
                // odd axis outright — a 1920x1079 window is a real frame, not
                // an error, and I420 simply cannot hold the odd row/column.
                None => bgra_to_i420_fit(
                    bytes,
                    width,
                    height,
                    mapped.RowPitch,
                    (width & !1).max(2),
                    (height & !1).max(2),
                ),
            }
        };
        self.last_convert = convert_started.elapsed();
        unsafe { self.context.Unmap(dst, 0) };

        // Keep dimensions() truthful if the monitor's frame is not the size the
        // item reported at open.
        self.width = width;
        self.height = height;

        converted.ok_or_else(|| fail("the captured frame could not be converted to I420"))
    }
}

impl WgcScreen {
    /// The last frame's (GPU copy + map, CPU conversion) cost. Measurement
    /// only: the stage bench reports the two stages apart with it.
    pub fn last_stage_costs(&self) -> (Duration, Duration) {
        (self.last_copy, self.last_convert)
    }
}

impl Capture for WgcScreen {
    fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
        // Genuine window death latches HERE, before the is_open early
        // return: is_open() reports a destroyed window as closed without
        // the power to latch it (it borrows &self), and an unlatched death
        // would let a recycled HWND value be re-attached by mistake on
        // the next pull. Guarded by `self.open` so the log fires once.
        if self.open
            && let Some(hwnd) = self.target_hwnd()
            // SAFETY: `hwnd` is the handle this share opened and still
            // names as its target; the query only inspects the window.
            && !unsafe { IsWindow(Some(hwnd)) }.as_bool()
        {
            tracing::info!(
                reason = "hwnd_destroyed",
                hwnd = format!("0x{:x}", hwnd.0 as usize),
                "wgc target window closed"
            );
            self.capture = None;
            self.open = false;
            return None;
        }
        if !self.is_open() {
            return None;
        }

        // The re-attach gate: a capture whose item closed (the ALT+TAB
        // fullscreen drop), a capture already dropped for a scheduled
        // re-attach, or a share owing one for repeated pool/readback
        // failures all enter here. Nothing sleeps: the backoff below answers
        // `None` until the next attempt is due, and the caller keeps pulling
        // on its own cadence.
        let dead = self
            .capture
            .as_ref()
            .is_none_or(|capture| capture.closed.load(Ordering::Acquire))
            || self.needs_reattach;
        if dead {
            if let Some(hwnd) = self.target_hwnd() {
                // SAFETY: `hwnd` is the handle this share opened and still
                // names as its target; both queries only inspect the window,
                // they do not dereference the handle.
                if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                    tracing::info!(
                        reason = "hwnd_destroyed",
                        hwnd = format!("0x{:x}", hwnd.0 as usize),
                        "wgc target window closed"
                    );
                    self.capture = None;
                    self.open = false;
                    return None;
                }
                // SAFETY: same inspected handle as above.
                if unsafe { IsIconic(hwnd) }.as_bool() {
                    // Minimized windows deliver nothing and often report a
                    // zero content size, but the capture itself may still be
                    // valid on restore — drop it only if its own `Closed`
                    // flag fired, and burn none of the re-attach budget while
                    // iconified. `needs_reattach` itself is left as-is: a
                    // share that owed a re-attach when minimized still owes
                    // it on restore, just on a fresh ladder.
                    if self
                        .capture
                        .as_ref()
                        .is_some_and(|capture| capture.closed.load(Ordering::Acquire))
                    {
                        self.capture = None;
                    }
                    self.reattach_attempts = 0;
                    self.reattach_started_at = None;
                    self.next_reattach_at = None;
                    return None;
                }
            }
            if self
                .next_reattach_at
                .is_some_and(|when| Instant::now() < when)
            {
                return None;
            }
            match self.try_reattach() {
                // Recovered: answer `None` this tick and let the next pull
                // take the first frame from the fresh pool.
                Ok(()) => return None,
                Err(err) => {
                    let started_at = *self.reattach_started_at.get_or_insert_with(Instant::now);
                    self.reattach_attempts += 1;
                    let attempts = self.reattach_attempts;
                    self.next_reattach_at = Some(Instant::now() + reattach_backoff(attempts));
                    tracing::warn!(
                        attempt = attempts,
                        error = %err,
                        "wgc re-attach attempt failed"
                    );
                    if reattach_exhausted(attempts, started_at.elapsed()) {
                        tracing::warn!(
                            reason = "wgc_reattach_exhausted",
                            attempts = attempts,
                            "wgc re-attach exhausted; closing share"
                        );
                        self.open = false;
                    }
                    return None;
                }
            }
        }

        // Copy the pool size out first so the pool borrow ends before
        // `readback(&mut self)` below.
        let pool_size = self.capture.as_ref()?.pool_size;
        // TryGetNextFrame is the non-blocking pull: Err here is "nothing new
        // this tick", which the trait defines as None, not a device failure.
        // Drain to the newest queued frame before converting anything: while
        // this thread was busy with the previous frame's readback, newer
        // frames queued behind it in the pool, and only the newest is worth
        // converting. The drain stops at the first Err (mapped to None); the
        // intermediates are dropped, and dropping a WGC frame closes it,
        // returning its buffer to the pool.
        let frame = {
            let capture = self.capture.as_ref()?;
            drain_to_latest(|| capture.pool.TryGetNextFrame().ok())?
        };

        // A window (or a display whose mode changed) can change size mid-share.
        // The pool was created for the old size, so a frame of another size is
        // the signal to recreate it before converting rather than reading a
        // stale buffer. This frame is dropped; the recreated pool delivers the
        // next one at the new size.
        let content = frame.ContentSize().ok();
        let (width, height) = content
            .map(|size| (size.Width, size.Height))
            .unwrap_or((0, 0));
        if width < 2 || height < 2 {
            // A minimized window reports a zero (or otherwise degenerate)
            // content size. Skip the frame, closing it so the pool can reuse
            // the buffer, and keep the share open: restoring the window
            // resumes frames.
            let _ = frame.Close();
            return None;
        }
        if (width, height) != pool_size {
            let _ = frame.Close();
            let size = (width as u32, height as u32);
            if self.pending_size == Some(size) {
                // Second sighting of the same new size: it has settled, so
                // recreate the pool for it. A lone sighting only arms
                // `pending_size` below — recreating on every intermediate
                // size of a resize drag would churn the pool and drop every
                // frame the drag produces.
                let recreated = match self.capture.as_mut() {
                    Some(capture) => capture
                        .pool
                        .Recreate(
                            &self.winrt_device,
                            DirectXPixelFormat::B8G8R8A8UIntNormalized,
                            2,
                            windows::Graphics::SizeInt32 {
                                Width: width,
                                Height: height,
                            },
                        )
                        .is_ok(),
                    None => false,
                };
                if recreated {
                    if let Some(capture) = self.capture.as_mut() {
                        capture.pool_size = (width, height);
                    }
                    // Report the new size to a caller that never set an explicit
                    // target, so `dimensions` describes the frames actually
                    // delivered rather than the window's size at open.
                    self.width = width as u32;
                    self.height = height as u32;
                    self.pending_size = None;
                    // The stored target was fitted from the old native size and
                    // is stale once the pool settles at a new native size;
                    // clearing it lets the next frame come back native so the
                    // desktop loop's recreate branch can fire.
                    self.target = None;
                    self.recreate_failures = 0;
                } else {
                    // Require a fresh pair of sightings for the next attempt,
                    // and after three failures in a row drop the capture and
                    // schedule a full re-attach: rebuilding the item/pool from
                    // scratch succeeds where recreating this pool keeps being
                    // refused, and a share that cannot recover still ends via
                    // the re-attach budget rather than freezing here.
                    self.recreate_failures += 1;
                    self.pending_size = None;
                    if self.recreate_failures >= 3 {
                        tracing::warn!(
                            recreate_failures = self.recreate_failures,
                            "wgc pool recreate failed 3 times; scheduling re-attach"
                        );
                        self.needs_reattach = true;
                        self.capture = None;
                    }
                }
            } else {
                self.pending_size = Some(size);
            }
            return None;
        }

        // Back at the pool's own size: any half-seen resize is settled away.
        self.pending_size = None;

        let converted = self.readback(&frame);
        // Release the frame whether or not the readback worked. WGC will not
        // hand out a buffer it still considers checked out, so a dropped close
        // is a pool that goes quiet after two frames.
        let _ = frame.Close();
        match converted {
            Ok(frame) => {
                self.readback_failures = 0;
                Some(frame)
            }
            Err(err) => {
                // One bad readback (a texture mid-teardown behind an
                // ALT+TAB) is noise; five in a row is a capture that is not
                // coming back as-is, so rebuild it through the re-attach gate
                // instead of ending the share on the first failure.
                self.readback_failures += 1;
                tracing::warn!(
                    consecutive = self.readback_failures,
                    error = %err,
                    "wgc frame readback failed"
                );
                if self.readback_failures >= 5 {
                    tracing::warn!(
                        "wgc consecutive readback failures reached threshold; scheduling re-attach"
                    );
                    self.needs_reattach = true;
                    self.capture = None;
                }
                None
            }
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        // Before a target is set this is the display's size, which is what the
        // caller fits into its box; afterwards it is the size frames come back
        // at, which is what the caller compares a frame against.
        self.target.unwrap_or((self.width, self.height))
    }

    fn set_target_size(&mut self, width: u32, height: u32) {
        self.target = Some((width, height));
    }

    fn is_open(&self) -> bool {
        if !self.open {
            return false;
        }
        if let Some(hwnd) = self.target_hwnd() {
            // SAFETY: `hwnd` is the handle this share opened; `IsWindow` only
            // inspects it. A destroyed window is the one death with no
            // re-attach — there is nothing left to rebuild a capture against,
            // so the share ends here at zero delay instead of burning its
            // budget on a handle that will never come back.
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return false;
            }
        }
        // The capture item's `Closed` flag deliberately does not fold in any
        // more: most mid-share deaths (the ALT+TAB fullscreen drop above all)
        // are recoverable, and `frame`'s re-attach gate owns that recovery on
        // its backoff budget. Folding the flag in here would end the share on
        // the first tick of a death the rebuild would have survived.
        true
    }
}
