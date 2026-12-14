//! Test helpers for the feedback form's tests (`feedback_form`,
//! `feedback_input`): a panel, clicks and typing, and the app's replies.

use std::time::Instant;

use crate::config::Config;
use crate::feedback::{Outcome, Report, SystemInfo};

use super::Action;
use super::panel::{Effect, Id, Panel};
use super::render::Text;
use super::theme::{PANEL_HEIGHT, PANEL_WIDTH};

pub(super) fn panel() -> (Panel, Text) {
    let text = Text::new().unwrap();
    let mut p = Panel::new(super::test_model(Config::default()), (PANEL_WIDTH, PANEL_HEIGHT));
    p.feedback.read_system = fixed_system;
    p.relayout(&text);
    (p, text)
}

pub(super) fn fixed_system(_: &Config) -> SystemInfo {
    SystemInfo { os: "Windows 11 26300".into(), gpu: "GPU".into(), display: Some((2560, 1440, 240)) }
}

pub(super) fn click(p: &mut Panel, text: &Text, id: Id) -> Vec<Effect> {
    let r = p.items.iter().find(|i| i.id == Some(id)).map(|i| i.rect).unwrap();
    let (x, y) = (r.x + r.w / 2.0, r.center_y());
    let mut out = p.mouse_down(x, y);
    out.extend(p.mouse_up(x, y));
    p.relayout(text);
    out
}

pub(super) fn open(p: &mut Panel, text: &Text) -> Vec<Effect> {
    click(p, text, Id::Feedback)
}

pub(super) fn type_text(p: &mut Panel, s: &str) {
    for c in s.chars() {
        assert!(p.char_input(c));
    }
}

/// The send a key or click started: its id, when, and the report.
pub(super) fn report_of(out: Vec<Effect>) -> (u64, Instant, Report) {
    out.into_iter()
        .find_map(|e| match e {
            Effect::Send(Action::SendReport { id, started, report }) => Some((id, started, *report)),
            _ => None,
        })
        .expect("no report")
}

/// The app began send `id` at `started` and has its outcome (None: not
/// yet), as the panel's next model and tick show it.
pub(super) fn app_replies(p: &mut Panel, id: u64, started: Instant, outcome: Option<Outcome>) {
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

