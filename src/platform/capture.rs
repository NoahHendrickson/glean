//! Monitor capture through Windows.Graphics.Capture, the same OS API that
//! Discord screen share and OBS Display Capture use. It reads the composed
//! screen image from the desktop compositor, never the game process.
//! Protected content (DRM video, capture-excluded windows) comes through as
//! black, and capture keeps running.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
    GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromPoint,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{BOOL, IUnknown, Interface, PCWSTR, factory};

use crate::holds::Drain;
use crate::media::HNS_PER_SECOND;
use crate::thrift::Buffers;

/// The minimum time between captured frames asked of Windows, in 100 ns
/// units: 1 ms, which is every frame on monitors up to 1000 Hz. Not 0: early
/// Windows 11 24H2 builds ignore a 0 unless a longer interval was set first,
/// and stay at 60 frames a second.
const EVERY_FRAME_HNS: i64 = HNS_PER_SECOND / 1000;

/// How many frames the capture pool holds while each is copied and handed
/// back at once. While the encoder keeps frames, this many more than it
/// keeps. Windows delivers nothing while
/// the pool is full, so on a monitor faster than the recording the pool can
/// fill before the encoder's next tick, and the tick then takes a frame up
/// to one tick old. That is deliberate. A third frame was tried at 240 Hz
/// and 120 fps: a tick whose timing let it take three frames left the next
/// tick one or none, and two benchmark passes had 3 repeated frames between
/// them, against none in seven passes with two.
const POOL_FRAMES: i32 = 2;

pub struct Capture {
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    winrt_device: IDirect3DDevice,
    size: SizeInt32,
    /// Frames the pool has room for beyond `POOL_FRAMES`, for the encoder to
    /// keep.
    kept: usize,
    /// What to leave free until the next read, and which frame that takes.
    buffers: Buffers,
    /// A frame held back so that one buffer is free, not two.
    spare: Option<Direct3D11CaptureFrame>,
    refresh_hz: u32,
    /// Set by the item's `Closed` event.
    closed: Arc<AtomicBool>,
    /// The captured monitor's device name, e.g. `\\.\DISPLAY1`.
    device: Option<String>,
}

pub struct Frame {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    /// What this call took from the pool: how many frames (all but this one
    /// thrown away) and the compositor times of the oldest and the newest,
    /// one of which this is (`Buffers`). Its `waited` is false here: the video
    /// loop sets it.
    pub drain: Drain,
    /// The pool has room for the encoder to keep it.
    pub lendable: bool,
    // Keeps the pool buffer from being written again: until the copy is
    // issued, or while the encoder reads it (`Frame::buffer`).
    frame: Direct3D11CaptureFrame,
}

/// The monitor at `index` in enumeration order, with 0 meaning the primary.
pub fn monitor(index: u32) -> HMONITOR {
    if index == 0 {
        return unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    }
    unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(m);
        true.into()
    }
    let mut list: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut list as *mut _ as isize));
    }
    list.get(index as usize)
        .copied()
        .unwrap_or_else(|| unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

impl Frame {
    /// The hold on the pool buffer behind `texture`: Windows doesn't write
    /// to it again until this is dropped.
    pub fn buffer(&self) -> Result<IUnknown> {
        Ok(self.frame.cast()?)
    }
}

impl Capture {
    /// Starts capturing `monitor`, with room in the pool for an encoder to
    /// keep `kept` frames. The first frame, the screen as it is, comes at
    /// once, however still the screen.
    pub fn new(device: &ID3D11Device, monitor: HMONITOR, kept: usize) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(monitor) }.context("creating capture item for monitor")?;
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?.cast()?;
        let size = item.Size()?;
        // Free-threaded: frames are pulled from the video thread, no
        // dispatcher queue needed.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            Self::pool_size(kept),
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;

        // Windows 11: no yellow capture border. Unpackaged desktop apps are
        // allowed this without a prompt; if Windows refuses (older builds),
        // capture still works, just with the border.
        if let Ok(op) = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless) {
            let _ = op.join();
        }
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(true);
        // Ask for every frame the screen produces. Left alone, Windows hands
        // over at most 60 a second (measured on build 26300). Builds before
        // Windows 11 24H2 have no such setting and refuse the call; nothing
        // changes there.
        //
        // A limit matched to the recording rate was tried (one frame per
        // recorded frame on a monitor twice as fast) and removed: with frames
        // arriving roughly once per encoder tick, some were missed in bursts
        // when the two lined up.
        let refresh = refresh_hz(monitor);
        match session.SetMinUpdateInterval(windows::Foundation::TimeSpan { duration: EVERY_FRAME_HNS }) {
            Ok(()) => log::info!("capture: {refresh} Hz monitor, taking every frame"),
            Err(e) => log::info!("capture: {refresh} Hz monitor; frame interval not supported here ({e})"),
        }
        // The item closes if the monitor goes away (unplugged, powered off,
        // a display mode change). No more frames come after that, so the
        // video thread checks `is_closed` and restarts capture.
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        item.Closed(&TypedEventHandler::new(move |_, _| {
            flag.store(true, Ordering::Release);
            Ok(())
        }))
        .context("watching the capture item")?;
        session.StartCapture()?;
        Ok(Self {
            _item: item,
            pool,
            session,
            winrt_device,
            size,
            kept,
            buffers: Buffers::Both,
            spare: None,
            refresh_hz: refresh,
            closed,
            device: device_name(monitor),
        })
    }

    /// The monitor's refresh rate when capture started, in Hz, or 0 if
    /// Windows didn't say.
    pub fn refresh_hz(&self) -> u32 {
        self.refresh_hz
    }

    /// How many frames the encoder may keep (`Capture::new`).
    pub fn kept(&self) -> usize {
        self.kept
    }

    /// What to leave free until the next read (`crate::thrift`). For one
    /// buffer, a frame is held back: the next read's second, if this one's
    /// wasn't.
    pub fn leave_free(&mut self, buffers: Buffers) {
        self.buffers = buffers;
        if buffers != Buffers::One {
            self.spare = None;
        }
    }

    fn pool_size(kept: usize) -> i32 {
        kept as i32 + POOL_FRAMES
    }

    /// Whether the monitor went away. Capture must be started again.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// The device name of the monitor being captured.
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// The newest frame captured since the last call, if any, or the first
    /// (`leave_free`). The others are dropped.
    pub fn take(&mut self) -> Result<Option<Frame>> {
        let mut taken: Option<Direct3D11CaptureFrame> = None;
        let mut drain = Drain { one_buffer: self.spare.is_some(), ..Drain::NONE };
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            drain.newest = compositor_time(&frame);
            if drain.frames == 0 {
                drain.oldest = drain.newest;
            }
            drain.frames += 1;
            if taken.is_none() || self.buffers == Buffers::Both {
                taken = Some(frame);
            } else if self.spare.is_none() {
                self.spare = Some(frame);
            }
        }
        let Some(frame) = taken else { return Ok(None) };
        let content = frame.ContentSize()?;
        if content.Width != self.size.Width || content.Height != self.size.Height {
            // Resolution changed: resize the pool; the caller restarts the
            // encoder when it sees a different frame size.
            self.size = content;
            self.spare = None;
            self.pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                Self::pool_size(self.kept),
                content,
            )?;
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }?;
        let mut desc = Default::default();
        unsafe { texture.GetDesc(&mut desc) };
        Ok(Some(Frame { texture, width: desc.Width, height: desc.Height, drain, lendable: self.kept > 0, frame }))
    }
}

/// When the compositor made the frame: `SystemRelativeTime`, which is QPC
/// in 100 ns units, the clock `super::clock::now_hns` reads.
fn compositor_time(frame: &Direct3D11CaptureFrame) -> Option<i64> {
    frame.SystemRelativeTime().ok().map(|t| t.duration)
}

/// The monitor's device name (`\\.\DISPLAY1`), which stays the same while
/// its handle can change when displays are reconfigured.
pub fn device_name(monitor: HMONITOR) -> Option<String> {
    let info = monitor_info(monitor)?;
    let len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
    Some(String::from_utf16_lossy(&info.szDevice[..len]))
}

/// The monitor's current refresh rate in Hz, or 0 if Windows doesn't say.
/// For the log and `crate::read_phase`.
fn refresh_hz(monitor: HMONITOR) -> u32 {
    display_mode(monitor).map_or(0, |(_, _, hz)| hz)
}

/// The monitor's current mode: width, height, and refresh rate in Hz (0 if
/// Windows doesn't say). For the log and feedback reports.
pub(super) fn display_mode(monitor: HMONITOR) -> Option<(u32, u32, u32)> {
    let info = monitor_info(monitor)?;
    let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    if !unsafe { EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool() {
        return None;
    }
    // 0 and 1 mean "the hardware default".
    let hz = if mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency } else { 0 };
    Some((mode.dmPelsWidth, mode.dmPelsHeight, hz))
}

/// The size capture of the monitor at `index` (see `monitor`) will have,
/// in pixels, rounded down to even like the encoder's: its current display
/// mode, which is what Windows captures, whatever the DPI scaling. None if
/// Windows doesn't say. Read before capture starts, to size the replay
/// buffer for an automatic maximum bitrate (`Config::max_mbps`).
pub fn monitor_size(index: u32) -> Option<(u32, u32)> {
    let (w, h, _) = display_mode(monitor(index))?;
    let (w, h) = (w & !1, h & !1);
    (w > 0 && h > 0).then_some((w, h))
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo as *mut _) }.as_bool().then_some(info)
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11DeviceContext,
    };

    #[test]
    #[ignore = "captures the screen of the Windows PC it runs on"]
    fn hardware_a_new_capture_hands_over_a_still_screen_at_once() -> Result<()> {
        use std::time::{Duration, Instant};

        let (device, _context) = crate::platform::video::create_device()?;
        for kept in [0, 5, 5, 0] {
            let started = Instant::now();
            let mut capture = Capture::new(&device, monitor(0), kept)?;
            let frame = loop {
                if let Some(frame) = capture.take()? {
                    break frame;
                }
                anyhow::ensure!(started.elapsed() < Duration::from_secs(1), "no frame with {kept} kept");
                std::thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(frame.lendable, kept > 0);
            println!("{kept} kept: first frame after {:?}", started.elapsed());
        }
        Ok(())
    }
    /// Shows a small window that changes colour at every refresh `frames`
    /// times, red and blue in turn, then turns green and stays so. Returns
    /// once it has been green for `hold`.
    fn flash_then_green(frames: u32, hold: std::time::Duration) -> Result<()> {
        use windows::Win32::Graphics::Direct3D11::ID3D11RenderTargetView;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::Graphics::Dxgi::*;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;

        let (device, context) = crate::platform::video::create_device()?;
        unsafe {
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("capture test"),
                WS_POPUP | WS_VISIBLE,
                100, 100, 64, 64,
                None, None, None, None,
            )?;
            let factory: IDXGIFactory2 = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: 64,
                Height: 64,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let chain = factory.CreateSwapChainForHwnd(&device, window, &desc, None, None)?;
            for i in 0..=frames {
                let colour = match i {
                    i if i == frames => [0.0, 1.0, 0.0, 1.0],
                    i if i % 2 == 0 => [1.0, 0.0, 0.0, 1.0],
                    _ => [0.0, 0.0, 1.0, 1.0],
                };
                let target: ID3D11Texture2D = chain.GetBuffer(0)?;
                let mut view: Option<ID3D11RenderTargetView> = None;
                device.CreateRenderTargetView(&target, None, Some(&mut view))?;
                context.ClearRenderTargetView(view.as_ref().context("no view")?, &colour);
                chain.Present(1, DXGI_PRESENT(0)).ok()?;
            }
            std::thread::sleep(hold);
            DestroyWindow(window)?;
        }
        Ok(())
    }

    /// The window of `flash_then_green` is green in this frame.
    fn is_green(device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D) -> Result<bool> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        desc = D3D11_TEXTURE2D_DESC {
            Width: 1,
            Height: 1,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..desc
        };
        unsafe {
            let mut copy = None;
            device.CreateTexture2D(&desc, None, Some(&mut copy))?;
            let copy = copy.context("no texture")?;
            let at = D3D11_BOX { left: 130, top: 130, front: 0, right: 131, bottom: 131, back: 1 };
            context.CopySubresourceRegion(&copy, 0, 0, 0, 0, texture, 0, Some(&at));
            let mut map = Default::default();
            context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let [b, g, r, _] = *(map.pData as *const [u8; 4]);
            context.Unmap(&copy, 0);
            Ok(g > 200 && r < 80 && b < 80)
        }
    }

    #[test]
    #[ignore = "shows a small flashing window on the Windows PC it runs on and captures the screen"]
    fn hardware_a_picture_that_stops_is_captured_with_one_buffer_free() -> Result<()> {
        use std::time::{Duration, Instant};

        let (device, context) = crate::platform::video::create_device()?;
        let mut lost = Vec::new();
        for buffers in [Buffers::Both, Buffers::One] {
            let mut capture = Capture::new(&device, monitor(0), 5)?;
            let mut green = 0;
            const TRIES: u32 = 40;
            for i in 0..TRIES {
                let window = std::thread::spawn(move || flash_then_green(60 + i, Duration::from_millis(300)));
                let (mut last, mut held) = (false, 0);
                let mut next = Instant::now();
                while !window.is_finished() {
                    next += Duration::from_nanos(8_333_333);
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                    match capture.take()? {
                        Some(frame) => {
                            held += u32::from(frame.drain.one_buffer);
                            // The frame after the window closed shows none.
                            let now = is_green(&device, &context, &frame.texture)?;
                            last |= now;
                            capture.leave_free(buffers);
                        }
                        // As `crate::thrift` does.
                        None => capture.leave_free(Buffers::Both),
                    }
                }
                window.join().unwrap()?;
                assert!(buffers == Buffers::Both || held > 10, "one buffer was free for only {held} reads");
                green += u32::from(last);
            }
            println!("{buffers:?}: the last picture was captured in {green} of {TRIES}");
            lost.push(TRIES - green);
        }
        assert_eq!(lost, [0, 0]);
        Ok(())
    }
}
