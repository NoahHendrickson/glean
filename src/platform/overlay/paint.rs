//! Painting the panel with Direct2D: `Panel::paint` draws the items that
//! `Panel::build` (`crate::overlay::view`) laid out, resolving hover,
//! pressed and focus states from the panel at paint time. Text was measured
//! during layout and the widths are stored in the items, so painting never
//! has to measure. The feedback form's text box paints itself
//! (`textbox_paint`).

use super::render::{Target, Text};
use super::thumbnails::Thumbnails;
use crate::overlay::panel::{Id, Panel};
use crate::overlay::shadow::{LIST_SHADOW, TOOLTIP_SHADOW};
use crate::overlay::theme::*;
use crate::overlay::view::*;

impl Panel {
    pub fn paint(&self, t: &Target, text: &Text, thumbs: &mut Thumbnails) {
        let (w, h) = self.size;
        // The background is the render target's clear colour.
        let mut clip: Option<Rect> = None;
        for item in &self.items {
            if item.clip != clip {
                if clip.is_some() {
                    t.pop_clip();
                }
                if let Some(c) = item.clip {
                    t.push_clip(c);
                }
                clip = item.clip;
            }
            if item.clip.is_some_and(|c| !c.intersects(&item.rect)) {
                continue;
            }
            let interactive = item.enabled && item.id.is_some();
            let state = State {
                hover: interactive && self.hover == item.id,
                pressed: interactive && self.hover == item.id && self.pressed == item.id,
                focus: interactive && self.focus_visible && self.focus == item.id,
                enabled: item.enabled,
            };
            self.paint_item(t, text, thumbs, item, state);
            // The text box shows focus with its own border.
            if state.focus && !matches!(item.kind, Kind::TextBox { .. }) {
                // A 1px ring with a 1px gap, like `outline: 1px;
                // outline-offset: 1px`: the stroke is centred 1.5 out.
                let (shape, radius) = match item.kind {
                    Kind::Card { .. } => (item.rect, THUMB_RADIUS),
                    _ => (item.rect, RADIUS),
                };
                t.stroke_round(shape.outset(1.5), radius + 1.5, 1.0, FOCUS);
            }
        }
        if clip.is_some() {
            t.pop_clip();
        }
        // The panel's hairline border (Windows 11 draws its own on top,
        // following the rounded corners).
        t.border(Rect::new(0.0, 0.0, w, h), 0.0, HAIRLINE);
    }

    /// Whether a card's hover buttons are showing.
    fn card_active(&self, index: usize) -> bool {
        let by_pointer = self.hover.and_then(Id::card) == Some(index);
        let by_keyboard = self.focus_visible && self.focus.and_then(Id::card) == Some(index);
        let confirming = self
            .confirm_delete
            .as_ref()
            .is_some_and(|(p, _)| self.model.clips.get(index).is_some_and(|c| c.path == *p));
        by_pointer || by_keyboard || confirming
    }

    fn paint_item(&self, t: &Target, text: &Text, thumbs: &mut Thumbnails, item: &Item, s: State) {
        let r = item.rect;
        match &item.kind {
            Kind::Fill { color, radius } => {
                if *radius > 0.0 {
                    t.fill_round(r, *radius, *color);
                } else {
                    t.fill(r, *color);
                }
            }
            Kind::Label { text: s, font, align, color } => t.text(text, s, r, *font, *align, *color),
            Kind::Glyph { icon, color } => t.icon_in(*icon, r, 2.0, *color),
            Kind::Notice { lines } => {
                t.fill_round(r, RADIUS, NOTICE);
                t.border(r, RADIUS, ACCENT_BORDER);
                for (i, line) in lines.iter().enumerate() {
                    let lr = Rect::new(r.x + 12.0, r.y + 7.0 + LINE_H * i as f32, r.w - 24.0, LINE_H);
                    t.text(text, line, lr, Font::Caption, Align::Leading, TEXT);
                }
            }
            Kind::Chip { dot, icon, parts } => {
                t.fill_round(r, RADIUS, CARD);
                let mut x = r.x + if dot.is_some() { GRID } else { 10.0 };
                if let Some(c) = dot {
                    t.circle(x + DOT / 2.0, r.center_y(), DOT / 2.0, *c);
                    x += DOT + CHIP_GAP;
                }
                if let Some(icon) = icon {
                    t.icon(*icon, x, r.center_y() - ICON / 2.0, ICON, 2.0, TEXT);
                    x += ICON + CHIP_GAP;
                }
                for (s, c, w) in parts {
                    t.text(text, s, Rect { x, w: w + 1.0, ..r }, Font::Caption, Align::Leading, *c);
                    x += w + CHIP_GAP;
                }
            }
            Kind::ReadOnly { text: value } => {
                let k = 0.4;
                raised(t, r, RADIUS, FACE.fade(k), HAIRLINE.fade(k), k);
                let inner = Rect { x: r.x + BUTTON_INSET, w: (r.w - 2.0 * BUTTON_INSET).max(0.0), ..r };
                t.text(text, value, inner, Font::Control, Align::Leading, TEXT.fade(k));
            }
            Kind::Tooltip { lines } => paint_tooltip(t, text, r, lines, TEXT_SECONDARY),
            // Read now, like the row's highlight: see `MenuRow`.
            Kind::MenuTip { row, lines } => {
                if self.dropdown.is_some_and(|d| d.highlight == *row) {
                    paint_tooltip(t, text, r, lines, TEXT);
                }
            }
            Kind::Button { label, label_w, hint, style, dot, icon } => {
                paint_button(t, text, r, s, *style, label, *label_w, hint.as_ref(), *dot, *icon);
            }
            Kind::IconButton { icon, face: icon_face } => {
                let k = if s.enabled { 1.0 } else { DISABLED };
                let fg = match icon_face {
                    IconFace::Raised => {
                        raised(t, r, RADIUS, face(s).fade(k), HAIRLINE.fade(k), k);
                        TEXT
                    }
                    IconFace::Accent => {
                        raised(t, r, RADIUS, accent_face(s).fade(k), ACCENT_BORDER.fade(k), k);
                        TEXT
                    }
                    IconFace::Bare => {
                        if s.pressed {
                            t.fill_round(r, RADIUS, Color::white(0.12));
                        } else if s.hover {
                            t.fill_round(r, RADIUS, Color::white(0.08));
                        }
                        if s.hover { TEXT } else { TEXT_SECONDARY }
                    }
                };
                paint_icon(t, *icon, r, fg.fade(k));
            }
            Kind::Segment { label, selected } => {
                let fg = if *selected {
                    raised(t, r, RADIUS, FACE, HAIRLINE, 1.0);
                    TEXT
                } else if s.pressed {
                    t.fill_round(r, RADIUS, Color::white(0.04));
                    TEXT
                } else if s.hover {
                    TEXT
                } else {
                    TEXT_SECONDARY
                };
                t.text(text, label, r, Font::Control, Align::Center, fg);
            }
            Kind::Field { text: value, text_w, placeholder, active } => {
                field_well(t, r, s.hover && !*active);
                if *active {
                    focus_border(t, r);
                }
                let fg = if *placeholder { TEXT_TERTIARY } else { TEXT };
                let inner = Rect { x: r.x + BUTTON_INSET, w: r.w - 2.0 * BUTTON_INSET, ..r };
                t.text(text, value, inner, Font::Control, Align::Leading, fg);
                if *active {
                    let x = (inner.x + text_w + 1.0).min(inner.right());
                    t.fill(Rect::new(x, r.center_y() - 8.0, 1.0, 16.0), TEXT);
                }
            }
            Kind::Hotkey { keys, plus_w, active } => {
                field_well(t, r, s.hover && !*active);
                // 1px border plus 8 padding.
                let mut x = r.x + 9.0;
                if *active {
                    focus_border(t, r);
                    t.text(text, "Press keys", Rect { x, w: r.right() - 9.0 - x, ..r }, Font::Body, Align::Leading, ACCENT_TEXT);
                    return;
                }
                for (i, (key, kw)) in keys.iter().enumerate() {
                    if i > 0 {
                        x += 4.0;
                        t.text(text, "+", Rect { x, w: plus_w + 1.0, ..r }, Font::Body, Align::Leading, TEXT_TERTIARY);
                        x += plus_w + 4.0;
                    }
                    let chip = Rect::new(x, r.center_y() - KEY_H / 2.0, kw + 2.0 * KEY_INSET, KEY_H);
                    raised(t, chip, 4.0, FACE, HAIRLINE, 1.0);
                    t.text(text, key, chip, Font::CaptionMedium, Align::Center, TEXT);
                    x = chip.right();
                }
            }
            Kind::Card { index, title, meta, duration, thumb, badge_w } => {
                t.halo(r, THUMB_RADIUS);
                let bitmap = thumb.as_ref().and_then(|p| thumbs.get(&t.rt, p));
                match bitmap {
                    Some(bmp) => t.image_round(&bmp, r, THUMB_RADIUS),
                    None => {
                        t.fill_round(r, THUMB_RADIUS, Color::white(0.05));
                        let upper = Rect { h: r.h - CARD_FADE_H + 16.0, ..r };
                        t.text(text, "No preview", upper, Font::Caption, Align::Center, TEXT_TERTIARY);
                    }
                }
                t.bottom_fade(r, THUMB_RADIUS, CARD_FADE_H);

                // Title and meta, with the duration level with the meta
                // line's bottom at the right.
                let dur_w = duration.as_ref().map_or(0.0, |(_, w)| *w + 10.0);
                let text_w = (r.w - 2.0 * CARD_TEXT_X - dur_w).max(0.0);
                let meta_r = Rect::new(r.x + CARD_TEXT_X, r.bottom() - CARD_TEXT_BOTTOM - 15.0, text_w, 15.0);
                let title_r = Rect { y: meta_r.y - 16.0, h: 16.0, ..meta_r };
                t.text(text, title, title_r, Font::BodyMedium, Align::Leading, TEXT);
                t.text(text, meta, meta_r, Font::Small, Align::Leading, TEXT_SECONDARY);
                if let Some((d, w)) = duration {
                    let dr = Rect::new(r.right() - CARD_TEXT_X - w - 1.0, r.bottom() - CARD_TEXT_BOTTOM - 16.0, w + 1.0, 16.0);
                    t.text(text, d, dr, Font::SmallMedium, Align::Trailing, TEXT);
                }

                if let Some(bw) = badge_w {
                    let badge = Rect::new(r.x + CARD_OVERLAY_INSET, r.y + CARD_OVERLAY_INSET, 7.0 + 6.0 + 5.0 + bw + 7.0, 22.0);
                    t.fill_round(badge, 5.0, Color::black(0.6));
                    t.circle(badge.x + 7.0 + 3.0, badge.center_y(), 3.0, RED);
                    let lr = Rect { x: badge.x + 7.0 + 6.0 + 5.0, w: bw + 1.0, ..badge };
                    t.text(text, "Recording", lr, Font::SmallMedium, Align::Leading, TEXT);
                }

                // The inner ring: a hairline, or 2px and lighter on hover.
                if s.hover || s.pressed || self.card_active(*index) {
                    let a = if s.pressed { 0.5 } else { 0.35 };
                    t.stroke_round(r.outset(-1.0), THUMB_RADIUS - 1.0, 2.0, Color::white(a));
                } else {
                    t.border(r, THUMB_RADIUS, HAIRLINE);
                }
            }
            Kind::Slider { value, dragging } => {
                let k = if s.enabled { 1.0 } else { DISABLED };
                let (x0, x1) = slider_track(r);
                let track = Rect::new(x0, r.center_y() - SLIDER_TRACK_H / 2.0, x1 - x0, SLIDER_TRACK_H);
                let x = slider_x(r, *value);
                t.fill_round(track, SLIDER_TRACK_H / 2.0, Color::white(0.12).fade(k));
                if *value > 0 {
                    t.fill_round(Rect { w: x - x0, ..track }, SLIDER_TRACK_H / 2.0, ACCENT.fade(k));
                }
                let thumb = Rect::new(x - SLIDER_THUMB / 2.0, r.center_y() - SLIDER_THUMB / 2.0, SLIDER_THUMB, SLIDER_THUMB);
                let fill = if *dragging || s.pressed {
                    KNOB_PRESSED
                } else if s.hover {
                    KNOB_HOVER
                } else {
                    KNOB
                };
                raised(t, thumb, SLIDER_THUMB / 2.0, fill.fade(k), HAIRLINE.fade(k), k);
            }
            Kind::Dropdown { label, detail, open, warn } => {
                let bg = if *open { FACE_PRESSED } else { face(s) };
                raised(t, r, RADIUS, bg, HAIRLINE, 1.0);
                if *warn && !s.focus {
                    // Like the focus ring: 1px with a 1px gap.
                    t.stroke_round(r.outset(1.5), RADIUS + 1.5, 1.0, AMBER);
                }
                let inner = Rect { x: r.x + BUTTON_INSET, w: (r.w - BUTTON_INSET - CHEVRON_SPACE).max(0.0), ..r };
                t.text(text, label, inner, Font::Control, Align::Leading, TEXT);
                if let Some((more, at)) = detail {
                    let rest = Rect { x: inner.x + at, w: (inner.w - at).max(0.0), ..inner };
                    t.text(text, more, rest, Font::Control, Align::Leading, TEXT_SECONDARY);
                }
                let chevron = Rect::new(r.right() - 8.0 - ICON, r.center_y() - ICON / 2.0, ICON, ICON);
                paint_icon(t, Icon::Chevron, chevron, if *open || s.hover { TEXT } else { TEXT_SECONDARY });
            }
            Kind::Popover { scroll: (first, rows, total) } => {
                // A soft shadow and a tight contact shadow under it, then
                // the halo, the float surface and its hairline.
                t.drop_shadow(r, RADIUS, &LIST_SHADOW);
                t.halo(r, RADIUS);
                t.fill_round(r, RADIUS, FLOAT);
                t.border(r, RADIUS, HAIRLINE);
                if rows < total {
                    let track = Rect::new(r.right() - 5.0, r.y + MENU_PAD + 2.0, 3.0, r.h - 2.0 * MENU_PAD - 4.0);
                    let thumb_h = (track.h * *rows as f32 / *total as f32).max(16.0).min(track.h);
                    let k = *first as f32 / (total - rows) as f32;
                    t.fill_round(Rect { y: track.y + (track.h - thumb_h) * k, h: thumb_h, ..track }, 1.5, Color::white(0.24));
                }
            }
            Kind::MenuRow { label, label_w, detail, mark } => {
                let k = if s.enabled { 1.0 } else { DISABLED };
                let (fg, fg_detail) = (TEXT.fade(k), TEXT_TERTIARY.fade(k));
                // Read now, not at layout: the pointer moves the highlight
                // without a new layout, and the row must follow it at once.
                let highlighted = self.dropdown.is_some_and(|d| item.id == Some(Id::Choice(d.select, d.highlight)));
                if highlighted && s.enabled {
                    t.fill_round(r, RADIUS, Color::white(if s.pressed { 0.12 } else { 0.08 }));
                }
                let check = Rect::new(r.x + MENU_ROW_INSET, r.center_y() - ICON / 2.0, ICON, ICON);
                match mark {
                    Mark::None | Mark::NoColumn => {}
                    Mark::Check => paint_icon(t, Icon::Check, check, ACCENT_TEXT),
                    Mark::Checkbox(on) => checkbox(t, check, *on, highlighted, s),
                }
                let lx = r.x + mark.lead();
                let end = r.right() - MENU_ROW_INSET;
                let Some(detail) = detail else {
                    t.text(text, label, Rect { x: lx, w: (end - lx).max(0.0), ..r }, Font::Body, Align::Leading, fg);
                    return;
                };
                // The label whole if it fits, then the detail at the right
                // in what is left, ellipsised.
                let lw = (label_w + 1.0).min(end - lx).max(0.0);
                t.text(text, label, Rect { x: lx, w: lw, ..r }, Font::Body, Align::Leading, fg);
                let dx = lx + lw + MENU_DETAIL_GAP;
                t.text(text, detail, Rect { x: dx, w: (end - dx).max(0.0), ..r }, Font::Caption, Align::Trailing, fg_detail);
            }
            Kind::TextBox { placeholder } => {
                let focused = self.focus == item.id;
                self.feedback.text.paint(t, text, r, placeholder, focused, s);
            }
            Kind::CardButton { card, label, danger } => {
                if !self.card_active(*card) {
                    return;
                }
                let fg = if *danger {
                    raised(t, r, RADIUS, if s.hover { RED_HOVER } else { RED }, ACCENT_BORDER, 1.0);
                    TEXT
                } else {
                    let bg = if s.pressed {
                        FACE_PRESSED
                    } else if s.hover {
                        FACE_HOVER
                    } else {
                        FLOAT
                    };
                    raised(t, r, RADIUS, bg, HAIRLINE, 1.0);
                    if s.hover { TEXT } else { TEXT_SECONDARY }
                };
                t.text(text, label, r, Font::Caption, Align::Center, fg);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct State {
    pub(super) hover: bool,
    pub(super) pressed: bool,
    pub(super) focus: bool,
    pub(super) enabled: bool,
}

/// A raised face's fill for the state.
fn face(s: State) -> Color {
    if s.pressed {
        FACE_PRESSED
    } else if s.hover {
        FACE_HOVER
    } else {
        FACE
    }
}

/// `face` in the accent: the primary buttons and the header's update button.
fn accent_face(s: State) -> Color {
    if s.pressed {
        ACCENT_PRESSED
    } else if s.hover {
        ACCENT_HOVER
    } else {
        ACCENT
    }
}

/// A raised shape: halo outside, fill, 1px border inside. `k` dims the halo
/// with the rest for disabled controls (fill and border come pre-faded).
fn raised(t: &Target, r: Rect, radius: f32, fill: Color, border: Color, k: f32) {
    if k >= 1.0 {
        t.halo(r, radius);
    } else {
        t.stroke_round(r.outset(0.5), radius + 0.5, 1.0, HALO.fade(k));
    }
    t.fill_round(r, radius, fill);
    t.border(r, radius, border);
}

/// A tooltip's box and lines: the first in primary text, the others in
/// `rest`.
fn paint_tooltip(t: &Target, text: &Text, r: Rect, lines: &[String], rest: Color) {
    t.drop_shadow(r, RADIUS, &TOOLTIP_SHADOW);
    t.halo(r, RADIUS);
    t.fill_round(r, RADIUS, FLOAT);
    t.border(r, RADIUS, HAIRLINE);
    for (i, line) in lines.iter().enumerate() {
        let lr = Rect::new(r.x + TOOLTIP_INSET_X, r.y + TOOLTIP_INSET_Y + LINE_H * i as f32, r.w - 2.0 * TOOLTIP_INSET_X, LINE_H);
        t.text(text, line, lr, Font::Caption, Align::Leading, if i == 0 { TEXT } else { rest });
    }
}

/// A 16 DIP checkbox: an empty box with a well and a border when off,
/// accent-filled with a white check when on. Darker while its row is
/// highlighted (by the pointer or the keyboard), darker again while
/// pressed; faded whole when disabled.
fn checkbox(t: &Target, r: Rect, on: bool, highlighted: bool, s: State) {
    let k = if s.enabled { 1.0 } else { DISABLED };
    let (pressed, lit) = (s.pressed && s.enabled, highlighted && s.enabled);
    if on {
        let fill = if pressed {
            ACCENT_PRESSED
        } else if lit {
            ACCENT_HOVER
        } else {
            ACCENT
        };
        t.fill_round(r, CHECKBOX_RADIUS, fill.fade(k));
        t.border(r, CHECKBOX_RADIUS, ACCENT_BORDER.fade(k));
        t.icon(Icon::Check, r.x + 2.0, r.y + 2.0, r.w - 4.0, 3.0, TEXT.fade(k));
    } else {
        let well = Color::white(if pressed { 0.16 } else if lit { 0.1 } else { 0.06 });
        let border = Color::white(if lit { 0.5 } else { 0.36 });
        t.fill_round(r, CHECKBOX_RADIUS, well.fade(k));
        t.border(r, CHECKBOX_RADIUS, border.fade(k));
    }
}

/// The sunken-looking (but flat) background of an input field.
pub(super) fn field_well(t: &Target, r: Rect, hover: bool) {
    t.fill_round(r, RADIUS, Color::white(if hover { 0.12 } else { 0.08 }));
}

/// The focused-field border: 1px of focus colour at 70%, and a soft 2px
/// ring outside it (`box-shadow: 0 0 0 2px`).
pub(super) fn focus_border(t: &Target, r: Rect) {
    t.stroke_round(r.outset(1.0), RADIUS + 1.0, 2.0, FOCUS.with_alpha(0.18));
    t.border(r, RADIUS, FOCUS.with_alpha(0.7));
}

/// Icons are 16 DIPs, centred in `r`: Hugeicons paths (`crate::icons`)
/// with Clipster's 2-unit stroke on their 24-unit grid (1.33 DIPs), heavier
/// than the set's 1.5 so they aren't grey and soft at 100% scaling.
fn paint_icon(t: &Target, icon: Icon, r: Rect, c: Color) {
    let (cx, cy) = (r.x + r.w / 2.0, r.center_y());
    t.icon(icon, cx - ICON / 2.0, cy - ICON / 2.0, ICON, 2.0, c);
}

#[allow(clippy::too_many_arguments)]
fn paint_button(
    t: &Target,
    text: &Text,
    r: Rect,
    s: State,
    style: ButtonStyle,
    label: &str,
    label_w: f32,
    hint: Option<&(String, f32)>,
    dot: Option<Color>,
    icon: Option<Icon>,
) {
    // Disabled buttons are drawn whole at 45% opacity, like CSS `opacity`.
    let k = if s.enabled { 1.0 } else { DISABLED };
    let (fg, kbd_bg, kbd_border) = match style {
        ButtonStyle::Primary => {
            raised(t, r, RADIUS, accent_face(s).fade(k), ACCENT_BORDER.fade(k), k);
            (TEXT, Color::black(0.16), Color::white(0.22))
        }
        ButtonStyle::Secondary => {
            raised(t, r, RADIUS, face(s).fade(k), HAIRLINE.fade(k), k);
            (TEXT, Color::black(0.18), HAIRLINE)
        }
        ButtonStyle::Link => (if s.pressed { FOCUS } else { ACCENT_TEXT }, Color::black(0.0), Color::black(0.0)),
    };
    let fg = fg.fade(k);
    let content = dot.map_or(0.0, |_| DOT + BUTTON_GAP)
        + icon.map_or(0.0, |_| ICON + BUTTON_GAP)
        + label_w
        + hint.map_or(0.0, |(_, w)| BUTTON_GAP + w + 2.0 * KBD_INSET);
    let mut x = r.x + ((r.w - content) / 2.0).max(0.0);
    if let Some(c) = dot {
        t.circle(x + DOT / 2.0, r.center_y(), DOT / 2.0, c.fade(k));
        x += DOT + BUTTON_GAP;
    }
    if let Some(icon) = icon {
        paint_icon(t, icon, Rect::new(x, r.center_y() - ICON / 2.0, ICON, ICON), fg);
        x += ICON + BUTTON_GAP;
    }
    let lr = Rect { x, w: label_w + 1.0, ..r };
    if style == ButtonStyle::Link {
        let font = Font::ControlMedium;
        if s.hover {
            t.underlined(text, label, lr, font, Align::Leading, fg);
        } else {
            t.text(text, label, lr, font, Align::Leading, fg);
        }
        return;
    }
    t.text(text, label, lr, Font::Control, Align::Leading, fg);
    x += label_w + BUTTON_GAP;
    if let Some((h, hw)) = hint {
        let kbd = Rect::new(x, r.center_y() - KBD_H / 2.0, hw + 2.0 * KBD_INSET, KBD_H);
        t.fill_round(kbd, 4.0, kbd_bg.fade(k));
        t.border(kbd, 4.0, kbd_border.fade(k));
        t.text(text, h, kbd, Font::SmallMedium, Align::Center, TEXT.fade(0.9 * k));
    }
}
