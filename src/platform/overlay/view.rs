//! Layout and painting.
//!
//! `Panel::build` turns the model and UI state into a flat list of items
//! with final positions. `Panel::paint` draws that list, resolving hover,
//! pressed and focus states from the panel at paint time. Text is measured
//! during layout and the widths are stored in the items, so painting never
//! has to measure.
//!
//! The look follows Clipster's stylesheet (raised `.btn` faces, `.seg`
//! segmented controls, `kbd` pills, `.vcard` thumbnails) with a green
//! accent. Layout runs on the 8 DIP grid where it can: `PAD` (24) around
//! the panel, 8 between related controls, 48 per settings row; control
//! internals use Clipster's exact paddings (10 in buttons, 2 in segmented
//! controls).

use std::path::PathBuf;

use super::format;
use super::panel::{DeviceKind, FPS_CHOICES, HotkeyField, Id, LENGTH_PRESETS, Panel, Status, Tab};
use super::render::{Target, Text};
use super::theme::*;
use super::thumbnails::Thumbnails;
use crate::config::{ReplayStorage, TrackLayout};
use crate::update::Tone;

pub struct Item {
    pub rect: Rect,
    /// The scroll viewport the item lives in. It is drawn and hit only
    /// inside it.
    pub clip: Option<Rect>,
    pub id: Option<Id>,
    pub enabled: bool,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonStyle {
    /// Accent fill: the one main action of a view.
    Primary,
    /// A raised face with a hairline and halo.
    Secondary,
    /// Accent-coloured text, underlined on hover.
    Link,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Close,
    Minus,
    Plus,
    Folder,
    /// The soft downward chevron on a dropdown button.
    Chevron,
    /// The selected row in a dropdown list.
    Check,
}

pub enum Kind {
    Fill {
        color: Color,
        radius: f32,
    },
    Label {
        text: String,
        font: Font,
        align: Align,
        color: Color,
    },
    /// An icon on its own, not interactive.
    Glyph {
        icon: Icon,
        color: Color,
    },
    /// Warning lines in an amber block.
    Notice {
        lines: Vec<String>,
    },
    Chip {
        dot: Option<Color>,
        parts: Vec<(String, Color, f32)>,
    },
    Button {
        label: String,
        label_w: f32,
        /// A hotkey shown as a `kbd` pill after the label.
        hint: Option<(String, f32)>,
        style: ButtonStyle,
        dot: Option<Color>,
        icon: Option<Icon>,
    },
    IconButton {
        icon: Icon,
        framed: bool,
    },
    /// One choice in a segmented control (the tabs, fps, replay length).
    Segment {
        label: String,
        selected: bool,
    },
    Toggle {
        label: String,
        on: bool,
    },
    /// The custom replay length field.
    Field {
        text: String,
        text_w: f32,
        placeholder: bool,
        /// Being typed into.
        active: bool,
        /// Holds the current value (the custom length when no preset matches).
        selected: bool,
    },
    /// A hotkey shown as key chips, or "Press keys" while listening.
    Hotkey {
        keys: Vec<(String, f32)>,
        plus_w: f32,
        active: bool,
    },
    Card {
        index: usize,
        title: String,
        meta: String,
        duration: Option<(String, f32)>,
        thumb: Option<PathBuf>,
        badge_w: Option<f32>,
    },
    /// "Show in folder" and "Delete", shown over a card's thumbnail while
    /// the card is hovered or focused.
    CardButton {
        card: usize,
        label: String,
        danger: bool,
    },
    /// A dropdown button: a raised face with the current choice and a
    /// chevron. Pressed-looking while its list is open.
    Dropdown {
        label: String,
        open: bool,
    },
    /// The floating surface behind a dropdown's list. `scroll` is the
    /// visible part of the list as (first row, rows shown, rows in all).
    Popover {
        scroll: (usize, usize, usize),
    },
    /// A row in a dropdown's list.
    MenuRow {
        label: String,
        selected: bool,
        highlighted: bool,
    },
}

/// Collects items, applying the current scroll offset and viewport.
#[derive(Default)]
struct Builder {
    items: Vec<Item>,
    clip: Option<Rect>,
    dy: f32,
    /// Where the open device picker's button is on screen, for its list.
    dropdown_anchor: Option<Rect>,
    /// Rows the open picker's list has room for.
    dropdown_rows: Option<usize>,
}

impl Builder {
    fn push(&mut self, rect: Rect, id: Option<Id>, enabled: bool, kind: Kind) {
        self.items.push(Item { rect: rect.offset_y(self.dy), clip: self.clip, id, enabled, kind });
    }

    fn label(&mut self, rect: Rect, text: impl Into<String>, font: Font, align: Align, color: Color) {
        self.push(rect, None, true, Kind::Label { text: text.into(), font, align, color });
    }

    fn fill(&mut self, rect: Rect, radius: f32, color: Color) {
        self.push(rect, None, true, Kind::Fill { color, radius });
    }

    /// Enter a scroll viewport: items are offset by `-scroll` and clipped.
    fn scrolled(&mut self, viewport: Rect, scroll: f32) {
        self.clip = Some(viewport);
        self.dy = -scroll;
    }

    fn unscrolled(&mut self) {
        self.clip = None;
        self.dy = 0.0;
    }
}

// Control metrics, from Clipster's stylesheet.
/// Height of buttons, fields and segmented controls.
const CONTROL_H: f32 = 32.0;
/// Button padding plus its 1px border, each side.
const BUTTON_INSET: f32 = 11.0;
/// Gap between a button's dot, icon, label and key hint.
const BUTTON_GAP: f32 = 8.0;
/// Link buttons have no border and a smaller padding.
const LINK_INSET: f32 = 6.0;
const DOT: f32 = 7.0;
const ICON: f32 = 16.0;
/// `kbd` pill inside a button: 5 padding and 1 border each side, 11px text.
const KBD_INSET: f32 = 6.0;
const KBD_H: f32 = 19.0;
/// Key chip inside a hotkey field: 6 padding and 1 border, 12px text.
const KEY_INSET: f32 = 7.0;
const KEY_H: f32 = 22.0;
/// Segmented control: 2 padding, 4 between segments, segments 28 high with
/// 10 padding and a 1px border.
const SEG_PAD: f32 = 2.0;
const SEG_GAP: f32 = 4.0;
const SEG_INSET: f32 = 11.0;
const SEG_RADIUS: f32 = 8.0;
/// Toggle track.
const TOGGLE_W: f32 = 32.0;
const TOGGLE_H: f32 = 18.0;
/// Clip grid gaps (Clipster's `.vgrid`).
const GRID_COL_GAP: f32 = 14.0;
const GRID_ROW_GAP: f32 = 16.0;
/// The dark strip at the bottom of a thumbnail: 26 fade, title 16, meta 15,
/// 7 bottom padding.
const CARD_FADE_H: f32 = 64.0;
const CARD_TEXT_X: f32 = 9.0;
const CARD_TEXT_BOTTOM: f32 = 7.0;
/// Hover buttons and the recording badge sit this far inside the thumbnail.
const CARD_OVERLAY_INSET: f32 = 6.0;

/// Height of the fixed footer on the Settings tab: divider, 14 above the
/// buttons, 16 below.
const FOOTER_H: f32 = 1.0 + 14.0 + CONTROL_H + 16.0;
/// Settings label column width; controls start right after it.
const LABEL_W: f32 = 168.0;
const CONTROL_X: f32 = PAD + LABEL_W;
const ROW_H: f32 = 48.0;
/// Hotkey rows (Clipster's `.hk`: 40 high, name column at least 150).
const HOTKEY_ROW_H: f32 = 40.0;
const HOTKEY_NAME_MIN_W: f32 = 150.0;
const HOTKEY_FIELD_MIN_W: f32 = 136.0;
/// Device picker buttons: at most this wide; the chevron sits 8 from the
/// right edge with 8 before it.
const DROPDOWN_MAX_W: f32 = 380.0;
const CHEVRON_SPACE: f32 = 8.0 + ICON + 8.0;
/// Dropdown lists (Clipster's `.menu`): 4 padding, 28-high rows with 8
/// padding, a 16 DIP check column, and at least 168 wide.
const MENU_PAD: f32 = 4.0;
const MENU_ROW_H: f32 = 28.0;
const MENU_ROW_INSET: f32 = 8.0;
const MENU_CHECK_GAP: f32 = 6.0;
const MENU_MIN_W: f32 = 168.0;
/// Space kept between a dropdown list and its button, and the panel edge.
const MENU_GAP: f32 = 4.0;

fn button(text: &Text, label: &str, hint: Option<&str>, style: ButtonStyle, dot: Option<Color>, icon: Option<Icon>) -> (f32, Kind) {
    let font = if style == ButtonStyle::Link { Font::ControlMedium } else { Font::Control };
    let label_w = text.measure(label, font);
    let hint = hint.filter(|h| !h.is_empty()).map(|h| (h.to_string(), text.measure(h, Font::SmallMedium)));
    let inset = if style == ButtonStyle::Link { LINK_INSET } else { BUTTON_INSET };
    let width = inset
        + dot.map_or(0.0, |_| DOT + BUTTON_GAP)
        + icon.map_or(0.0, |_| ICON + BUTTON_GAP)
        + label_w
        + hint.as_ref().map_or(0.0, |(_, w)| BUTTON_GAP + w + 2.0 * KBD_INSET)
        + inset;
    (width, Kind::Button { label: label.to_string(), label_w, hint, style, dot, icon })
}

/// Lays out a segmented control at (x, y) and returns its width.
fn segmented(b: &mut Builder, text: &Text, x: f32, y: f32, choices: Vec<(Id, String, bool)>) -> f32 {
    let widths: Vec<f32> = choices.iter().map(|(_, s, _)| text.measure(s, Font::Control) + 2.0 * SEG_INSET).collect();
    let total = 2.0 * SEG_PAD + widths.iter().sum::<f32>() + SEG_GAP * widths.len().saturating_sub(1) as f32;
    b.fill(Rect::new(x, y, total, CONTROL_H), SEG_RADIUS, CARD);
    let mut sx = x + SEG_PAD;
    for ((id, label, selected), w) in choices.into_iter().zip(widths) {
        b.push(Rect::new(sx, y + SEG_PAD, w, CONTROL_H - 2.0 * SEG_PAD), Some(id), true, Kind::Segment { label, selected });
        sx += w + SEG_GAP;
    }
    total
}

/// A status chip: an optional dot, then text runs in their colours.
type Chip = (Option<Color>, Vec<(String, Color)>);

/// The last two components of a folder path, as in "Videos\rewind".
fn short_folder(path: &str) -> String {
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    parts[parts.len().saturating_sub(2)..].join("\\")
}

impl Panel {
    /// Builds the item list and returns it with the active tab's maximum
    /// scroll offset and, while a device picker is open, how many rows its
    /// list shows.
    pub fn build(&self, text: &Text) -> (Vec<Item>, f32, Option<usize>) {
        let mut b = Builder::default();
        let content_top = self.build_header(&mut b, text);
        let scroll_max = match self.tab {
            Tab::Clips => self.build_clips(&mut b, text, content_top),
            Tab::Settings => self.build_settings(&mut b, text, content_top),
        };
        // Last, so it draws over everything and is hit first.
        self.build_dropdown_list(&mut b);
        (b.items, scroll_max, b.dropdown_rows)
    }

    /// The open device picker's list, below its button, or above it when
    /// there is more room there. Long lists show what fits and scroll.
    fn build_dropdown_list(&self, b: &mut Builder) {
        let (Some(d), Some(anchor)) = (self.dropdown, b.dropdown_anchor) else { return };
        let (_, h) = self.size;
        let options = self.device_options(d.kind);
        let selected = self.device_selected(d.kind, &options);
        let n = options.len();
        let list_h = |rows: usize| 2.0 * MENU_PAD + rows as f32 * MENU_ROW_H;
        let below = h - GRID - (anchor.bottom() + MENU_GAP);
        let above = anchor.y - MENU_GAP - GRID;
        let fits = |space: f32| (((space - 2.0 * MENU_PAD) / MENU_ROW_H).floor().max(1.0) as usize).min(n);
        let (rows, top) = if list_h(n) <= below || below >= above {
            let rows = fits(below);
            (rows, anchor.bottom() + MENU_GAP)
        } else {
            let rows = fits(above);
            (rows, anchor.y - MENU_GAP - list_h(rows))
        };
        b.dropdown_rows = Some(rows);
        let first = d.first.min(n.saturating_sub(rows));
        let r = Rect::new(anchor.x, top.max(GRID), anchor.w.max(MENU_MIN_W), list_h(rows));
        b.push(r, None, true, Kind::Popover { scroll: (first, rows, n) });
        for (i, o) in options.into_iter().enumerate().skip(first).take(rows) {
            let row = Rect::new(r.x + MENU_PAD, r.y + MENU_PAD + (i - first) as f32 * MENU_ROW_H, r.w - 2.0 * MENU_PAD, MENU_ROW_H);
            b.push(
                row,
                Some(Id::DeviceOption(d.kind, i)),
                true,
                Kind::MenuRow { label: o.label, selected: i == selected, highlighted: i == d.highlight },
            );
        }
    }

    /// Title, status chips, notices, tabs. Returns where content starts.
    fn build_header(&self, b: &mut Builder, text: &Text) -> f32 {
        let (w, _) = self.size;
        let title_w = text.measure("rewind", Font::Title);
        b.label(Rect::new(PAD, 16.0, title_w + 2.0, 32.0), "rewind", Font::Title, Align::Leading, TEXT);

        let close = Rect::new(w - PAD - 32.0, 16.0, 32.0, 32.0);
        b.push(close, Some(Id::Close), true, Kind::IconButton { icon: Icon::Close, framed: false });

        // A quiet link when a check found a new version; it leads to the
        // Updates section, where the update is installed.
        let mut chips_end = close.x - GRID;
        if let Some(release) = &self.model.update.available {
            let (bw, kind) = button(text, &format!("Update available: {}", release.version), None, ButtonStyle::Link, None, None);
            let link = Rect::new(close.x - GRID - bw, 16.0, bw, 32.0);
            b.push(link, Some(Id::UpdateLink), true, kind);
            chips_end = link.x - GRID;
        }

        let mut x = PAD + title_w + 2.0 * GRID;
        for (dot, parts) in self.chips() {
            let parts: Vec<(String, Color, f32)> = parts
                .into_iter()
                .map(|(s, c)| {
                    let w = text.measure(&s, Font::Caption);
                    (s, c, w)
                })
                .collect();
            let content: f32 = parts.iter().map(|p| p.2).sum::<f32>() + 6.0 * (parts.len().saturating_sub(1)) as f32;
            let width = 10.0 + dot.map_or(0.0, |_| DOT + 6.0) + content + 10.0;
            // Chips that don't fit are dropped whole rather than squashed.
            if x + width > chips_end {
                break;
            }
            b.push(Rect::new(x, 18.0, width, 28.0), None, true, Kind::Chip { dot, parts });
            x += width + GRID;
        }

        let mut y = 48.0;
        let notices = self.notice_lines();
        if !notices.is_empty() {
            let h = 14.0 + 16.0 * notices.len() as f32;
            let lines = notices.into_iter().map(str::to_string).collect();
            b.push(Rect::new(PAD, y + 10.0, w - 2.0 * PAD, h), None, true, Kind::Notice { lines });
            y += 10.0 + h;
        }

        y += 14.0;
        let tabs = [(Tab::Clips, "Clips"), (Tab::Settings, "Settings")]
            .into_iter()
            .map(|(tab, label)| (Id::Tab(tab), label.to_string(), self.tab == tab))
            .collect();
        segmented(b, text, PAD, y, tabs);
        y + CONTROL_H + 2.0 * GRID
    }

    /// The status chips shown next to the title.
    fn chips(&self) -> Vec<Chip> {
        let m = &self.model;
        let mut chips = Vec::new();
        if m.replay_on {
            chips.push((
                Some(ACCENT),
                vec![
                    ("Replay".to_string(), TEXT_SECONDARY),
                    (format!("On · {} of {}", format::clock(m.buffered), format::clock(m.buffer_max)), TEXT),
                    // What the buffer holds right now, in RAM or on the SSD.
                    (format::bytes(m.buffer_bytes), TEXT_TERTIARY),
                ],
            ));
        } else {
            chips.push((Some(NEUTRAL_DOT), vec![("Replay".into(), TEXT_SECONDARY), ("Paused".into(), TEXT)]));
        }
        if let Some(elapsed) = m.recording {
            chips.push((Some(RED), vec![("Recording".into(), TEXT_SECONDARY), (format::clock(elapsed), TEXT)]));
        }
        if !m.capture_label.is_empty() {
            chips.push((None, vec![(m.capture_label.clone(), TEXT_SECONDARY)]));
        }
        if let Some(game) = m.game.as_ref().filter(|g| !g.is_empty()) {
            chips.push((None, vec![(game.clone(), TEXT)]));
        }
        chips
    }

    fn build_clips(&self, b: &mut Builder, text: &Text, top: f32) -> f32 {
        let (w, h) = self.size;
        let s = &self.model.settings;

        // Action row.
        let row = Rect::new(PAD, top, 0.0, CONTROL_H);
        let mut x = PAD;
        let recording = self.model.recording.is_some();
        let actions = [
            (Id::SaveClip, "Save clip", Some(s.hotkeys.save_clip.as_str()), ButtonStyle::Primary, None),
            (
                Id::Record,
                if recording { "Stop recording" } else { "Start recording" },
                Some(s.hotkeys.record.as_str()),
                ButtonStyle::Secondary,
                recording.then_some(RED),
            ),
            (
                Id::Replay,
                if self.model.replay_on { "Pause replay" } else { "Resume replay" },
                None,
                ButtonStyle::Secondary,
                None,
            ),
        ];
        for (id, label, hint, style, dot) in actions {
            let (bw, kind) = button(text, label, hint, style, dot, None);
            b.push(Rect { x, w: bw, ..row }, Some(id), true, kind);
            x += bw + GRID;
        }
        let (bw, kind) = button(text, "Open folder", None, ButtonStyle::Secondary, None, Some(Icon::Folder));
        b.push(Rect { x: (w - PAD - bw).max(x), w: bw, ..row }, Some(Id::OpenFolder), true, kind);

        // "Recent clips in Videos\rewind".
        let heading = Rect::new(PAD, row.bottom() + 20.0, 0.0, 16.0);
        let folder = short_folder(&crate::platform::paths::expand(&s.output.folder));
        let mut x = PAD;
        for (part, font, color) in [
            ("Recent clips", Font::BodyMedium, TEXT_SECONDARY),
            ("in", Font::Body, TEXT_TERTIARY),
            (folder.as_str(), Font::BodyMedium, TEXT),
        ] {
            let pw = text.measure(part, font);
            let pw = pw.min((w - PAD - x).max(0.0));
            b.label(Rect { x, w: pw, ..heading }, part, font, Align::Leading, color);
            x += pw + GRID;
        }

        // Grid of cards. The viewport is 8 DIPs wider than the content on
        // every side so halos and focus rings, which extend past the
        // thumbnails, aren't clipped.
        let grid_top = heading.bottom() + 10.0;
        let viewport = Rect::new(PAD - GRID, grid_top - GRID, w - 2.0 * PAD + 2.0 * GRID, 0.0);
        let viewport = Rect { h: (h - viewport.y - GRID).max(0.0), ..viewport };
        let clips = &self.model.clips;
        if clips.is_empty() {
            let mid = viewport.y + viewport.h / 2.0;
            b.label(Rect { y: mid - 24.0, h: 24.0, ..viewport }, "No clips yet", Font::BodyMedium, Align::Center, TEXT);
            let hint = format!(
                "Press {} to save the last {}.",
                s.hotkeys.save_clip,
                format::spoken_length(self.model.buffer_max.as_secs())
            );
            b.label(Rect { y: mid + 4.0, h: 20.0, ..viewport }, hint, Font::Caption, Align::Center, TEXT_SECONDARY);
            return 0.0;
        }

        let content_w = w - 2.0 * PAD;
        let cols = if content_w >= 720.0 { 4 } else { 3 };
        let col_w = ((content_w - GRID_COL_GAP * (cols - 1) as f32) / cols as f32).floor();
        let thumb_h = (col_w * 9.0 / 16.0).round();
        let pitch = thumb_h + GRID_ROW_GAP;
        let rows = clips.len().div_ceil(cols);
        // Plus the bottom margin, so the last row's halo isn't flush with
        // the viewport edge.
        let content_h = GRID + rows as f32 * pitch - GRID_ROW_GAP + GRID;
        let scroll_max = (content_h - viewport.h).max(0.0);
        let scroll = self.scroll[0].clamp(0.0, scroll_max);
        let badge_w = text.measure("Recording", Font::SmallMedium);

        b.scrolled(viewport, scroll);
        for (i, clip) in clips.iter().enumerate() {
            let (col, r) = (i % cols, i / cols);
            let card = Rect::new(PAD + col as f32 * (col_w + GRID_COL_GAP), grid_top + r as f32 * pitch, col_w, thumb_h);
            let meta = format!("{} · {}", clip.when, format::bytes(clip.size_bytes));
            let duration = clip.duration.map(|d| {
                let s = format::clock(d);
                let w = text.measure(&s, Font::SmallMedium);
                (s, w)
            });
            b.push(
                card,
                Some(Id::Card(i)),
                true,
                Kind::Card {
                    index: i,
                    title: format::clip_title(&clip.title),
                    meta,
                    duration,
                    thumb: clip.thumbnail.clone(),
                    badge_w: clip.is_recording.then_some(badge_w),
                },
            );

            let confirming = self.confirm_delete.as_ref().is_some_and(|(p, _)| *p == clip.path);
            let delete_label = if confirming { "Click again to delete" } else { "Delete" };
            let float_w = |s: &str| text.measure(s, Font::Caption) + 18.0;
            let dw = float_w(delete_label);
            let delete =
                Rect::new(card.right() - CARD_OVERLAY_INSET - dw, card.y + CARD_OVERLAY_INSET, dw, 26.0);
            if !confirming {
                let rw = float_w("Show in folder");
                b.push(
                    Rect { x: delete.x - 4.0 - rw, w: rw, ..delete },
                    Some(Id::Reveal(i)),
                    true,
                    Kind::CardButton { card: i, label: "Show in folder".into(), danger: false },
                );
            }
            b.push(
                delete,
                Some(Id::Delete(i)),
                true,
                Kind::CardButton { card: i, label: delete_label.into(), danger: confirming },
            );
        }
        b.unscrolled();
        scrollbar(b, w, viewport, content_h, scroll, scroll_max);
        scroll_max
    }

    fn build_settings(&self, b: &mut Builder, text: &Text, top: f32) -> f32 {
        let (w, h) = self.size;
        let cfg = self.settings();
        let cx = CONTROL_X;
        let control_w = (w - PAD - cx).max(0.0);
        let footer_top = h - FOOTER_H;
        let viewport = Rect::new(0.0, top - GRID, w, (footer_top - (top - GRID)).max(0.0));
        let scroll = self.scroll[1];
        b.scrolled(viewport, scroll);

        let mut y = top;
        let row_label = |b: &mut Builder, y: f32, h: f32, s: &str| {
            b.label(Rect::new(PAD, y, LABEL_W - GRID, h), s, Font::Body, Align::Leading, TEXT_SECONDARY);
        };
        let line = |b: &mut Builder, y: &mut f32, s: String, color: Color| {
            b.label(Rect::new(cx, *y, control_w, 16.0), s, Font::Caption, Align::Leading, color);
            *y += 16.0;
        };

        // Frame rate.
        row_label(b, y, ROW_H, "Frame rate");
        let choices = FPS_CHOICES.iter().map(|&fps| (Id::Fps(fps), format!("{fps} fps"), cfg.video.fps == fps)).collect();
        segmented(b, text, cx, y + GRID, choices);
        y += ROW_H;

        // Bitrate.
        row_label(b, y, ROW_H, "Bitrate");
        let (min, max, _) = super::panel::BITRATE_RANGE;
        let v = cfg.video.bitrate_mbps;
        let step = Rect::new(cx, y + GRID, CONTROL_H, CONTROL_H);
        b.push(step, Some(Id::BitrateDown), v > min, Kind::IconButton { icon: Icon::Minus, framed: true });
        b.label(Rect::new(step.right(), y, 96.0, ROW_H), format!("{v} Mbps"), Font::Control, Align::Center, TEXT);
        let up = Rect { x: step.right() + 96.0, ..step };
        b.push(up, Some(Id::BitrateUp), v < max, Kind::IconButton { icon: Icon::Plus, framed: true });
        let help_x = up.right() + 2.0 * GRID;
        b.label(
            Rect::new(help_x, y, (w - PAD - help_x).max(0.0), ROW_H),
            "Higher is sharper in fast motion and needs a bigger buffer.",
            Font::Caption,
            Align::Leading,
            TEXT_TERTIARY,
        );
        y += ROW_H;

        // Replay length: presets plus a custom field.
        row_label(b, y, ROW_H, "Replay length");
        let secs = cfg.replay.seconds;
        let editing = self.length_edit.is_some();
        let choices = LENGTH_PRESETS
            .iter()
            .map(|&p| (Id::Length(p), format::short_length(p as u64), secs == p && !editing))
            .collect();
        let seg_w = segmented(b, text, cx, y + GRID, choices);
        let custom = !LENGTH_PRESETS.contains(&secs);
        let (field_text, placeholder) = match &self.length_edit {
            Some(t) if t.is_empty() => ("3:30".to_string(), true),
            Some(t) => (t.clone(), false),
            None if custom => (format::clock_secs(secs as u64), false),
            None => ("Custom".to_string(), true),
        };
        let measured = text.measure(&field_text, Font::Control);
        let text_w = if placeholder && editing { 0.0 } else { measured };
        b.push(
            Rect::new(cx + seg_w + GRID, y + GRID, (measured + 2.0 * BUTTON_INSET + 2.0).max(96.0), CONTROL_H),
            Some(Id::LengthCustom),
            true,
            Kind::Field { text: field_text, text_w, placeholder, active: editing, selected: custom && !editing },
        );
        y += ROW_H - 6.0;
        for (s, color) in self.ram_lines() {
            line(b, &mut y, s, color);
        }
        if editing {
            line(b, &mut y, "Type minutes and seconds, like 3:30, 90s or 4m. Enter to set.".into(), TEXT_TERTIARY);
        }
        if let Some(e) = &self.length_error {
            line(b, &mut y, e.clone(), RED);
        }
        y += 6.0;

        // Replay buffer storage: SSD or RAM, with what the running buffer
        // is doing below.
        row_label(b, y, ROW_H, "Replay buffer");
        let storage = cfg.storage().unwrap_or(ReplayStorage::Disk);
        let choices = [(ReplayStorage::Disk, "SSD"), (ReplayStorage::Memory, "Memory")]
            .into_iter()
            .map(|(s, label)| (Id::Storage(s), label.to_string(), storage == s))
            .collect();
        let seg_w = segmented(b, text, cx, y + GRID, choices);
        let help_x = cx + seg_w + 2.0 * GRID;
        let help = match storage {
            ReplayStorage::Disk => "A fixed-size file on the SSD. Uses only a few MB of RAM.",
            ReplayStorage::Memory => "Kept in RAM. Nothing is written to the SSD.",
        };
        b.label(Rect::new(help_x, y, (w - PAD - help_x).max(0.0), ROW_H), help, Font::Caption, Align::Leading, TEXT_TERTIARY);
        y += ROW_H - 6.0;
        if let Some((s, color)) = self.storage_line() {
            line(b, &mut y, s, color);
        }
        y += 6.0;

        // Audio tracks: one mixed track, or the game and the mic apart.
        row_label(b, y, ROW_H, "Audio tracks");
        let layout = cfg.audio.layout();
        let choices = [(TrackLayout::One, "One track"), (TrackLayout::Two, "Two tracks")]
            .into_iter()
            .map(|(l, label)| (Id::Tracks(l), label.to_string(), layout == Some(l)))
            .collect();
        let seg_w = segmented(b, text, cx, y + GRID, choices);
        let help_x = cx + seg_w + 2.0 * GRID;
        let help = match layout {
            Some(TrackLayout::One) => "Game, other apps and your mic, mixed together.",
            Some(TrackLayout::Two) => "Everything the PC plays on track 1, your mic on track 2.",
            None => "Custom tracks from rewind.toml.",
        };
        b.label(Rect::new(help_x, y, (w - PAD - help_x).max(0.0), ROW_H), help, Font::Caption, Align::Leading, TEXT_TERTIARY);
        y += ROW_H - 6.0;
        match layout {
            Some(TrackLayout::One) => line(b, &mut y, "Plays the same in any player.".into(), TEXT_TERTIARY),
            Some(TrackLayout::Two) => line(
                b,
                &mut y,
                "Players play only track 1, without your mic; editors mix both.".into(),
                TEXT_TERTIARY,
            ),
            None => {
                let names: Vec<&str> = [
                    (cfg.audio.mix_track, "Mix"),
                    (cfg.audio.system_track, "PC sound"),
                    (cfg.audio.game_track, "Game"),
                    (cfg.audio.mic_track, "Mic"),
                ]
                    .into_iter()
                    .filter_map(|(on, n)| on.then_some(n))
                    .collect();
                let s = if names.is_empty() {
                    "No audio tracks: clips have no sound. Pick one or two tracks.".to_string()
                } else {
                    format!("Tracks: {}. Pick one or two tracks to replace this.", names.join(", "))
                };
                line(b, &mut y, s, AMBER);
            }
        }
        y += 6.0;

        // Audio devices: a dropdown each.
        for kind in DeviceKind::ALL {
            row_label(b, y, ROW_H, kind.label());
            let options = self.device_options(kind);
            let label = options.get(self.device_selected(kind, &options)).map(|o| o.label.clone()).unwrap_or_default();
            let r = Rect::new(cx, y + GRID, control_w.min(DROPDOWN_MAX_W), CONTROL_H);
            let open = self.dropdown.is_some_and(|d| d.kind == kind);
            if open {
                b.dropdown_anchor = Some(r.offset_y(b.dy));
            }
            b.push(r, Some(Id::Device(kind)), true, Kind::Dropdown { label, open });
            y += ROW_H;
        }

        // 10-bit.
        row_label(b, y, ROW_H, "10-bit color");
        let label = "Needed for HDR";
        b.push(
            Rect::new(cx, y + GRID, TOGGLE_W + GRID + text.measure(label, Font::Control), CONTROL_H),
            Some(Id::TenBit),
            true,
            Kind::Toggle { label: label.into(), on: cfg.video.ten_bit },
        );
        y += ROW_H;

        // Hotkeys: one row per action, the section label level with the first.
        row_label(b, y + 4.0, HOTKEY_ROW_H, "Hotkeys");
        let name_w = HotkeyField::ALL
            .iter()
            .map(|f| text.measure(f.label(), Font::Control) + GRID)
            .fold(HOTKEY_NAME_MIN_W, f32::max);
        let plus_w = text.measure("+", Font::Body);
        let fields: Vec<(HotkeyField, Vec<(String, f32)>)> = HotkeyField::ALL
            .iter()
            .map(|&f| {
                let keys = f.get(cfg).split('+').map(|k| (k.to_string(), text.measure(k, Font::CaptionMedium))).collect();
                (f, keys)
            })
            .collect();
        let field_w = fields
            .iter()
            .map(|(_, keys)| hotkey_width(keys, plus_w))
            .fold(HOTKEY_FIELD_MIN_W, f32::max);
        let field_x = cx + name_w + GRID;
        y += 4.0;
        for (field, keys) in fields {
            b.label(Rect::new(cx, y, name_w, HOTKEY_ROW_H), field.label(), Font::Control, Align::Leading, TEXT);
            let capturing = self.capture == Some(field);
            b.push(
                Rect::new(field_x, y + 4.0, field_w, CONTROL_H),
                Some(Id::Hotkey(field)),
                true,
                Kind::Hotkey { keys, plus_w, active: capturing },
            );
            let default = field.default_value();
            if field.get(cfg) != default {
                let (bw, kind) = button(text, &format!("Reset to {default}"), None, ButtonStyle::Link, None, None);
                b.push(Rect::new(field_x + field_w + GRID, y + 4.0, bw, CONTROL_H), Some(Id::HotkeyReset(field)), true, kind);
            }
            y += HOTKEY_ROW_H;
        }
        let mut lines: Vec<(String, Color)> = Vec::new();
        if self.capture.is_some() {
            lines.push(("Press the new combination, for example Alt+F10. Esc cancels.".into(), TEXT_SECONDARY));
        }
        if let Some(e) = &self.hotkey_error {
            lines.push((e.clone(), RED));
        }
        for n in self.hotkey_notices() {
            lines.push((n.to_string(), AMBER));
        }
        if !lines.is_empty() {
            y += 2.0;
            for (s, color) in lines {
                line(b, &mut y, s, color);
            }
            y += 4.0;
        }

        // Clips folder: the path, then "Change" as a link.
        row_label(b, y, ROW_H, "Clips folder");
        b.push(Rect::new(cx, y + (ROW_H - ICON) / 2.0, ICON, ICON), None, true, Kind::Glyph {
            icon: Icon::Folder,
            color: TEXT_SECONDARY,
        });
        let (bw, kind) = button(text, "Change", None, ButtonStyle::Link, None, None);
        let path_x = cx + ICON + GRID;
        let path_w = text.measure(&cfg.output.folder, Font::Control).min((w - PAD - path_x - bw - 2.0).max(0.0));
        b.label(Rect::new(path_x, y, path_w, ROW_H), cfg.output.folder.clone(), Font::Control, Align::Leading, TEXT);
        // The link's own padding stands in for the 8 DIP gap.
        b.push(Rect::new(path_x + path_w + 2.0, y + GRID, bw, CONTROL_H), Some(Id::ChangeFolder), true, kind);
        y += ROW_H;

        y = self.build_updates(b, text, y);

        let content_h = y + GRID - viewport.y;
        let scroll_max = (content_h - viewport.h).max(0.0);
        b.unscrolled();
        scrollbar(b, w, viewport, content_h, scroll.min(scroll_max), scroll_max);

        // Footer, outside the scroll area so Apply is always reachable.
        b.fill(Rect::new(PAD, footer_top, w - 2.0 * PAD, 1.0), 0.0, LINE);
        let row = Rect::new(PAD, footer_top + 1.0 + 14.0, 0.0, CONTROL_H);
        let can_apply = self.dirty() || self.length_edit.is_some();
        let can_revert = self.draft.is_some() || self.length_edit.is_some() || self.capture.is_some();
        let (aw, kind) = button(text, "Apply", None, ButtonStyle::Primary, None, None);
        b.push(Rect { w: aw, ..row }, Some(Id::Apply), can_apply, kind);
        let (rw, kind) = button(text, "Revert", None, ButtonStyle::Secondary, None, None);
        let revert = Rect { x: row.x + aw + GRID, w: rw, ..row };
        b.push(revert, Some(Id::Revert), can_revert, kind);

        // Then, left to right: the last apply's result (or "Unsaved
        // changes"), and the note, dropped if it doesn't fit.
        let status = match &self.status {
            Some(Status::Error(e)) => Some((e.clone(), RED)),
            Some(Status::Info(i)) => Some((i.clone(), TEXT_SECONDARY)),
            None if self.dirty() => Some(("Unsaved changes".to_string(), ACCENT_TEXT)),
            None => None,
        };
        let mut x = revert.right() + 2.0 * GRID;
        let right = w - PAD;
        if let Some((s, color)) = status {
            let sw = text.measure(&s, Font::Caption).min((right - x).max(0.0));
            b.label(Rect { x, w: sw, ..row }, s, Font::Caption, Align::Leading, color);
            x += sw + 2.0 * GRID;
        }
        let note = "Applying restarts the replay buffer.";
        let nw = text.measure(note, Font::Caption);
        if x + nw <= right {
            b.label(Rect { x, w: nw, ..row }, note, Font::Caption, Align::Leading, TEXT_TERTIARY);
        }
        scroll_max
    }

    /// About and Updates: the version, the automatic check toggle, and the
    /// check and install buttons with their status. Returns the y below.
    fn build_updates(&self, b: &mut Builder, text: &Text, mut y: f32) -> f32 {
        let (w, _) = self.size;
        let cx = CONTROL_X;
        let control_w = (w - PAD - cx).max(0.0);
        let cfg = self.settings();
        let update = &self.model.update;
        let row_label = |b: &mut Builder, y: f32, s: &str| {
            b.label(Rect::new(PAD, y, LABEL_W - GRID, ROW_H), s, Font::Body, Align::Leading, TEXT_SECONDARY);
        };
        let line = |b: &mut Builder, y: &mut f32, s: String, color: Color| {
            b.label(Rect::new(cx, *y, control_w, 16.0), s, Font::Caption, Align::Leading, color);
            *y += 16.0;
        };

        row_label(b, y, "About");
        let version = format!("rewind {}", crate::update::CURRENT_VERSION);
        b.label(Rect::new(cx, y, control_w, ROW_H), version, Font::Control, Align::Leading, TEXT);
        y += ROW_H;

        // The automatic check is a setting like the others: Apply saves it
        // (without restarting capture).
        row_label(b, y, "Updates");
        let label = "Check automatically";
        let tw = TOGGLE_W + GRID + text.measure(label, Font::Control);
        b.push(
            Rect::new(cx, y + GRID, tw, CONTROL_H),
            Some(Id::AutoUpdate),
            true,
            Kind::Toggle { label: label.into(), on: cfg.updates.check_automatically },
        );
        let help_x = cx + tw + 2.0 * GRID;
        b.label(
            Rect::new(help_x, y, (w - PAD - help_x).max(0.0), ROW_H),
            "Once at startup and once a day. Nothing installs until you click Update.",
            Font::Caption,
            Align::Leading,
            TEXT_TERTIARY,
        );
        y += ROW_H;

        // [Update to X.Y.Z] [Check for updates]  status
        let mut x = cx;
        let recording = self.model.recording.is_some();
        if let Some(release) = &update.available {
            let (bw, kind) = button(text, &format!("Update to {}", release.version), None, ButtonStyle::Primary, None, None);
            let enabled = !recording && !update.busy();
            b.push(Rect::new(x, y + GRID, bw, CONTROL_H), Some(Id::InstallUpdate), enabled, kind);
            x += bw + GRID;
        }
        let (bw, kind) = button(text, "Check for updates", None, ButtonStyle::Secondary, None, None);
        b.push(Rect::new(x, y + GRID, bw, CONTROL_H), Some(Id::CheckUpdates), !update.busy(), kind);
        x += bw + 2.0 * GRID;
        if let Some((status, tone)) = update.status_line() {
            let color = match tone {
                Tone::Normal => TEXT_SECONDARY,
                Tone::Good => ACCENT_TEXT,
                Tone::Error => RED,
            };
            b.label(Rect::new(x, y, (w - PAD - x).max(0.0), ROW_H), status, Font::Caption, Align::Leading, color);
        }
        y += ROW_H - 6.0;

        let details = update.error_details();
        for d in &details {
            line(b, &mut y, d.to_string(), AMBER);
        }
        if let Some(release) = &update.available {
            if let Some(summary) = release.summary() {
                line(b, &mut y, format!("What's new: {summary}"), TEXT_SECONDARY);
            }
            if recording {
                line(b, &mut y, "Stop the recording to update. rewind never updates during a recording.".into(), AMBER);
            } else {
                line(
                    b,
                    &mut y,
                    "Updating restarts rewind, which clears the replay buffer. Save a clip first if you need it.".into(),
                    TEXT_TERTIARY,
                );
            }
        }
        y + 6.0
    }

    /// The running buffer, e.g. "Replay buffer: SSD (2.8 GB file) · 14.2 GB
    /// written today, 3.1 GB this session", or its RAM size in memory mode.
    fn storage_line(&self) -> Option<(String, Color)> {
        let s = &self.model.storage;
        if !s.running {
            return None;
        }
        let written = format!(
            "{} written today, {} this session",
            format::bytes(s.written_today),
            format::bytes(s.written_session)
        );
        Some(if s.on_disk {
            (format!("Replay buffer: SSD ({} file) \u{b7} {written}", format::bytes(s.size_bytes)), TEXT_SECONDARY)
        } else if s.fallback {
            (format!("Replay buffer: Memory (up to {}) while the SSD can't be used", format::bytes(s.size_bytes)), AMBER)
        } else if s.written_session > 0 {
            (format!("Replay buffer: Memory (up to {}) \u{b7} {written}", format::bytes(s.size_bytes)), TEXT_SECONDARY)
        } else {
            (format!("Replay buffer: Memory (up to {})", format::bytes(s.size_bytes)), TEXT_SECONDARY)
        })
    }

    /// The buffer estimate under the replay length, recomputed from the draft.
    fn ram_lines(&self) -> Vec<(String, Color)> {
        let cfg = self.settings();
        let ram = self.model.system_ram_mb;
        let estimate = format::megabytes(cfg.estimated_buffer_mb());
        if cfg.storage().is_ok_and(|s| s == ReplayStorage::Disk) {
            let file = format::megabytes(cfg.disk_buffer_mb());
            return vec![(format!("Holds about {estimate}, in a {file} file on the SSD."), TEXT_SECONDARY)];
        }
        if ram == 0 {
            return vec![(format!("Uses about {estimate} of RAM."), TEXT_SECONDARY)];
        }
        let fits = cfg.effective_replay_seconds(ram);
        if fits >= cfg.replay.seconds {
            return vec![(format!("Uses about {estimate} of RAM ({} installed).", format::installed_ram(ram)), TEXT_SECONDARY)];
        }
        // Not blocking: the app still runs, with a shorter buffer.
        let why = if cfg.replay.max_ram_mb == 0 {
            "Needs more RAM than rewind will use (half of this PC's).".to_string()
        } else {
            format!("Needs more RAM than the {} limit set in rewind.toml.", format::megabytes(cfg.replay.max_ram_mb as u64))
        };
        vec![
            (why, AMBER),
            (format!("It will hold about {}; lower the bitrate or the length.", format::short_length(fits as u64)), AMBER),
        ]
    }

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
            if state.focus {
                if let Kind::Card { .. } = item.kind {
                    // Clipster draws a card's focus inside the thumbnail.
                    t.stroke_round(item.rect.outset(-1.0), THUMB_RADIUS - 1.0, 2.0, FOCUS);
                } else {
                    // A 2px ring 2px outside, like `outline-offset: 2px`.
                    t.stroke_round(item.rect.outset(3.0), RADIUS + 3.0, 2.0, FOCUS);
                }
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
            Kind::Glyph { icon, color } => paint_icon(t, *icon, r, *color),
            Kind::Notice { lines } => {
                t.fill_round(r, RADIUS, AMBER.with_alpha(0.12));
                for (i, line) in lines.iter().enumerate() {
                    let lr = Rect::new(r.x + 10.0, r.y + 7.0 + 16.0 * i as f32, r.w - 20.0, 16.0);
                    t.text(text, line, lr, Font::Caption, Align::Leading, AMBER);
                }
            }
            Kind::Chip { dot, parts } => {
                t.fill_round(r, RADIUS, CARD);
                let mut x = r.x + 10.0;
                if let Some(c) = dot {
                    t.circle(x + DOT / 2.0, r.center_y(), DOT / 2.0, *c);
                    x += DOT + 6.0;
                }
                for (s, c, w) in parts {
                    t.text(text, s, Rect { x, w: w + 1.0, ..r }, Font::Caption, Align::Leading, *c);
                    x += w + 6.0;
                }
            }
            Kind::Button { label, label_w, hint, style, dot, icon } => {
                paint_button(t, text, r, s, *style, label, *label_w, hint.as_ref(), *dot, *icon);
            }
            Kind::IconButton { icon, framed } => {
                let k = if s.enabled { 1.0 } else { DISABLED };
                let fg = if *framed {
                    raised(t, r, RADIUS, face(s).fade(k), HAIRLINE.fade(k), k);
                    TEXT
                } else {
                    // A bare icon button gets a veil on hover only.
                    if s.pressed {
                        t.fill_round(r, RADIUS, Color::white(0.12));
                    } else if s.hover {
                        t.fill_round(r, RADIUS, Color::white(0.08));
                    }
                    if s.hover { TEXT } else { TEXT_SECONDARY }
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
            Kind::Toggle { label, on } => {
                let track = Rect::new(r.x, r.center_y() - TOGGLE_H / 2.0, TOGGLE_W, TOGGLE_H);
                let bg = match (*on, s.pressed, s.hover) {
                    (true, true, _) => ACCENT_PRESSED,
                    (true, false, true) => ACCENT_HOVER,
                    (true, false, false) => ACCENT,
                    (false, true, _) => Color::white(0.26),
                    (false, false, true) => Color::white(0.22),
                    (false, false, false) => Color::white(0.16),
                };
                t.halo(track, TOGGLE_H / 2.0);
                t.fill_round(track, TOGGLE_H / 2.0, bg);
                let knob_x = if *on { track.right() - 9.0 } else { track.x + 9.0 };
                t.circle(knob_x, track.center_y(), 7.0, Color::rgb(0xf2, 0xf2, 0xf2));
                let lr = Rect { x: track.right() + GRID, w: r.w - TOGGLE_W - GRID, ..r };
                t.text(text, label, lr, Font::Control, Align::Leading, TEXT);
            }
            Kind::Field { text: value, text_w, placeholder, active, selected } => {
                if *selected {
                    raised(t, r, RADIUS, if s.hover { FACE_HOVER } else { FACE }, HAIRLINE, 1.0);
                } else {
                    field_well(t, r, s.hover && !*active);
                }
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
            Kind::Dropdown { label, open } => {
                let bg = if *open { FACE_PRESSED } else { face(s) };
                raised(t, r, RADIUS, bg, HAIRLINE, 1.0);
                let inner = Rect { x: r.x + BUTTON_INSET, w: (r.w - BUTTON_INSET - CHEVRON_SPACE).max(0.0), ..r };
                t.text(text, label, inner, Font::Control, Align::Leading, TEXT);
                let chevron = Rect::new(r.right() - 8.0 - ICON, r.center_y() - ICON / 2.0, ICON, ICON);
                paint_icon(t, Icon::Chevron, chevron, if *open || s.hover { TEXT } else { TEXT_SECONDARY });
            }
            Kind::Popover { scroll: (first, rows, total) } => {
                // A soft shadow (Clipster's `--shadow`), stepped since
                // Direct2D has no cheap blur, then the halo, the float
                // surface and its hairline.
                for i in 1..=4 {
                    let d = 2.0 * i as f32;
                    t.fill_round(r.outset(d).offset_y(4.0), RADIUS + d, Color::black(0.05));
                }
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
            Kind::MenuRow { label, selected, highlighted } => {
                if *highlighted {
                    t.fill_round(r, RADIUS, Color::white(if s.pressed { 0.12 } else { 0.08 }));
                }
                let check = Rect::new(r.x + MENU_ROW_INSET, r.center_y() - ICON / 2.0, ICON, ICON);
                if *selected {
                    paint_icon(t, Icon::Check, check, ACCENT_TEXT);
                }
                let lx = check.right() + MENU_CHECK_GAP;
                let lr = Rect { x: lx, w: (r.right() - MENU_ROW_INSET - lx).max(0.0), ..r };
                t.text(text, label, lr, Font::Body, Align::Leading, TEXT);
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
struct State {
    hover: bool,
    pressed: bool,
    focus: bool,
    enabled: bool,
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

/// The sunken-looking (but flat) background of an input field.
fn field_well(t: &Target, r: Rect, hover: bool) {
    t.fill_round(r, RADIUS, Color::white(if hover { 0.12 } else { 0.08 }));
}

/// The focused-field border: 1px of focus colour at 70%, and a soft 2px
/// ring outside it (`box-shadow: 0 0 0 2px`).
fn focus_border(t: &Target, r: Rect) {
    t.stroke_round(r.outset(1.0), RADIUS + 1.0, 2.0, FOCUS.with_alpha(0.18));
    t.border(r, RADIUS, FOCUS.with_alpha(0.7));
}

/// Icons are 16 DIPs, centred in `r`, drawn with Clipster's 2-unit stroke
/// on a 24-unit grid (1.33 DIPs).
fn paint_icon(t: &Target, icon: Icon, r: Rect, c: Color) {
    let (cx, cy) = (r.x + r.w / 2.0, r.center_y());
    let stroke = ICON / 12.0;
    let d = ICON / 4.0; // the SVGs' 6..18 span
    match icon {
        Icon::Close => {
            t.icon_line(cx - d, cy - d, cx + d, cy + d, stroke, c);
            t.icon_line(cx - d, cy + d, cx + d, cy - d, stroke, c);
        }
        Icon::Minus => t.icon_line(cx - d, cy, cx + d, cy, stroke, c),
        Icon::Plus => {
            t.icon_line(cx - d, cy, cx + d, cy, stroke, c);
            t.icon_line(cx, cy - d, cx, cy + d, stroke, c);
        }
        Icon::Folder => t.folder(cx - ICON / 2.0, cy - ICON / 2.0, ICON, c),
        // Clipster's select chevron, `M6 9l6 6 6-6`.
        Icon::Chevron => {
            let u = ICON / 24.0;
            t.icon_line(cx - 6.0 * u, cy - 3.0 * u, cx, cy + 3.0 * u, stroke, c);
            t.icon_line(cx, cy + 3.0 * u, cx + 6.0 * u, cy - 3.0 * u, stroke, c);
        }
        // `M5 12l5 5L20 7`.
        Icon::Check => {
            let u = ICON / 24.0;
            t.icon_line(cx - 7.0 * u, cy, cx - 2.0 * u, cy + 5.0 * u, stroke, c);
            t.icon_line(cx - 2.0 * u, cy + 5.0 * u, cx + 8.0 * u, cy - 5.0 * u, stroke, c);
        }
    }
}

/// Width of a hotkey field holding `keys`: 9 on each side, chips separated
/// by a "+" with 4 either side.
fn hotkey_width(keys: &[(String, f32)], plus_w: f32) -> f32 {
    let chips: f32 = keys.iter().map(|(_, w)| w + 2.0 * KEY_INSET).sum();
    18.0 + chips + (plus_w + 8.0) * keys.len().saturating_sub(1) as f32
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
            let bg = if s.pressed {
                ACCENT_PRESSED
            } else if s.hover {
                ACCENT_HOVER
            } else {
                ACCENT
            };
            raised(t, r, RADIUS, bg.fade(k), ACCENT_BORDER.fade(k), k);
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

/// A thin indicator in the panel's right gutter (6 DIPs from the edge of a
/// panel `panel_w` wide) when a viewport's content overflows.
fn scrollbar(b: &mut Builder, panel_w: f32, viewport: Rect, content_h: f32, scroll: f32, scroll_max: f32) {
    if scroll_max <= 0.0 || content_h <= 0.0 {
        return;
    }
    let track = Rect::new(panel_w - 10.0, viewport.y + GRID, 4.0, (viewport.h - 2.0 * GRID).max(0.0));
    let thumb_h = (track.h * viewport.h / content_h).clamp(24.0_f32.min(track.h), track.h);
    let y = track.y + (track.h - thumb_h) * (scroll / scroll_max);
    b.fill(Rect { y, h: thumb_h, ..track }, 2.0, Color::white(0.18));
}
