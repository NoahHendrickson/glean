//! Text formatting for the panel: durations, sizes and hotkey names.
//!
//! Kept free of Win32 calls so the rules are easy to read in one place.

use std::time::Duration;

use crate::config::Config;
use crate::max_bitrate::pixel_rate;
use crate::media::VideoCodec;
use crate::rate_control::{BUSY_PIXEL_RATE, QualityOption, clip_bytes};

/// "1:47", or "1:02:03" past an hour.
pub fn clock(d: Duration) -> String {
    clock_secs(d.as_secs())
}

pub fn clock_secs(total: u64) -> String {
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The game name from a clip's file stem. Reverie names files
/// "<game> <YYYY-MM-DD HH-MM-SS>" and recordings
/// "<game> <YYYY-MM-DD HH-MM-SS> recording" (see `App::new_path`). Any
/// other stem is returned whole.
pub fn clip_title(stem: &str) -> String {
    let base = stem.strip_suffix(" recording").unwrap_or(stem);
    // "2026-12-10 21-03-05": digits with '-' and ' ' in fixed places.
    const PATTERN: &[u8] = b"dddd-dd-dd dd-dd-dd";
    let b = base.as_bytes();
    if b.len() > PATTERN.len() + 1 {
        let (head, stamp) = b.split_at(b.len() - PATTERN.len());
        let is_stamp = stamp.iter().zip(PATTERN).all(|(c, p)| if *p == b'd' { c.is_ascii_digit() } else { c == p });
        if is_stamp && head.last() == Some(&b' ') {
            // The split is at an ASCII byte, so this is a char boundary.
            let game = base[..head.len() - 1].trim();
            if !game.is_empty() {
                return game.to_string();
            }
        }
    }
    stem.to_string()
}

/// A buffer length in words for sentences: "2 minutes", "90 seconds".
pub fn spoken_length(secs: u64) -> String {
    match secs {
        60 => "minute".to_string(),
        s if s >= 120 && s % 60 == 0 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// A compact length: "45 s", "8 min", "8 min 40 s".
pub fn short_length(secs: u64) -> String {
    let (m, s) = (secs / 60, secs % 60);
    match (m, s) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// Parses a replay length typed by the user, in seconds:
/// - "3:30" (minutes and seconds) or "1:02:00" (hours too);
/// - units: "90s", "4m", "4 min", "1m30s", "1h";
/// - a bare number is minutes ("5" is five minutes), because that is what
///   people mean when they type a replay length.
///
/// Range checking is left to the caller.
pub fn parse_length(input: &str) -> Option<u32> {
    let s = input.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').map(str::trim).collect();
        if parts.len() > 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        let mut total: u64 = 0;
        for (i, p) in parts.iter().enumerate() {
            let v: u64 = p.parse().ok()?;
            // Every field after the first is base 60.
            if i > 0 && v >= 60 {
                return None;
            }
            total = total.checked_mul(60)?.checked_add(v)?;
        }
        return u32::try_from(total).ok();
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<u32>().ok()?.checked_mul(60);
    }
    // A sequence of <number><unit>, spaces allowed anywhere.
    let mut total: u64 = 0;
    let mut rest = s.as_str();
    while !rest.trim_start().is_empty() {
        rest = rest.trim_start();
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        let value: u64 = rest[..digits].parse().ok()?;
        rest = rest[digits..].trim_start();
        let unit_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        let unit = &rest[..unit_len];
        rest = &rest[unit_len..];
        let scale = match unit {
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            _ => return None,
        };
        total = total.checked_add(value.checked_mul(scale)?)?;
    }
    u32::try_from(total).ok()
}

/// "1.2 GB", "340 MB", "12 KB", in decimal units.
pub fn bytes(n: u64) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let f = n as f64;
    if f >= GB {
        format!("{:.1} GB", f / GB)
    } else if f >= 10.0 * MB {
        format!("{:.0} MB", f / MB)
    } else if f >= MB {
        format!("{:.1} MB", f / MB)
    } else {
        format!("{:.0} KB", (f / KB).max(1.0))
    }
}

/// What the size estimates are for: the pixel rate (width x height x fps)
/// and the maximum bitrate, from `capture`, the resolution being captured;
/// unknown, 1440p120's (Auto's maximum too), and `measured` says so. And
/// the codec, whose bitrates differ (`QualityOption::busy_mbps`).
struct EstimateBasis {
    pixels: u64,
    max_mbps: u32,
    measured: bool,
    codec: VideoCodec,
}

impl EstimateBasis {
    fn new(cfg: &Config, capture: Option<(u32, u32)>, codec: VideoCodec) -> Self {
        let (pixels, measured) = match capture {
            Some(size) => (pixel_rate(size, cfg.video.fps), false),
            None => (BUSY_PIXEL_RATE, true),
        };
        Self { pixels, max_mbps: cfg.max_mbps_at(Some(pixels)), measured, codec }
    }

    /// About how big `seconds` of a busy game get with `option`.
    fn clip(&self, option: QualityOption, seconds: u32) -> String {
        bytes(clip_bytes(option.busy_mbps(self.pixels, self.max_mbps, self.codec), seconds))
    }
}

/// The Quality dropdown's row for `option`: about how big a busy game's
/// clip of the replay length gets with it, as the tooltip says (one
/// estimate for both; with the capture size unknown, 1440p120's, said so),
/// or what it is for when the settings are custom, which get no estimate.
/// `codec` is the one the estimate is for (`Panel::estimate_codec`).
pub fn quality_choice_detail(cfg: &Config, capture: Option<(u32, u32)>, codec: VideoCodec, option: QualityOption) -> String {
    if cfg.quality_option().is_none() {
        return quality_words(option).to_string();
    }
    let seconds = cfg.replay.seconds;
    let basis = EstimateBasis::new(cfg, capture, codec);
    // Short, so the longest replay still fits the list's widest.
    let at = if basis.measured { " (1440p120)" } else { "" };
    format!("est. {} per {} clip{at}", basis.clip(option, seconds), short_length(u64::from(seconds)))
}

/// What each quality option is for, in a few words.
fn quality_words(option: QualityOption) -> &'static str {
    match option {
        QualityOption::Normal => "everyday clips, smallest files",
        QualityOption::High => "clean in fast action, smaller files",
        QualityOption::Ultra => "between High and Insane, larger files",
        QualityOption::Insane => "finest detail for editing, largest files",
    }
}

/// The Quality row's tooltip: what each option is for, with about how big
/// a busy game's clips get with it, for 30 s and for the replay length, one
/// line each; then the most a clip of the replay length can be at the
/// maximum bitrate and what Auto does. The line under the options says
/// the sizes are estimates from one game. `capture` is the resolution being
/// captured; unknown, the figures (Auto's maximum too) are 1440p120's, and
/// the text says so. Custom settings get no size estimate, and no line per
/// option either: the Quality list already says what each is for. Never
/// more lines than before Normal was added (seven with Auto), so it fits
/// above or below its button where it did then. The sizes are `codec`'s,
/// as in the Quality list.
pub fn quality_tooltip(cfg: &Config, capture: Option<(u32, u32)>, codec: VideoCodec) -> Vec<String> {
    let custom = cfg.quality_option().is_none();
    let basis = EstimateBasis::new(cfg, capture, codec);
    let at = if basis.measured { " at 1440p 120 fps" } else { "" };
    let max_mbps = basis.max_mbps;
    let replay_secs = cfg.replay.seconds;
    let length = short_length(u64::from(replay_secs));
    let options = [
        (QualityOption::Normal, "Normal, everyday clips"),
        (QualityOption::High, "High, clean in fast action"),
        (QualityOption::Ultra, "Ultra, between High and Insane"),
        (QualityOption::Insane, "Insane, finest detail for editing or zooming in"),
    ];
    let mut lines = Vec::new();
    for (option, short) in options.into_iter().filter(|_| !custom) {
        let mut line = format!("{short}: about {} a 30 s clip", basis.clip(option, 30));
        if replay_secs != 30 {
            line += &format!(", {} a {length} clip", basis.clip(option, replay_secs));
        }
        lines.push(line + ".");
    }
    let most = bytes(clip_bytes(f64::from(max_mbps), replay_secs));
    let bound = format!("At up to {max_mbps} Mbps a {length} clip is never more than about {most}.");
    if custom {
        lines.push("Now a custom setting from reverie.toml; picking one replaces it.".into());
    } else if basis.measured {
        lines.push("Estimates for a busy game at 1440p 120 fps, from one game; quieter scenes are much smaller.".into());
    } else {
        lines.push("Estimates for a busy game, from one game at 2560x1440, 120 fps; quieter scenes are much smaller.".into());
    }
    lines.push(bound);
    let auto = cfg.video.max_mbps.is_none();
    if auto {
        let here = if at.is_empty() { " here" } else { at };
        lines.push(format!("Max: Auto picks the maximum from the resolution and frame rate, {max_mbps} Mbps{here}."));
    }
    if auto && custom {
        lines.push("Away from 2560x1440 at 120 fps these figures are estimates from one game.".into());
    }
    lines
}

/// RAM estimate from `Config::estimated_buffer_mb`, for "About 1.8 GB".
pub fn megabytes(mb: u64) -> String {
    if mb >= 1000 { format!("{:.1} GB", mb as f64 / 1000.0) } else { format!("{mb} MB") }
}

/// The key part of a hotkey, spelled the way `Hotkey::parse` accepts it.
/// Returns None for keys Reverie can't register (see `hotkey::Key`).
pub fn key_name(vk: u16) -> Option<String> {
    Some(match vk {
        // VK_F1..VK_F24
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        // '0'-'9' and 'A'-'Z' share their ASCII codes.
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        0x2C => "PrintScreen".into(),
        0x2D => "Insert".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        _ => return None,
    })
}

/// Modifier keys on their own (Shift, Ctrl, Alt, left/right variants, Win).
/// While capturing a hotkey these wait for the real key.
pub fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

// Virtual-key codes the panel and the feedback form handle.
pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SPACE: u16 = 0x20;
pub const VK_PRIOR: u16 = 0x21;
pub const VK_NEXT: u16 = 0x22;
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_LEFT: u16 = 0x25;
pub const VK_UP: u16 = 0x26;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_DOWN: u16 = 0x28;
pub const VK_SNAPSHOT: u16 = 0x2C;
pub const VK_INSERT: u16 = 0x2D;
pub const VK_DELETE: u16 = 0x2E;
pub const VK_A: u16 = 0x41;
pub const VK_C: u16 = 0x43;
pub const VK_V: u16 = 0x56;
pub const VK_X: u16 = 0x58;
pub const VK_F4: u16 = 0x73;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl Mods {
    pub fn any(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.win
    }
}

/// Why a captured combination was rejected.
pub enum HotkeyError {
    UnsupportedKey,
    NeedsModifier,
}

impl HotkeyError {
    pub fn message(&self) -> &'static str {
        match self {
            HotkeyError::UnsupportedKey => {
                "Use F1-F24, A-Z, 0-9, Insert, Home, End, Page Up, Page Down or Print Screen."
            }
            HotkeyError::NeedsModifier => "Letters and numbers need Ctrl, Alt or Shift, for example Alt+S.",
        }
    }
}

/// Builds "Ctrl+Alt+Shift+Win+Key". A bare letter or digit is refused: as
/// a global hotkey it would swallow that key in every app, including chat.
pub fn hotkey(mods: Mods, vk: u16) -> Result<String, HotkeyError> {
    let key = key_name(vk).ok_or(HotkeyError::UnsupportedKey)?;
    let is_char = matches!(vk, 0x30..=0x39 | 0x41..=0x5A);
    if is_char && !mods.any() {
        return Err(HotkeyError::NeedsModifier);
    }
    let mut parts: Vec<&str> = Vec::new();
    if mods.ctrl {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }
    if mods.win {
        parts.push("Win");
    }
    parts.push(&key);
    Ok(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate_control::{NORMAL_H264_BUSY_MBPS, ULTRA_H264_BUSY_MBPS};

    #[test]
    fn quality_tooltip_gives_typical_and_largest_sizes() {
        let mut cfg = Config::default();
        cfg.video.max_mbps = Some(300);
        cfg.replay.seconds = 90;
        let capture = Some((2560, 1440));
        assert_eq!(
            quality_tooltip(&cfg, capture, VideoCodec::Av1),
            [
                "Normal, everyday clips: about 431 MB a 30 s clip, 1.3 GB a 1 min 30 s clip.",
                "High, clean in fast action: about 694 MB a 30 s clip, 2.1 GB a 1 min 30 s clip.",
                "Ultra, between High and Insane: about 919 MB a 30 s clip, 2.8 GB a 1 min 30 s clip.",
                "Insane, finest detail for editing or zooming in: about 1.1 GB a 30 s clip, 3.2 GB a 1 min 30 s clip.",
                "Estimates for a busy game, from one game at 2560x1440, 120 fps; quieter scenes are much smaller.",
                "At up to 300 Mbps a 1 min 30 s clip is never more than about 3.4 GB.",
            ]
        );
        // The user's own pixel rate (1080p60 is 0.28 of 1440p120's, and gets
        // 0.39 of its bits on Auto's curve), and a 30 s replay isn't said
        // twice.
        cfg.video.fps = 60;
        cfg.replay.seconds = 30;
        let p1080 = quality_tooltip(&cfg, Some((1920, 1080)), VideoCodec::Av1);
        assert_eq!(p1080[0], "Normal, everyday clips: about 167 MB a 30 s clip.");
        assert_eq!(p1080[1], "High, clean in fast action: about 268 MB a 30 s clip.");
        assert_eq!(p1080[2], "Ultra, between High and Insane: about 355 MB a 30 s clip.");
        assert_eq!(p1080[3], "Insane, finest detail for editing or zooming in: about 413 MB a 30 s clip.");
        // A low maximum caps every option at the same size.
        cfg.video.max_mbps = Some(100);
        cfg.video.fps = 120;
        cfg.replay.seconds = 60;
        let low = quality_tooltip(&cfg, capture, VideoCodec::Av1);
        assert!(low[..4].iter().all(|l| l.ends_with(": about 375 MB a 30 s clip, 750 MB a 1 min clip.")), "{low:?}");
        assert_eq!(low[5], "At up to 100 Mbps a 1 min clip is never more than about 750 MB.");
        // Capture not known yet: 1440p120's figures, said so.
        cfg.video.max_mbps = Some(300);
        cfg.video.fps = 60;
        cfg.replay.seconds = 90;
        let unknown = quality_tooltip(&cfg, None, VideoCodec::Av1);
        assert_eq!(unknown[1], "High, clean in fast action: about 694 MB a 30 s clip, 2.1 GB a 1 min 30 s clip.");
        assert_eq!(unknown[4], "Estimates for a busy game at 1440p 120 fps, from one game; quieter scenes are much smaller.");
        // Custom: no estimate as if an option applied (the list says what
        // each option is for); the bound still holds.
        cfg.video.quality = Some(30);
        assert_eq!(
            quality_tooltip(&cfg, capture, VideoCodec::Av1),
            [
                "Now a custom setting from reverie.toml; picking one replaces it.",
                "At up to 300 Mbps a 1 min 30 s clip is never more than about 3.4 GB.",
            ]
        );
    }

    #[test]
    fn quality_tooltip_sizes_follow_the_codec() {
        let mut cfg = Config::default();
        cfg.video.max_mbps = Some(300);
        cfg.replay.seconds = 30;
        let at = |codec| quality_tooltip(&cfg, Some((2560, 1440)), codec);
        let av1 = at(VideoCodec::Av1);
        assert_eq!(at(VideoCodec::Hevc), av1, "HEVC spends about what AV1 does");
        let h264 = at(VideoCodec::H264);
        // H.264's own figures: Normal and Ultra measured, High a fifth more
        // than AV1's 185 Mbps, Insane at the maximum.
        let size = |mbps| bytes(clip_bytes(mbps, 30));
        assert_eq!(h264[0], format!("Normal, everyday clips: about {} a 30 s clip.", size(NORMAL_H264_BUSY_MBPS)));
        assert_eq!(h264[1], format!("High, clean in fast action: about {} a 30 s clip.", size(222.0)));
        assert_eq!(h264[2], format!("Ultra, between High and Insane: about {} a 30 s clip.", size(ULTRA_H264_BUSY_MBPS)));
        assert_eq!(h264[3], format!("Insane, finest detail for editing or zooming in: about {} a 30 s clip.", size(300.0)));
        assert!(h264[..3].iter().zip(&av1).all(|(h, a)| h != a), "{h264:?}");
        // The list's rows say the same.
        let row = |option| quality_choice_detail(&cfg, Some((2560, 1440)), VideoCodec::H264, option);
        assert_eq!(row(QualityOption::High), format!("est. {} per 30 s clip", size(222.0)));
    }

    #[test]
    fn quality_tooltip_says_what_auto_does() {
        let mut cfg = Config::default();
        cfg.replay.seconds = 90;
        // At 1440p120 Auto picks 300 Mbps, so the sizes match a fixed 300.
        let auto = quality_tooltip(&cfg, Some((2560, 1440)), VideoCodec::Av1);
        let mut fixed = cfg.clone();
        fixed.video.max_mbps = Some(300);
        assert_eq!(auto[..6], quality_tooltip(&fixed, Some((2560, 1440)), VideoCodec::Av1)[..6]);
        assert_eq!(auto[6], "Max: Auto picks the maximum from the resolution and frame rate, 300 Mbps here.");
        // Seven lines at most, as before Normal: it fits beside its button
        // on a short panel.
        assert_eq!(auto.len(), 7);
        // It follows the frame rate, and the bound with it.
        cfg.video.fps = 60;
        let p1080 = quality_tooltip(&cfg, Some((1920, 1080)), VideoCodec::Av1);
        assert_eq!(p1080[5], "At up to 120 Mbps a 1 min 30 s clip is never more than about 1.4 GB.");
        assert_eq!(p1080[6], "Max: Auto picks the maximum from the resolution and frame rate, 120 Mbps here.");
        // Size not known: 1440p120's, said so, whatever the frame rate.
        let unknown = quality_tooltip(&cfg, None, VideoCodec::Av1);
        assert_eq!(unknown[1], "High, clean in fast action: about 694 MB a 30 s clip, 2.1 GB a 1 min 30 s clip.");
        assert_eq!(unknown[6], "Max: Auto picks the maximum from the resolution and frame rate, 300 Mbps at 1440p 120 fps.");
        // Flat or peak by hand: no sizes, but Auto is still explained.
        cfg.video.rate_control = "peak".into();
        let custom = quality_tooltip(&cfg, Some((1920, 1080)), VideoCodec::Av1);
        assert_eq!(custom[1], "At up to 120 Mbps a 1 min 30 s clip is never more than about 1.4 GB.");
        assert_eq!(custom[2], "Max: Auto picks the maximum from the resolution and frame rate, 120 Mbps here.");
        assert_eq!(custom.len(), 4);
    }

    #[test]
    fn quality_tooltip_is_no_taller_than_before_normal() {
        // Lines before Normal came, for a fixed maximum and Auto: an option
        // chosen 6 and 7, custom 4 and 6. Where that fitted beside the info
        // button, this does too, with four options.
        for (video, max_lines) in [("max_mbps = 300\n", 6), ("", 7), ("max_mbps = 300\nquality = 30\n", 4), ("quality = 30\n", 6)] {
            for seconds in [30, 90] {
                for capture in [None, Some((2560, 1440)), Some((1920, 1080))] {
                    let mut cfg = Config::from_toml(&format!("[video]\n{video}")).unwrap();
                    cfg.replay.seconds = seconds;
                    let lines = quality_tooltip(&cfg, capture, VideoCodec::Av1);
                    assert!(lines.len() <= max_lines, "{video:?} {seconds} s {capture:?}: {lines:?}");
                }
            }
        }
    }

    #[test]
    fn clip_title_is_the_game_name() {
        assert_eq!(clip_title("Destiny2 2026-12-10 21-03-05"), "Destiny2");
        assert_eq!(clip_title("Counter-Strike 2 2026-12-10 21-03-05 recording"), "Counter-Strike 2");
        assert_eq!(clip_title("Desktop 2026-01-02 03-04-05"), "Desktop");
        // Not ours: shown whole.
        assert_eq!(clip_title("my edit"), "my edit");
        assert_eq!(clip_title("2026-12-10 21-03-05"), "2026-12-10 21-03-05");
        assert_eq!(clip_title("Game 2026-12-1x 21-03-05"), "Game 2026-12-1x 21-03-05");
        assert_eq!(clip_title("Ünïcödé 2026-12-10 21-03-05"), "Ünïcödé");
    }

    #[test]
    fn clock_switches_to_hours() {
        assert_eq!(clock(Duration::from_secs(72)), "1:12");
        assert_eq!(clock(Duration::from_secs(3600 + 62)), "1:01:02");
    }
}
