//! Text formatting for the panel: durations, sizes and hotkey names.
//!
//! Kept free of Win32 calls so the rules are easy to read in one place.

use std::time::Duration;

/// "1:47", or "1:02:03" past an hour.
pub fn clock(d: Duration) -> String {
    clock_secs(d.as_secs())
}

pub fn clock_secs(total: u64) -> String {
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The game name from a clip's file stem. rewind names files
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

/// Installed RAM, rounded to whole gigabytes the way it is sold: "32 GB".
pub fn installed_ram(mb: u64) -> String {
    format!("{} GB", (mb + 512) / 1024)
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

/// RAM estimate from `Config::estimated_buffer_mb`, for "About 1.8 GB".
pub fn megabytes(mb: u64) -> String {
    if mb >= 1000 { format!("{:.1} GB", mb as f64 / 1000.0) } else { format!("{mb} MB") }
}

/// The key part of a hotkey, spelled the way `Hotkey::parse` accepts it.
/// Returns None for keys rewind can't register (see `config::Key`).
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
