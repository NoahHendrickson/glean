//! Reverie: an always-on, low-overhead replay buffer for Windows.
//!
//! The platform-independent core (settings, the replay buffer in RAM or on
//! the SSD, the MP4 writer, the update checks and the overlay panel's
//! layout and input) lives here and is tested on any OS.
//! Capture, encoding, audio and the tray app live under `platform`, which is
//! compiled only for Windows.
//!
//! Read ANTICHEAT.md before changing anything that touches other processes.

pub mod audio_timeline;
pub mod busy;
pub mod chime;
pub mod chime_volume;
pub mod config;
pub mod disk_ring;
pub mod feedback;
pub mod frame_wait;
pub mod still;
pub mod thrift;
pub mod health;
pub mod holds;
pub mod hotkey;
pub mod icons;
pub mod max_bitrate;
pub mod media;
pub mod mux;
pub mod overlay;
pub mod rate_control;
pub mod rename;
pub mod replay;
pub mod ring;
pub mod setup;
pub mod update;

#[cfg(windows)]
pub mod platform;
