//! Measuring and wrapping text for the feedback form's text box, and joining
//! the UTF-16 halves `WM_CHAR` delivers. Kept apart from the editing logic
//! in `textbox` so each file stays readable.

use windows::Win32::Graphics::DirectWrite::{DWRITE_HIT_TEST_METRICS, DWRITE_TEXT_METRICS};

use super::render::Text;
use super::theme::*;

/// Where measured caret stops are missing (far off screen), a guess.
pub(super) const GUESS_CHAR_W: f32 = 7.0;

pub trait Measure {
    /// Width of `s` on one line, not counting trailing spaces.
    fn width(&self, s: &str) -> f32;
    /// The caret's x before each character of `s` and after the last: one
    /// more value than there are characters.
    fn stops(&self, s: &str) -> Vec<f32>;
}

/// DirectWrite, in the given font.
pub struct Measured<'a>(pub &'a Text, pub Font);

impl Measure for Measured<'_> {
    fn width(&self, s: &str) -> f32 {
        let Some(layout) = self.0.layout(s, self.1, Align::Leading, 100_000.0, 100.0) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        if unsafe { layout.GetMetrics(&mut m) }.is_err() {
            return 0.0;
        }
        m.width
    }

    fn stops(&self, s: &str) -> Vec<f32> {
        let count = s.chars().count();
        let guess = || (0..=count).map(|i| i as f32 * GUESS_CHAR_W).collect();
        let Some(layout) = self.0.layout(s, self.1, Align::Leading, 100_000.0, 100.0) else { return guess() };
        let at = |unit: u32, trailing: bool| {
            let (mut x, mut y) = (0.0, 0.0);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            unsafe { layout.HitTestTextPosition(unit, trailing, &mut x, &mut y, &mut m) }.ok().map(|_| x)
        };
        let mut out = Vec::with_capacity(count + 1);
        let mut unit = 0u32;
        let mut last = 0u32;
        for c in s.chars() {
            out.push(at(unit, false).unwrap_or(unit as f32 * GUESS_CHAR_W));
            last = unit;
            unit += c.len_utf16() as u32;
        }
        out.push(if count == 0 { 0.0 } else { at(last, true).unwrap_or(unit as f32 * GUESS_CHAR_W) });
        out
    }
}

/// Wraps one paragraph (no new lines) to `width`: lines break after a run
/// of spaces, which hang past the edge, and a word longer than a line is
/// broken where it reaches the edge. Returns byte ranges; an empty
/// paragraph is one empty line.
pub fn wrap(m: &dyn Measure, p: &str, width: f32) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    // Where a line may end: after each run of spaces, and at the end.
    let mut breaks: Vec<usize> = p
        .char_indices()
        .zip(p.chars().skip(1))
        .filter(|((_, c), next)| c.is_whitespace() && !next.is_whitespace())
        .map(|((i, c), _)| i + c.len_utf8())
        .collect();
    breaks.push(p.len());
    let mut start = 0;
    while start < p.len() || out.is_empty() {
        if m.width(&p[start..]) <= width {
            out.push((start, p.len()));
            break;
        }
        let candidates: Vec<usize> = breaks.iter().copied().filter(|&b| b > start).collect();
        // The furthest break whose line fits (widths only grow).
        let fits = |&b: &usize| m.width(p[start..b].trim_end()) <= width;
        let n = candidates.partition_point(fits);
        let end = if n > 0 {
            candidates[n - 1]
        } else {
            // The first word alone is too wide: as many characters as fit,
            // at least one.
            let chars: Vec<usize> = p[start..].char_indices().map(|(i, c)| start + i + c.len_utf8()).collect();
            let k = chars.partition_point(|&e| m.width(&p[start..e]) <= width);
            chars[k.max(1) - 1]
        };
        out.push((start, end));
        start = end;
    }
    out
}

/// The character boundary before `pos`, or 0.
pub fn prev(s: &str, pos: usize) -> usize {
    s[..pos].char_indices().next_back().map_or(0, |(i, _)| i)
}

/// The character boundary after `pos`, or `pos` at the end.
pub fn next(s: &str, pos: usize) -> usize {
    s[pos..].chars().next().map_or(pos, |c| pos + c.len_utf8())
}

/// Back over spaces, then over the word before them.
pub fn word_left(s: &str, pos: usize) -> usize {
    let before: Vec<(usize, char)> = s[..pos].char_indices().collect();
    let mut i = before.len();
    while i > 0 && before[i - 1].1.is_whitespace() {
        i -= 1;
    }
    while i > 0 && !before[i - 1].1.is_whitespace() {
        i -= 1;
    }
    before.get(i).map_or(pos, |&(at, _)| at)
}

/// Over the rest of the word, then the spaces after it: to the start of the
/// next word, as Windows does.
pub fn word_right(s: &str, pos: usize) -> usize {
    let rest = &s[pos..];
    let word = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let spaces = rest[word..].find(|c: char| !c.is_whitespace()).unwrap_or(rest.len() - word);
    pos + word + spaces
}

/// Joins the UTF-16 units `WM_CHAR` delivers into characters: one outside
/// the Basic Multilingual Plane arrives as two messages, a high surrogate
/// and then a low one.
#[derive(Default)]
pub struct Utf16Join(Option<u16>);

impl Utf16Join {
    pub fn push(&mut self, unit: u16) -> Option<char> {
        match unit {
            0xD800..=0xDBFF => {
                self.0 = Some(unit);
                None
            }
            0xDC00..=0xDFFF => {
                let high = self.0.take()?;
                char::decode_utf16([high, unit]).next()?.ok()
            }
            _ => {
                self.0 = None;
                char::from_u32(unit as u32)
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Every character 10 wide; trailing spaces don't count.
    pub(in crate::platform::overlay) struct Mono;

    impl Measure for Mono {
        fn width(&self, s: &str) -> f32 {
            s.trim_end().chars().count() as f32 * 10.0
        }
        fn stops(&self, s: &str) -> Vec<f32> {
            (0..=s.chars().count()).map(|i| i as f32 * 10.0).collect()
        }
    }

    fn lines(p: &str, width: f32) -> Vec<&str> {
        wrap(&Mono, p, width).into_iter().map(|(a, b)| &p[a..b]).collect()
    }

    #[test]
    fn wrap_breaks_after_spaces_and_inside_long_words() {
        assert_eq!(lines("the quick brown fox", 100.0), ["the quick ", "brown fox"]);
        assert_eq!(lines("abcdefghijklm", 50.0), ["abcde", "fghij", "klm"]);
        assert_eq!(lines("", 100.0), [""]);
        // Spaces hang past the edge rather than starting a line.
        assert_eq!(lines("aaaaaaaaaa     bbb", 100.0), ["aaaaaaaaaa     ", "bbb"]);
        // Narrower than one character still makes progress.
        assert_eq!(lines("abc", 1.0), ["a", "b", "c"]);
    }

    #[test]
    fn steps_by_character_and_word() {
        let s = "one  t\u{e9}a";
        assert_eq!((prev(s, 0), prev(s, 8), next(s, 6), next(s, s.len())), (0, 6, 8, s.len()));
        assert_eq!((word_left(s, s.len()), word_left(s, 5), word_left(s, 2)), (5, 0, 0));
        assert_eq!((word_right(s, 0), word_right(s, 5), word_right(s, s.len())), (5, s.len(), s.len()));
    }

    #[test]
    fn surrogate_pairs_join() {
        let mut j = Utf16Join::default();
        let units: Vec<u16> = "a\u{1D11E}\u{e9}".encode_utf16().collect();
        let out: Vec<char> = units.into_iter().filter_map(|u| j.push(u)).collect();
        assert_eq!(out, ['a', '\u{1D11E}', '\u{e9}']);
        // A lone low surrogate is dropped; a lone high one is forgotten.
        assert_eq!(j.push(0xDC00), None);
        assert_eq!(j.push(0xD83D), None);
        assert_eq!(j.push(b'x' as u16), Some('x'));
    }
}
