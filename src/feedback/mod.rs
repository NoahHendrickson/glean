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
//!
//! `report` builds what is sent, `send` follows a send from the button to
//! its outcome, and `relay` reads the relay's answer and writes the log line.

use crate::update::CURRENT_VERSION;

mod relay;
mod report;
mod send;

pub use relay::*;
pub use report::*;
pub use send::*;

/// The production relay. The one place its address is written.
pub const RELAY_URL: &str = "https://reverie-feedback.vercel.app/api/feedback";

/// The longest text accepted, after trimming. Counted in UTF-16 code units,
/// the way JavaScript's `string.length` counts (the relay runs on
/// JavaScript). That is never fewer than the characters, so a text within
/// this limit is within it however the relay counts characters.
pub const MAX_TEXT: usize = 4000;

/// The longest `app` field.
const MAX_FIELD: usize = 200;

/// The largest answer read from the relay. Its answers are a few dozen bytes.
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024;

/// What to show when the person has typed this much: the counter appears.
pub const COUNTER_FROM: usize = MAX_TEXT - 400;

/// A generic User-Agent with nothing about the user or the PC in it.
pub fn user_agent() -> String {
    format!("reverie-feedback/{CURRENT_VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_is_generic() {
        let ua = user_agent();
        assert!(ua.starts_with("reverie-feedback/") && ua.ends_with(CURRENT_VERSION) && !ua.contains(' '), "{ua}");
    }
}
