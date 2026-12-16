//! The text measurer the panel's tests lay out with, as `Text`. On Windows
//! it is DirectWrite, which the overlay itself measures with. Elsewhere it
//! is the same embedded font, shaped by rustybuzz the way DirectWrite lays
//! out one line (kerning and tabular figures), so layouts come out close
//! to Windows' but not always to the last fraction of a DIP.

#[cfg(windows)]
pub(crate) use crate::platform::overlay::Text;

#[cfg(not(windows))]
pub(crate) use shaped::Text;

#[cfg(not(windows))]
mod shaped {
    use anyhow::{Context, Result};
    use rustybuzz::{Face, Feature, UnicodeBuffer, ttf_parser::Tag};

    use crate::overlay::textwrap::TextMetrics;
    use crate::overlay::theme::{Font, Weight};

    /// The weights the panel uses, as `platform::overlay::render` embeds them.
    const FONTS: [&[u8]; 3] = [
        include_bytes!("../../third_party/fonts/CinnabarInterface-Regular.ttf"),
        include_bytes!("../../third_party/fonts/CinnabarInterface-Medium.ttf"),
        include_bytes!("../../third_party/fonts/CinnabarInterface-SemiBold.ttf"),
    ];

    pub struct Text {
        faces: Vec<Face<'static>>,
        features: [Feature; 1],
    }

    impl Text {
        pub fn new() -> Result<Self> {
            let faces = FONTS.iter().map(|data| Face::from_slice(data, 0).context("parsing the embedded font")).collect::<Result<_>>()?;
            Ok(Self { faces, features: [Feature::new(Tag::from_bytes(b"tnum"), 1, ..)] })
        }

        /// Each character's byte offset in `s` and the caret's x before it,
        /// then the line's whole width (trailing spaces included).
        fn shape(&self, s: &str, font: Font) -> (Vec<(usize, f32)>, f32) {
            let face = &self.faces[match font.weight() {
                Weight::Regular => 0,
                Weight::Medium => 1,
                Weight::SemiBold => 2,
            }];
            let scale = font.size() / face.units_per_em() as f32;
            let mut buffer = UnicodeBuffer::new();
            buffer.push_str(s);
            let shaped = rustybuzz::shape(face, &self.features, buffer);
            // Each glyph's start, by the byte its cluster begins at.
            let mut x = 0.0;
            let mut starts = Vec::new();
            for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
                starts.push((info.cluster as usize, x));
                x += pos.x_advance as f32 * scale;
            }
            // A character inside a cluster (a ligature) shares its start.
            let at = |i: usize| starts.iter().filter(|(c, _)| *c <= i).map(|(_, x)| *x).fold(0.0, f32::max);
            (s.char_indices().map(|(i, _)| (i, at(i))).collect(), x)
        }
    }

    impl TextMetrics for Text {
        fn measure(&self, s: &str, font: Font) -> f32 {
            self.shape(s, font).1.ceil()
        }

        fn line_width(&self, s: &str, font: Font) -> f32 {
            self.shape(s.trim_end(), font).1
        }

        fn caret_stops(&self, s: &str, font: Font, _guess: f32) -> Vec<f32> {
            let (chars, width) = self.shape(s, font);
            chars.into_iter().map(|(_, x)| x).chain(std::iter::once(width)).collect()
        }
    }
}
