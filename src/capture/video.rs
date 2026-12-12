use crate::capture::CaptureControl;
use crate::capture::black_watch::BlackWatch;
use crate::capture::device::D3dDevice;
use crate::capture::first_seconds::FirstSeconds;
use crate::capture::frame_pool::{FrameBuf, FramePool};
use crate::capture::frame_rate::{FrameRateLimiter, LiveFps};
use crate::capture::pacer::{FramePacer, Step};
use crate::capture::reopen::{AfterFailure, Reopen};
use crate::encode::gpu::GpuFrames;
use crate::error::{AppError, ResultExt};
use crate::types::{CaptureKind, FrameData, VideoFrame};
use std::sync::Arc;
use tokio::sync::mpsc;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, PCWSTR};

/// A window or a monitor -- the two things Windows.Graphics.Capture can
/// create a `GraphicsCaptureItem` for (`CreateForWindow` / `CreateForMonitor`
/// respectively). Everything downstream of creating the item
/// (`create_item`) -- frame pool, encoding -- is identical either way.
#[derive(Clone, Copy)]
pub enum CaptureTarget {
    Window(HWND),
    Monitor(HMONITOR),
}

impl CaptureTarget {
    /// Rebuilds the typed handle from `CaptureSource`'s `(kind, hwnd)` pair,
    /// which stores either an HWND or an HMONITOR as a plain `usize` so it can
    /// cross threads (the raw handle types aren't `Send`).
    pub fn from_raw(kind: CaptureKind, handle: usize) -> Self {
        let ptr = handle as *mut core::ffi::c_void;
        match kind {
            CaptureKind::Window => CaptureTarget::Window(HWND(ptr)),
            CaptureKind::Monitor => CaptureTarget::Monitor(HMONITOR(ptr)),
        }
    }

    unsafe fn create_item(
        self,
        interop: &IGraphicsCaptureItemInterop,
    ) -> windows::core::Result<GraphicsCaptureItem> {
        unsafe {
            match self {
                CaptureTarget::Window(hwnd) => interop.CreateForWindow(hwnd),
                CaptureTarget::Monitor(hmonitor) => interop.CreateForMonitor(hmonitor),
            }
        }
    }
}

/// Query the actual size Windows.Graphics.Capture will deliver frames at for this
/// target. This is what `run_video_capture` below captures at — NOT `GetClientRect`,
/// which excludes the title bar/borders and does not match WGC's window capture size.
/// Callers must use this (not GetClientRect) to size the encoder, or captured frames
/// will be written at the wrong stride and appear skewed/distorted.
pub fn query_capture_size(target: CaptureTarget) -> Result<(u32, u32), AppError> {
    crate::com::join_mta();
    unsafe {
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .capture_ctx("IGraphicsCaptureItemInterop factory")?;
        let item: GraphicsCaptureItem = target
            .create_item(&interop)
            .capture_ctx("CreateFor{{Window,Monitor}}")?;
        let size = item.Size().capture_ctx("item.Size")?;
        Ok((size.Width as u32, size.Height as u32))
    }
}

/// Query the resolution of the monitor a window is on. Only used when the user
/// explicitly picks resolution_mode = "display" — NOT the default (see the
/// resolution-regression fix: forcing this by default caused nearest-neighbor
/// upscale artifacts combined with an under-provisioned bitrate).
pub fn query_display_size(hwnd: HWND) -> Result<(u32, u32), AppError> {
    let rect = query_monitor_rect(hwnd)?;
    let w = (rect.right - rect.left) as u32;
    let h = (rect.bottom - rect.top) as u32;
    Ok((w, h))
}

/// Full bounds (not just size) of the monitor nearest `hwnd` -- see
/// `query_display_size`.
fn query_monitor_rect(hwnd: HWND) -> Result<windows::Win32::Foundation::RECT, AppError> {
    unsafe { monitor_rect(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }
}

/// Full bounds of `hmonitor` -- for `query_monitor_rect`, and for placing
/// the HUDs on a monitor (`ui::dashboard::hud_place`).
pub fn monitor_rect(hmonitor: HMONITOR) -> Result<windows::Win32::Foundation::RECT, AppError> {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmonitor, &mut info).as_bool() {
            return Err(AppError::Capture("GetMonitorInfoW failed".into()));
        }
        Ok(info.rcMonitor)
    }
}

/// Refresh rate (Hz) of the display `target` is shown on: the most frames per
/// second Windows.Graphics.Capture can deliver for it. `None` if Windows
/// doesn't report a number.
pub fn display_refresh_hz(target: CaptureTarget) -> Option<u32> {
    unsafe {
        let hmonitor = match target {
            CaptureTarget::Window(hwnd) => MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            CaptureTarget::Monitor(hmonitor) => hmonitor,
        };
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        // `cbSize` tells GetMonitorInfoW it may fill the whole EX struct.
        let info_ptr = (&raw mut info).cast::<MONITORINFO>();
        if !GetMonitorInfoW(hmonitor, info_ptr).as_bool() {
            return None;
        }
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
        .as_bool()
        {
            return None;
        }
        // 0 and 1 both mean "the hardware's default rate", not an actual number.
        (mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
    }
}

/// Nearest-neighbor resize of an interleaved BGRA8 buffer to the recording's
/// size: a real resize for the Display and Custom resolution modes, the
/// buffer handed straight back for Native (see
/// `session::pipeline::resolve_output_size`). Takes `src` by value so that
/// identity path returns it with no copy at all, instead of cloning a full
/// frame (several MB at 1080p+) every frame for nothing -- only an actual
/// resize allocates a new buffer.
pub(crate) fn scale_bgra(
    src: FrameBuf,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> FrameBuf {
    if src_w == dst_w && src_h == dst_h {
        return src;
    }
    let (src_w, src_h, dst_w, dst_h) = (
        src_w as usize,
        src_h as usize,
        dst_w as usize,
        dst_h as usize,
    );
    let mut dst = vec![0u8; dst_w * dst_h * 4];
    for y in 0..dst_h {
        let src_y = (y * src_h) / dst_h;
        for x in 0..dst_w {
            let src_x = (x * src_w) / dst_w;
            let src_idx = (src_y * src_w + src_x) * 4;
            let dst_idx = (y * dst_w + x) * 4;
            dst[dst_idx..dst_idx + 4].copy_from_slice(&src[src_idx..src_idx + 4]);
        }
    }
    FrameBuf::from(dst)
}

/// Like `scale_bgra`, but keeps the picture's shape: scaled to fit the
/// recording's size, centred, with black bars where the shapes differ. For
/// a window resized partway through a recording, whose new shape the
/// recording (fixed at the start) can't take.
pub(crate) fn fit_bgra(src: FrameBuf, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> FrameBuf {
    if src_w == dst_w && src_h == dst_h {
        return src;
    }
    let (fit_w, fit_h) = fit_within((src_w, src_h), (dst_w, dst_h));
    let (src_w, src_h, dst_w, dst_h) = (
        src_w as usize,
        src_h as usize,
        dst_w as usize,
        dst_h as usize,
    );
    let (fit_w, fit_h) = (fit_w as usize, fit_h as usize);
    let (left, top) = ((dst_w - fit_w) / 2, (dst_h - fit_h) / 2);
    let mut dst = [0u8, 0, 0, 0xFF].repeat(dst_w * dst_h);
    for y in 0..fit_h {
        let src_y = (y * src_h) / fit_h;
        for x in 0..fit_w {
            let src_x = (x * src_w) / fit_w;
            let src_idx = (src_y * src_w + src_x) * 4;
            let dst_idx = ((top + y) * dst_w + left + x) * 4;
            dst[dst_idx..dst_idx + 4].copy_from_slice(&src[src_idx..src_idx + 4]);
        }
    }
    FrameBuf::from(dst)
}

/// The largest size of `src`'s shape that fits in `dst` (at least 1x1).
fn fit_within((src_w, src_h): (u32, u32), (dst_w, dst_h): (u32, u32)) -> (u32, u32) {
    let (src_w, src_h) = (u64::from(src_w.max(1)), u64::from(src_h.max(1)));
    let (dst_w64, dst_h64) = (u64::from(dst_w), u64::from(dst_h));
    if src_w * dst_h64 >= dst_w64 * src_h {
        (dst_w, ((src_h * dst_w64 / src_w) as u32).clamp(1, dst_h))
    } else {
        (((src_w * dst_h64 / src_h) as u32).clamp(1, dst_w), dst_h)
    }
}

/// Watches the size of what's captured, so a recording follows a window
/// resized partway (see `run_video_capture`). A new size counts once it has
/// held for `RESIZE_SETTLE`: dragging a window's edge would otherwise open
/// the capture again at every step of the drag.
#[derive(Debug, Default)]
struct ResizeWatch {
    /// A size other than the one captured at, and since when.
    seen: Option<((u32, u32), std::time::Instant)>,
}

/// How long a new size must hold -- see `ResizeWatch`.
const RESIZE_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// Smaller than this a side is a window being minimised or a glitch, not
/// a size to record at.
const RESIZE_MIN_SIDE: u32 = 64;

impl ResizeWatch {
    /// `content`: the size in the newest frame; `capturing`: the size
    /// captured at. The size to capture at from now, once a new one has
    /// settled.
    fn note(
        &mut self,
        content: (u32, u32),
        capturing: (u32, u32),
        now: std::time::Instant,
    ) -> Option<(u32, u32)> {
        let size = (content.0 & !1, content.1 & !1);
        if size == capturing || size.0 < RESIZE_MIN_SIDE || size.1 < RESIZE_MIN_SIDE {
            self.seen = None;
            return None;
        }
        match self.seen {
            Some((seen, since)) if seen == size => {
                let settled = now.duration_since(since) >= RESIZE_SETTLE;
                if settled {
                    self.seen = None;
                }
                settled.then_some(size)
            }
            _ => {
                self.seen = Some((size, now));
                None
            }
        }
    }
}

/// How often to look for an app's new window after the recorded one
/// closed, and for how long -- see `run_video_capture`. A game restarting
/// takes a while; past that, the recording holds its last picture as
/// before.
const REATTACH_LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
const REATTACH_FOR: std::time::Duration = std::time::Duration::from_secs(120);

/// Which staging slot to copy the newly-captured frame into, and which slot to
/// read back this iteration (the other one, copied ~1 iteration ago) -- pulled
/// out of `run_video_capture` because the alternation itself is easy to get
/// off-by-one on and is worth pinning down with a test independent of D3D11.
fn ping_pong_indices(frame_counter: u64) -> (usize, usize) {
    let write_idx = (frame_counter % 2) as usize;
    (write_idx, 1 - write_idx)
}

/// Copies `height` rows of `packed_row` bytes each out of a mapped texture
/// whose rows start `row_pitch` bytes apart (drivers may pad each row past
/// its pixels), into the tightly packed `dst`.
///
/// # Safety
/// `src` must be valid for reads of `(height - 1) * row_pitch + packed_row`
/// bytes (zero bytes when `height == 0`).
pub(crate) unsafe fn copy_rows(
    src: *const u8,
    row_pitch: usize,
    packed_row: usize,
    height: usize,
    dst: &mut [u8],
) {
    for (row, dst_row) in dst.chunks_exact_mut(packed_row).take(height).enumerate() {
        // SAFETY: row < height, so this row lies within the readable range
        // the caller guarantees.
        let src_row = unsafe { std::slice::from_raw_parts(src.add(row * row_pitch), packed_row) };
        dst_row.copy_from_slice(src_row);
    }
}

/// Everything one video capture holds open for its whole run: the D3D11
/// device, the WGC item / frame pool / session, the `Closed` signal, and --
/// unless frames stay on the GPU -- the two ping-pong staging textures (see
/// `ping_pong_indices`/`map_staging`).
struct CaptureResources {
    device: D3dDevice,
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// Set by WGC's `GraphicsCaptureItem::Closed` -- see `open`.
    item_closed: Arc<std::sync::atomic::AtomicBool>,
    /// Empty when frames stay on the GPU (`FrameOutput::Gpu`), which never
    /// reads them back.
    staging: Vec<ID3D11Resource>,
    /// The caller-supplied capture size the frame pool and staging
    /// textures were created at.
    width: u32,
    height: u32,
    /// Whether Windows took `show_border` -- it can't leave the border out
    /// on Windows 10 (before build 20348).
    border_as_asked: bool,
    /// Readbacks that found the GPU still copying and had to wait for it
    /// (see `read_back`).
    gpu_waits: std::sync::Mutex<GpuWaits>,
}

/// Readbacks that found the GPU still copying and waited for it, each
/// holding up the capture loop meanwhile.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct GpuWaits {
    pub(crate) count: u64,
    /// How long they waited in all.
    pub(crate) total: std::time::Duration,
    pub(crate) longest: std::time::Duration,
}

impl GpuWaits {
    fn add(&mut self, waited: std::time::Duration) {
        self.count += 1;
        self.total += waited;
        self.longest = self.longest.max(waited);
    }
}

impl std::fmt::Display for GpuWaits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} readbacks waited on the GPU ({:?} in all, longest {:?})",
            self.count, self.total, self.longest
        )
    }
}

/// Asks WGC itself to deliver frames no closer than `interval` apart, so on
/// a high-refresh display the frames `FrameRateLimiter` would drop anyway
/// aren't composed and handed over in the first place. Only a hint: the
/// limiter still does the exact capping. `IGraphicsCaptureSession5` only
/// exists on Windows 11 24H2+ (build 26100), and this fails harmlessly
/// before that.
fn limit_updates(session: &GraphicsCaptureSession, interval: std::time::Duration) {
    let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan {
        Duration: (interval.as_nanos() / 100) as i64,
    });
}

/// What `limit_updates` asks for when recording at `fps`: half a slot, not a
/// whole one -- a minimum interval of exactly 1/fps would make WGC skip a
/// frame whenever one lands a hair early against the display's vsync,
/// halving a 60 Hz source recorded at 60 fps.
fn update_interval_for(fps: u32) -> std::time::Duration {
    FrameRateLimiter::new(fps).interval() / 2
}

impl CaptureResources {
    /// Creates the device -- or uses `gpu`'s, which the encoder shares --,
    /// starts the capture session for `target`, and creates both staging
    /// textures unless frames stay on the GPU. Caller must have initialized
    /// COM.
    fn open(
        target: CaptureTarget,
        (capture_width, capture_height): (u32, u32),
        show_border: bool,
        hide_cursor: bool,
        min_update_interval: std::time::Duration,
        gpu: Option<&GpuFrames>,
    ) -> Result<Self, AppError> {
        let device = match gpu {
            Some(gpu) => D3dDevice {
                d3d_device: gpu.device.clone(),
                d3d_context: gpu.context.clone(),
            },
            None => D3dDevice::new()?,
        };
        let dxgi_device = device.dxgi_device()?;

        // CreateDirect3D11DeviceFromDXGIDevice returns IInspectable; cast to IDirect3DDevice.
        let winrt_raw = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .capture_ctx("CreateDirect3D11DeviceFromDXGIDevice")?
        };
        let winrt_device: IDirect3DDevice =
            winrt_raw.cast().capture_ctx("cast to IDirect3DDevice")?;

        // Obtain the IGraphicsCaptureItemInterop factory and create item from the target.
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .capture_ctx("IGraphicsCaptureItemInterop factory")?;

        let item: GraphicsCaptureItem = unsafe {
            target
                .create_item(&interop)
                .capture_ctx("CreateFor{{Window,Monitor}}")?
        };

        // Use the caller-supplied (already-clamped-even) size for the frame pool, not
        // item.Size() — this must match exactly what the encoder was configured with.
        // WGC crops/pads delivered frames to fit a requested size different from the
        // item's natural size, so this is safe even if it differs by a pixel or two.
        let size = SizeInt32 {
            Width: capture_width as i32,
            Height: capture_height as i32,
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .capture_ctx("CreateFreeThreaded")?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .capture_ctx("CreateCaptureSession")?;

        // Windows draws its own colored border around a window/monitor with an
        // active capture session -- desired for a manual recording (`show_border
        // = true`, an explicit signal the user asked for), but highlight
        // buffering runs a capture session continuously in the background
        // whenever `config.highlight.enabled` is on, with no recording actually
        // started -- showing the same OS border for that made it indistinguishable
        // from "recording right now". `IGraphicsCaptureSession3` (and thus
        // `SetIsBorderRequired`) exists from build 20348 on (Windows 11 and
        // Windows Server 2022); the cast/call fails harmlessly on Windows 10,
        // which just keeps the OS default (border shown) since there's no
        // way to suppress it there.
        let border_as_asked = session.SetIsBorderRequired(show_border).is_ok();

        // Windows draws the mouse pointer into the frames unless told not
        // to (`Config::record_cursor`). Only said when it's to be left out:
        // the call exists from Windows 10 2004 on, and where it doesn't the
        // pointer stays in, as it always has.
        if hide_cursor && let Err(e) = session.SetIsCursorCaptureEnabled(false) {
            tracing::warn!("the mouse pointer stays in the recording: {e}");
        }

        limit_updates(&session, min_update_interval);

        session.StartCapture().capture_ctx("StartCapture")?;

        // WGC's documented signal that the capture target is gone (the captured
        // window was closed/destroyed, or its monitor was disconnected) --
        // without this, TryGetNextFrame below just keeps erroring forever with
        // nothing to distinguish "target closed" from the ordinary "no frame
        // ready yet" case it also returns, so the loop spun indefinitely at
        // ~1000Hz with no way to notice or log that capture had permanently died
        // (found via the same audio-device-invalidated pattern fixed earlier;
        // this is the video-side equivalent of that gap).
        let item_closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let item_closed_handler = Arc::clone(&item_closed);
        item.Closed(&TypedEventHandler::new(move |_, _| {
            item_closed_handler.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }))
        .capture_ctx("GraphicsCaptureItem::Closed")?;

        // Two staging textures, ping-ponged (see `ping_pong_indices`/`map_staging`),
        // created once here and reused every frame via CopyResource. A single staging
        // texture used to be Map()'d in the same iteration it was CopyResource'd into
        // -- D3D11_MAP_READ forces the CPU to block until that GPU copy finishes,
        // which stalls the GPU's command queue and was directly visible as stutter
        // in whatever's being recorded (a game sharing that same GPU). Ping-ponging
        // means the slot being read was copied a full iteration ago, so by the time
        // we map it the GPU is essentially always already done -- combined with
        // D3D11_MAP_FLAG_DO_NOT_WAIT below, this makes the capture thread never
        // actually block on the GPU in the steady state.
        let create_staging = |device: &D3dDevice| -> Result<ID3D11Resource, AppError> {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: capture_width,
                Height: capture_height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                // BindFlags, CPUAccessFlags, MiscFlags are plain u32 in windows-rs 0.58
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            unsafe {
                let mut staging: Option<ID3D11Texture2D> = None;
                device
                    .d3d_device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                    .capture_ctx("CreateTexture2D staging")?;
                staging
                    .expect("CreateTexture2D succeeded but staging is None")
                    .cast()
                    .capture_ctx("cast staging to ID3D11Resource")
            }
        };
        let staging = if gpu.is_some() {
            Vec::new()
        } else {
            vec![create_staging(&device)?, create_staging(&device)?]
        };

        Ok(Self {
            device,
            _item: item,
            frame_pool,
            session,
            item_closed,
            staging,
            width: capture_width,
            height: capture_height,
            border_as_asked,
            gpu_waits: std::sync::Mutex::default(),
        })
    }

    fn item_closed(&self) -> bool {
        self.item_closed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Readbacks so far that waited on the GPU -- see `gpu_waits`.
    fn gpu_waits(&self) -> GpuWaits {
        *self.gpu_waits.lock().unwrap()
    }

    /// GPU-copies a captured frame's texture into staging slot `slot`.
    fn copy_into_staging(
        &self,
        slot: usize,
        frame: &Direct3D11CaptureFrame,
    ) -> Result<(), AppError> {
        let texture = frame_texture(frame)?;
        unsafe {
            let src_res: ID3D11Resource = texture
                .cast()
                .capture_ctx("cast texture to ID3D11Resource")?;
            copy_for_readback(&self.device, &self.staging[slot], &src_res);
        }
        Ok(())
    }

    /// Maps staging slot `slot` for CPU read and copies its contents out
    /// row-by-row (handles driver-added row padding via `RowPitch`) into a
    /// buffer from `pool`. `map_flags` is normally
    /// `D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32` from the steady-state ping-pong
    /// loop in `run_video_capture` -- the GPU copy that filled the slot was
    /// issued a full iteration ago, so it has almost always already finished,
    /// and this way a miss returns `Ok(None)` instead of blocking the capture
    /// thread on the GPU. A blocking Map (`map_flags` 0) always has the
    /// frame. Callers must not treat `Ok(None)` as "drop this frame" -- see
    /// `read_back`.
    unsafe fn map_staging(
        &self,
        slot: usize,
        map_flags: u32,
        pool: &Arc<FramePool>,
    ) -> Result<Option<FrameBuf>, AppError> {
        unsafe {
            let staging = &self.staging[slot];
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            match self.device.d3d_context.Map(
                staging,
                0,
                D3D11_MAP_READ,
                map_flags,
                Some(&mut mapped),
            ) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
                Err(e) => return Err(AppError::Capture(format!("Map: {e}"))),
            }

            let packed_row = self.width as usize * 4;
            let mut pixel_data = pool.take(self.height as usize * packed_row);
            // SAFETY: a successful Map of a `height`-row texture makes
            // `height` rows of `RowPitch` bytes readable at `pData`.
            copy_rows(
                mapped.pData as *const u8,
                mapped.RowPitch as usize,
                packed_row,
                self.height as usize,
                &mut pixel_data,
            );
            self.device.d3d_context.Unmap(staging, 0);

            Ok(Some(pixel_data))
        }
    }

    /// Reads back staging slot `slot`. With `nonblocking_first`, tries
    /// `D3D11_MAP_FLAG_DO_NOT_WAIT` first and only falls back to a blocking
    /// Map if the GPU hasn't finished the copy yet; otherwise maps blocking
    /// straight away. Either way the frame is never silently lost, only ever
    /// delayed: dropping on a not-yet-finished copy instead of falling back
    /// previously produced near-empty recordings under sustained GPU
    /// contention (PTS still advanced in real time, but frame data did not).
    unsafe fn read_back(
        &self,
        slot: usize,
        nonblocking_first: bool,
        pool: &Arc<FramePool>,
    ) -> Result<FrameBuf, AppError> {
        unsafe {
            if nonblocking_first {
                if let Some(pixel_data) =
                    self.map_staging(slot, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, pool)?
                {
                    return Ok(pixel_data);
                }
                let waiting = std::time::Instant::now();
                let pixel_data = self.map_staging(slot, 0, pool);
                self.gpu_waits.lock().unwrap().add(waiting.elapsed());
                return pixel_data?.ok_or_else(came_back_empty);
            }
            self.map_staging(slot, 0, pool)?.ok_or_else(came_back_empty)
        }
    }

    fn close(self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

fn came_back_empty() -> AppError {
    AppError::Capture("a blocking Map came back empty".into())
}

/// Has the GPU copy `src` into the staging texture `staging`, starting now.
///
/// The `Flush` is what starts it. Direct3D only queues a command until its
/// queue fills or something needs the result, and a capture's device issues
/// one copy a frame and never presents: without the flush the copy sat
/// queued until the readback asked for it a frame later, and the readback
/// then waited for all of it -- a millisecond or two on an idle GPU, and
/// behind everything a game had queued on a busy one.
///
/// # Safety
/// `staging` and `src` must be resources of `device`, of the same size and
/// format.
unsafe fn copy_for_readback(device: &D3dDevice, staging: &ID3D11Resource, src: &ID3D11Resource) {
    unsafe {
        device.d3d_context.CopyResource(staging, src);
        device.d3d_context.Flush();
    }
}

/// One picture of a capture target (`capture_still`): BGRA rows, tightly
/// packed.
pub struct Still {
    pub bgra: FrameBuf,
    pub width: u32,
    pub height: u32,
    /// Whether Windows left its capture border out. It can't on Windows 10
    /// (before build 20348), where taking a picture flashes the border
    /// around the target.
    pub border_left_out: bool,
}

/// One picture of `target` as a recording would see it, for the dashboard's
/// preview of the selected source. Runs a capture session only until the
/// first frame arrives, waiting at most `timeout` -- a minimized window sends
/// none. Joins the calling thread to COM's multithreaded apartment, so call
/// it from a thread of its own.
pub fn capture_still(
    target: CaptureTarget,
    timeout: std::time::Duration,
) -> Result<Still, AppError> {
    let (width, height) = query_capture_size(target)?;
    let size = (width.max(2) & !1, height.max(2) & !1);
    let res = CaptureResources::open(target, size, false, false, std::time::Duration::ZERO, None)?;
    let deadline = std::time::Instant::now() + timeout;
    let frame = loop {
        if let Ok(frame) = res.frame_pool.TryGetNextFrame() {
            break frame;
        }
        if res.item_closed() || std::time::Instant::now() >= deadline {
            res.close();
            return Err(AppError::Capture("no frame for a preview".into()));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let copied = res.copy_into_staging(0, &frame);
    drop(frame);
    let read = copied.and_then(|()| unsafe { res.read_back(0, false, &FramePool::new()) });
    let border_left_out = res.border_as_asked;
    res.close();
    let bgra = read?;
    Ok(Still {
        bgra,
        width: size.0,
        height: size.1,
        border_left_out,
    })
}

/// A captured frame's underlying D3D11 texture (WGC's own, recycled once
/// the frame is dropped).
fn frame_texture(frame: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D, AppError> {
    let surface = frame.Surface().capture_ctx("frame.Surface")?;
    let dxgi_access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .capture_ctx("cast to IDirect3DDxgiInterfaceAccess")?;
    unsafe {
        dxgi_access
            .GetInterface()
            .capture_ctx("GetInterface ID3D11Texture2D")
    }
}

/// Scales a read-back frame to the output size -- to fit it, with `fit`
/// (see `fit_bgra`) -- and sends it as the frame at `pts`. `false` once the
/// receiver is gone.
async fn send_frame(
    tx: &mpsc::Sender<VideoFrame>,
    pts: std::time::Duration,
    pixel_data: FrameBuf,
    (capture_width, capture_height): (u32, u32),
    (output_width, output_height): (u32, u32),
    fit: bool,
) -> bool {
    let scale = if fit { fit_bgra } else { scale_bgra };
    let data = scale(
        pixel_data,
        capture_width,
        capture_height,
        output_width,
        output_height,
    );
    tx.send(VideoFrame {
        pts,
        data: data.into(),
    })
    .await
    .is_ok()
}

/// Captures `target` and sends its frames, at most `fps` per second, with
/// the newest one sent again while nothing changes (see `FramePacer`), until
/// `ctrl` is stopped or the target goes away. The cap follows `fps` if the
/// writer lowers it while running. With `gpu`, the
/// frames stay on the GPU (`FrameData::Gpu`, at `capture_size`) instead of
/// being read back and scaled to `output_size`.
#[allow(clippy::too_many_arguments)]
pub async fn run_video_capture(
    target: CaptureTarget,
    capture_size: (u32, u32),
    output_size: (u32, u32),
    fps: LiveFps,
    ctrl: CaptureControl,
    tx: mpsc::Sender<VideoFrame>,
    show_border: bool,
    hide_cursor: bool,
    gpu: Option<GpuFrames>,
) -> Result<(), AppError> {
    crate::com::join_mta();

    // The rate WGC was last asked for: the writer can step the fps down
    // after capture has started (see `LiveFps`), and WGC would otherwise go
    // on composing frames at the first rate, only for the pacer to drop them.
    let mut asked_fps = fps.get();
    let opening = std::time::Instant::now();
    // A capture that can't open (the window closed between the click and
    // the start, or it's one Windows won't capture, such as the desktop
    // itself) is a lost source like one lost later: the recording runs on
    // with no picture, and the dashboard says so at once.
    let mut res = CaptureResources::open(
        target,
        capture_size,
        show_border,
        hide_cursor,
        update_interval_for(asked_fps),
        gpu.as_ref(),
    )
    .inspect_err(|_| ctrl.video_source_lost())?;
    let opened = ctrl.clock.elapsed();
    tracing::info!(
        "video capture opened in {:?}, {opened:?} into the recording: {}x{} at up to {asked_fps} fps, frames {}, Windows' capture border {}",
        opening.elapsed(),
        capture_size.0,
        capture_size.1,
        if gpu.is_some() {
            "kept on the GPU"
        } else {
            "read back into memory"
        },
        // What PolyRec asked Windows for, not what is on screen: Windows
        // draws the border just outside the window, so a full-screen
        // window's is off the screen.
        if show_border {
            "requested"
        } else if res.border_as_asked {
            "turned off"
        } else {
            "left on (this Windows can't turn it off)"
        },
    );
    let mut pacer = FramePacer::new(fps.get(), opened);
    let mut first_seconds = FirstSeconds::new(opened);
    // A window resized partway is captured at its new size from then on,
    // fitted into the recording's (see `ResizeWatch`).
    let mut sizes: FrameSizes = (capture_size, output_size, false);
    let mut resize = ResizeWatch::default();
    let mut content: Option<(u32, u32)> = None;
    // The app whose window this is, and the windows there are now: when
    // the window closes -- a game switching display mode or renderer, or
    // restarting -- the app's new one is recorded instead (see
    // `sources::successor_window`).
    let mut target = target;
    let owner = match target {
        CaptureTarget::Window(hwnd) => Some(crate::sources::window_owner(hwnd)),
        CaptureTarget::Monitor(_) => None,
    };
    let known_windows: std::collections::HashSet<usize> = match owner {
        Some(_) => crate::sources::listed_windows()
            .into_iter()
            .map(|(hwnd, _)| hwnd)
            .collect(),
        None => std::collections::HashSet::new(),
    };
    let mut closed_at: Option<std::time::Instant> = None;
    let mut next_look = std::time::Instant::now();
    // Frames kept on the GPU share the encoder's device: when that's lost
    // the encoder is too, and a new capture device wouldn't help.
    let reopenable = gpu.is_none();
    let mut reopen = Reopen::default();
    let mut output = match gpu {
        Some(frames) => FrameOutput::Gpu {
            frames,
            newest: None,
            failures: 0,
        },
        None => FrameOutput::Cpu {
            pool: FramePool::new(),
            pending: [None, None],
            frame_counter: 0,
            newest_slot: None,
            black: BlackWatch::default(),
        },
    };
    // Once the source is gone, the video goes on to the end of the recording
    // -- holding its last picture, or black once capturing has failed --
    // rather than stopping: a stream that stops getting frames stalls the
    // whole file (see `pacer::STILL_FRAME_REPEAT`), so Stop could never
    // finish saving it.
    let mut gone: Option<SourceGone> = None;
    loop {
        if ctrl.is_stopped() {
            break;
        }
        if gone == Some(SourceGone::Failed) && reopen.due(std::time::Instant::now()) {
            match CaptureResources::open(
                target,
                sizes.0,
                show_border,
                hide_cursor,
                update_interval_for(asked_fps),
                None,
            ) {
                Ok(reopened) => {
                    tracing::info!(
                        "video capture opened again (try {}), {:?} into the recording",
                        reopen.tries(),
                        ctrl.clock.elapsed()
                    );
                    reopen.succeeded();
                    std::mem::replace(&mut res, reopened).close();
                    output.restart();
                    gone = None;
                }
                Err(e) => after_capture_failed(&mut reopen, true, &e, &ctrl),
            }
        }
        if let Some(summary) =
            first_seconds.note(ctrl.clock.elapsed(), &pacer.stats(), res.gpu_waits())
        {
            tracing::info!("{summary}");
        }
        if gone.is_none() && res.item_closed() {
            tracing::warn!(
                "capture item closed (captured window destroyed or its display disconnected); the rest of the video holds its last picture"
            );
            ctrl.video_source_lost();
            gone = Some(SourceGone::Closed);
            closed_at = Some(std::time::Instant::now());
        }
        if gone == Some(SourceGone::Closed)
            && let Some((pid, exe_name)) = &owner
            && let Some(closed) = closed_at
            && closed.elapsed() < REATTACH_FOR
            && std::time::Instant::now() >= next_look
        {
            next_look = std::time::Instant::now() + REATTACH_LOOK_EVERY;
            if let Some(hwnd) =
                crate::sources::successor_window(*pid, exe_name.as_deref(), &known_windows)
            {
                let new_target = CaptureTarget::Window(hwnd);
                match CaptureResources::open(
                    new_target,
                    sizes.0,
                    show_border,
                    hide_cursor,
                    update_interval_for(asked_fps),
                    output.gpu_frames(),
                ) {
                    Ok(reopened) => {
                        tracing::info!(
                            "the recorded window was replaced by the app's new one ({:?} after it closed); recording that from {:?} into the recording",
                            closed.elapsed(),
                            ctrl.clock.elapsed()
                        );
                        std::mem::replace(&mut res, reopened).close();
                        output.restart();
                        target = new_target;
                        gone = None;
                        content = None;
                        ctrl.video_source_back();
                    }
                    Err(e) => tracing::warn!(
                        "the app made a new window, but it couldn't be captured ({e}); trying again"
                    ),
                }
            }
        }
        // Only frames read back here can be fitted to a new size: on the
        // GPU the encoder takes the captured size as it is.
        if reopenable
            && gone.is_none()
            && let Some(content) = content
            && let Some(size) = resize.note(content, sizes.0, std::time::Instant::now())
        {
            match CaptureResources::open(
                target,
                size,
                show_border,
                hide_cursor,
                update_interval_for(asked_fps),
                None,
            ) {
                Ok(reopened) => {
                    tracing::info!(
                        "the recorded window is {}x{} now (was {}x{}), {:?} into the recording: captured at that size, fitted into {}x{}",
                        size.0,
                        size.1,
                        sizes.0.0,
                        sizes.0.1,
                        ctrl.clock.elapsed(),
                        output_size.0,
                        output_size.1
                    );
                    std::mem::replace(&mut res, reopened).close();
                    output.restart();
                    sizes = (size, output_size, true);
                }
                Err(e) => tracing::warn!(
                    "the recorded window changed size, but capturing it at {}x{} failed ({e}); it stays at {}x{}",
                    size.0,
                    size.1,
                    sizes.0.0,
                    sizes.0.1
                ),
            }
        }

        let now_fps = fps.get();
        if now_fps != asked_fps {
            limit_updates(&res.session, update_interval_for(now_fps));
            asked_fps = now_fps;
        }
        pacer.set_fps(now_fps);
        // Until the encoder is up, frames are held back as in a pause: the
        // newest one is recorded the moment it is (see
        // `LiveFps::awaiting_encoder`).
        let paused = ctrl.is_paused() || !fps.is_settled();
        // A frame the pacer holds back (paused, or over the fps cap) gets no
        // GPU copy or readback unless it's recorded after all.
        let next = match gone {
            None => res.frame_pool.TryGetNextFrame().ok(),
            Some(_) => None,
        };
        if let Some(size) = next.as_ref().and_then(|frame| frame.ContentSize().ok()) {
            content = Some((size.Width.max(0) as u32, size.Height.max(0) as u32));
        }
        let step = match next {
            Some(frame) => pacer.on_frame(frame, ctrl.clock.elapsed(), paused),
            None => match pacer.on_idle(ctrl.clock.elapsed(), paused) {
                Step::Wait => {
                    tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;
                    continue;
                }
                step => step,
            },
        };
        let sent = match step {
            Step::Record(frame, pts) => output.on_frame(&res, &frame, pts, &tx, sizes, &ctrl).await,
            Step::Repeat(now) if gone == Some(SourceGone::Failed) => {
                Ok(output.black(now, &tx, sizes).await)
            }
            Step::Repeat(now) => output.repeat(&res, now, &tx, sizes).await,
            Step::Wait => Ok(true),
        };
        let sent = sent.unwrap_or_else(|e| {
            gone = Some(SourceGone::Failed);
            if reopenable {
                after_capture_failed(&mut reopen, false, &e, &ctrl);
            } else {
                tracing::error!("video capture failed ({e}); the rest of the video is black");
                ctrl.video_source_lost();
            }
            true
        });
        if !sent {
            break;
        }
    }

    let stats = pacer.stats();
    tracing::info!(
        "video capture: {} frames from Windows, {} recorded, {} replaced by a newer one in their slot, {} still-picture repeats; the picture stood still for more than a slot {} times (longest gap {:?}); {} turns of the loop more than a slot after the one before (longest {:?}); {}",
        stats.delivered,
        stats.recorded,
        stats.replaced,
        stats.repeats,
        stats.long_gaps,
        stats.longest_gap,
        stats.late_turns,
        stats.longest_turn,
        res.gpu_waits(),
    );
    if gone != Some(SourceGone::Failed) {
        output.flush(&res, &tx, sizes).await?;
    }
    res.close();

    Ok(())
}

/// The capture failed (or, `is_retry`, opening it again did): plans the
/// next try -- black frames meanwhile -- or, out of tries, gives the video
/// up as lost. See `capture::reopen`.
fn after_capture_failed(reopen: &mut Reopen, is_retry: bool, e: &AppError, ctrl: &CaptureControl) {
    let now = std::time::Instant::now();
    match reopen.failed(now, is_retry) {
        AfterFailure::RetryAt(at) => tracing::warn!(
            "video capture failed ({e}); black until it's opened again, trying in {:?}",
            at - now
        ),
        AfterFailure::GiveUp => {
            tracing::error!("video capture failed ({e}); the rest of the video is black");
            ctrl.video_source_lost();
        }
    }
}

/// How `run_video_capture` turns captured frames into `VideoFrame`s.
enum FrameOutput {
    /// Read back into system memory and scaled to the output size on the
    /// CPU.
    Cpu {
        /// Recycles each frame's pixel buffer once the encoder is done with
        /// it -- see `FramePool`.
        pool: Arc<FramePool>,
        /// `pending[slot]` is the pts of the frame most recently copied into
        /// that staging slot and not yet read back -- None means there's
        /// nothing unread there.
        pending: [Option<std::time::Duration>; 2],
        frame_counter: u64,
        /// The slot holding the newest frame, if one has come yet.
        newest_slot: Option<usize>,
        /// Whether the picture stays black -- see `black_watch`. Frames
        /// kept on the GPU aren't looked at.
        black: BlackWatch,
    },
    /// Copied into a texture of its own each and sent as that -- see
    /// `encode::gpu`.
    Gpu {
        frames: GpuFrames,
        /// The newest frame's texture (or a black one), if one has been sent.
        newest: Option<ID3D11Texture2D>,
        /// Frames that couldn't be copied since the last one that could --
        /// see `FrameOutput::skipped`.
        failures: u64,
    },
}

/// How the video source went away partway through a recording -- see
/// `run_video_capture`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceGone {
    /// The window was closed, or its display disconnected: the video holds
    /// its last picture.
    Closed,
    /// Capturing failed: the video is black.
    Failed,
}

/// (capture size, output size).
/// (capture size, output size, whether to fit the picture into the output
/// rather than stretch it -- see `fit_bgra`).
type FrameSizes = ((u32, u32), (u32, u32), bool);

impl FrameOutput {
    /// The capture was opened again on new staging textures: nothing in the
    /// old ones is waiting to be read back any more.
    /// The encoder's device and textures, when frames stay on the GPU: a
    /// capture opened again must use them.
    fn gpu_frames(&self) -> Option<&GpuFrames> {
        match self {
            Self::Gpu { frames, .. } => Some(frames),
            Self::Cpu { .. } => None,
        }
    }

    fn restart(&mut self) {
        if let Self::Cpu {
            pending,
            frame_counter,
            newest_slot,
            ..
        } = self
        {
            *pending = [None, None];
            *frame_counter = 0;
            *newest_slot = None;
        }
    }

    /// Handles a newly captured frame, admitted as the frame at `pts`.
    /// `Ok(false)` once the receiver is gone.
    async fn on_frame(
        &mut self,
        res: &CaptureResources,
        frame: &Direct3D11CaptureFrame,
        pts: std::time::Duration,
        tx: &mpsc::Sender<VideoFrame>,
        (capture_size, output_size, fit): FrameSizes,
        ctrl: &CaptureControl,
    ) -> Result<bool, AppError> {
        match self {
            Self::Cpu {
                pool,
                pending,
                frame_counter,
                newest_slot,
                black,
            } => {
                let (write_idx, read_idx) = ping_pong_indices(*frame_counter);
                *frame_counter += 1;

                res.copy_into_staging(write_idx, frame)?;
                pending[write_idx] = Some(pts);
                *newest_slot = Some(write_idx);

                // Read back the slot copied last iteration -- see the
                // ping-pong comment in `CaptureResources::open`.
                // Non-blocking first (the GPU copy from last iteration has
                // almost always finished by now), falling back to a blocking
                // Map when the GPU genuinely hasn't caught up yet -- e.g.
                // under heavy GPU load from a demanding game, exactly the
                // case this is meant to help with. This fallback never
                // blocks more than the original single-buffer implementation
                // did on every frame; it only avoids the block when the GPU
                // has already caught up.
                if let Some(pts) = pending[read_idx].take() {
                    let pixel_data = unsafe { res.read_back(read_idx, true, pool)? };
                    if black.note(&pixel_data, capture_size.0, capture_size.1, pts) {
                        tracing::warn!(
                            "the captured picture has been completely black for {:?} (protected video, or a game in exclusive full-screen?)",
                            crate::capture::black_watch::BLACK_FOR
                        );
                        ctrl.picture_black();
                    }
                    return Ok(
                        send_frame(tx, pts, pixel_data, capture_size, output_size, fit).await,
                    );
                }
                Ok(true)
            }
            Self::Gpu {
                frames,
                newest,
                failures,
            } => {
                // A copy, since WGC reuses its own texture for a later frame
                // while the encoder may still be reading this one.
                let texture = match frame_texture(frame).and_then(|t| frames.copy_of(&t)) {
                    Ok(texture) => texture,
                    Err(e) => return Ok(Self::skipped(failures, &e)),
                };
                if *failures > 0 {
                    tracing::info!("frames copy again, after {failures} that couldn't be");
                    *failures = 0;
                }
                *newest = Some(texture.clone());
                Ok(send_texture(tx, pts, texture).await)
            }
        }
    }

    /// Nothing new has come for `STILL_FRAME_REPEAT` (see `FramePacer`):
    /// keeps the video going with the newest frame -- as itself if it's
    /// still waiting to be read back (for a next frame that isn't coming),
    /// else again as a frame of `now` -- or, before any frame has come at all
    /// (a minimized window gives none), a black one. `Ok(false)` once the
    /// receiver is gone.
    async fn repeat(
        &mut self,
        res: &CaptureResources,
        now: std::time::Duration,
        tx: &mpsc::Sender<VideoFrame>,
        (capture_size, output_size, fit): FrameSizes,
    ) -> Result<bool, AppError> {
        match self {
            Self::Cpu {
                pool,
                pending,
                newest_slot,
                ..
            } => {
                let pts = newest_slot
                    .and_then(|slot| pending[slot].take())
                    .unwrap_or(now);
                match *newest_slot {
                    Some(slot) => {
                        let pixels = unsafe { res.read_back(slot, false, pool)? };
                        Ok(send_frame(tx, pts, pixels, capture_size, output_size, fit).await)
                    }
                    None => Ok(send_black_frame(pool, tx, pts, output_size).await),
                }
            }
            Self::Gpu {
                frames,
                newest,
                failures,
            } => {
                let texture = match newest {
                    Some(texture) => texture.clone(),
                    None => match frames.black_texture(capture_size.0, capture_size.1) {
                        Ok(black) => newest.insert(black).clone(),
                        Err(e) => return Ok(Self::skipped(failures, &e)),
                    },
                };
                // Sending the same texture again is fine: nothing writes to
                // a frame's texture once it's been sent.
                Ok(send_texture(tx, now, texture).await)
            }
        }
    }

    /// A black frame of `now`, once capturing has failed (see
    /// `run_video_capture`) -- made without the capture's device, which may
    /// be what failed. `false` once the receiver is gone.
    async fn black(
        &mut self,
        now: std::time::Duration,
        tx: &mpsc::Sender<VideoFrame>,
        (capture_size, output_size, _): FrameSizes,
    ) -> bool {
        match self {
            Self::Cpu { pool, .. } => send_black_frame(pool, tx, now, output_size).await,
            // The encoder shares the device here, so when it has failed the
            // encoder has too, and there's nothing better to send.
            Self::Gpu {
                frames, failures, ..
            } => match frames.black_texture(capture_size.0, capture_size.1) {
                Ok(black) => send_texture(tx, now, black).await,
                Err(e) => Self::skipped(failures, &e),
            },
        }
    }

    /// A frame that stays on the GPU couldn't be copied (or a black one
    /// made): out of video memory, say, with a game holding most of it.
    /// It's skipped, and the video goes on with the frames around it (or
    /// the newest one repeated) -- it used to end the video for the rest of
    /// the recording. Logs only the first of a run of failures.
    fn skipped(failures: &mut u64, error: &AppError) -> bool {
        if *failures == 0 {
            tracing::warn!("skipping frames that can't be copied on the GPU: {error}");
        }
        *failures += 1;
        true
    }

    /// Capture stopped: sends what's still waiting to be read back. The
    /// ping-pong readback trails one iteration behind by design, so the last
    /// frame copied before stopping was never read back in the loop.
    /// Blocking Map is fine here since we're already stopping, not racing a
    /// game's frame time.
    async fn flush(
        &mut self,
        res: &CaptureResources,
        tx: &mpsc::Sender<VideoFrame>,
        (capture_size, output_size, fit): FrameSizes,
    ) -> Result<(), AppError> {
        let Self::Cpu { pool, pending, .. } = self else {
            return Ok(());
        };
        let mut leftover: Vec<(std::time::Duration, usize)> = pending
            .iter()
            .enumerate()
            .filter_map(|(idx, pts)| pts.map(|pts| (pts, idx)))
            .collect();
        leftover.sort_by_key(|(pts, _)| *pts);
        for (pts, idx) in leftover {
            let pixel_data = unsafe { res.read_back(idx, false, pool)? };
            let _ = send_frame(tx, pts, pixel_data, capture_size, output_size, fit).await;
        }
        Ok(())
    }
}

/// Sends a frame that stays on the GPU. `false` once the receiver is gone.
async fn send_texture(
    tx: &mpsc::Sender<VideoFrame>,
    pts: std::time::Duration,
    texture: ID3D11Texture2D,
) -> bool {
    tx.send(VideoFrame {
        pts,
        data: FrameData::Gpu(texture),
    })
    .await
    .is_ok()
}

/// Sends a black frame of `size`, as the frame at `pts`. `false` once the
/// receiver is gone.
async fn send_black_frame(
    pool: &Arc<FramePool>,
    tx: &mpsc::Sender<VideoFrame>,
    pts: std::time::Duration,
    (width, height): (u32, u32),
) -> bool {
    let mut black = pool.take(width as usize * height as usize * 4);
    black.fill(0);
    tx.send(VideoFrame {
        pts,
        data: black.into(),
    })
    .await
    .is_ok()
}

#[cfg(test)]
mod tests;
