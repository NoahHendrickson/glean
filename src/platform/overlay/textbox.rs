//! The multi-line text box of the feedback form: editing, word wrap, the
//! caret, selection and scrolling.
//!
//! The logic measures text through `textwrap::Measure`, so it is tested
//! without a window (with a fixed-width fake); the form passes DirectWrite
//! (`Measured`). Positions are byte offsets into the text, always on a
//! character boundary. Lines are wrapped once per edit (paragraphs that
//! didn't change keep their wrap), and caret positions are measured only
//! for the lines on screen and one either side, which is all a click, a
//! drag or Up and Down need.
//!
//! Not supported: undo, double-click to select a word, scrolling while
//! dragging past the edge, and IME composition shown in place (composed
//! text arrives as `WM_CHAR` and is inserted when done).

use std::collections::HashMap;

use super::format::Mods;
use super::render::{Target, Text};
use super::theme::*;
use super::textwrap::{GUESS_CHAR_W, Measure, next, prev, word_left, word_right, wrap};
use super::view::{field_well, focus_border};
use crate::feedback::{cut, text_len};

/// One line of text, the space around the text, and its font.
pub const LINE_H: f32 = 20.0;
pub const INSET_X: f32 = 11.0;
pub const INSET_Y: f32 = 7.0;
pub const FONT: Font = Font::Body;
/// Lines a wheel notch scrolls.
const WHEEL_LINES: f32 = 3.0;

const VK_BACK: u16 = 0x08;
const VK_RETURN: u16 = 0x0D;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;

/// One wrapped line: a byte range of the text, without its new line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub start: usize,
    pub end: usize,
}

/// What a key did in the box.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    Unused,
    Used,
    /// Ctrl+V: the caller reads the clipboard and calls `insert`.
    Paste,
    /// Ctrl+C: this goes on the clipboard.
    Copy(String),
    /// Ctrl+X or Shift+Delete with a selection: the caller calls `cut`,
    /// which deletes the selection once the clipboard has it.
    Cut,
}

#[derive(Clone, Default)]
pub struct TextBox {
    text: String,
    caret: usize,
    /// The other end of the selection; equal to `caret` when there is none.
    anchor: usize,
    /// In UTF-16 units, as `crate::feedback` counts.
    limit: usize,
    /// Bumped on every edit; the wrap and the caret stops belong to one.
    version: u64,
    lines: Vec<Line>,
    wrapped: Option<(u64, u32)>,
    /// Each paragraph's wrap at `para_width`, kept between edits.
    paragraphs: HashMap<String, Vec<(usize, usize)>>,
    para_width: u32,
    /// Caret stops by line, for `stops_for`.
    stops: HashMap<usize, Vec<f32>>,
    stops_for: Option<(u64, u32)>,
    /// The first line shown, and how many fit.
    first: usize,
    rows: usize,
    /// Scroll so the caret shows at the next layout.
    follow: bool,
    /// Where Up and Down aim, kept across lines of different lengths.
    goal_x: Option<f32>,
    dragging: bool,
}

impl TextBox {
    pub fn new(limit: usize) -> Self {
        Self { limit, rows: 1, lines: vec![Line { start: 0, end: 0 }], ..Default::default() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn units(&self) -> usize {
        text_len(&self.text)
    }

    #[cfg(test)]
    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    #[cfg(test)]
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    #[cfg(test)]
    pub fn first(&self) -> usize {
        self.first
    }

    /// The selected range, start first; empty when nothing is selected.
    pub fn selection(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
        self.anchor = 0;
        self.first = 0;
        self.changed();
    }

    /// After an edit. Until the next `layout` wraps the text again, its
    /// paragraphs stand in for the lines, so every position stays valid.
    fn changed(&mut self) {
        self.version += 1;
        self.follow = true;
        self.goal_x = None;
        self.stops.clear();
        let mut offset = 0;
        self.lines = self
            .text
            .split('\n')
            .map(|p| {
                let l = Line { start: offset, end: offset + p.len() };
                offset += p.len() + 1;
                l
            })
            .collect();
    }

    /// Replaces the selection with `s`: new lines as `\n`, tabs as a space,
    /// other control characters left out, and cut to what fits under the
    /// limit. When nothing is left to insert, nothing changes (a selection
    /// is not deleted) and it returns false.
    pub fn insert(&mut self, s: &str) -> bool {
        let clean: String = s
            .replace("\r\n", "\n")
            .chars()
            .filter_map(|c| match c {
                '\r' | '\n' => Some('\n'),
                '\t' => Some(' '),
                c if c.is_control() => None,
                c => Some(c),
            })
            .collect();
        let (a, b) = self.selection();
        let room = self.limit.saturating_sub(self.units() - text_len(&self.text[a..b]));
        let piece = cut(&clean, room);
        if piece.is_empty() {
            return false;
        }
        self.text.replace_range(a..b, piece);
        self.caret = a + piece.len();
        self.anchor = self.caret;
        self.changed();
        true
    }

    /// A typed character (`WM_CHAR`). Control characters (Enter, Tab,
    /// Backspace, Ctrl+letters) are keys and are handled in `key`.
    pub fn char_input(&mut self, c: char) -> bool {
        !c.is_control() && self.insert(c.encode_utf8(&mut [0; 4]))
    }

    fn delete(&mut self, a: usize, b: usize) {
        if a < b {
            self.text.replace_range(a..b, "");
            self.caret = a;
            self.anchor = a;
            self.changed();
        }
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        self.caret = pos;
        if !extend {
            self.anchor = pos;
        }
        self.follow = true;
        self.goal_x = None;
    }

    pub fn key(&mut self, vk: u16, mods: Mods) -> KeyOutcome {
        // Ctrl with Alt is AltGr on many layouts: it types characters.
        let ctrl = mods.ctrl && !mods.alt;
        let shift = mods.shift;
        let (a, b) = self.selection();
        let selected = a < b;
        match vk {
            VK_LEFT if selected && !shift => self.move_to(a, false),
            VK_RIGHT if selected && !shift => self.move_to(b, false),
            VK_LEFT => self.move_to(if ctrl { word_left(&self.text, self.caret) } else { prev(&self.text, self.caret) }, shift),
            VK_RIGHT => self.move_to(if ctrl { word_right(&self.text, self.caret) } else { next(&self.text, self.caret) }, shift),
            VK_UP => self.vertical(-1, shift),
            VK_DOWN => self.vertical(1, shift),
            VK_PRIOR => self.vertical(-(self.rows.max(2) as isize - 1), shift),
            VK_NEXT => self.vertical(self.rows.max(2) as isize - 1, shift),
            VK_HOME => self.move_to(if ctrl { 0 } else { self.lines[self.line_of(self.caret)].start }, shift),
            VK_END => self.move_to(if ctrl { self.text.len() } else { self.line_end(self.line_of(self.caret)) }, shift),
            VK_BACK if selected => self.delete(a, b),
            VK_BACK => self.delete(if ctrl { word_left(&self.text, self.caret) } else { prev(&self.text, self.caret) }, self.caret),
            VK_DELETE if selected && shift => return self.cut_selection(),
            VK_DELETE if selected => self.delete(a, b),
            VK_DELETE => self.delete(self.caret, if ctrl { word_right(&self.text, self.caret) } else { next(&self.text, self.caret) }),
            VK_RETURN => {
                self.insert("\n");
            }
            0x41 if ctrl => {
                self.anchor = 0;
                self.caret = self.text.len();
                self.follow = true;
            }
            0x43 | VK_INSERT if ctrl => return if selected { KeyOutcome::Copy(self.text[a..b].to_string()) } else { KeyOutcome::Used },
            0x58 if ctrl => return self.cut_selection(),
            0x56 if ctrl => return KeyOutcome::Paste,
            VK_INSERT if shift => return KeyOutcome::Paste,
            _ => return KeyOutcome::Unused,
        }
        KeyOutcome::Used
    }

    fn cut_selection(&self) -> KeyOutcome {
        let (a, b) = self.selection();
        if a == b { KeyOutcome::Used } else { KeyOutcome::Cut }
    }

    /// Puts the selection on the clipboard with `write` and deletes it only
    /// if `write` says it worked (the clipboard can be busy). Returns true
    /// if the text changed.
    pub fn cut(&mut self, write: impl FnOnce(&str) -> bool) -> bool {
        let (a, b) = self.selection();
        if a == b || !write(&self.text[a..b]) {
            return false;
        }
        self.delete(a, b);
        true
    }

    /// The line the caret at `pos` shows on. At a soft wrap, the position
    /// between two lines belongs to the second.
    pub fn line_of(&self, pos: usize) -> usize {
        self.lines.partition_point(|l| l.start <= pos).saturating_sub(1)
    }

    /// Line `i` wraps onto the next without a new line.
    fn soft(&self, i: usize) -> bool {
        self.lines.get(i + 1).is_some_and(|n| n.start == self.lines[i].end)
    }

    /// The last caret position on line `i`. On a wrapped line that is before
    /// its last character: after it is the start of the next line.
    fn line_end(&self, i: usize) -> usize {
        let l = self.lines[i];
        if self.soft(i) && l.end > l.start { prev(&self.text, l.end) } else { l.end }
    }

    /// x of the caret at `pos` on its line.
    fn x_of(&self, pos: usize) -> f32 {
        let i = self.line_of(pos);
        self.x_on(i, pos)
    }

    fn x_on(&self, i: usize, pos: usize) -> f32 {
        let l = self.lines[i];
        let col = self.text[l.start..pos.clamp(l.start, l.end)].chars().count();
        match self.stops.get(&i) {
            Some(stops) => stops.get(col).copied().unwrap_or(0.0),
            None => col as f32 * GUESS_CHAR_W,
        }
    }

    /// The caret position on line `i` nearest to `x`.
    fn index_at(&self, i: usize, x: f32) -> usize {
        let l = self.lines[i];
        let col = match self.stops.get(&i) {
            Some(stops) => stops
                .iter()
                .enumerate()
                .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()))
                .map_or(0, |(c, _)| c),
            None => (x / GUESS_CHAR_W).round().max(0.0) as usize,
        };
        let pos = self.text[l.start..l.end].char_indices().nth(col).map_or(l.end, |(at, _)| l.start + at);
        pos.min(self.line_end(i))
    }

    fn vertical(&mut self, delta: isize, extend: bool) {
        let line = self.line_of(self.caret);
        let x = self.goal_x.unwrap_or_else(|| self.x_of(self.caret));
        let target = line as isize + delta;
        let pos = if target < 0 {
            0
        } else if target as usize >= self.lines.len() {
            self.text.len()
        } else {
            self.index_at(target as usize, x)
        };
        self.move_to(pos, extend);
        self.goal_x = Some(x);
    }

    /// A press at (`x`, `y`), from the top left of the text: places the
    /// caret and starts a drag selection.
    pub fn click(&mut self, x: f32, y: f32) {
        let pos = self.index_at(self.row_at(y), x);
        self.move_to(pos, false);
        self.dragging = true;
    }

    /// The pointer moved with the button down. Returns true if the
    /// selection changed.
    pub fn drag(&mut self, x: f32, y: f32) -> bool {
        if !self.dragging {
            return false;
        }
        let pos = self.index_at(self.row_at(y), x);
        let changed = pos != self.caret;
        self.caret = pos;
        changed
    }

    pub fn end_drag(&mut self) {
        self.dragging = false;
    }

    /// The line under `y`, within the lines shown.
    fn row_at(&self, y: f32) -> usize {
        let row = (y / LINE_H).floor().clamp(0.0, (self.rows.max(1) - 1) as f32) as usize;
        (self.first + row).min(self.lines.len() - 1)
    }

    /// `notches` is positive when the wheel turns away from the user.
    pub fn wheel(&mut self, notches: f32) {
        let lines = (notches.abs() * WHEEL_LINES).round().max(1.0) as usize;
        let max_first = self.lines.len().saturating_sub(self.rows);
        self.first = if notches > 0.0 { self.first.saturating_sub(lines) } else { (self.first + lines).min(max_first) };
    }

    /// Wraps the text to `width`, keeps the caret in view after a change,
    /// and measures the caret stops of the lines around the view.
    pub fn layout(&mut self, m: &dyn Measure, width: f32, rows: usize) {
        self.rows = rows.max(1);
        let w = width.to_bits();
        if self.wrapped != Some((self.version, w)) {
            self.rewrap(m, width);
            self.wrapped = Some((self.version, w));
        }
        if self.follow {
            let line = self.line_of(self.caret);
            if line < self.first {
                self.first = line;
            } else if line >= self.first + self.rows {
                self.first = line + 1 - self.rows;
            }
            self.follow = false;
        }
        self.first = self.first.min(self.lines.len().saturating_sub(self.rows));
        if self.stops_for != Some((self.version, w)) {
            self.stops.clear();
            self.stops_for = Some((self.version, w));
        }
        let (lo, hi) = (self.first.saturating_sub(1), (self.first + self.rows + 1).min(self.lines.len()));
        self.stops.retain(|&i, _| i + self.rows >= lo && i < hi + self.rows);
        for i in lo..hi {
            if !self.stops.contains_key(&i) {
                let l = self.lines[i];
                self.stops.insert(i, m.stops(&self.text[l.start..l.end]));
            }
        }
    }

    fn rewrap(&mut self, m: &dyn Measure, width: f32) {
        if self.para_width != width.to_bits() {
            self.paragraphs.clear();
            self.para_width = width.to_bits();
        }
        let mut old = std::mem::take(&mut self.paragraphs);
        let mut lines = Vec::new();
        let mut offset = 0;
        for p in self.text.split('\n') {
            let rel = old.remove(p).unwrap_or_else(|| wrap(m, p, width));
            lines.extend(rel.iter().map(|&(a, b)| Line { start: offset + a, end: offset + b }));
            self.paragraphs.insert(p.to_string(), rel);
            offset += p.len() + 1;
        }
        self.lines = lines;
    }

    /// Draws the box in `r`: the field, the visible lines, the selection,
    /// the caret when focused, and a scroll indicator when the text is
    /// taller than the box.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, t: &Target, text: &Text, r: Rect, placeholder: &str, focused: bool, enabled: bool, hover: bool) {
        let k = if enabled { 1.0 } else { DISABLED };
        field_well(t, r, hover && !focused);
        if focused && enabled {
            focus_border(t, r);
        }
        let inner = Rect::new(r.x + INSET_X, r.y + INSET_Y, r.w - 2.0 * INSET_X, r.h - 2.0 * INSET_Y);
        t.push_clip(Rect { x: inner.x - 2.0, w: inner.w + 4.0, ..inner });
        if self.text.is_empty() {
            t.text(text, placeholder, Rect { h: LINE_H, ..inner }, FONT, Align::Leading, TEXT_TERTIARY.fade(k));
        }
        let (a, b) = self.selection();
        let end = (self.first + self.rows).min(self.lines.len());
        for i in self.first..end {
            let l = self.lines[i];
            let y = inner.y + (i - self.first) as f32 * LINE_H;
            if a < b && a <= l.end && b >= l.start && (a < l.end || b > l.end) {
                let x0 = self.x_on(i, a.max(l.start));
                // A selected new line or wrap shows as a sliver past the end.
                let past = if b > l.end { 4.0 } else { 0.0 };
                let x1 = self.x_on(i, b.min(l.end)) + past;
                t.fill(Rect::new(inner.x + x0, y + 1.0, (x1 - x0).max(0.0), LINE_H - 2.0), FOCUS.with_alpha(0.3));
            }
            let line = Rect { y, h: LINE_H, w: 100_000.0, ..inner };
            t.text(text, &self.text[l.start..l.end], line, FONT, Align::Leading, TEXT.fade(k));
        }
        let line = self.line_of(self.caret);
        if focused && enabled && (self.first..end).contains(&line) {
            let x = inner.x + self.x_of(self.caret).min(inner.w);
            let y = inner.y + (line - self.first) as f32 * LINE_H;
            t.fill(Rect::new(x, y + 2.0, 1.0, LINE_H - 4.0), TEXT);
        }
        t.pop_clip();
        let total = self.lines.len();
        if total > self.rows {
            let track = Rect::new(r.right() - 6.0, r.y + 4.0, 3.0, r.h - 8.0);
            let thumb_h = (track.h * self.rows as f32 / total as f32).max(16.0).min(track.h);
            let at = self.first as f32 / (total - self.rows) as f32;
            t.fill_round(Rect { y: track.y + (track.h - thumb_h) * at, h: thumb_h, ..track }, 1.5, Color::white(0.24));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::overlay::textwrap::tests::Mono;

    fn boxed(s: &str, width: f32) -> TextBox {
        let mut b = TextBox::new(4000);
        b.insert(s);
        b.layout(&Mono, width, 5);
        b
    }

    fn lines_of(b: &TextBox) -> Vec<&str> {
        b.lines().iter().map(|l| &b.text()[l.start..l.end]).collect()
    }

    const NONE: Mods = Mods { ctrl: false, alt: false, shift: false, win: false };
    const SHIFT: Mods = Mods { shift: true, ..NONE };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };

    #[test]
    fn wraps_at_spaces_and_breaks_long_words() {
        // 10 characters a line.
        let b = boxed("the quick brown fox jumps", 100.0);
        assert_eq!(lines_of(&b), ["the quick ", "brown fox ", "jumps"]);
        let b = boxed("abcdefghijklmnopqrstuvwxyz end", 100.0);
        assert_eq!(lines_of(&b), ["abcdefghij", "klmnopqrst", "uvwxyz end"]);
        let b = boxed("one\n\ntwo three four five", 100.0);
        assert_eq!(lines_of(&b), ["one", "", "two three ", "four five"]);
        let b = boxed("", 100.0);
        assert_eq!(lines_of(&b), [""]);
        let b = boxed("end\n", 100.0);
        assert_eq!(lines_of(&b), ["end", ""]);
    }

    #[test]
    fn typing_deleting_and_the_limit() {
        let mut b = TextBox::new(10);
        for c in "héllo".chars() {
            assert!(b.char_input(c));
        }
        assert!(!b.char_input('\r') && !b.char_input('\u{8}') && !b.char_input('\u{1}'));
        assert_eq!(b.text(), "héllo");
        b.key(VK_BACK, NONE);
        assert_eq!(b.text(), "héll");
        b.key(VK_HOME, NONE);
        b.key(VK_RIGHT, NONE);
        b.key(VK_DELETE, NONE);
        assert_eq!(b.text(), "hll");
        b.key(VK_RETURN, NONE);
        assert_eq!(b.text(), "h\nll");
        // 4 units used; an emoji is 2 units.
        assert!(b.insert("\u{1D11E}\u{1D11E}\u{1D11E}xx"));
        assert_eq!(b.units(), 10);
        assert_eq!(b.text(), "h\n\u{1D11E}\u{1D11E}\u{1D11E}ll");
        assert!(!b.char_input('z'), "refused at the limit");
        // Replacing a selection frees its room first.
        b.key(0x41, CTRL);
        assert!(b.insert("new"));
        assert_eq!(b.text(), "new");
    }

    #[test]
    fn paste_is_cleaned_and_cut() {
        let mut b = TextBox::new(12);
        assert!(b.insert("a\r\nb\rc\td\u{7}e"));
        assert_eq!(b.text(), "a\nb\nc de");
        assert!(b.insert("0123456789"));
        assert_eq!(b.units(), 12);
        assert_eq!(b.text(), "a\nb\nc de0123");
        assert!(!b.insert("more"));
        // A character that would straddle the limit is left out whole.
        let mut b = TextBox::new(3);
        assert!(b.insert("ab\u{1D11E}"));
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn an_insertion_that_fits_nothing_keeps_the_selection() {
        // Full, with one ASCII character selected: a two-unit character
        // doesn't fit in the one unit the selection frees.
        let mut b = TextBox::new(5);
        assert!(b.insert("abcde"));
        b.key(VK_LEFT, SHIFT);
        assert_eq!(b.selection(), (4, 5));
        assert!(!b.char_input('\u{1D11E}'));
        assert_eq!((b.text(), b.selection()), ("abcde", (4, 5)));
        // A paste of nothing but left-out control characters.
        let mut b = TextBox::new(100);
        assert!(b.insert("hello"));
        b.key(VK_LEFT, SHIFT);
        b.key(VK_LEFT, SHIFT);
        assert!(!b.insert("\u{7}\u{1}\u{1b}"));
        assert_eq!((b.text(), b.selection()), ("hello", (3, 5)));
        assert!(!b.insert(""));
        assert_eq!(b.text(), "hello");
    }

    #[test]
    fn caret_moves_across_lines() {
        let mut b = boxed("the quick brown fox jumps", 100.0);
        // The caret ends at the end; Home goes to the start of its line.
        b.key(VK_HOME, NONE);
        assert_eq!(b.caret(), 20);
        b.key(VK_UP, NONE);
        assert_eq!(b.caret(), 10, "brown");
        b.key(VK_END, NONE);
        // Before the hanging space, so the caret stays on this line.
        assert_eq!(b.caret(), 19);
        assert_eq!(b.line_of(b.caret()), 1);
        b.key(VK_DOWN, NONE);
        assert_eq!(b.caret(), b.text().len(), "clamped to the shorter line");
        b.key(VK_UP, NONE);
        assert_eq!(b.caret(), 19, "the goal column is kept");
        b.key(VK_HOME, CTRL);
        assert_eq!(b.caret(), 0);
        b.key(VK_UP, NONE);
        assert_eq!(b.caret(), 0);
        b.key(VK_RIGHT, CTRL);
        assert_eq!(b.caret(), 4, "start of the next word");
        b.key(VK_END, CTRL);
        b.key(VK_LEFT, CTRL);
        assert_eq!(b.caret(), 20);
        b.key(VK_BACK, CTRL);
        assert_eq!(b.text(), "the quick brown jumps");
        b.key(VK_DOWN, NONE);
        assert_eq!(b.caret(), b.text().len());
    }

    #[test]
    fn selection_copy_cut_and_paste() {
        let mut b = boxed("hello world", 100.0);
        b.key(VK_LEFT, SHIFT);
        b.key(VK_LEFT, SHIFT);
        assert_eq!(b.selection(), (9, 11));
        assert_eq!(b.key(0x43, CTRL), KeyOutcome::Copy("ld".into()));
        assert_eq!(b.key(0x58, CTRL), KeyOutcome::Cut);
        assert_eq!(b.text(), "hello world", "deleted only once the clipboard has it");
        let mut cut = String::new();
        assert!(b.cut(|s| {
            cut = s.to_string();
            true
        }));
        assert_eq!((b.text(), cut.as_str()), ("hello wor", "ld"));
        assert_eq!(b.key(0x56, CTRL), KeyOutcome::Paste);
        assert_eq!(b.key(0x43, CTRL), KeyOutcome::Used, "nothing selected");
        // AltGr (Ctrl+Alt) is typing, not a shortcut.
        assert_eq!(b.key(0x56, Mods { alt: true, ..CTRL }), KeyOutcome::Unused);
        b.key(VK_HOME, SHIFT);
        assert_eq!(b.selection(), (0, 9));
        b.key(VK_RIGHT, NONE);
        assert_eq!((b.caret(), b.selection()), (9, (9, 9)), "Right collapses to the end");
        b.key(0x41, CTRL);
        b.key(VK_BACK, NONE);
        assert_eq!(b.text(), "");
    }

    #[test]
    fn a_cut_the_clipboard_refused_keeps_the_selection() {
        let mut b = boxed("hello world", 100.0);
        b.key(VK_LEFT, SHIFT);
        b.key(VK_LEFT, SHIFT);
        assert_eq!(b.key(VK_DELETE, SHIFT), KeyOutcome::Cut);
        assert!(!b.cut(|_| false), "the clipboard is busy");
        assert_eq!((b.text(), b.selection()), ("hello world", (9, 11)));
        assert!(b.cut(|s| s == "ld"));
        assert_eq!((b.text(), b.selection()), ("hello wor", (9, 9)));
        // Nothing selected: nothing is written.
        assert!(!b.cut(|_| panic!("nothing to write")));
    }

    #[test]
    fn click_drag_and_scroll() {
        let mut b = TextBox::new(4000);
        let text: String = (0..20).map(|i| format!("line {i:02}\n")).collect();
        b.insert(&text);
        b.layout(&Mono, 100.0, 5);
        // The caret is at the end, so the last five lines show.
        assert_eq!(b.first(), b.lines().len() - 5);
        b.key(VK_HOME, CTRL);
        b.layout(&Mono, 100.0, 5);
        assert_eq!(b.first(), 0);
        // Row 2, between the 3rd and 4th characters.
        b.click(33.0, 2.0 * LINE_H + 5.0);
        assert_eq!(b.caret(), 2 * 8 + 3);
        assert!(b.drag(70.0, 3.0 * LINE_H + 1.0));
        b.end_drag();
        assert_eq!(b.selection(), (19, 3 * 8 + 7));
        assert!(!b.drag(0.0, 0.0), "no drag after release");
        b.wheel(-1.0);
        assert_eq!(b.first(), 3);
        b.wheel(-10.0);
        assert_eq!(b.first(), b.lines().len() - 5);
        b.wheel(10.0);
        assert_eq!(b.first(), 0);
        // A click below the last line shown lands on it.
        b.click(0.0, 50.0 * LINE_H);
        assert_eq!(b.line_of(b.caret()), 4);
    }
}
