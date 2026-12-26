//! The presenter's screen-annotation overlay for the Windows desktop: a
//! full-monitor drawing surface and a control pill, as two layered topmost
//! windows on a thread of their own.
//!
//! The desktop app owns the annotation *meaning* (the scene, the wire
//! messages, the toolbar state); this module owns only what Windows needs to
//! put it on the glass and take the mouse back:
//!
//! - **Two windows, one thread.** The drawing surface spans exactly the
//!   shared target's physical rectangle ([`MonitorRect`]): a monitor's own
//!   rectangle for monitor shares, the window's visible frame for window and
//!   browser-tab shares (falling back to the containing monitor when that
//!   frame is offscreen or degenerate). The pill sits at its top centre.
//!   Both are `WS_EX_LAYERED | WS_EX_TOPMOST |
//!   WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`; the surface is additionally
//!   `WS_EX_TRANSPARENT` in mouse mode (clicks pass through) and the pill
//!   never is (its buttons must stay clickable). Both request
//!   `WDA_EXCLUDEFROMCAPTURE` so the presenter's own annotations stay out of
//!   the share they annotate; a refusal is logged as a WARN and the overlay
//!   keeps running.
//! - **Premultiplied pixels.** Each window owns a 32-bpp top-down DIB section
//!   selected into a memory DC plus a same-size `tiny_skia::Pixmap`. Shapes
//!   are drawn by tiny-skia into the pixmap, converted to premultiplied BGRA
//!   into the DIB, optionally overlaid with GDI text, and handed to
//!   `UpdateLayeredWindow` with `ULW_ALPHA`. Mouse mode fills the pixmap with
//!   alpha 0 (click-through); annotate mode fills it with black at alpha 1 (a
//!   hit-testable but invisible sheet) and draws a teal perimeter.
//! - **Event plumbing.** Pointer motion is mapped through
//!   [`MonitorRect::physical_to_norm`] and reported as [`OverlayEvent`];
//!   [`OverlayCommand`]s come back over an `mpsc` channel, and each send posts
//!   a thread message so the pump wakes without any polling or sleeping.
//! - **RAII everywhere.** Window, DC, DIB, font and hotkey handles are owned
//!   by guards that release them on drop, on the overlay thread, before the
//!   thread exits.
//!
//! Outside Windows the module is the same public API with a stub `start` that
//! returns [`None`]: there is no presenter overlay to run, and the caller
//! simply keeps working.
//!
//! # Contract deltas against the desktop integration brief
//!
//! - [`NormPoint`] comes from `openroom_proto::canvas` (the brief said
//!   `openroom_client_core::canvas`, which does not re-export it);
//!   [`MonitorRect`] does come from `openroom_client_core::canvas`.
//! - `openroom_proto::canvas::ToolKind` names five drawable tools only (pen,
//!   highlighter, arrow, rect, text) and has no laser or eraser. The pill still
//!   shows all seven familiar buttons, so laser and eraser selection is
//!   reported through the two extra [`OverlayEvent`] variants
//!   [`OverlayEvent::LaserSelected`] and [`OverlayEvent::EraserSelected`];
//!   every contracted variant is unchanged.

// Outside Windows the stub builds none of the API's values, so the whole
// surface would read as dead code there; the shape is kept on purpose so
// callers compile unchanged on every platform.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::mpsc::Sender;

use openroom_client_core::canvas::MonitorRect;
use openroom_client_media::screen_source::CaptureTarget;
use openroom_proto::canvas::NormPoint;

pub use openroom_proto::canvas::{CanvasObjectData, ClearMode, ToolKind};

/// What the drawing surface does with the mouse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayMode {
    /// Pointer events pass through to the application under the overlay;
    /// the pill stays clickable.
    #[default]
    Mouse,
    /// The surface takes the pointer and the app draws annotations.
    Annotate,
}

/// Which edge of a left-button interaction a pointer event reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    Down,
    Move,
    Up,
}

/// An in-flight stroke as the app previews it (this client's own or a peer's).
#[derive(Clone, Debug, PartialEq)]
pub struct LiveView {
    pub tool: ToolKind,
    pub color_rgba: [u8; 4],
    pub width_bp: u16,
    pub points: Vec<NormPoint>,
}

/// One laser trail: points oldest first, drawn as glowing dots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaserView {
    pub points: Vec<NormPoint>,
}

/// A "who is drawing where" tag: the author's display name at an anchor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagView {
    pub name: String,
    pub at: NormPoint,
}

/// Everything the drawing surface shows for one redraw: committed objects in
/// z-order, live strokes, laser trails, author tags, and whether the caller
/// still has time-varying content (which keeps the 16 ms timer alive).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayFrame {
    pub objects: Vec<CanvasObjectData>,
    pub live: Vec<LiveView>,
    pub lasers: Vec<LaserView>,
    pub tags: Vec<TagView>,
    pub animate: bool,
}

/// The pill's state as the app wants it shown and used.
#[derive(Clone, Debug, PartialEq)]
pub struct PillState {
    pub mode: OverlayMode,
    pub tool: ToolKind,
    pub color_rgba: [u8; 4],
    pub width_bp: u16,
    pub allow_viewers: bool,
}

impl Default for PillState {
    fn default() -> Self {
        Self {
            mode: OverlayMode::Mouse,
            tool: ToolKind::Pen,
            color_rgba: [220, 38, 38, 255],
            width_bp: 100,
            allow_viewers: false,
        }
    }
}

/// A change to the overlay, sent from the app thread through
/// [`OverlayHandle::send`].
#[derive(Clone, Debug)]
pub enum OverlayCommand {
    /// Replace everything the drawing surface shows.
    Frame(OverlayFrame),
    /// Switch between click-through and annotation input.
    SetMode(OverlayMode),
    /// Replace the pill's state (and its mode, which the pill mirrors).
    PillState(PillState),
    /// Tear the overlay down; the handle becomes inert.
    Shutdown,
}

/// What the overlay reports back to the app.
#[derive(Clone, Debug, PartialEq)]
pub enum OverlayEvent {
    /// A left-button interaction on the drawing surface at a normalised
    /// point (not sent for the laser or while the text editor is open).
    Pointer {
        phase: PointerPhase,
        norm: NormPoint,
    },
    /// A laser move: sent instead of [`OverlayEvent::Pointer`] while the
    /// laser tool is selected.
    LaserAt(NormPoint),
    /// The inline text editor committed `text` at `at` (Enter). Esc and
    /// focus loss commit nothing.
    TextCommit {
        at: NormPoint,
        text: String,
    },
    /// One of the five drawable tools was picked in the pill.
    ToolSelected(ToolKind),
    /// A colour swatch was picked in the pill (`[r, g, b, a]`).
    ColorSelected([u8; 4]),
    /// A thickness preset was picked in the pill (wire basis points).
    WidthSelected(u16),
    /// The pill's mode toggle (or Esc) asked for the other mode.
    ModeToggle(OverlayMode),
    UndoPressed,
    RedoPressed,
    /// One of the pill's clear buttons.
    ClearPressed(ClearMode),
    /// The pill's "allow viewers" control was toggled to the given state.
    AllowViewersToggled(bool),
    /// Beyond the locked contract: the pill's laser button (proto
    /// `ToolKind` has no laser variant; see the module docs).
    LaserSelected,
    /// Beyond the locked contract: the pill's eraser button.
    EraserSelected,
}

/// The app's handle on a running overlay. Dropping it shuts the overlay
/// thread down and joins it.
pub struct OverlayHandle {
    control: imp::HandleControl,
}

impl OverlayHandle {
    /// Queue `cmd` for the overlay thread and wake its pump. After the
    /// overlay has shut down this is a harmless no-op.
    pub fn send(&self, cmd: OverlayCommand) {
        self.control.send(cmd);
    }
}

impl Drop for OverlayHandle {
    fn drop(&mut self) {
        self.control.shutdown();
    }
}

/// Start the overlay on `monitor`, reporting events through `events`.
///
/// The windows are created on the spawned thread and the call returns only
/// once they exist, so a `Some` handle means the overlay is really up.
/// Returns `None` where the platform has no overlay, or when the windows
/// could not be created (the desktop then simply has no annotation layer).
pub fn start(monitor: MonitorRect, events: Sender<OverlayEvent>) -> Option<OverlayHandle> {
    imp::start(monitor, events).map(|control| OverlayHandle { control })
}

/// The monitor rect of `target` in physical pixels, for the presenter
/// overlay.
///
/// `Primary` asks the OS for the primary monitor; `Monitor(i)` enumerates the
/// monitors ordered primary-first (the same order the picker's indices come
/// from, see `screen_wgc::ordered_monitors`). A window or browser tab resolves
/// to that window's visible frame, falling back to the containing monitor when
/// the frame is offscreen or degenerate (a minimised window). The DPI scale is
/// the containing monitor's effective DPI over 96, falling back to 1.0 when
/// the OS refuses the query.
///
/// Returns `None` where the platform has no monitor enumeration (the
/// non-Windows stub) or the OS query fails; callers fall back to their own
/// default rect. Every unsafe Win32 call this needs lives in the Windows
/// implementation below, each with its own justification, so callers stay
/// entirely in safe code.
pub fn resolve_monitor_rect(target: &CaptureTarget) -> Option<MonitorRect> {
    imp::resolve_monitor_rect(target)
}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread::{self, JoinHandle};

    use tiny_skia::{
        Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
        Pixmap, Rect as SkRect, SpreadMode, Stroke, Transform,
    };

    use windows_sys::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
    };
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows_sys::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
        DEFAULT_CHARSET, DEFAULT_GUI_FONT, DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        EndPaint, EnumDisplayMonitors, FF_DONTCARE, FW_BOLD, FW_NORMAL, GetDC, GetMonitorInfoW,
        GetStockObject, GetTextExtentPoint32W, HDC, HFONT, HGDIOBJ, HMONITOR,
        MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
        MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT, RGBQUAD, ReleaseDC, SelectObject,
        SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, UnregisterHotKey, VK_ESCAPE,
        VK_RETURN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, ES_AUTOHSCROLL, GWL_EXSTYLE, GWLP_WNDPROC, GetCursorPos, GetMessageW,
        GetWindowRect, GetWindowTextW, HTTRANSPARENT, IDC_ARROW, KillTimer, LoadCursorW,
        MONITORINFOF_PRIMARY, MSG, PostThreadMessageW, RegisterClassW, SW_SHOW, SW_SHOWNA,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
        SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE,
        WM_CAPTURECHANGED, WM_HOTKEY, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETFONT, WM_TIMER, WM_USER, WNDCLASSW, WNDPROC,
        WS_BORDER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    use super::{
        CanvasObjectData, CaptureTarget, ClearMode, LaserView, LiveView, MonitorRect, NormPoint,
        OverlayCommand, OverlayEvent, OverlayFrame, OverlayMode, PillState, PointerPhase, TagView,
        ToolKind,
    };

    /// The one window class both overlay windows share; registered once for
    /// the process and never unregistered (a second overlay after a shutdown
    /// finds it already there).
    const OVERLAY_CLASS: &str = "OpenRoomScreenOverlay";
    /// Thread message posted after every command so a blocking
    /// `GetMessageW` pump wakes without polling.
    const WAKE_MESSAGE: u32 = WM_USER + 1;
    /// The animation timer's id, and its 16 ms period (~60 Hz).
    const TIMER_ID: usize = 1;
    const TIMER_MS: u32 = 16;
    /// The Esc global hotkey's id, unique per overlay window.
    const HOTKEY_ID: i32 = 1;
    /// The pill's logical size in DIPs; scaled by the monitor's DPI.
    const PILL_W: i32 = 660;
    const PILL_H: i32 = 46;
    /// Annotate mode's invisible-but-hit-testable background: alpha 1 of 255
    /// (alpha 0 would make the layered window click-through).
    const ANNOTATE_BG_ALPHA: u8 = 1;
    /// The annotate-mode perimeter colour (teal), and its stroke width in DIPs.
    const BORDER_RGBA: (u8, u8, u8) = (0xd0, 0x27, 0x37);
    const BORDER_WIDTH_DIP: f32 = 2.0;
    /// The pill's six colour swatches and three thickness presets.
    const PILL_COLORS: [[u8; 4]; 6] = [
        [220, 38, 38, 255],
        [234, 88, 12, 255],
        [22, 163, 74, 255],
        [37, 99, 235, 255],
        [147, 51, 234, 255],
        [255, 255, 255, 255],
    ];
    const PILL_WIDTHS_BP: [u16; 3] = [40, 100, 220];
    /// Pill text colour, packed `0xRRGGBBAA`.
    const PILL_TEXT: u32 = 0xE8EC_F2FF;

    /// Set once any thread has registered [`OVERLAY_CLASS`].
    static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

    thread_local! {
        /// The overlay thread's own state. Only that thread ever touches it,
        /// and window procs borrow it for the shortest span possible.
        static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
        /// Live text editors by window handle: the previous wndproc to
        /// restore and the context a commit or cancel needs.
        static EDIT_CTX: RefCell<HashMap<isize, EditCtx>> = RefCell::new(HashMap::new());
    }

    /// The app-side half of a running overlay: the command channel, the
    /// overlay thread's id (for wake-ups) and its join handle.
    pub(super) struct HandleControl {
        tx: Sender<OverlayCommand>,
        thread_id: u32,
        join: Option<JoinHandle<()>>,
    }

    impl HandleControl {
        pub(super) fn send(&self, cmd: OverlayCommand) {
            if self.tx.send(cmd).is_ok() {
                // SAFETY: posting to the overlay thread's message queue; the
                // id was captured from that thread, and a stale id only makes
                // the post fail harmlessly (the receiver is gone with it).
                unsafe { PostThreadMessageW(self.thread_id, WAKE_MESSAGE, 0, 0) };
            }
        }

        pub(super) fn shutdown(&mut self) {
            let _ = self.tx.send(OverlayCommand::Shutdown);
            // SAFETY: same wake-up as `send`; the Shutdown command is what the
            // pump acts on, this only makes sure it stops blocking to see it.
            unsafe { PostThreadMessageW(self.thread_id, WAKE_MESSAGE, 0, 0) };
            if let Some(join) = self.join.take() {
                // The Shutdown command is queued and the thread woken above;
                // do not block the UI thread joining the overlay thread's
                // window teardown. Detaching lets that thread run its own
                // cleanup and exit. The start-failure path in `start` still
                // joins because there is no running overlay there.
                drop(join);
            }
        }
    }

    pub(super) fn start(
        monitor: MonitorRect,
        events: Sender<OverlayEvent>,
    ) -> Option<HandleControl> {
        let (tx, rx) = mpsc::channel::<OverlayCommand>();
        let (setup_tx, setup_rx) = mpsc::channel::<Option<u32>>();
        let join = thread::Builder::new()
            .name("openroom-overlay".to_string())
            .spawn(move || overlay_thread(monitor, events, rx, setup_tx))
            .ok()?;
        match setup_rx.recv() {
            Ok(Some(thread_id)) => Some(HandleControl {
                tx,
                thread_id,
                join: Some(join),
            }),
            // The thread reported a failed setup (or died first): reclaim it
            // and tell the caller the overlay is not available.
            _ => {
                let _ = join.join();
                None
            }
        }
    }

    /// The monitor rect of a share target in physical pixels, or `None` when
    /// the OS query fails. Every unsafe call below is a plain read of OS
    /// state with live, owned arguments.
    ///
    /// `Primary` and `Monitor(i)` resolve to the monitor's own rectangle.
    /// `Window`/`BrowserTab` resolve to the *window's* frame instead: viewers
    /// map normalised points onto the shared window picture, not onto the
    /// monitor it happens to sit on, so the overlay must span the window or
    /// every annotation lands offset. A degenerate frame (a minimised window)
    /// falls back to the monitor rect.
    pub(super) fn resolve_monitor_rect(target: &CaptureTarget) -> Option<MonitorRect> {
        let (monitor, window_bounds) = match target {
            CaptureTarget::Primary => {
                // SAFETY: a plain query with value arguments; the returned
                // handle is only passed to the monitor APIs below.
                let monitor =
                    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
                (monitor, None)
            }
            CaptureTarget::Monitor(index) => {
                let mut ordered = enum_monitors();
                if let Some(primary) = ordered.iter().position(|monitor| {
                    monitor_info(*monitor)
                        .is_some_and(|info| info.dwFlags & MONITORINFOF_PRIMARY != 0)
                }) {
                    ordered.swap(0, primary);
                }
                let monitor = ordered
                    .get(*index as usize)
                    .copied()
                    .or_else(|| ordered.first().copied())
                    .unwrap_or(null_mut());
                (monitor, None)
            }
            CaptureTarget::Window { hwnd, .. } | CaptureTarget::BrowserTab { hwnd, .. } => {
                let hwnd = *hwnd as usize as HWND;
                // SAFETY: a plain query with a window handle the picker read
                // from the OS; no ownership is taken.
                let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                (monitor, window_frame_rect(hwnd))
            }
        };
        let info = monitor_info(monitor)?;
        let monitor_bounds = (
            info.rcMonitor.left,
            info.rcMonitor.top,
            info.rcMonitor.right,
            info.rcMonitor.bottom,
        );
        // Window/tab shares map normalised points onto the window's picture,
        // not the monitor's; a frame that does not even intersect the nearest
        // monitor is a minimised window's offscreen placeholder, so the
        // monitor rect is the only usable geometry.
        let (left, top, right, bottom) = match window_bounds {
            Some(rect)
                if frame_is_usable(
                    (rect.left, rect.top, rect.right, rect.bottom),
                    monitor_bounds,
                ) =>
            {
                (rect.left, rect.top, rect.right, rect.bottom)
            }
            _ => monitor_bounds,
        };
        Some(monitor_rect_from_bounds(
            left,
            top,
            right,
            bottom,
            monitor_dpi_scale(monitor),
        ))
    }

    /// A window's visible frame in physical screen pixels: DWM's extended
    /// frame bounds (what the compositor shows, without the invisible resize
    /// border), falling back to `GetWindowRect` when DWM cannot describe the
    /// window (a minimised or DWM-less one).
    fn window_frame_rect(hwnd: HWND) -> Option<RECT> {
        let mut bounds = RECT::default();
        // SAFETY: hwnd is an OS-provided window handle and `bounds` is a live
        // out-parameter of exactly the size the call is told it has; the
        // attribute id is a non-negative constant, so widening it to the
        // API's u32 changes nothing.
        let dwm = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut bounds as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
        };
        if dwm >= 0 {
            return Some(bounds);
        }
        let mut rect = RECT::default();
        // SAFETY: same handle, and `rect` is a live RECT the call fills.
        if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
            Some(rect)
        } else {
            None
        }
    }

    /// Whether a window frame is usable overlay geometry: a non-empty
    /// rectangle that intersects `monitor` (both as `(left, top, right,
    /// bottom)`).
    ///
    /// A minimised window keeps a positive-area frame but far offscreen (DWM
    /// around -40000, `GetWindowRect` -32000), which would put the overlay
    /// and pill where nothing can be clicked. A window spanning monitors, or
    /// one on a second monitor with a negative origin, does intersect its
    /// nearest monitor and stays usable. Pure, so the cases are unit-tested.
    fn frame_is_usable(frame: (i32, i32, i32, i32), monitor: (i32, i32, i32, i32)) -> bool {
        let (fl, ft, fr, fb) = frame;
        let (ml, mt, mr, mb) = monitor;
        if fr <= fl || fb <= ft || mr <= ml || mb <= mt {
            return false;
        }
        fl < mr && ml < fr && ft < mb && mt < fb
    }

    /// A monitor rect from physical bounds: size clamped at zero (a
    /// degenerate monitor or window frame) and the DPI scale sanitised by
    /// [`MonitorRect::new`]. Pure, so the arithmetic is unit-tested.
    fn monitor_rect_from_bounds(
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        dpi_scale: f32,
    ) -> MonitorRect {
        MonitorRect::new(
            left,
            top,
            (right - left).max(0) as u32,
            (bottom - top).max(0) as u32,
            dpi_scale,
        )
    }

    /// The effective DPI scale of `monitor`, 1.0 when the OS refuses.
    fn monitor_dpi_scale(monitor: HMONITOR) -> f32 {
        let (mut dx, mut dy) = (96u32, 96u32);
        // SAFETY: `monitor` is an OS-provided handle (or null, which the API
        // refuses without touching memory) and both out-parameters are live
        // locals the call writes.
        let hr = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
        if hr >= 0 && dx > 0 {
            dx as f32 / 96.0
        } else {
            1.0
        }
    }

    /// The monitor handle's info block, or `None` when the OS refuses.
    fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..MONITORINFO::default()
        };
        // SAFETY: `monitor` came from the OS (MonitorFromPoint,
        // MonitorFromWindow or EnumDisplayMonitors) and `info` is a live
        // MONITORINFO whose cbSize names its own size, as the API requires.
        let ok = unsafe { GetMonitorInfoW(monitor, &mut info) };
        (ok != 0).then_some(info)
    }

    /// Every monitor in the system's enumeration order.
    fn enum_monitors() -> Vec<HMONITOR> {
        unsafe extern "system" fn collect(
            monitor: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            data: LPARAM,
        ) -> i32 {
            // SAFETY: `data` is the address of the live Vec in
            // `enum_monitors`, which outlives the enumeration and is not
            // touched elsewhere while the OS calls this.
            let list = unsafe { &mut *(data as *mut Vec<HMONITOR>) };
            list.push(monitor);
            1
        }
        let mut monitors: Vec<HMONITOR> = Vec::new();
        let data = &mut monitors as *mut Vec<HMONITOR> as isize;
        // SAFETY: a full-screen enumeration (null hdc and clip rect) with a
        // callback that only pushes into `monitors`; `data` is that Vec's
        // address and stays valid for the duration of the call.
        let _ = unsafe {
            EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(collect), data)
        };
        monitors
    }

    /// The overlay thread: create the windows, hand the thread id back to
    /// `start`, pump until shutdown, then tear everything down on this thread.
    fn overlay_thread(
        monitor: MonitorRect,
        events: Sender<OverlayEvent>,
        rx: Receiver<OverlayCommand>,
        setup: Sender<Option<u32>>,
    ) {
        // SAFETY: no arguments, no pointers; returns this thread's id.
        let thread_id = unsafe { GetCurrentThreadId() };
        match Runtime::new(monitor, events) {
            Ok(runtime) => {
                RUNTIME.with(|cell| *cell.borrow_mut() = Some(runtime));
                redraw_overlay();
                redraw_pill();
                if setup.send(Some(thread_id)).is_err() {
                    cleanup();
                    return;
                }
                message_loop(&rx);
                cleanup();
            }
            Err(reason) => {
                tracing::warn!(%reason, "presenter overlay could not start");
                let _ = setup.send(None);
            }
        }
    }

    /// Drop the runtime (and with it every window, DC, DIB and hotkey) while
    /// still on the overlay thread. An open text editor goes first so its
    /// subclass is restored before its window dies.
    fn cleanup() {
        let edit = with_runtime(|rt| rt.edit.take()).flatten();
        if let Some(hwnd) = edit {
            destroy_edit(hwnd);
        }
        let runtime = RUNTIME.with(|cell| cell.borrow_mut().take());
        drop(runtime);
    }

    fn message_loop(rx: &Receiver<OverlayCommand>) {
        loop {
            let mut msg = MSG::default();
            // SAFETY: `msg` is a live local the call fills; a null hwnd filter
            // asks for every message of this thread.
            let ret = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            if ret == 0 || ret == -1 {
                break;
            }
            if !drain_commands(rx) {
                break;
            }
            // SAFETY: `msg` was filled by GetMessageW just above and belongs
            // to this thread.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// Apply every queued command; `false` once Shutdown was seen.
    fn drain_commands(rx: &Receiver<OverlayCommand>) -> bool {
        while let Ok(cmd) = rx.try_recv() {
            if !apply_command(cmd) {
                return false;
            }
        }
        true
    }

    fn apply_command(cmd: OverlayCommand) -> bool {
        match cmd {
            OverlayCommand::Frame(frame) => {
                let animate = frame.animate;
                let ephemeral = has_ephemeral(&frame);
                with_runtime(|rt| {
                    rt.frame = frame;
                    rt.has_ephemeral = ephemeral;
                });
                tracing::trace!(animate, has_ephemeral = ephemeral, "overlay frame");
                redraw_overlay();
                sync_timer(animate);
                true
            }
            OverlayCommand::SetMode(mode) => {
                set_mode(mode);
                true
            }
            OverlayCommand::PillState(state) => {
                let mode = state.mode;
                with_runtime(|rt| {
                    // A pill state refreshes the drawable tool but never
                    // cancels a laser/eraser selection the pill itself made
                    // (proto ToolKind cannot name those).
                    if !matches!(rt.selected, ActiveTool::Laser | ActiveTool::Eraser) {
                        rt.selected = ActiveTool::Draw(state.tool);
                    }
                    rt.pill_state = state;
                });
                set_mode(mode);
                redraw_pill();
                reassert_pill_z();
                true
            }
            OverlayCommand::Shutdown => false,
        }
    }

    fn has_ephemeral(frame: &OverlayFrame) -> bool {
        !frame.live.is_empty() || !frame.lasers.is_empty() || !frame.tags.is_empty()
    }

    // ---- state -----------------------------------------------------------

    /// The tool the pointer currently acts with. Laser and eraser are overlay
    /// selections beyond the proto `ToolKind` (see the module docs).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ActiveTool {
        Draw(ToolKind),
        Laser,
        Eraser,
    }

    /// One pill control, in layout order.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PillButton {
        ModeToggle,
        Tool(ToolKind),
        Laser,
        Eraser,
        Color([u8; 4]),
        Width(u16),
        Undo,
        Redo,
        AllowViewers,
        ClearMine,
        ClearViewers,
        ClearAll,
    }

    /// A rectangle in pill client pixels. Own type rather than `RECT` so the
    /// layout stays a plain value a test can pin.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct PillRect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    }

    impl PillRect {
        fn right(&self) -> i32 {
            self.x + self.w
        }

        fn bottom(&self) -> i32 {
            self.y + self.h
        }

        fn contains(&self, px: i32, py: i32) -> bool {
            px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
        }

        /// Overlap test, used by the layout test only (the runtime hit test
        /// takes the first containing rect, which the layout's ordering
        /// guarantees is unambiguous).
        #[cfg(test)]
        fn intersects(&self, other: &Self) -> bool {
            self.x < other.right()
                && other.x < self.right()
                && self.y < other.bottom()
                && other.y < self.bottom()
        }
    }

    /// The pill's control layout for a `w` x `h` client area at `dpi`:
    /// mode toggle, seven tools, six colours, three widths, undo/redo,
    /// allow-viewers and the three clears, left to right, centred as a row.
    /// Pure, so the hit rects and the drawn rects cannot drift apart.
    fn pill_button_rects(w: i32, h: i32, dpi: f32) -> Vec<(PillButton, PillRect)> {
        let dpi = if dpi.is_finite() && dpi > 0.0 {
            dpi
        } else {
            1.0
        };
        let pad = (5.0 * dpi).round() as i32;
        let gap = (4.0 * dpi).round() as i32;
        let unit = (18.0 * dpi).round().max(1.0) as i32;
        let mode = (64.0 * dpi).round().max(1.0) as i32;
        let inner_h = (h - 2 * pad).max(1);
        let mut out: Vec<(PillButton, PillRect)> = Vec::new();
        let mut x = pad;
        let mut push = |button: PillButton, width: i32| {
            out.push((
                button,
                PillRect {
                    x,
                    y: pad,
                    w: width,
                    h: inner_h,
                },
            ));
            x += width + gap;
        };
        push(PillButton::ModeToggle, mode);
        for tool in [
            ToolKind::Pen,
            ToolKind::Highlighter,
            ToolKind::Arrow,
            ToolKind::Rect,
            ToolKind::Text,
        ] {
            push(PillButton::Tool(tool), unit);
        }
        push(PillButton::Laser, unit);
        push(PillButton::Eraser, unit);
        for color in PILL_COLORS {
            push(PillButton::Color(color), unit);
        }
        for width in PILL_WIDTHS_BP {
            push(PillButton::Width(width), unit);
        }
        push(PillButton::Undo, unit);
        push(PillButton::Redo, unit);
        push(PillButton::AllowViewers, unit);
        push(PillButton::ClearMine, unit);
        push(PillButton::ClearViewers, unit);
        push(PillButton::ClearAll, unit);
        // Centre the row in the pill; never shift it off the left edge.
        let total = out.last().map_or(0, |(_, rect)| rect.right());
        let shift = ((w - total) / 2).max(0);
        for (_, rect) in &mut out {
            rect.x += shift;
        }
        out
    }

    /// The pill window's size in physical pixels for `monitor`.
    fn pill_size(monitor: MonitorRect) -> (i32, i32) {
        let dpi = monitor.dpi_scale;
        (
            ((PILL_W as f32) * dpi).round().max(1.0) as i32,
            ((PILL_H as f32) * dpi).round().max(1.0) as i32,
        )
    }

    /// The pill window's top-left in physical screen pixels: top centre of
    /// the monitor, 8 DIPs down.
    fn pill_origin(monitor: MonitorRect) -> (i32, i32) {
        let (w, _) = pill_size(monitor);
        let x = monitor.left + (monitor.width as i32 - w) / 2;
        let y = monitor.top + (8.0 * monitor.dpi_scale).round() as i32;
        (x, y)
    }

    /// Esc's effect on the mode: annotation leaves it, anything else is
    /// already out. Pure.
    fn next_mode_on_escape(mode: OverlayMode) -> OverlayMode {
        match mode {
            OverlayMode::Annotate => OverlayMode::Mouse,
            OverlayMode::Mouse => OverlayMode::Mouse,
        }
    }

    /// The extended style of the drawing surface for `mode`: always layered,
    /// topmost, tool-window and non-activating; click-through only in mouse
    /// mode.
    fn overlay_ex_style(mode: OverlayMode) -> u32 {
        let base = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        match mode {
            OverlayMode::Mouse => base | WS_EX_TRANSPARENT,
            OverlayMode::Annotate => base,
        }
    }

    /// The runtime of the overlay thread: windows, surfaces, selection and
    /// pill state. Lives in the [`RUNTIME`] thread-local on that thread only.
    struct Runtime {
        monitor: MonitorRect,
        events: Sender<OverlayEvent>,
        mode: OverlayMode,
        pill_state: PillState,
        selected: ActiveTool,
        frame: OverlayFrame,
        has_ephemeral: bool,
        last_norm: Option<NormPoint>,
        pointer_down: bool,
        pill_drag: Option<(i32, i32)>,
        timer_running: bool,
        edit: Option<HWND>,
        hotkey: HotkeyGuard,
        overlay: WindowGuard,
        pill: WindowGuard,
        overlay_surface: LayeredSurface,
        pill_surface: LayeredSurface,
    }

    impl Runtime {
        fn new(monitor: MonitorRect, events: Sender<OverlayEvent>) -> Result<Self, String> {
            if !ensure_class_registered() {
                return Err("overlay window class registration failed".to_string());
            }
            let (pill_w, pill_h) = pill_size(monitor);
            let (pill_x, pill_y) = pill_origin(monitor);
            let overlay = create_window(
                overlay_ex_style(OverlayMode::Mouse),
                monitor.left,
                monitor.top,
                monitor.width as i32,
                monitor.height as i32,
                "OpenRoom annotation overlay",
            )
            .ok_or_else(|| "overlay window creation failed".to_string())?;
            let pill = create_window(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                pill_x,
                pill_y,
                pill_w,
                pill_h,
                "OpenRoom annotation pill",
            )
            .ok_or_else(|| "pill window creation failed".to_string())?;
            apply_capture_exclusion(overlay.hwnd(), "drawing surface");
            apply_capture_exclusion(pill.hwnd(), "pill");
            // SAFETY: both handles are this thread's windows, shown without
            // activation (the overlay must never steal the foreground).
            unsafe {
                ShowWindow(overlay.hwnd(), SW_SHOWNA);
                ShowWindow(pill.hwnd(), SW_SHOWNA);
            }
            // SAFETY: pill and overlay are this thread's windows; insert-after
            // puts the pill directly above the surface without moving,
            // sizing or activating either.
            unsafe {
                SetWindowPos(
                    pill.hwnd(),
                    overlay.hwnd(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            let overlay_surface = LayeredSurface::new(monitor.width, monitor.height)
                .ok_or_else(|| "overlay drawing surface creation failed".to_string())?;
            let pill_surface = LayeredSurface::new(pill_w.max(1) as u32, pill_h.max(1) as u32)
                .ok_or_else(|| "pill drawing surface creation failed".to_string())?;
            let hotkey = HotkeyGuard::new(overlay.hwnd());
            tracing::info!(
                monitor = ?monitor,
                pill_w,
                pill_h,
                "presenter overlay windows created"
            );
            Ok(Self {
                monitor,
                events,
                mode: OverlayMode::Mouse,
                pill_state: PillState::default(),
                selected: ActiveTool::Draw(ToolKind::Pen),
                frame: OverlayFrame::default(),
                has_ephemeral: false,
                last_norm: None,
                pointer_down: false,
                pill_drag: None,
                timer_running: false,
                edit: None,
                hotkey,
                overlay,
                pill,
                overlay_surface,
                pill_surface,
            })
        }
    }

    /// Run `f` against this thread's runtime, if this thread has one.
    fn with_runtime<R>(f: impl FnOnce(&mut Runtime) -> R) -> Option<R> {
        RUNTIME.with(|cell| cell.borrow_mut().as_mut().map(f))
    }

    // ---- windows ---------------------------------------------------------

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn module_instance() -> windows_sys::Win32::Foundation::HINSTANCE {
        // SAFETY: a null module name asks for this executable's own module
        // handle, which always exists while the process runs.
        unsafe { GetModuleHandleW(null()) }
    }

    /// Register [`OVERLAY_CLASS`] once per process. Concurrent callers are
    /// harmless: the loser sees `ERROR_CLASS_ALREADY_EXISTS` and that is
    /// success too.
    fn ensure_class_registered() -> bool {
        if CLASS_REGISTERED.load(Ordering::Acquire) {
            return true;
        }
        let class = wide(OVERLAY_CLASS);
        // SAFETY: a system cursor resource request; IDC_ARROW is a constant
        // resource id and no pointer is dereferenced here.
        let cursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module_instance(),
            hIcon: null_mut(),
            hCursor: cursor,
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
        };
        // SAFETY: `wc` is a fully initialised WNDCLASSW whose string pointer
        // outlives this call; RegisterClassW copies what it keeps.
        let atom = unsafe { RegisterClassW(&wc) };
        if atom == 0 {
            // SAFETY: reads this thread's last-error value; nothing to
            // dereference.
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                tracing::warn!(error = err, "overlay window class registration failed");
                return false;
            }
        }
        CLASS_REGISTERED.store(true, Ordering::Release);
        true
    }

    fn create_window(
        ex_style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        title: &str,
    ) -> Option<WindowGuard> {
        let class = wide(OVERLAY_CLASS);
        let title = wide(title);
        // SAFETY: both wide strings outlive the call; every handle argument is
        // null (no parent, menu or instance parameter beyond this module's own
        // instance) and the style is a plain bit set.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                x,
                y,
                w.max(1),
                h.max(1),
                null_mut(),
                null_mut(),
                module_instance(),
                null(),
            )
        };
        if hwnd.is_null() {
            tracing::warn!(x, y, w, h, "overlay window creation failed");
            None
        } else {
            Some(WindowGuard::new(hwnd))
        }
    }

    /// Keep `hwnd` out of every capture API and log what the platform said.
    fn apply_capture_exclusion(hwnd: HWND, what: &str) {
        // SAFETY: hwnd is this thread's own window; the call only sets a
        // display-affinity attribute and reads nothing else.
        let ok = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
        if ok != 0 {
            tracing::info!(what, "capture exclusion active (WDA_EXCLUDEFROMCAPTURE)");
        } else {
            tracing::warn!(
                what,
                "capture exclusion refused; annotations may appear in the share"
            );
        }
    }

    /// An owned window handle: destroyed exactly once, on drop or by an
    /// explicit [`WindowGuard::destroy`].
    struct WindowGuard(Option<HWND>);

    impl WindowGuard {
        fn new(hwnd: HWND) -> Self {
            Self(Some(hwnd))
        }

        fn hwnd(&self) -> HWND {
            self.0.unwrap_or(null_mut())
        }

        fn destroy(&mut self) {
            if let Some(hwnd) = self.0.take() {
                // SAFETY: hwnd came from CreateWindowExW on this thread and
                // `take` guarantees it is destroyed at most once.
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
        }
    }

    impl Drop for WindowGuard {
        fn drop(&mut self) {
            self.destroy();
        }
    }

    // ---- mode, timer, hotkey ---------------------------------------------

    fn set_mode(mode: OverlayMode) {
        let changed = with_runtime(|rt| {
            if rt.mode == mode {
                false
            } else {
                rt.mode = mode;
                rt.pill_state.mode = mode;
                true
            }
        })
        .unwrap_or(false);
        if !changed {
            return;
        }
        let hwnd = with_runtime(|rt| rt.overlay.hwnd()).unwrap_or(null_mut());
        if !hwnd.is_null() {
            // SAFETY: hwnd is this thread's overlay window; the value is a
            // plain extended-style bit set, and the follow-up SetWindowPos
            // with SWP_FRAMECHANGED is the documented way to make a style
            // change take effect without moving or activating the window.
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, overlay_ex_style(mode) as isize);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
        match mode {
            OverlayMode::Annotate => {
                let registered = with_runtime(|rt| rt.hotkey.register()).unwrap_or(false);
                if !registered {
                    tracing::warn!(
                        "Esc hotkey registration failed; the pill's Mouse button still leaves annotation mode"
                    );
                    // SAFETY: hwnd is this thread's window and the call only
                    // requests the foreground (it sends no message to us).
                    // This is the best-effort fallback: with the overlay
                    // foreground its WM_KEYDOWN Esc path works even without
                    // the hotkey.
                    unsafe {
                        SetForegroundWindow(hwnd);
                    }
                }
                reassert_pill_z();
            }
            OverlayMode::Mouse => {
                let _ = with_runtime(|rt| rt.hotkey.unregister());
            }
        }
        redraw_overlay();
        redraw_pill();
    }

    /// Esc (keyboard or hotkey) leaves annotation mode. Pure mode decision is
    /// [`next_mode_on_escape`].
    fn escape_to_mouse() {
        let mode = with_runtime(|rt| rt.mode).unwrap_or(OverlayMode::Mouse);
        let next = next_mode_on_escape(mode);
        if next != mode {
            set_mode(next);
            send_event(OverlayEvent::ModeToggle(next));
        }
    }

    fn send_event(event: OverlayEvent) {
        with_runtime(|rt| {
            if rt.events.send(event).is_err() {
                tracing::debug!("overlay event receiver dropped");
            }
        });
    }

    /// Put the pill directly above the drawing surface again (a mode change
    /// must not let the full-monitor surface swallow the pill's clicks).
    fn reassert_pill_z() {
        let (pill, overlay) = with_runtime(|rt| (rt.pill.hwnd(), rt.overlay.hwnd()))
            .unwrap_or((null_mut(), null_mut()));
        if pill.is_null() || overlay.is_null() {
            return;
        }
        // SAFETY: both are this thread's windows; insert-after only reorders
        // them in the topmost band.
        unsafe {
            SetWindowPos(
                pill,
                overlay,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// Start the 16 ms timer while `animate`, stop it otherwise.
    fn sync_timer(animate: bool) {
        let hwnd = with_runtime(|rt| rt.overlay.hwnd()).unwrap_or(null_mut());
        if hwnd.is_null() {
            return;
        }
        let running = with_runtime(|rt| rt.timer_running).unwrap_or(false);
        if animate && !running {
            // SAFETY: hwnd is this thread's window and TIMER_ID is ours; a
            // null callback means WM_TIMER is posted to the window.
            let id = unsafe { SetTimer(hwnd, TIMER_ID, TIMER_MS, None) };
            with_runtime(|rt| rt.timer_running = id != 0);
        } else if !animate && running {
            // SAFETY: kills the timer that was set above on the same window.
            unsafe {
                KillTimer(hwnd, TIMER_ID);
            }
            with_runtime(|rt| rt.timer_running = false);
        }
    }

    fn stop_timer() {
        let hwnd = with_runtime(|rt| rt.overlay.hwnd()).unwrap_or(null_mut());
        if hwnd.is_null() {
            return;
        }
        // SAFETY: kills this module's timer on this thread's window.
        unsafe {
            KillTimer(hwnd, TIMER_ID);
        }
        with_runtime(|rt| rt.timer_running = false);
    }

    /// An owned Esc global hotkey: registered while annotating, released on
    /// mode change or drop.
    struct HotkeyGuard {
        hwnd: HWND,
        registered: bool,
    }

    impl HotkeyGuard {
        fn new(hwnd: HWND) -> Self {
            Self {
                hwnd,
                registered: false,
            }
        }

        fn register(&mut self) -> bool {
            if self.registered {
                return true;
            }
            // SAFETY: hwnd is this thread's overlay window; id 1 is used only
            // by this guard, modifiers 0 is the plain Esc combination.
            let ok = unsafe { RegisterHotKey(self.hwnd, HOTKEY_ID, 0, u32::from(VK_ESCAPE)) } != 0;
            self.registered = ok;
            if ok {
                tracing::info!("Esc hotkey registered for annotation mode");
            }
            ok
        }

        fn unregister(&mut self) {
            if self.registered {
                // SAFETY: pairs the successful RegisterHotKey above, same
                // window and id.
                unsafe {
                    UnregisterHotKey(self.hwnd, HOTKEY_ID);
                }
                self.registered = false;
            }
        }
    }

    impl Drop for HotkeyGuard {
        fn drop(&mut self) {
            self.unregister();
        }
    }

    // ---- redraw ----------------------------------------------------------

    fn redraw_overlay() {
        with_runtime(|rt| {
            let dpi = rt.monitor.dpi_scale;
            paint_overlay(&mut rt.overlay_surface.pixmap, dpi, rt.mode, &rt.frame);
            copy_pixmap_to_dib(&rt.overlay_surface.pixmap, &rt.overlay_surface.dib);
            draw_overlay_text(&rt.overlay_surface, rt.monitor, &rt.frame);
            present(rt.overlay.hwnd(), &rt.overlay_surface);
        });
    }

    fn redraw_pill() {
        with_runtime(|rt| {
            let dpi = rt.monitor.dpi_scale;
            let state = rt.pill_state.clone();
            let selected = rt.selected;
            paint_pill(&mut rt.pill_surface.pixmap, dpi, &state, selected);
            copy_pixmap_to_dib(&rt.pill_surface.pixmap, &rt.pill_surface.dib);
            paint_pill_text(
                rt.pill_surface.memdc.hdc,
                rt.pill_surface.dib.width as i32,
                rt.pill_surface.dib.height as i32,
                dpi,
                &state,
            );
            // GDI writes the labels' RGB but leaves alpha at zero; repair it
            // exactly like the overlay pass so the labels survive the blit.
            let bits = {
                // SAFETY: bits is the pill DIB's own writable storage of
                // byte_len bytes; the pixmap has the same geometry.
                unsafe {
                    std::slice::from_raw_parts_mut(
                        rt.pill_surface.dib.bits,
                        rt.pill_surface.dib.byte_len(),
                    )
                }
            };
            fix_gdi_text_alpha(bits, rt.pill_surface.pixmap.data());
            present(rt.pill.hwnd(), &rt.pill_surface);
        });
    }

    /// Copy the premultiplied RGBA pixmap into the DIB as premultiplied BGRA,
    /// then blit it to the window with per-pixel alpha.
    fn present(hwnd: HWND, surface: &LayeredSurface) -> bool {
        if hwnd.is_null() {
            return false;
        }
        // SAFETY: hwnd is this thread's layered window; the DC is released
        // below, exactly once.
        let screen = unsafe { GetDC(hwnd) };
        if screen.is_null() {
            return false;
        }
        let size = SIZE {
            cx: surface.dib.width as i32,
            cy: surface.dib.height as i32,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: `screen` is the window's DC; the source DC holds the DIB of
        // exactly `size` pixels; `src` and `blend` are live locals;
        // ULW_ALPHA is the per-pixel-alpha update mode. A null destination
        // point keeps the window where it is.
        let ok = unsafe {
            UpdateLayeredWindow(
                hwnd,
                screen,
                null(),
                &size,
                surface.memdc.hdc,
                &src,
                0,
                &blend,
                ULW_ALPHA,
            )
        } != 0;
        // SAFETY: `screen` came from GetDC(hwnd) above and is released once.
        unsafe {
            ReleaseDC(hwnd, screen);
        }
        ok
    }

    // ---- GDI text --------------------------------------------------------

    /// Draw multi-line GDI text onto the DIB's memory DC. The caller runs
    /// [`fix_gdi_text_alpha`] afterwards because GDI leaves alpha at zero.
    fn draw_gdi_text(hdc: HDC, text: &str, x: i32, y: i32, color_rgba: u32, font: HFONT) {
        if hdc.is_null() || font.is_null() || text.is_empty() {
            return;
        }
        // SAFETY: hdc is the surface's memory DC and `font` was created (or
        // requested as a stock object) by this module; the returned handle is
        // the previously selected object, restored before returning.
        let old = unsafe { SelectObject(hdc, font) };
        // SAFETY: hdc is live; TRANSPARENT keeps the text background from
        // painting over the pixmap's pixels and the colour is a plain value.
        unsafe {
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, colorref(color_rgba));
        }
        let mut line_y = y;
        for line in text.split('\n') {
            let line = wide(line);
            let mut size = SIZE::default();
            // SAFETY: the wide string is NUL-terminated and `size` is a live
            // out-parameter.
            let measured = unsafe {
                GetTextExtentPoint32W(hdc, line.as_ptr(), line.len() as i32 - 1, &mut size)
            };
            if measured == 0 {
                break;
            }
            // SAFETY: hdc is live, the string buffer outlives the call and the
            // character count excludes the NUL.
            unsafe {
                TextOutW(hdc, x, line_y, line.as_ptr(), line.len() as i32 - 1);
            }
            line_y += size.cy.max(1);
        }
        // SAFETY: restores exactly the object SelectObject returned above.
        unsafe {
            SelectObject(hdc, old);
        }
    }

    /// The pixel extent of `text` under `font`, selected into `hdc` for the
    /// measurement and restored afterwards; `(0, 0)` when it fails.
    fn measure_text(hdc: HDC, font: HFONT, text: &str) -> (i32, i32) {
        if hdc.is_null() || font.is_null() || text.is_empty() {
            return (0, 0);
        }
        let wide = wide(text);
        // SAFETY: hdc is live and `font` is a valid font handle; the previous
        // object is restored below.
        let old = unsafe { SelectObject(hdc, font) };
        let mut size = SIZE::default();
        let ok = {
            // SAFETY: the wide string is NUL-terminated and `size` is a live
            // out-parameter.
            unsafe { GetTextExtentPoint32W(hdc, wide.as_ptr(), wide.len() as i32 - 1, &mut size) }
        };
        // SAFETY: restores exactly what was selected above.
        unsafe {
            SelectObject(hdc, old);
        }
        if ok == 0 { (0, 0) } else { (size.cx, size.cy) }
    }

    /// GDI writes RGB but not alpha into a 32-bpp DIB; any pixel whose RGB
    /// moved from the tiny-skia image is text (or its antialiasing) and is
    /// made opaque so the layered blit keeps it.
    fn fix_gdi_text_alpha(dst_bgra: &mut [u8], src_rgba: &[u8]) {
        let (dst, _) = dst_bgra.as_chunks_mut::<4>();
        let (src, _) = src_rgba.as_chunks::<4>();
        for (dst, src) in dst.iter_mut().zip(src) {
            if dst[0] != src[2] || dst[1] != src[1] || dst[2] != src[0] {
                dst[3] = 255;
            }
        }
    }

    /// Window text for the overlay: canvas text objects and author tag names,
    /// the two things tiny-skia cannot draw.
    fn draw_overlay_text(surface: &LayeredSurface, monitor: MonitorRect, frame: &OverlayFrame) {
        let hdc = surface.memdc.hdc;
        if hdc.is_null() {
            return;
        }
        let geom = SurfaceGeom::new(monitor.width, monitor.height, monitor.dpi_scale);
        let mut drew = false;
        let max_side = geom.w.max(geom.h) as f32;
        for object in &frame.objects {
            let CanvasObjectData::Text {
                color_rgba,
                font_size_bp,
                pos,
                text,
            } = object
            else {
                continue;
            };
            let height = (f32::from(*font_size_bp) / 10_000.0 * max_side)
                .round()
                .clamp(8.0, 400.0) as i32;
            let font = FontGuard::ui(height, true);
            let (x, y) = norm_px(*pos, geom);
            draw_gdi_text(
                hdc,
                text,
                x.round() as i32,
                y.round() as i32,
                *color_rgba,
                font.hfont(),
            );
            drew = true;
        }
        if !frame.tags.is_empty() {
            let dpi = monitor.dpi_scale;
            let font = FontGuard::ui((11.0 * dpi).round().max(8.0) as i32, false);
            for tag in &frame.tags {
                let rect = tag_rect(tag, geom);
                draw_gdi_text(
                    hdc,
                    &tag.name,
                    rect.x + (4.0 * dpi).round() as i32,
                    rect.y + (2.0 * dpi).round() as i32,
                    0xFFFF_FFFF,
                    font.hfont(),
                );
                drew = true;
            }
        }
        if drew {
            let bits = {
                // SAFETY: bits is the DIB's own writable pixel storage of
                // byte_len bytes; the pixmap has the same geometry.
                unsafe { std::slice::from_raw_parts_mut(surface.dib.bits, surface.dib.byte_len()) }
            };
            fix_gdi_text_alpha(bits, surface.pixmap.data());
        }
    }

    // ---- pill ------------------------------------------------------------

    fn paint_pill(pm: &mut Pixmap, dpi: f32, state: &PillState, selected: ActiveTool) {
        pm.fill(Color::TRANSPARENT);
        let (w, h) = (pm.width() as f32, pm.height() as f32);
        if let Some(path) = rounded_rect_path(0.0, 0.0, w, h, 10.0 * dpi) {
            // The glass face: the same three-stop material as the in-window
            // floating bars, with the rim highlight the CSS `inset 0 1px 0`
            // would draw.
            fill_vertical(
                pm,
                &path,
                (0.0, 0.0, w, h),
                &[
                    (0.0, Color::from_rgba8(50, 50, 58, 235)),
                    (0.5, Color::from_rgba8(16, 16, 20, 235)),
                    (1.0, Color::from_rgba8(28, 28, 34, 240)),
                ],
            );
            stroke_path(pm, &path, Color::from_rgba8(255, 255, 255, 60), dpi);
        }
        for (button, rect) in pill_button_rects(w as i32, h as i32, dpi) {
            let active = match button {
                PillButton::ModeToggle => state.mode == OverlayMode::Annotate,
                PillButton::Tool(kind) => selected == ActiveTool::Draw(kind),
                PillButton::Laser => selected == ActiveTool::Laser,
                PillButton::Eraser => selected == ActiveTool::Eraser,
                PillButton::Color(color) => color == state.color_rgba,
                PillButton::Width(width) => width == state.width_bp,
                PillButton::AllowViewers => state.allow_viewers,
                _ => false,
            };
            let (rx, ry, rw, rh) = (rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32);
            match button {
                PillButton::Color(color) => {
                    let inset = (4.0 * dpi).round();
                    let side = (rw.min(rh) - 2.0 * inset).max(2.0);
                    let sx = rx + (rw - side) / 2.0;
                    let sy = ry + (rh - side) / 2.0;
                    if let Some(path) = rounded_rect_path(sx, sy, side, side, 3.0 * dpi) {
                        let [r, g, b, a] = color;
                        fill_path(pm, &path, Color::from_rgba8(r, g, b, a));
                    }
                    if active
                        && let Some(path) =
                            rounded_rect_path(rx + 1.0, ry + 1.0, rw - 2.0, rh - 2.0, 3.0 * dpi)
                    {
                        stroke_path(pm, &path, Color::from_rgba8(255, 255, 255, 200), 1.5 * dpi);
                    }
                }
                PillButton::AllowViewers => {
                    if let Some(path) = rounded_rect_path(rx, ry, rw, rh, 4.0 * dpi) {
                        if state.allow_viewers {
                            fill_vertical(pm, &path, (rx, ry, rw, rh), &lacquer_stops());
                        } else {
                            fill_path(pm, &path, Color::from_rgba8(120, 120, 128, 150));
                        }
                    }
                }
                PillButton::ClearMine | PillButton::ClearViewers | PillButton::ClearAll => {
                    if let Some(path) = rounded_rect_path(rx, ry, rw, rh, 4.0 * dpi) {
                        fill_path(pm, &path, Color::from_rgba8(158, 15, 31, 170));
                    }
                }
                _ => {
                    if active && let Some(path) = rounded_rect_path(rx, ry, rw, rh, 4.0 * dpi) {
                        fill_vertical(pm, &path, (rx, ry, rw, rh), &lacquer_stops());
                    }
                }
            }
        }
    }

    /// The Deep Red lacquer stops shared by every active pill control.
    fn lacquer_stops() -> [(f32, Color); 4] {
        [
            (0.0, Color::from_rgba8(0xf2, 0x49, 0x5b, 255)),
            (0.46, Color::from_rgba8(0xc4, 0x17, 0x2a, 255)),
            (0.53, Color::from_rgba8(0x60, 0x07, 0x11, 255)),
            (1.0, Color::from_rgba8(0xc4, 0x17, 0x2a, 255)),
        ]
    }

    /// The pill's GDI labels, at the same rects the hit test uses.
    fn paint_pill_text(hdc: HDC, w: i32, h: i32, dpi: f32, state: &PillState) {
        if hdc.is_null() {
            return;
        }
        let font = FontGuard::ui((11.0 * dpi).round().max(8.0) as i32, false);
        for (button, rect) in pill_button_rects(w, h, dpi) {
            let label = match button {
                PillButton::ModeToggle => match state.mode {
                    OverlayMode::Mouse => "Mouse",
                    OverlayMode::Annotate => "Annotate",
                },
                PillButton::Tool(ToolKind::Pen) => "P",
                PillButton::Tool(ToolKind::Highlighter) => "H",
                PillButton::Tool(ToolKind::Arrow) => "A",
                PillButton::Tool(ToolKind::Rect) => "R",
                PillButton::Tool(ToolKind::Text) => "T",
                PillButton::Laser => "L",
                PillButton::Eraser => "E",
                PillButton::Color(_) => continue,
                PillButton::Width(width) => {
                    if width <= PILL_WIDTHS_BP[0] {
                        "S"
                    } else if width <= PILL_WIDTHS_BP[1] {
                        "M"
                    } else {
                        "L"
                    }
                }
                PillButton::Undo => "U",
                PillButton::Redo => "R",
                PillButton::AllowViewers => "V",
                PillButton::ClearMine => "M",
                PillButton::ClearViewers => "W",
                PillButton::ClearAll => "A",
            };
            let (text_w, text_h) = measure_text(hdc, font.hfont(), label);
            if text_w == 0 && text_h == 0 {
                continue;
            }
            let x = rect.x + (rect.w - text_w) / 2;
            let y = rect.y + (rect.h - text_h) / 2;
            draw_gdi_text(hdc, label, x, y, PILL_TEXT, font.hfont());
        }
    }

    fn on_pill_down(x: i32, y: i32) {
        let hit = with_runtime(|rt| {
            let (w, h) = (
                rt.pill_surface.dib.width as i32,
                rt.pill_surface.dib.height as i32,
            );
            pill_button_rects(w, h, rt.monitor.dpi_scale)
                .into_iter()
                .find_map(|(button, rect)| rect.contains(x, y).then_some(button))
        })
        .flatten();
        match hit {
            Some(button) => on_pill_button(button),
            None => {
                with_runtime(|rt| rt.pill_drag = Some((x, y)));
                let pill = with_runtime(|rt| rt.pill.hwnd()).unwrap_or(null_mut());
                if !pill.is_null() {
                    // SAFETY: capturing the mouse for this thread's own pill
                    // window while the user drags it; released on button-up.
                    unsafe {
                        SetCapture(pill);
                    }
                }
            }
        }
    }

    fn on_pill_move(_x: i32, _y: i32) {
        let drag = with_runtime(|rt| rt.pill_drag).flatten();
        let Some((offset_x, offset_y)) = drag else {
            return;
        };
        let mut cursor = POINT::default();
        // SAFETY: `cursor` is a live out-parameter for the current cursor
        // position; no window is touched.
        let got_cursor = unsafe { GetCursorPos(&mut cursor) };
        if got_cursor == 0 {
            return;
        }
        let pill = with_runtime(|rt| rt.pill.hwnd()).unwrap_or(null_mut());
        if pill.is_null() {
            return;
        }
        // SAFETY: moving this thread's own pill window to follow the drag;
        // no resize, no activation, z-order unchanged.
        unsafe {
            SetWindowPos(
                pill,
                null_mut(),
                cursor.x - offset_x,
                cursor.y - offset_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }

    fn on_pill_up() {
        with_runtime(|rt| rt.pill_drag = None);
        // SAFETY: releases the capture taken in `on_pill_down`; a no-op when
        // this thread holds no capture.
        unsafe {
            ReleaseCapture();
        }
    }

    fn on_pill_button(button: PillButton) {
        match button {
            PillButton::ModeToggle => {
                let mode = with_runtime(|rt| match rt.mode {
                    OverlayMode::Mouse => OverlayMode::Annotate,
                    OverlayMode::Annotate => OverlayMode::Mouse,
                })
                .unwrap_or(OverlayMode::Annotate);
                set_mode(mode);
                send_event(OverlayEvent::ModeToggle(mode));
            }
            PillButton::Tool(kind) => {
                with_runtime(|rt| rt.selected = ActiveTool::Draw(kind));
                send_event(OverlayEvent::ToolSelected(kind));
            }
            PillButton::Laser => {
                with_runtime(|rt| rt.selected = ActiveTool::Laser);
                send_event(OverlayEvent::LaserSelected);
            }
            PillButton::Eraser => {
                with_runtime(|rt| rt.selected = ActiveTool::Eraser);
                send_event(OverlayEvent::EraserSelected);
            }
            PillButton::Color(color) => {
                with_runtime(|rt| rt.pill_state.color_rgba = color);
                send_event(OverlayEvent::ColorSelected(color));
            }
            PillButton::Width(width) => {
                with_runtime(|rt| rt.pill_state.width_bp = width);
                send_event(OverlayEvent::WidthSelected(width));
            }
            PillButton::Undo => send_event(OverlayEvent::UndoPressed),
            PillButton::Redo => send_event(OverlayEvent::RedoPressed),
            PillButton::AllowViewers => {
                let next = with_runtime(|rt| {
                    rt.pill_state.allow_viewers = !rt.pill_state.allow_viewers;
                    rt.pill_state.allow_viewers
                })
                .unwrap_or(false);
                send_event(OverlayEvent::AllowViewersToggled(next));
            }
            PillButton::ClearMine => send_event(OverlayEvent::ClearPressed(ClearMode::ClearMine)),
            PillButton::ClearViewers => {
                send_event(OverlayEvent::ClearPressed(ClearMode::ClearViewers))
            }
            PillButton::ClearAll => send_event(OverlayEvent::ClearPressed(ClearMode::ClearPage)),
        }
        redraw_pill();
    }

    // ---- pointer input ---------------------------------------------------

    fn on_overlay_down(x: i32, y: i32) {
        // Screen position and anchor of a text editor this press asked for.
        let opened: Option<(i32, i32, NormPoint)> = with_runtime(|rt| {
            let norm = rt
                .monitor
                .physical_to_norm(x + rt.monitor.left, y + rt.monitor.top)?;
            rt.last_norm = Some(norm);
            match rt.selected {
                ActiveTool::Draw(ToolKind::Text) => {
                    Some((x + rt.monitor.left, y + rt.monitor.top, norm))
                }
                ActiveTool::Laser => {
                    let _ = rt.events.send(OverlayEvent::LaserAt(norm));
                    None
                }
                _ => {
                    rt.pointer_down = true;
                    let _ = rt.events.send(OverlayEvent::Pointer {
                        phase: PointerPhase::Down,
                        norm,
                    });
                    None
                }
            }
        })
        .flatten();
        let capture = with_runtime(|rt| rt.pointer_down).unwrap_or(false);
        if capture {
            let hwnd = with_runtime(|rt| rt.overlay.hwnd()).unwrap_or(null_mut());
            // SAFETY: capturing the mouse for this thread's own overlay while
            // the button is down; released on button-up.
            unsafe {
                SetCapture(hwnd);
            }
        }
        if let Some((screen_x, screen_y, at)) = opened {
            open_edit(screen_x, screen_y, at);
        }
    }

    fn on_overlay_move(x: i32, y: i32) {
        with_runtime(|rt| {
            let Some(norm) = rt
                .monitor
                .physical_to_norm(x + rt.monitor.left, y + rt.monitor.top)
            else {
                return;
            };
            rt.last_norm = Some(norm);
            match rt.selected {
                ActiveTool::Laser => {
                    let _ = rt.events.send(OverlayEvent::LaserAt(norm));
                }
                _ if rt.pointer_down => {
                    let _ = rt.events.send(OverlayEvent::Pointer {
                        phase: PointerPhase::Move,
                        norm,
                    });
                }
                _ => {}
            }
        });
    }

    fn on_overlay_up() {
        if end_pointer() {
            // SAFETY: releases the capture taken on button-down.
            unsafe {
                ReleaseCapture();
            }
        }
    }

    /// Close an in-progress pointer interaction, reporting its `Up` edge to
    /// the app; `true` when there was one. Also used when the mouse capture is
    /// lost (alt-tab, a popup taking it), so the app's live stroke never
    /// dangles waiting for a button-up it will not see.
    fn end_pointer() -> bool {
        with_runtime(|rt| {
            if !rt.pointer_down {
                return false;
            }
            rt.pointer_down = false;
            if let Some(norm) = rt.last_norm {
                let _ = rt.events.send(OverlayEvent::Pointer {
                    phase: PointerPhase::Up,
                    norm,
                });
            }
            true
        })
        .unwrap_or(false)
    }

    // ---- text editor -----------------------------------------------------

    /// The subclass context of one inline text editor.
    struct EditCtx {
        prev_raw: isize,
        at: NormPoint,
        events: Sender<OverlayEvent>,
    }

    fn open_edit(screen_x: i32, screen_y: i32, at: NormPoint) {
        let info = with_runtime(|rt| {
            (
                rt.monitor.dpi_scale,
                rt.overlay.hwnd(),
                rt.events.clone(),
                rt.edit.take(),
            )
        });
        let Some((dpi, owner, events, previous)) = info else {
            return;
        };
        if let Some(old) = previous {
            destroy_edit(old);
        }
        if owner.is_null() {
            return;
        }
        let class = wide("EDIT");
        let empty = wide("");
        // SAFETY: the class and title strings outlive the call; owner is this
        // thread's overlay window used only as the popup's owner; all other
        // handles are null. A plain EDIT control with no parent does its own
        // painting and editing.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                empty.as_ptr(),
                WS_POPUP | WS_BORDER | (ES_AUTOHSCROLL as u32),
                screen_x,
                screen_y,
                ((220.0 * dpi).round() as i32).max(40),
                ((28.0 * dpi).round() as i32).max(18),
                owner,
                null_mut(),
                module_instance(),
                null(),
            )
        };
        if hwnd.is_null() {
            tracing::warn!("annotation text editor could not be created");
            return;
        }
        // SAFETY: hwnd is a live window this thread just created; the
        // subclass proc has the matching extern "system" signature and is
        // stored for restoration before destruction.
        let prev_raw = unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, edit_proc as *const () as usize as isize)
        };
        EDIT_CTX.with(|map| {
            map.borrow_mut().insert(
                hwnd as isize,
                EditCtx {
                    prev_raw,
                    at,
                    events,
                },
            );
        });
        // The stock GUI font is requested, never created, so it is never
        // deleted; the EDIT control owns nothing of it.
        let font = FontGuard::stock();
        // SAFETY: hwnd is live, WM_SETFONT carries the stock font handle and
        // asks for an immediate repaint.
        unsafe {
            SendMessageW(hwnd, WM_SETFONT, font.hfont() as WPARAM, 1);
        }
        // SAFETY: hwnd is live; showing and focusing this thread's own popup.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
        }
        // SAFETY: hwnd is live and the calls only request the foreground and
        // focus, sending no message to this module's windows. A NOACTIVATE
        // owner never took the foreground, so the editor asks explicitly; a
        // refusal only means the user must click into it.
        unsafe {
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
        }
        with_runtime(|rt| rt.edit = Some(hwnd));
    }

    /// Restore the EDIT class proc, drop the context, then destroy. The
    /// context removal makes this single-shot: a second call is a no-op.
    fn destroy_edit(hwnd: HWND) {
        let Some(ctx) = EDIT_CTX.with(|map| map.borrow_mut().remove(&(hwnd as isize))) else {
            return;
        };
        // SAFETY: restores the wndproc value saved at subclass time, before
        // the window processes its own destruction messages.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ctx.prev_raw);
        }
        // SAFETY: hwnd is a window this thread created and has not destroyed.
        unsafe {
            DestroyWindow(hwnd);
        }
        with_runtime(|rt| {
            if rt.edit == Some(hwnd) {
                rt.edit = None;
            }
        });
    }

    /// The EDIT subclass: Enter commits, Esc and focus loss cancel.
    unsafe extern "system" fn edit_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ctx = EDIT_CTX.with(|map| {
            map.borrow()
                .get(&(hwnd as isize))
                .map(|ctx| (ctx.prev_raw, ctx.at, ctx.events.clone()))
        });
        let Some((prev_raw, at, events)) = ctx else {
            // SAFETY: the window is not one of ours (or is already being
            // destroyed); the EDIT class default keeps it consistent.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        };
        match msg {
            WM_KEYDOWN if wparam == usize::from(VK_RETURN) => {
                let mut buf = [0u16; 1024];
                // SAFETY: buf is a live local array and the count is its
                // exact length; the call writes at most that many units.
                let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
                let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
                let text = text.trim().to_string();
                if !text.is_empty() {
                    let _ = events.send(OverlayEvent::TextCommit { at, text });
                }
                destroy_edit(hwnd);
                0
            }
            WM_KEYDOWN if wparam == usize::from(VK_ESCAPE) => {
                destroy_edit(hwnd);
                0
            }
            WM_KILLFOCUS => {
                destroy_edit(hwnd);
                0
            }
            _ => {
                // SAFETY: prev_raw is the wndproc SetWindowLongPtrW returned
                // for this window, i.e. a valid function pointer of the
                // WNDPROC type (a nullable fn pointer, same size as isize).
                let prev: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(prev_raw) };
                // SAFETY: forwarding this same message for this same window
                // to its original procedure.
                unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
            }
        }
    }

    // ---- window procedure ------------------------------------------------

    /// The proc of both overlay windows: dispatch by window, and let the
    /// system default handle everything else.
    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let (x, y) = lparam_xy(lparam);
        let is_overlay = with_runtime(|rt| rt.overlay.hwnd() == hwnd).unwrap_or(false);
        let is_pill = with_runtime(|rt| rt.pill.hwnd() == hwnd).unwrap_or(false);
        match msg {
            WM_LBUTTONDOWN if is_overlay => {
                on_overlay_down(x, y);
                0
            }
            WM_MOUSEMOVE if is_overlay => {
                on_overlay_move(x, y);
                0
            }
            WM_LBUTTONUP if is_overlay => {
                on_overlay_up();
                0
            }
            WM_LBUTTONDOWN if is_pill => {
                on_pill_down(x, y);
                0
            }
            WM_MOUSEMOVE if is_pill => {
                on_pill_move(x, y);
                0
            }
            WM_LBUTTONUP if is_pill => {
                on_pill_up();
                0
            }
            WM_KEYDOWN if wparam == usize::from(VK_ESCAPE) => {
                escape_to_mouse();
                0
            }
            WM_HOTKEY if wparam == HOTKEY_ID as usize => {
                escape_to_mouse();
                0
            }
            WM_TIMER if wparam == TIMER_ID => {
                let animate = with_runtime(|rt| rt.frame.animate).unwrap_or(false);
                if animate {
                    redraw_overlay();
                } else {
                    stop_timer();
                }
                0
            }
            WM_CAPTURECHANGED => {
                if is_pill {
                    with_runtime(|rt| rt.pill_drag = None);
                }
                if is_overlay {
                    end_pointer();
                }
                0
            }
            WM_PAINT => {
                // The layered windows are painted by UpdateLayeredWindow, so
                // a WM_PAINT only needs its update region validated.
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: `ps` is a live local and the BeginPaint/EndPaint
                // pair is the documented way to validate this window's update
                // region exactly once.
                unsafe {
                    BeginPaint(hwnd, &mut ps);
                    EndPaint(hwnd, &ps);
                }
                0
            }
            WM_NCHITTEST => {
                let mode = with_runtime(|rt| rt.mode).unwrap_or(OverlayMode::Mouse);
                if is_overlay && mode == OverlayMode::Mouse {
                    HTTRANSPARENT as LRESULT
                } else {
                    // SAFETY: the default hit test for this window and point.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            _ => {
                // SAFETY: everything not handled above is the system's to
                // interpret for this window; no pointer of ours is passed on.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    /// The signed client coordinates packed into an `LPARAM`.
    fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
        let x = (lparam as u32 & 0xffff) as u16 as i16 as i32;
        let y = ((lparam as u32 >> 16) & 0xffff) as u16 as i16 as i32;
        (x, y)
    }

    // ---- drawing surface -------------------------------------------------

    /// A window-sized premultiplied surface: memory DC, 32-bpp top-down DIB
    /// section selected into it, and the matching tiny-skia pixmap. The DIB
    /// is declared before the DC so it is released (deselected and deleted)
    /// while its DC is still alive.
    struct LayeredSurface {
        dib: DibGuard,
        memdc: MemDcGuard,
        pixmap: Pixmap,
    }

    impl LayeredSurface {
        fn new(width: u32, height: u32) -> Option<Self> {
            let memdc = MemDcGuard::new()?;
            let dib = DibGuard::new(memdc.hdc, width, height)?;
            let pixmap = Pixmap::new(width, height)?;
            Some(Self { dib, memdc, pixmap })
        }
    }

    /// A memory DC compatible with the screen; deleted on drop.
    struct MemDcGuard {
        hdc: HDC,
    }

    impl MemDcGuard {
        fn new() -> Option<Self> {
            // SAFETY: a null DC asks for a memory DC compatible with the
            // screen; no pointer is passed and the result is owned here.
            let hdc = unsafe { CreateCompatibleDC(null_mut()) };
            if hdc.is_null() {
                None
            } else {
                Some(Self { hdc })
            }
        }
    }

    impl Drop for MemDcGuard {
        fn drop(&mut self) {
            if !self.hdc.is_null() {
                // SAFETY: the DC was created by CreateCompatibleDC in `new`
                // and has not been deleted since; the DIB is deselected
                // before this guard drops (field order in LayeredSurface).
                unsafe {
                    DeleteDC(self.hdc);
                }
            }
        }
    }

    /// A 32-bpp top-down DIB section selected into a memory DC: the
    /// premultiplied BGRA pixels `UpdateLayeredWindow` reads. On drop the
    /// previous object is selected back and the bitmap deleted.
    struct DibGuard {
        hbitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
        memdc: HDC,
        old: HGDIOBJ,
        bits: *mut u8,
        width: u32,
        height: u32,
    }

    impl DibGuard {
        fn new(memdc: HDC, width: u32, height: u32) -> Option<Self> {
            if width == 0 || height == 0 || memdc.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    // Negative height: a top-down DIB, matching the pixmap's
                    // top-to-bottom rows.
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD::default()],
            };
            let mut bits: *mut c_void = null_mut();
            let hbitmap = {
                // SAFETY: `bmi` is a fully initialised BITMAPINFO for a
                // 32-bpp DIB, `bits` is a live out-parameter, the section
                // handle is null (a plain DIB section) and the offset is zero.
                unsafe { CreateDIBSection(memdc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0) }
            };
            if hbitmap.is_null() {
                return None;
            }
            if bits.is_null() {
                // SAFETY: the bitmap was created above and is selected
                // nowhere, so deleting it here is the only owner's release.
                unsafe {
                    DeleteObject(hbitmap);
                }
                return None;
            }
            // SAFETY: both objects are live GDI handles; the returned old
            // object is kept for the matching restore on drop.
            let old = unsafe { SelectObject(memdc, hbitmap) };
            if old.is_null() {
                // SAFETY: the bitmap was created above and never selected.
                unsafe {
                    DeleteObject(hbitmap);
                }
                return None;
            }
            Some(Self {
                hbitmap,
                memdc,
                old,
                bits: bits.cast(),
                width,
                height,
            })
        }

        fn byte_len(&self) -> usize {
            self.width as usize * self.height as usize * 4
        }
    }

    impl Drop for DibGuard {
        fn drop(&mut self) {
            // SAFETY: deselects the bitmap this guard selected and deletes
            // exactly that one bitmap; both handles are still live.
            unsafe {
                SelectObject(self.memdc, self.old);
                DeleteObject(self.hbitmap);
            }
        }
    }

    /// A font handle with ownership: created fonts are deleted on drop, stock
    /// ones never are (`owned: false`).
    struct FontGuard {
        hfont: HFONT,
        owned: bool,
    }

    impl FontGuard {
        /// The process-owned GUI font, requested (never created) for the
        /// inline editor.
        fn stock() -> Self {
            // SAFETY: a stock-object request; the handle is process-owned and
            // is never deleted (owned stays false).
            let hfont = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
            Self {
                hfont,
                owned: false,
            }
        }

        fn ui(height: i32, bold: bool) -> Self {
            let face = wide("Segoe UI");
            // SAFETY: the face string outlives the call; every other
            // argument is a plain numeric font descriptor and the result is
            // owned here.
            let hfont = unsafe {
                CreateFontW(
                    -height.max(1),
                    0,
                    0,
                    0,
                    if bold {
                        FW_BOLD as i32
                    } else {
                        FW_NORMAL as i32
                    },
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    u32::from(DEFAULT_PITCH) | u32::from(FF_DONTCARE),
                    face.as_ptr(),
                )
            };
            Self { hfont, owned: true }
        }

        fn hfont(&self) -> HFONT {
            self.hfont
        }
    }

    impl Drop for FontGuard {
        fn drop(&mut self) {
            if self.owned && !self.hfont.is_null() {
                // SAFETY: the font was created by CreateFontW in `ui` and has
                // not been deleted; stock fonts are never owned here.
                unsafe {
                    DeleteObject(self.hfont);
                }
            }
        }
    }

    // ---- painting --------------------------------------------------------

    /// Unpack a wire `0xRRGGBBAA` colour into `[r, g, b, a]`.
    fn unpack_rgba(packed: u32) -> [u8; 4] {
        [
            (packed >> 24) as u8,
            (packed >> 16) as u8,
            (packed >> 8) as u8,
            packed as u8,
        ]
    }

    /// Pack `[r, g, b, a]` back into `0xRRGGBBAA`.
    fn pack_rgba(rgba: [u8; 4]) -> u32 {
        (u32::from(rgba[0]) << 24)
            | (u32::from(rgba[1]) << 16)
            | (u32::from(rgba[2]) << 8)
            | u32::from(rgba[3])
    }

    /// A GDI `COLORREF` (`0x00BBGGRR`) from a `0xRRGGBBAA` value.
    fn colorref(rgba: u32) -> u32 {
        let [r, g, b, _] = unpack_rgba(rgba);
        u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
    }

    /// The pixel geometry one frame is drawn against: surface size and DPI.
    /// Bundled so the drawing helpers stay under clippy's argument limit.
    #[derive(Clone, Copy, Debug)]
    struct SurfaceGeom {
        w: u32,
        h: u32,
        dpi: f32,
    }

    impl SurfaceGeom {
        fn new(w: u32, h: u32, dpi: f32) -> Self {
            Self { w, h, dpi }
        }
    }

    /// Normalised point to surface pixels.
    fn norm_px(p: NormPoint, geom: SurfaceGeom) -> (f32, f32) {
        let (nx, ny) = p.to_f32();
        (nx * geom.w as f32, ny * geom.h as f32)
    }

    /// Stroke width in pixels: wire basis points of the longer side.
    fn stroke_width_px(width_bp: u16, geom: SurfaceGeom) -> f32 {
        (f32::from(width_bp) / 10_000.0 * geom.w.max(geom.h) as f32).max(1.0)
    }

    /// Swap RGBA to BGRA (the DIB byte order), keeping alpha.
    fn rgba_to_bgra(src: &[u8], dst: &mut [u8]) {
        let (src, _) = src.as_chunks::<4>();
        let (dst, _) = dst.as_chunks_mut::<4>();
        for (s, d) in src.iter().zip(dst.iter_mut()) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }

    /// Copy the premultiplied RGBA pixmap into the DIB as premultiplied BGRA.
    fn copy_pixmap_to_dib(pixmap: &Pixmap, dib: &DibGuard) {
        let src = pixmap.data();
        let len = src.len().min(dib.byte_len());
        // SAFETY: `bits` is the DIB section's own storage of byte_len bytes
        // and `len` never exceeds it.
        let dst = unsafe { std::slice::from_raw_parts_mut(dib.bits, len) };
        rgba_to_bgra(&src[..len], dst);
    }

    /// Fill `pm` for `mode` and draw `frame`'s shapes into it. Text objects
    /// and tag names are the later GDI pass; everything else is tiny-skia.
    fn paint_overlay(pm: &mut Pixmap, dpi: f32, mode: OverlayMode, frame: &OverlayFrame) {
        paint_overlay_background(pm, mode, dpi);
        let geom = SurfaceGeom::new(pm.width(), pm.height(), dpi);
        for object in &frame.objects {
            draw_object(pm, object, geom);
        }
        for live in &frame.live {
            draw_live(pm, live, geom);
        }
        for laser in &frame.lasers {
            draw_laser(pm, laser, geom);
        }
        for tag in &frame.tags {
            draw_tag_background(pm, tag, geom);
        }
    }

    /// The pixel surface for one frame, without any window. The tests use
    /// this to pin the alpha contract and the stroke rendering.
    #[cfg(test)]
    fn render_overlay_pixmap(
        w: u32,
        h: u32,
        dpi: f32,
        mode: OverlayMode,
        frame: &OverlayFrame,
    ) -> Option<Pixmap> {
        let mut pm = Pixmap::new(w, h)?;
        paint_overlay(&mut pm, dpi, mode, frame);
        Some(pm)
    }

    fn paint_overlay_background(pm: &mut Pixmap, mode: OverlayMode, dpi: f32) {
        match mode {
            // Alpha 0 everywhere: the layered window is click-through.
            OverlayMode::Mouse => pm.fill(Color::TRANSPARENT),
            OverlayMode::Annotate => {
                // Alpha 1 (not 0) keeps the surface hit-testable while
                // staying visually invisible.
                pm.fill(Color::from_rgba8(0, 0, 0, ANNOTATE_BG_ALPHA));
                let (w, h) = (pm.width() as f32, pm.height() as f32);
                let border = (BORDER_WIDTH_DIP * dpi).round().max(1.0);
                let (r, g, b) = BORDER_RGBA;
                if let Some(rect) = SkRect::from_ltrb(
                    border / 2.0,
                    border / 2.0,
                    w - border / 2.0,
                    h - border / 2.0,
                ) {
                    let path = PathBuilder::from_rect(rect);
                    stroke_path(pm, &path, Color::from_rgba8(r, g, b, 255), border);
                }
            }
        }
    }

    fn draw_object(pm: &mut Pixmap, object: &CanvasObjectData, geom: SurfaceGeom) {
        match object {
            CanvasObjectData::Freehand {
                tool,
                style,
                points,
            } => draw_freehand(pm, *tool, style.color_rgba, style.width_bp, points, geom),
            CanvasObjectData::Arrow { style, start, end } => {
                draw_arrow(pm, style.color_rgba, style.width_bp, *start, *end, geom);
            }
            CanvasObjectData::Rect { style, min, max } => {
                draw_rect(pm, style.color_rgba, style.width_bp, *min, *max, geom);
            }
            // Painted by the GDI pass on the DIB (tiny-skia has no text).
            CanvasObjectData::Text { .. } => {}
        }
    }

    fn draw_live(pm: &mut Pixmap, live: &LiveView, geom: SurfaceGeom) {
        draw_freehand(
            pm,
            live.tool,
            pack_rgba(live.color_rgba),
            live.width_bp,
            &live.points,
            geom,
        );
    }

    fn draw_freehand(
        pm: &mut Pixmap,
        tool: ToolKind,
        color_rgba: u32,
        width_bp: u16,
        points: &[NormPoint],
        geom: SurfaceGeom,
    ) {
        let [r, g, b, a] = unpack_rgba(color_rgba);
        let (alpha, width_scale) = if tool == ToolKind::Highlighter {
            ((f32::from(a) * 0.45).round() as u8, 2.0)
        } else {
            (a, 1.0)
        };
        let color = Color::from_rgba8(r, g, b, alpha);
        let width = stroke_width_px(width_bp, geom) * width_scale;
        let pts: Vec<(f32, f32)> = points.iter().map(|p| norm_px(*p, geom)).collect();
        draw_polyline(pm, &pts, color, width);
    }

    fn draw_polyline(pm: &mut Pixmap, pts: &[(f32, f32)], color: Color, width: f32) {
        match pts {
            [] => {}
            [p] => {
                if let Some(path) = PathBuilder::from_circle(p.0, p.1, (width / 2.0).max(0.75)) {
                    fill_path(pm, &path, color);
                }
            }
            _ => {
                if let Some(path) = smooth_path(pts) {
                    stroke_path(pm, &path, color, width);
                }
            }
        }
    }

    /// A smooth path through `pts`: straight to the first midpoint, a
    /// quadratic per interior point (the point as control, ending at the next
    /// midpoint), straight to the last point. Mirrors the whiteboard's pen.
    fn smooth_path(pts: &[(f32, f32)]) -> Option<Path> {
        let mut builder = PathBuilder::new();
        match pts {
            [] => return None,
            [p] => {
                builder.push_circle(p.0, p.1, 1.0);
            }
            [a, b] => {
                builder.move_to(a.0, a.1);
                builder.line_to(b.0, b.1);
            }
            _ => {
                builder.move_to(pts[0].0, pts[0].1);
                for i in 1..pts.len() - 1 {
                    let mid = midpoint(pts[i], pts[i + 1]);
                    builder.quad_to(pts[i].0, pts[i].1, mid.0, mid.1);
                }
                let last = pts[pts.len() - 1];
                builder.line_to(last.0, last.1);
            }
        }
        builder.finish()
    }

    fn midpoint(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
        ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
    }

    fn draw_arrow(
        pm: &mut Pixmap,
        color_rgba: u32,
        width_bp: u16,
        start: NormPoint,
        end: NormPoint,
        geom: SurfaceGeom,
    ) {
        let [r, g, b, a] = unpack_rgba(color_rgba);
        let color = Color::from_rgba8(r, g, b, a);
        let width = stroke_width_px(width_bp, geom);
        let (sx, sy) = norm_px(start, geom);
        let (ex, ey) = norm_px(end, geom);
        let dx = ex - sx;
        let dy = ey - sy;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.5 {
            return;
        }
        let (ux, uy) = (dx / len, dy / len);
        let wing = (width * 4.0).max(8.0 * geom.dpi);
        let (cos, sin) = (0.5f32.cos(), 0.5f32.sin());
        let w1 = (
            ex - (ux * cos - uy * sin) * wing,
            ey - (ux * sin + uy * cos) * wing,
        );
        let w2 = (
            ex - (ux * cos + uy * sin) * wing,
            ey - (-ux * sin + uy * cos) * wing,
        );
        // Shaft plus both wings in one polyline set.
        if let Some(path) = smooth_path(&[(sx, sy), (ex, ey)]) {
            stroke_path(pm, &path, color, width);
        }
        if let Some(path) = smooth_path(&[w1, (ex, ey), w2]) {
            stroke_path(pm, &path, color, width);
        }
    }

    fn draw_rect(
        pm: &mut Pixmap,
        color_rgba: u32,
        width_bp: u16,
        min: NormPoint,
        max: NormPoint,
        geom: SurfaceGeom,
    ) {
        let [r, g, b, a] = unpack_rgba(color_rgba);
        let color = Color::from_rgba8(r, g, b, a);
        let width = stroke_width_px(width_bp, geom);
        let (x0, y0) = norm_px(min, geom);
        let (x1, y1) = norm_px(max, geom);
        if let Some(rect) = SkRect::from_ltrb(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)) {
            let path = PathBuilder::from_rect(rect);
            stroke_path(pm, &path, color, width);
        }
    }

    fn draw_laser(pm: &mut Pixmap, laser: &LaserView, geom: SurfaceGeom) {
        let n = laser.points.len();
        let dpi = geom.dpi;
        for (i, p) in laser.points.iter().enumerate() {
            let (x, y) = norm_px(*p, geom);
            let t = if n <= 1 {
                1.0
            } else {
                i as f32 / (n - 1) as f32
            };
            if let Some(path) = PathBuilder::from_circle(x, y, 7.0 * dpi) {
                fill_path(
                    pm,
                    &path,
                    Color::from_rgba8(255, 60, 60, (40.0 + 60.0 * t) as u8),
                );
            }
            if let Some(path) = PathBuilder::from_circle(x, y, 3.0 * dpi) {
                fill_path(
                    pm,
                    &path,
                    Color::from_rgba8(255, 120, 120, (140.0 + 100.0 * t) as u8),
                );
            }
        }
    }

    /// The tag pill's rectangle (screen pixels): below-right of the anchor,
    /// sized from the name with the same estimate the GDI pass lays text out
    /// in.
    fn tag_rect(tag: &TagView, geom: SurfaceGeom) -> PillRect {
        let (x, y) = norm_px(tag.at, geom);
        let dpi = geom.dpi;
        let pad = 4.0 * dpi;
        let char_w = 6.0 * dpi;
        let height = (16.0 * dpi).round().max(12.0) as i32;
        let text_w = tag.name.chars().count() as f32 * char_w;
        let width = (text_w + 2.0 * pad).round() as i32;
        PillRect {
            x: x.round() as i32 + (6.0 * dpi).round() as i32,
            y: y.round() as i32 + (6.0 * dpi).round() as i32,
            w: width.max(height),
            h: height,
        }
    }

    fn draw_tag_background(pm: &mut Pixmap, tag: &TagView, geom: SurfaceGeom) {
        let rect = tag_rect(tag, geom);
        if let Some(path) = rounded_rect_path(
            rect.x as f32,
            rect.y as f32,
            rect.w as f32,
            rect.h as f32,
            4.0 * geom.dpi,
        ) {
            fill_path(pm, &path, Color::from_rgba8(0, 140, 160, 210));
        }
    }

    fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return None;
        }
        let r = radius.max(0.0);
        let r = r.min(w / 2.0).min(h / 2.0);
        let mut b = PathBuilder::new();
        b.move_to(x + r, y);
        b.line_to(x + w - r, y);
        b.quad_to(x + w, y, x + w, y + r);
        b.line_to(x + w, y + h - r);
        b.quad_to(x + w, y + h, x + w - r, y + h);
        b.line_to(x + r, y + h);
        b.quad_to(x, y + h, x, y + h - r);
        b.line_to(x, y + r);
        b.quad_to(x, y, x + r, y);
        b.close();
        b.finish()
    }

    fn fill_path(pm: &mut Pixmap, path: &Path, color: Color) {
        let mut paint = Paint::default();
        paint.set_color(color);
        pm.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    /// Fill `path` with a vertical gradient - the liquid-metal face the pill
    /// shares with the in-window controls (`--glass`, `--lacquer`).
    fn fill_vertical(
        pm: &mut Pixmap,
        path: &Path,
        rect: (f32, f32, f32, f32),
        stops: &[(f32, Color)],
    ) {
        let (_, y, _, h) = rect;
        let gradient_stops: Vec<GradientStop> = stops
            .iter()
            .map(|&(offset, color)| GradientStop::new(offset, color))
            .collect();
        let Some(shader) = LinearGradient::new(
            tiny_skia::Point::from_xy(0.0, y),
            tiny_skia::Point::from_xy(0.0, y + h),
            gradient_stops,
            SpreadMode::Pad,
            Transform::identity(),
        ) else {
            return;
        };
        let paint = Paint {
            shader,
            ..Paint::default()
        };
        pm.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    fn stroke_path(pm: &mut Pixmap, path: &Path, color: Color, width: f32) {
        let mut paint = Paint::default();
        paint.set_color(color);
        let stroke = Stroke {
            width: width.max(0.5),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pm.stroke_path(path, &paint, &stroke, Transform::identity(), None);
    }

    // ---- tests -----------------------------------------------------------

    #[cfg(test)]
    mod tests {
        use super::*;
        use openroom_proto::canvas::StrokeStyle;
        use windows_sys::Win32::System::Threading::{
            GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
        };

        fn pixel(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
            let i = ((y as usize) * (pm.width() as usize) + x as usize) * 4;
            let d = pm.data();
            [d[i], d[i + 1], d[i + 2], d[i + 3]]
        }

        fn expected_pill_controls() -> Vec<PillButton> {
            let mut out = vec![PillButton::ModeToggle];
            for tool in [
                ToolKind::Pen,
                ToolKind::Highlighter,
                ToolKind::Arrow,
                ToolKind::Rect,
                ToolKind::Text,
            ] {
                out.push(PillButton::Tool(tool));
            }
            out.push(PillButton::Laser);
            out.push(PillButton::Eraser);
            for color in PILL_COLORS {
                out.push(PillButton::Color(color));
            }
            for width in PILL_WIDTHS_BP {
                out.push(PillButton::Width(width));
            }
            out.extend([
                PillButton::Undo,
                PillButton::Redo,
                PillButton::AllowViewers,
                PillButton::ClearMine,
                PillButton::ClearViewers,
                PillButton::ClearAll,
            ]);
            out
        }

        fn gdi_object_count() -> u32 {
            // SAFETY: GetCurrentProcess is a pseudo handle and GetGuiResources
            // only reads this process's GDI object count.
            unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) }
        }

        /// Serialises the tests that create GDI objects: `GetGuiResources`
        /// counts them process-wide, so a parallel neighbour's live handles
        /// would read as a leak.
        fn gdi_test_lock() -> &'static std::sync::Mutex<()> {
            static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
            LOCK.get_or_init(|| std::sync::Mutex::new(()))
        }

        fn hold_gdi_lock() -> std::sync::MutexGuard<'static, ()> {
            gdi_test_lock()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        #[test]
        fn overlay_mode_alpha_and_premultiplied_bgra_pixels() {
            let _gdi = hold_gdi_lock();
            let (w, h, dpi) = (64u32, 64u32, 1.0f32);
            // Mouse mode: every pixel is fully transparent, which is what
            // lets the layered window pass clicks through.
            let mouse =
                render_overlay_pixmap(w, h, dpi, OverlayMode::Mouse, &OverlayFrame::default())
                    .expect("mouse pixmap");
            assert!(
                mouse.data().as_chunks::<4>().0.iter().all(|px| px[3] == 0),
                "mouse mode must be alpha 0 everywhere"
            );
            // Annotate mode: an invisible-but-hit-testable alpha-1 sheet with
            // a teal perimeter.
            let annotate =
                render_overlay_pixmap(w, h, dpi, OverlayMode::Annotate, &OverlayFrame::default())
                    .expect("annotate pixmap");
            assert_eq!(
                pixel(&annotate, 32, 32)[3],
                1,
                "annotate background is exactly alpha 1"
            );
            let border = (BORDER_WIDTH_DIP * dpi).round().max(1.0) as u32;
            for (x, y) in [
                (32, 0),
                (32, border - 1),
                (0, 32),
                (border - 1, 32),
                (63, 32),
                (32, 63),
            ] {
                assert!(
                    pixel(&annotate, x, y)[3] > 1,
                    "perimeter pixel ({x},{y}) must carry the border"
                );
            }
            // A pen stroke writes premultiplied colour where it passes.
            let frame = OverlayFrame {
                objects: vec![CanvasObjectData::Freehand {
                    tool: ToolKind::Pen,
                    style: StrokeStyle {
                        color_rgba: 0xFF00_00FF,
                        width_bp: 400,
                    },
                    points: vec![NormPoint::from_f32(0.2, 0.5), NormPoint::from_f32(0.8, 0.5)],
                }],
                ..OverlayFrame::default()
            };
            let drawn = render_overlay_pixmap(w, h, dpi, OverlayMode::Mouse, &frame)
                .expect("stroke pixmap");
            let rgba = pixel(&drawn, 32, 32);
            assert!(rgba[3] > 0, "the stroke pixel must be painted: {rgba:?}");
            let mut bgra = [0u8; 4];
            rgba_to_bgra(&rgba, &mut bgra);
            assert_eq!(bgra[3], rgba[3], "alpha survives the RGBA->BGRA swap");
            assert!(bgra[2] > 0, "opaque red lands in the BGRA red byte");
        }

        #[test]
        fn overlay_ten_cycles_zero_gdi_handle_leak() {
            let _gdi = hold_gdi_lock();
            // The DC is created before the first count and dropped after the
            // last one, so only the ten DIB cycles are measured.
            let memdc = MemDcGuard::new().expect("memory DC");
            let before = gdi_object_count();
            for cycle in 0..10 {
                let dib = DibGuard::new(memdc.hdc, 64, 64).expect("DIB section");
                // SAFETY: `bits` is the DIB's own storage of exactly
                // byte_len bytes, writable while the guard lives.
                let bits = unsafe { std::slice::from_raw_parts_mut(dib.bits, dib.byte_len()) };
                bits.fill(0x7F);
                assert_eq!(bits.len(), 64 * 64 * 4, "cycle {cycle}");
                drop(dib);
            }
            let after = gdi_object_count();
            assert_eq!(
                after, before,
                "ten DIB create/copy/drop cycles must not leak GDI handles"
            );
        }

        #[test]
        fn pill_button_rects_do_not_overlap_and_include_all_controls() {
            let expected = expected_pill_controls();
            for dpi in [1.0f32, 1.25, 1.5, 2.0] {
                let w = ((PILL_W as f32) * dpi).round() as i32;
                let h = ((PILL_H as f32) * dpi).round() as i32;
                let rects = pill_button_rects(w, h, dpi);
                assert_eq!(rects.len(), expected.len(), "one rect per control at {dpi}");
                for control in &expected {
                    assert_eq!(
                        rects.iter().filter(|(b, _)| b == control).count(),
                        1,
                        "{control:?} must appear exactly once at dpi {dpi}"
                    );
                }
                for (i, (_, a)) in rects.iter().enumerate() {
                    assert!(
                        a.x >= 0 && a.y >= 0 && a.right() <= w && a.bottom() <= h,
                        "{a:?} escapes {w}x{h} at dpi {dpi}"
                    );
                    for (_, b) in rects.iter().skip(i + 1) {
                        assert!(!a.intersects(b), "{a:?} overlaps {b:?} at dpi {dpi}");
                    }
                }
                assert!(
                    rects
                        .windows(2)
                        .all(|pair| pair[0].1.right() <= pair[1].1.x),
                    "layout must stay left-to-right at dpi {dpi}"
                );
            }
        }

        #[test]
        fn escape_in_annotate_goes_to_mouse() {
            assert_eq!(
                next_mode_on_escape(OverlayMode::Annotate),
                OverlayMode::Mouse
            );
            assert_eq!(
                next_mode_on_escape(OverlayMode::Mouse),
                OverlayMode::Mouse,
                "Esc outside annotation mode changes nothing"
            );
        }

        #[test]
        fn monitor_rect_from_bounds_clamps_size_and_sanitises_dpi() {
            let rect = monitor_rect_from_bounds(-1920, -200, -1, 880, 1.25);
            assert_eq!((rect.left, rect.top), (-1920, -200));
            assert_eq!((rect.width, rect.height), (1919, 1080));
            assert_eq!(rect.dpi_scale, 1.25);
            // An inverted frame keeps a zero area, and a bad scale is
            // sanitised to 1.0 by MonitorRect::new.
            let inverted = monitor_rect_from_bounds(10, 10, 5, 5, f32::NAN);
            assert_eq!((inverted.width, inverted.height), (0, 0));
            assert_eq!(inverted.dpi_scale, 1.0);
        }

        #[test]
        fn frame_is_usable_rejects_minimized_and_degenerate_frames() {
            let monitor = (0, 0, 1920, 1080);
            // A minimised window keeps a positive-area frame but far
            // offscreen: DWM's extended bounds and the raw GetWindowRect form.
            assert!(!frame_is_usable((-39991, -40000, -39711, -39972), monitor));
            assert!(!frame_is_usable((-32000, -32000, -31840, -31972), monitor));
            assert!(
                !frame_is_usable((100, 100, 100, 100), monitor),
                "a zero-area frame is not usable"
            );
            assert!(
                !frame_is_usable((2000, 2000, 2100, 2100), monitor),
                "a fully disjoint frame is not usable"
            );
        }

        #[test]
        fn frame_is_usable_accepts_spanning_and_negative_origin_frames() {
            // A window spanning past the monitor's edges still intersects it.
            assert!(frame_is_usable((-200, 100, 2200, 900), (0, 0, 1920, 1080)));
            // A second monitor left of the primary has a negative origin;
            // its windows intersect it.
            let second = (-1920, -200, 0, 880);
            assert!(frame_is_usable((-1900, -150, -100, 700), second));
            // A window on the primary is disjoint from the second monitor.
            assert!(!frame_is_usable((100, 100, 800, 600), second));
        }

        #[test]
        fn fix_gdi_text_alpha_marks_only_pixels_gdi_changed() {
            // Two RGBA source pixels; the first has R != B on purpose.
            let src = [10u8, 20, 30, 40, 200, 100, 50, 255];
            // The DIB copy is BGRA. Pixel 0 is untouched (30, 20, 10, 40) -
            // if the comparison used unswapped channels, R 10 vs B 30 would
            // falsely look modified. Pixel 1's B channel was changed by GDI.
            let mut dst = [30u8, 20, 10, 40, 50, 100, 201, 0];
            fix_gdi_text_alpha(&mut dst, &src);
            assert_eq!(dst[3], 40, "an untouched pixel keeps its alpha");
            assert_eq!(dst[7], 255, "a GDI-modified pixel becomes opaque");
        }

        #[test]
        fn rgba_to_bgra_swaps_channels_keeps_alpha() {
            let src = [10u8, 20, 30, 40, 200, 100, 50, 255];
            let mut dst = [0u8; 8];
            rgba_to_bgra(&src, &mut dst);
            assert_eq!(dst, [30, 20, 10, 40, 50, 100, 200, 255]);
        }

        #[test]
        fn overlay_handle_is_send() {
            fn assert_send<T: Send>() {}
            assert_send::<super::super::OverlayHandle>();
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::mpsc::Sender;

    use super::{CaptureTarget, MonitorRect, OverlayCommand, OverlayEvent};

    /// No overlay subsystem exists outside Windows; the type stays so the
    /// shared [`super::OverlayHandle`] compiles whole, and `start` never
    /// hands one out.
    pub(super) struct HandleControl;

    impl HandleControl {
        pub(super) fn send(&self, _cmd: OverlayCommand) {}

        pub(super) fn shutdown(&mut self) {}
    }

    pub(super) fn start(
        _monitor: MonitorRect,
        _events: Sender<OverlayEvent>,
    ) -> Option<HandleControl> {
        None
    }

    /// No monitor enumeration outside Windows: the caller keeps its own
    /// default rect, exactly as the app did before the overlay existed.
    pub(super) fn resolve_monitor_rect(_target: &CaptureTarget) -> Option<MonitorRect> {
        None
    }
}
