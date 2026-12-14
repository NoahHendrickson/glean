//! The feedback form's keys and clicks: what each does while the form is
//! open. Its state and layout are in `feedback_form`.

use std::sync::{Arc, Mutex};

use crate::feedback::{Pending, Report, ReportKind};

use super::feedback_form::{Part, Phase};
use super::format::Mods;
use super::panel::{Effect, Id, Panel};
use super::textbox::{self, KeyOutcome};
use super::view::Kind;

const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_LEFT: u16 = 0x25;
const VK_RIGHT: u16 = 0x27;
const VK_F4: u16 = 0x73;

/// The form's controls in Tab order.
const ORDER: [Part; 6] = [Part::Bug, Part::Feedback, Part::Text, Part::Details, Part::Cancel, Part::Send];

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
            VK_TAB if !mods.ctrl => self.form_tab(!mods.shift),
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

    fn form_tab(&mut self, forward: bool) {
        self.focus_visible = true;
        let present: Vec<Part> = ORDER.into_iter().filter(|&p| self.items.iter().any(|i| i.id == Some(Id::Form(p)) && i.enabled)).collect();
        if present.is_empty() {
            return;
        }
        let n = present.len();
        let next = match self.form_part().and_then(|p| present.iter().position(|&q| q == p)) {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None if forward => 0,
            None => n - 1,
        };
        self.focus = Some(Id::Form(present[next]));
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
        let pending: Pending = Arc::new(Mutex::new(None));
        self.feedback.phase = Phase::Sending(pending.clone());
        self.focus = Some(Id::Form(Part::Cancel));
        out.push(Effect::SendReport(Box::new(report), pending));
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
        let inside = self.items.iter().any(|i| matches!(i.kind, Kind::Popover { .. }) && i.rect.contains(x, y));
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
    use std::time::Instant;

    use super::*;
    use crate::config::Config;
    use crate::feedback::{MSG_NETWORK, Outcome, SystemInfo};
    use super::super::Action;
    use super::super::feedback_form::SENT_FOR;
    use super::super::panel::Tab;
    use super::super::render::Text;
    use super::super::theme::{PANEL_HEIGHT, PANEL_WIDTH};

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
    fn the_draft_outlives_the_overlay() {
        let (mut p, text) = panel();
        open(&mut p, &text);
        type_text(&mut p, "half a thought");
        click(&mut p, &text, Id::Form(Part::Feedback));
        let out = p.on_close();
        assert_eq!(suspends(&out), [false]);
        let next = Panel::new(super::super::test_model(Config::default()), (PANEL_WIDTH, PANEL_HEIGHT));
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
        let Some(Effect::SendReport(report, pending)) = out.into_iter().next() else { panic!("no report") };
        assert_eq!(report.text, "the clip had no sound");
        assert_eq!(report.kind, ReportKind::Bug);
        assert!(p.feedback.sending() && !p.feedback.can_send());
        type_text(&mut p, "x");
        assert_eq!(p.feedback.text.text(), "   the clip had no sound ", "locked while sending");
        *pending.lock().unwrap() = Some(Outcome::Sent { number: Some(7) });
        let mut out = Vec::new();
        p.feedback_tick(&mut out);
        assert!(matches!(p.feedback.phase, Phase::Sent { number: Some(7), shown: Some(_) }));
        assert_eq!(p.feedback.text.text(), "");
        // It closes on its own a moment later.
        p.feedback.phase = Phase::Sent { number: Some(7), shown: Some(Instant::now() - SENT_FOR) };
        p.feedback_tick(&mut out);
        assert!(!p.feedback.open && matches!(p.feedback.phase, Phase::Editing));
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
        let Some(Effect::SendReport(report, pending)) = out.into_iter().next() else { panic!("no report") };
        assert_eq!(report.app, first, "the report carries what was listed");
        *pending.lock().unwrap() = Some(Outcome::Sent { number: None });
        p.feedback_tick(&mut Vec::new());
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
        let Some(Effect::SendReport(_, pending)) = out.into_iter().next() else { panic!("no report") };
        *pending.lock().unwrap() = Some(Outcome::Failed(MSG_NETWORK.into()));
        p.feedback_tick(&mut Vec::new());
        assert!(matches!(&p.feedback.phase, Phase::Failed(m) if m == MSG_NETWORK));
        assert_eq!(p.feedback.text.text(), "crash on save");
        assert!(p.feedback.can_send());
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
        let Some(Effect::SendReport(_, pending)) = out.into_iter().next() else { panic!("no report") };
        *pending.lock().unwrap() = Some(Outcome::Failed(MSG_NETWORK.into()));
        p.feedback_tick(&mut Vec::new());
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
        let Some(Effect::SendReport(_, pending)) = out.into_iter().next() else { panic!("no report") };
        p.on_close();
        *pending.lock().unwrap() = Some(Outcome::Sent { number: None });
        let (mut next, text) = panel();
        next.feedback_tick(&mut Vec::new());
        assert!(matches!(next.feedback.phase, Phase::Sent { shown: None, .. }));
        open(&mut next, &text);
        assert!(matches!(next.feedback.phase, Phase::Sent { shown: Some(_), .. }));
    }
}
