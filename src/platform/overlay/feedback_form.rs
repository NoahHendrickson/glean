//! The feedback form: a panel that drops down from the bug button in the
//! header, where a person writes a bug report or feedback and sends it.
//!
//! A dropdown rather than a modal: it opens from its button as the settings
//! menu beside it does, keeps the panel in view, and at 456 DIPs wide gives
//! the text box nine lines of about 60 characters. While it is open it takes
//! every key and click, like an open dropdown, and the app's global hotkeys
//! are suspended, so typing can't fire one.
//!
//! The form outlives the overlay window: a draft, a failed send's message
//! and a send still under way are kept for the next time the panel opens
//! (see `restore`), until the app quits.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::feedback::{AppInfo, COUNTER_FROM, MAX_TEXT, Outcome, Pending, ReportKind, SystemInfo};

use super::panel::{Effect, Id, Panel};
use super::render::Text;
use super::textbox::{self, TextBox};
use super::textwrap::{self, Measured};
use super::theme::*;
use super::view::{ButtonStyle, CONTROL_H, Icon, Item, Kind, button};

/// The form's width, and the space inside its edge.
const WIDTH: f32 = 456.0;
const INSET: f32 = 16.0;
/// Lines the text box shows: fewer when the panel is short.
const MAX_ROWS: usize = 9;
const MIN_ROWS: usize = 3;
/// Caption lines, and the links' row.
const LINE: f32 = 16.0;
const LINK_H: f32 = 24.0;
const LINK_INSET: f32 = 6.0;
/// The segmented control, as `view::segmented` draws it.
const SEG_PAD: f32 = 2.0;
const SEG_GAP: f32 = 4.0;
const SEG_INSET: f32 = 11.0;
const SEG_RADIUS: f32 = 8.0;
/// The label column of "what is sent".
const DETAIL_LABEL_W: f32 = 104.0;
/// How long "Sent" shows before the form closes itself.
pub(super) const SENT_FOR: Duration = Duration::from_secs(3);

// What the form says.
const INFO: &str = "Sent with your message: app version, Windows version, graphics card, display and recording \
                    settings. Reports are posted publicly on GitHub, so leave out anything private.";
const TITLE_BUG: &str = "Report a bug";
const TITLE_FEEDBACK: &str = "Send feedback";
const SENT: &str = "Sent, thank you";
const DETAILS_SHOW: &str = "Show exactly what is sent";
const DETAILS_HIDE: &str = "Hide what is sent";
const SEND: &str = "Send";
const SENDING: &str = "Sending\u{2026}";
const CANCEL: &str = "Cancel";
const CLOSE: &str = "Close";

/// "Filed as report #123."
fn filed_as(number: u64) -> String {
    format!("Filed as report #{number}.")
}

/// "3,712 of 4,000 characters".
fn count_line(units: usize) -> String {
    format!("{} of {} characters", thousands(units), thousands(MAX_TEXT))
}

/// The form's controls. Tab moves through them in the order the form lays
/// them out (`form_items`), which reads left to right, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Bug,
    Feedback,
    Text,
    Details,
    Cancel,
    Send,
}

#[derive(Clone)]
pub enum Phase {
    Editing,
    Sending(Pending),
    /// `shown` is when the form first showed it: a send can finish while
    /// the form is closed.
    Sent { number: Option<u64>, shown: Option<Instant> },
    Failed(String),
}

#[derive(Clone)]
pub struct FeedbackForm {
    pub open: bool,
    pub kind: ReportKind,
    pub text: TextBox,
    pub phase: Phase,
    /// The exact values sent are listed.
    pub details: bool,
    /// What is sent with this draft: taken when the form opens for a new
    /// draft, and both listed and sent, so the two can't differ.
    pub app: Option<AppInfo>,
    /// Reads what Windows says about the PC for `app`. Tests pass fixed
    /// values.
    pub read_system: fn(&Config) -> SystemInfo,
}

thread_local! {
    /// The form between overlay windows. The overlay lives on the UI thread.
    static KEPT: RefCell<Option<FeedbackForm>> = const { RefCell::new(None) };
}

impl Default for FeedbackForm {
    fn default() -> Self {
        Self {
            open: false,
            kind: ReportKind::Bug,
            text: TextBox::new(MAX_TEXT),
            phase: Phase::Editing,
            details: false,
            app: None,
            read_system: crate::platform::feedback::system_info,
        }
    }
}

impl FeedbackForm {
    /// The form as the last overlay left it, closed.
    pub fn restore() -> Self {
        KEPT.with(|k| k.borrow().clone()).unwrap_or_default()
    }

    fn keep(&self) {
        KEPT.with(|k| *k.borrow_mut() = Some(self.clone()));
    }

    pub fn sending(&self) -> bool {
        matches!(self.phase, Phase::Sending(_))
    }

    pub(super) fn sent(&self) -> bool {
        matches!(self.phase, Phase::Sent { .. })
    }

    /// Nothing can be edited: a send is under way or has just finished.
    pub(super) fn locked(&self) -> bool {
        self.sending() || self.sent()
    }

    pub fn can_send(&self) -> bool {
        !self.locked() && !self.text.text().trim().is_empty()
    }
}

fn item(rect: Rect, id: Option<Id>, enabled: bool, kind: Kind) -> Item {
    Item { rect, clip: None, id, enabled, kind }
}

fn label(rect: Rect, s: impl Into<String>, font: Font, align: Align, color: Color) -> Item {
    item(rect, None, true, Kind::Label { text: s.into(), font, align, color })
}

/// `s` wrapped to `w`, one string a line.
fn wrapped(text: &Text, s: &str, font: Font, w: f32) -> Vec<String> {
    textwrap::wrap(&Measured(text, font), s, w).into_iter().map(|(a, b)| s[a..b].trim_end().to_string()).collect()
}

/// "3,712".
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Panel {
    pub(super) fn toggle_feedback(&mut self, out: &mut Vec<Effect>) {
        if self.feedback.open { self.close_feedback(out) } else { self.open_feedback(out) }
    }

    fn open_feedback(&mut self, out: &mut Vec<Effect>) {
        self.dropdown = None;
        let f = &mut self.feedback;
        f.open = true;
        // A new draft: what Windows says now (the display mode can change
        // between openings), with the settings now.
        if f.app.is_none() || f.text.text().is_empty() {
            let sys = (f.read_system)(&self.model.settings);
            f.app = Some(AppInfo::new(&sys, &self.model.settings, self.model.capture_size));
        }
        if let Phase::Sent { shown, .. } = &mut f.phase {
            shown.get_or_insert_with(Instant::now);
        }
        let part = if f.locked() { Part::Cancel } else { Part::Text };
        self.focus = Some(Id::Form(part));
        self.focus_visible = false;
        self.sync_hotkeys(out);
    }

    pub(super) fn close_feedback(&mut self, out: &mut Vec<Effect>) {
        let f = &mut self.feedback;
        f.open = false;
        f.text.end_drag();
        if f.sent() {
            f.phase = Phase::Editing;
        }
        self.focus = Some(Id::Feedback);
        self.pressed = None;
        self.sync_hotkeys(out);
        // A settings change held while the form was open (`save_held`).
        self.save_now(out);
    }

    /// The overlay is closing: keep the form for the next one.
    pub(super) fn keep_feedback(&mut self) {
        let f = &mut self.feedback;
        f.open = false;
        f.text.end_drag();
        if matches!(f.phase, Phase::Sent { shown: Some(_), .. }) {
            f.phase = Phase::Editing;
        }
        f.keep();
    }

    /// Picks up a finished send, and closes the form a while after "Sent".
    pub(super) fn feedback_tick(&mut self, out: &mut Vec<Effect>) {
        let f = &mut self.feedback;
        if let Phase::Sending(p) = &f.phase {
            match p.lock().ok().and_then(|mut s| s.take()) {
                Some(Outcome::Sent { number }) => {
                    f.text.clear();
                    f.app = None;
                    f.phase = Phase::Sent { number, shown: f.open.then(Instant::now) };
                }
                Some(Outcome::Failed(m)) => {
                    f.phase = Phase::Failed(m);
                    if f.open {
                        self.focus = Some(Id::Form(Part::Send));
                    }
                }
                None => {}
            }
        }
        if let Phase::Sent { shown: Some(at), .. } = self.feedback.phase
            && at.elapsed() >= SENT_FOR
        {
            self.close_feedback(out);
        }
    }

    /// Lays out the text box before the items are built.
    pub(super) fn prepare_feedback(&mut self, text: &Text) {
        if !self.feedback.open {
            return;
        }
        let (anchor, _) = self.form_anchor();
        let (_, chrome) = self.form_items(text, 0);
        let room = self.size.1 - GRID - (anchor.bottom() + 4.0) - chrome;
        let rows = ((room / textbox::LINE_H).floor().max(0.0) as usize).clamp(MIN_ROWS, MAX_ROWS);
        let w = self.form_rect_w() - 2.0 * INSET - 2.0 * textbox::INSET_X;
        self.feedback.text.layout(&Measured(text, textbox::FONT), w, rows);
    }

    fn form_rect_w(&self) -> f32 {
        WIDTH.min(self.size.0 - 2.0 * GRID)
    }

    /// The bug button, as last laid out, and where the form goes under it.
    fn form_anchor(&self) -> (Rect, f32) {
        let fallback = Rect::new(self.size.0 - 3.0 * 32.0 - 24.0, 16.0, 32.0, 32.0);
        let anchor = self.items.iter().find(|i| i.id == Some(Id::Feedback)).map_or(fallback, |i| i.rect);
        (anchor, (anchor.right() - self.form_rect_w()).max(GRID))
    }

    /// The form's items, empty while it is closed.
    pub(super) fn feedback_items(&self, text: &Text) -> Vec<Item> {
        if !self.feedback.open {
            return Vec::new();
        }
        self.form_items(text, self.feedback.text.rows()).0
    }

    /// The form with a text box `rows` lines tall, and its height without
    /// those lines.
    fn form_items(&self, text: &Text, rows: usize) -> (Vec<Item>, f32) {
        let f = &self.feedback;
        let (anchor, x) = self.form_anchor();
        let w = self.form_rect_w();
        let top = anchor.bottom() + 4.0;
        let (left, inner_w) = (x + INSET, w - 2.0 * INSET);
        let mut items = Vec::new();
        let mut y = top + INSET;

        let title = match f.kind {
            ReportKind::Bug => TITLE_BUG,
            ReportKind::Feedback => TITLE_FEEDBACK,
        };
        items.push(label(Rect::new(left, y, inner_w, CONTROL_H), title, Font::BodyMedium, Align::Leading, TEXT));
        if !f.sent() {
            self.kind_switch(&mut items, text, left + inner_w, y);
        }
        y += CONTROL_H + 12.0;

        let box_h = rows as f32 * textbox::LINE_H + 2.0 * textbox::INSET_Y;
        if let Phase::Sent { number, .. } = &f.phase {
            let card = Rect::new(left, y, inner_w, box_h);
            items.push(item(card, None, true, Kind::Fill { color: CARD, radius: RADIUS }));
            let mid = card.center_y();
            items.push(item(Rect::new(left, mid - 34.0, inner_w, 24.0), None, true, Kind::Glyph { icon: Icon::Check, color: ACCENT_TEXT }));
            items.push(label(Rect::new(left, mid - 4.0, inner_w, 20.0), SENT, Font::BodyMedium, Align::Center, TEXT));
            if let Some(n) = number {
                items.push(label(Rect::new(left, mid + 16.0, inner_w, LINE), filed_as(*n), Font::Caption, Align::Center, TEXT_SECONDARY));
            }
            y += box_h + 16.0;
        } else {
            let placeholder = f.kind.placeholder();
            let r = Rect::new(left, y, inner_w, box_h);
            items.push(item(r, Some(Id::Form(Part::Text)), !f.locked(), Kind::TextBox { placeholder }));
            y += box_h + 12.0;
            for line in wrapped(text, INFO, Font::Caption, inner_w) {
                items.push(label(Rect::new(left, y, inner_w, LINE), line, Font::Caption, Align::Leading, TEXT_SECONDARY));
                y += LINE;
            }
            y += 4.0;
            let link = if f.details { DETAILS_HIDE } else { DETAILS_SHOW };
            let (lw, kind) = button(text, link, None, ButtonStyle::Link, None, None);
            items.push(item(Rect::new(left - LINK_INSET, y, lw, LINK_H), Some(Id::Form(Part::Details)), true, kind));
            y += LINK_H;
            if f.details {
                y += 4.0;
                let app = self.feedback_app();
                for (name, value) in app.rows() {
                    items.push(label(Rect::new(left, y, DETAIL_LABEL_W, LINE), name, Font::Caption, Align::Leading, TEXT_TERTIARY));
                    let vx = left + DETAIL_LABEL_W;
                    for line in wrapped(text, value, Font::Caption, inner_w - DETAIL_LABEL_W) {
                        items.push(label(Rect::new(vx, y, inner_w - DETAIL_LABEL_W, LINE), line, Font::Caption, Align::Leading, TEXT));
                        y += LINE;
                    }
                }
            }
            if let Phase::Failed(m) = &f.phase {
                y += 8.0;
                for line in wrapped(text, m, Font::Caption, inner_w) {
                    items.push(label(Rect::new(left, y, inner_w, LINE), line, Font::Caption, Align::Leading, RED));
                    y += LINE;
                }
            }
            y += 16.0;
        }

        // Near the limit, the count at the left of the buttons.
        let units = f.text.units();
        if !f.sent() && units >= COUNTER_FROM {
            let color = if units >= MAX_TEXT { AMBER } else { TEXT_TERTIARY };
            items.push(label(Rect::new(left, y, inner_w / 2.0, CONTROL_H), count_line(units), Font::Caption, Align::Leading, color));
        }
        // Send (or Close, once sent) at the right, Cancel before it: placed
        // from the right edge, then pushed left to right, the Tab order.
        let buttons: Vec<(Part, &str, ButtonStyle, bool)> = if f.sent() {
            vec![(Part::Cancel, CLOSE, ButtonStyle::Primary, true)]
        } else {
            let send = if f.sending() { SENDING } else { SEND };
            vec![(Part::Cancel, CANCEL, ButtonStyle::Secondary, true), (Part::Send, send, ButtonStyle::Primary, f.can_send())]
        };
        let mut bx = left + inner_w;
        let mut row = Vec::new();
        for (part, s, style, enabled) in buttons.into_iter().rev() {
            let (bw, kind) = button(text, s, None, style, None, None);
            bx -= bw;
            row.push(item(Rect::new(bx, y, bw, CONTROL_H), Some(Id::Form(part)), enabled, kind));
            bx -= GRID;
        }
        items.extend(row.into_iter().rev());
        y += CONTROL_H + INSET;

        let surface = item(Rect::new(x, top, w, y - top), None, true, Kind::Popover { scroll: (0, 1, 1) });
        items.insert(0, surface);
        (items, y - top - rows as f32 * textbox::LINE_H)
    }

    /// Bug | Feedback, ending at `right`.
    fn kind_switch(&self, items: &mut Vec<Item>, text: &Text, right: f32, y: f32) {
        let choices = [(Part::Bug, ReportKind::Bug), (Part::Feedback, ReportKind::Feedback)];
        let widths: Vec<f32> = choices.iter().map(|(_, k)| text.measure(k.label(), Font::Control) + 2.0 * SEG_INSET).collect();
        let total = 2.0 * SEG_PAD + widths.iter().sum::<f32>() + SEG_GAP;
        let x = right - total;
        items.push(item(Rect::new(x, y, total, CONTROL_H), None, true, Kind::Fill { color: CARD, radius: SEG_RADIUS }));
        let mut sx = x + SEG_PAD;
        for ((part, kind), sw) in choices.into_iter().zip(widths) {
            let selected = self.feedback.kind == kind;
            let r = Rect::new(sx, y + SEG_PAD, sw, CONTROL_H - 2.0 * SEG_PAD);
            let segment = Kind::Segment { label: kind.label().into(), selected };
            items.push(item(r, Some(Id::Form(part)), !self.feedback.locked(), segment));
            sx += sw + SEG_GAP;
        }
    }

    /// What is sent with the text, as the form lists it: the snapshot taken
    /// when the form opened (see `open_feedback`).
    pub(super) fn feedback_app(&self) -> AppInfo {
        self.feedback.app.clone().unwrap_or_else(|| AppInfo::new(&SystemInfo::default(), &self.model.settings, self.model.capture_size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_with_separators() {
        assert_eq!((thousands(7), thousands(4000), thousands(123456)), ("7".into(), "4,000".into(), "123,456".into()));
    }
}
