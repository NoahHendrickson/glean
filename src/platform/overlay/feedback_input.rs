//! The feedback form's keys and clicks: what each does while the form is
//! open. Its state and layout are in `feedback_form`.

use std::time::Instant;

use crate::feedback::{Report, ReportKind};

use super::Action;
use super::feedback_form::Part;
use super::format::{Mods, VK_ESCAPE, VK_F4, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB};
use super::panel::{Effect, Id, Panel};
use super::textbox::{self, KeyOutcome};

impl Panel {
    fn form_part(&self) -> Option<Part> {
        match self.focus {
            Some(Id::Form(p)) => Some(p),
            _ => None,
        }
    }

    /// Every key while the form is open.
    pub(super) fn form_key(&mut self, vk: u16, mods: Mods, repeat: bool) -> Vec<Effect> {
        let mut out = Vec::new();
        let part = self.form_part();
        let editing = part == Some(Part::Text) && !self.feedback.locked();
        match vk {
            VK_ESCAPE => self.close_feedback(&mut out),
            VK_F4 if mods.alt => out.push(Effect::Close),
            VK_TAB if !mods.ctrl => self.move_focus(!mods.shift),
            // Held down, it neither sends again nor types a new line.
            VK_RETURN if mods.ctrl && !mods.alt => {
                if !repeat {
                    self.send_feedback(&mut out);
                }
            }
            _ if editing => match self.feedback.text.key(vk, mods) {
                KeyOutcome::Paste => out.push(Effect::Paste),
                KeyOutcome::Copy(s) => out.push(Effect::Copy(s)),
                KeyOutcome::Cut => out.push(Effect::Cut),
                KeyOutcome::Used | KeyOutcome::Unused => {}
            },
            VK_LEFT | VK_RIGHT if matches!(part, Some(Part::Bug | Part::Feedback)) && !self.feedback.locked() => {
                let p = if vk == VK_LEFT { Part::Bug } else { Part::Feedback };
                self.focus = Some(Id::Form(p));
                self.focus_visible = true;
                self.form_activate(p, &mut out);
            }
            VK_RETURN | VK_SPACE if !repeat => {
                if let Some(p) = part {
                    self.form_activate(p, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    pub(super) fn form_activate(&mut self, part: Part, out: &mut Vec<Effect>) {
        let locked = self.feedback.locked();
        match part {
            Part::Bug if !locked => self.feedback.kind = ReportKind::Bug,
            Part::Feedback if !locked => self.feedback.kind = ReportKind::Feedback,
            Part::Details => self.feedback.details = !self.feedback.details,
            Part::Cancel => self.close_feedback(out),
            Part::Send => self.send_feedback(out),
            Part::Bug | Part::Feedback | Part::Text => {}
        }
    }

    fn send_feedback(&mut self, out: &mut Vec<Effect>) {
        if !self.feedback.can_send() {
            return;
        }
        let Some(report) = Report::new(self.feedback.kind, self.feedback.text.text(), self.feedback_app()) else { return };
        let now = Instant::now();
        let id = self.feedback.sends.next_id(&self.model.feedback);
        self.feedback.sends.start(id, now);
        self.focus = Some(Id::Form(Part::Cancel));
        out.push(Effect::Send(Action::SendReport { id, started: now, report: Box::new(report) }));
    }

    /// A typed character while the form is open.
    pub(super) fn form_char(&mut self, c: char) {
        if self.form_part() == Some(Part::Text) && !self.feedback.locked() {
            self.feedback.text.char_input(c);
        }
    }

    /// Clipboard text for the box (`Effect::Paste`).
    pub(super) fn form_paste(&mut self, s: &str) {
        if self.feedback.open && !self.feedback.locked() {
            self.focus = Some(Id::Form(Part::Text));
            self.feedback.text.insert(s);
        }
    }

    /// Cuts the selection (`Effect::Cut`): `write` puts it on the clipboard
    /// and says whether that worked.
    pub(super) fn form_cut(&mut self, write: impl FnOnce(&str) -> bool) {
        if self.feedback.open && !self.feedback.locked() {
            self.feedback.text.cut(write);
        }
    }

    /// The text's top left on screen.
    fn text_origin(&self) -> Option<(f32, f32)> {
        let r = self.items.iter().find(|i| i.id == Some(Id::Form(Part::Text)))?.rect;
        Some((r.x + textbox::INSET_X, r.y + textbox::INSET_Y))
    }

    pub(super) fn form_mouse_down(&mut self, x: f32, y: f32, id: Option<Id>) -> Vec<Effect> {
        let mut out = Vec::new();
        self.focus_visible = false;
        let inside = self.on_popover(x, y);
        // Once sent, any click closes it (on the bug button, its release does).
        if self.feedback.sent() && id != Some(Id::Feedback) {
            self.close_feedback(&mut out);
            return out;
        }
        self.pressed = id;
        match id {
            Some(Id::Form(Part::Text)) => {
                self.focus = id;
                if let Some((ox, oy)) = self.text_origin() {
                    self.feedback.text.click(x - ox, y - oy);
                }
            }
            Some(Id::Form(_)) => self.focus = id,
            Some(_) => {}
            // Outside: the form closes, keeping what was typed.
            None if !inside => self.close_feedback(&mut out),
            None => {}
        }
        out
    }

    /// Returns true if a drag in the text box changed the selection.
    pub(super) fn form_mouse_move(&mut self, x: f32, y: f32) -> bool {
        if self.pressed != Some(Id::Form(Part::Text)) {
            return false;
        }
        let Some((ox, oy)) = self.text_origin() else { return false };
        self.feedback.text.drag(x - ox, y - oy)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::config::Config;
    use crate::feedback::{MSG_NETWORK, MSG_UNCONFIRMED, Outcome, Phase, SEND_DEADLINE, SystemInfo};
    use super::super::Model;
    use super::super::feedback_form::SENT_FOR;
    use super::super::panel::Tab;
    use super::super::render::Text;
    use super::super::theme::{PANEL_HEIGHT, PANEL_WIDTH, Rect};

    fn panel() -> (Panel, Text) {
        let text = Text::new().unwrap();
        let mut p = Panel::new(super::super::test_model(Config::default()), (PANEL_WIDTH, PANEL_HEIGHT));
        p.feedback.read_system = fixed_system;
        p.relayout(&text);
        (p, text)
    }

    fn fixed_system(_: &Config) -> SystemInfo {
        SystemInfo { os: "Windows 11 26300".into(), gpu: "GPU".into(), display: Some((2560, 1440, 240)) }
    }

    fn suspends(out: &[Effect]) -> Vec<bool> {
        out.iter().filter_map(|e| if let Effect::Send(Action::SuspendHotkeys(on)) = e { Some(*on) } else { None }).collect()
    }

    fn click(p: &mut Panel, text: &Text, id: Id) -> Vec<Effect> {
        let r = p.items.iter().find(|i| i.id == Some(id)).map(|i| i.rect).unwrap();
        let (x, y) = (r.x + r.w / 2.0, r.center_y());
        let mut out = p.mouse_down(x, y);
        out.extend(p.mouse_up(x, y));
        p.relayout(text);
        out
    }

    fn open(p: &mut Panel, text: &Text) -> Vec<Effect> {
        click(p, text, Id::Feedback)
    }

    fn type_text(p: &mut Panel, s: &str) {
        for c in s.chars() {
            assert!(p.char_input(c));
        }
    }

    /// The send a key or click started: its id, when, and the report.
    fn report_of(out: Vec<Effect>) -> (u64, Instant, Report) {
        out.into_iter()
            .find_map(|e| match e {
                Effect::Send(Action::SendReport { id, started, report }) => Some((id, started, *report)),
                _ => None,
            })
            .expect("no report")
    }

    /// The app began send `id` at `started` and has its outcome (None: not
    /// yet), as the panel's next model and tick show it.
    fn app_replies(p: &mut Panel, id: u64, started: Instant, outcome: Option<Outcome>) {
        let mut m = p.model.clone();
        if m.feedback.send.as_ref().is_none_or(|s| s.id != id) {
            m.feedback.begin(id, started);
        }
        if let Some(o) = outcome {
            assert!(m.feedback.finish(id, o));
        }
        p.set_model(m);
        p.feedback_tick(&mut Vec::new());
    }

    /// The model the app gives the next overlay, after this one closed.
    fn kept(out: &[Effect], mut m: Model) -> Model {
        for e in out {
            if let Effect::Send(Action::KeepFeedback { draft, seen }) = e {
                m.feedback.keep((**draft).clone(), *seen);
            }
        }
        m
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
        assert!(p.feedback.body_scroll > 0.0);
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

    #[test]
    fn opens_with_hotkeys_suspended_and_escape_closes_it_only() {
        let (mut p, text) = panel();
        assert_eq!(suspends(&open(&mut p, &text)), [true]);
        assert_eq!(p.focus, Some(Id::Form(Part::Text)));
        type_text(&mut p, "it froze");
        // The panel's own shortcuts don't fire while the form is open.
        let out = p.key_down(VK_TAB, Mods { ctrl: true, ..Mods::default() }).unwrap();
        assert!(out.is_empty() && p.tab == Tab::Clips);
        let out = p.key_down(VK_ESCAPE, Mods::default()).unwrap();
        assert_eq!(suspends(&out), [false]);
        assert!(!out.iter().any(|e| matches!(e, Effect::Close)), "Esc closes the form, not the panel");
        assert!(!p.feedback.open);
        assert_eq!(p.feedback.text.text(), "it froze");
        // Only the form's own parts respond while it is open.
        open(&mut p, &text);
        let gear = p.items.iter().find(|i| i.id == Some(Id::Select(super::super::panel::Select::Menu))).unwrap().rect;
        assert_eq!(p.hit(gear.x + 4.0, gear.y + 4.0), None);
    }

    #[test]
    fn tab_stays_in_the_form_in_reading_order() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "x");
        p.relayout(&text);
        let mut seen = Vec::new();
        for _ in 0..6 {
            p.key_down(VK_TAB, Mods::default());
            seen.push(p.focus);
        }
        let parts = [Part::Details, Part::Cancel, Part::Send, Part::Bug, Part::Feedback, Part::Text];
        assert_eq!(seen, parts.map(|q| Some(Id::Form(q))));
        p.key_down(VK_TAB, Mods { shift: true, ..Mods::default() });
        assert_eq!(p.focus, Some(Id::Form(Part::Feedback)));
        // Cancel comes before Send in the items, and still sits left of it.
        let x = |q| p.items.iter().find(|i| i.id == Some(Id::Form(q))).unwrap().rect.x;
        assert!(x(Part::Cancel) < x(Part::Send));
    }

    #[test]
    fn the_draft_outlives_the_overlay() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "half a thought");
        click(&mut p, &text, Id::Form(Part::Feedback));
        let out = p.on_close();
        assert_eq!(suspends(&out), [false]);
        let next = Panel::new(kept(&out, p.model.clone()), (PANEL_WIDTH, PANEL_HEIGHT));
        assert!(!next.feedback.open);
        assert_eq!(next.feedback.text.text(), "half a thought");
        assert_eq!(next.feedback.kind, ReportKind::Feedback);
    }

    #[test]
    fn send_then_sent_clears_the_text() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        assert!(!p.feedback.can_send());
        type_text(&mut p, "   ");
        assert!(!p.feedback.can_send(), "only spaces");
        type_text(&mut p, "the clip had no sound ");
        let out = p.key_down(VK_RETURN, Mods { ctrl: true, ..Mods::default() }).unwrap();
        let (id, started, report) = report_of(out);
        assert_eq!(report.text, "the clip had no sound");
        assert_eq!(report.kind, ReportKind::Bug);
        assert!(p.feedback.sending() && !p.feedback.can_send());
        type_text(&mut p, "x");
        assert_eq!(p.feedback.text.text(), "   the clip had no sound ", "locked while sending");
        app_replies(&mut p, id, started, None);
        assert!(p.feedback.sending());
        app_replies(&mut p, id, started, Some(Outcome::Sent { number: Some(7) }));
        assert!(matches!(p.feedback.phase(), Phase::Sent { number: Some(7), shown: Some(_) }));
        assert_eq!(p.feedback.text.text(), "");
        // It closes on its own a moment later.
        let mut out = Vec::new();
        p.feedback.sends.phase = Phase::Sent { number: Some(7), shown: Some(Instant::now() - SENT_FOR) };
        p.feedback_tick(&mut out);
        assert!(!p.feedback.open && matches!(p.feedback.phase(), Phase::Editing));
        assert_eq!(suspends(&out), [false]);
    }

    /// Each call says the monitor runs at a higher rate than the last.
    fn changing_system(_: &Config) -> SystemInfo {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let hz = 60 + CALLS.fetch_add(1, Ordering::Relaxed) + 1;
        SystemInfo { os: "Windows 11 26300".into(), gpu: "GPU".into(), display: Some((2560, 1440, hz)) }
    }

    #[test]
    fn one_snapshot_per_draft_is_listed_and_sent() {
        let (mut p, text) = panel();
        p.feedback.read_system = changing_system;
        open(&mut p, &text);
        let first = p.feedback.app.clone().expect("taken on open");
        // The model moves on while the form is open: the list doesn't.
        let mut m = super::super::test_model(Config::default());
        m.capture_size = Some((1280, 720));
        m.settings.video.fps = 144;
        p.set_model(m.clone());
        assert_eq!(p.feedback_app(), first);
        type_text(&mut p, "it froze");
        // Closed and opened again with the draft: the same snapshot.
        p.key_down(VK_ESCAPE, Mods::default());
        open(&mut p, &text);
        assert_eq!(p.feedback.app.as_ref(), Some(&first));
        let out = p.key_down(VK_RETURN, Mods { ctrl: true, ..Mods::default() }).unwrap();
        let (id, started, report) = report_of(out);
        assert_eq!(report.app, first, "the report carries what was listed");
        app_replies(&mut p, id, started, Some(Outcome::Sent { number: None }));
        p.key_down(VK_ESCAPE, Mods::default());
        // A new draft: a new snapshot, with the display read again.
        open(&mut p, &text);
        let second = p.feedback.app.clone().unwrap();
        assert_ne!(second.display, first.display);
        assert!(second.display.starts_with("1280x720 at "), "{}", second.display);
        assert!(second.settings.contains(" 144 fps"), "{}", second.settings);
    }

    #[test]
    fn a_failed_send_keeps_the_text() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "crash on save");
        let out = p.form_key(VK_RETURN, Mods { ctrl: true, ..Mods::default() }, false);
        let (id, started, _) = report_of(out);
        app_replies(&mut p, id, started, Some(Outcome::Failed(MSG_NETWORK.into())));
        assert!(matches!(p.feedback.phase(), Phase::Failed(m) if m == MSG_NETWORK));
        assert_eq!(p.feedback.text.text(), "crash on save");
        assert!(p.feedback.can_send());
    }

    #[test]
    fn after_the_deadline_the_draft_unlocks_and_a_late_success_still_counts() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "crash on save");
        let out = p.form_key(VK_RETURN, Mods { ctrl: true, ..Mods::default() }, false);
        let (id, started, _) = report_of(out);
        // The app has had it for the whole deadline, with nothing back.
        app_replies(&mut p, id, started - SEND_DEADLINE, None);
        assert!(matches!(p.feedback.phase(), Phase::Failed(m) if m == MSG_UNCONFIRMED));
        assert!(p.feedback.can_send(), "unlocked");
        assert_eq!(p.focus, Some(Id::Form(Part::Send)));
        type_text(&mut p, "x");
        assert_eq!(p.feedback.text.text(), "crash on save", "the caret is on Send");
        // The success arrives late: it counts.
        app_replies(&mut p, id, started, Some(Outcome::Sent { number: Some(3) }));
        assert!(matches!(p.feedback.phase(), Phase::Sent { number: Some(3), .. }));
        assert_eq!(p.feedback.text.text(), "");
    }

    #[test]
    fn a_send_after_the_deadline_drops_the_first_ones_outcome() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "crash on save");
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let (first, started, _) = report_of(p.key_down(VK_RETURN, ctrl).unwrap());
        app_replies(&mut p, first, started - SEND_DEADLINE, None);
        let (second, started, _) = report_of(p.key_down(VK_RETURN, ctrl).unwrap());
        assert!(second > first);
        let mut m = p.model.clone();
        m.feedback.begin(second, started);
        assert!(!m.feedback.finish(first, Outcome::Sent { number: Some(1) }), "dropped");
        p.set_model(m);
        p.feedback_tick(&mut Vec::new());
        assert!(p.feedback.sending());
        assert_eq!(p.feedback.text.text(), "crash on save");
    }

    #[test]
    fn a_held_ctrl_enter_sends_once() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "crash on save");
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let out = p.key_repeat(VK_RETURN, ctrl).unwrap();
        assert!(out.is_empty() && !p.feedback.sending(), "a repeat doesn't send");
        assert_eq!(p.feedback.text.text(), "crash on save", "nor type a new line");
        let out = p.key_down(VK_RETURN, ctrl).unwrap();
        let (id, started, _) = report_of(out);
        app_replies(&mut p, id, started, Some(Outcome::Failed(MSG_NETWORK.into())));
        p.focus = Some(Id::Form(Part::Text));
        // Still held after the failure: nothing is sent again.
        let out = p.key_repeat(VK_RETURN, ctrl).unwrap();
        assert!(out.is_empty() && !p.feedback.sending());
        assert_eq!(p.feedback.text.text(), "crash on save");
    }

    #[test]
    fn a_send_finishing_while_closed_shows_when_reopened() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "x");
        let out = p.form_key(VK_RETURN, Mods { ctrl: true, ..Mods::default() }, false);
        let (id, started, _) = report_of(out);
        let mut m = p.model.clone();
        m.feedback.begin(id, started);
        let mut m = kept(&p.on_close(), m);
        // The outcome arrives with no overlay open.
        assert!(m.feedback.finish(id, Outcome::Sent { number: None }));
        assert_eq!(m.feedback.draft.text, "");
        let mut next = Panel::new(m, (PANEL_WIDTH, PANEL_HEIGHT));
        next.relayout(&text);
        assert!(matches!(next.feedback.phase(), Phase::Sent { shown: None, .. }));
        open(&mut next, &text);
        assert!(matches!(next.feedback.phase(), Phase::Sent { shown: Some(_), .. }));
        // Shown once: the overlay after that opens on a fresh form.
        let m = kept(&next.on_close(), next.model.clone());
        assert!(matches!(Panel::new(m, (PANEL_WIDTH, PANEL_HEIGHT)).feedback.phase(), Phase::Editing));
    }
}
