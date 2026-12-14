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
/// The gaps down the form, shared by `form_chrome` and `build_feedback`:
/// under the title row, under the text box, above the details link, above
/// the details, above a failure, and above the buttons.
const TITLE_GAP: f32 = 12.0;
const BOX_GAP: f32 = 12.0;
const LINK_GAP: f32 = 4.0;
const DETAILS_GAP: f32 = 4.0;
const MSG_GAP: f32 = 8.0;
const BUTTONS_GAP: f32 = 16.0;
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

/// A send filed after the text was edited (`Phase::FiledEarlier`): the
/// edits stay, and this says the report went in.
fn filed_earlier(number: Option<u64>) -> String {
    let what = number.map(|n| format!(", as report #{n}")).unwrap_or_default();
    format!("Your earlier report was filed after all{what}. Your edits are kept: send them only if they add something new.")
}

/// The line under the body's note: a failure in red, or the note that an
/// earlier send was filed.
fn phase_note(phase: &Phase) -> Option<(String, Color)> {
    match phase {
        Phase::Failed(m) => Some((m.clone(), RED)),
        Phase::FiledEarlier { number } => Some((filed_earlier(*number), TEXT)),
        Phase::Editing | Phase::Sending | Phase::Sent { .. } => None,
    }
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
    /// The key whose press opened the form (Enter or Space on the bug
    /// button), until it is released or another key goes down: its
    /// `WM_CHAR` and its repeats are not typed into the form.
    pub(super) opening_key: Option<u16>,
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
            opening_key: None,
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
        f.opening_key = None;
        // A new draft: what Windows says now (the display mode can change
        // between openings), with the settings now.
        if f.app.is_none() || f.text.text().is_empty() {
            let sys = (f.read_system)(&self.model.settings);
            f.app = Some(AppInfo::new(&sys, &self.model.settings, self.model.capture_size));
        }
        f.sends.show(Instant::now());
        // A failure or note from before is at the end of the body: in view.
        f.body_scroll = if phase_note(f.phase()).is_some() { f32::MAX } else { 0.0 };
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
        // A settings change held while the form was open (`save_held`),
        // sent while the hotkeys are still suspended: the app then registers
        // them once, when they are restored.
        self.save_now(out);
        self.sync_hotkeys(out);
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
        match f.sends.update(self.model.feedback.send.as_ref(), f.text.text(), now) {
            Change::None => {}
            Change::Sent => {
                f.text.clear();
                f.app = None;
                if f.open {
                    f.sends.show(now);
                }
            }
            // The edits stay, with their snapshot; the note is in view.
            Change::FiledEarlier => {
                f.body_scroll = f32::MAX;
                if f.open {
                    f.sends.show(now);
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
    /// buttons stay inside the panel; the body then scrolls. Below a panel
    /// 270 DIPs tall (the 52 DIP form top, 210 DIPs of title row, three-line
    /// box and buttons, and the 8 DIP margin) the body gets nothing and the
    /// buttons run past the panel's bottom, as at 1280x720 with 250% scaling.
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

    /// The wheel over a body too tall for its space scrolls it, a notch at
    /// most `step` and at most the visible height less one caption line, so
    /// no line is skipped.
    pub(super) fn form_wheel(&mut self, notches: f32, step: f32) -> bool {
        let link = self.items.iter().find(|i| i.id == Some(Id::Form(Part::Details)));
        let Some(view) = link.and_then(|i| i.clip) else { return false };
        if !self.pointer.is_some_and(|(x, y)| view.contains(x, y)) {
            return false;
        }
        let f = &mut self.feedback;
        let (shown, needed) = f.body;
        let step = step.min(shown - LINE).max(1.0);
        f.body_scroll = (f.body_scroll - notches * step).clamp(0.0, needed - shown);
        true
    }

    /// Scrolls the form's body so `rect`, one of its items as last built, is
    /// inside `view`, with what margin the view has room for. The panel
    /// behind the form doesn't move.
    pub(super) fn scroll_body_to(&mut self, rect: Rect, view: Rect) {
        let margin = ((view.h - rect.h) / 2.0).clamp(0.0, 8.0);
        let f = &mut self.feedback;
        if rect.y < view.y {
            f.body_scroll -= view.y - rect.y + margin;
        } else if rect.bottom() > view.bottom() {
            f.body_scroll += rect.bottom() - view.bottom() + margin;
        }
        f.body_scroll = f.body_scroll.clamp(0.0, f.body.1 - f.body.0);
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
        let fixed = INSET + CONTROL_H + TITLE_GAP + 2.0 * textbox::INSET_Y + CONTROL_H + INSET;
        if f.sent() {
            return (fixed + BUTTONS_GAP, 0.0);
        }
        let mut body = lines(INFO, inner_w) + LINK_GAP + LINK_H;
        if f.details {
            body += DETAILS_GAP;
            for (_, value) in self.feedback_app().rows() {
                body += lines(value, inner_w - DETAIL_LABEL_W);
            }
        }
        if let Some((m, _)) = phase_note(f.phase()) {
            body += MSG_GAP + lines(&m, inner_w);
        }
        (fixed + BOX_GAP + BUTTONS_GAP, body)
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
        y += CONTROL_H + TITLE_GAP;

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
            y += box_h + BUTTONS_GAP;
        } else {
            let placeholder = f.kind.placeholder();
            let r = Rect::new(left, y, inner_w, box_h);
            b.push(r, Some(Id::Form(Part::Text)), !f.locked(), Kind::TextBox { placeholder });
            y += box_h + BOX_GAP;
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
            y += LINK_GAP;
            let link = if f.details { DETAILS_HIDE } else { DETAILS_SHOW };
            let (lw, kind) = button(text, link, None, ButtonStyle::Link, None, None);
            b.push(Rect::new(left - LINK_INSET, y, lw, LINK_H), Some(Id::Form(Part::Details)), true, kind);
            y += LINK_H;
            if f.details {
                y += DETAILS_GAP;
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
            if let Some((m, color)) = phase_note(f.phase()) {
                y += MSG_GAP;
                for line in wrapped(text, &m, Font::Caption, inner_w) {
                    b.label(Rect::new(left, y, inner_w, LINE), line, Font::Caption, Align::Leading, color);
                    y += LINE;
                }
            }
            if clipped {
                b.unscrolled();
                scrollbar(b, x + w, view, needed, f.body_scroll, needed - shown);
                y = view.bottom();
            }
            y += BUTTONS_GAP;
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
    use crate::feedback::{MSG_NETWORK, Outcome};
    use super::super::feedback_testing::{app_replies, click, fixed_system, open, panel, report_of, type_text};
    use super::super::format::{Mods, VK_RETURN, VK_TAB};

    #[test]
    fn counts_with_separators() {
        assert_eq!((thousands(7), thousands(4000), thousands(123456)), ("7".into(), "4,000".into(), "123,456".into()));
    }

    /// `prepare_feedback` sizes the text box from `form_chrome`, which has
    /// to be the built form's height without the box's lines.
    #[test]
    fn the_chrome_is_the_built_form_without_its_lines() {
        let (mut p, text) = panel();
        let check = |p: &Panel, what: &str| {
            let form = p.items.iter().find(|i| matches!(i.kind, super::super::view::Kind::Popover { .. })).unwrap().rect;
            let lines = p.feedback.text.rows() as f32 * textbox::LINE_H;
            let (fixed, body) = p.form_chrome(&text);
            assert_eq!(p.feedback.body.0, body, "{what}: the full panel has room for the body");
            assert_eq!(form.h - lines, fixed + body, "{what}");
        };
        open(&mut p, &text);
        // Typed first: clicking the link moves the focus to it.
        type_text(&mut p, "it froze");
        p.relayout(&text);
        check(&p, "editing");
        click(&mut p, &text, Id::Form(Part::Details));
        check(&p, "details shown");
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let (id, started, _) = report_of(p.form_key(VK_RETURN, ctrl, false));
        app_replies(&mut p, id, started, Some(Outcome::Failed(MSG_NETWORK.into())));
        p.relayout(&text);
        check(&p, "failed");
        let (id, started, _) = report_of(p.form_key(VK_RETURN, ctrl, false));
        app_replies(&mut p, id, started, Some(Outcome::Sent { number: Some(12) }));
        p.relayout(&text);
        assert!(p.feedback.sent());
        check(&p, "sent");
    }

    /// The panel on a 1280x720 screen at 200%: 576 by 296 DIPs.
    fn short_panel() -> (Panel, Text) {
        let text = Text::new().unwrap();
        let mut p = Panel::new(super::super::test_model(Config::default()), (576.0, 296.0));
        p.feedback.read_system = fixed_system;
        p.relayout(&text);
        (p, text)
    }

    fn rect_of(p: &Panel, id: Id) -> Rect {
        p.items.iter().find(|i| i.id == Some(id)).map(|i| i.rect).unwrap()
    }

    /// Send and Cancel are inside the panel and the form, and respond.
    fn assert_buttons_inside(p: &Panel, what: &str) {
        let form = p.items.iter().find(|i| matches!(i.kind, super::super::view::Kind::Popover { .. })).unwrap().rect;
        for part in [Part::Cancel, Part::Send] {
            let r = rect_of(p, Id::Form(part));
            assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= p.size.0 && r.bottom() <= p.size.1, "{what}: {part:?} at {r:?}");
            assert!(r.bottom() <= form.bottom(), "{what}: {part:?} below the form");
            assert_eq!(p.hit(r.x + r.w / 2.0, r.center_y()), Some(Id::Form(part)), "{what}: {part:?}");
        }
    }

    #[test]
    fn a_report_filed_without_a_number_shows_sent_without_one() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "it froze");
        let (id, started, _) = report_of(p.form_key(VK_RETURN, Mods { ctrl: true, ..Mods::default() }, false));
        // The relay's answer with neither a number nor a link.
        let (answer, _) = crate::feedback::outcome(201, Some("application/json"), None, Some(br#"{"ok":true}"#));
        app_replies(&mut p, id, started, Some(answer));
        p.relayout(&text);
        let labels: Vec<&str> = p
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                Kind::Label { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&SENT), "{labels:?}");
        assert!(!labels.iter().any(|l| l.starts_with("Filed as")), "{labels:?}");
    }

    #[test]
    fn the_wheel_scrolls_the_text_box_only_over_it() {
        let (mut p, text) = panel();
        p.tab = super::super::panel::Tab::Settings;
        p.relayout(&text);
        let behind = p.scroll;
        open(&mut p, &text);
        p.form_paste(&"a line\n".repeat(30));
        p.relayout(&text);
        let first = p.feedback.text.first();
        assert!(first > 0, "the end of the text is in view");
        // Over the form's title, and outside the form: nothing moves.
        let form = p.items.iter().find(|i| matches!(i.kind, Kind::Popover { .. })).unwrap().rect;
        let (w, h) = p.size;
        for (x, y) in [(form.x + 20.0, form.y + 10.0), (8.0, h - 8.0), (w - 8.0, h - 8.0)] {
            p.mouse_move(x, y);
            // Up would scroll the text box, down the Settings behind.
            p.wheel(1.0);
            p.wheel(-1.0);
            p.relayout(&text);
            assert_eq!(p.feedback.text.first(), first, "at {x}, {y}");
            assert_eq!(p.scroll, behind, "at {x}, {y}");
        }
        // Over the text box: it scrolls.
        let r = rect_of(&p, Id::Form(Part::Text));
        p.mouse_move(r.x + r.w / 2.0, r.center_y());
        p.wheel(1.0);
        assert!(p.feedback.text.first() < first);
        assert_eq!(p.scroll, behind);
    }

    #[test]
    fn focus_scrolls_the_forms_body_and_not_what_is_behind_it() {
        let (mut p, text) = short_panel();
        p.tab = super::super::panel::Tab::Settings;
        p.relayout(&text);
        let behind = p.scroll;
        open(&mut p, &text);
        type_text(&mut p, "it froze");
        p.relayout(&text);
        let view = p.items.iter().find(|i| i.id == Some(Id::Form(Part::Details))).and_then(|i| i.clip).unwrap();
        assert!(rect_of(&p, Id::Form(Part::Details)).bottom() > view.bottom(), "the link starts out of view");
        let inside = |p: &Panel| {
            let r = rect_of(p, Id::Form(Part::Details));
            r.y >= view.y && r.bottom() <= view.bottom() && p.hit(r.x + r.w / 2.0, r.center_y()) == Some(Id::Form(Part::Details))
        };
        // Tab from the text box to the link, below the body's view.
        p.focus = Some(Id::Form(Part::Text));
        p.key_down(VK_TAB, Mods::default());
        p.relayout(&text);
        assert_eq!(p.focus, Some(Id::Form(Part::Details)));
        assert!(inside(&p), "Tab down");
        assert_eq!(p.scroll, behind, "the Settings behind the form moved");
        // Shift+Tab from Cancel to the link, above the view.
        p.feedback.details = true;
        p.feedback.body_scroll = f32::MAX;
        p.relayout(&text);
        assert!(!inside(&p));
        p.focus = Some(Id::Form(Part::Cancel));
        p.key_down(VK_TAB, Mods { shift: true, ..Mods::default() });
        p.relayout(&text);
        assert_eq!(p.focus, Some(Id::Form(Part::Details)));
        assert!(inside(&p), "Shift+Tab up");
        assert_eq!(p.scroll, behind);
    }

    #[test]
    fn in_a_short_panel_the_buttons_stay_inside_and_the_body_scrolls() {
        let (mut p, text) = short_panel();
        open(&mut p, &text);
        type_text(&mut p, "it froze");
        p.relayout(&text);
        assert_eq!(p.feedback.text.rows(), 3);
        assert_buttons_inside(&p, "details hidden");

        p.feedback.details = true;
        p.relayout(&text);
        assert_buttons_inside(&p, "details shown");
        let (shown, needed) = p.feedback.body;
        assert!(shown < needed, "the details don't fit: {shown} of {needed}");
        // The wheel over the body scrolls it, and the parts scrolled out
        // of it don't respond.
        let view = p.items.iter().find(|i| i.id == Some(Id::Form(Part::Details))).and_then(|i| i.clip).unwrap();
        let link = rect_of(&p, Id::Form(Part::Details));
        p.mouse_move(view.x + 40.0, view.y + 2.0);
        p.wheel(-1.0);
        p.relayout(&text);
        // A notch: the visible height less a caption line, so no line of
        // the details is skipped.
        assert_eq!(p.feedback.body_scroll, shown - LINE);
        assert!(rect_of(&p, Id::Form(Part::Details)).y < link.y);
        for _ in 0..50 {
            p.wheel(-1.0);
        }
        p.relayout(&text);
        assert_eq!(p.feedback.body_scroll, needed - shown);
        let link = rect_of(&p, Id::Form(Part::Details));
        assert!(link.bottom() <= view.y);
        assert_ne!(p.hit(link.x + link.w / 2.0, link.center_y()), Some(Id::Form(Part::Details)));
        // Over the text box the wheel is the text box's.
        let scroll = p.feedback.body_scroll;
        let r = rect_of(&p, Id::Form(Part::Text));
        p.mouse_move(r.x + 10.0, r.center_y());
        p.wheel(1.0);
        p.relayout(&text);
        assert_eq!(p.feedback.body_scroll, scroll);

        // A failure is scrolled into view, at the end of the body.
        p.feedback.body_scroll = 0.0;
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let (id, started, _) = report_of(p.form_key(VK_RETURN, ctrl, false));
        app_replies(&mut p, id, started, Some(Outcome::Failed(MSG_NETWORK.into())));
        p.relayout(&text);
        assert_buttons_inside(&p, "failed, details shown");
        let red = |p: &Panel| -> Vec<(Rect, Option<Rect>)> {
            p.items
                .iter()
                .filter(|i| matches!(&i.kind, super::super::view::Kind::Label { color, .. } if *color == super::super::theme::RED))
                .map(|i| (i.rect, i.clip))
                .collect()
        };
        let (last, clip) = *red(&p).last().expect("no failure message");
        let clip = clip.expect("the body is clipped");
        assert!(last.y >= clip.y && last.bottom() <= clip.bottom(), "{last:?} outside {clip:?}");

        p.feedback.details = false;
        p.relayout(&text);
        assert_buttons_inside(&p, "failed, details hidden");
        assert!(!red(&p).is_empty());
    }
}
