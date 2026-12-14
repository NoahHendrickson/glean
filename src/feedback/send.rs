//! A send, from the moment Send is pressed to its outcome: the app's side
//! (`Feedback`) and the form's (`Tracker`).

use std::time::{Duration, Instant};

use super::relay::{MSG_UNCONFIRMED, Outcome};
use super::report::{AppInfo, ReportKind};

/// How long the form waits for a send, from the moment Send is pressed.
/// After that it stops waiting and says the report couldn't be confirmed;
/// the outcome, if it comes later, still counts (see `Tracker`).
pub const SEND_DEADLINE: Duration = Duration::from_secs(30);

/// What the person has written, kept by the app while no form shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub kind: ReportKind,
    pub text: String,
    /// What is sent with it, taken when the form opened for it.
    pub app: Option<AppInfo>,
}

impl Default for Draft {
    fn default() -> Self {
        Self { kind: ReportKind::Bug, text: String::new(), app: None }
    }
}

/// One send, as the app keeps it: from Send pressed to the worker's outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Send {
    /// Each send has its own, so an outcome can't land on another send.
    pub id: u64,
    /// When Send was pressed.
    pub started: Instant,
    /// The text sent, as the report carries it (trimmed). A success clears
    /// a draft only while it still says this: see `unchanged`.
    pub text: String,
    pub outcome: Option<Outcome>,
}

/// A send as the form sees it at some moment.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SendView {
    Waiting,
    /// `SEND_DEADLINE` passed with no outcome.
    Unconfirmed,
    Done(Outcome),
}

impl Send {
    /// `draft` is still what this send carried, or empty: a success may
    /// clear it. Otherwise it was edited after the deadline unlocked it, and
    /// is kept.
    fn unchanged(&self, draft: &str) -> bool {
        let draft = draft.trim();
        draft.is_empty() || draft == self.text
    }

    fn view(&self, now: Instant) -> SendView {
        match &self.outcome {
            Some(o) => SendView::Done(o.clone()),
            None if now.saturating_duration_since(self.started) >= SEND_DEADLINE => SendView::Unconfirmed,
            None => SendView::Waiting,
        }
    }
}

/// The app's side of the feedback form, beside its update state: the draft
/// between overlays and the latest send. The overlay sees it through its
/// model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Feedback {
    pub draft: Draft,
    pub send: Option<Send>,
    /// The latest send whose outcome a form has shown.
    pub seen: Option<u64>,
}

impl Feedback {
    /// The id for a new send.
    fn next_id(&self) -> u64 {
        self.send.as_ref().map_or(1, |s| s.id + 1)
    }

    /// A form started send `id` with `text`, pressed at `started`. It
    /// replaces the latest: an outcome for that one is dropped from now on.
    pub fn begin(&mut self, id: u64, started: Instant, text: &str) {
        self.send = Some(Send { id, started, text: text.to_string(), outcome: None });
    }

    /// A worker's outcome, applied only if it is for the latest send, late
    /// or not. A success clears the draft, unless it was edited since the
    /// send. Returns false if it was dropped.
    pub fn finish(&mut self, id: u64, outcome: Outcome) -> bool {
        let Some(send) = self.send.as_mut().filter(|s| s.id == id && s.outcome.is_none()) else { return false };
        if matches!(outcome, Outcome::Sent { .. }) && send.unchanged(&self.draft.text) {
            self.draft = Draft { kind: self.draft.kind, ..Draft::default() };
        }
        send.outcome = Some(outcome);
        true
    }

    /// An overlay closed with this draft, having shown the outcome of send
    /// `seen`. A draft from a form that never saw the latest send succeed,
    /// still saying what that send carried, is the text that was filed: it
    /// is cleared. One edited since is kept.
    pub fn keep(&mut self, draft: Draft, seen: Option<u64>) {
        let filed = self.send.as_ref().is_some_and(|s| {
            matches!(s.outcome, Some(Outcome::Sent { .. })) && seen != Some(s.id) && s.unchanged(&draft.text)
        });
        self.draft = if filed { Draft { kind: draft.kind, ..Draft::default() } } else { draft };
        self.seen = self.seen.max(seen);
    }
}

/// The form's state for sending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Editing,
    Sending,
    /// `shown` is when the form first showed it: a send can finish while
    /// the form is closed.
    Sent { number: Option<u64>, shown: Option<Instant> },
    /// A send filed after the deadline had unlocked the form, whose text
    /// was edited since: the text stays, with a note that the report was
    /// filed, so it isn't sent again by accident.
    FiledEarlier { number: Option<u64> },
    Failed(String),
}

/// What changed when the form caught up with its send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    None,
    /// The report was filed: the text goes.
    Sent,
    /// The report was filed, but the text was edited since: it stays.
    FiledEarlier,
    /// It failed, or the deadline passed: the text stays, unlocked.
    Failed,
}

/// The form's side of a send: its phase, and the send it waits on (one it
/// started, or found under way when it opened). Kept by the overlay; the
/// app's `Feedback` comes in through the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracker {
    pub phase: Phase,
    /// The send whose outcome is still to be shown, with when it started,
    /// and whether the form already stopped waiting for it.
    waiting: Option<(u64, Instant, bool)>,
    /// The send whose success the phase holds, until an open form shows it.
    unseen: Option<u64>,
    /// The latest send whose outcome this form showed.
    pub seen: Option<u64>,
}

impl Tracker {
    /// For a form opening on the app's state (its draft too) at `now`.
    pub fn new(app: &Feedback, now: Instant) -> Self {
        let mut t = Self { phase: Phase::Editing, waiting: None, unseen: None, seen: app.seen };
        if let Some(s) = &app.send {
            match s.view(now) {
                SendView::Waiting => {
                    t.phase = Phase::Sending;
                    t.waiting = Some((s.id, s.started, false));
                }
                SendView::Unconfirmed => {
                    t.phase = Phase::Failed(MSG_UNCONFIRMED.into());
                    t.waiting = Some((s.id, s.started, true));
                }
                // Shown once, then the form is back to editing.
                SendView::Done(Outcome::Sent { number }) if app.seen != Some(s.id) => {
                    t.phase = filed(s, &app.draft.text, number);
                    t.unseen = Some(s.id);
                }
                SendView::Done(Outcome::Sent { .. }) => {}
                SendView::Done(Outcome::Failed(m)) => t.phase = Phase::Failed(m),
            }
        }
        t
    }

    /// The id for a new send, past any this form already used.
    pub fn next_id(&self, app: &Feedback) -> u64 {
        app.next_id().max(self.waiting.map_or(0, |(id, ..)| id + 1)).max(self.seen.map_or(0, |id| id + 1))
    }

    /// Send was pressed at `now` for send `id`.
    pub fn start(&mut self, id: u64, now: Instant) {
        self.phase = Phase::Sending;
        self.waiting = Some((id, now, false));
    }

    /// Catches up with the app's latest send (`latest`, as the model last
    /// had it) at `now`, with the form's `text`. Until the app reports the
    /// send, the form keeps its own time for the deadline.
    pub fn update(&mut self, latest: Option<&Send>, text: &str, now: Instant) -> Change {
        let Some((id, started, gave_up)) = self.waiting else { return Change::None };
        let latest = latest.filter(|s| s.id == id);
        let view = match latest {
            Some(s) => s.view(now),
            None => Send { id, started, text: String::new(), outcome: None }.view(now),
        };
        match view {
            SendView::Waiting => Change::None,
            SendView::Unconfirmed if gave_up => Change::None,
            SendView::Unconfirmed => {
                self.waiting = Some((id, started, true));
                self.phase = Phase::Failed(MSG_UNCONFIRMED.into());
                Change::Failed
            }
            SendView::Done(outcome) => {
                self.waiting = None;
                match outcome {
                    Outcome::Sent { number } => {
                        // An outcome comes only with the app's send.
                        self.phase = latest.map_or(Phase::Sent { number, shown: None }, |s| filed(s, text, number));
                        self.unseen = Some(id);
                        if matches!(self.phase, Phase::Sent { .. }) { Change::Sent } else { Change::FiledEarlier }
                    }
                    Outcome::Failed(m) => {
                        self.phase = Phase::Failed(m);
                        self.seen = Some(id);
                        Change::Failed
                    }
                }
            }
        }
    }

    /// The open form shows its phase at `now`. A success counts as seen from
    /// the first time, and not before: an overlay that closes without
    /// opening the form leaves it for the next one.
    pub fn show(&mut self, now: Instant) {
        if let Phase::Sent { shown, .. } = &mut self.phase {
            shown.get_or_insert(now);
        }
        if let Some(id) = self.unseen.take() {
            self.seen = Some(id);
        }
    }
}

/// The phase for send `s` filed, with `text` in the form: the confirmation,
/// or the note, if the text was edited since.
fn filed(s: &Send, text: &str, number: Option<u64>) -> Phase {
    if s.unchanged(text) { Phase::Sent { number, shown: None } } else { Phase::FiledEarlier { number } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::{MSG_GENERIC, MSG_NETWORK};

    fn draft(text: &str) -> Draft {
        Draft { kind: ReportKind::Bug, text: text.into(), app: None }
    }

    const SENT: Outcome = Outcome::Sent { number: Some(9) };

    #[test]
    fn a_send_waits_until_its_deadline_then_is_unconfirmed() {
        let t0 = Instant::now();
        let mut app = Feedback { draft: draft("it froze"), ..Feedback::default() };
        let mut form = Tracker::new(&app, t0);
        let id = form.next_id(&app);
        form.start(id, t0);
        app.begin(id, t0, "it froze");
        assert_eq!(form.phase, Phase::Sending);
        assert_eq!(form.update(app.send.as_ref(), "", t0 + SEND_DEADLINE - Duration::from_millis(1)), Change::None);
        assert_eq!(form.phase, Phase::Sending);
        assert_eq!(form.update(app.send.as_ref(), "", t0 + SEND_DEADLINE), Change::Failed);
        assert_eq!(form.phase, Phase::Failed(MSG_UNCONFIRMED.into()));
        // Said once.
        assert_eq!(form.update(app.send.as_ref(), "", t0 + 2 * SEND_DEADLINE), Change::None);
        assert_eq!(app.draft.text, "it froze", "the draft is kept");
    }

    #[test]
    fn a_late_outcome_counts_as_if_in_time() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        app.begin(1, t0, "it froze");
        app.keep(draft("it froze"), form.seen);
        let late = t0 + SEND_DEADLINE + Duration::from_secs(5);
        assert_eq!(form.update(app.send.as_ref(), "", late), Change::Failed);
        assert!(app.finish(1, SENT), "late, but for the latest send");
        assert_eq!(app.draft.text, "", "a success clears the draft");
        assert_eq!(form.update(app.send.as_ref(), "", late), Change::Sent);
        assert_eq!(form.phase, Phase::Sent { number: Some(9), shown: None });
        form.show(late);
        assert_eq!(form.seen, Some(1));
        assert_eq!(form.update(app.send.as_ref(), "", late), Change::None);
        // A late failure is shown as it would have been.
        let mut app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        app.begin(1, t0, "it froze");
        form.update(app.send.as_ref(), "", late);
        app.finish(1, Outcome::Failed(MSG_NETWORK.into()));
        assert_eq!(form.update(app.send.as_ref(), "", late), Change::Failed);
        assert_eq!(form.phase, Phase::Failed(MSG_NETWORK.into()));
    }

    #[test]
    fn an_outcome_for_a_replaced_send_is_dropped() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(form.next_id(&app), t0);
        app.begin(1, t0, "it froze");
        let t1 = t0 + SEND_DEADLINE;
        form.update(app.send.as_ref(), "", t1);
        // Sent again after the deadline: a new id.
        let id = form.next_id(&app);
        assert_eq!(id, 2);
        form.start(id, t1);
        app.begin(id, t1, "it froze");
        assert!(!app.finish(1, SENT), "the first send's outcome is dropped");
        assert_eq!(app.send.as_ref().map(|s| s.outcome.clone()), Some(None));
        assert_eq!(form.update(app.send.as_ref(), "", t1 + Duration::from_secs(1)), Change::None);
        assert_eq!(form.phase, Phase::Sending);
        assert!(app.finish(2, Outcome::Failed(MSG_GENERIC.into())));
        assert!(!app.finish(2, SENT), "one outcome per send");
        assert_eq!(form.update(app.send.as_ref(), "", t1 + Duration::from_secs(2)), Change::Failed);
    }

    #[test]
    fn the_form_keeps_its_own_time_until_the_app_reports_the_send() {
        // The action never reached the app: the deadline still ends the wait.
        let t0 = Instant::now();
        let app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        assert_eq!(form.update(None, "", t0 + Duration::from_secs(29)), Change::None);
        assert_eq!(form.update(None, "", t0 + SEND_DEADLINE), Change::Failed);
        assert_eq!(form.next_id(&app), 2, "past the id it used");
    }

    #[test]
    fn a_form_opening_shows_the_latest_send() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        assert_eq!(Tracker::new(&app, t0).phase, Phase::Editing);
        app.begin(1, t0, "it froze");
        assert_eq!(Tracker::new(&app, t0 + Duration::from_secs(1)).phase, Phase::Sending);
        let mut late = Tracker::new(&app, t0 + SEND_DEADLINE);
        assert_eq!(late.phase, Phase::Failed(MSG_UNCONFIRMED.into()));
        app.finish(1, SENT);
        // A success no form showed yet shows once.
        let mut form = Tracker::new(&app, t0);
        assert_eq!(form.phase, Phase::Sent { number: Some(9), shown: None });
        assert_eq!(late.update(app.send.as_ref(), "", t0 + SEND_DEADLINE), Change::Sent);
        form.show(t0);
        app.keep(draft(""), form.seen);
        form = Tracker::new(&app, t0);
        assert_eq!(form.phase, Phase::Editing);
        // A failure shows until the next send.
        app.begin(2, t0, "it froze");
        app.finish(2, Outcome::Failed(MSG_NETWORK.into()));
        assert_eq!(Tracker::new(&app, t0).phase, Phase::Failed(MSG_NETWORK.into()));
    }

    #[test]
    fn a_success_is_seen_only_once_an_open_form_shows_it() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        // Sent, then the overlay closed before the outcome came.
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        app.begin(1, t0, "it froze");
        app.keep(draft("it froze"), form.seen);
        assert!(app.finish(1, SENT));
        // An overlay opened and closed without opening the form.
        let unopened = Tracker::new(&app, t0 + Duration::from_secs(1));
        app.keep(draft(""), unopened.seen);
        // The next form to open shows the confirmation.
        let t2 = t0 + Duration::from_secs(2);
        let mut form = Tracker::new(&app, t2);
        assert_eq!(form.phase, Phase::Sent { number: Some(9), shown: None });
        form.show(t2);
        assert_eq!(form.phase, Phase::Sent { number: Some(9), shown: Some(t2) });
        app.keep(draft(""), form.seen);
        assert_eq!(Tracker::new(&app, t2).phase, Phase::Editing, "shown once");
        // The same when the success comes while an overlay is open but its
        // form is closed: seen only once the form opens.
        let mut app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        app.begin(1, t0, "it froze");
        app.finish(1, SENT);
        assert_eq!(form.update(app.send.as_ref(), "", t0), Change::Sent);
        assert_eq!(form.seen, None);
        app.keep(draft(""), form.seen);
        let mut form = Tracker::new(&app, t2);
        assert!(matches!(form.phase, Phase::Sent { .. }));
        form.show(t2);
        assert_eq!(form.seen, Some(1));
    }

    #[test]
    fn a_late_success_clears_the_text_only_if_it_was_not_edited_since() {
        let t0 = Instant::now();
        let late = t0 + SEND_DEADLINE + Duration::from_secs(5);
        const EDITED: &str = "it froze, and the sound cut out";
        // The form is open: unlocked at the deadline, then the success.
        for (text, change) in [("it froze ", Change::Sent), ("", Change::Sent), (EDITED, Change::FiledEarlier)] {
            let mut app = Feedback::default();
            let mut form = Tracker::new(&app, t0);
            form.start(1, t0);
            app.begin(1, t0, "it froze");
            assert_eq!(form.update(app.send.as_ref(), "it froze", late), Change::Failed);
            app.finish(1, SENT);
            assert_eq!(form.update(app.send.as_ref(), text, late), change, "{text:?}");
            if change == Change::FiledEarlier {
                assert_eq!(form.phase, Phase::FiledEarlier { number: Some(9) });
            }
            form.show(late);
            assert_eq!(form.seen, Some(1), "shown once");
        }
        // The overlay closed with the edited text before the success came.
        let mut app = Feedback::default();
        app.begin(1, t0, "it froze");
        app.keep(draft(EDITED), None);
        assert!(app.finish(1, SENT));
        assert_eq!(app.draft.text, EDITED, "the edited draft is kept");
        let mut form = Tracker::new(&app, late);
        assert_eq!(form.phase, Phase::FiledEarlier { number: Some(9) });
        form.show(late);
        app.keep(draft(EDITED), form.seen);
        assert_eq!(app.draft.text, EDITED);
        assert_eq!(Tracker::new(&app, late).phase, Phase::Editing, "the note shows once");
        // Not edited: the success clears it, as in time.
        let mut app = Feedback::default();
        app.begin(1, t0, "it froze");
        app.keep(draft("it froze"), None);
        app.finish(1, SENT);
        assert_eq!(app.draft.text, "");
        assert_eq!(Tracker::new(&app, late).phase, Phase::Sent { number: Some(9), shown: None });
    }

    #[test]
    fn a_draft_older_than_a_success_is_not_kept() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        app.begin(1, t0, "the text that was sent");
        app.finish(1, SENT);
        // The overlay closed before it saw the success.
        app.keep(draft("the text that was sent"), None);
        assert_eq!(app.draft.text, "");
        // One that saw it keeps what was typed since.
        app.keep(draft("a new thought"), Some(1));
        assert_eq!(app.draft.text, "a new thought");
        assert_eq!(app.seen, Some(1));
        // A failure keeps the draft.
        app.begin(2, t0, "a new thought");
        app.finish(2, Outcome::Failed(MSG_NETWORK.into()));
        app.keep(draft("try again"), Some(1));
        assert_eq!(app.draft.text, "try again");
    }
}
