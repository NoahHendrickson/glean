//! The Alt+O overlay on screen: a centered panel over the game or desktop.
//! The panel itself (its model, layout, input and feedback form) is
//! `crate::overlay`, which needs no Windows; this module gives it a window,
//! draws it, and does what it asks of Windows.
//!
//! Per ANTICHEAT.md this is an ordinary focused popup window, created when
//! the user opens it and destroyed when it closes:
//! - not topmost, not click-through, no layered tricks;
//! - it uses the real Windows cursor and never touches the game's input;
//! - on close it returns focus to the window that had it.

mod clipboard;
mod dialogs;
mod notice;
mod paint;
mod render;
#[cfg(test)]
mod shots;
mod textbox_paint;
mod thumbnails;
mod ui;

// The panel's Windows-free half, under the names this module's files use.
use crate::overlay::{System, format, panel, shadow, theme};
#[cfg(test)]
use crate::overlay::{AudioDevices, app_send, feedback_form, test_model, test_release, view};

pub use crate::overlay::{Action, ClipEntry, Model, StorageInfo};
pub use notice::{NoticeKind, clip_detail, saving_detail, show_notice};
/// DirectWrite, which the panel's tests measure with on Windows too
/// (`crate::overlay::test_text`).
#[cfg(test)]
pub(crate) use render::Text;
pub use ui::{Overlay, ensure_com};

/// What the panel asks Windows.
const SYSTEM: System = System { expand: super::paths::expand, read_system: super::feedback::system_info };
