//! What the clip-save card and sounds do as saves start and finish,
//! decided here without Windows calls; the tray carries it out. Saves can
//! overlap (a double press), each with its own id, so the card follows all
//! of them on the UI thread:
//! - a save's start chimes and shows "Saving clip" (with how many are
//!   being written when more than one is);
//! - a success ends the working card only when it was the last save still
//!   writing; until then the card stays "Saving clip";
//! - an error is shown, and stays its normal time: neither a later start
//!   nor a success replaces it until then, after which the card is
//!   "Saving clip" again if saves are still writing, else "Clip saved" if
//!   a save succeeded meanwhile (the latest, with no second chime). A save
//!   that fails after its chime also plays the failure sound and leaves
//!   its error, naming the clip, in the overlay, since over a fullscreen
//!   game no card can be shown. One refused before it started (no chime)
//!   only shows its error, as before;
//! - clip start chimes do not cut the failure sound off: a start chime that
//!   would begin while it still plays (for its whole length,
//!   `Chime::duration`) is skipped, though its card still shows. Only clip
//!   start chimes are held back; another failure's sound, or other sounds
//!   such as the recording-saved chime, can still cut it off.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::clip_save::SaveEvent;
use super::overlay::{NoticeKind, clip_detail, saving_detail};
use crate::chime::Chime;

/// A failed save's title, on its card and in the overlay.
const NOT_SAVED: &str = "Clip not saved";

/// What the card shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Card {
    /// Saves being written: the newest one's file, and how many.
    Working { path: PathBuf, count: usize },
    Saved(PathBuf),
    Failed(String),
}

impl Card {
    /// The card's title, text and kind: "Saving clip" once a clip's
    /// content is settled, then the result in its place.
    pub fn text(&self) -> (String, String, NoticeKind) {
        match self {
            Card::Working { path, count: 1 } => ("Saving clip".into(), saving_detail(path), NoticeKind::Working),
            Card::Working { path, count } => (format!("Saving {count} clips"), saving_detail(path), NoticeKind::Working),
            Card::Saved(path) => ("Clip saved".into(), clip_detail(path), NoticeKind::Done),
            Card::Failed(e) => (NOT_SAVED.into(), e.clone(), NoticeKind::Error),
        }
    }
}

/// What to do for one event.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// The card's new content; `None` leaves it as it is.
    pub card: Option<Card>,
    pub sound: Option<Chime>,
    /// What to keep in the overlay's notice: a failed save's error.
    pub note: Option<String>,
    /// When to call `SaveCards::expire`.
    pub expire_at: Option<Instant>,
}

/// The saves the card follows, and how long its error stays. It models the
/// card's time from the events it is given; it does not observe the card.
pub struct SaveCards {
    /// How long an error card stays.
    error_for: Duration,
    /// Saves started and not finished, oldest first.
    writing: Vec<(u64, PathBuf)>,
    /// Until when the error card that is up must stay.
    error_until: Option<Instant>,
    /// The latest success while an error was held, to show once that
    /// error's time is up; forgotten once shown or replaced by a newer
    /// result.
    saved_meanwhile: Option<PathBuf>,
    /// Until when the last failure sound plays.
    failure_until: Option<Instant>,
}

impl SaveCards {
    pub fn new(error_for: Duration) -> Self {
        Self { error_for, writing: Vec::new(), error_until: None, saved_meanwhile: None, failure_until: None }
    }

    /// Save `id`'s event, at `now`.
    pub fn event(&mut self, id: u64, event: SaveEvent, now: Instant) -> Step {
        let held = self.error_until.is_some_and(|until| now < until);
        match event {
            // Started twice: already followed.
            SaveEvent::Started { .. } if self.writing.iter().any(|(i, _)| *i == id) => Step::default(),
            SaveEvent::Started { path } => {
                self.writing.push((id, path));
                let failing = self.failure_until.is_some_and(|until| now < until);
                let sound = (!failing).then_some(Chime::ClipSaved);
                Step { card: (!held).then(|| self.working()).flatten(), sound, ..Step::default() }
            }
            SaveEvent::Finished { result } => {
                let started = self.writing.iter().position(|(i, _)| *i == id).map(|at| self.writing.remove(at).1);
                // A newer result replaces a success held back.
                self.saved_meanwhile = None;
                match result {
                    Ok(path) if held => {
                        self.saved_meanwhile = Some(path);
                        Step::default()
                    }
                    Ok(path) => Step { card: Some(self.working().unwrap_or(Card::Saved(path))), ..Step::default() },
                    Err(e) => {
                        let until = now + self.error_for;
                        self.error_until = Some(until);
                        if started.is_some() {
                            self.failure_until = Some(now + Chime::ClipFailed.duration());
                        }
                        let name = |path: PathBuf| match path.file_name() {
                            Some(name) => name.to_string_lossy().into_owned(),
                            None => path.display().to_string(),
                        };
                        Step {
                            card: Some(Card::Failed(e.clone())),
                            sound: started.is_some().then_some(Chime::ClipFailed),
                            note: started.map(|path| format!("{NOT_SAVED} ({}): {e}", name(path))),
                            expire_at: Some(until),
                        }
                    }
                }
            }
        }
    }

    /// The error card's time is up (asked for by `Step::expire_at`).
    pub fn expire(&mut self, now: Instant) -> Step {
        match self.error_until {
            Some(until) if now < until => Step { expire_at: Some(until), ..Step::default() },
            Some(_) => {
                self.error_until = None;
                // A save still writing wins; its own result replaces the
                // success held back.
                let card = self.working().or_else(|| self.saved_meanwhile.take().map(Card::Saved));
                Step { card, ..Step::default() }
            }
            None => Step::default(),
        }
    }

    fn working(&self) -> Option<Card> {
        let (_, path) = self.writing.last()?;
        Some(Card::Working { path: path.clone(), count: self.writing.len() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ERROR_FOR: Duration = Duration::from_secs(8);

    fn started(name: &str) -> SaveEvent {
        SaveEvent::Started { path: PathBuf::from(name) }
    }

    fn saved(name: &str) -> SaveEvent {
        SaveEvent::Finished { result: Ok(PathBuf::from(name)) }
    }

    fn failed(e: &str) -> SaveEvent {
        SaveEvent::Finished { result: Err(e.into()) }
    }

    fn working(name: &str, count: usize) -> Option<Card> {
        Some(Card::Working { path: PathBuf::from(name), count })
    }

    fn chime(card: Option<Card>) -> Step {
        Step { card, sound: Some(Chime::ClipSaved), ..Step::default() }
    }

    fn card(card: Option<Card>) -> Step {
        Step { card, ..Step::default() }
    }

    /// What each card says.
    #[test]
    fn card_text() {
        let path = PathBuf::from("Destiny2 2026-12-14 20-00-00.mp4");
        let text = |title: &str, detail: &str, kind| (title.to_string(), detail.to_string(), kind);
        let working = |count| Card::Working { path: path.clone(), count }.text();
        assert_eq!(working(1), text("Saving clip", "Destiny2 · writing the file", NoticeKind::Working));
        assert_eq!(working(2), text("Saving 2 clips", "Destiny2 · writing the file", NoticeKind::Working));
        // No such file to read the length from: the game alone.
        assert_eq!(Card::Saved(path.clone()).text(), text("Clip saved", "Destiny2", NoticeKind::Done));
        let failed = Card::Failed("disk full".into());
        assert_eq!(failed.text(), text("Clip not saved", "disk full", NoticeKind::Error));
    }

    #[test]
    fn one_save_chimes_at_its_start_then_shows_its_result() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        assert_eq!(cards.event(1, started("a"), t), chime(working("a", 1)));
        assert_eq!(cards.event(1, saved("a"), t), card(Some(Card::Saved("a".into()))));
    }

    /// A starts, B starts, A finishes while B is still writing: the card
    /// stays "Saving clip" until B is saved.
    #[test]
    fn a_success_does_not_end_another_saves_working_card() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        assert_eq!(cards.event(1, started("a"), t), chime(working("a", 1)));
        assert_eq!(cards.event(2, started("b"), t), chime(working("b", 2)));
        assert_eq!(cards.event(1, saved("a"), t), card(working("b", 1)));
        assert_eq!(cards.event(2, saved("b"), t + ERROR_FOR), card(Some(Card::Saved("b".into()))));
    }

    /// A save that fails after its chime: the error, the failure sound,
    /// and the error kept for the overlay.
    #[test]
    fn a_failure_after_the_chime_sounds_and_is_kept() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started("a"), t);
        let step = cards.event(1, failed("disk full"), t);
        assert_eq!(
            step,
            Step {
                card: Some(Card::Failed("disk full".into())),
                sound: Some(Chime::ClipFailed),
                note: Some("Clip not saved (a): disk full".into()),
                expire_at: Some(t + ERROR_FOR),
            }
        );
    }

    /// A refused save (its `Finished` came without a `Started`) shows its
    /// error, as before: no sound, nothing kept. A save starting during the
    /// error's time, and another's success, leave the error up; after its
    /// time the card is "Saving clip" again while a save is writing.
    #[test]
    fn an_error_stays_its_time_then_the_card_is_working_again() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started("a"), t);
        let refused = cards.event(2, failed("capture isn't running"), t);
        let error = Some(Card::Failed("capture isn't running".into()));
        assert_eq!(refused, Step { card: error, expire_at: Some(t + ERROR_FOR), ..Step::default() });
        // A queued start doesn't hide the error before it was seen.
        assert_eq!(cards.event(3, started("c"), t + Duration::from_millis(100)), chime(None));
        assert_eq!(cards.event(1, saved("a"), t + Duration::from_secs(2)), Step::default());
        // A timer that fires early asks again.
        let early = t + ERROR_FOR - Duration::from_millis(10);
        assert_eq!(cards.expire(early), Step { expire_at: Some(t + ERROR_FOR), ..Step::default() });
        assert_eq!(cards.expire(t + ERROR_FOR), card(working("c", 1)));
        assert_eq!(cards.expire(t + ERROR_FOR), Step::default());
        assert_eq!(cards.event(3, saved("c"), t + ERROR_FOR), card(Some(Card::Saved("c".into()))));
    }

    /// With nothing left writing and nothing saved when the error's time
    /// is up, the card is left to go (it hides itself). A later error
    /// replaces an earlier one at once.
    #[test]
    fn after_an_error_with_nothing_writing_the_card_is_left_alone() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started("a"), t);
        cards.event(1, failed("x"), t);
        assert_eq!(cards.expire(t + ERROR_FOR), Step::default());
        cards.event(3, failed("y"), t + ERROR_FOR);
        let step = cards.event(4, failed("z"), t + ERROR_FOR + Duration::from_secs(1));
        assert_eq!(step.card, Some(Card::Failed("z".into())));
    }

    /// A is writing, B is refused, A finishes 2 s later while B's error is
    /// up: "Clip saved" for A once the error's time is up, without a second
    /// chime, and only once.
    #[test]
    fn a_success_held_back_by_an_error_is_shown_when_its_time_is_up() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started("a"), t);
        cards.event(2, failed("capture isn't running"), t);
        assert_eq!(cards.event(1, saved("a"), t + Duration::from_secs(2)), Step::default());
        assert_eq!(cards.expire(t + ERROR_FOR), card(Some(Card::Saved("a".into()))));
        assert_eq!(cards.expire(t + ERROR_FOR), Step::default());
        // The same after a failure that chimed, and with two successes the
        // latest is shown.
        let mut cards = SaveCards::new(ERROR_FOR);
        for (id, name) in [(1, "a"), (2, "b"), (3, "c")] {
            cards.event(id, started(name), t);
        }
        cards.event(1, failed("disk full"), t);
        cards.event(2, saved("b"), t + Duration::from_secs(1));
        cards.event(3, saved("c"), t + Duration::from_secs(2));
        assert_eq!(cards.expire(t + ERROR_FOR), card(Some(Card::Saved("c".into()))));
    }

    /// A save still writing when the error's time is up wins over a
    /// success held back: "Saving clip", then that save's own result as
    /// usual, which replaces the held success.
    #[test]
    fn a_save_still_writing_wins_over_a_held_back_success() {
        let t = Instant::now();
        let ends = [(saved("c"), Card::Saved("c".into())), (failed("disk full"), Card::Failed("disk full".into()))];
        for (last, shown) in ends {
            let mut cards = SaveCards::new(ERROR_FOR);
            cards.event(1, started("a"), t);
            cards.event(3, started("c"), t);
            cards.event(2, failed("capture isn't running"), t);
            cards.event(1, saved("a"), t + Duration::from_secs(2));
            assert_eq!(cards.expire(t + ERROR_FOR), card(working("c", 1)));
            let at = t + ERROR_FOR + Duration::from_secs(1);
            assert_eq!(cards.event(3, last, at).card, Some(shown.clone()));
            // The held success is gone: nothing comes back at the next end.
            assert_eq!(cards.expire(at + ERROR_FOR), Step::default());
        }
    }

    /// A newer error replaces a success held back: when its own time is up
    /// with nothing writing, the card is left to go.
    #[test]
    fn a_newer_error_replaces_a_held_back_success() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started("a"), t);
        cards.event(2, failed("x"), t);
        cards.event(1, saved("a"), t + Duration::from_secs(1));
        let again = t + Duration::from_secs(2);
        assert_eq!(cards.event(3, failed("y"), again).card, Some(Card::Failed("y".into())));
        assert_eq!(cards.expire(t + ERROR_FOR), Step { expire_at: Some(again + ERROR_FOR), ..Step::default() });
        assert_eq!(cards.expire(again + ERROR_FOR), Step::default());
    }

    /// A save's start right after another's failure sound began doesn't
    /// chime over it, while the sound lasts; its card still shows (once
    /// the error's time is up). After the sound, starts chime again.
    #[test]
    fn a_start_chime_never_cuts_off_the_failure_sound() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started("a"), t);
        assert_eq!(cards.event(1, failed("x"), t).sound, Some(Chime::ClipFailed));
        let during = t + Chime::ClipFailed.duration() - Duration::from_millis(1);
        assert_eq!(cards.event(2, started("b"), during), Step::default());
        assert_eq!(cards.expire(t + ERROR_FOR), card(working("b", 1)));
        let after = t + Chime::ClipFailed.duration();
        assert_eq!(cards.event(3, started("c"), after), chime(working("c", 2)));
        // A refused save plays no failure sound, so it holds back nothing.
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, failed("capture isn't running"), t);
        assert_eq!(cards.event(2, started("b"), t), chime(None));
    }

    /// A second start for a save already followed changes nothing.
    #[test]
    fn a_repeated_start_is_ignored() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started("a"), t);
        assert_eq!(cards.event(1, started("a"), t), Step::default());
        assert_eq!(cards.event(1, saved("a"), t), card(Some(Card::Saved("a".into()))));
    }

    /// The kept error names its clip, so a later good save can't be taken
    /// for it.
    #[test]
    fn the_kept_error_names_its_clip() {
        let t = Instant::now();
        let mut cards = SaveCards::new(ERROR_FOR);
        cards.event(1, started(r"C:\Clips\Destiny2 2026-12-14 20-00-00.mp4"), t);
        let note = cards.event(1, failed("disk full"), t).note;
        assert_eq!(note.as_deref(), Some("Clip not saved (Destiny2 2026-12-14 20-00-00.mp4): disk full"));
    }
}
