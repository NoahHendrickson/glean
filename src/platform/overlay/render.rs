//! Direct2D drawing and DirectWrite text for the panel.
//!
//! The factories and text formats live as long as the overlay. The HWND
//! render target is device-dependent: it is created lazily on the first
//! paint and dropped (with every bitmap made from it) when `EndDraw`
//! reports `D2DERR_RECREATE_TARGET`, which happens after a driver update,
//! a GPU reset or a remote-desktop switch.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BRUSH_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory,
    ID2D1HwndRenderTarget, ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush,
    ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_METRICS,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS, DWRITE_LINE_METRICS,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
    IDWriteFactory, IDWriteFactory5, IDWriteFontCollection, IDWriteFontCollection1, IDWriteTextFormat,
    IDWriteTextLayout, IDWriteTypography,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{BOOL, HSTRING, IUnknown, Interface, w};

use super::shadow::{self, PixelGrid, Shadow};
use super::theme::{Align, Color, Font, HALO, HALO_BLUR, PANEL, Rect, Weight};
use crate::icons::{Icon, Seg};

/// A point, typed as Direct2D wants it (see `ellipse`).
macro_rules! pt {
    ($x:expr, $y:expr) => {
        ellipse($x, $y, 0.0).point
    };
}

/// The panel's typeface, Cinnabar Interface (a modified Geist, OFL; see
/// `third_party/fonts/OFL.txt`), embedded in the binary. Only the weights
/// the panel uses are included.
const EMBEDDED_FAMILY: &str = "Cinnabar Interface";
const EMBEDDED_FONTS: [&[u8]; 3] = [
    include_bytes!("../../../third_party/fonts/CinnabarInterface-Regular.ttf"),
    include_bytes!("../../../third_party/fonts/CinnabarInterface-Medium.ttf"),
    include_bytes!("../../../third_party/fonts/CinnabarInterface-SemiBold.ttf"),
];
/// Used if the embedded font can't be loaded (before Windows 10 1703, or
/// on any failure).
const SYSTEM_FAMILY: &str = "Segoe UI Variable Text";
const SYSTEM_FALLBACK_FAMILY: &str = "Segoe UI";

thread_local! {
    /// The embedded font collection, loaded once per UI thread and kept for
    /// the life of the app: its in-memory loader stays registered with the
    /// shared DirectWrite factory, so reopening the panel costs nothing.
    static EMBEDDED: OnceCell<Option<IDWriteFontCollection>> = const { OnceCell::new() };
}

/// Text formats and measurement. Device-independent, so layout can measure
/// text without a render target.
pub struct Text {
    factory: IDWriteFactory,
    formats: HashMap<(Font, Align), IDWriteTextFormat>,
    /// Tabular figures, applied to every layout so clocks, sizes and
    /// counts keep their width as they change.
    typography: Option<IDWriteTypography>,
    /// How far the middle of a capital sits below the middle of its line,
    /// in ems; text is drawn this much higher (see `cap_drop`).
    cap_drop: f32,
}

impl Text {
    pub fn new() -> Result<Self> {
        let factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.context("creating the DirectWrite factory")?;
        let embedded = EMBEDDED.with(|cell| {
            cell.get_or_init(|| match load_embedded(&factory) {
                Ok(c) => Some(c),
                Err(e) => {
                    log::warn!("overlay: embedded font unavailable, using Segoe UI: {e:#}");
                    None
                }
            })
            .clone()
        });
        let (family, collection) = match embedded {
            Some(c) => (EMBEDDED_FAMILY, Some(c)),
            // DirectWrite silently substitutes a default face for a missing
            // family, so check explicitly: Segoe UI Variable ships with
            // Windows 11 only.
            None if has_family(&factory, SYSTEM_FAMILY) => (SYSTEM_FAMILY, None),
            None => (SYSTEM_FALLBACK_FAMILY, None),
        };
        let family = HSTRING::from(family);
        let mut formats = HashMap::new();
        for font in Font::ALL {
            for align in Align::ALL {
                let format = unsafe {
                    factory.CreateTextFormat(
                        &family,
                        collection.as_ref(),
                        dwrite_weight(font.weight()),
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        font.size(),
                        w!("en-us"),
                    )
                }
                .context("creating a text format")?;
                configure_format(&factory, &format, align);
                formats.insert((font, align), format);
            }
        }
        let typography = unsafe { factory.CreateTypography() }.ok().filter(|t| {
            let feature = DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 };
            unsafe { t.AddFontFeature(feature) }.is_ok()
        });
        let mut text = Self { factory, formats, typography, cap_drop: 0.0 };
        text.cap_drop = text.cap_drop(&family, collection).unwrap_or(0.0);
        Ok(text)
    }

    /// How far the middle of a capital sits below the middle of its line,
    /// in ems. A format centres the line, ascent to descent, in its
    /// rectangle, and DirectWrite takes the embedded font's tall Windows
    /// ascent, so a label would sit about 1 DIP low in its button.
    /// `Target::text` lifts text by this, which centres its capitals. The
    /// weights share their metrics, so one measurement serves every font.
    fn cap_drop(&self, family: &HSTRING, collection: Option<IDWriteFontCollection>) -> Option<f32> {
        let layout = self.layout("H", Font::Body, Align::Leading, 100.0, 100.0)?;
        let (mut line, mut lines) = ([DWRITE_LINE_METRICS::default()], 0u32);
        let mut m = DWRITE_FONT_METRICS::default();
        unsafe {
            layout.GetLineMetrics(Some(&mut line), &mut lines).ok()?;
            let collection = match collection {
                Some(c) => c,
                None => {
                    let mut system = None;
                    self.factory.GetSystemFontCollection(&mut system, false).ok()?;
                    system?
                }
            };
            let (mut index, mut exists) = (0u32, BOOL(0));
            collection.FindFamilyName(family, &mut index, &mut exists).ok()?;
            if !exists.as_bool() {
                return None;
            }
            let weight = dwrite_weight(Font::Body.weight());
            let font = collection
                .GetFontFamily(index)
                .ok()?
                .GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)
                .ok()?;
            font.GetMetrics(&mut m);
        }
        if m.designUnitsPerEm == 0 {
            return None;
        }
        let cap = f32::from(m.capHeight) / f32::from(m.designUnitsPerEm);
        Some((line[0].baseline - line[0].height / 2.0) / Font::Body.size() - cap / 2.0)
    }

    /// A one-line layout of `s` in a `w` x `h` box.
    fn layout(&self, s: &str, font: Font, align: Align, w: f32, h: f32) -> Option<IDWriteTextLayout> {
        let format = self.formats.get(&(font, align))?;
        let wide: Vec<u16> = s.encode_utf16().collect();
        let layout = unsafe { self.factory.CreateTextLayout(&wide, format, w.max(0.0), h.max(0.0)) }.ok()?;
        if let Some(t) = &self.typography {
            let all = DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 };
            unsafe {
                let _ = layout.SetTypography(t, all);
            }
        }
        Some(layout)
    }

    /// Width of a single line of text in DIPs.
    pub fn measure(&self, s: &str, font: Font) -> f32 {
        let Some(layout) = self.layout(s, font, Align::Leading, 10_000.0, 100.0) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        if unsafe { layout.GetMetrics(&mut m) }.is_err() {
            return 0.0;
        }
        m.widthIncludingTrailingWhitespace.ceil()
    }

    /// Width of one line of `s` without its trailing spaces, unrounded: for
    /// wrapping the feedback form's text.
    pub fn line_width(&self, s: &str, font: Font) -> f32 {
        let Some(layout) = self.layout(s, font, Align::Leading, 100_000.0, 100.0) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        if unsafe { layout.GetMetrics(&mut m) }.is_err() {
            return 0.0;
        }
        m.width
    }

    /// The caret's x before each character of `s` on one line and after the
    /// last: one more value than there are characters. Where DirectWrite
    /// doesn't say, `guess` DIPs a character.
    pub fn caret_stops(&self, s: &str, font: Font, guess: f32) -> Vec<f32> {
        let count = s.chars().count();
        let guessed = || (0..=count).map(|i| i as f32 * guess).collect();
        let Some(layout) = self.layout(s, font, Align::Leading, 100_000.0, 100.0) else { return guessed() };
        let at = |unit: u32, trailing: bool| {
            let (mut x, mut y) = (0.0, 0.0);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            unsafe { layout.HitTestTextPosition(unit, trailing, &mut x, &mut y, &mut m) }.ok().map(|_| x)
        };
        let mut out = Vec::with_capacity(count + 1);
        let mut unit = 0u32;
        let mut last = 0u32;
        for c in s.chars() {
            out.push(at(unit, false).unwrap_or(unit as f32 * guess));
            last = unit;
            unit += c.len_utf16() as u32;
        }
        out.push(if count == 0 { 0.0 } else { at(last, true).unwrap_or(unit as f32 * guess) });
        out
    }
}

fn dwrite_weight(w: Weight) -> DWRITE_FONT_WEIGHT {
    match w {
        Weight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
        Weight::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
        Weight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
    }
}

/// Builds a font collection from the TTFs embedded in the binary, through
/// an in-memory font file loader (`IDWriteFactory5`, Windows 10 1703+).
/// Nothing is written to disk or installed.
fn load_embedded(factory: &IDWriteFactory) -> Result<IDWriteFontCollection> {
    unsafe {
        let factory5: IDWriteFactory5 = factory.cast().context("IDWriteFactory5 (needs Windows 10 1703)")?;
        let loader = factory5.CreateInMemoryFontFileLoader().context("CreateInMemoryFontFileLoader")?;
        factory5.RegisterFontFileLoader(&loader).context("RegisterFontFileLoader")?;
        let builder = factory5.CreateFontSetBuilder().context("CreateFontSetBuilder")?;
        for data in EMBEDDED_FONTS {
            // No owner object: the loader keeps its own copy of the bytes.
            let file = loader
                .CreateInMemoryFontFileReference(factory, data.as_ptr().cast(), data.len() as u32, None::<&IUnknown>)
                .context("CreateInMemoryFontFileReference")?;
            builder.AddFontFile(&file).context("AddFontFile")?;
        }
        let set = builder.CreateFontSet().context("CreateFontSet")?;
        let collection: IDWriteFontCollection1 =
            factory5.CreateFontCollectionFromFontSet(&set).context("CreateFontCollectionFromFontSet")?;
        let collection: IDWriteFontCollection = collection.cast()?;
        if !collection_has(&collection, EMBEDDED_FAMILY) {
            bail!("the embedded font has no family named {EMBEDDED_FAMILY:?}");
        }
        Ok(collection)
    }
}

fn collection_has(collection: &IDWriteFontCollection, name: &str) -> bool {
    let (mut index, mut exists) = (0u32, BOOL(0));
    let name = HSTRING::from(name);
    unsafe { collection.FindFamilyName(&name, &mut index, &mut exists) }.is_ok() && exists.as_bool()
}

fn has_family(factory: &IDWriteFactory, name: &str) -> bool {
    let mut collection: Option<IDWriteFontCollection> = None;
    if unsafe { factory.GetSystemFontCollection(&mut collection, false) }.is_err() {
        return false;
    }
    collection.is_some_and(|c| collection_has(&c, name))
}

/// Every format draws one line, its line box centred in its rectangle, and
/// ends in an ellipsis when it doesn't fit. Failures here only cost
/// cosmetics, so they are ignored.
fn configure_format(factory: &IDWriteFactory, format: &IDWriteTextFormat, align: Align) {
    unsafe {
        let _ = format.SetTextAlignment(match align {
            Align::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
        });
        let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        if let Ok(sign) = factory.CreateEllipsisTrimmingSign(format) {
            let trimming =
                DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            let _ = format.SetTrimming(&trimming, &sign);
        }
    }
}

/// What `Renderer::end` asks the caller to do.
pub enum EndResult {
    Ok,
    /// The device was lost; the target and its bitmaps were dropped and the
    /// window should be repainted, which recreates them.
    Recreated,
}

/// The render target and the brushes and shapes everything is drawn with.
pub struct Target {
    /// Everything draws through the base interface, so the same code can
    /// draw into an offscreen bitmap (the screenshot test in `shots.rs`).
    pub rt: ID2D1RenderTarget,
    /// The window's target, for the calls only it has (`Resize`). None
    /// offscreen.
    hwnd_rt: Option<ID2D1HwndRenderTarget>,
    brush: ID2D1SolidColorBrush,
    /// The dark fade at the bottom of a clip thumbnail, positioned per use.
    fade: Option<ID2D1LinearGradientBrush>,
    /// Round caps and joins, for icons.
    round: Option<ID2D1StrokeStyle>,
    /// Each `Icon`'s path, in its 24 x 24 box, indexed by the icon.
    icons: Vec<Option<ID2D1PathGeometry>>,
    /// Shadow images (see `drop_shadow`). Made from this target, so they
    /// go with it on a device loss.
    shadows: RefCell<HashMap<Vec<u32>, ID2D1Bitmap>>,
}

/// Shadow images kept at once; more is a sign of many tooltip sizes, and
/// the cache starts over.
const MAX_SHADOWS: usize = 16;

pub struct Renderer {
    factory: ID2D1Factory,
    pub text: Text,
    target: Option<Target>,
    dpi: f32,
}

impl Renderer {
    pub fn new(dpi: u32) -> Result<Self> {
        let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
            .context("creating the Direct2D factory")?;
        Ok(Self { factory, text: Text::new()?, target: None, dpi: dpi as f32 })
    }

    /// The window moved to a monitor with a different scale.
    pub fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi as f32;
        if let Some(t) = &self.target {
            unsafe { t.rt.SetDpi(self.dpi, self.dpi) };
        }
    }

    /// The client area changed size (in pixels).
    pub fn resize(&mut self, width: u32, height: u32) {
        if let Some(hwnd_rt) = self.target.as_ref().and_then(|t| t.hwnd_rt.as_ref()) {
            let size = D2D_SIZE_U { width, height };
            if unsafe { hwnd_rt.Resize(&size) }.is_err() {
                // Resize failures are rare; recreating at the new size is
                // always valid.
                self.target = None;
            }
        }
    }

    /// Starts a frame, creating the target if needed. Returns None if
    /// there is no target (creation failed; logged), otherwise whether the
    /// target is new, in which case cached device bitmaps (thumbnails) must
    /// be remade.
    pub fn begin(&mut self, hwnd: HWND) -> Option<bool> {
        let mut fresh = false;
        if self.target.is_none() {
            match self.create_target(hwnd) {
                Ok(t) => {
                    self.target = Some(t);
                    fresh = true;
                }
                Err(e) => {
                    log::warn!("overlay: render target: {e:#}");
                    return None;
                }
            }
        }
        self.target.as_ref()?.begin();
        Some(fresh)
    }

    /// The target, between `begin` and `end`.
    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    pub fn end(&mut self) -> EndResult {
        let Some(t) = &self.target else { return EndResult::Ok };
        match unsafe { t.rt.EndDraw(None, None) } {
            Ok(()) => EndResult::Ok,
            Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                self.target = None;
                EndResult::Recreated
            }
            Err(e) => {
                log::warn!("overlay: EndDraw: {e}");
                EndResult::Ok
            }
        }
    }

    fn create_target(&self, hwnd: HWND) -> Result<Target> {
        let mut rc = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rc) }?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            // The panel is opaque: alpha is ignored.
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: self.dpi,
            dpiY: self.dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: (rc.right - rc.left).max(1) as u32,
                height: (rc.bottom - rc.top).max(1) as u32,
            },
            // Never wait for vblank: this runs on the tray's UI thread.
            presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
        };
        let hwnd_rt = unsafe { self.factory.CreateHwndRenderTarget(&props, &hwnd_props) }
            .context("CreateHwndRenderTarget")?;
        Target::new(&self.factory, hwnd_rt.cast()?, Some(hwnd_rt))
    }

    /// A software target drawing into a new `width` x `height` pixel WIC
    /// bitmap at this renderer's DPI, for the screenshot test. No window
    /// and no GPU.
    #[cfg(test)]
    pub fn offscreen(
        &self,
        wic: &windows::Win32::Graphics::Imaging::IWICImagingFactory,
        width: u32,
        height: u32,
    ) -> Result<(Target, windows::Win32::Graphics::Imaging::IWICBitmap)> {
        use windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE;
        use windows::Win32::Graphics::Imaging::{GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad};
        let bitmap = unsafe { wic.CreateBitmap(width, height, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad) }?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: self.dpi,
            dpiY: self.dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = unsafe { self.factory.CreateWicBitmapRenderTarget(&bitmap, &props) }?;
        Ok((Target::new(&self.factory, rt, None)?, bitmap))
    }
}

/// Black at 88% at the start point, 60% at 55%, clear at the end point
/// (Clipster's `.vinfo` gradient). Interpolated in sRGB, like CSS.
fn fade_brush(rt: &ID2D1RenderTarget) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let stop = |position: f32, a: f32| D2D1_GRADIENT_STOP { position, color: color(Color::black(a)) };
    let stops = [stop(0.0, 0.88), stop(0.55, 0.6), stop(1.0, 0.0)];
    unsafe {
        let collection = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: pt!(0.0, 1.0), endPoint: pt!(0.0, 0.0) };
        rt.CreateLinearGradientBrush(&props, None, &collection)
    }
}

fn round_stroke(factory: &ID2D1Factory) -> windows::core::Result<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    unsafe { factory.CreateStrokeStyle(&props, None) }
}

/// A path from `crate::icons`, in its 24 x 24 box: hollow figures for a
/// stroked icon, filled ones for a filled icon.
fn path_geometry(factory: &ID2D1Factory, segs: &[Seg], filled: bool) -> windows::core::Result<ID2D1PathGeometry> {
    let begin = if filled { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW };
    unsafe {
        let geometry = factory.CreatePathGeometry()?;
        let sink = geometry.Open()?;
        let mut open = false;
        for seg in segs {
            match *seg {
                Seg::Move(x, y) => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    sink.BeginFigure(pt!(x, y), begin);
                    open = true;
                }
                Seg::Line(x, y) => sink.AddLine(pt!(x, y)),
                Seg::Cubic([x1, y1], [x2, y2], [x, y]) => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: pt!(x1, y1),
                    point2: pt!(x2, y2),
                    point3: pt!(x, y),
                }),
                Seg::Quad([x1, y1], [x, y]) => {
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: pt!(x1, y1), point2: pt!(x, y) })
                }
                Seg::Close => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        open = false;
                    }
                }
            }
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(geometry)
    }
}

fn color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.r, g: c.g, b: c.b, a: c.a }
}

fn rect_f(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

fn rounded(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    let radius = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    D2D1_ROUNDED_RECT { rect: rect_f(r), radiusX: radius, radiusY: radius }
}

/// An ellipse centred at (x, y). Also how this module builds points: the
/// `windows` crate types points as `windows_numerics::Vector2`, which is
/// only nameable with an extra feature, but it can be reached through this
/// struct's `point` field.
fn ellipse(x: f32, y: f32, r: f32) -> D2D1_ELLIPSE {
    let mut e = D2D1_ELLIPSE { radiusX: r, radiusY: r, ..Default::default() };
    e.point.x = x;
    e.point.y = y;
    e
}

impl Target {
    fn new(factory: &ID2D1Factory, rt: ID2D1RenderTarget, hwnd_rt: Option<ID2D1HwndRenderTarget>) -> Result<Self> {
        let brush = unsafe { rt.CreateSolidColorBrush(&color(Color::white(1.0)), None) }
            .context("CreateSolidColorBrush")?;
        // The rest is decoration: the panel still works without it.
        let fade = fade_brush(&rt).map_err(|e| log::debug!("overlay: fade brush: {e}")).ok();
        let round = round_stroke(factory).map_err(|e| log::debug!("overlay: stroke style: {e}")).ok();
        let icons = Icon::ALL
            .iter()
            .map(|&icon| {
                path_geometry(factory, &icon.segments(), icon.filled())
                    .map_err(|e| log::debug!("overlay: {icon:?} icon: {e}"))
                    .ok()
            })
            .collect();
        Ok(Target { rt, hwnd_rt, brush, fade, round, icons, shadows: RefCell::default() })
    }

    /// Starts a frame: the panel colour everywhere.
    pub fn begin(&self) {
        unsafe {
            self.rt.BeginDraw();
            // Grayscale rather than ClearType: no colour fringes on the
            // dark panel, and text over thumbnails and fills looks the same.
            self.rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            self.rt.Clear(Some(&color(PANEL)));
        }
    }
}

/// Drawing primitives, valid between `Renderer::begin` and `Renderer::end`.
impl Target {
    fn brush(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color(c)) };
        &self.brush
    }

    pub fn fill(&self, r: Rect, c: Color) {
        unsafe { self.rt.FillRectangle(&rect_f(r), self.brush(c)) };
    }

    pub fn fill_round(&self, r: Rect, radius: f32, c: Color) {
        unsafe { self.rt.FillRoundedRectangle(&rounded(r, radius), self.brush(c)) };
    }

    /// A stroke centred on the edge of `r`.
    pub fn stroke_round(&self, r: Rect, radius: f32, width: f32, c: Color) {
        unsafe { self.rt.DrawRoundedRectangle(&rounded(r, radius), self.brush(c), width, None) };
    }

    pub fn circle(&self, x: f32, y: f32, r: f32, c: Color) {
        unsafe { self.rt.FillEllipse(&ellipse(x, y, r), self.brush(c)) };
    }

    /// An icon stroke: a line with round ends.
    pub fn icon_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        unsafe { self.rt.DrawLine(pt!(x0, y0), pt!(x1, y1), self.brush(c), width, self.round.as_ref()) };
    }

    /// The dark ring just outside a raised shape: the Figma file's
    /// `0 0 1px 1px rgba(0,0,0,.2)` shadow, its blur as a fainter second
    /// ring.
    pub fn halo(&self, r: Rect, radius: f32) {
        self.stroke_round(r.outset(0.5), radius + 0.5, 1.0, HALO);
        self.stroke_round(r.outset(1.5), radius + 1.5, 1.0, HALO_BLUR);
    }

    /// A 1px border just inside the edge of `r`.
    pub fn border(&self, r: Rect, radius: f32, c: Color) {
        self.stroke_round(r.outset(-0.5), (radius - 0.5).max(0.0), 1.0, c);
    }

    /// The dark fade over the bottom `height` DIPs of `r`, clipped to its
    /// rounded corners.
    pub fn bottom_fade(&self, r: Rect, radius: f32, height: f32) {
        let Some(brush) = &self.fade else {
            // Without the gradient, a flat scrim keeps the text readable.
            let strip = Rect { y: r.bottom() - height, h: height, ..r };
            self.fill_round(strip, radius, Color::black(0.7));
            return;
        };
        unsafe {
            brush.SetStartPoint(pt!(r.x, r.bottom()));
            brush.SetEndPoint(pt!(r.x, r.bottom() - height));
            self.rt.FillRoundedRectangle(&rounded(r, radius), brush);
        }
    }

    /// An icon, `size` DIPs square, with its top-left at (x, y), stroked
    /// `stroke` units wide in its box (`Icon::view_box`), or filled
    /// (`Icon::filled`).
    pub fn icon(&self, icon: Icon, x: f32, y: f32, size: f32, stroke: f32, c: Color) {
        self.icon_in(icon, Rect::new(x, y, size, size), stroke, c);
    }

    /// An icon as big as fits in `r`, centred in it: a square icon in a
    /// square, a wide one (the logo) at the full width of a square. Stroked
    /// `stroke` units wide in its box (`Icon::view_box`), or filled
    /// (`Icon::filled`). The stroke scales with the box, so a stroked icon
    /// whose box isn't 24 x 24 would look heavier or lighter than the others
    /// at `Kind::Glyph`'s fixed 2.0 (today only filled icons have another
    /// box).
    pub fn icon_in(&self, icon: Icon, r: Rect, stroke: f32, c: Color) {
        let Some(Some(geometry)) = self.icons.get(icon as usize) else { return };
        // Scale the path's box; the stroke scales with it, as in the SVG. The matrix is reached through a brush-properties struct
        // for the same reason `ellipse` builds points.
        let [w, h] = icon.view_box();
        let k = (r.w / w).min(r.h / h);
        let mut m = D2D1_BRUSH_PROPERTIES::default();
        m.transform.m11 = k;
        m.transform.m22 = k;
        m.transform.m31 = r.x + (r.w - w * k) / 2.0;
        m.transform.m32 = r.y + (r.h - h * k) / 2.0;
        let mut identity = m.transform;
        (identity.m11, identity.m22, identity.m31, identity.m32) = (1.0, 1.0, 0.0, 0.0);
        unsafe {
            self.rt.SetTransform(&m.transform);
            if icon.filled() {
                self.rt.FillGeometry(geometry, self.brush(c), None);
            } else {
                self.rt.DrawGeometry(geometry, self.brush(c), stroke, self.round.as_ref());
            }
            self.rt.SetTransform(&identity);
        }
    }

    pub fn text(&self, text: &Text, s: &str, r: Rect, font: Font, align: Align, c: Color) {
        self.draw_text(text, s, r, font, align, c, false);
    }

    /// Text with an underline, for hovered links.
    pub fn underlined(&self, text: &Text, s: &str, r: Rect, font: Font, align: Align, c: Color) {
        self.draw_text(text, s, r, font, align, c, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(&self, text: &Text, s: &str, r: Rect, font: Font, align: Align, c: Color, underline: bool) {
        if s.is_empty() || r.w <= 0.0 {
            return;
        }
        let Some(layout) = text.layout(s, font, align, r.w, r.h) else { return };
        if underline {
            let all = DWRITE_TEXT_RANGE { startPosition: 0, length: s.encode_utf16().count() as u32 };
            unsafe {
                let _ = layout.SetUnderline(true, all);
            }
        }
        let y = r.y - text.cap_drop * font.size();
        unsafe { self.rt.DrawTextLayout(pt!(r.x, y), &layout, self.brush(c), D2D1_DRAW_TEXT_OPTIONS_CLIP) };
    }

    /// Draws `bitmap` to cover `r` (cropping to keep its aspect ratio),
    /// with rounded corners. A bitmap brush is used because it clips to the
    /// rounded shape without needing a layer.
    pub fn image_round(&self, bitmap: &ID2D1Bitmap, r: Rect, radius: f32) {
        let size = unsafe { bitmap.GetSize() };
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let scale = (r.w / size.width).max(r.h / size.height);
        let dx = r.x + (r.w - size.width * scale) / 2.0;
        let dy = r.y + (r.h - size.height * scale) / 2.0;
        let bitmap_props = D2D1_BITMAP_BRUSH_PROPERTIES {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        };
        let mut brush_props = D2D1_BRUSH_PROPERTIES { opacity: 1.0, ..Default::default() };
        brush_props.transform.m11 = scale;
        brush_props.transform.m22 = scale;
        brush_props.transform.m31 = dx;
        brush_props.transform.m32 = dy;
        if let Ok(brush) = unsafe { self.rt.CreateBitmapBrush(bitmap, Some(&bitmap_props), Some(&brush_props)) } {
            unsafe { self.rt.FillRoundedRectangle(&rounded(r, radius), &brush) };
        }
    }

    /// Draws `shadows` under the rounded rectangle `r`. No blur effect: the
    /// blurred shape is worked out per device pixel (`shadow::alpha`) into
    /// an image that is cached, so a list's shadow is computed once when it
    /// opens and then costs one bitmap draw per frame. The image covers
    /// whole device pixels, so it is drawn without resampling.
    pub fn drop_shadow(&self, r: Rect, radius: f32, shadows: &[Shadow]) {
        let (mut dpi, mut dpi_y) = (0.0, 0.0);
        unsafe { self.rt.GetDpi(&mut dpi, &mut dpi_y) };
        let scale = dpi / 96.0;
        let area = r.outset(shadow::reach(shadows));
        if !scale.is_finite() || scale <= 0.0 || area.w <= 0.0 || area.h <= 0.0 {
            return;
        }
        let (x0, y0) = ((area.x * scale).floor(), (area.y * scale).floor());
        let (x1, y1) = ((area.right() * scale).ceil(), (area.bottom() * scale).ceil());
        let grid = PixelGrid { w: (x1 - x0) as u32, h: (y1 - y0) as u32, x: x0 / scale, y: y0 / scale, px: 1.0 / scale };
        // Everything the image depends on but the position: a tooltip's
        // anchor scrolls with the Settings tab, and the same image is drawn
        // where it is now. What the position changes is where the area
        // falls within a pixel, kept to a 64th of one: far below anything
        // visible.
        let offset = |v: f32| ((v * scale).rem_euclid(1.0) * 64.0).round() as u32;
        let mut key = vec![r.w.to_bits(), r.h.to_bits(), radius.to_bits()];
        key.extend(shadows.iter().flat_map(|s| [s.dy.to_bits(), s.blur.to_bits(), s.alpha.to_bits()]));
        key.extend([dpi.to_bits(), offset(area.x), offset(area.y)]);
        let mut cache = self.shadows.borrow_mut();
        if !cache.contains_key(&key) {
            let alpha = shadow::alpha(r, radius, shadows, &grid);
            // Premultiplied black: only the alpha byte is set.
            let pixels: Vec<u8> = alpha.iter().flat_map(|&a| [0, 0, 0, a]).collect();
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: dpi,
                dpiY: dpi,
            };
            let size = D2D_SIZE_U { width: grid.w, height: grid.h };
            let Ok(bitmap) = (unsafe { self.rt.CreateBitmap(size, Some(pixels.as_ptr().cast()), 4 * grid.w, &props) })
            else {
                return;
            };
            if cache.len() >= MAX_SHADOWS {
                cache.clear();
            }
            cache.insert(key.clone(), bitmap);
        }
        let Some(bitmap) = cache.get(&key) else { return };
        let dest = rect_f(Rect::new(grid.x, grid.y, grid.w as f32 * grid.px, grid.h as f32 * grid.px));
        unsafe {
            self.rt.DrawBitmap(bitmap, Some(&dest), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
        }
    }

    pub fn push_clip(&self, r: Rect) {
        unsafe { self.rt.PushAxisAlignedClip(&rect_f(r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }

    pub fn pop_clip(&self) {
        unsafe { self.rt.PopAxisAlignedClip() };
    }
}
