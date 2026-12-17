//! What is sent: the report and the facts about the app that go with it.

use serde::Serialize;

use crate::config::{Config, ReplayStorage};
use crate::rate_control::{QualityOption, RateControl};
use crate::update::CURRENT_VERSION;

use super::{MAX_FIELD, MAX_TEXT};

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
            settings: field(&settings_line(cfg, capture_size.or(sys.display.map(|(w, h, _)| (w, h))))),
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
fn display_line(w: u32, h: u32, hz: u32) -> String {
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
/// Max 150 Mbps, 1 min buffer on the SSD", or "Max Auto (160 Mbps)" when
/// the maximum is Auto, resolved for `size` (width, height; see
/// `Config::max_mbps`). Only parsed values and numbers are used, never the
/// text of a setting.
fn settings_line(cfg: &Config, size: Option<(u32, u32)>) -> String {
    let codec = cfg.codec().ok();
    let codec_name = codec.map_or("unknown codec", |c| c.label());
    let max_mbps = cfg.max_mbps(size);
    let max = match (cfg.video.max_mbps, size) {
        (Some(mbps), _) => format!("{mbps} Mbps"),
        (None, Some(_)) => format!("Auto ({max_mbps} Mbps)"),
        (None, None) => "Auto".to_string(),
    };
    let quality = match (cfg.rate_control(max_mbps), codec) {
        (Ok(rate), Some(codec)) => match QualityOption::of(rate, codec) {
            Some(QualityOption::Normal) => "Normal".to_string(),
            Some(QualityOption::High) => "High".to_string(),
            Some(QualityOption::Ultra) => "Ultra".to_string(),
            Some(QualityOption::Insane) => "Insane".to_string(),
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
        "{codec_name}, {} fps, {quality}, Max {max}, {} buffer {place}",
        cfg.video.fps,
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
fn field(s: &str) -> String {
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
        let line = settings_line(&cfg, None);
        assert!(line.starts_with("AV1, "), "{line}");
        assert!(line.contains(" fps, High, Max "), "{line}");
        assert!(line.ends_with(" buffer on the SSD"), "{line}");
    }

    #[test]
    fn auto_maximum_is_named_and_resolved_for_the_size() {
        let cfg = Config::default();
        assert_eq!(cfg.video.max_mbps, None);
        assert!(settings_line(&cfg, None).contains(", Max Auto, "));
        let mbps = cfg.max_mbps(Some((2560, 1440)));
        let line = settings_line(&cfg, Some((2560, 1440)));
        assert!(line.contains(&format!(", Max Auto ({mbps} Mbps), ")), "{line}");
    }

    #[test]
    fn settings_line_by_hand() {
        let mut cfg = Config::default();
        cfg.video.codec = "hevc".into();
        cfg.video.fps = 120;
        cfg.video.max_mbps = Some(150);
        cfg.replay.seconds = 150;
        cfg.replay.storage = "memory".into();
        cfg.video.rate_control = "flat".into();
        assert_eq!(settings_line(&cfg, None), "HEVC, 120 fps, flat bitrate, Max 150 Mbps, 2 min 30 s buffer in RAM");
        cfg.video.rate_control = "peak".into();
        cfg.video.average_mbps = Some(80);
        assert!(settings_line(&cfg, None).contains(", peak, average 80 Mbps, "));
        cfg.video.rate_control = "quality".into();
        cfg.video.quality = Some(33);
        assert!(settings_line(&cfg, None).contains(", quality level 33, "));
        cfg.video.quality = Some(QualityOption::Ultra.level(crate::media::VideoCodec::Hevc));
        assert!(settings_line(&cfg, None).contains(", Ultra, "));
        // HEVC 12, Ultra until Ultra became 17's, is Insane.
        cfg.video.quality = Some(12);
        assert!(settings_line(&cfg, None).contains(", Insane, "));
        cfg.video.quality = Some(QualityOption::Normal.level(crate::media::VideoCodec::Hevc));
        assert!(settings_line(&cfg, None).contains(", Normal, "));
        cfg.replay.seconds = 45;
        assert!(settings_line(&cfg, None).contains(", 45 s buffer"));
    }

    #[test]
    fn settings_from_a_broken_file_say_unknown_not_the_text() {
        let mut cfg = Config::default();
        cfg.video.codec = "C:\\Users\\Noah\\codec".into();
        cfg.video.rate_control = "Noah's mode".into();
        cfg.replay.storage = "D:\\Noah".into();
        let line = settings_line(&cfg, None);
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

    #[test]
    fn cut_respects_character_boundaries() {
        assert_eq!(cut("abc", 2), "ab");
        assert_eq!(cut("abc", 5), "abc");
        assert_eq!(cut("a\u{1D11E}b", 2), "a");
        assert_eq!(cut("a\u{1D11E}b", 3), "a\u{1D11E}");
    }
}
