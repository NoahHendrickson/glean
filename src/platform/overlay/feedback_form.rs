//! The feedback form: a panel that drops down from the bug button in the
//! header, where a person writes a bug report or feedback and sends it.
//!
//! A dropdown rather than a modal: it opens from its button as the settings
//! menu beside it does, keeps the panel in view, and at 456 DIPs wide gives
//! the text box nine lines of about 60 characters. While it is open it takes
//! every key and click, like an open dropdown, and the app's global hotkeys
//! are suspended, so typing can't fire one.
//!
//! The form outlives the overlay window: the draft and the latest send are
//! the app's (`Model::feedback`, kept with `Action::KeepFeedback` when the
//! overlay closes), so a draft, a failed send's message and a send still
//! under way are there the next time the panel opens, until the app quits.

use std::time::{Duration, Instant};

use crate::config::Config;
use crate::feedback::{AppInfo, COUNTER_FROM, Change, Draft, Feedback, MAX_TEXT, Phase, ReportKind, SystemInfo, Tracker};

use super::Action;
use super::panel::{Effect, Id, Panel};
use super::render::Text;
use super::textbox::{self, TextBox};
use super::textwrap::{self, Measured};
use super::theme::*;
use super::view::{Builder, ButtonStyle, CONTROL_H, FORM_TOP, Icon, Kind, button, scrollbar, segmented, segmented_width};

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
/// them out (`build_feedback`), which reads left to right, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Bug,
    Feedback,
    Text,
    Details,
    Cancel,
    Send,
}

pub struct FeedbackForm {
    pub open: bool,
    pub kind: ReportKind,
    pub text: TextBox,
    /// The form's phase, and the send it waits on.
    pub sends: Tracker,
    /// The exact values sent are listed.
    pub details: bool,
    /// What is sent with this draft: taken when the form opens for a new
    /// draft, and both listed and sent, so the two can't differ.
    pub app: Option<AppInfo>,
    /// Reads what Windows says about the PC for `app`. Tests pass fixed
    /// values.
    pub read_system: fn(&Config) -> SystemInfo,
    /// The part between the text box and the buttons (the note, the link,
    /// the details and a failure): the height it is shown at and the height
    /// it needs, as `prepare_feedback` fits them in the panel, and how far
    /// it is scrolled when the first is less.
    pub(super) body: (f32, f32),
    pub(super) body_scroll: f32,
}

impl FeedbackForm {
    /// The form, closed, on the app's draft and latest send.
    pub fn new(app: &Feedback) -> Self {
        let mut text = TextBox::new(MAX_TEXT);
        text.insert(&app.draft.text);
        Self {
            open: false,
            kind: app.draft.kind,
            text,
            sends: Tracker::new(app, Instant::now()),
            details: false,
            app: app.draft.app.clone(),
            read_system: crate::platform::feedback::system_info,
            body: (0.0, 0.0),
            body_scroll: 0.0,
        }
    }

    pub fn phase(&self) -> &Phase {
        &self.sends.phase
    }

    pub fn sending(&self) -> bool {
        matches!(self.sends.phase, Phase::Sending)
    }

    pub(super) fn sent(&self) -> bool {
        matches!(self.sends.phase, Phase::Sent { .. })
    }

    /// Nothing can be edited: a send is under way or has just finished.
    pub(super) fn locked(&self) -> bool {
        self.sending() || self.sent()
    }

    pub fn can_send(&self) -> bool {
        !self.locked() && !self.text.text().trim().is_empty()
    }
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
        if let Phase::Sent { shown, .. } = &mut f.sends.phase {
            shown.get_or_insert_with(Instant::now);
        }
        // A failure from before is at the end of the body: in view.
        f.body_scroll = if matches!(f.phase(), Phase::Failed(_)) { f32::MAX } else { 0.0 };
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
            f.sends.phase = Phase::Editing;
        }
        self.focus = Some(Id::Feedback);
        self.pressed = None;
        self.sync_hotkeys(out);
        // A settings change held while the form was open (`save_held`).
        self.save_now(out);
    }

    /// The overlay is closing: the app keeps the draft for the next one.
    pub(super) fn keep_feedback(&mut self, out: &mut Vec<Effect>) {
        let f = &mut self.feedback;
        f.open = false;
        f.text.end_drag();
        let draft = Draft { kind: f.kind, text: f.text.text().to_string(), app: f.app.clone() };
        out.push(Effect::Send(Action::KeepFeedback { draft: Box::new(draft), seen: f.sends.seen }));
    }

    /// Catches up with the send the form waits on (the app's, through the
    /// model), and closes the form a while after "Sent".
    pub(super) fn feedback_tick(&mut self, out: &mut Vec<Effect>) {
        let now = Instant::now();
        let f = &mut self.feedback;
        match f.sends.update(self.model.feedback.send.as_ref(), now) {
            Change::None => {}
            Change::Sent => {
                f.text.clear();
                f.app = None;
                if let Phase::Sent { shown, .. } = &mut f.sends.phase {
                    *shown = f.open.then_some(now);
                }
            }
            Change::Failed => {
                f.body_scroll = f32::MAX;
                if f.open {
                    self.focus = Some(Id::Form(Part::Send));
                }
            }
        }
        if let Phase::Sent { shown: Some(at), .. } = self.feedback.sends.phase
            && at.elapsed() >= SENT_FOR
        {
            self.close_feedback(out);
        }
    }

    /// Lays out the text box before the items are built: as many lines as
    /// fit under the header with the rest of the form. In a short panel the
    /// box keeps its fewest lines and the body gets what is left, so the
    /// buttons stay inside the panel; the body then scrolls.
    pub(super) fn prepare_feedback(&mut self, text: &Text) {
        if !self.feedback.open {
            return;
        }
        let (fixed, body) = self.form_chrome(text);
        let room = self.size.1 - GRID - FORM_TOP - fixed;
        let rows = (((room - body) / textbox::LINE_H).floor().max(0.0) as usize).clamp(MIN_ROWS, MAX_ROWS);
        let shown = (room - rows as f32 * textbox::LINE_H).clamp(0.0, body);
        let w = self.form_rect_w() - 2.0 * INSET - 2.0 * textbox::INSET_X;
        let f = &mut self.feedback;
        f.body = (shown, body);
        f.body_scroll = f.body_scroll.clamp(0.0, body - shown);
        f.text.layout(&Measured(text, textbox::FONT), w, rows);
    }

    /// The wheel over a body too tall for its space scrolls it.
    pub(super) fn form_wheel(&mut self, notches: f32, step: f32) -> bool {
        let link = self.items.iter().find(|i| i.id == Some(Id::Form(Part::Details)));
        let Some(view) = link.and_then(|i| i.clip) else { return false };
        if !self.pointer.is_some_and(|(x, y)| view.contains(x, y)) {
            return false;
        }
        let f = &mut self.feedback;
        f.body_scroll = (f.body_scroll - notches * step).clamp(0.0, f.body.1 - f.body.0);
        true
    }

    fn form_rect_w(&self) -> f32 {
        WIDTH.min(self.size.0 - 2.0 * GRID)
    }

    /// The form's height without the text box's lines and the body, and the
    /// body's, as `build_feedback` lays them out.
    pub(super) fn form_chrome(&self, text: &Text) -> (f32, f32) {
        let f = &self.feedback;
        let inner_w = self.form_rect_w() - 2.0 * INSET;
        let lines = |s: &str, w: f32| wrapped(text, s, Font::Caption, w).len() as f32 * LINE;
        // The title row, the text box's padding and the buttons.
        let fixed = INSET + CONTROL_H + 12.0 + 2.0 * textbox::INSET_Y + CONTROL_H + INSET;
        if f.sent() {
            return (fixed + 16.0, 0.0);
        }
        let mut body = lines(INFO, inner_w) + 4.0 + LINK_H;
        if f.details {
            body += 4.0;
            for (_, value) in self.feedback_app().rows() {
                body += lines(value, inner_w - DETAIL_LABEL_W);
            }
        }
        if let Phase::Failed(m) = f.phase() {
            body += 8.0 + lines(m, inner_w);
        }
        (fixed + 12.0 + 16.0, body)
    }

    /// The form, dropping down from the bug button (`Builder::feedback_anchor`),
    /// while it is open. The text box is `prepare_feedback`'s.
    pub(super) fn build_feedback(&self, b: &mut Builder, text: &Text) {
        let f = &self.feedback;
        let Some(anchor) = b.feedback_anchor.filter(|_| f.open) else { return };
        let w = self.form_rect_w();
        let x = (anchor.right() - w).max(GRID);
        let top = anchor.bottom() + 4.0;
        let (left, inner_w) = (x + INSET, w - 2.0 * INSET);
        let rows = f.text.rows();
        // The surface first, so the rest draws over it; its height is known
        // at the end.
        let surface = b.items.len();
        b.push(Rect::new(x, top, w, 0.0), None, true, Kind::Popover { scroll: (0, 1, 1) });
        let mut y = top + INSET;

        let title = match f.kind {
            ReportKind::Bug => TITLE_BUG,
            ReportKind::Feedback => TITLE_FEEDBACK,
        };
        b.label(Rect::new(left, y, inner_w, CONTROL_H), title, Font::BodyMedium, Align::Leading, TEXT);
        if !f.sent() {
            // Bug | Feedback, ending at the right edge.
            let kinds = [(Part::Bug, ReportKind::Bug), (Part::Feedback, ReportKind::Feedback)];
            let total = segmented_width(text, &kinds.map(|(_, k)| k.label()));
            let choices = kinds.map(|(part, k)| (Id::Form(part), k.label().to_string(), f.kind == k)).to_vec();
            segmented(b, text, left + inner_w - total, y, choices, !f.locked());
        }
        y += CONTROL_H + 12.0;

        let box_h = rows as f32 * textbox::LINE_H + 2.0 * textbox::INSET_Y;
        if let Phase::Sent { number, .. } = f.phase() {
            let card = Rect::new(left, y, inner_w, box_h);
            b.fill(card, RADIUS, CARD);
            let mid = card.center_y();
            b.push(Rect::new(left, mid - 34.0, inner_w, 24.0), None, true, Kind::Glyph { icon: Icon::Check, color: ACCENT_TEXT });
            b.label(Rect::new(left, mid - 4.0, inner_w, 20.0), SENT, Font::BodyMedium, Align::Center, TEXT);
            if let Some(n) = number {
                b.label(Rect::new(left, mid + 16.0, inner_w, LINE), filed_as(*n), Font::Caption, Align::Center, TEXT_SECONDARY);
            }
            y += box_h + 16.0;
        } else {
            let placeholder = f.kind.placeholder();
            let r = Rect::new(left, y, inner_w, box_h);
            b.push(r, Some(Id::Form(Part::Text)), !f.locked(), Kind::TextBox { placeholder });
            y += box_h + 12.0;
            // The body, scrolled within what `prepare_feedback` gave it when
            // that is less than it needs.
            let (shown, needed) = f.body;
            let view = Rect::new(x, y, w, shown);
            let clipped = shown < needed;
            if clipped {
                b.scrolled(view, f.body_scroll);
            }
            for line in wrapped(text, INFO, Font::Caption, inner_w) {
                b.label(Rect::new(left, y, inner_w, LINE), line, Font::Caption, Align::Leading, TEXT_SECONDARY);
                y += LINE;
            }
            y += 4.0;
            let link = if f.details { DETAILS_HIDE } else { DETAILS_SHOW };
            let (lw, kind) = button(text, link, None, ButtonStyle::Link, None, None);
            b.push(Rect::new(left - LINK_INSET, y, lw, LINK_H), Some(Id::Form(Part::Details)), true, kind);
            y += LINK_H;
            if f.details {
                y += 4.0;
                let app = self.feedback_app();
                for (name, value) in app.rows() {
                    b.label(Rect::new(left, y, DETAIL_LABEL_W, LINE), name, Font::Caption, Align::Leading, TEXT_TERTIARY);
                    let vx = left + DETAIL_LABEL_W;
                    for line in wrapped(text, value, Font::Caption, inner_w - DETAIL_LABEL_W) {
                        b.label(Rect::new(vx, y, inner_w - DETAIL_LABEL_W, LINE), line, Font::Caption, Align::Leading, TEXT);
                        y += LINE;
                    }
                }
            }
            if let Phase::Failed(m) = f.phase() {
                y += 8.0;
                for line in wrapped(text, m, Font::Caption, inner_w) {
                    b.label(Rect::new(left, y, inner_w, LINE), line, Font::Caption, Align::Leading, RED);
                    y += LINE;
                }
            }
            if clipped {
                b.unscrolled();
                scrollbar(b, x + w, view, needed, f.body_scroll, needed - shown);
                y = view.bottom();
            }
            y += 16.0;
        }

        // Near the limit, the count at the left of the buttons.
        let units = f.text.units();
        if !f.sent() && units >= COUNTER_FROM {
            let color = if units >= MAX_TEXT { AMBER } else { TEXT_TERTIARY };
            b.label(Rect::new(left, y, inner_w / 2.0, CONTROL_H), count_line(units), Font::Caption, Align::Leading, color);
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
            row.push((Rect::new(bx, y, bw, CONTROL_H), part, enabled, kind));
            bx -= GRID;
        }
        for (r, part, enabled, kind) in row.into_iter().rev() {
            b.push(r, Some(Id::Form(part)), enabled, kind);
        }
        y += CONTROL_H + INSET;
        b.items[surface].rect.h = y - top;
    }

    /// What is sent with the text, as the form lists it: the snapshot taken
    /// when the form opened (see `open_feedback`). Only an open form lists
    /// or sends it, and opening always takes one; a success clears it, but
    /// the Sent phase neither lists nor sends.
    pub(super) fn feedback_app(&self) -> AppInfo {
        self.feedback.app.clone().expect("the form takes its snapshot when it opens")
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
