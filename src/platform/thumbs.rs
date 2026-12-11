//! Clip thumbnails for the overlay gallery: one frame copied to a CPU-readable
//! texture, scaled down and saved as JPEG with WIC.
//!
//! The GPU copy is issued on one tick and read back on a later tick (map
//! with DO_NOT_WAIT), so taking a thumbnail never stalls the video thread
//! waiting for the GPU. The video thread only copies the pixels out and
//! unmaps; scaling and JPEG encoding (tens of ms) run on a short-lived
//! background thread.

use std::path::PathBuf;

use anyhow::{Context, Result};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory, WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    StructuredStorage::IPropertyBag2,
};
use windows::core::HSTRING;

const THUMB_WIDTH: u32 = 480;

#[derive(Default)]
pub struct Thumbnailer {
    pending: Option<(ID3D11Texture2D, PathBuf, u32)>,
}

impl Thumbnailer {
    /// Queue a GPU copy of `source` for a thumbnail at `path`.
    pub fn request(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        path: PathBuf,
    ) {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut staging = None;
        if unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging)) }.is_err() {
            log::warn!("thumbnail: could not create staging texture");
            return;
        }
        let Some(staging) = staging else { return };
        unsafe { context.CopyResource(&staging, source) };
        self.pending = Some((staging, path, 0));
    }

    /// Finish a queued thumbnail once the GPU copy has completed.
    pub fn poll(&mut self, context: &ID3D11DeviceContext) {
        let Some((staging, path, tries)) = self.pending.take() else { return };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let ready = unsafe {
            context.Map(&staging, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped))
        };
        if ready.is_err() {
            // Still copying; try again next tick (give up after ~1 s).
            if tries < 120 {
                self.pending = Some((staging, path, tries + 1));
            }
            return;
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { staging.GetDesc(&mut desc) };
        // Copy the rows out tightly packed and unmap at once: a few ms for
        // a 1440p frame, against the 20-80 ms that scaling and encoding take.
        let (width, height) = (desc.Width, desc.Height);
        let row = width as usize * 4;
        let mut pixels = Vec::with_capacity(row * height as usize);
        unsafe {
            for y in 0..height as usize {
                let src = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize);
                pixels.extend_from_slice(std::slice::from_raw_parts(src, row));
            }
            context.Unmap(&staging, 0);
        }
        drop(staging);
        let spawned = std::thread::Builder::new().name("thumbnail".into()).spawn(move || {
            super::background_thread();
            // WIC needs COM; the thread's own apartment, like the audio thread's.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let result = save_jpeg(&pixels, width, height, row as u32, &path);
            if com {
                unsafe { CoUninitialize() };
            }
            match result {
                Ok(()) => log::info!("thumbnail {}", path.display()),
                Err(e) => log::warn!("thumbnail failed: {e:#}"),
            }
        });
        if let Err(e) = spawned {
            log::warn!("thumbnail failed: starting a thread: {e}");
        }
    }
}

/// Writes the JPEG beside `path` and renames it into place once complete,
/// so the clip list never finds a half-written thumbnail.
fn save_jpeg(bgra: &[u8], width: u32, height: u32, stride: u32, path: &std::path::Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = path.with_extension("jpg.part");
    let written = encode_jpeg(bgra, width, height, stride, &part).and_then(|()| Ok(std::fs::rename(&part, path)?));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// Encodes the frame as a JPEG at `part`. The file is closed on return.
fn encode_jpeg(bgra: &[u8], width: u32, height: u32, stride: u32, part: &std::path::Path) -> Result<()> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = wic.CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat32bppBGRA, stride, bgra)?;
        let out_w = THUMB_WIDTH.min(width);
        let out_h = ((height as u64 * out_w as u64) / width.max(1) as u64).max(1) as u32;
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&bitmap, out_w, out_h, WICBitmapInterpolationModeFant)?;
        // JPEG has no alpha: convert to 24-bit BGR.
        let converter = wic.CreateFormatConverter()?;
        converter.Initialize(
            &scaler,
            &GUID_WICPixelFormat24bppBGR,
            windows::Win32::Graphics::Imaging::WICBitmapDitherTypeNone,
            None,
            0.0,
            windows::Win32::Graphics::Imaging::WICBitmapPaletteTypeCustom,
        )?;

        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(part.as_os_str()), 0x4000_0000 /* GENERIC_WRITE */)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut props: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut props)?;
        let frame = frame.context("no JPEG frame")?;
        frame.Initialize(props.as_ref())?;
        frame.SetSize(out_w, out_h)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&converter, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    Ok(())
}
