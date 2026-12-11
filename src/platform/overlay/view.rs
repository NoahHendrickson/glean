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
//! the panel, 8 between related controls, 40 per settings row; control
//! internals use Clipster's exact paddings (10 in buttons, 2 in segmented
//! controls).
//!
//! Settings show no standing help text: choices explain themselves in
//! their dropdown's list, and the only lines under a row are errors,
//! warnings that need action, and status the user acts on.

use std::path::PathBuf;

use super::format;
use super::panel::{DeviceKind, FPS_CHOICES, HotkeyField, Id, LENGTH_PRESETS, Panel, Select, Status, Tab};
use super::render::{Target, Text};
use super::theme::*;
use super::thumbnails::Thumbnails;
use crate::config::ReplayStorage;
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

pub use crate::icons::Icon;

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
    /// An icon on its own, not interactive, as big as its rectangle's
    /// shorter side.
    Glyph {
        icon: Icon,
        color: Color,
    },
    /// Warning lines on an amber banner.
    Notice {
        lines: Vec<String>,
    },
    /// A status chip in the header: a dot or an icon, then text runs.
    Chip {
        dot: Option<Color>,
        icon: Option<Icon>,
        parts: Vec<(String, Color, f32)>,
    },
    /// A value shown in a control's shape but not editable: the capture
    /// resolution, at 40%.
    ReadOnly {
        text: String,
    },
    /// A floating explanation shown while its control is hovered or
    /// focused.
    Tooltip {
        lines: Vec<String>,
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
    /// A switch on its own; the row label names it.
    Toggle {
        on: bool,
    },
    /// The custom replay length field.
    Field {
        text: String,
        text_w: f32,
        placeholder: bool,
        /// Being typed into.
        active: bool,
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
        /// An amber ring around it: the choice can't be used right now.
        warn: bool,
    },
    /// The floating surface behind a dropdown's list. `scroll` is the
    /// visible part of the list as (first row, rows shown, rows in all).
    Popover {
        scroll: (usize, usize, usize),
    },
    /// A row in a dropdown's list, with an optional detail in tertiary
    /// text at its right.
    MenuRow {
        label: String,
        label_w: f32,
        detail: Option<String>,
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
    /// Where the open dropdown's button is on screen, for its list.
    dropdown_anchor: Option<Rect>,
    /// Rows the open dropdown's list has room for.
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

/// The header (logo, status, close) and its bottom hairline.
const HEADER_H: f32 = 64.0;
/// Space between the header, the notice banner and the tabs, and below
/// the tabs.
const TABS_GAP: f32 = 20.0;
const NOTICE_GAP: f32 = 24.0;
/// Status chips in the header: 8 padding beside a dot, 10 otherwise, 6
/// between runs.
const CHIP_GAP: f32 = 6.0;
/// Height of the fixed footer on the Settings tab: 24 above and below the
/// buttons.
const FOOTER_H: f32 = 24.0 + CONTROL_H + 24.0;
/// The footer's buttons and note are 12 apart.
const FOOTER_GAP: f32 = 12.0;
/// Settings label column width; controls start right after it.
const LABEL_W: f32 = 168.0;
const CONTROL_X: f32 = PAD + LABEL_W;
/// Every settings row, hotkeys included (Clipster's `.hk` height), with
/// its control centred: 4 above and below. Rows are 8 apart.
const ROW_H: f32 = 40.0;
const ROW_GAP: f32 = 8.0;
const CONTROL_DY: f32 = (ROW_H - CONTROL_H) / 2.0;
/// Section headings (Video, Audio, ...): 18 high, 8 above the first row.
const HEADING_H: f32 = 18.0;
const HEADING_GAP: f32 = 8.0;
/// Sections are split by a hairline, inset 16 from the panel's sides, in
/// the middle of a 24-high band with a row gap either side.
const DIVIDER_INSET: f32 = PAD - GRID;
const DIVIDER_BAND: f32 = 24.0;
/// A line under a row (warnings, errors): 16 high, in the row gap after
/// it, with another gap after the last.
const LINE_H: f32 = 16.0;
const HOTKEY_FIELD_MIN_W: f32 = 136.0;
/// Settings dropdowns share one width; device pickers are wider, up to
/// `DROPDOWN_MAX_W`. The chevron sits 8 from the right edge with 8 before
/// it.
const SELECT_W: f32 = 220.0;
/// Short dropdowns (codec, replay buffer) and the read-only resolution
/// beside the codec.
const SHORT_SELECT_W: f32 = 104.0;
const READ_ONLY_W: f32 = 220.0;
/// Tooltips: 8 from their control, 10 padding beside the text, 6 above
/// and below.
const TOOLTIP_GAP: f32 = 8.0;
const TOOLTIP_INSET_X: f32 = 10.0;
const TOOLTIP_INSET_Y: f32 = 6.0;
const DROPDOWN_MAX_W: f32 = 380.0;
const CHEVRON_SPACE: f32 = 8.0 + ICON + 8.0;
/// Dropdown lists (Clipster's `.menu`): 4 padding, 28-high rows with 8
/// padding, a 16 DIP check column, and at least 168 wide. A list with
/// details is widened to fit its widest row, 24 between label and detail.
const MENU_PAD: f32 = 4.0;
const MENU_ROW_H: f32 = 28.0;
const MENU_ROW_INSET: f32 = 8.0;
const MENU_CHECK_GAP: f32 = 6.0;
const MENU_MIN_W: f32 = 168.0;
const MENU_DETAIL_GAP: f32 = 24.0;
/// Shown beside the custom length field while it is typed into. Short, so
/// it fits beside the presets, "Custom" and the field at the panel width.
const LENGTH_HINT: &str = "Like 3:30, 90s or 4m.";
/// Shown beside a hotkey field while it listens.
const CAPTURE_HINT: &str = "Press the new combination. Esc cancels.";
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

/// A status chip: an optional dot or icon, then text runs in their colours.
type Chip = (Option<Color>, Option<Icon>, Vec<(String, Color)>);

/// A section heading.
fn heading(b: &mut Builder, y: &mut f32, panel_w: f32, s: &str) {
    b.label(Rect::new(PAD, *y, panel_w - 2.0 * PAD, HEADING_H), s, Font::BodyMedium, Align::Leading, TEXT);
    *y += HEADING_H + HEADING_GAP;
}

/// The hairline between two sections. `y` is just past the last row's gap.
fn divider(b: &mut Builder, y: &mut f32, panel_w: f32) {
    let line_y = *y + (DIVIDER_BAND / 2.0).floor();
    b.fill(Rect::new(DIVIDER_INSET, line_y, panel_w - 2.0 * DIVIDER_INSET, 1.0), 0.0, HAIRLINE);
    *y += DIVIDER_BAND + ROW_GAP;
}

/// A settings row's name, in the label column.
fn row_label(b: &mut Builder, y: f32, s: &str) {
    b.label(Rect::new(PAD, y, LABEL_W - GRID, ROW_H), s, Font::Body, Align::Leading, TEXT_SECONDARY);
}

/// Status on the same line as a row's controls, from `x` to `right`.
fn status(b: &mut Builder, x: f32, row_y: f32, right: f32, s: String, color: Color) {
    b.label(Rect::new(x, row_y, (right - x).max(0.0), ROW_H), s, Font::Caption, Align::Leading, color);
}

/// Lines under the row whose gap ends at `y`, moving `y` below them.
fn lines(b: &mut Builder, y: &mut f32, x: f32, w: f32, lines: Vec<(String, Color)>) {
    if lines.is_empty() {
        return;
    }
    for (s, color) in lines {
        b.label(Rect::new(x, *y, w, LINE_H), s, Font::Caption, Align::Leading, color);
        *y += LINE_H;
    }
    *y += ROW_GAP;
}

/// The last two components of a folder path, as in "Videos\rewind".
fn short_folder(path: &str) -> String {
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    parts[parts.len().saturating_sub(2)..].join("\\")
}

impl Panel {
    /// Builds the item list and returns it with the active tab's maximum
    /// scroll offset and, while a dropdown is open, how many rows its list
    /// shows.
    pub fn build(&self, text: &Text) -> (Vec<Item>, f32, Option<usize>) {
        let mut b = Builder::default();
        let content_top = self.build_header(&mut b, text);
        let scroll_max = match self.tab {
            Tab::Clips => self.build_clips(&mut b, text, content_top),
            Tab::Settings => self.build_settings(&mut b, text, content_top),
        };
        // Last, so they draw over everything and the list is hit first.
        self.build_dropdown_list(&mut b, text);
        self.build_tooltip(&mut b, text);
        (b.items, scroll_max, b.dropdown_rows)
    }

    /// What a control's tooltip says, if it has one.
    fn tooltip(&self, id: Id) -> Option<Vec<String>> {
        match id {
            Id::PauseReplay => Some(vec![if self.model.replay_on { "Pause replay" } else { "Resume replay" }.into()]),
            Id::BufferInfo => self.storage_info().filter(|l| !l.is_empty()),
            _ => None,
        }
    }

    /// The tooltip of the control under the pointer, or of the focused one
    /// after keyboard navigation: below it, or above when there is no room,
    /// within the panel. None while a dropdown is open.
    fn build_tooltip(&self, b: &mut Builder, text: &Text) {
        if self.dropdown.is_some() {
            return;
        }
        let keyboard = self.focus.filter(|_| self.focus_visible);
        let Some((id, lines)) = self.hover.or(keyboard).and_then(|id| Some((id, self.tooltip(id)?))) else { return };
        // The control's rectangle as laid out; skip it if scrolled away.
        let Some(anchor) = b
            .items
            .iter()
            .find(|i| i.id == Some(id) && i.clip.is_none_or(|c| c.intersects(&i.rect)))
            .map(|i| i.rect)
        else {
            return;
        };
        let (w, h) = self.size;
        let text_w = lines.iter().map(|l| text.measure(l, Font::Caption)).fold(0.0, f32::max);
        let tw = (text_w + 1.0 + 2.0 * TOOLTIP_INSET_X).min(w - 2.0 * GRID);
        let th = LINE_H * lines.len() as f32 + 2.0 * TOOLTIP_INSET_Y;
        let below = anchor.bottom() + TOOLTIP_GAP;
        let y = if below + th <= h - GRID { below } else { anchor.y - TOOLTIP_GAP - th };
        let x = anchor.x.min(w - GRID - tw).max(GRID);
        b.push(Rect::new(x, y.max(GRID), tw, th), None, true, Kind::Tooltip { lines });
    }

    /// The open dropdown's list, below its button, or above it when there
    /// is more room there. Long lists show what fits and scroll.
    fn build_dropdown_list(&self, b: &mut Builder, text: &Text) {
        let (Some(d), Some(anchor)) = (self.dropdown, b.dropdown_anchor) else { return };
        let (w, h) = self.size;
        let choices = self.choices(d.select);
        let selected = self.chosen(d.select);
        let n = choices.len();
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

        // As wide as the button, or as the widest row with a detail (rows
        // without one ellipsise, as long device names do), within the panel.
        let measured: Vec<f32> = choices.iter().map(|c| text.measure(&c.label, Font::Body)).collect();
        let lead = MENU_ROW_INSET + ICON + MENU_CHECK_GAP;
        let widest = choices
            .iter()
            .zip(&measured)
            .filter_map(|(c, lw)| {
                let dw = text.measure(c.detail.as_deref()?, Font::Caption);
                // The label is drawn 1 wider than measured; see `MenuRow`.
                Some(2.0 * MENU_PAD + lead + lw + 1.0 + MENU_DETAIL_GAP + dw + MENU_ROW_INSET)
            })
            .fold(anchor.w.max(MENU_MIN_W), f32::max);
        let list_w = widest.min((w - GRID - anchor.x).max(anchor.w));

        let r = Rect::new(anchor.x, top.max(GRID), list_w, list_h(rows));
        b.push(r, None, true, Kind::Popover { scroll: (first, rows, n) });
        for (i, (c, label_w)) in choices.into_iter().zip(measured).enumerate().skip(first).take(rows) {
            let row = Rect::new(r.x + MENU_PAD, r.y + MENU_PAD + (i - first) as f32 * MENU_ROW_H, r.w - 2.0 * MENU_PAD, MENU_ROW_H);
            b.push(
                row,
                Some(Id::Choice(d.select, i)),
                true,
                Kind::MenuRow {
                    label: c.label,
                    label_w,
                    detail: c.detail,
                    selected: Some(i) == selected,
                    highlighted: i == d.highlight,
                },
            );
        }
    }

    /// Logo, status chips with the pause button, close; then the notice
    /// banner and the tabs. Returns where content starts.
    fn build_header(&self, b: &mut Builder, text: &Text) -> f32 {
        let (w, _) = self.size;
        let mid = HEADER_H / 2.0;
        b.push(Rect::new(PAD, mid - 12.0, 24.0, 24.0), None, true, Kind::Glyph { icon: Icon::Logo, color: TEXT });
        let name_w = text.measure("rewind", Font::ControlMedium);
        let name = Rect::new(PAD + 24.0 + GRID, mid - 16.0, name_w + 1.0, CONTROL_H);
        b.label(name, "rewind", Font::ControlMedium, Align::Leading, TEXT);

        // The close button's icon lines up with content at PAD.
        let close = Rect::new(w - PAD + GRID - CONTROL_H, mid - 16.0, CONTROL_H, CONTROL_H);
        b.push(close, Some(Id::Close), true, Kind::IconButton { icon: Icon::Close, framed: false });

        // A quiet link when a check found a new version; it leads to the
        // Updates section, where the update is installed.
        let mut right = close.x - 2.0 * GRID;
        if let Some(release) = &self.model.update.available {
            let (bw, kind) = button(text, &format!("Update available: {}", release.version), None, ButtonStyle::Link, None, None);
            let link = Rect::new(close.x - GRID - bw, close.y, bw, CONTROL_H);
            b.push(link, Some(Id::UpdateLink), true, kind);
            right = link.x - 2.0 * GRID;
        }

        // The pause button and the chips, centred in the panel. Chips that
        // don't fit between the name and the right side are dropped whole
        // (the game first), and the group moves right if it must.
        let left = name.right() + 2.0 * GRID;
        let mut chips: Vec<(f32, Kind)> = self
            .chips()
            .into_iter()
            .map(|(dot, icon, parts)| {
                let parts: Vec<(String, Color, f32)> = parts
                    .into_iter()
                    .map(|(s, c)| {
                        let w = text.measure(&s, Font::Caption);
                        (s, c, w)
                    })
                    .collect();
                let content = parts.iter().map(|p| p.2).sum::<f32>() + CHIP_GAP * parts.len().saturating_sub(1) as f32;
                let inset = if dot.is_some() { GRID } else { 10.0 };
                let width = inset
                    + dot.map_or(0.0, |_| DOT + CHIP_GAP)
                    + icon.map_or(0.0, |_| ICON + CHIP_GAP)
                    + content
                    + inset;
                (width.ceil(), Kind::Chip { dot, icon, parts })
            })
            .collect();
        let group_w = |chips: &[(f32, Kind)]| CONTROL_H + chips.iter().map(|(cw, _)| GRID + cw).sum::<f32>();
        while !chips.is_empty() && group_w(&chips) > right - left {
            chips.pop();
        }
        let mut x = ((w - group_w(&chips)) / 2.0).round().max(left);
        let icon = if self.model.replay_on { Icon::Pause } else { Icon::Play };
        b.push(Rect::new(x, close.y, CONTROL_H, CONTROL_H), Some(Id::PauseReplay), true, Kind::IconButton { icon, framed: true });
        x += CONTROL_H + GRID;
        for (cw, kind) in chips {
            b.push(Rect::new(x, close.y, cw, CONTROL_H), None, true, kind);
            x += cw + GRID;
        }
        b.fill(Rect::new(0.0, HEADER_H - 1.0, w, 1.0), 0.0, HAIRLINE);

        let mut y = HEADER_H;
        let notices = self.notice_lines();
        if !notices.is_empty() {
            let h = 14.0 + LINE_H * notices.len() as f32;
            let lines = notices.into_iter().map(str::to_string).collect();
            let banner = Rect::new(DIVIDER_INSET, y + NOTICE_GAP, w - 2.0 * DIVIDER_INSET, h);
            b.push(banner, None, true, Kind::Notice { lines });
            y = banner.bottom() + NOTICE_GAP - TABS_GAP;
        }

        y += TABS_GAP;
        let tabs = [(Tab::Clips, "Clips"), (Tab::Settings, "Settings")]
            .into_iter()
            .map(|(tab, label)| (Id::Tab(tab), label.to_string(), self.tab == tab))
            .collect();
        segmented(b, text, PAD, y, tabs);
        y + CONTROL_H + TABS_GAP
    }

    /// The status chips beside the pause button.
    fn chips(&self) -> Vec<Chip> {
        let m = &self.model;
        let mut chips = Vec::new();
        if m.replay_on {
            chips.push((
                Some(ACCENT),
                None,
                vec![
                    ("Replay ON".to_string(), TEXT),
                    (format!("{} of {}", format::clock(m.buffered), format::clock(m.buffer_max)), TEXT_TERTIARY),
                    // What the buffer holds right now, in RAM or on the SSD.
                    (format::bytes(m.buffer_bytes), TEXT_TERTIARY),
                ],
            ));
        } else {
            chips.push((Some(NEUTRAL_DOT), None, vec![("Replay paused".into(), TEXT)]));
        }
        if let Some(elapsed) = m.recording {
            chips.push((Some(RED), None, vec![("Recording".into(), TEXT), (format::clock(elapsed), TEXT_TERTIARY)]));
        }
        if let Some(game) = m.game.as_ref().filter(|g| !g.is_empty()) {
            chips.push((None, Some(Icon::Gameboy), vec![(game.clone(), TEXT)]));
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

        // "Recent clips in Videos\rewind · 48.2 GB", the size of every clip
        // in the folder, listed or not.
        let heading = Rect::new(PAD, row.bottom() + 20.0, 0.0, 16.0);
        let folder = short_folder(&crate::platform::paths::expand(&s.output.folder));
        let used = format!("\u{b7} {}", format::bytes(self.model.clips_bytes));
        let mut parts = vec![
            ("Recent clips", Font::BodyMedium, TEXT_SECONDARY),
            ("in", Font::Body, TEXT_TERTIARY),
            (folder.as_str(), Font::BodyMedium, TEXT),
        ];
        if self.model.clips_bytes > 0 {
            parts.push((used.as_str(), Font::Body, TEXT_TERTIARY));
        }
        let mut x = PAD;
        for (part, font, color) in parts {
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
        let right = w - PAD;
        let control_w = (right - cx).max(0.0);
        let select_w = SELECT_W.min(control_w);
        let control = |y: f32, width: f32| Rect::new(cx, y + CONTROL_DY, width, CONTROL_H);
        let pitch = ROW_H + ROW_GAP;
        let footer_top = h - FOOTER_H;
        let viewport = Rect::new(0.0, top - GRID, w, (footer_top - (top - GRID)).max(0.0));
        let scroll = self.scroll[1];
        b.scrolled(viewport, scroll);

        let mut y = top;
        heading(b, &mut y, w, "Video");

        // Frame rate: the choices, plus a value set by hand in rewind.toml
        // as one more (selected) segment.
        row_label(b, y, "Frame rate");
        let fps = cfg.video.fps;
        let mut choices: Vec<u32> = FPS_CHOICES.to_vec();
        if !choices.contains(&fps) {
            choices.push(fps);
        }
        let choices = choices.into_iter().map(|f| (Id::Fps(f), format!("{f} fps"), f == fps)).collect();
        segmented(b, text, cx, y + CONTROL_DY, choices);
        y += pitch;

        // Bitrate: - [value] +, the value in a raised box as wide as the
        // largest, so the + doesn't move.
        row_label(b, y, "Bitrate");
        let (min, max, _) = super::panel::BITRATE_RANGE;
        let v = cfg.video.bitrate_mbps;
        let down = control(y, CONTROL_H);
        b.push(down, Some(Id::BitrateDown), v > min, Kind::IconButton { icon: Icon::Minus, framed: true });
        let value_w = (text.measure(&format!("{max} Mbps"), Font::Control) + 2.0 * 9.0).ceil();
        let value = Rect { x: down.right() + GRID, w: value_w, ..down };
        b.push(value, None, true, Kind::Segment { label: format!("{v} Mbps"), selected: true });
        let up = Rect { x: value.right() + GRID, ..down };
        b.push(up, Some(Id::BitrateUp), v < max, Kind::IconButton { icon: Icon::Plus, framed: true });
        y += pitch;

        // Codec, with the resolution being captured beside it (read-only:
        // rewind records the monitor as it is).
        row_label(b, y, "Codec");
        let codec = control(y, SHORT_SELECT_W);
        self.select(b, codec, Select::Codec, false);
        if !self.model.capture_label.is_empty() {
            let res = Rect { x: codec.right() + GRID, w: READ_ONLY_W.min((right - codec.right() - GRID).max(0.0)), ..codec };
            b.push(res, None, true, Kind::ReadOnly { text: self.model.capture_label.clone() });
        }
        y += pitch;

        // Replay buffer: SSD or Memory, and an info button whose tooltip
        // says what the running buffer is doing. When the SSD can't be
        // used, the dropdown gets an amber ring and the reason goes under
        // it.
        row_label(b, y, "Replay buffer");
        let list = control(y, SHORT_SELECT_W);
        let warning = self.storage_warning();
        self.select(b, list, Select::Storage, warning.is_some());
        if self.storage_info().is_some() {
            let info = Rect { x: list.right() + GRID, w: CONTROL_H, ..list };
            b.push(info, Some(Id::BufferInfo), true, Kind::IconButton { icon: Icon::Info, framed: true });
        }
        y += pitch;
        lines(b, &mut y, cx, control_w, warning.into_iter().map(|s| (s, AMBER)).collect());

        // Replay length: the presets and "Custom", which shows a field
        // right after the control (as does a saved length that isn't a
        // preset).
        row_label(b, y, "Replay length");
        let secs = cfg.replay.seconds;
        let custom = self.length_field_shown();
        let choices = LENGTH_PRESETS
            .iter()
            .map(|&p| (Id::Length(p), format::short_length(p as u64), secs == p && !custom))
            .chain([(Id::LengthCustom, "Custom".to_string(), custom)])
            .collect();
        let seg_w = segmented(b, text, cx, y + CONTROL_DY, choices);
        let list = control(y, seg_w);
        let mut below = self.ram_lines();
        if custom {
            let editing = self.length_edit.is_some();
            let current = format::clock_secs(cfg.replay.seconds as u64);
            let (field_text, placeholder) = match &self.length_edit {
                Some(t) if t.is_empty() => (if self.custom_length() { current } else { "3:30".to_string() }, true),
                Some(t) => (t.clone(), false),
                None => (current, false),
            };
            let measured = text.measure(&field_text, Font::Control);
            let text_w = if placeholder { 0.0 } else { measured };
            let field = Rect {
                x: list.right() + GRID,
                w: (measured + 2.0 * BUTTON_INSET + 2.0).max(96.0),
                ..list
            };
            b.push(field, Some(Id::LengthField), true, Kind::Field { text: field_text, text_w, placeholder, active: editing });
            // While typing: the format, or what is wrong, beside the field;
            // under it only if it doesn't fit there.
            let note = match &self.length_error {
                Some(e) => Some((e.clone(), RED)),
                None if editing => Some((LENGTH_HINT.to_string(), TEXT_TERTIARY)),
                None => None,
            };
            if let Some((s, color)) = note {
                let x = field.right() + 2.0 * GRID;
                if x + text.measure(&s, Font::Caption) <= right {
                    status(b, x, y, right, s, color);
                } else {
                    below.insert(0, (s, color));
                }
            }
        }
        y += pitch;
        lines(b, &mut y, cx, control_w, below);

        divider(b, &mut y, w);
        heading(b, &mut y, w, "Audio");

        // Track layouts, for replay clips and for recordings.
        for (label, select) in [("Clip audio", Select::ClipAudio), ("Recording audio", Select::RecordingAudio)] {
            row_label(b, y, label);
            self.select(b, control(y, control_w.min(DROPDOWN_MAX_W)), select, false);
            y += pitch;
        }

        for kind in DeviceKind::ALL {
            row_label(b, y, kind.label());
            self.select(b, control(y, control_w.min(DROPDOWN_MAX_W)), Select::Device(kind), false);
            y += pitch;
        }

        // Hotkeys: the action in the label column, its keys at CONTROL_X.
        divider(b, &mut y, w);
        heading(b, &mut y, w, "Hotkeys");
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
        for (field, keys) in fields {
            row_label(b, y, field.label());
            let r = control(y, field_w);
            let capturing = self.capture == Some(field);
            b.push(r, Some(Id::Hotkey(field)), true, Kind::Hotkey { keys, plus_w, active: capturing });
            let default = field.default_value();
            if capturing {
                status(b, r.right() + 2.0 * GRID, y, right, CAPTURE_HINT.into(), TEXT_TERTIARY);
            } else if field.get(cfg) != default {
                let (bw, kind) = button(text, &format!("Reset to {default}"), None, ButtonStyle::Link, None, None);
                b.push(Rect { x: r.right() + GRID, w: bw, ..r }, Some(Id::HotkeyReset(field)), true, kind);
            }
            y += pitch;
        }
        let mut problems: Vec<(String, Color)> = Vec::new();
        if let Some(e) = &self.hotkey_error {
            problems.push((e.clone(), RED));
        }
        problems.extend(self.hotkey_notices().into_iter().map(|n| (n.to_string(), AMBER)));
        lines(b, &mut y, cx, control_w, problems);

        // Clips folder, no heading: a well holding the glyph, the path and
        // "Change" as a link.
        divider(b, &mut y, w);
        row_label(b, y, "Folder");
        let well = control(y, 0.0);
        let (bw, kind) = button(text, "Change", None, ButtonStyle::Link, None, None);
        let path_x = well.x + 6.0 + ICON + 4.0;
        let path_room = (right - path_x - GRID - bw - 6.0).max(0.0);
        let path_w = (text.measure(&cfg.output.folder, Font::Control) + 1.0).min(path_room);
        let well = Rect { w: path_x + path_w + GRID + bw + 6.0 - well.x, ..well };
        b.fill(well, RADIUS, CARD);
        b.push(Rect::new(well.x + 6.0, well.center_y() - ICON / 2.0, ICON, ICON), None, true, Kind::Glyph {
            icon: Icon::Folder,
            color: TEXT_SECONDARY,
        });
        b.label(Rect { x: path_x, w: path_w, ..well }, cfg.output.folder.clone(), Font::Control, Align::Leading, TEXT);
        b.push(Rect { x: path_x + path_w + GRID, w: bw, ..well }, Some(Id::ChangeFolder), true, kind);
        y += pitch;

        // Which monitor the overlay opens on, and where the "Clip saved"
        // card shows (on a monitor that isn't recorded).
        divider(b, &mut y, w);
        heading(b, &mut y, w, "Screens");
        row_label(b, y, "Overlay opens on");
        self.select(b, control(y, select_w), Select::OverlayMonitor, false);
        y += pitch;
        row_label(b, y, "Saved notice");
        self.select(b, control(y, select_w), Select::Notice, false);
        y += pitch;

        divider(b, &mut y, w);
        heading(b, &mut y, w, "About");
        y = self.build_updates(b, text, y);

        let content_h = y + GRID - viewport.y;
        let scroll_max = (content_h - viewport.h).max(0.0);
        b.unscrolled();
        scrollbar(b, w, viewport, content_h, scroll.min(scroll_max), scroll_max);

        // Footer, outside the scroll area so Save is always reachable.
        let row = Rect::new(PAD, footer_top + (FOOTER_H - CONTROL_H) / 2.0, 0.0, CONTROL_H);
        let can_apply = self.dirty() || self.length_edit.is_some();
        let can_revert = self.draft.is_some() || self.length_edit.is_some() || self.capture.is_some();
        let (aw, kind) = button(text, "Save", None, ButtonStyle::Primary, None, None);
        b.push(Rect { w: aw, ..row }, Some(Id::Apply), can_apply, kind);
        let (rw, kind) = button(text, "Revert", None, ButtonStyle::Secondary, None, None);
        let revert = Rect { x: row.x + aw + FOOTER_GAP, w: rw, ..row };
        b.push(revert, Some(Id::Revert), can_revert, kind);

        // Then, left to right: the last save's result (or "Unsaved
        // changes"), and the note, dropped if it doesn't fit.
        let status = match &self.status {
            Some(Status::Error(e)) => Some((e.clone(), RED)),
            Some(Status::Info(i)) => Some((i.clone(), TEXT_SECONDARY)),
            None if self.dirty() => Some(("Unsaved changes".to_string(), ACCENT_TEXT)),
            None => None,
        };
        let mut x = revert.right() + FOOTER_GAP;
        if let Some((s, color)) = status {
            let sw = text.measure(&s, Font::Caption).min((right - x).max(0.0));
            b.label(Rect { x, w: sw, ..row }, s, Font::Caption, Align::Leading, color);
            x += sw + 2.0 * GRID;
        }
        let note = "Saving restarts the replay buffer.";
        let nw = text.measure(note, Font::Caption);
        if x + nw <= right {
            b.label(Rect { x, w: nw, ..row }, note, Font::Caption, Align::Leading, TEXT_TERTIARY);
        }
        scroll_max
    }

    /// A dropdown's button. The open one is where its list is placed.
    fn select(&self, b: &mut Builder, r: Rect, select: Select, warn: bool) {
        let open = self.dropdown.is_some_and(|d| d.select == select);
        if open {
            b.dropdown_anchor = Some(r.offset_y(b.dy));
        }
        b.push(r, Some(Id::Select(select)), true, Kind::Dropdown { label: self.select_label(select), open, warn });
    }

    /// The About section's rows: the version with the check and install
    /// buttons and their status, then the automatic check. Returns the y
    /// below.
    fn build_updates(&self, b: &mut Builder, text: &Text, mut y: f32) -> f32 {
        let (w, _) = self.size;
        let cx = CONTROL_X;
        let right = w - PAD;
        let control_w = (right - cx).max(0.0);
        let cfg = self.settings();
        let update = &self.model.update;

        // rewind X.Y.Z  [Update to X.Y.Z] [Check for updates]  status
        row_label(b, y, "Version");
        let version = format!("rewind {}", crate::update::CURRENT_VERSION);
        let vw = text.measure(&version, Font::Control);
        b.label(Rect::new(cx, y, vw + 1.0, ROW_H), version, Font::Control, Align::Leading, TEXT);
        let mut x = cx + vw + 2.0 * GRID;
        let recording = self.model.recording.is_some();
        if let Some(release) = &update.available {
            let (bw, kind) = button(text, &format!("Update to {}", release.version), None, ButtonStyle::Primary, None, None);
            let enabled = !recording && !update.busy();
            b.push(Rect::new(x, y + CONTROL_DY, bw, CONTROL_H), Some(Id::InstallUpdate), enabled, kind);
            x += bw + GRID;
        }
        let (bw, kind) = button(text, "Check for updates", None, ButtonStyle::Secondary, None, None);
        b.push(Rect::new(x, y + CONTROL_DY, bw, CONTROL_H), Some(Id::CheckUpdates), !update.busy(), kind);
        x += bw + 2.0 * GRID;
        // Work in progress, an update, or an error. "Up to date" (the only
        // quiet status that isn't work in progress) shows only briefly.
        let shown = update
            .status_line()
            .filter(|(_, tone)| *tone != Tone::Normal || update.busy() || self.show_up_to_date());
        if let Some((s, tone)) = shown {
            let color = match tone {
                Tone::Normal => TEXT_SECONDARY,
                Tone::Good => ACCENT_TEXT,
                Tone::Error => RED,
            };
            status(b, x, y, right, s, color);
        }
        y += ROW_H + ROW_GAP;

        let mut below: Vec<(String, Color)> = update.error_details().into_iter().map(|d| (d.to_string(), AMBER)).collect();
        if let Some(release) = &update.available {
            if let Some(summary) = release.summary() {
                below.push((format!("What's new: {summary}"), TEXT_SECONDARY));
            }
            below.push(if recording {
                ("Stop the recording to update. rewind never updates during a recording.".into(), AMBER)
            } else {
                ("Updating restarts rewind, which clears the replay buffer.".into(), TEXT_TERTIARY)
            });
        }
        lines(b, &mut y, cx, control_w, below);

        // A setting like the others: Save saves it (without restarting
        // capture).
        row_label(b, y, "Check automatically");
        let on = cfg.updates.check_automatically;
        b.push(Rect::new(cx, y + CONTROL_DY, TOGGLE_W, CONTROL_H), Some(Id::AutoUpdate), true, Kind::Toggle { on });
        y + ROW_H + ROW_GAP
    }

    /// What the running buffer is doing, for the info button's tooltip:
    /// "2.4 GB SSD file", then "14.2 GB written today, 3.1 GB this
    /// session" once anything was written. None while it isn't running.
    fn storage_info(&self) -> Option<Vec<String>> {
        let s = &self.model.storage;
        if !s.running {
            return None;
        }
        let size = format::bytes(s.size_bytes);
        let mut lines = vec![if s.on_disk { format!("{size} SSD file") } else { format!("Up to {size} of RAM") }];
        if s.on_disk || s.written_session > 0 {
            lines.push(format!(
                "{} written today, {} this session",
                format::bytes(s.written_today),
                format::bytes(s.written_session)
            ));
        }
        Some(lines)
    }

    /// Shown in amber under the replay buffer: the SSD was chosen but
    /// can't be used.
    fn storage_warning(&self) -> Option<String> {
        let s = &self.model.storage;
        (s.running && s.fallback)
            .then(|| format!("The buffer is in RAM (up to {}) while the SSD can't be used.", format::bytes(s.size_bytes)))
    }

    /// Warnings under the replay length, recomputed from the draft: a RAM
    /// buffer that won't hold the whole length.
    fn ram_lines(&self) -> Vec<(String, Color)> {
        let cfg = self.settings();
        let ram = self.model.system_ram_mb;
        if ram == 0 || cfg.storage().is_ok_and(|s| s == ReplayStorage::Disk) {
            return Vec::new();
        }
        let fits = cfg.effective_replay_seconds(ram);
        if fits >= cfg.replay.seconds {
            return Vec::new();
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
                // A 1px ring with a 1px gap, like `outline: 1px;
                // outline-offset: 1px`: the stroke is centred 1.5 out.
                let (shape, radius) = match item.kind {
                    Kind::Card { .. } => (item.rect, THUMB_RADIUS),
                    Kind::Toggle { .. } => (toggle_track(item.rect), TOGGLE_H / 2.0),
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
            Kind::Glyph { icon, color } => {
                let size = r.w.min(r.h);
                t.icon(*icon, r.x + (r.w - size) / 2.0, r.center_y() - size / 2.0, size, 2.0, *color);
            }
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
            Kind::Tooltip { lines } => {
                for i in 1..=3 {
                    let d = 2.0 * i as f32;
                    t.fill_round(r.outset(d).offset_y(3.0), RADIUS + d, Color::black(0.05));
                }
                t.halo(r, RADIUS);
                t.fill_round(r, RADIUS, FLOAT);
                t.border(r, RADIUS, HAIRLINE);
                for (i, line) in lines.iter().enumerate() {
                    let lr = Rect::new(r.x + TOOLTIP_INSET_X, r.y + TOOLTIP_INSET_Y + LINE_H * i as f32, r.w - 2.0 * TOOLTIP_INSET_X, LINE_H);
                    t.text(text, line, lr, Font::Caption, Align::Leading, if i == 0 { TEXT } else { TEXT_SECONDARY });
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
            Kind::Toggle { on } => {
                let track = toggle_track(r);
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
            Kind::Dropdown { label, open, warn } => {
                let bg = if *open { FACE_PRESSED } else { face(s) };
                raised(t, r, RADIUS, bg, HAIRLINE, 1.0);
                if *warn && !s.focus {
                    // Like the focus ring: 1px with a 1px gap.
                    t.stroke_round(r.outset(1.5), RADIUS + 1.5, 1.0, AMBER);
                }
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
            Kind::MenuRow { label, label_w, detail, selected, highlighted } => {
                if *highlighted {
                    t.fill_round(r, RADIUS, Color::white(if s.pressed { 0.12 } else { 0.08 }));
                }
                let check = Rect::new(r.x + MENU_ROW_INSET, r.center_y() - ICON / 2.0, ICON, ICON);
                if *selected {
                    paint_icon(t, Icon::Check, check, ACCENT_TEXT);
                }
                let lx = check.right() + MENU_CHECK_GAP;
                let end = r.right() - MENU_ROW_INSET;
                let Some(detail) = detail else {
                    t.text(text, label, Rect { x: lx, w: (end - lx).max(0.0), ..r }, Font::Body, Align::Leading, TEXT);
                    return;
                };
                // The label whole if it fits, then the detail at the right
                // in what is left, ellipsised.
                let lw = (label_w + 1.0).min(end - lx).max(0.0);
                t.text(text, label, Rect { x: lx, w: lw, ..r }, Font::Body, Align::Leading, TEXT);
                let dx = lx + lw + MENU_DETAIL_GAP;
                t.text(text, detail, Rect { x: dx, w: (end - dx).max(0.0), ..r }, Font::Caption, Align::Trailing, TEXT_TERTIARY);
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

/// A toggle's track, at the left of its rectangle and centred in it.
fn toggle_track(r: Rect) -> Rect {
    Rect::new(r.x, r.center_y() - TOGGLE_H / 2.0, TOGGLE_W, TOGGLE_H)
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

/// Icons are 16 DIPs, centred in `r`: Hugeicons paths (`crate::icons`)
/// with Clipster's 2-unit stroke on their 24-unit grid (1.33 DIPs), heavier
/// than the set's 1.5 so they aren't grey and soft at 100% scaling.
fn paint_icon(t: &Target, icon: Icon, r: Rect, c: Color) {
    let (cx, cy) = (r.x + r.w / 2.0, r.center_y());
    t.icon(icon, cx - ICON / 2.0, cy - ICON / 2.0, ICON, 2.0, c);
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
