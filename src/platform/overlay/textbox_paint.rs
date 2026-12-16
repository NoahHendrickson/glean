//! Painting the feedback form's multi-line text box
//! (`crate::overlay::textbox`) with Direct2D.

use super::render::{Target, Text};
use super::paint::{State, field_well, focus_border};
use crate::overlay::textbox::{FONT, INSET_X, INSET_Y, LINE_H, TextBox};
use crate::overlay::theme::*;

impl TextBox {
    /// Draws the box in `r`: the field, the visible lines, the selection,
    /// the caret when focused, and a scroll indicator when the text is
    /// taller than the box.
    pub(super) fn paint(&self, t: &Target, text: &Text, r: Rect, placeholder: &str, focused: bool, s: State) {
        let enabled = s.enabled;
        let k = if enabled { 1.0 } else { DISABLED };
        field_well(t, r, s.hover && !focused);
        if focused && enabled {
            focus_border(t, r);
        }
        let inner = Rect::new(r.x + INSET_X, r.y + INSET_Y, r.w - 2.0 * INSET_X, r.h - 2.0 * INSET_Y);
        t.push_clip(Rect { x: inner.x - 2.0, w: inner.w + 4.0, ..inner });
        if self.text().is_empty() {
            t.text(text, placeholder, Rect { h: LINE_H, ..inner }, FONT, Align::Leading, TEXT_TERTIARY.fade(k));
        }
        let (a, b) = self.selection();
        let end = (self.first() + self.rows()).min(self.lines().len());
        for i in self.first()..end {
            let l = self.lines()[i];
            let y = inner.y + (i - self.first()) as f32 * LINE_H;
            if a < b && a <= l.end && b >= l.start && (a < l.end || b > l.end) {
                let x0 = self.x_on(i, a.max(l.start));
                // A selected new line or wrap shows as a sliver past the end.
                let past = if b > l.end { 4.0 } else { 0.0 };
                let x1 = self.x_on(i, b.min(l.end)) + past;
                t.fill(Rect::new(inner.x + x0, y + 1.0, (x1 - x0).max(0.0), LINE_H - 2.0), FOCUS.with_alpha(0.3));
            }
            let line = Rect { y, h: LINE_H, w: 100_000.0, ..inner };
            t.text(text, &self.text()[l.start..l.end], line, FONT, Align::Leading, TEXT.fade(k));
        }
        let line = self.line_of(self.caret());
        if focused && enabled && (self.first()..end).contains(&line) {
            let x = inner.x + self.x_of(self.caret()).min(inner.w);
            let y = inner.y + (line - self.first()) as f32 * LINE_H;
            t.fill(Rect::new(x, y + 2.0, 1.0, LINE_H - 4.0), TEXT);
        }
        t.pop_clip();
        let total = self.lines().len();
        if total > self.rows() {
            let track = Rect::new(r.right() - 6.0, r.y + 4.0, 3.0, r.h - 8.0);
            let thumb_h = (track.h * self.rows() as f32 / total as f32).max(16.0).min(track.h);
            let at = self.first() as f32 / (total - self.rows()) as f32;
            t.fill_round(Rect { y: track.y + (track.h - thumb_h) * at, h: thumb_h, ..track }, 1.5, Color::white(0.24));
        }
    }
}
