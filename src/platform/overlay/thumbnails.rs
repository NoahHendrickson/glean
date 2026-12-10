//! Clip thumbnails: JPEGs decoded with WIC and cached by path.
//!
//! Decoding is done in full into memory (`WICBitmapCacheOnLoad`) so the
//! decoder, and with it the file handle, is released straight away;
//! otherwise deleting a clip could fail because the overlay still has its
//! thumbnail open. The decoded pixels outlive the render target, and only
//! the cheap upload to a Direct2D bitmap is redone after a device loss.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICBitmapSource, IWICImagingFactory,
    IWICPalette, WICBitmapCacheOnLoad, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{HSTRING, Interface};

/// Thumbnails are scaled down to this width on decode. Cards are about
/// 200 DIPs wide, so this stays sharp up to roughly 300% scale while
/// keeping twelve thumbnails to a few megabytes.
const MAX_WIDTH: u32 = 640;

/// How many thumbnails may be decoded per paint, so opening the panel with
/// a dozen new clips never stalls the UI thread for long. The rest load on
/// the following paints.
const DECODES_PER_PAINT: usize = 3;

/// A missing thumbnail is retried after this long; the clip writer may
/// still be producing it.
const RETRY_AFTER: Duration = Duration::from_secs(2);

enum Entry {
    Loaded { pixels: IWICBitmap, bitmap: Option<ID2D1Bitmap> },
    Failed { at: Instant },
}

pub struct Thumbnails {
    wic: IWICImagingFactory,
    entries: HashMap<PathBuf, Entry>,
    decodes_left: usize,
    /// Set when a paint ran out of decode budget, so the caller repaints.
    pub pending: bool,
}

impl Thumbnails {
    /// Needs COM on this thread (see `ui::ensure_com`).
    pub fn new() -> Result<Self> {
        let wic: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .context("creating the WIC imaging factory")?;
        Ok(Self { wic, entries: HashMap::new(), decodes_left: DECODES_PER_PAINT, pending: false })
    }

    /// Call at the start of every paint.
    pub fn begin_frame(&mut self) {
        self.decodes_left = DECODES_PER_PAINT;
        self.pending = false;
    }

    /// The render target was recreated: bitmaps from the old one are invalid.
    pub fn drop_device_bitmaps(&mut self) {
        for entry in self.entries.values_mut() {
            if let Entry::Loaded { bitmap, .. } = entry {
                *bitmap = None;
            }
        }
    }

    /// Forget thumbnails for clips no longer shown.
    pub fn retain<'a>(&mut self, keep: impl Iterator<Item = &'a Path>) {
        let keep: Vec<&Path> = keep.collect();
        self.entries.retain(|p, _| keep.contains(&p.as_path()));
    }

    /// The Direct2D bitmap for `path`, decoding it if needed and allowed by
    /// this frame's budget. None means "draw the placeholder".
    pub fn get(&mut self, rt: &ID2D1RenderTarget, path: &Path) -> Option<ID2D1Bitmap> {
        let retry = match self.entries.get(path) {
            None => true,
            Some(Entry::Failed { at }) => at.elapsed() >= RETRY_AFTER,
            Some(Entry::Loaded { .. }) => false,
        };
        if retry {
            if self.decodes_left == 0 {
                self.pending = true;
                return None;
            }
            self.decodes_left -= 1;
            let entry = match self.decode(path) {
                Ok(pixels) => Entry::Loaded { pixels, bitmap: None },
                Err(e) => {
                    log::debug!("overlay: thumbnail {}: {e:#}", path.display());
                    Entry::Failed { at: Instant::now() }
                }
            };
            self.entries.insert(path.to_path_buf(), entry);
        }
        match self.entries.get_mut(path)? {
            Entry::Loaded { pixels, bitmap } => {
                if bitmap.is_none() {
                    *bitmap = unsafe { rt.CreateBitmapFromWicBitmap(&*pixels, None) }.ok();
                }
                bitmap.clone()
            }
            Entry::Failed { .. } => None,
        }
    }

    fn decode(&self, path: &Path) -> Result<IWICBitmap> {
        unsafe {
            let name = HSTRING::from(path.as_os_str());
            let decoder = self.wic.CreateDecoderFromFilename(&name, None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
            let frame = decoder.GetFrame(0)?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h)?;
            anyhow::ensure!(w > 0 && h > 0, "empty image");
            let mut source: IWICBitmapSource = frame.cast()?;
            if w > MAX_WIDTH {
                let scaled_h = ((h as u64 * MAX_WIDTH as u64) / w as u64).max(1) as u32;
                let scaler = self.wic.CreateBitmapScaler()?;
                scaler.Initialize(&source, MAX_WIDTH, scaled_h, WICBitmapInterpolationModeFant)?;
                source = scaler.cast()?;
            }
            let converter = self.wic.CreateFormatConverter()?;
            converter.Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )?;
            Ok(self.wic.CreateBitmapFromSource(&converter, WICBitmapCacheOnLoad)?)
        }
    }
}
