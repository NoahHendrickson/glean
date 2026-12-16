//! The Alt+O overlay's panel, without Windows: what it shows (`Model`),
//! what it asks the app to do (`Action`), and its layout, input and
//! feedback form. It builds and is tested on any OS.
//!
//! `platform::overlay` puts it on screen: the window, drawing (Direct2D and
//! DirectWrite), the clipboard and the folder dialog. That window follows
//! ANTICHEAT.md: an ordinary focused popup, created when the user opens it
//! and destroyed when it closes, never topmost, click-through or layered;
//! it uses the real Windows cursor and never touches the game's input, and
//! on close it returns focus to the window that had it.
//!
//! Interface: the app supplies a fresh `Model` on demand and receives
//! `Action`s. The overlay owns no state beyond its UI.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::feedback::{Draft, Feedback, Report, SystemInfo};
use crate::max_bitrate::Running;
use crate::media::VideoCodec;
use crate::update::UpdateState;

pub mod feedback_form;
pub mod feedback_input;
pub mod format;
pub mod panel;
pub mod shadow;
#[cfg(test)]
mod feedback_testing;
#[cfg(test)]
mod test_text;
pub mod textbox;
pub mod textwrap;
pub mod theme;
pub mod view;

/// What the panel asks Windows, besides drawing. `platform::overlay` gives
/// the real calls; tests give fixed answers.
#[derive(Clone, Copy)]
pub struct System {
    /// A folder path with its `%VARIABLES%` expanded.
    pub expand: fn(&str) -> String,
    /// What Windows says about this PC, for a feedback report.
    pub read_system: fn(&Config) -> SystemInfo,
}

/// An audio endpoint, as the overlay's device pickers list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    /// Endpoint ID, as stored in `audio.mic_device` / `audio.system_device`.
    pub id: String,
    /// Friendly name, e.g. "Wave Link MicrophoneFX (Elgato Wave:XLR)".
    pub name: String,
    /// The Windows default for its direction.
    pub is_default: bool,
}

/// The active endpoints, by direction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioDevices {
    /// Playback devices (recorded by loopback as system audio).
    pub outputs: Vec<AudioDevice>,
    /// Recording devices (mics).
    pub inputs: Vec<AudioDevice>,
}

/// A saved clip or recording, newest first in `Model::clips`.
#[derive(Clone, Debug)]
pub struct ClipEntry {
    pub path: PathBuf,
    /// JPEG thumbnail, if one was saved with the clip.
    pub thumbnail: Option<PathBuf>,
    /// File name without extension, e.g. "Destiny2 2026-12-10 21-03-05".
    pub title: String,
    /// Local time the file was written, preformatted ("Today 21:03", "Dec 9 18:40").
    pub when: String,
    pub size_bytes: u64,
    pub is_recording: bool,
    /// Length of the video, read from the file. None while a recording is
    /// still being written, or if the file couldn't be read.
    pub duration: Option<Duration>,
}

/// Where the running replay buffer lives, and what it has written.
#[derive(Clone, Copy, Debug, Default)]
pub struct StorageInfo {
    /// Capture is running (false while stopped for an update).
    pub running: bool,
    /// In the SSD file; otherwise in RAM.
    pub on_disk: bool,
    /// The file's size, or the RAM limit.
    pub size_bytes: u64,
    /// The SSD was chosen but the buffer is in RAM.
    pub fallback: bool,
    /// Bytes written to the SSD buffer file today (local time) and since
    /// Reverie started.
    pub written_today: u64,
    pub written_session: u64,
}

/// Everything the overlay displays. Cheap to build; requested about four
/// times a second while the overlay is open.
#[derive(Clone, Debug)]
pub struct Model {
    /// Replay buffer running (not paused).
    pub replay_on: bool,
    /// Seconds of history currently buffered, and the configured maximum.
    pub buffered: Duration,
    pub buffer_max: Duration,
    /// Bytes the buffer holds right now, in RAM or on the SSD.
    pub buffer_bytes: u64,
    /// Elapsed time of the full recording in progress, if any.
    pub recording: Option<Duration>,
    /// The resolution being captured, e.g. "2560x1440", with the codec
    /// when it isn't the one chosen (a GPU without AV1 encodes H.264); or
    /// what capture is doing instead ("Starting capture").
    pub capture_label: String,
    /// The resolution being captured, when capture is running.
    pub capture_size: Option<(u32, u32)>,
    /// The codec set and the one encoding instead, when capture runs with
    /// another (a GPU without AV1 encodes H.264): the clip size estimates
    /// are then the running codec's.
    pub codec_fallback: Option<(VideoCodec, VideoCodec)>,
    /// What capture runs with, when it runs (`App::running`): what the
    /// panel judges whether a settings change restarts capture against.
    pub running: Option<Running>,
    /// The game Reverie detected, if any.
    pub game: Option<String>,
    /// Up to 20 most recent clips and recordings.
    pub clips: Vec<ClipEntry>,
    /// Total size of every clip and recording in the clips folder, not
    /// just the ones listed.
    pub clips_bytes: u64,
    /// Current settings (the Settings tab edits a copy), including saved
    /// ones that wait for a recording to stop (`settings_pending`).
    pub settings: Config,
    /// Saved capture settings (video, replay buffer, audio) that apply once
    /// the recording in progress stops: restarting capture would end it.
    pub settings_pending: bool,
    /// Reverie starts when you sign in to Windows (its per-user Run entry).
    /// Not part of `settings`: it lives in the registry, and the tray menu
    /// changes it too.
    pub autostart: bool,
    /// Things worth showing (e.g. a hotkey taken by another app, or a
    /// replay length that doesn't fit in RAM), one per line, joined with
    /// `\n`.
    pub notice: Option<String>,
    /// Installed RAM in MB, for the Settings tab's buffer RAM estimate.
    pub system_ram_mb: u64,
    /// Where the running buffer lives, for the Settings tab.
    pub storage: StorageInfo,
    /// Active playback and recording devices, for the Settings tab's
    /// "System audio" and "Microphone" pickers. Listed when the overlay
    /// opens and refreshed every few seconds, not on every model.
    pub audio_devices: AudioDevices,
    /// Update checks: the last result, work in progress, and the update on
    /// offer, if any.
    pub update: UpdateState,
    /// The feedback form's draft between overlays and the latest send.
    pub feedback: Feedback,
}

/// A quiet model for tests: replay on with nothing buffered, no clips or
/// devices, and no update known.
#[cfg(test)]
pub(crate) fn test_model(settings: Config) -> Model {
    Model {
        replay_on: true,
        buffered: Duration::ZERO,
        buffer_max: Duration::from_secs(120),
        buffer_bytes: 0,
        recording: None,
        capture_label: String::new(),
        capture_size: None,
        codec_fallback: None,
        running: None,
        game: None,
        clips: Vec::new(),
        clips_bytes: 0,
        settings,
        settings_pending: false,
        autostart: false,
        notice: None,
        system_ram_mb: 32_768,
        storage: StorageInfo::default(),
        audio_devices: AudioDevices::default(),
        update: UpdateState::default(),
        feedback: Feedback::default(),
    }
}

/// Fixed answers for the panel's tests: folders as they are written, and
/// the PC `feedback_testing::fixed_system` describes.
#[cfg(test)]
pub(crate) const TEST_SYSTEM: System = System { expand: |s| s.to_string(), read_system: feedback_testing::fixed_system };

/// The app's side of a send, as the tray does it: send `id` of `text`,
/// pressed at `started`, began (unless it is already the latest), and ended
/// with `outcome` if there is one. False if the outcome was dropped.
#[cfg(test)]
pub(crate) fn app_send(model: &mut Model, id: u64, started: std::time::Instant, text: &str, outcome: Option<crate::feedback::Outcome>) -> bool {
    if model.feedback.send.as_ref().is_none_or(|s| s.id != id) {
        model.feedback.begin(id, started, text);
    }
    outcome.is_none_or(|o| model.feedback.finish(id, o))
}

/// A release for tests: only the version is set.
#[cfg(test)]
pub(crate) fn test_release(version: &str) -> crate::update::Release {
    crate::update::Release {
        version: version.into(),
        notes: String::new(),
        pub_date: String::new(),
        url: String::new(),
        signature: String::new(),
        sha256: String::new(),
    }
}

#[derive(Clone, Debug)]
pub enum Action {
    SaveClip,
    ToggleRecording,
    ToggleReplay,
    /// Open with the default video player.
    PlayClip(PathBuf),
    /// Show in Explorer.
    RevealClip(PathBuf),
    /// Move to the Recycle Bin (the UI asks for confirmation first).
    DeleteClip(PathBuf),
    OpenClipsFolder,
    /// Play the clip-saved chime once at this `notice.volume`, so the
    /// Settings slider's new level can be heard before it is saved. The
    /// tray decides whether it plays (`notice.sound`, volume 0, a failure
    /// chime playing).
    PreviewChime(u8),
    /// Validated settings to save and apply (restarts capture).
    ApplySettings(Box<Config>),
    /// True while a hotkey field is listening for a combination, so the
    /// global hotkeys (registered with `RegisterHotKey`, which sees keys
    /// before any window) don't fire instead of being captured. Always
    /// followed by a `false`, at the latest when the overlay closes.
    SuspendHotkeys(bool),
    /// Add or remove the "Start with Windows" Run entry, right away.
    SetAutostart(bool),
    /// Look for a new version now (the "Check for updates" button).
    CheckForUpdates,
    /// Download, verify and install the offered update, then restart
    /// Reverie. Only ever sent from a click on "Update to X.Y.Z".
    InstallUpdate,
    /// Send a feedback report on a worker thread: send `id`, pressed at
    /// `started`. Its outcome comes back to `Model::feedback`.
    SendReport { id: u64, started: Instant, report: Box<Report> },
    /// The overlay is closing: keep the feedback form's draft, and note the
    /// latest send whose outcome it showed (`Feedback::keep`).
    KeepFeedback { draft: Box<Draft>, seen: Option<u64> },
    /// The window was destroyed (closed itself or was closed). The app
    /// drops its handle; ignore it if a newer overlay is already open.
    Closed,
}
