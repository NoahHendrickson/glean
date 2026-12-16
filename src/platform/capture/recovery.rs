use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

use super::{Capture, Frame};
use crate::holds::Drain;
use crate::still::Still;
use crate::thrift::Buffers;

/// One request at a time, owned by the video loop. The helper closes its
/// session and pool off the video thread. The frame keeps its texture alive
/// until the video thread has issued the copy.
#[derive(Default)]
pub(in crate::platform) struct Recovery {
    still: Still,
    request: Option<Request>,
}

struct Request {
    answer: Receiver<Frame>,
    cancel: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Recovery {
    /// Called after the main pool's last read for this tick, even on pause:
    /// the picture staged for a resume must be up to date too.
    pub(in crate::platform) fn tick(&mut self, device: &ID3D11Device, capture: &Capture, drain: Drain) -> Option<Frame> {
        if self.still.record(drain, self.request.is_some()) {
            match Request::start(device, capture.monitor) {
                Ok(request) => self.request = Some(request),
                Err(e) => {
                    self.still.finish();
                    log::debug!("couldn't start capture of a still picture: {e}");
                }
            }
            return None;
        }
        let request = self.request.as_ref()?;
        if drain.frames > 0 {
            request.cancel.store(true, Ordering::Relaxed);
        }
        let answer = match request.answer.try_recv() {
            Ok(frame) => Some(frame),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        self.request = None;
        if self.still.finish() && !capture.is_closed() { answer } else { None }
    }

    /// A replacement pool will deliver its own first picture.
    pub(in crate::platform) fn reset(&mut self) {
        self.still = Still::default();
        if let Some(request) = &self.request {
            request.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Recovery {
    fn drop(&mut self) {
        // Only at pipeline shutdown, never on a tick. Let go of the device
        // before a restart, without waiting out the first frame's timeout.
        if let Some(request) = self.request.take() {
            request.cancel.store(true, Ordering::Relaxed);
            let _ = request.thread.join();
        }
    }
}

impl Request {
    fn start(device: &ID3D11Device, monitor: HMONITOR) -> std::io::Result<Self> {
        let (send, answer) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let device = device.clone();
        // HMONITOR is an opaque display handle, valid across threads.
        let handle = monitor.0 as usize;
        let thread = std::thread::Builder::new().name("still".into()).spawn(move || {
            let result = Self::first(&device, HMONITOR(handle as _), &stop);
            drop(device);
            match result {
                Ok(Some(frame)) => {
                    let _ = send.send(frame);
                }
                Ok(None) => {}
                Err(e) => log::debug!("couldn't capture a still picture: {e:#}"),
            }
        })?;
        Ok(Self { answer, cancel, thread })
    }

    fn first(device: &ID3D11Device, monitor: HMONITOR, stop: &AtomicBool) -> Result<Option<Frame>> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }?;
        let result = (|| {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let started = Instant::now();
            // The main session already asked for access and logged the interval.
            let mut capture = Capture::start(device, monitor, 0, || {}, |_, _| {})?;
            // Take the first even if a second frame has arrived too.
            capture.leave_free(Buffers::Check);
            while !stop.load(Ordering::Relaxed) && !capture.is_closed() {
                anyhow::ensure!(started.elapsed() < Duration::from_millis(250), "no first frame in 250 ms");
                if let Some(frame) = capture.take()? {
                    return Ok(Some(frame));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(None)
        })();
        unsafe { RoUninitialize() };
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{monitor, refresh_hz};
    use anyhow::Context;
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11DeviceContext,
        ID3D11Texture2D,
    };

    /// Shows a small window that changes colour at every refresh `frames`
    /// times, red and blue in turn, then turns green and stays so. Returns
    /// after `hold` with the time it asked to present green.
    /// Nothing that stays on top may cover the screen's top left corner.
    fn flash_then_green(frames: u32, hold: Duration) -> Result<Instant> {
        use windows::Win32::Graphics::Direct3D11::ID3D11RenderTargetView;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::Graphics::Dxgi::*;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;

        let (device, context) = crate::platform::video::create_device()?;
        unsafe {
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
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
            let mut stopped = Instant::now();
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
                if i == frames {
                    stopped = Instant::now();
                }
                chain.Present(1, DXGI_PRESENT(0)).ok()?;
            }
            std::thread::sleep(hold);
            DestroyWindow(window)?;
            Ok(stopped)
        }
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
    fn hardware_a_picture_that_stops_is_captured_whatever_is_left_free() -> Result<()> {
        let (device, context) = crate::platform::video::create_device()?;
        let mut lost = Vec::new();
        for buffers in [Buffers::Both, Buffers::One, Buffers::Check] {
            let mut capture = Capture::new(&device, monitor(0), 5)?;
            let mut recovery = Recovery::default();
            let mut green = Vec::new();
            let mut recovered = Vec::new();
            const TRIES: u32 = 40;
            for i in 0..TRIES {
                let window = std::thread::spawn(move || flash_then_green(60 + i, Duration::from_millis(300)));
                let mut first = None;
                let mut held = 0;
                let mut next = Instant::now();
                while !window.is_finished() {
                    next += Duration::from_nanos(8_333_333);
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                    let latest = capture.take()?;
                    let drain = latest.as_ref().map_or(Drain::NONE, |f| f.drain);
                    held += u32::from(drain.one_buffer);
                    capture.leave_free(if latest.is_some() { buffers } else { Buffers::Both });
                    let still = recovery.tick(&device, &capture, drain);
                    if let Some(frame) = &still {
                        assert!(latest.is_none());
                        assert!(!frame.lendable);
                    }
                    if let Some(frame) = latest.or(still)
                        && first.is_none()
                        && is_green(&device, &context, &frame.texture)?
                    {
                        first = Some((Instant::now(), !frame.lendable));
                    }
                }
                let stopped = window.join().unwrap()?;
                assert!(buffers != Buffers::One || held > 10, "one buffer was free for only {held} reads");
                if let Some((seen, helper)) = first {
                    let delay = seen.duration_since(stopped);
                    green.push(delay);
                    if helper {
                        recovered.push(delay);
                    }
                }
            }
            println!("{buffers:?}: the last picture was captured in {} of {TRIES}", green.len());
            lost.push(TRIES as usize - green.len());
            for (what, mut times) in [("all", green), ("from the helper", recovered)] {
                times.sort_unstable();
                if !times.is_empty() {
                    println!(
                        "{} {what}: {:?} to {:?} after green, median {:?}",
                        times.len(), times[0], times.last().unwrap(), times[times.len() / 2]
                    );
                }
            }
        }
        assert_eq!(lost, [0, 0, 0]);
        Ok(())
    }

    /// Force requests while the window is still flashing. Alternate half
    /// seconds with and without a request, counting empty reads at 120 fps.
    #[test]
    #[ignore = "shows a small flashing window on the Windows PC it runs on and captures the screen"]
    fn hardware_a_second_capture_while_the_picture_moves() -> Result<()> {
        let (device, _context) = crate::platform::video::create_device()?;
        let mut capture = Capture::new(&device, monitor(0), 0)?;
        let hz = refresh_hz(monitor(0));
        anyhow::ensure!(hz >= 120, "needs at least 120 Hz");
        let window = std::thread::spawn(move || flash_then_green(22 * hz, Duration::ZERO));
        std::thread::sleep(Duration::from_millis(300));
        let mut next = Instant::now();
        let mut empty = [0; 2];
        let mut late = [0; 2];
        let interval = Duration::from_nanos(8_333_333);
        for block in 0..40 {
            let with = block % 2;
            let mut request = None;
            for tick in 0..60 {
                next += interval;
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                late[with] += usize::from(next.elapsed() > interval);
                empty[with] += usize::from(capture.take()?.is_none());
                capture.leave_free(Buffers::One);
                if with == 1 && tick == 0 {
                    request = Some(Request::start(&device, capture.monitor)?);
                }
            }
            if let Some(request) = request {
                request.answer.try_recv()?;
            }
        }
        let finished = Instant::now();
        assert!(window.join().unwrap()? > finished);
        println!("1200 ticks each, without and with 20 requests: {empty:?} empty, {late:?} late");
        Ok(())
    }
}
