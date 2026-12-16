//! Colours, type ramp and the small geometry type the panel is laid out in.
//!
//! Everything is in DIPs (1/96 inch). The renderer sets the Direct2D target's
//! DPI, so layout code never deals with physical pixels; only mouse input is
//! converted, once, in `ui.rs`.

/// A straight-alpha RGBA colour. Direct2D takes straight alpha for brushes
/// even on a premultiplied target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
    }

    /// White at the given opacity: veils (cards, fields, hairlines) and
    /// secondary text.
    pub const fn white(a: f32) -> Self {
        Self { r: 1.0, g: 1.0, b: 1.0, a }
    }

    pub const fn black(a: f32) -> Self {
        Self { r: 0.0, g: 0.0, b: 0.0, a }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    /// Scales the opacity: how disabled controls are dimmed as a whole.
    pub const fn fade(self, k: f32) -> Self {
        Self { a: self.a * k, ..self }
    }
}

// The palette matches Clipster's stylesheet, with Reverie's blue accent in
// place of its own.

// Surfaces.
/// The panel itself: solid, never translucent.
pub const PANEL: Color = Color::rgb(0x34, 0x34, 0x34);
/// Small floating buttons over thumbnails.
pub const FLOAT: Color = Color::rgb(0x3b, 0x3b, 0x3b);
/// Grouped blocks: chips, segmented controls, fields, toggle tracks.
pub const CARD: Color = Color::white(0.08);
pub const HAIRLINE: Color = Color::white(0.08);
/// `HAIRLINE` composited over `PANEL`, as an opaque RGB triple: the colour
/// Windows 11 draws the window border in.
pub const BORDER_ON_PANEL: (u8, u8, u8) = (0x44, 0x44, 0x44);

// Text.
pub const TEXT: Color = Color::rgb(255, 255, 255);
pub const TEXT_SECONDARY: Color = Color::white(0.65);
pub const TEXT_TERTIARY: Color = Color::white(0.45);

// Raised control faces. Pressed is flat and lighter, never sunken.
pub const FACE: Color = Color::rgb(0x57, 0x57, 0x57);
pub const FACE_HOVER: Color = Color::rgb(0x4d, 0x4d, 0x4d);
pub const FACE_PRESSED: Color = Color::rgb(0x5b, 0x5b, 0x5b);
/// A slider's thumb: white, a little darker under the pointer and darker
/// again while held.
pub const KNOB: Color = Color::rgb(0xff, 0xff, 0xff);
pub const KNOB_HOVER: Color = Color::rgb(0xec, 0xec, 0xec);
pub const KNOB_PRESSED: Color = Color::rgb(0xd8, 0xd8, 0xd8);
/// The 1px dark ring just outside every raised shape (the Figma file's
/// `0 0 1px 1px` shadow at 20%), and the fainter ring its blur leaves
/// outside that.
pub const HALO: Color = Color::black(0.2);
pub const HALO_BLUR: Color = Color::black(0.07);

// The accent: Reverie's brand blue, #195EC5. White text on `ACCENT` is
// 6.1:1. Hover and pressed go darker, not lighter (7.4:1 and 9.0:1 under
// the white label), by the same OKLCH steps as before: 0.047 and 0.092
// in L. The text and focus shades are the accent's hue, 259 degrees, at
// the lightness that reads on the dark panel (0.87 and 0.83 in L), as
// saturated as sRGB allows there.
pub const ACCENT: Color = Color::rgb(0x19, 0x5e, 0xc5);
pub const ACCENT_HOVER: Color = Color::rgb(0x12, 0x51, 0xaf);
pub const ACCENT_PRESSED: Color = Color::rgb(0x0a, 0x45, 0x9a);
/// Links and "changed" states drawn as text: 8.4:1 on `PANEL`.
pub const ACCENT_TEXT: Color = Color::rgb(0xbb, 0xd6, 0xff);
pub const ACCENT_BORDER: Color = Color::white(0.32);
pub const FOCUS: Color = Color::rgb(0xa7, 0xc9, 0xff);

/// Semantic colours, used only for their meaning (recording, warnings,
/// destructive actions), never as decoration.
pub const RED: Color = Color::rgb(0xf2, 0x48, 0x22);
pub const RED_HOVER: Color = Color::rgb(0xf5, 0x5f, 0x3d);
pub const AMBER: Color = Color::rgb(0xf5, 0xb1, 0x3d);
pub const NEUTRAL_DOT: Color = Color::white(0.40);
/// The warning banner above the tabs: solid amber, white text.
pub const NOTICE: Color = Color::rgb(0xc6, 0x8e, 0x2f);

/// Opacity of disabled controls.
pub const DISABLED: f32 = 0.45;

/// The panel's preferred size. Clamped to the monitor in `ui.rs`; layout
/// reads the real client size, so a smaller panel still works (it scrolls).
/// Tall enough for Settings without scrolling in the common state (no
/// warnings, no update on offer):
///
/// ```text
///   128  header (64), tabs and the space around them
/// +  96  4 section headings x (16 + 8)
/// + 520  13 rows x (32 + 8): 3 video (quality, codec, replay buffer),
///        4 audio, 3 hotkeys, 3 screens and sound (overlay, saved
///        notice, chime volume)
/// +  72  3 dividers x 24
/// +   8  below the last row
/// = 824
/// ```
///
/// Rarer states (warnings, a custom length's hint) scroll a little;
/// monitors shorter than this scroll too.
pub const PANEL_WIDTH: f32 = 920.0;
pub const PANEL_HEIGHT: f32 = 824.0;

/// The spacing grid. Most gaps and insets are multiples of this; control
/// internals follow Clipster's exact paddings.
pub const GRID: f32 = 8.0;
pub const PAD: f32 = 3.0 * GRID;
pub const RADIUS: f32 = 6.0;
/// Clip thumbnails.
pub const THUMB_RADIUS: f32 = 10.0;

/// The type ramp: body 13, controls 14, captions 12 and 11, title 18.
/// Every style uses tabular figures, so clocks and sizes don't jitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Font {
    /// 11 regular: card meta lines.
    Small,
    /// 11 medium: durations, badges, key hints inside buttons.
    SmallMedium,
    /// 12 regular: chips, help lines, status.
    Caption,
    /// 12 medium: key chips in hotkey fields.
    CaptionMedium,
    /// 13 regular: labels and body text.
    Body,
    /// 13 medium: card titles, section headings.
    BodyMedium,
    /// 14 regular: buttons, segments, fields, toggles.
    Control,
    /// 14 medium: text links.
    ControlMedium,
    /// 18 semibold: the panel title.
    Title,
}

/// Font weights the panel uses; the embedded font ships exactly these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Medium,
    SemiBold,
}

impl Font {
    pub const ALL: [Font; 9] = [
        Font::Small,
        Font::SmallMedium,
        Font::Caption,
        Font::CaptionMedium,
        Font::Body,
        Font::BodyMedium,
        Font::Control,
        Font::ControlMedium,
        Font::Title,
    ];

    pub fn size(self) -> f32 {
        match self {
            Font::Small | Font::SmallMedium => 11.0,
            Font::Caption | Font::CaptionMedium => 12.0,
            Font::Body | Font::BodyMedium => 13.0,
            Font::Control | Font::ControlMedium => 14.0,
            Font::Title => 18.0,
        }
    }

    pub fn weight(self) -> Weight {
        match self {
            Font::Small | Font::Caption | Font::Body | Font::Control => Weight::Regular,
            Font::SmallMedium | Font::CaptionMedium | Font::BodyMedium | Font::ControlMedium => Weight::Medium,
            Font::Title => Weight::SemiBold,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Leading,
    Center,
    Trailing,
}

impl Align {
    pub const ALL: [Align; 3] = [Align::Leading, Align::Center, Align::Trailing];
}

/// An axis-aligned rectangle in DIPs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.h / 2.0
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Grow (positive) or shrink (negative) on every side.
    pub fn outset(&self, d: f32) -> Self {
        Self { x: self.x - d, y: self.y - d, w: (self.w + 2.0 * d).max(0.0), h: (self.h + 2.0 * d).max(0.0) }
    }

    pub fn offset_y(&self, dy: f32) -> Self {
        Self { y: self.y + dy, ..*self }
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.right() && other.x < self.right() && self.y < other.bottom() && other.y < self.bottom()
    }
}
