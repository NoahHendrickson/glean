//! Feedback and bug reports: the parts that need no Windows, so they are
//! tested on any OS.
//!
//! The overlay's form sends what the person typed, with a few facts about
//! the app, to a small relay the project hosts; the relay files it as an
//! issue on the public GitHub tracker. Nobody signs in to anything and no
//! browser opens.
//!
//! What goes with the text (`AppInfo`) is built only from numbers, fixed
//! words and what Windows says about itself and the graphics card. No
//! string from the settings file is copied into it, so the clips folder
//! (a path with the user's name in it), device names and hotkeys can't get
//! in. The form shows these exact values before anything is sent.
//!
//! The network call lives in `platform::feedback`; the form in
//! `platform::overlay::feedback_form` and `feedback_input`.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{Config, ReplayStorage};
use crate::rate_control::{QualityOption, RateControl};
use crate::update::CURRENT_VERSION;

/// The production relay. The one place its address is written.
pub const RELAY_URL: &str = "https://reverie-feedback.vercel.app/api/feedback";

/// The longest text accepted, after trimming. Counted in UTF-16 code units,
/// the way JavaScript's `string.length` counts (the relay runs on
/// JavaScript). That is never fewer than the characters, so a text within
/// this limit is within it however the relay counts characters.
pub const MAX_TEXT: usize = 4000;

/// The longest `app` field.
pub const MAX_FIELD: usize = 200;

/// The largest answer read from the relay. Its answers are a few dozen bytes.
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024;

/// What to show when the person has typed this much: the counter appears.
pub const COUNTER_FROM: usize = MAX_TEXT - 400;

/// A generic User-Agent with nothing about the user or the PC in it.
pub fn user_agent() -> String {
    format!("glean-feedback/{CURRENT_VERSION}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReportKind {
    Bug,
    Feedback,
}

impl ReportKind {
    pub fn label(self) -> &'static str {
        match self {
            ReportKind::Bug => "Bug",
            ReportKind::Feedback => "Feedback",
        }
    }

    /// The text box's placeholder.
    pub fn placeholder(self) -> &'static str {
        match self {
            ReportKind::Bug => "What happened, and what did you expect?",
            ReportKind::Feedback => "What would make the app better?",
        }
    }
}

/// What Windows says about this PC, read by `platform::feedback`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemInfo {
    /// "Windows 11 26300.7019".
    pub os: String,
    /// The graphics card the app encodes on, as its driver names it.
    pub gpu: String,
    /// The captured monitor's mode: width, height and refresh rate (0 when
    /// Windows doesn't say).
    pub display: Option<(u32, u32, u32)>,
}

/// The facts sent with a report. Field names are the relay's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub os: String,
    pub gpu: String,
    pub display: String,
    pub settings: String,
}

impl AppInfo {
    /// `capture_size` is what is being captured, if capture is running; it
    /// wins over the monitor's mode for the size.
    pub fn new(sys: &SystemInfo, cfg: &Config, capture_size: Option<(u32, u32)>) -> Self {
        let display = match (sys.display, capture_size) {
            (Some((_, _, hz)), Some((w, h))) => display_line(w, h, hz),
            (Some((w, h, hz)), None) => display_line(w, h, hz),
            (None, Some((w, h))) => display_line(w, h, 0),
            (None, None) => "unknown".into(),
        };
        Self {
            version: field(CURRENT_VERSION),
            os: system_field(&sys.os),
            gpu: system_field(&sys.gpu),
            display: field(&display),
            settings: field(&settings_line(cfg)),
        }
    }

    /// The fields as the form lists them, in order.
    pub fn rows(&self) -> [(&'static str, &str); 5] {
        [
            ("App version", &self.version),
            ("Windows", &self.os),
            ("Graphics card", &self.gpu),
            ("Display", &self.display),
            ("Settings", &self.settings),
        ]
    }
}

/// "2560x1440 at 240 Hz", or without the rate when it isn't known.
pub fn display_line(w: u32, h: u32, hz: u32) -> String {
    if hz > 1 { format!("{w}x{h} at {hz} Hz") } else { format!("{w}x{h}") }
}

/// "Windows 11 26300.7019" from the build number and its update revision.
/// Builds from 22000 on are Windows 11 (Windows still calls itself 10 in
/// most places it reports a name).
pub fn os_line(build: u32, revision: Option<u32>) -> String {
    let name = if build >= 22000 { "Windows 11" } else { "Windows 10" };
    match revision {
        Some(r) => format!("{name} {build}.{r}"),
        None => format!("{name} {build}"),
    }
}

/// The recording settings in one short line, such as "AV1, 120 fps, High,
/// Max 150 Mbps, 1 min buffer on the SSD". Only parsed values and numbers
/// are used, never the text of a setting.
pub fn settings_line(cfg: &Config) -> String {
    let codec = cfg.codec().ok();
    let codec_name = codec.map_or("unknown codec", |c| c.label());
    let quality = match (cfg.rate_control(), codec) {
        (Ok(rate), Some(codec)) => match QualityOption::of(rate, codec) {
            Some(QualityOption::High) => "High".to_string(),
            Some(QualityOption::Ultra) => "Ultra".to_string(),
            None => rate_words(rate),
        },
        (Ok(rate), None) => rate_words(rate),
        (Err(_), _) => "unknown rate control".to_string(),
    };
    let place = match cfg.storage() {
        Ok(ReplayStorage::Disk) => "on the SSD",
        Ok(ReplayStorage::Memory) => "in RAM",
        Err(_) => "in an unknown place",
    };
    format!(
        "{codec_name}, {} fps, {quality}, Max {} Mbps, {} buffer {place}",
        cfg.video.fps,
        cfg.video.bitrate_mbps,
        length(cfg.replay.seconds)
    )
}

/// A rate control mode set by hand, in words.
fn rate_words(rate: RateControl) -> String {
    match rate {
        RateControl::Flat => "flat bitrate".into(),
        RateControl::Peak { average_mbps } => format!("peak, average {average_mbps} Mbps"),
        RateControl::Quality { level } => format!("quality level {level}"),
    }
}

/// "90 s", "1 min", "2 min 30 s".
fn length(secs: u32) -> String {
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// Length as the relay counts it (see `MAX_TEXT`).
pub fn text_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// At most `max` UTF-16 code units of `s`, cut at a character boundary.
pub fn cut(s: &str, max: usize) -> &str {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &s[..i];
        }
    }
    s
}

/// One `app` field: control characters become spaces, runs of spaces one,
/// and it is cut to `MAX_FIELD`.
pub fn field(s: &str) -> String {
    let clean: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let words: Vec<&str> = clean.split_whitespace().collect();
    cut(&words.join(" "), MAX_FIELD).to_string()
}

/// A value read from Windows. Nothing it says about itself should look
/// like a path, but if one ever does, it is not sent.
fn system_field(s: &str) -> String {
    let f = field(s);
    if f.is_empty() || f.contains(['\\', '/']) { "unknown".into() } else { f }
}

/// What the form sends. Built by `Report::new`, which checks the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub kind: ReportKind,
    pub text: String,
    pub app: AppInfo,
}

impl Report {
    /// None when the text is empty (or only spaces) or too long after
    /// trimming.
    pub fn new(kind: ReportKind, text: &str, app: AppInfo) -> Option<Self> {
        let text = text.trim();
        (!text.is_empty() && text_len(text) <= MAX_TEXT).then(|| Self { kind, text: text.to_string(), app })
    }

    pub fn to_json(&self) -> String {
        // Plain strings and an enum: serialising can't fail.
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// How a send ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// With the issue's number, if the relay said it.
    Sent { number: Option<u64> },
    /// A plain sentence to show.
    Failed(String),
}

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
    pub outcome: Option<Outcome>,
}

/// A send as the form sees it at some moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendView {
    Waiting,
    /// `SEND_DEADLINE` passed with no outcome.
    Unconfirmed,
    Done(Outcome),
}

impl Send {
    pub fn view(&self, now: Instant) -> SendView {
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
    pub fn next_id(&self) -> u64 {
        self.send.as_ref().map_or(1, |s| s.id + 1)
    }

    /// A form started send `id`, pressed at `started`. It replaces the
    /// latest: an outcome for that one is dropped from now on.
    pub fn begin(&mut self, id: u64, started: Instant) {
        self.send = Some(Send { id, started, outcome: None });
    }

    /// A worker's outcome, applied only if it is for the latest send, late
    /// or not. A success clears the draft. Returns false if it was dropped.
    pub fn finish(&mut self, id: u64, outcome: Outcome) -> bool {
        let Some(send) = self.send.as_mut().filter(|s| s.id == id && s.outcome.is_none()) else { return false };
        if matches!(outcome, Outcome::Sent { .. }) {
            self.draft = Draft { kind: self.draft.kind, ..Draft::default() };
        }
        send.outcome = Some(outcome);
        true
    }

    /// An overlay closed with this draft, having shown the outcome of send
    /// `seen`. A draft from a form that never saw the latest send succeed
    /// is older than the success, which cleared it: it is not kept.
    pub fn keep(&mut self, draft: Draft, seen: Option<u64>) {
        let unseen_success = self.send.as_ref().is_some_and(|s| matches!(s.outcome, Some(Outcome::Sent { .. })) && seen != Some(s.id));
        if !unseen_success {
            self.draft = draft;
        }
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
    Failed(String),
}

/// What changed when the form caught up with its send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    None,
    /// The report was filed: the text goes.
    Sent,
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
    /// The latest send whose outcome this form showed.
    pub seen: Option<u64>,
}

impl Tracker {
    /// For a form opening on the app's state at `now`.
    pub fn new(app: &Feedback, now: Instant) -> Self {
        let mut t = Self { phase: Phase::Editing, waiting: None, seen: app.seen };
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
                    t.phase = Phase::Sent { number, shown: None };
                    t.seen = Some(s.id);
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
    /// had it) at `now`. Until the app reports the send, the form keeps its
    /// own time for the deadline.
    pub fn update(&mut self, latest: Option<&Send>, now: Instant) -> Change {
        let Some((id, started, gave_up)) = self.waiting else { return Change::None };
        let view = match latest {
            Some(s) if s.id == id => s.view(now),
            _ => Send { id, started, outcome: None }.view(now),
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
                self.seen = Some(id);
                match outcome {
                    Outcome::Sent { number } => {
                        self.phase = Phase::Sent { number, shown: None };
                        Change::Sent
                    }
                    Outcome::Failed(m) => {
                        self.phase = Phase::Failed(m);
                        Change::Failed
                    }
                }
            }
        }
    }
}

pub const MSG_NETWORK: &str = "Couldn't reach the report service. Check your connection and try again.";
/// The relay may have filed it: a gateway error, no answer in time, or the
/// connection lost after the report went out.
pub const MSG_UNCONFIRMED: &str = "We couldn't confirm that your report was filed. Sending again may create a duplicate.";
const MSG_UNAVAILABLE: &str = "Reports can't be sent right now. Try again later.";
const MSG_REJECTED: &str = "The report service didn't accept this report. Check the text and try again.";
pub const MSG_GENERIC: &str = "The report couldn't be sent. Try again later.";
const MSG_TOO_MANY: &str = "Too many reports from this connection just now.";

/// The relay's JSON answer. Every field is optional: anything else is
/// ignored.
#[derive(Deserialize, Default)]
struct Answer {
    ok: Option<bool>,
    number: Option<u64>,
    error: Option<String>,
}

/// The relay's answer as an outcome. Only a 201 means the issue was filed;
/// its body adds the number when it can be read. The body is read as JSON
/// only when `content_type` says it is JSON: the host's own firewall answers
/// some requests in plain text.
pub fn outcome(status: u32, content_type: Option<&str>, retry_after: Option<&str>, body: &[u8]) -> Outcome {
    let answer: Option<Answer> = if is_json(content_type) { serde_json::from_slice(body).ok() } else { None };
    let failed = |s: &str| Outcome::Failed(s.to_string());
    match status {
        201 => Outcome::Sent { number: answer.filter(|a| a.ok != Some(false)).and_then(|a| a.number).filter(|&n| n > 0) },
        429 => Outcome::Failed(too_many(retry_after)),
        503 => failed(MSG_UNAVAILABLE),
        400 => match answer.and_then(|a| a.error).filter(|e| plain(e)) {
            Some(e) => Outcome::Failed(e.trim().to_string()),
            None => failed(MSG_REJECTED),
        },
        // The relay's contract: a gateway error can come after the issue
        // was created.
        502 | 504 => failed(MSG_UNCONFIRMED),
        _ => failed(MSG_GENERIC),
    }
}

/// The media type, before any parameters, is `application/json`.
fn is_json(content_type: Option<&str>) -> bool {
    content_type.and_then(|t| t.split(';').next()).is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

/// The longest wait read from `Retry-After`; anything longer is not believed.
const MAX_RETRY_AFTER: u64 = 24 * 60 * 60;

/// "Too many reports ... Try again in N minutes.", from `Retry-After` in
/// seconds. Without one (the host's firewall sends none), or with anything
/// but a plain number of seconds up to a day, about 10 minutes.
fn too_many(retry_after: Option<&str>) -> String {
    let secs = retry_after
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&s| s <= MAX_RETRY_AFTER);
    let when = match secs {
        None => "about 10 minutes".to_string(),
        Some(0..=60) => "a minute".to_string(),
        Some(s) => format!("{} minutes", s.div_ceil(60)),
    };
    format!("{MSG_TOO_MANY} Try again in {when}.")
}

/// A send that ended without an answer. `maybe_sent`: the report may have
/// reached the relay (the connection was lost after it went out), so it may
/// have been filed.
pub fn no_answer(maybe_sent: bool) -> (Outcome, Category) {
    if maybe_sent {
        (Outcome::Failed(MSG_UNCONFIRMED.into()), Category::Unconfirmed)
    } else {
        (Outcome::Failed(MSG_NETWORK.into()), Category::NotSent)
    }
}

/// How a send ended, in the app's own words, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Filed,
    RateLimited,
    Unavailable,
    Rejected,
    /// It may have been filed: see `MSG_UNCONFIRMED`.
    Unconfirmed,
    /// The report never left the PC.
    NotSent,
    /// Any other answer.
    Unexpected,
}

impl Category {
    /// The category of an answer with this status, as `outcome` maps it.
    pub fn of_status(status: u32) -> Self {
        match status {
            201 => Category::Filed,
            429 => Category::RateLimited,
            503 => Category::Unavailable,
            400 => Category::Rejected,
            502 | 504 => Category::Unconfirmed,
            _ => Category::Unexpected,
        }
    }

    fn words(self) -> &'static str {
        match self {
            Category::Filed => "filed",
            Category::RateLimited => "refused: too many reports",
            Category::Unavailable => "refused: service unavailable",
            Category::Rejected => "refused: report rejected",
            Category::Unconfirmed => "not confirmed",
            Category::NotSent => "not sent",
            Category::Unexpected => "failed: unexpected answer",
        }
    }
}

/// The log line for a finished send. Only the status code is taken from
/// the answer: its body (which could repeat the report's text), its type
/// and its other headers never reach the log. `error` is the app's own
/// description of a failure that had no answer.
pub fn log_line(kind: ReportKind, status: Option<u32>, elapsed: Duration, category: Category, error: Option<&str>) -> String {
    let kind = kind.label().to_ascii_lowercase();
    let status = status.map(|s| format!(" (HTTP {s})")).unwrap_or_default();
    let error = error.map(|e| format!(": {e}")).unwrap_or_default();
    format!("feedback: {kind} report {} after {} ms{status}{error}", category.words(), elapsed.as_millis())
}

/// A sentence from the relay that is fit to show as it is: short, one line,
/// and no markup or JSON.
fn plain(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.chars().count() <= 160
        && !s.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | '{' | '}' | '[' | ']' | '\\' | '`'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sys() -> SystemInfo {
        SystemInfo { os: "Windows 11 26300.7019".into(), gpu: "NVIDIA GeForce RTX 5090".into(), display: Some((2560, 1440, 240)) }
    }

    fn json(s: &str) -> serde_json::Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn default_settings_line() {
        let cfg = Config::default();
        let line = settings_line(&cfg);
        assert!(line.starts_with("AV1, "), "{line}");
        assert!(line.contains(" fps, High, Max "), "{line}");
        assert!(line.ends_with(" buffer on the SSD"), "{line}");
    }

    #[test]
    fn settings_line_by_hand() {
        let mut cfg = Config::default();
        cfg.video.codec = "hevc".into();
        cfg.video.fps = 120;
        cfg.video.bitrate_mbps = 150;
        cfg.replay.seconds = 150;
        cfg.replay.storage = "memory".into();
        cfg.video.rate_control = "flat".into();
        assert_eq!(settings_line(&cfg), "HEVC, 120 fps, flat bitrate, Max 150 Mbps, 2 min 30 s buffer in RAM");
        cfg.video.rate_control = "peak".into();
        cfg.video.average_mbps = Some(80);
        assert!(settings_line(&cfg).contains(", peak, average 80 Mbps, "));
        cfg.video.rate_control = "quality".into();
        cfg.video.quality = Some(33);
        assert!(settings_line(&cfg).contains(", quality level 33, "));
        cfg.video.quality = Some(QualityOption::Ultra.level(crate::media::VideoCodec::Hevc));
        assert!(settings_line(&cfg).contains(", Ultra, "));
        cfg.replay.seconds = 45;
        assert!(settings_line(&cfg).contains(", 45 s buffer"));
    }

    #[test]
    fn settings_from_a_broken_file_say_unknown_not_the_text() {
        let mut cfg = Config::default();
        cfg.video.codec = "C:\\Users\\Noah\\codec".into();
        cfg.video.rate_control = "Noah's mode".into();
        cfg.replay.storage = "D:\\Noah".into();
        let line = settings_line(&cfg);
        assert!(!line.contains("Noah") && !line.contains('\\'), "{line}");
        assert!(line.contains("unknown codec") && line.contains("unknown rate control") && line.contains("unknown place"));
    }

    #[test]
    fn no_path_or_name_gets_into_the_app_fields() {
        let mut cfg = Config::default();
        cfg.output.folder = "C:\\Users\\NoahJames\\Videos\\Clips".into();
        cfg.audio.mic_device = "{0.0.1.00000000}.{secret-id}".into();
        cfg.audio.mic_device_name = "NoahJames's AirPods".into();
        cfg.audio.system_device_name = "Speakers (NoahJames-PC)".into();
        cfg.hotkeys.save_clip = "Alt+F10".into();
        cfg.hotkeys.record = "Ctrl+Shift+R".into();
        let mut s = sys();
        // A path from Windows, however unlikely, is dropped too.
        s.gpu = "C:\\Users\\NoahJames\\gpu".into();
        let app = AppInfo::new(&s, &cfg, Some((2560, 1440)));
        let all = serde_json::to_string(&app).unwrap();
        for bad in ["NoahJames", "Users", "Videos", "AirPods", "secret", "Alt+F10", "Ctrl+Shift", "\\", "/", "PC"] {
            assert!(!all.contains(bad), "{bad} in {all}");
        }
        assert_eq!(app.gpu, "unknown");
        assert_eq!(app.display, "2560x1440 at 240 Hz");
        assert_eq!(app.version, CURRENT_VERSION);
    }

    #[test]
    fn display_and_os_lines() {
        let cfg = Config::default();
        let mut s = sys();
        assert_eq!(AppInfo::new(&s, &cfg, None).display, "2560x1440 at 240 Hz");
        // The captured size wins over the monitor's mode.
        assert_eq!(AppInfo::new(&s, &cfg, Some((1920, 1080))).display, "1920x1080 at 240 Hz");
        s.display = Some((3840, 2160, 0));
        assert_eq!(AppInfo::new(&s, &cfg, None).display, "3840x2160");
        s.display = None;
        assert_eq!(AppInfo::new(&s, &cfg, Some((1920, 1080))).display, "1920x1080");
        assert_eq!(AppInfo::new(&s, &cfg, None).display, "unknown");
        s.os = String::new();
        assert_eq!(AppInfo::new(&s, &cfg, None).os, "unknown");
        assert_eq!(os_line(26300, Some(7019)), "Windows 11 26300.7019");
        assert_eq!(os_line(19045, None), "Windows 10 19045");
    }

    #[test]
    fn fields_are_cleaned_and_cut_to_200() {
        assert_eq!(field("  NVIDIA\tGeForce\n RTX  5090 "), "NVIDIA GeForce RTX 5090");
        let long = "x".repeat(500);
        assert_eq!(field(&long).len(), MAX_FIELD);
        // Cut by UTF-16 units, at a character boundary: a 2-unit character
        // that would end at 201 is left out.
        let s = format!("{}\u{1D11E}", "a".repeat(199));
        assert_eq!(field(&s), "a".repeat(199));
        let s = format!("{}\u{e9}\u{e9}", "a".repeat(199));
        assert_eq!(field(&s), format!("{}\u{e9}", "a".repeat(199)));
        let mut s = sys();
        s.gpu = "G".repeat(300);
        let app = AppInfo::new(&s, &Config::default(), None);
        for (_, v) in app.rows() {
            assert!(text_len(v) <= MAX_FIELD);
        }
    }

    #[test]
    fn text_is_trimmed_and_limited_in_utf16_units() {
        let app = AppInfo::new(&sys(), &Config::default(), None);
        assert!(Report::new(ReportKind::Bug, "", app.clone()).is_none());
        assert!(Report::new(ReportKind::Bug, " \n\t \u{3000}", app.clone()).is_none());
        let r = Report::new(ReportKind::Bug, "  it crashed \n", app.clone()).unwrap();
        assert_eq!(r.text, "it crashed");
        // Spaces around don't count toward the limit.
        let full = format!("  {}  ", "a".repeat(MAX_TEXT));
        assert_eq!(Report::new(ReportKind::Feedback, &full, app.clone()).unwrap().text.len(), MAX_TEXT);
        assert!(Report::new(ReportKind::Feedback, &"a".repeat(MAX_TEXT + 1), app.clone()).is_none());
        // Non-ASCII: "e" with an accent is one unit (two UTF-8 bytes); an
        // emoji outside the BMP is two.
        assert!(Report::new(ReportKind::Bug, &"\u{e9}".repeat(MAX_TEXT), app.clone()).is_some());
        assert!(Report::new(ReportKind::Bug, &"\u{1D11E}".repeat(MAX_TEXT / 2), app.clone()).is_some());
        assert!(Report::new(ReportKind::Bug, &"\u{1D11E}".repeat(MAX_TEXT / 2 + 1), app).is_none());
        assert_eq!(text_len("a\u{e9}\u{1D11E}"), 4);
    }

    #[test]
    fn json_escapes_quotes_new_lines_and_non_ascii() {
        let app = AppInfo::new(&sys(), &Config::default(), Some((2560, 1440)));
        let text = "He said \"stop\"\nthen\ttab \\ slash, caf\u{e9}, \u{1D11E}, \u{0001}";
        let r = Report::new(ReportKind::Bug, text, app).unwrap();
        let s = r.to_json();
        assert!(s.contains(r#"\"stop\""#) && s.contains(r"\n") && s.contains(r"\t") && s.contains(r"\\"), "{s}");
        assert!(s.contains(r"\u0001"), "{s}");
        assert!(!s.contains('\n'), "{s}");
        let v = json(&s);
        assert_eq!(v["kind"], "bug");
        assert_eq!(v["text"], text);
        assert_eq!(v["app"]["version"], CURRENT_VERSION);
        assert_eq!(v["app"]["os"], "Windows 11 26300.7019");
        assert_eq!(v["app"]["gpu"], "NVIDIA GeForce RTX 5090");
        assert_eq!(v["app"]["display"], "2560x1440 at 240 Hz");
        let keys: Vec<&String> = v["app"].as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 5, "{keys:?}");
        assert_eq!(v.as_object().unwrap().len(), 3);
        let feedback = Report::new(ReportKind::Feedback, "x", r.app.clone()).unwrap();
        assert_eq!(json(&feedback.to_json())["kind"], "feedback");
    }

    const JSON: Option<&str> = Some("application/json; charset=utf-8");

    #[test]
    fn answers_map_to_messages() {
        let created = br#"{"ok": true, "number": 123, "url": "https://github.com/x/y/issues/123"}"#;
        assert_eq!(outcome(201, JSON, None, created), Outcome::Sent { number: Some(123) });
        assert_eq!(outcome(201, JSON, None, b"garbage"), Outcome::Sent { number: None });
        assert_eq!(outcome(201, None, None, created), Outcome::Sent { number: None });
        assert_eq!(outcome(201, None, None, b""), Outcome::Sent { number: None });
        assert_eq!(outcome(200, JSON, None, br#"{"ok": false}"#), Outcome::Failed(MSG_GENERIC.into()));

        let msg = |status, ct, retry: Option<&str>, body: &[u8]| outcome(status, ct, retry, body);
        let failed = |s: &str| Outcome::Failed(s.into());
        let limited = br#"{"ok": false, "error": "Slow down."}"#;
        assert_eq!(
            msg(429, JSON, Some("600"), limited),
            failed("Too many reports from this connection just now. Try again in 10 minutes.")
        );
        assert_eq!(msg(429, JSON, Some("61"), limited), failed("Too many reports from this connection just now. Try again in 2 minutes."));
        assert_eq!(msg(429, JSON, Some("30"), limited), failed("Too many reports from this connection just now. Try again in a minute."));
        // The host's firewall: plain text, no Retry-After.
        let firewall = msg(429, Some("text/plain"), None, b"Too Many Requests");
        assert_eq!(firewall, failed("Too many reports from this connection just now. Try again in about 10 minutes."));
        // A date in Retry-After isn't read.
        assert_eq!(msg(429, JSON, Some("Wed, 21 Oct 2026 07:28:00 GMT"), b""), firewall);

        assert_eq!(msg(503, JSON, None, br#"{"ok": false, "error": "Not configured."}"#), failed(MSG_UNAVAILABLE));
        assert_eq!(msg(400, JSON, None, br#"{"ok": false, "error": "The text is empty."}"#), failed("The text is empty."));
        // The relay's own sentence only when it is JSON, short and plain.
        assert_eq!(msg(400, Some("text/plain"), None, br#"{"ok": false, "error": "The text is empty."}"#), failed(MSG_REJECTED));
        assert_eq!(msg(400, JSON, None, br#"{"ok": false, "error": "<html>bad</html>"}"#), failed(MSG_REJECTED));
        assert_eq!(msg(400, JSON, None, br#"{"ok": false, "error": "line one\nline two"}"#), failed(MSG_REJECTED));
        let long = format!(r#"{{"ok": false, "error": "{}"}}"#, "word ".repeat(60));
        assert_eq!(msg(400, JSON, None, long.as_bytes()), failed(MSG_REJECTED));
        assert_eq!(msg(400, JSON, None, b"not json"), failed(MSG_REJECTED));
        for status in [200, 202, 204, 301, 302, 404, 405, 413, 500, 0] {
            assert_eq!(msg(status, JSON, None, br#"{"ok": false, "error": "Something internal."}"#), failed(MSG_GENERIC), "{status}");
        }
    }

    #[test]
    fn only_201_means_sent() {
        let generic = Outcome::Failed("The report couldn't be sent. Try again later.".into());
        assert_eq!(outcome(200, Some("text/html"), None, b"<html>Welcome</html>"), generic);
        assert_eq!(outcome(200, JSON, None, b"{}"), generic);
        assert_eq!(outcome(200, JSON, None, br#"{"ok": true, "number": 5}"#), generic);
        assert_eq!(outcome(204, None, None, b""), generic);
        // A 201 whose body can't be read still filed the issue.
        assert_eq!(outcome(201, JSON, None, b"{not json"), Outcome::Sent { number: None });
        assert_eq!(outcome(201, Some("text/html"), None, b"<html></html>"), Outcome::Sent { number: None });
    }

    #[test]
    fn gateway_errors_may_have_filed_it() {
        let unconfirmed = Outcome::Failed("We couldn't confirm that your report was filed. Sending again may create a duplicate.".into());
        for status in [502, 504] {
            assert_eq!(outcome(status, JSON, None, br#"{"ok": false}"#), unconfirmed, "{status}");
            assert_eq!(outcome(status, Some("text/html"), None, b"<html>Bad gateway</html>"), unconfirmed, "{status}");
        }
    }

    #[test]
    fn json_is_the_media_type_and_retry_after_plain_seconds() {
        let rejected = Outcome::Failed("The report service didn't accept this report. Check the text and try again.".into());
        let body = br#"{"ok": false, "error": "The text is empty."}"#;
        assert_eq!(outcome(400, Some("text/plain; note=json"), None, body), rejected);
        assert_eq!(outcome(400, Some("application/jsonx"), None, body), rejected);
        assert_eq!(outcome(400, Some("application/problem+json"), None, body), rejected);
        let ok = Outcome::Failed("The text is empty.".into());
        assert_eq!(outcome(400, Some("Application/JSON"), None, body), ok);
        assert_eq!(outcome(400, Some(" application/json ; charset=utf-8"), None, body), ok);
        let wait = |retry| match outcome(429, None, Some(retry), b"") {
            Outcome::Failed(m) => m,
            o => panic!("{o:?}"),
        };
        let generic = "Too many reports from this connection just now. Try again in about 10 minutes.";
        assert_eq!(wait("18446744073709551615"), generic);
        assert_eq!(wait("86401"), generic);
        assert_eq!(wait("+60"), generic);
        assert_eq!(wait("1.5"), generic);
        assert_eq!(wait("-1"), generic);
        assert_eq!(wait("86400"), "Too many reports from this connection just now. Try again in 1440 minutes.");
        assert_eq!(wait(" 120 "), "Too many reports from this connection just now. Try again in 2 minutes.");
    }

    #[test]
    fn nothing_from_an_answer_but_its_status_reaches_the_log() {
        let secret = "MY-SECRET-REPORT-TEXT";
        let error = format!(r#"{{"ok": false, "error": "{secret}", "number": 4242}}"#);
        let types = [Some("application/json"), Some(secret), None];
        for status in [200, 201, 400, 429, 500, 502, 503, 504] {
            for ct in types {
                let o = outcome(status, ct, Some(secret), error.as_bytes());
                let line = log_line(ReportKind::Bug, Some(status), Duration::from_millis(812), Category::of_status(status), None);
                assert!(!line.contains(secret) && !line.contains("4242"), "{line}");
                assert!(line.contains(&format!("HTTP {status}")) && line.contains("812 ms"), "{line}");
                // The category agrees with the outcome.
                assert_eq!(matches!(o, Outcome::Sent { .. }), Category::of_status(status) == Category::Filed, "{status}");
            }
        }
        assert_eq!(
            log_line(ReportKind::Feedback, Some(201), Duration::from_millis(90), Category::Filed, None),
            "feedback: feedback report filed after 90 ms (HTTP 201)"
        );
        let (o, c) = no_answer(false);
        assert_eq!((o, c), (Outcome::Failed(MSG_NETWORK.into()), Category::NotSent));
        let line = log_line(ReportKind::Bug, None, Duration::from_secs(2), c, Some("couldn't resolve the name"));
        assert_eq!(line, "feedback: bug report not sent after 2000 ms: couldn't resolve the name");
        assert_eq!(no_answer(true), (Outcome::Failed(MSG_UNCONFIRMED.into()), Category::Unconfirmed));
    }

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
        app.begin(id, t0);
        assert_eq!(form.phase, Phase::Sending);
        assert_eq!(form.update(app.send.as_ref(), t0 + SEND_DEADLINE - Duration::from_millis(1)), Change::None);
        assert_eq!(form.phase, Phase::Sending);
        assert_eq!(form.update(app.send.as_ref(), t0 + SEND_DEADLINE), Change::Failed);
        assert_eq!(form.phase, Phase::Failed(MSG_UNCONFIRMED.into()));
        // Said once.
        assert_eq!(form.update(app.send.as_ref(), t0 + 2 * SEND_DEADLINE), Change::None);
        assert_eq!(app.draft.text, "it froze", "the draft is kept");
    }

    #[test]
    fn a_late_outcome_counts_as_if_in_time() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        app.begin(1, t0);
        app.keep(draft("it froze"), form.seen);
        let late = t0 + SEND_DEADLINE + Duration::from_secs(5);
        assert_eq!(form.update(app.send.as_ref(), late), Change::Failed);
        assert!(app.finish(1, SENT), "late, but for the latest send");
        assert_eq!(app.draft.text, "", "a success clears the draft");
        assert_eq!(form.update(app.send.as_ref(), late), Change::Sent);
        assert_eq!(form.phase, Phase::Sent { number: Some(9), shown: None });
        assert_eq!(form.seen, Some(1));
        assert_eq!(form.update(app.send.as_ref(), late), Change::None);
        // A late failure is shown as it would have been.
        let mut app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        app.begin(1, t0);
        form.update(app.send.as_ref(), late);
        app.finish(1, Outcome::Failed(MSG_NETWORK.into()));
        assert_eq!(form.update(app.send.as_ref(), late), Change::Failed);
        assert_eq!(form.phase, Phase::Failed(MSG_NETWORK.into()));
    }

    #[test]
    fn an_outcome_for_a_replaced_send_is_dropped() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(form.next_id(&app), t0);
        app.begin(1, t0);
        let t1 = t0 + SEND_DEADLINE;
        form.update(app.send.as_ref(), t1);
        // Sent again after the deadline: a new id.
        let id = form.next_id(&app);
        assert_eq!(id, 2);
        form.start(id, t1);
        app.begin(id, t1);
        assert!(!app.finish(1, SENT), "the first send's outcome is dropped");
        assert_eq!(app.send.as_ref().map(|s| s.outcome.clone()), Some(None));
        assert_eq!(form.update(app.send.as_ref(), t1 + Duration::from_secs(1)), Change::None);
        assert_eq!(form.phase, Phase::Sending);
        assert!(app.finish(2, Outcome::Failed(MSG_GENERIC.into())));
        assert!(!app.finish(2, SENT), "one outcome per send");
        assert_eq!(form.update(app.send.as_ref(), t1 + Duration::from_secs(2)), Change::Failed);
    }

    #[test]
    fn the_form_keeps_its_own_time_until_the_app_reports_the_send() {
        // The action never reached the app: the deadline still ends the wait.
        let t0 = Instant::now();
        let app = Feedback::default();
        let mut form = Tracker::new(&app, t0);
        form.start(1, t0);
        assert_eq!(form.update(None, t0 + Duration::from_secs(29)), Change::None);
        assert_eq!(form.update(None, t0 + SEND_DEADLINE), Change::Failed);
        assert_eq!(form.next_id(&app), 2, "past the id it used");
    }

    #[test]
    fn a_form_opening_shows_the_latest_send() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        assert_eq!(Tracker::new(&app, t0).phase, Phase::Editing);
        app.begin(1, t0);
        assert_eq!(Tracker::new(&app, t0 + Duration::from_secs(1)).phase, Phase::Sending);
        let mut late = Tracker::new(&app, t0 + SEND_DEADLINE);
        assert_eq!(late.phase, Phase::Failed(MSG_UNCONFIRMED.into()));
        app.finish(1, SENT);
        // A success no form showed yet shows once.
        let mut form = Tracker::new(&app, t0);
        assert_eq!(form.phase, Phase::Sent { number: Some(9), shown: None });
        assert_eq!(late.update(app.send.as_ref(), t0 + SEND_DEADLINE), Change::Sent);
        app.keep(draft(""), form.seen);
        form = Tracker::new(&app, t0);
        assert_eq!(form.phase, Phase::Editing);
        // A failure shows until the next send.
        app.begin(2, t0);
        app.finish(2, Outcome::Failed(MSG_NETWORK.into()));
        assert_eq!(Tracker::new(&app, t0).phase, Phase::Failed(MSG_NETWORK.into()));
    }

    #[test]
    fn a_draft_older_than_a_success_is_not_kept() {
        let t0 = Instant::now();
        let mut app = Feedback::default();
        app.begin(1, t0);
        app.finish(1, SENT);
        // The overlay closed before it saw the success.
        app.keep(draft("the text that was sent"), None);
        assert_eq!(app.draft.text, "");
        // One that saw it keeps what was typed since.
        app.keep(draft("a new thought"), Some(1));
        assert_eq!(app.draft.text, "a new thought");
        assert_eq!(app.seen, Some(1));
        // A failure keeps the draft.
        app.begin(2, t0);
        app.finish(2, Outcome::Failed(MSG_NETWORK.into()));
        app.keep(draft("try again"), Some(1));
        assert_eq!(app.draft.text, "try again");
    }

    #[test]
    fn cut_respects_character_boundaries() {
        assert_eq!(cut("abc", 2), "ab");
        assert_eq!(cut("abc", 5), "abc");
        assert_eq!(cut("a\u{1D11E}b", 2), "a");
        assert_eq!(cut("a\u{1D11E}b", 3), "a\u{1D11E}");
    }

    #[test]
    fn user_agent_is_generic() {
        let ua = user_agent();
        assert!(ua.ends_with(CURRENT_VERSION) && !ua.contains(' '), "{ua}");
    }
}
