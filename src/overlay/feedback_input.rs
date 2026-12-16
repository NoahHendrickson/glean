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

    /// Every key while the form is open. The key that opened it does
    /// nothing while held; any other key going down ends that.
    pub(super) fn form_key(&mut self, vk: u16, mods: Mods, repeat: bool) -> Vec<Effect> {
        let mut out = Vec::new();
        if let Some(key) = self.feedback.opening_key {
            if repeat && vk == key {
                return out;
            }
            if !repeat {
                self.feedback.opening_key = None;
            }
        }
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

    /// A typed character while the form is open. While the key that opened
    /// it is held, its characters (the Space's, and its repeats') are not
    /// typed.
    pub(super) fn form_char(&mut self, c: char) {
        if self.feedback.opening_key.is_none() && self.form_part() == Some(Part::Text) && !self.feedback.locked() {
            self.feedback.text.char_input(c);
        }
    }

    /// Clipboard text for the box (`Effect::Paste`).
    pub fn form_paste(&mut self, s: &str) {
        if self.feedback.open && !self.feedback.locked() {
            self.focus = Some(Id::Form(Part::Text));
            self.feedback.text.insert(s);
        }
    }

    /// Cuts the selection (`Effect::Cut`): `write` puts it on the clipboard
    /// and says whether that worked.
    pub fn form_cut(&mut self, write: impl FnOnce(&str) -> bool) {
        if self.feedback.open && !self.feedback.locked() {
            self.feedback.text.cut(write);
        }
    }

    /// The pointer is over this part of the form, as last built.
    pub(super) fn over_form(&self, part: Part) -> bool {
        let rect = self.items.iter().find(|i| i.id == Some(Id::Form(part))).map(|i| i.rect);
        rect.zip(self.pointer).is_some_and(|(r, (x, y))| r.contains(x, y))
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
    use super::super::{Model, app_send};
    use super::super::feedback_form::SENT_FOR;
    use super::super::format::VK_A;
    use super::super::panel::Tab;
    use super::super::view::Kind;
    use super::super::feedback_testing::{app_replies, click, open, panel, report_of, type_text};
    use super::super::theme::{PANEL_HEIGHT, PANEL_WIDTH};

    fn suspends(out: &[Effect]) -> Vec<bool> {
        out.iter().filter_map(|e| if let Effect::Send(Action::SuspendHotkeys(on)) = e { Some(*on) } else { None }).collect()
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

    /// A key press as Windows delivers it: the key-down, then its
    /// character if it has one.
    fn press(p: &mut Panel, vk: u16, c: Option<char>, repeat: bool) {
        if repeat { p.key_repeat(vk, Mods::default()) } else { p.key_down(vk, Mods::default()) };
        if let Some(c) = c {
            p.char_input(c);
        }
    }

    #[test]
    fn the_key_that_opens_the_form_types_nothing_into_it() {
        let (mut p, _text) = panel();
        // Space on the bug button: its character, and its repeats while held.
        p.focus = Some(Id::Feedback);
        press(&mut p, VK_SPACE, Some(' '), false);
        assert!(p.feedback.open && p.focus == Some(Id::Form(Part::Text)));
        press(&mut p, VK_SPACE, Some(' '), true);
        press(&mut p, VK_SPACE, Some(' '), true);
        assert_eq!(p.feedback.text.text(), "");
        p.key_up(VK_SPACE, Mods::default());
        // Typing after it works as ever, held keys and Space included.
        press(&mut p, VK_A, Some('a'), false);
        press(&mut p, VK_A, Some('a'), true);
        press(&mut p, VK_SPACE, Some(' '), false);
        press(&mut p, VK_SPACE, Some(' '), true);
        assert_eq!(p.feedback.text.text(), "aa  ");
        p.key_down(VK_ESCAPE, Mods::default());

        // Enter on the bug button: held, it types no new lines.
        let (mut p, _text) = panel();
        p.focus = Some(Id::Feedback);
        press(&mut p, VK_RETURN, Some('\r'), false);
        assert!(p.feedback.open);
        press(&mut p, VK_RETURN, Some('\r'), true);
        press(&mut p, VK_RETURN, Some('\r'), true);
        assert_eq!(p.feedback.text.text(), "");
        // Another key going down ends it, even before Enter's release.
        press(&mut p, VK_A, Some('a'), false);
        press(&mut p, VK_RETURN, Some('\r'), false);
        press(&mut p, VK_RETURN, Some('\r'), true);
        assert_eq!(p.feedback.text.text(), "a\n\n", "a fresh Enter, held, still repeats");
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
        let next = Panel::new(kept(&out, p.model.clone()), (PANEL_WIDTH, PANEL_HEIGHT), super::super::TEST_SYSTEM);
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
    fn a_late_success_keeps_text_typed_since_and_says_it_was_filed() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "crash on save");
        let out = p.form_key(VK_RETURN, Mods { ctrl: true, ..Mods::default() }, false);
        let (id, started, _) = report_of(out);
        app_replies(&mut p, id, started - SEND_DEADLINE, None);
        // Unlocked: more is typed, then the first send's success arrives.
        click(&mut p, &text, Id::Form(Part::Text));
        type_text(&mut p, ", and on export");
        app_replies(&mut p, id, started, Some(Outcome::Sent { number: Some(3) }));
        assert_eq!(p.feedback.text.text(), "crash on save, and on export");
        assert_eq!(*p.feedback.phase(), Phase::FiledEarlier { number: Some(3) });
        assert!(p.feedback.can_send(), "still editable");
        p.relayout(&text);
        let note = "Your earlier report was filed after all, as report #3. Your edits are kept: send them only if they add \
                    something new.";
        let shown: String = p
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                Kind::Label { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(shown.contains(note), "{shown}");
        // The app keeps the edited draft for the next overlay, which opens
        // on it without the note: it was shown.
        let m = kept(&p.on_close(), p.model.clone());
        assert_eq!(m.feedback.draft.text, "crash on save, and on export");
        let next = Panel::new(m, (PANEL_WIDTH, PANEL_HEIGHT), super::super::TEST_SYSTEM);
        assert_eq!(next.feedback.text.text(), "crash on save, and on export");
        assert_eq!(*next.feedback.phase(), Phase::Editing);
    }

    #[test]
    fn a_send_after_the_deadline_drops_the_first_ones_outcome() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "crash on save");
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let (first, started, _) = report_of(p.key_down(VK_RETURN, ctrl).unwrap());
        app_replies(&mut p, first, started - SEND_DEADLINE, None);
        let (second, started, report) = report_of(p.key_down(VK_RETURN, ctrl).unwrap());
        assert!(second > first);
        let mut m = p.model.clone();
        app_send(&mut m, second, started, &report.text, None);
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
        let (id, started, report) = report_of(out);
        let mut m = p.model.clone();
        app_send(&mut m, id, started, &report.text, None);
        let mut m = kept(&p.on_close(), m);
        // The outcome arrives with no overlay open.
        assert!(app_send(&mut m, id, started, &report.text, Some(Outcome::Sent { number: None })));
        assert_eq!(m.feedback.draft.text, "");
        let mut next = Panel::new(m, (PANEL_WIDTH, PANEL_HEIGHT), super::super::TEST_SYSTEM);
        next.relayout(&text);
        assert!(matches!(next.feedback.phase(), Phase::Sent { shown: None, .. }));
        open(&mut next, &text);
        assert!(matches!(next.feedback.phase(), Phase::Sent { shown: Some(_), .. }));
        // Shown once: the overlay after that opens on a fresh form.
        let m = kept(&next.on_close(), next.model.clone());
        assert!(matches!(Panel::new(m, (PANEL_WIDTH, PANEL_HEIGHT), super::super::TEST_SYSTEM).feedback.phase(), Phase::Editing));
    }
}
