//! Hotkeys as written in settings ("Alt+F10"), parsed independently of
//! the platform's key codes. `Config::validate` adds the overlay's rules.

use anyhow::{Context, Result, bail};

/// A parsed hotkey, independent of the platform's key codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// F1-F24.
    F(u8),
    /// A-Z or 0-9, uppercase.
    Char(char),
    PrintScreen,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
}

impl Hotkey {
    pub fn parse(s: &str) -> Result<Self> {
        let mut hk = Hotkey { ctrl: false, alt: false, shift: false, win: false, key: Key::F(10) };
        let mut key = None;
        for part in s.split('+').map(|p| p.trim()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => hk.ctrl = true,
                "alt" => hk.alt = true,
                "shift" => hk.shift = true,
                "win" | "super" => hk.win = true,
                other => {
                    if key.is_some() {
                        bail!("hotkey {s:?} has more than one key");
                    }
                    key = Some(parse_key(other).with_context(|| format!("hotkey {s:?}"))?);
                }
            }
        }
        let Some(key) = key else { bail!("hotkey {s:?} has no key") };
        hk.key = key;
        Ok(hk)
    }
}

fn parse_key(k: &str) -> Result<Key> {
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
        && (1..=24).contains(&n) {
            return Ok(Key::F(n));
        }
    let mut chars = k.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && c.is_ascii_alphanumeric() {
            return Ok(Key::Char(c.to_ascii_uppercase()));
        }
    Ok(match k {
        "printscreen" | "prtsc" => Key::PrintScreen,
        "insert" | "ins" => Key::Insert,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        _ => bail!("unknown key {k:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hotkeys() {
        let hk = Hotkey::parse("Alt+F10").unwrap();
        assert!(hk.alt && !hk.ctrl && !hk.shift && !hk.win);
        assert_eq!(hk.key, Key::F(10));
        let hk = Hotkey::parse("ctrl + shift + s").unwrap();
        assert!(hk.ctrl && hk.shift);
        assert_eq!(hk.key, Key::Char('S'));
        assert_eq!(Hotkey::parse("PrtSc").unwrap().key, Key::PrintScreen);
        assert!(Hotkey::parse("Alt+F10+F11").is_err());
        assert!(Hotkey::parse("Alt+F25").is_err());
    }
}
