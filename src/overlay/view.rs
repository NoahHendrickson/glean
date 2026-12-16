//! Layout and painting.
//!
//! `Panel::build` turns the model and UI state into a flat list of items
//! with final positions. `Panel::paint` draws that list, resolving hover,
//! pressed and focus states from the panel at paint time. Text is measured
//! during layout and the widths are stored in the items, so painting never
//! has to measure.
//!
//! The look follows Clipster's stylesheet (raised `.btn` faces, `.seg`
//! segmented controls, `kbd` pills, `.vcard` thumbnails) with a blue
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
use super::panel::{DeviceKind, HotkeyField, Id, Panel, Select, Status, Tab};
use super::render::{Target, Text};
use super::shadow::{LIST_SHADOW, TOOLTIP_SHADOW};
use super::theme::*;
use super::thumbnails::Thumbnails;
use crate::config::ReplayStorage;
use crate::max_bitrate::AUTO_RANGE_MBPS;
use crate::rate_control::RateControl;

pub struct Item {
    pub rect: Rect,
    /// The scroll viewport the item lives in. It is drawn and hit only
    /// inside it.
    pub clip: Option<Rect>,
    pub id: Option<Id>,
    pub enabled: bool,
    pub kind: Kind,
}

/// What an icon button is drawn on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IconFace {
    /// Nothing until hovered: the header's icons.
    Bare,
    /// A raised face, like `ButtonStyle::Secondary`.
    Raised,
    /// Accent fill, like `ButtonStyle::Primary`.
    Accent,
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
    /// An icon on its own, not interactive, as big as fits its rectangle,
    /// centred in it.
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
    /// The whole of a dropdown row's detail that was cut short, past the
    /// list on the side away from its button, drawn only while that row is
    /// highlighted.
    MenuTip {
        row: usize,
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
        face: IconFace,
    },
    /// One choice in a segmented control (the tabs, fps, replay length).
    Segment {
        label: String,
        selected: bool,
    },
    /// The replay length field.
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
        /// More of the choice after the label, in secondary text, and
        /// where it starts from the label's left (Auto's number in
        /// "Max: Auto (300 Mbps)").
        detail: Option<(String, f32)>,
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
        mark: Mark,
    },
    /// The feedback form's text box, drawn from the panel's state at paint
    /// time (see `textbox.rs`).
    TextBox {
        placeholder: &'static str,
    },
    /// A horizontal slider from 0 to 100: a track, accent-filled up to the
    /// raised round thumb. `dragging` while its thumb is held, wherever
    /// the pointer is.
    Slider {
        value: u8,
        dragging: bool,
    },
}

/// What a dropdown row shows before its label, in a 16 DIP column
/// (`NoColumn`: none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Nothing, with the column kept: the other values of a pick-one list.
    None,
    /// No column: an action in the settings menu, its label at the row's
    /// edge.
    NoColumn,
    /// The chosen value of a pick-one list.
    Check,
    /// An on/off setting in the settings menu, on or off.
    Checkbox(bool),
}

impl Mark {
    /// Where the row's label starts, from the row's left edge.
    fn lead(self) -> f32 {
        MENU_ROW_INSET + if self == Mark::NoColumn { 0.0 } else { ICON + MENU_CHECK_GAP }
    }
}

/// Collects items, applying the current scroll offset and viewport.
#[derive(Default)]
pub(super) struct Builder {
    pub(super) items: Vec<Item>,
    clip: Option<Rect>,
    dy: f32,
    /// Where the open dropdown's button is on screen, for its list.
    dropdown_anchor: Option<Rect>,
    /// Rows the open dropdown's list has room for.
    dropdown_rows: Option<usize>,
    /// Where the bug button is, for the feedback form under it.
    pub(super) feedback_anchor: Option<Rect>,
}

impl Builder {
    pub(super) fn push(&mut self, rect: Rect, id: Option<Id>, enabled: bool, kind: Kind) {
        self.items.push(Item { rect: rect.offset_y(self.dy), clip: self.clip, id, enabled, kind });
    }

    pub(super) fn label(&mut self, rect: Rect, text: impl Into<String>, font: Font, align: Align, color: Color) {
        self.push(rect, None, true, Kind::Label { text: text.into(), font, align, color });
    }

    pub(super) fn fill(&mut self, rect: Rect, radius: f32, color: Color) {
        self.push(rect, None, true, Kind::Fill { color, radius });
    }

    /// Enter a scroll viewport: items are offset by `-scroll` and clipped.
    pub(super) fn scrolled(&mut self, viewport: Rect, scroll: f32) {
        self.clip = Some(viewport);
        self.dy = -scroll;
    }

    pub(super) fn unscrolled(&mut self) {
        self.clip = None;
        self.dy = 0.0;
    }
}

// Control metrics, from Clipster's stylesheet.
/// Height of buttons, fields and segmented controls.
pub(super) const CONTROL_H: f32 = 32.0;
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
/// The logo in the header: the mark, 16 tall, and the wordmark 10 after
/// it, its capitals 12 tall and centred on the mark. The word is smaller
/// and further away than in the design's lockup, which is drawn for large
/// sizes, so it sits with the panel's 14 DIP text.
const LOGO_H: f32 = 16.0;
const WORD_CAP_H: f32 = 12.0;
const LOGO_GAP: f32 = 10.0;
/// The top of the header's buttons, and where the feedback form starts:
/// 4 DIPs under the bug button.
const HEADER_BUTTON_Y: f32 = HEADER_H / 2.0 - 16.0;
pub(super) const FORM_TOP: f32 = HEADER_BUTTON_Y + CONTROL_H + 4.0;
/// Space between the header, the notice banner and the tabs, and below
/// the tabs.
const TABS_GAP: f32 = 16.0;
const NOTICE_GAP: f32 = 16.0;
/// Status chips in the header: 8 padding beside a dot, 10 otherwise, 6
/// between runs.
const CHIP_GAP: f32 = 6.0;
/// Settings label column width; controls start right after it.
const LABEL_W: f32 = 168.0;
const CONTROL_X: f32 = PAD + LABEL_W;
/// Every settings row is as tall as its control; rows are 8 apart.
const ROW_H: f32 = CONTROL_H;
const ROW_GAP: f32 = 8.0;
const CONTROL_DY: f32 = (ROW_H - CONTROL_H) / 2.0;
/// Section headings (Video, Audio, ...): 16 high, 8 above the first row.
const HEADING_H: f32 = 16.0;
const HEADING_GAP: f32 = 8.0;
/// Sections are split by a hairline, inset 16 from the panel's sides, in
/// the middle of a 16-high band with a row gap either side.
const DIVIDER_INSET: f32 = PAD - GRID;
const DIVIDER_BAND: f32 = 16.0;
/// A line under a row (warnings, errors): 16 high, in the row gap after
/// it, with another gap after the last.
const LINE_H: f32 = 16.0;
const HOTKEY_FIELD_MIN_W: f32 = 136.0;
/// Settings dropdowns share one width; device pickers are wider, up to
/// `DROPDOWN_MAX_W`. The chevron sits 8 from the right edge with 8 before
/// it.
const SELECT_W: f32 = 220.0;
/// Short dropdowns (frame rate, codec, replay buffer) and the read-only
/// resolution beside the codec.
const SHORT_SELECT_W: f32 = 104.0;
const READ_ONLY_W: f32 = 220.0;
/// Tooltips: 8 from their control, 10 padding beside the text, 6 above
/// and below.
const TOOLTIP_GAP: f32 = 8.0;
const TOOLTIP_INSET_X: f32 = 10.0;
const TOOLTIP_INSET_Y: f32 = 6.0;
pub(super) const DROPDOWN_MAX_W: f32 = 380.0;
const CHEVRON_SPACE: f32 = 8.0 + ICON + 8.0;
/// Dropdown lists (Clipster's `.menu`): 4 padding, 28-high rows with 8
/// padding, a 16 DIP check column (none before the settings menu's
/// actions), and at least 168 wide. A list with
/// details is widened to fit its widest row, 24 between label and detail,
/// but no wider than the widest button (`DROPDOWN_MAX_W`): a longer detail
/// is cut short there and shown whole beside the list (`MenuTip`).
const MENU_PAD: f32 = 4.0;
const MENU_ROW_H: f32 = 28.0;
const MENU_ROW_INSET: f32 = 8.0;
const MENU_CHECK_GAP: f32 = 6.0;
const MENU_MIN_W: f32 = 168.0;
/// The hairline between groups of rows: 4 above and below, inset like the
/// rows.
pub(super) const MENU_DIVIDER_H: f32 = 9.0;
/// A checkbox in a list row: as big as the check column, 4 DIP corners.
const CHECKBOX_RADIUS: f32 = 4.0;
const MENU_DETAIL_GAP: f32 = 24.0;
/// Shown at the end of the replay buffer row while the length is typed
/// into. Short, so it fits there at the panel width.
const LENGTH_HINT: &str = "Like 3:30, 90s or 4m.";
/// Shown beside a hotkey field while it listens.
const CAPTURE_HINT: &str = "Press the new combination. Esc cancels.";
/// Space kept between a dropdown list and its button, and the panel edge.
const MENU_GAP: f32 = 4.0;
/// The volume slider: a 16 DIP round thumb on a 4 DIP track, which stops
/// half a thumb inside the control at each end, so the thumb never pokes
/// out of it.
pub(super) const SLIDER_THUMB: f32 = 16.0;
const SLIDER_TRACK_H: f32 = 4.0;

/// The slider's track in `r`: where 0 and 100 put the thumb's centre.
fn slider_track(r: Rect) -> (f32, f32) {
    (r.x + SLIDER_THUMB / 2.0, r.right() - SLIDER_THUMB / 2.0)
}

/// Where the thumb's centre is at `value` (0-100) on a slider in `r`.
pub(super) fn slider_x(r: Rect, value: u8) -> f32 {
    let (x0, x1) = slider_track(r);
    x0 + (x1 - x0) * value as f32 / 100.0
}

/// The value (0-100, in steps of 1) at `x` on a slider in `r`; past an end,
/// that end.
pub(super) fn slider_value(r: Rect, x: f32) -> u8 {
    let (x0, x1) = slider_track(r);
    ((x - x0) / (x1 - x0) * 100.0).round().clamp(0.0, 100.0) as u8
}

pub(super) fn button(text: &Text, label: &str, hint: Option<&str>, style: ButtonStyle, dot: Option<Color>, icon: Option<Icon>) -> (f32, Kind) {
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
pub(super) fn segmented(b: &mut Builder, text: &Text, x: f32, y: f32, choices: Vec<(Id, String, bool)>, enabled: bool) -> f32 {
    let widths: Vec<f32> = choices.iter().map(|(_, s, _)| segment_w(text, s)).collect();
    let labels: Vec<&str> = choices.iter().map(|(_, s, _)| s.as_str()).collect();
    let total = segmented_width(text, &labels);
    b.fill(Rect::new(x, y, total, CONTROL_H), SEG_RADIUS, CARD);
    let mut sx = x + SEG_PAD;
    for ((id, label, selected), w) in choices.into_iter().zip(widths) {
        b.push(Rect::new(sx, y + SEG_PAD, w, CONTROL_H - 2.0 * SEG_PAD), Some(id), enabled, Kind::Segment { label, selected });
        sx += w + SEG_GAP;
    }
    total
}

fn segment_w(text: &Text, label: &str) -> f32 {
    text.measure(label, Font::Control) + 2.0 * SEG_INSET
}

/// How wide `segmented` draws these labels.
pub(super) fn segmented_width(text: &Text, labels: &[&str]) -> f32 {
    let widths: f32 = labels.iter().map(|s| segment_w(text, s)).sum();
    2.0 * SEG_PAD + widths + SEG_GAP * labels.len().saturating_sub(1) as f32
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

/// The last two components of a folder path, as in "Videos\Reverie".
pub(super) fn short_folder(path: &str) -> String {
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
        self.build_feedback(&mut b, text);
        self.build_tooltip(&mut b, text);
        (b.items, scroll_max, b.dropdown_rows)
    }

    /// What a control's tooltip says, if it has one.
    pub(super) fn tooltip(&self, id: Id) -> Option<Vec<String>> {
        match id {
            Id::PauseReplay => Some(vec![if self.model.replay_on { "Pause replay" } else { "Resume replay" }.into()]),
            Id::Mute => {
                let n = &self.settings().notice;
                Some(vec![if n.sound && n.volume > 0 { "Mute the chime" } else { "Unmute the chime" }.into()])
            }
            Id::BufferInfo => self.storage_info().filter(|l| !l.is_empty()),
            Id::Select(Select::Menu) => Some(vec!["Settings".into()]),
            Id::Feedback => Some(vec!["Send feedback or report a bug".into()]),
            Id::UpdateButton => {
                let release = self.model.update.available.as_ref()?;
                let mut lines = vec![format!("Update to {}", release.version), "Downloads it and restarts Reverie.".to_string()];
                if let Some(first) = self.model.update.install_error_line() {
                    lines.push(format!("Not updated last time: {first}"));
                }
                Some(lines)
            }
            Id::QualityInfo => Some(format::quality_tooltip(self.settings(), self.model.capture_size)),
            _ => None,
        }
    }

    /// The tooltip of the control under the pointer, or of the focused one
    /// after keyboard navigation: below it, or above when there is no room,
    /// within the panel. None while a dropdown is open.
    fn build_tooltip(&self, b: &mut Builder, text: &Text) {
        if self.dropdown.is_some() || self.feedback.open {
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
        // A divider adds its height under its row (lists with one are short
        // and never scroll). Only one is laid out.
        debug_assert!(choices.iter().filter(|c| c.divider_after).count() <= 1, "one divider per list");
        let divider = choices.iter().position(|c| c.divider_after).filter(|&i| i + 1 < n);
        let extra = if divider.is_some() { MENU_DIVIDER_H } else { 0.0 };
        let list_h = |rows: usize| 2.0 * MENU_PAD + rows as f32 * MENU_ROW_H + extra;
        let below = h - GRID - (anchor.bottom() + MENU_GAP);
        let above = anchor.y - MENU_GAP - GRID;
        let fits = |space: f32| (((space - 2.0 * MENU_PAD - extra) / MENU_ROW_H).floor().max(1.0) as usize).min(n);
        let (rows, top) = if list_h(n) <= below || below >= above {
            let rows = fits(below);
            (rows, anchor.bottom() + MENU_GAP)
        } else {
            let rows = fits(above);
            (rows, anchor.y - MENU_GAP - list_h(rows))
        };
        b.dropdown_rows = Some(rows);
        let first = d.first.min(n.saturating_sub(rows));

        let marks: Vec<Mark> = choices
            .iter()
            .enumerate()
            .map(|(i, c)| match c.checkbox {
                Some(on) => Mark::Checkbox(on),
                None if d.select == Select::Menu => Mark::NoColumn,
                None if Some(i) == selected => Mark::Check,
                None => Mark::None,
            })
            .collect();
        // As wide as the button, or as the widest row with a detail (rows
        // without one ellipsise, as long device names do), up to the widest
        // button and within the panel. `full_w` is each row's width with
        // its detail whole.
        let measured: Vec<f32> = choices.iter().map(|c| text.measure(&c.label, Font::Body)).collect();
        let full_w: Vec<Option<f32>> = choices
            .iter()
            .zip(&measured)
            .zip(&marks)
            .map(|((c, lw), mark)| {
                let dw = text.measure(c.detail.as_deref()?, Font::Caption);
                // The label is drawn 1 wider than measured; see `MenuRow`.
                Some(2.0 * MENU_PAD + mark.lead() + lw + 1.0 + MENU_DETAIL_GAP + dw + MENU_ROW_INSET)
            })
            .collect();
        let widest = full_w.iter().flatten().copied().fold(anchor.w.max(MENU_MIN_W), f32::max);
        // Left-aligned with the button, or right-aligned when that would
        // run past the panel (the settings menu, under the gear).
        let list_w = widest.min(DROPDOWN_MAX_W).min(w - 2.0 * GRID);
        let x = if anchor.x + list_w <= w - GRID { anchor.x } else { (anchor.right() - list_w).max(GRID) };

        let r = Rect::new(x, top.max(GRID), list_w, list_h(rows));
        b.push(r, None, true, Kind::Popover { scroll: (first, rows, n) });
        // A visible row's detail that doesn't fit: whole, wrapped, in a box
        // as wide as the list, past it on the side away from the button.
        // Left out when there is no room there, so it never covers a row.
        for (i, c) in choices.iter().enumerate().skip(first).take(rows) {
            let (Some(detail), Some(full)) = (&c.detail, full_w[i]) else { continue };
            if full <= r.w {
                continue;
            }
            let lines = super::textwrap::lines(text, detail, Font::Caption, r.w - 2.0 * TOOLTIP_INSET_X);
            let th = LINE_H * lines.len() as f32 + 2.0 * TOOLTIP_INSET_Y;
            let y = if r.y >= anchor.bottom() { r.bottom() + MENU_GAP } else { r.y - MENU_GAP - th };
            if y >= GRID && y + th <= h - GRID {
                b.push(Rect::new(r.x, y, r.w, th), None, true, Kind::MenuTip { row: i, lines });
            }
        }
        for (i, ((c, label_w), mark)) in choices.into_iter().zip(measured).zip(marks).enumerate().skip(first).take(rows) {
            let past_divider = if divider.is_some_and(|at| i > at) { MENU_DIVIDER_H } else { 0.0 };
            let y = r.y + MENU_PAD + (i - first) as f32 * MENU_ROW_H + past_divider;
            let row = Rect::new(r.x + MENU_PAD, y, r.w - 2.0 * MENU_PAD, MENU_ROW_H);
            if divider == Some(i) {
                // Not a row: no id, so it can't be hit, focused or chosen.
                let line_y = row.bottom() + ((MENU_DIVIDER_H - 1.0) / 2.0).floor();
                b.fill(Rect { y: line_y, h: 1.0, ..row }, 0.0, HAIRLINE);
            }
            b.push(row, Some(Id::Choice(d.select, i)), c.enabled, Kind::MenuRow { label: c.label, label_w, detail: c.detail, mark });
        }
    }

    /// Logo, status chips with the pause button, close; then the notice
    /// banner and the tabs. Returns where content starts.
    fn build_header(&self, b: &mut Builder, text: &Text) -> f32 {
        let (w, _) = self.size;
        let mid = HEADER_H / 2.0;
        // The mark's bottom edge and the word's baseline and cap line are
        // each on a whole DIP, so the flat edges stay crisp at 150% too.
        let [mark_w, mark_h] = Icon::Logo.view_box();
        let [word_w, word_h] = Icon::Wordmark.view_box();
        let mark = Rect::new(PAD, mid - LOGO_H / 2.0, mark_w * LOGO_H / mark_h, LOGO_H);
        b.push(mark, None, true, Kind::Glyph { icon: Icon::Logo, color: TEXT });
        let k = WORD_CAP_H / crate::icons::WORDMARK_BASELINE;
        let name = Rect::new(mark.right() + LOGO_GAP, mid - WORD_CAP_H / 2.0, word_w * k, word_h * k);

        // The close button's icon lines up with content at PAD.
        let close = Rect::new(w - PAD + GRID - CONTROL_H, HEADER_BUTTON_Y, CONTROL_H, CONTROL_H);
        b.push(close, Some(Id::Close), true, Kind::IconButton { icon: Icon::Close, face: IconFace::Bare });

        // The settings menu: start with Windows, the clips folder, updates.
        let gear = Rect { x: close.x - 4.0 - CONTROL_H, ..close };
        let menu_open = self.dropdown.is_some_and(|d| d.select == Select::Menu);
        if menu_open {
            b.dropdown_anchor = Some(gear);
        }
        b.push(gear, Some(Id::Select(Select::Menu)), true, Kind::IconButton { icon: Icon::Settings, face: IconFace::Bare });
        // Feedback and bug reports (`feedback_form.rs`).
        let bug = Rect { x: gear.x - 4.0 - CONTROL_H, ..gear };
        b.feedback_anchor = Some(bug);
        b.push(bug, Some(Id::Feedback), true, Kind::IconButton { icon: Icon::Bug, face: IconFace::Bare });

        // Once a new version is known, a blue button beside the bug installs
        // it. While it can't (a recording, a check, the download itself),
        // it is faded, with the reason before it: a faded button has no
        // tooltip.
        let mut right = bug.x - 2.0 * GRID;
        if self.model.update.available.is_some() {
            let blocked = self.install_blocked();
            let update = Rect { x: bug.x - GRID - CONTROL_H, ..bug };
            b.push(update, Some(Id::UpdateButton), blocked.is_none(), Kind::IconButton { icon: Icon::Download, face: IconFace::Accent });
            let mut x = update.x;
            if let Some(why) = blocked {
                let ww = text.measure(&why, Font::Caption) + 1.0;
                x -= GRID + ww;
                b.label(Rect::new(x, close.y, ww, CONTROL_H), why, Font::Caption, Align::Leading, TEXT_SECONDARY);
            }
            right = x - 2.0 * GRID;
        }

        // The pause button and the chips, centred in the panel. Chips that
        // don't fit between the logo and the right side are dropped whole
        // (the game first), and the group moves right if it must. When
        // hiding the wordmark (the mark stays) lets more chips fit, it is
        // hidden.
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
        let fitting = |logo: Rect| {
            let left = logo.right() + 2.0 * GRID;
            let n = (0..=chips.len()).rev().find(|&n| group_w(&chips[..n]) <= right - left).unwrap_or(0);
            (left, n)
        };
        let (with_word, without) = (fitting(name), fitting(mark));
        let hide_word = without.1 > with_word.1;
        let (left, n) = if hide_word { without } else { with_word };
        if !hide_word {
            b.push(name, None, true, Kind::Glyph { icon: Icon::Wordmark, color: TEXT });
        }
        chips.truncate(n);
        let mut x = ((w - group_w(&chips)) / 2.0).round().min(right - group_w(&chips)).max(left);
        let icon = if self.model.replay_on { Icon::Pause } else { Icon::Play };
        b.push(Rect::new(x, close.y, CONTROL_H, CONTROL_H), Some(Id::PauseReplay), true, Kind::IconButton { icon, face: IconFace::Raised });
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
        segmented(b, text, PAD, y, tabs, true);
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

        // "Recent clips in Videos\Reverie · 48.2 GB", the size of every clip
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
        let viewport = Rect::new(0.0, top - GRID, w, (h - (top - GRID)).max(0.0));
        let scroll = self.scroll[1];
        b.scrolled(viewport, scroll);

        let mut y = top;
        heading(b, &mut y, w, "Video");

        // Quality, in one row: frame rate, then High or Ultra, the maximum
        // bitrate (Auto or a number) and an info button whose tooltip says
        // what each option does, about how big clips get and what Auto
        // does. The maximum's button is as wide as its longest reading, so
        // nothing after it moves. 16 between groups, 8 inside them.
        row_label(b, y, "Quality");
        let fps = control(y, SHORT_SELECT_W);
        self.select(b, fps, Select::Fps, false);
        let quality = Rect { x: fps.right() + 2.0 * GRID, w: SHORT_SELECT_W, ..fps };
        self.select(b, quality, Select::Quality, false);
        // Measured as drawn, in two runs, with the pixel text needs past
        // its measured width (see `MenuRow`).
        let longest = text.measure("Max: Auto ", Font::Control) + text.measure(&format!("({} Mbps)", AUTO_RANGE_MBPS.1), Font::Control);
        let max = Rect { x: quality.right() + GRID, w: BUTTON_INSET + longest + 1.0 + CHEVRON_SPACE, ..quality };
        let (label, number) = self.max_button();
        let detail = number.map(|n| (n, text.measure(&format!("{label} "), Font::Control)));
        self.push_select(b, max, Select::MaxBitrate, false, label, detail);
        let info = Rect { x: max.right() + GRID, w: CONTROL_H, ..max };
        b.push(info, Some(Id::QualityInfo), true, Kind::IconButton { icon: Icon::Info, face: IconFace::Raised });
        y += pitch;

        // Codec, with the resolution being captured beside it (read-only:
        // Reverie records the monitor as it is).
        row_label(b, y, "Codec");
        let codec = control(y, SHORT_SELECT_W);
        self.select(b, codec, Select::Codec, false);
        let res_x = codec.right() + GRID;
        if !self.model.capture_label.is_empty() && res_x < right {
            let res = Rect { x: res_x, w: READ_ONLY_W.min(right - res_x), ..codec };
            b.push(res, None, true, Kind::ReadOnly { text: self.model.capture_label.clone() });
        }
        y += pitch;

        // Replay buffer: its length as - [field] +, then SSD or Memory
        // and an info button whose tooltip says what the running buffer is
        // doing. The field shows the length ("1 min", "2 min 30 s") and
        // can be typed into ("3:30", "90s", "4m"); its width is fixed so
        // nothing after it moves. When the SSD can't be used, the dropdown
        // gets an amber ring and the reason goes under the row.
        row_label(b, y, "Replay buffer");
        let (min_len, max_len) = super::panel::LENGTH_RANGE;
        let secs = cfg.replay.seconds;
        let down = control(y, CONTROL_H);
        b.push(down, Some(Id::LengthDown), secs > min_len, Kind::IconButton { icon: Icon::Minus, face: IconFace::Raised });
        let editing = self.length_edit.is_some();
        let current = format::short_length(secs as u64);
        let (field_text, placeholder) = match &self.length_edit {
            // Just opened: the current length as a placeholder.
            Some(t) if t.is_empty() => (current, true),
            Some(t) => (t.clone(), false),
            None => (current, false),
        };
        let text_w = if placeholder { 0.0 } else { text.measure(&field_text, Font::Control) };
        let field_w = (text.measure("29 min 30 s", Font::Control) + 2.0 * BUTTON_INSET + 2.0).ceil();
        let field = Rect { x: down.right() + GRID, w: field_w, ..down };
        b.push(field, Some(Id::LengthField), true, Kind::Field { text: field_text, text_w, placeholder, active: editing });
        let up = Rect { x: field.right() + GRID, ..down };
        b.push(up, Some(Id::LengthUp), secs < max_len, Kind::IconButton { icon: Icon::Plus, face: IconFace::Raised });

        let list = Rect { x: up.right() + 2.0 * GRID, w: SHORT_SELECT_W, ..down };
        let warning = self.storage_warning();
        self.select(b, list, Select::Storage, warning.is_some());
        let mut end = list.right();
        if self.storage_info().is_some() {
            let info = Rect { x: list.right() + GRID, w: CONTROL_H, ..list };
            b.push(info, Some(Id::BufferInfo), true, Kind::IconButton { icon: Icon::Info, face: IconFace::Raised });
            end = info.right();
        }

        // While typing: the format, or what is wrong, at the end of the
        // row; under it if it doesn't fit there. Then the RAM and SSD
        // warnings.
        let mut below: Vec<(String, Color)> = Vec::new();
        let note = match &self.length_error {
            Some(e) => Some((e.clone(), RED)),
            None if editing => Some((LENGTH_HINT.to_string(), TEXT_TERTIARY)),
            None => None,
        };
        if let Some((s, color)) = note {
            let x = end + 2.0 * GRID;
            if x + text.measure(&s, Font::Caption) <= right {
                status(b, x, y, right, s, color);
            } else {
                below.push((s, color));
            }
        }
        below.extend(self.ram_lines());
        below.extend(warning.map(|s| (s, AMBER)));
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

        // Which monitor the overlay opens on, where the "Clip saved" card
        // shows (on a monitor that isn't recorded), and the chime's volume.
        divider(b, &mut y, w);
        heading(b, &mut y, w, "Screens and sound");
        row_label(b, y, "Overlay opens on");
        self.select(b, control(y, select_w), Select::OverlayMonitor, false);
        y += pitch;
        row_label(b, y, "Saved notice");
        self.select(b, control(y, select_w), Select::Notice, false);
        y += pitch;

        // The chime's volume: a mute button, then the slider, together as
        // wide as the dropdowns, its value after them ("Off" at 0 or while
        // `notice.sound` is off), then a button that plays the chime. While
        // the chime can't be heard, the slider and Test are dimmed and out
        // of the tab order, and the mute button shows the muted speaker.
        row_label(b, y, "Chime volume");
        let sound = cfg.notice.sound;
        let volume = cfg.notice.volume;
        let heard = sound && volume > 0;
        let mute = control(y, CONTROL_H);
        let icon = if heard { Icon::Speaker } else { Icon::SpeakerMuted };
        b.push(mute, Some(Id::Mute), true, Kind::IconButton { icon, face: IconFace::Raised });
        let reading_w = text.measure("100%", Font::Control) + 1.0;
        let (bw, kind) = button(text, "Test", None, ButtonStyle::Secondary, None, None);
        // On a panel too narrow for the row the slider gives way first, down
        // to two thumbs wide, so Test stays inside the window. Narrower
        // still, Test is left out: it could be neither seen nor clicked, and
        // Tab would stop on it all the same.
        let after = GRID + reading_w + 2.0 * GRID + bw;
        let slider_w = (select_w - CONTROL_H - GRID).min(control_w - CONTROL_H - GRID - after).max(2.0 * SLIDER_THUMB);
        let slider = Rect { x: mute.right() + GRID, w: slider_w, ..mute };
        b.push(slider, Some(Id::Volume), sound, Kind::Slider { value: volume, dragging: self.volume_grab.is_some() });
        let reading = if heard { format!("{volume}%") } else { "Off".to_string() };
        let value = Rect { x: slider.right() + GRID, w: reading_w, ..slider };
        b.label(value, reading, Font::Control, Align::Leading, if sound { TEXT } else { TEXT.fade(DISABLED) });
        let test = Rect { x: value.right() + 2.0 * GRID, w: bw, ..value };
        if test.right() <= right + 0.5 {
            b.push(test, Some(Id::TestChime), heard, kind);
        }
        y += pitch;

        let content_h = y + GRID - viewport.y;
        let scroll_max = (content_h - viewport.h).max(0.0);
        b.unscrolled();
        scrollbar(b, w, viewport, content_h, scroll.min(scroll_max), scroll_max);
        self.build_save_status(b, text, top);
        scroll_max
    }

    /// A dropdown's button. The open one is where its list is placed.
    fn select(&self, b: &mut Builder, r: Rect, select: Select, warn: bool) {
        self.push_select(b, r, select, warn, self.select_label(select), None);
    }

    /// The same with the button's text given, and any `detail` after it
    /// (see `Kind::Dropdown`).
    fn push_select(&self, b: &mut Builder, r: Rect, select: Select, warn: bool, label: String, detail: Option<(String, f32)>) {
        let open = self.dropdown.is_some_and(|d| d.select == select);
        if open {
            b.dropdown_anchor = Some(r.offset_y(b.dy));
        }
        b.push(r, Some(Id::Select(select)), true, Kind::Dropdown { label, detail, open, warn });
    }

    /// Whether the last change saved, at the right end of the tabs row
    /// (Settings only): "Saving…", then "Saved." for a few seconds, or what
    /// stopped it.
    fn build_save_status(&self, b: &mut Builder, text: &Text, top: f32) {
        let (w, _) = self.size;
        let status = match &self.status {
            Some(Status::Error(e)) => (e.clone(), RED),
            Some(Status::Info(i)) => (i.clone(), TEXT_SECONDARY),
            // A volume drag holds its save until it ends (`save_held`).
            None if self.saving() || (self.save_pending() && self.volume_grab.is_none()) => {
                ("Saving\u{2026}".to_string(), TEXT_TERTIARY)
            }
            None => return,
        };
        let tabs_y = top - TABS_GAP - CONTROL_H;
        // Clear of the tabs (about 160 wide) at any panel width.
        let room = (w - 2.0 * PAD - 200.0).max(0.0);
        let sw = (text.measure(&status.0, Font::Caption) + 1.0).min(room);
        let r = Rect::new(w - PAD - sw, tabs_y, sw, CONTROL_H);
        b.label(r, status.0, Font::Caption, Align::Trailing, status.1);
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
        let max_mbps = cfg.max_mbps(self.model.capture_size);
        let fits = cfg.effective_replay_seconds(ram, max_mbps);
        if fits >= cfg.replay.seconds {
            return Vec::new();
        }
        // Not blocking: the app still runs, with a shorter buffer.
        let why = if cfg.replay.max_ram_mb == 0 {
            "Needs more RAM than Reverie will use (half of this PC's).".to_string()
        } else {
            format!("Needs more RAM than the {} limit set in reverie.toml.", format::megabytes(cfg.replay.max_ram_mb as u64))
        };
        vec![
            (why, AMBER),
            // Sized at the maximum bitrate: a variable mode that runs under
            // it usually holds more (not always: eviction is a whole GOP).
            (
                format!(
                    "It will hold about {}{}; lower the maximum bitrate or the length.",
                    format::short_length(fits as u64),
                    if cfg.rate_control(max_mbps).is_ok_and(|r| r != RateControl::Flat) {
                        " at the maximum bitrate, usually more"
                    } else {
                        ""
                    },
                ),
                AMBER,
            ),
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

/// A thin indicator in the right gutter of what scrolls (6 DIPs in from
/// `right`, its right edge: the panel's or the feedback form's) when a
/// viewport's content overflows.
pub(super) fn scrollbar(b: &mut Builder, right: f32, viewport: Rect, content_h: f32, scroll: f32, scroll_max: f32) {
    if scroll_max <= 0.0 || content_h <= 0.0 {
        return;
    }
    let track = Rect::new(right - 10.0, viewport.y + GRID, 4.0, (viewport.h - 2.0 * GRID).max(0.0));
    let thumb_h = (track.h * viewport.h / content_h).clamp(24.0_f32.min(track.h), track.h);
    let y = track.y + (track.h - thumb_h) * (scroll / scroll_max);
    b.fill(Rect { y, h: thumb_h, ..track }, 2.0, Color::white(0.18));
}
