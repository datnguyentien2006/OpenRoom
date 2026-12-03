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
//! orders the primary first; [WgcScreen::open_target] addresses a row by that
//! same index, so the display a picker shows is the one a share opens.
//!
//! Free-threaded matters: the pool is pulled from the media thread, not from a
//! dispatcher thread, and WGC delivers into it from its own. Each frame is
//! closed after the pull because an unclosed frame pins one of the pool's two
//! buffers; two leaks and the pool starves.
//!
//! # What is not here
//!
//! - Window capture. IGraphicsCaptureItemInterop offers CreateForWindow as
//!   well as CreateForMonitor, and the item already carries its size, but no
//!   window path is built: the dock and this backend offer monitors only.
//! - Resolution changes mid-share. WGC signals them through the pool's Recreate
//!   event. Until that is handled, a monitor whose mode changes needs the
//!   source reopened; the frame's own size is read per pull, so a changed frame
//!   is converted at its real size instead of being mis-strided.
//! - The capture border. WGC draws it by default (SetIsBorderRequired is the
//!   API that removes it, Windows 11 22H2+), and it captures the cursor by
//!   default, which is what a shared screen wants.
//!
//! # Verification
//!
//! WGC and D3D11 are components of Windows, so this adapter adds no
//! redistributable and no build-time package. The gate has no Windows runner,
//! but examples/screen_probe.rs opened this host's primary display on 2026-12-02
//! and pulled real 1920x1080 frames through the code below; its recorded output
//! is the device proof (docs/perf/raw/screen-wgc-2026-12-02.txt).

use std::time::Duration;

use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::{IDirect3DDevice, IDirect3DSurface};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, LPARAM, POINT, RECT, TRUE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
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
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::core::{BOOL, HRESULT, HSTRING, Interface, Result as WinResult};

use crate::capture::Capture;
use crate::frame::YuvFrame;
use crate::screen::{bgra_to_i420, bgra_to_i420_fit};
use crate::screen_source::{CaptureTarget, TargetLabel};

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

/// A display (whichever [`WgcScreen::open_target`] opened), producing frames.
pub struct WgcScreen {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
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

    /// Open the display `target` names: the primary, or the `index`-th monitor
    /// in [`display_targets`]'s order. An index that no longer maps to an
    /// attached display is an error, not a silent fall back to the primary: a
    /// picker that opened a different screen would look like it worked.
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

        let monitor = match target {
            // The primary monitor is the one containing the desktop origin.
            CaptureTarget::Primary => unsafe {
                MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
            },
            CaptureTarget::Monitor(index) => {
                // The same ordered list the picker drew, so the index it handed
                // back names the monitor that opens here.
                let monitors = ordered_monitors();
                *monitors
                    .get(index as usize)
                    .ok_or_else(|| fail("the chosen display is no longer attached"))?
            }
        };
        if monitor.is_invalid() {
            return Err(fail("the requested monitor was not found"));
        }
        let interop: IGraphicsCaptureItemInterop = unsafe {
            RoGetActivationFactory(&HSTRING::from(
                "Windows.Graphics.Capture.GraphicsCaptureItem",
            ))
        }?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor) }?;

        let size = item.Size()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(fail("the requested monitor reports a non-positive size"));
        }

        // Two buffers is the minimum and enough: the pull closes each frame
        // before asking for the next.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        session.StartCapture()?;

        Ok(Self {
            device,
            context,
            pool,
            session,
            staging: None,
            width: size.Width as u32,
            height: size.Height as u32,
            target: None,
            open: true,
            last_copy: Duration::ZERO,
            last_convert: Duration::ZERO,
            _com: com,
        })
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
        if width == 0 || height == 0 {
            return Err(fail("the captured frame has no pixels"));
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
                None => bgra_to_i420(bytes, width, height, mapped.RowPitch),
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
        if !self.open {
            return None;
        }
        // TryGetNextFrame is the non-blocking pull: Err here is "nothing new
        // this tick", which the trait defines as None, not a device failure.
        let frame = match self.pool.TryGetNextFrame() {
            Ok(frame) => frame,
            Err(_) => return None,
        };
        let converted = self.readback(&frame);
        // Release the frame whether or not the readback worked. WGC will not
        // hand out a buffer it still considers checked out, so a dropped close
        // is a pool that goes quiet after two frames.
        let _ = frame.Close();
        match converted {
            Ok(frame) => Some(frame),
            Err(_) => {
                self.open = false;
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
        self.open
    }
}

impl Drop for WgcScreen {
    fn drop(&mut self) {
        // End capture before the pool and the device go away. Both are best
        // effort on the way out; a failure here has no caller to report to.
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
