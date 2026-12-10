//! rewind: an always-on, low-overhead replay buffer for Windows.
//!
//! The platform-independent core (settings, the replay ring and the MP4
//! writer) lives here and is tested on any OS. Capture, encoding, audio and
//! the tray app live under `platform::windows`.
//!
//! Read ANTICHEAT.md before changing anything that touches other processes.

pub mod audio_timeline;
pub mod config;
pub mod media;
pub mod mux;
pub mod ring;

#[cfg(windows)]
pub mod platform;
