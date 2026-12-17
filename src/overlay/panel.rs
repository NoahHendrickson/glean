//! The panel's UI state and input handling, independent of Win32.
//!
//! The panel is immediate-mode: every relayout rebuilds a flat list of
//! `Item`s (see `view.rs`) from the model and this state. Painting draws
//! that list, and hit testing and keyboard focus walk the same list, so
//! what is drawn is always exactly what can be clicked.
//!
//! Handlers never call back into the app directly. They return `Effect`s,
//! which `ui.rs` runs after releasing its borrow of the panel; an action
//! handler is then free to close the overlay or open a modal dialog.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::config::{Config, NoticeCorner, OverlayMonitor, ReplayStorage, TrackLayout};
use crate::hotkey::Hotkey;
use crate::media::VideoCodec;
use crate::rate_control::{QualityOption, RateControl};
use crate::update::Tone;

use super::feedback_form::{FeedbackForm, Part};
use super::format::{
    self, Mods, VK_BACK, VK_DOWN, VK_END, VK_ESCAPE, VK_F4, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SNAPSHOT, VK_SPACE,
    VK_TAB, VK_UP,
};
use super::textwrap::TextMetrics;
use super::view::{Item, Kind, slider_value, slider_x};
use super::{Action, Model, System};

/// How long "Click again to delete" stays armed.
const CONFIRM_WINDOW: Duration = Duration::from_secs(3);

/// How long "Up to date" shows after a check.
const UP_TO_DATE_FOR: Duration = Duration::from_secs(4);
/// Clicks on "Update to X.Y.Z" are ignored for this long after it appears.
/// The menu's updates row turns from "Check for updates" into it under
/// the pointer, so a double-click on the check must not install.
const INSTALL_ARM_DELAY: Duration = Duration::from_millis(500);
/// How long a "Start with Windows" click shows its new state before the
/// app has to confirm it. The app changes the Run entry after the panel's
/// own refresh, so the model can lag a tick; if it still disagrees after
/// this, the change failed and the model wins.
const AUTOSTART_WAIT: Duration = Duration::from_secs(1);
/// Settings save this long after the last change, so a few quick changes
/// restart capture once, not once per change.
const AUTOSAVE_DELAY: Duration = Duration::from_millis(800);
/// How long "Saved" stays in the footer.
const SAVED_FOR: Duration = Duration::from_secs(4);
/// A save the app hasn't reported back by then failed (its notice says
/// why): the draft is dropped so the panel shows the settings in effect.
const SAVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Scroll distance for one wheel notch, in DIPs (six grid units).
const WHEEL_STEP: f32 = 48.0;
/// How far Left and Right move the chime volume slider, in percent.
const VOLUME_STEP: u8 = 5;

pub const FPS_CHOICES: [u32; 4] = [60, 120, 144, 240];
/// The fixed maximum bitrates offered, in Mbps, after Auto.
pub const MAX_CHOICES: [u32; 5] = [100, 150, 200, 300, 400];
/// What `Config::validate` accepts for `replay.seconds`.
pub const LENGTH_RANGE: (u32, u32) = (5, 1800);
/// The replay length field holds at most this many characters.
const LENGTH_MAX_CHARS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Clips,
    Settings,
}

impl Tab {
    pub fn index(self) -> usize {
        match self {
            Tab::Clips => 0,
            Tab::Settings => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyField {
    SaveClip,
    Record,
    Overlay,
}

impl HotkeyField {
    pub const ALL: [HotkeyField; 3] = [HotkeyField::SaveClip, HotkeyField::Record, HotkeyField::Overlay];

    pub fn label(self) -> &'static str {
        match self {
            HotkeyField::SaveClip => "Save clip",
            HotkeyField::Record => "Start or stop recording",
            HotkeyField::Overlay => "Open this panel",
        }
    }

    pub fn get(self, cfg: &Config) -> &str {
        match self {
            HotkeyField::SaveClip => &cfg.hotkeys.save_clip,
            HotkeyField::Record => &cfg.hotkeys.record,
            HotkeyField::Overlay => &cfg.hotkeys.overlay,
        }
    }

    fn get_mut(self, cfg: &mut Config) -> &mut String {
        match self {
            HotkeyField::SaveClip => &mut cfg.hotkeys.save_clip,
            HotkeyField::Record => &mut cfg.hotkeys.record,
            HotkeyField::Overlay => &mut cfg.hotkeys.overlay,
        }
    }

    /// The factory default, from `Config::default()`.
    pub fn default_value(self) -> String {
        self.get(&Config::default()).to_string()
    }
}

/// The two audio device pickers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Mic,
    System,
}

impl DeviceKind {
    pub const ALL: [DeviceKind; 2] = [DeviceKind::Mic, DeviceKind::System];

    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::Mic => "Microphone",
            DeviceKind::System => "System audio",
        }
    }

    /// The chosen endpoint ID (empty: the Windows default) and its name.
    pub fn get(self, cfg: &Config) -> (&str, &str) {
        match self {
            DeviceKind::Mic => (&cfg.audio.mic_device, &cfg.audio.mic_device_name),
            DeviceKind::System => (&cfg.audio.system_device, &cfg.audio.system_device_name),
        }
    }

    fn set(self, cfg: &mut Config, id: String, name: String) {
        let (i, n) = match self {
            DeviceKind::Mic => (&mut cfg.audio.mic_device, &mut cfg.audio.mic_device_name),
            DeviceKind::System => (&mut cfg.audio.system_device, &mut cfg.audio.system_device_name),
        };
        *i = id;
        *n = name;
    }
}

/// One entry in a device picker's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceOption {
    /// Endpoint ID; empty for "Windows default".
    pub id: String,
    /// The name saved with the choice.
    pub name: String,
    /// What the list and the button show.
    pub label: String,
}

/// A pick-one setting shown as a dropdown button with a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Select {
    /// The menu behind the gear in the header: app-wide things that aren't
    /// capture settings (see `MenuItem`).
    Menu,
    /// Normal, High, Ultra or Insane (`QualityOption`).
    Quality,
    /// The maximum bitrate: Auto, or a fixed number (`max_choices`).
    MaxBitrate,
    /// The frame rate.
    Fps,
    /// AV1, HEVC or H.264.
    Codec,
    /// SSD or Memory for the replay buffer.
    Storage,
    /// The audio track layout of saved clips.
    ClipAudio,
    /// The audio track layout of recordings.
    RecordingAudio,
    /// Where the "Clip saved" card goes.
    Notice,
    /// Which monitor the overlay opens on.
    OverlayMonitor,
    Device(DeviceKind),
}

/// The codec, replay buffer and audio layout choices, in list order. AV1
/// by default; H.264 for players that can't open AV1. Windows plays HEVC
/// only with HEVC Video Extensions (paid, unless the PC maker included
/// them). (A GPU without AV1 encodes H.264 either
/// way, or HEVC past H.264's size limit; the capture label says so.)
const CODEC_CHOICES: [(VideoCodec, &str, &str); 3] = [
    (VideoCodec::Av1, "AV1", "small files"),
    (VideoCodec::Hevc, "HEVC", "Windows may need a paid add-on"),
    (VideoCodec::H264, "H.264", "plays most widely, largest files"),
];

/// A quality level and the codec whose scale it is on, and whether it is
/// Normal, High, Ultra or Insane there (`Panel::quality_source`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualitySource {
    /// None if the settings name no codec Reverie knows.
    pub codec: Option<VideoCodec>,
    /// `video.quality`; None is unset.
    pub level: Option<u32>,
    pub option: Option<QualityOption>,
}

impl QualitySource {
    fn of(cfg: &Config) -> Self {
        Self { codec: cfg.codec().ok(), level: cfg.video.quality, option: cfg.quality_option() }
    }
}

/// The quality options, each row with its estimated clip size
/// (`format::quality_choice_detail`). Anything else (another level, or flat
/// or peak set in reverie.toml) shows as `CUSTOM_QUALITY` and is left alone
/// until one of these is picked.
const QUALITY_CHOICES: [(QualityOption, &str); 4] = [
    (QualityOption::Normal, "Normal"),
    (QualityOption::High, "High"),
    (QualityOption::Ultra, "Ultra"),
    (QualityOption::Insane, "Insane"),
];
const CUSTOM_QUALITY: &str = "Custom";
const STORAGE_CHOICES: [(ReplayStorage, &str, &str); 2] = [
    (ReplayStorage::Disk, "SSD", "a few MB of RAM"),
    (ReplayStorage::Memory, "Memory", "nothing written to the SSD"),
];
const TRACK_CHOICES: [(TrackLayout, &str, &str); 4] = [
    (TrackLayout::One, "One track", "everything mixed"),
    (TrackLayout::Two, "Two tracks", "PC sound and mic apart"),
    (TrackLayout::Three, "Three tracks", "game, other sounds, mic"),
    (TrackLayout::MixSeparate, "Mix + separate", "mixed first, then each apart"),
];

const NOTICE_CHOICES: [(NoticeCorner, &str, &str); 5] = [
    (NoticeCorner::BottomLeft, "Bottom left", ""),
    (NoticeCorner::BottomRight, "Bottom right", ""),
    (NoticeCorner::TopLeft, "Top left", ""),
    (NoticeCorner::TopRight, "Top right", ""),
    (NoticeCorner::Off, "Off", "no card"),
];

const OVERLAY_MONITOR_CHOICES: [(OverlayMonitor, &str, &str); 2] = [
    (OverlayMonitor::Primary, "Primary monitor", ""),
    (OverlayMonitor::Focused, "Where you're working", "the monitor in use"),
];

/// One row in a dropdown's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    /// A few words in tertiary text at the right of the row.
    pub detail: Option<String>,
    /// False for a menu action that can't be done right now (an update
    /// during a recording): drawn faded, and choosing it does nothing.
    pub enabled: bool,
    /// A checkbox, on or off, in place of the check mark ("Start with
    /// Windows" in the settings menu).
    pub checkbox: Option<bool>,
    /// A divider follows the row. The divider is not a row: it can't be
    /// highlighted or chosen, and arrow keys pass it.
    pub divider_after: bool,
}

impl Choice {
    fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), detail: None, enabled: true, checkbox: None, divider_after: false }
    }

    /// A choice from a table; an empty detail means none.
    fn detailed<T>(&(_, label, detail): &(T, &str, &str)) -> Self {
        Self { detail: (!detail.is_empty()).then(|| detail.into()), ..Self::new(label) }
    }
}

/// The rows of the settings menu (`Select::Menu`), in order. They are
/// the same in every state, so no row ever moves under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuItem {
    /// A checkbox. Changes the Run entry at once and keeps the menu open.
    Autostart,
    /// Opens the folder picker; the choice saves like any setting.
    ChangeFolder,
    /// "Check for updates", or "Update to X.Y.Z" once one is known: one
    /// row that changes in place. Keeps the menu open, so its status shows.
    Updates,
}

impl MenuItem {
    pub const ALL: [MenuItem; 3] = [MenuItem::Autostart, MenuItem::ChangeFolder, MenuItem::Updates];

    /// The item's row in the menu.
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&i| i == self).unwrap_or(0)
    }
}

/// What the settings menu's updates row offers. Only an install that
/// hasn't failed is offered again: after a failure, a check fetches fresh
/// release details first, and a check that finds a release clears the
/// failure.
enum UpdatesRow<'a> {
    Check,
    Install(&'a crate::update::Release),
}

/// An open dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dropdown {
    pub select: Select,
    /// The row arrow keys and Enter act on; follows the pointer too.
    pub highlight: usize,
    /// The first row shown, when the list is taller than the panel.
    pub first: usize,
}

/// Everything that can be hovered, pressed, focused or activated. Clips
/// are referred to by their index in `Model::clips`; actions resolve the
/// index to a path at the moment they fire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Id {
    Close,
    Tab(Tab),
    SaveClip,
    Record,
    Replay,
    /// The pause/resume button in the header.
    PauseReplay,
    OpenFolder,
    Card(usize),
    Reveal(usize),
    Delete(usize),
    /// The replay length's - and + (see `step_length`).
    LengthDown,
    LengthUp,
    /// The replay length field, which can be typed into.
    LengthField,
    /// The info button beside the replay buffer: hovering or focusing it
    /// shows what the running buffer is doing.
    BufferInfo,
    /// The info button at the end of the Quality row: hovering or focusing
    /// it says what each quality option does, about how big clips get, and
    /// what Auto does.
    QualityInfo,
    /// A dropdown's button.
    Select(Select),
    /// A row in the open dropdown's list.
    Choice(Select, usize),
    Hotkey(HotkeyField),
    HotkeyReset(HotkeyField),
    /// The chime volume slider (`notice.volume`).
    Volume,
    /// The speaker button before the slider: turns the chime off, or back
    /// on so it can be heard (see `toggle_mute`).
    Mute,
    /// "Test" after the slider's value: plays the clip-saved chime once.
    TestChime,
    /// The download button in the header, once an update is known:
    /// installs it, like the menu's updates row.
    UpdateButton,
    /// The bug button in the header, which opens the feedback form.
    Feedback,
    /// A control in the feedback form (`feedback_form.rs`).
    Form(Part),
}

impl Id {
    /// The clip a card or its buttons belong to.
    pub fn card(self) -> Option<usize> {
        match self {
            Id::Card(i) | Id::Reveal(i) | Id::Delete(i) => Some(i),
            _ => None,
        }
    }
}

/// Work for `ui.rs` to do once the panel is no longer borrowed.
pub enum Effect {
    Send(Action),
    PickFolder,
    Close,
    /// Read the clipboard's text into the feedback form (`form_paste`).
    Paste,
    Copy(String),
    /// Cut the feedback form's selection to the clipboard (`form_cut`).
    Cut,
}

/// What `ui.rs` does after the pointer moves.
#[derive(Debug, PartialEq, Eq)]
pub enum Redraw {
    None,
    /// Paint again: the hover or the highlight changed.
    Paint,
    /// Lay out again, then paint: a drag moved the volume slider, and its
    /// thumb and its reading are placed at layout.
    Layout,
}

pub enum Status {
    Error(String),
    Info(String),
}

/// Settings sent to the app to save.
struct Sent {
    at: Instant,
    settings: Config,
    /// They restart capture (and so clear the replay buffer).
    restart: bool,
}

pub struct Panel {
    pub model: Model,
    pub tab: Tab,
    /// Client size in DIPs.
    pub size: (f32, f32),
    pub items: Vec<Item>,
    pub hover: Option<Id>,
    pub pressed: Option<Id>,
    pub focus: Option<Id>,
    /// Draw the focus ring only after keyboard navigation, as Windows does.
    pub focus_visible: bool,
    pub(super) pointer: Option<(f32, f32)>,
    /// Per-tab scroll offset, and the maximum computed by the last layout.
    pub scroll: [f32; 2],
    pub scroll_max: [f32; 2],
    pub confirm_delete: Option<(PathBuf, Instant)>,
    /// Edited settings; None while they match the model.
    pub draft: Option<Config>,
    /// Where the draft's quality level came from: the settings it was
    /// made from, or the option picked since. A codec change moves
    /// the level from here (`QualitySource`). Cleared with the draft.
    pub quality_source: Option<QualitySource>,
    /// The hotkey field listening for a combination.
    pub capture: Option<HotkeyField>,
    /// Whether the app was last told to suspend its global hotkeys, so
    /// every `SuspendHotkeys(true)` gets exactly one `false`.
    hotkeys_suspended: bool,
    /// Shown under the hotkey rows: a rejected or conflicting combination.
    pub hotkey_error: Option<String>,
    /// Text typed into the custom replay length field, while editing.
    pub length_edit: Option<String>,
    pub length_error: Option<String>,
    /// Shown in the footer: the last save's result.
    pub status: Option<Status>,
    /// When the shown status was set; "Saved" goes away after a while.
    status_at: Option<Instant>,
    /// When the pending change saves (`AUTOSAVE_DELAY` after the last).
    save_at: Option<Instant>,
    /// The last settings sent and when, until the app reports them back.
    sent: Option<Sent>,
    /// Until then, a click on "Update to X.Y.Z" does nothing (see
    /// `INSTALL_ARM_DELAY`).
    install_armed_at: Option<Instant>,
    /// A "Start with Windows" value sent to the app and when, shown until
    /// the model agrees (see `AUTOSTART_WAIT`).
    autostart_sent: Option<(bool, Instant)>,
    /// The open dropdown, if any.
    pub dropdown: Option<Dropdown>,
    /// Rows the open dropdown shows at once; set by layout.
    pub dropdown_rows: usize,
    /// When an update check last finished while the panel was open. "Up
    /// to date" shows for a few seconds after it, then goes away.
    check_finished: Option<Instant>,
    /// The feedback form behind the bug button. Its draft and sends are
    /// the app's (`Model::feedback`), so they outlive the overlay.
    pub feedback: FeedbackForm,
    /// While the volume slider's thumb is dragged: where on the thumb it
    /// was taken, from its centre, so it doesn't jump under the pointer.
    pub volume_grab: Option<f32>,
    /// The key whose press last moved the volume slider. Letting that key
    /// go is what plays the new level, so a key some other control took
    /// is never heard here.
    volume_stepped: Option<u16>,
    /// Expands `%VARIABLES%` in the clips folder, for showing it.
    pub(super) expand: fn(&str) -> String,
}

impl Panel {
    pub fn new(model: Model, size: (f32, f32), system: System) -> Self {
        let feedback = FeedbackForm::new(&model.feedback, system.read_system);
        Self {
            autostart_sent: None,
            model,
            tab: Tab::Clips,
            size,
            items: Vec::new(),
            hover: None,
            pressed: None,
            focus: None,
            focus_visible: false,
            pointer: None,
            scroll: [0.0; 2],
            scroll_max: [0.0; 2],
            confirm_delete: None,
            draft: None,
            quality_source: None,
            capture: None,
            hotkeys_suspended: false,
            hotkey_error: None,
            length_edit: None,
            length_error: None,
            status: None,
            dropdown: None,
            dropdown_rows: usize::MAX,
            check_finished: None,
            status_at: None,
            save_at: None,
            sent: None,
            install_armed_at: None,
            feedback,
            volume_grab: None,
            volume_stepped: None,
            expand: system.expand,
        }
    }

    /// The settings shown on the Settings tab: the draft if any.
    pub fn settings(&self) -> &Config {
        self.draft.as_ref().unwrap_or(&self.model.settings)
    }

    /// The codec the clip size estimates are for: the one set on the
    /// Settings tab, unless capture runs with another in its place (a GPU
    /// without AV1 encodes H.264), whose sizes those clips then have.
    pub fn estimate_codec(&self) -> VideoCodec {
        let set = self.settings().codec().unwrap_or(VideoCodec::Av1);
        match self.model.codec_fallback {
            Some((asked, running)) if asked == set => running,
            _ => set,
        }
    }

    /// The choices a device picker lists: "Windows default" first, then
    /// every active device, plus the chosen one if it is missing.
    pub fn device_options(&self, kind: DeviceKind) -> Vec<DeviceOption> {
        let devices = match kind {
            DeviceKind::Mic => &self.model.audio_devices.inputs,
            DeviceKind::System => &self.model.audio_devices.outputs,
        };
        let default = devices.iter().find(|d| d.is_default);
        let mut out = vec![DeviceOption {
            id: String::new(),
            name: String::new(),
            label: match default {
                Some(d) => format!("Windows default ({})", d.name),
                None => "Windows default".into(),
            },
        }];
        out.extend(devices.iter().map(|d| DeviceOption { id: d.id.clone(), name: d.name.clone(), label: d.name.clone() }));
        let (id, name) = kind.get(self.settings());
        if !id.is_empty() && !devices.iter().any(|d| d.id == id) {
            let shown = if name.is_empty() { "Chosen device" } else { name };
            out.push(DeviceOption {
                id: id.to_string(),
                name: name.to_string(),
                label: format!("{shown} (not connected)"),
            });
        }
        out
    }

    /// The row of `device_options` that holds the current choice.
    pub fn device_selected(&self, kind: DeviceKind, options: &[DeviceOption]) -> usize {
        let (id, _) = kind.get(self.settings());
        options.iter().position(|o| o.id == id).unwrap_or(0)
    }

    /// The frame rates offered: the usual ones, plus a rate set by hand in
    /// the settings file, at the end.
    pub fn fps_choices(&self) -> Vec<u32> {
        let mut choices = FPS_CHOICES.to_vec();
        let fps = self.settings().video.fps;
        if !choices.contains(&fps) {
            choices.push(fps);
        }
        choices
    }

    /// The maximum bitrates offered: Auto (None), then `MAX_CHOICES`, with
    /// a fixed value set by hand in the settings file (or kept from an
    /// older version) in its place in number order while it is the
    /// current one, so the current value is always in the list.
    pub fn max_choices(&self) -> Vec<Option<u32>> {
        let mut fixed = MAX_CHOICES.to_vec();
        if let Some(mbps) = self.settings().video.max_mbps
            && !fixed.contains(&mbps)
        {
            fixed.push(mbps);
            fixed.sort_unstable();
        }
        std::iter::once(None).chain(fixed.into_iter().map(Some)).collect()
    }

    /// A maximum bitrate choice in two runs: the main text, then Auto's
    /// number when there is one: "Auto" "(300 Mbps)", "Auto" alone while
    /// the capture size isn't known, or "200 Mbps". Auto's number follows
    /// the draft's frame rate. The list shows the two runs as one.
    fn max_reading(&self, choice: Option<u32>) -> (String, Option<String>) {
        match choice {
            Some(mbps) => (format!("{mbps} Mbps"), None),
            None => ("Auto".into(), self.settings().auto_mbps(self.model.capture_size).map(|mbps| format!("({mbps} Mbps)"))),
        }
    }

    /// What the maximum bitrate's button reads: the current choice after
    /// "Max: ", its number in secondary text (`max_reading`).
    pub fn max_button(&self) -> (String, Option<String>) {
        let (label, number) = self.max_reading(self.settings().video.max_mbps);
        (format!("Max: {label}"), number)
    }

    /// Whether "Start with Windows" is shown on: the value last sent to the
    /// app until the model agrees (see `AUTOSTART_WAIT`), else the model's.
    pub fn autostart(&self) -> bool {
        self.autostart_sent.map_or(self.model.autostart, |(on, _)| on)
    }

    /// An update is known and can be installed now: none is being checked
    /// for or downloaded, and no recording is running (Reverie never
    /// updates during one).
    fn can_install(model: &Model) -> bool {
        model.update.available.is_some() && !model.update.busy() && model.recording.is_none()
    }

    fn updates_row(model: &Model) -> UpdatesRow<'_> {
        match &model.update.available {
            Some(release) if model.update.install_error.is_none() => UpdatesRow::Install(release),
            _ => UpdatesRow::Check,
        }
    }

    /// Whether a click installs now: on the header button, and on the
    /// menu's updates row.
    fn installs_now(model: &Model) -> (bool, bool) {
        let header = Self::can_install(model);
        (header, header && matches!(Self::updates_row(model), UpdatesRow::Install(_)))
    }

    /// Why "Update to X.Y.Z" can't be clicked right now, if it can't: the
    /// check or download under way, or a recording.
    pub fn install_blocked(&self) -> Option<String> {
        let update = &self.model.update;
        if update.busy() {
            return update.status_line().map(|(s, _)| s);
        }
        self.model.recording.is_some().then(|| "stop recording first".to_string())
    }

    /// Sends the install, unless it can't happen now or "Update to X.Y.Z"
    /// only just appeared.
    fn install(&mut self, out: &mut Vec<Effect>) {
        let armed = self.install_armed_at.is_none_or(|at| Instant::now() >= at);
        if Self::can_install(&self.model) && armed {
            out.push(Effect::Send(Action::InstallUpdate));
        }
    }

    /// The update check's status worth showing: work in progress, an
    /// update, or an error. "Up to date" (the only quiet status that isn't
    /// work in progress) shows only briefly.
    pub fn update_status(&self) -> Option<(String, Tone)> {
        let update = &self.model.update;
        update.status_line().filter(|(_, tone)| *tone != Tone::Normal || update.busy() || self.show_up_to_date())
    }

    fn menu_choice(&self, item: MenuItem) -> Choice {
        match item {
            MenuItem::Autostart => Choice {
                detail: Some("replay on from sign-in".into()),
                checkbox: Some(self.autostart()),
                divider_after: true,
                ..Choice::new("Start with Windows")
            },
            MenuItem::ChangeFolder => {
                let folder = super::view::short_folder(&(self.expand)(&self.settings().output.folder));
                Choice { detail: Some(folder), ..Choice::new("Change clips folder\u{2026}") }
            }
            MenuItem::Updates => match Self::updates_row(&self.model) {
                // In place of "Check for updates".
                UpdatesRow::Install(release) => Choice {
                    detail: Some(self.install_blocked().unwrap_or_else(|| "restarts Reverie".into())),
                    enabled: Self::can_install(&self.model),
                    ..Choice::new(format!("Update to {}", release.version))
                },
                // The status says why after a failed install.
                UpdatesRow::Check => Choice {
                    detail: Some(match self.update_status() {
                        Some((s, _)) => s,
                        None => format!("Reverie {}", crate::update::CURRENT_VERSION),
                    }),
                    enabled: !self.model.update.busy(),
                    ..Choice::new("Check for updates")
                },
            },
        }
    }

    /// The rows of a dropdown's list.
    pub fn choices(&self, select: Select) -> Vec<Choice> {
        match select {
            Select::Menu => MenuItem::ALL.into_iter().map(|i| self.menu_choice(i)).collect(),
            Select::Quality => QUALITY_CHOICES
                .iter()
                .map(|&(option, label)| {
                    let detail = format::quality_choice_detail(self.settings(), self.model.capture_size, self.estimate_codec(), option);
                    Choice { detail: Some(detail), ..Choice::new(label) }
                })
                .collect(),
            Select::MaxBitrate => self.max_choices().into_iter().map(|m| Choice::new(one_line(self.max_reading(m)))).collect(),
            Select::Fps => self.fps_choices().into_iter().map(|f| Choice::new(format!("{f} fps"))).collect(),
            Select::Codec => CODEC_CHOICES.iter().map(Choice::detailed).collect(),
            Select::Storage => STORAGE_CHOICES.iter().map(Choice::detailed).collect(),
            Select::ClipAudio | Select::RecordingAudio => TRACK_CHOICES.iter().map(Choice::detailed).collect(),
            Select::Notice => NOTICE_CHOICES.iter().map(Choice::detailed).collect(),
            Select::OverlayMonitor => OVERLAY_MONITOR_CHOICES.iter().map(Choice::detailed).collect(),
            Select::Device(kind) => self.device_options(kind).into_iter().map(|o| Choice::new(o.label)).collect(),
        }
    }

    /// The row of `choices` that holds the current value, if one does.
    pub fn chosen(&self, select: Select) -> Option<usize> {
        let cfg = self.settings();
        let layout = |l: Result<TrackLayout>, default| {
            let l = l.unwrap_or(default);
            TRACK_CHOICES.iter().position(|c| c.0 == l)
        };
        match select {
            // Nothing is chosen: "Start with Windows" is a checkbox.
            Select::Menu => None,
            Select::Quality => {
                let option = cfg.quality_option()?;
                QUALITY_CHOICES.iter().position(|c| c.0 == option)
            }
            Select::MaxBitrate => self.max_choices().iter().position(|&m| m == cfg.video.max_mbps),
            Select::Fps => self.fps_choices().iter().position(|&f| f == cfg.video.fps),
            Select::Codec => {
                let codec = cfg.codec().unwrap_or(VideoCodec::Av1);
                CODEC_CHOICES.iter().position(|c| c.0 == codec)
            }
            Select::Storage => {
                let storage = cfg.storage().unwrap_or(ReplayStorage::Disk);
                STORAGE_CHOICES.iter().position(|c| c.0 == storage)
            }
            Select::ClipAudio => layout(cfg.clip_layout(), TrackLayout::CLIP_DEFAULT),
            Select::RecordingAudio => layout(cfg.recording_layout(), TrackLayout::RECORDING_DEFAULT),
            Select::Notice => {
                let corner = cfg.notice_corner().unwrap_or(NoticeCorner::DEFAULT);
                NOTICE_CHOICES.iter().position(|c| c.0 == corner)
            }
            Select::OverlayMonitor => {
                let monitor = cfg.overlay_monitor().unwrap_or(OverlayMonitor::DEFAULT);
                OVERLAY_MONITOR_CHOICES.iter().position(|c| c.0 == monitor)
            }
            Select::Device(kind) => Some(self.device_selected(kind, &self.device_options(kind))),
        }
    }

    /// What a dropdown's button reads.
    pub fn select_label(&self, select: Select) -> String {
        if select == Select::Quality && self.chosen(select).is_none() {
            return CUSTOM_QUALITY.into();
        }
        let i = self.chosen(select).unwrap_or(0);
        self.choices(select).into_iter().nth(i).map(|c| c.label).unwrap_or_default()
    }

    /// Whether "Up to date" (the one quiet update status) should still
    /// show: only for a few seconds after a check finished.
    pub fn show_up_to_date(&self) -> bool {
        self.check_finished.is_some_and(|at| at.elapsed() < UP_TO_DATE_FOR)
    }

    fn open_dropdown(&mut self, select: Select) {
        self.open_dropdown_at(select, self.chosen(select).unwrap_or(0));
    }

    fn open_dropdown_at(&mut self, select: Select, highlight: usize) {
        self.dropdown = Some(Dropdown { select, highlight, first: 0 });
        self.focus = Some(Id::Select(select));
        self.scroll_dropdown_to_highlight();
    }

    fn close_dropdown(&mut self) {
        if let Some(d) = self.dropdown.take() {
            self.focus = Some(Id::Select(d.select));
        }
    }

    /// Keep the highlighted row inside the visible rows.
    fn scroll_dropdown_to_highlight(&mut self) {
        let rows = self.dropdown_rows.max(1);
        if let Some(d) = &mut self.dropdown {
            if d.highlight < d.first {
                d.first = d.highlight;
            } else if d.highlight >= d.first + rows {
                d.first = d.highlight + 1 - rows;
            }
        }
    }

    /// Pick row `index` of a dropdown's list and close it (the settings
    /// menu's checkbox and updates row leave it open, so the change shows).
    /// A disabled row does nothing.
    fn choose(&mut self, select: Select, index: usize, out: &mut Vec<Effect>) {
        if self.choices(select).get(index).is_some_and(|c| !c.enabled) {
            return;
        }
        if select == Select::Menu {
            match MenuItem::ALL.get(index) {
                Some(MenuItem::Autostart) => {
                    // Shown at once (see `autostart`), so a quick second
                    // click sends the opposite value.
                    let on = !self.autostart();
                    self.autostart_sent = Some((on, Instant::now()));
                    out.push(Effect::Send(Action::SetAutostart(on)));
                }
                Some(MenuItem::ChangeFolder) => {
                    self.close_dropdown();
                    out.push(Effect::PickFolder);
                }
                Some(MenuItem::Updates) => match Self::updates_row(&self.model) {
                    UpdatesRow::Install(_) => self.install(out),
                    UpdatesRow::Check => out.push(Effect::Send(Action::CheckForUpdates)),
                },
                None => {}
            }
            return;
        }
        self.close_dropdown();
        match select {
            Select::Menu => {}
            Select::Quality => {
                if let Some(&(option, ..)) = QUALITY_CHOICES.get(index) {
                    let codec = self.settings().codec().unwrap_or(VideoCodec::Av1);
                    self.edit(|c| {
                        c.video.rate_control = RateControl::QUALITY.into();
                        c.video.quality = Some(option.level(codec));
                    });
                    let level = Some(option.level(codec));
                    self.quality_source = Some(QualitySource { codec: Some(codec), level, option: Some(option) });
                }
            }
            Select::MaxBitrate => {
                if let Some(&max) = self.max_choices().get(index) {
                    self.edit(|c| c.video.max_mbps = max);
                }
            }
            Select::Fps => {
                if let Some(fps) = self.fps_choices().get(index).copied() {
                    self.edit(|c| c.video.fps = fps);
                }
            }
            Select::Codec => {
                if let Some(&(codec, ..)) = CODEC_CHOICES.get(index) {
                    // A quality level set for one codec's scale moves to the
                    // other's, so it stays valid (and about as fine). Always
                    // from where the draft's level came from, so going back
                    // to that codec restores the level exactly. A Normal,
                    // High, Ultra or Insane stays the same option (unset, the
                    // default, stays unset); a Custom level stays Custom,
                    // even where it lands on another codec's High (HEVC 15
                    // is H.264's).
                    let source = self.quality_source.unwrap_or_else(|| QualitySource::of(&self.model.settings));
                    let quality = match source {
                        QualitySource { option: Some(option), level, .. } => level.map(|_| option.level(codec)),
                        // Back to its own codec exactly, even a level past the
                        // scale that flat mode leaves unused.
                        QualitySource { codec: Some(from), level: Some(level), .. } if from == codec => Some(level),
                        QualitySource { codec: Some(from), level: Some(level), .. } => Some(from.rescale_quality(level, codec)),
                        QualitySource { .. } => self.settings().video.quality,
                    };
                    let saved = &self.model.settings;
                    // The saved codec keeps its spelling ("avc" stays "avc").
                    let name = match saved.codec() {
                        Ok(from) if from == codec => saved.video.codec.clone(),
                        _ => codec.config_name().into(),
                    };
                    self.edit(|c| {
                        c.video.quality = quality;
                        c.video.codec = name;
                    });
                }
            }
            Select::Storage => {
                if let Some(&(storage, ..)) = STORAGE_CHOICES.get(index) {
                    self.edit(|c| c.replay.storage = storage.as_str().into());
                }
            }
            Select::ClipAudio | Select::RecordingAudio => {
                if let Some(&(layout, ..)) = TRACK_CHOICES.get(index) {
                    let value = layout.as_str().to_string();
                    self.edit(|c| match select {
                        Select::ClipAudio => c.audio.clip_tracks = value,
                        _ => c.audio.recording_tracks = value,
                    });
                }
            }
            Select::Notice => {
                if let Some(&(corner, ..)) = NOTICE_CHOICES.get(index) {
                    self.edit(|c| c.notice.corner = corner.as_str().into());
                }
            }
            Select::OverlayMonitor => {
                if let Some(&(monitor, ..)) = OVERLAY_MONITOR_CHOICES.get(index) {
                    self.edit(|c| c.overlay.monitor = monitor.as_str().into());
                }
            }
            Select::Device(kind) => {
                if let Some(o) = self.device_options(kind).into_iter().nth(index) {
                    let (id, _) = kind.get(self.settings());
                    if o.id != id {
                        self.edit(|c| kind.set(c, o.id, o.name));
                    }
                }
            }
        }
    }

    /// Keys while a dropdown is open: it takes them all, so Esc closes
    /// the list rather than the panel.
    fn dropdown_key(&mut self, d: Dropdown, vk: u16, mods: Mods, out: &mut Vec<Effect>) {
        let count = self.choices(d.select).len();
        let last = count.saturating_sub(1);
        let page = self.dropdown_rows.clamp(1, count.max(1));
        let highlight = match vk {
            VK_ESCAPE => return self.close_dropdown(),
            VK_RETURN | VK_SPACE => return self.choose(d.select, d.highlight, out),
            VK_TAB => {
                self.close_dropdown();
                return self.move_focus(!mods.shift);
            }
            VK_UP if mods.alt => return self.close_dropdown(),
            VK_UP => d.highlight.saturating_sub(1),
            VK_DOWN => (d.highlight + 1).min(last),
            VK_HOME => 0,
            VK_END => last,
            // Page Up / Page Down.
            0x21 => d.highlight.saturating_sub(page),
            0x22 => (d.highlight + page).min(last),
            _ => return,
        };
        if let Some(open) = &mut self.dropdown {
            open.highlight = highlight;
        }
        self.focus_visible = true;
        self.scroll_dropdown_to_highlight();
    }

    /// The settings differ from what the app will have once a save in
    /// flight lands, not just from the model: a change back to the model's
    /// settings after a save was sent still has to be sent, or the app
    /// ends on the one sent.
    pub fn dirty(&self) -> bool {
        let applied = self.sent.as_ref().map_or(&self.model.settings, |s| &s.settings);
        self.settings() != applied
    }

    /// A change is waiting to be saved.
    pub fn save_pending(&self) -> bool {
        self.save_at.is_some()
    }

    /// Settings were sent and the app hasn't reported them back yet.
    pub fn saving(&self) -> bool {
        self.sent.is_some()
    }

    pub fn set_model(&mut self, model: Model) {
        if self.model.update.checking && !model.update.checking {
            self.check_finished = Some(Instant::now());
        }
        if self.autostart_sent.is_some_and(|(on, at)| model.autostart == on || at.elapsed() >= AUTOSTART_WAIT) {
            self.autostart_sent = None;
        }
        // Armed again whenever the header button or the menu row becomes an
        // install that can happen now, however briefly the model passed
        // through a check.
        let (header_was, row_was) = Self::installs_now(&self.model);
        let (header, row) = Self::installs_now(&model);
        if (header && !header_was) || (row && !row_was) {
            self.install_armed_at = Some(Instant::now() + INSTALL_ARM_DELAY);
        }
        self.model = model;
        // The device list can change while a picker is open.
        if let Some(d) = self.dropdown {
            let count = self.choices(d.select).len();
            if let Some(open) = &mut self.dropdown {
                open.highlight = d.highlight.min(count.saturating_sub(1));
                open.first = d.first.min(open.highlight);
            }
        }
        // The app saves the settings and reports them back: only then do
        // they count as saved, and the draft has done its job.
        // A change made since then is still to be saved, and says so itself.
        if let Some(sent) = self.sent.take_if(|s| s.settings == self.model.settings)
            && self.draft.as_ref().is_none_or(|d| *d == self.model.settings)
        {
            let note = if self.model.settings_pending {
                "Saved. Applies when the recording stops."
            } else if sent.restart {
                "Saved. The replay buffer restarted."
            } else {
                "Saved."
            };
            self.set_status(Status::Info(note.into()));
        }
        if self.draft.as_ref() == Some(&self.model.settings) {
            self.draft = None;
            self.quality_source = None;
        }
        if let Some((path, _)) = &self.confirm_delete
            && !self.model.clips.iter().any(|c| &c.path == path)
        {
            self.confirm_delete = None;
        }
    }

    /// Time-based state, including the autosave. Called from the refresh
    /// timer.
    pub fn tick(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        let now = Instant::now();
        if let Some((_, at)) = &self.confirm_delete
            && at.elapsed() >= CONFIRM_WINDOW
        {
            self.confirm_delete = None;
        }
        if matches!(self.status, Some(Status::Info(_))) && self.status_at.is_some_and(|at| at.elapsed() >= SAVED_FOR) {
            self.status = None;
        }
        if self.save_at.is_some_and(|at| now >= at) && !self.save_held() {
            self.save(&mut out);
        }
        // Never reported back: the app couldn't save them (its notice says
        // why). The draft goes too, unless it has changed since.
        if let Some(sent) = self.sent.take_if(|s| s.at.elapsed() >= SAVE_TIMEOUT) {
            if self.draft.as_ref() == Some(&sent.settings) {
                self.draft = None;
                self.quality_source = None;
            }
            self.set_status(Status::Error("Couldn't save the settings; see the notice above.".into()));
        }
        self.feedback_tick(&mut out);
        out
    }

    /// Not while something is half-done: a hotkey field listening, a length
    /// being typed, a list open, the volume slider being dragged. Nor while
    /// the feedback form is open: saving registers the global hotkeys again,
    /// which the form keeps suspended. Those save once finished.
    pub(super) fn save_held(&self) -> bool {
        self.capture.is_some()
            || self.length_edit.is_some()
            || self.dropdown.is_some()
            || self.volume_grab.is_some()
            || self.feedback.open
    }

    /// Saves a pending change now, unless something holds it (`save_held`).
    pub(super) fn save_now(&mut self, out: &mut Vec<Effect>) {
        if self.save_at.is_some() && !self.save_held() {
            self.save(out);
        }
    }

    /// The overlay is closing: save what's pending (a length still being
    /// typed is kept only if it's valid), then release the global hotkeys if
    /// a field or the feedback form still holds them, so the app registers
    /// them once.
    pub fn on_close(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        self.keep_feedback(&mut out);
        self.dropdown = None;
        self.commit_length(false);
        if self.save_at.is_some() {
            self.save(&mut out);
        }
        self.set_capture(None, &mut out);
        out
    }

    fn set_status(&mut self, status: Status) {
        self.status = Some(status);
        self.status_at = Some(Instant::now());
    }

    pub fn set_output_folder(&mut self, folder: String) {
        self.edit(|c| c.output.folder = folder);
    }

    /// Lines of `Model::notice`. The app joins several notices with `\n`.
    pub fn notice_lines(&self) -> Vec<&str> {
        self.model.notice.as_deref().map(|n| n.lines().map(str::trim).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
    }

    /// Notice lines about hotkeys, repeated under the hotkey rows so the
    /// problem is visible where it is fixed.
    pub fn hotkey_notices(&self) -> Vec<&str> {
        let keys: Vec<&str> = HotkeyField::ALL.iter().map(|f| f.get(&self.model.settings)).collect();
        self.notice_lines()
            .into_iter()
            .filter(|l| {
                let lower = l.to_ascii_lowercase();
                lower.contains("hotkey") || lower.contains("already used") || keys.iter().any(|k| l.contains(k))
            })
            .collect()
    }

    pub fn relayout(&mut self, text: &impl TextMetrics) {
        self.prepare_feedback(text);
        let (mut items, scroll_max, rows) = self.build(text);
        // The open picker's visible rows depend on where its button is; if
        // the highlight ended up outside them, scroll the list and lay out
        // again.
        let rows = rows.unwrap_or(usize::MAX);
        if rows != self.dropdown_rows {
            self.dropdown_rows = rows;
            let before = self.dropdown;
            self.scroll_dropdown_to_highlight();
            if self.dropdown != before {
                items = self.build(text).0;
            }
        }
        self.items = items;
        let t = self.tab.index();
        self.scroll_max[t] = scroll_max;
        let wanted = self.scroll[t];
        self.scroll[t] = wanted.clamp(0.0, scroll_max);
        // A scroll past the end (such as "show the Updates section", which
        // asks for the very bottom) was laid out unclamped: lay out again.
        if self.scroll[t] != wanted {
            self.items = self.build(text).0;
        }
        // Drop focus that points at something no longer on screen, such as
        // a card whose clip was deleted.
        if self.focus.is_some_and(|f| !self.is_present(f)) {
            self.focus = None;
        }
        self.hover = self.pointer.and_then(|(x, y)| self.hit(x, y));
    }

    fn is_present(&self, id: Id) -> bool {
        self.items.iter().any(|i| i.id == Some(id) && i.enabled)
    }

    /// The topmost enabled item under the point.
    pub fn hit(&self, x: f32, y: f32) -> Option<Id> {
        let id = self
            .items
            .iter()
            .rev()
            .filter(|i| i.enabled && i.rect.contains(x, y) && i.clip.is_none_or(|c| c.contains(x, y)))
            .find_map(|i| i.id);
        // So is the feedback form, with its button.
        if self.feedback.open {
            return id.filter(|i| matches!(i, Id::Form(_) | Id::Feedback));
        }
        // An open dropdown is modal: only its rows and its own button
        // respond.
        match (self.dropdown, id) {
            (None, id) => id,
            (Some(d), Some(Id::Choice(s, i))) if s == d.select => Some(Id::Choice(s, i)),
            (Some(d), Some(Id::Select(s))) if s == d.select => Some(Id::Select(s)),
            (Some(_), _) => None,
        }
    }

    /// The point is on an open list's or the feedback form's surface.
    pub(super) fn on_popover(&self, x: f32, y: f32) -> bool {
        self.items.iter().any(|i| matches!(i.kind, Kind::Popover { .. }) && i.rect.contains(x, y))
    }

    /// The pointer moved; what the window has to draw again.
    pub fn mouse_move(&mut self, x: f32, y: f32) -> Redraw {
        self.pointer = Some((x, y));
        if self.feedback.open && self.form_mouse_move(x, y) {
            return Redraw::Paint;
        }
        if self.volume_grab.is_some() {
            let hover = self.hit(x, y);
            let moved = hover != self.hover;
            self.hover = hover;
            return if self.drag_volume(x) {
                Redraw::Layout
            } else if moved {
                Redraw::Paint
            } else {
                Redraw::None
            };
        }
        let hover = self.hit(x, y);
        let changed = hover != self.hover;
        self.hover = hover;
        // The pointer drives the picker's highlight, as in a menu.
        if let (Some(Id::Choice(_, i)), Some(d)) = (hover, &mut self.dropdown)
            && d.highlight != i
        {
            d.highlight = i;
            return Redraw::Paint;
        }
        if changed { Redraw::Paint } else { Redraw::None }
    }

    pub fn mouse_leave(&mut self) {
        self.pointer = None;
        self.hover = None;
        self.pressed = None;
    }

    pub fn mouse_down(&mut self, x: f32, y: f32) -> Vec<Effect> {
        let mut out = Vec::new();
        self.pointer = Some((x, y));
        // A drag still held at a press lost its release: it ends where it
        // is, silently, and the press is taken for what it is on.
        self.volume_grab = None;
        let id = self.hit(x, y);
        if self.feedback.open {
            return self.form_mouse_down(x, y, id);
        }
        // A click outside an open picker only closes it; one on the list's
        // padding does nothing.
        if self.dropdown.is_some() && id.is_none() {
            if self.on_popover(x, y) {
                self.pressed = None;
                return out;
            }
            self.close_dropdown();
            self.pressed = None;
            self.focus_visible = false;
            return out;
        }
        self.pressed = id;
        // Rows of the list don't take focus; the picker's button keeps it.
        if !matches!(id, Some(Id::Choice(..))) {
            self.focus = id;
        }
        self.focus_visible = false;
        // On the thumb, the drag takes it where it was grabbed; elsewhere on
        // the track, the thumb jumps to the pointer first.
        if id == Some(Id::Volume)
            && let Some(r) = self.rect_of(Id::Volume)
        {
            let mut grab = x - slider_x(r, self.settings().notice.volume);
            if grab.abs() > super::view::SLIDER_THUMB / 2.0 {
                self.set_volume(slider_value(r, x));
                grab = 0.0;
            }
            self.volume_grab = Some(grab);
        }
        // A click anywhere else ends hotkey capture and commits the length
        // being typed, like leaving a text box.
        if let Some(field) = self.capture
            && id != Some(Id::Hotkey(field))
        {
            self.set_capture(None, &mut out);
        }
        // Invalid text stays in the field with its error, so it can be fixed.
        if self.length_edit.is_some() && id != Some(Id::LengthField) {
            self.commit_length(true);
        }
        out
    }

    pub fn mouse_up(&mut self, x: f32, y: f32) -> Vec<Effect> {
        self.feedback.text.end_drag();
        if self.volume_grab.is_some() {
            self.drag_volume(x);
            return self.end_volume_drag();
        }
        let id = self.hit(x, y);
        let pressed = self.pressed.take();
        match id {
            Some(id) if pressed == Some(id) => self.activate(id),
            _ => Vec::new(),
        }
    }

    /// `notches` is positive when the wheel turns away from the user.
    pub fn wheel(&mut self, notches: f32) {
        // With the form open the wheel scrolls what it is over: the body,
        // or the text box. Nothing behind the form moves.
        if self.feedback.open {
            if !self.form_wheel(notches, WHEEL_STEP) && self.over_form(Part::Text) {
                self.feedback.text.wheel(notches);
            }
            return;
        }
        // While a picker is open the wheel scrolls its list, a row a notch.
        if let Some(d) = self.dropdown {
            let count = self.choices(d.select).len();
            let max_first = count.saturating_sub(self.dropdown_rows.max(1));
            let rows = (notches.abs().round() as usize).max(1);
            let first = if notches > 0.0 { d.first.saturating_sub(rows) } else { (d.first + rows).min(max_first) };
            self.dropdown = Some(Dropdown { first, ..d });
            return;
        }
        let t = self.tab.index();
        self.scroll[t] = (self.scroll[t] - notches * WHEEL_STEP).clamp(0.0, self.scroll_max[t]);
    }

    /// Returns None when the key isn't used, so `ui.rs` can pass it on.
    pub fn key_down(&mut self, vk: u16, mods: Mods) -> Option<Vec<Effect>> {
        if self.feedback.open {
            return Some(self.form_key(vk, mods, false));
        }
        let mut out = self.panel_key(vk, mods);
        if self.feedback.open {
            // This press opened the form: its character and its repeats
            // aren't typed into it.
            self.feedback.opening_key = Some(vk);
        }
        // A key that takes the focus off the volume slider (Tab, a list or
        // the feedback form opening) ends a drag of it there, so the volume
        // never changes behind them.
        if let Some(out) = &mut out
            && self.focus != Some(Id::Volume)
        {
            out.extend(self.end_volume_drag());
        }
        out
    }

    /// A key going down with the feedback form closed.
    fn panel_key(&mut self, vk: u16, mods: Mods) -> Option<Vec<Effect>> {
        let mut out = Vec::new();
        if let Some(field) = self.capture {
            // While listening, every key belongs to the capture: Esc
            // cancels it rather than closing the panel.
            match vk {
                VK_ESCAPE => self.set_capture(None, &mut out),
                // Print Screen only reports key-up; see `key_up`.
                VK_SNAPSHOT => {}
                _ if format::is_modifier(vk) => {}
                _ => self.finish_capture(field, mods, vk, &mut out),
            }
            return Some(out);
        }
        if let Some(d) = self.dropdown {
            self.dropdown_key(d, vk, mods, &mut out);
            return Some(out);
        }
        if self.length_edit.is_some() {
            match vk {
                VK_ESCAPE => {
                    self.length_edit = None;
                    self.length_error = None;
                }
                VK_RETURN => self.commit_length(true),
                VK_TAB => {
                    self.commit_length(false);
                    self.move_focus(!mods.shift);
                }
                VK_BACK => {
                    if let Some(t) = &mut self.length_edit {
                        t.pop();
                    }
                }
                // Typed characters arrive as WM_CHAR; see `char_input`.
                _ => {}
            }
            return Some(out);
        }
        match vk {
            VK_ESCAPE => out.push(Effect::Close),
            VK_F4 if mods.alt => out.push(Effect::Close),
            VK_TAB if mods.ctrl => {
                let next = if self.tab == Tab::Clips { Tab::Settings } else { Tab::Clips };
                self.switch_tab(next, &mut out);
            }
            VK_TAB => self.move_focus(!mods.shift),
            // Down (or Alt+Down) on a focused dropdown opens it, like a
            // Windows combo box.
            VK_DOWN | VK_UP if matches!(self.focus, Some(Id::Select(_))) => {
                if let Some(Id::Select(select)) = self.focus {
                    self.focus_visible = true;
                    self.open_dropdown(select);
                }
            }
            // From the keyboard, the header's update button opens the
            // menu on the updates row rather than installing: an install
            // restarts Reverie, so a stray key must not start one.
            VK_RETURN | VK_SPACE if self.focus == Some(Id::UpdateButton) => {
                self.focus_visible = true;
                self.open_dropdown_at(Select::Menu, MenuItem::Updates.index());
            }
            VK_RETURN | VK_SPACE => {
                if let Some(id) = self.focus {
                    out = self.activate(id);
                }
            }
            // Heard when the key is let go (`key_up`); held, it steps
            // silently until then.
            _ if self.volume_key(vk) => self.step_volume(vk),
            _ => return None,
        }
        Some(out)
    }

    /// The key moves the focused volume slider: Left and Right by
    /// `VOLUME_STEP`, Home and End to either end.
    fn volume_key(&self, vk: u16) -> bool {
        matches!(vk, VK_LEFT | VK_RIGHT | VK_HOME | VK_END)
            && self.focus == Some(Id::Volume)
            && !self.feedback.open
            && self.is_present(Id::Volume)
    }

    /// Moves the volume for a `volume_key`. The keyboard takes over from a
    /// drag in progress, silently: the button let go afterwards must not
    /// put the volume back under the pointer.
    fn step_volume(&mut self, vk: u16) {
        self.volume_stepped = Some(vk);
        if self.volume_grab.take().is_some() {
            self.pressed = None;
        }
        self.focus_visible = true;
        let v = self.settings().notice.volume;
        let next = match vk {
            VK_LEFT => v.saturating_sub(VOLUME_STEP),
            VK_RIGHT => v.saturating_add(VOLUME_STEP).min(100),
            VK_HOME => 0,
            _ => 100,
        };
        self.set_volume(next);
    }

    /// The volume slider's thumb dragged to `x`, from where it was taken.
    /// True if the volume changed.
    fn drag_volume(&mut self, x: f32) -> bool {
        match (self.volume_grab, self.rect_of(Id::Volume)) {
            (Some(grab), Some(r)) => self.set_volume(slider_value(r, x - grab)),
            _ => false,
        }
    }

    /// Sets the chime volume in the draft. True if it changed.
    fn set_volume(&mut self, volume: u8) -> bool {
        if self.settings().notice.volume == volume {
            return false;
        }
        self.edit(|c| c.notice.volume = volume);
        true
    }

    /// The volume slider's drag ends (the button let go, the mouse capture
    /// lost, or the focus taken by the keyboard): the chime plays once at
    /// the level it ended on.
    pub fn end_volume_drag(&mut self) -> Vec<Effect> {
        if self.volume_grab.take().is_none() {
            return Vec::new();
        }
        self.pressed = None;
        self.preview_chime().into_iter().collect()
    }

    /// The clip-saved chime at the draft's volume, unless the chime is off
    /// (`notice.sound`, or volume 0).
    fn preview_chime(&self) -> Option<Effect> {
        let n = &self.settings().notice;
        (n.sound && n.volume > 0).then_some(Effect::Send(Action::PreviewChime(n.volume)))
    }

    /// The mute button. A chime that can be heard is turned off
    /// (`notice.sound`), keeping its volume. Otherwise it is turned on, at
    /// the default volume if it was at 0, and heard once at its new level.
    fn toggle_mute(&mut self, out: &mut Vec<Effect>) {
        // A volume key still held has been answered here: letting it go
        // back on the slider must not play the chime a second time.
        self.volume_stepped = None;
        let n = &self.settings().notice;
        if n.sound && n.volume > 0 {
            self.edit(|c| c.notice.sound = false);
            return;
        }
        self.edit(|c| {
            c.notice.sound = true;
            if c.notice.volume == 0 {
                c.notice.volume = crate::chime_volume::DEFAULT;
            }
        });
        out.extend(self.preview_chime());
    }

    /// Where an item is on screen, as last laid out.
    fn rect_of(&self, id: Id) -> Option<super::theme::Rect> {
        self.items.iter().find(|i| i.id == Some(id)).map(|i| i.rect)
    }

    /// A key held down, repeating. Enter and Space act once per press: a
    /// held key would otherwise toggle the checkbox over and over, or open
    /// the menu from the header and then install from it.
    pub fn key_repeat(&mut self, vk: u16, mods: Mods) -> Option<Vec<Effect>> {
        if self.feedback.open {
            return Some(self.form_key(vk, mods, true));
        }
        match vk {
            VK_RETURN | VK_SPACE => Some(Vec::new()),
            _ => self.key_down(vk, mods),
        }
    }

    /// Returns effects if the key was used.
    pub fn key_up(&mut self, vk: u16, mods: Mods) -> Option<Vec<Effect>> {
        if self.feedback.opening_key == Some(vk) {
            self.feedback.opening_key = None;
        }
        // The volume a key set is heard once that key is let go, while the
        // focus is still on the slider.
        if self.volume_stepped == Some(vk) {
            self.volume_stepped = None;
            if self.volume_key(vk) {
                return Some(self.preview_chime().into_iter().collect());
            }
        }
        match self.capture {
            Some(field) if vk == VK_SNAPSHOT => {
                let mut out = Vec::new();
                self.finish_capture(field, mods, vk, &mut out);
                Some(out)
            }
            _ => None,
        }
    }

    /// A typed character (WM_CHAR). Returns true if it was used.
    pub fn char_input(&mut self, c: char) -> bool {
        if self.feedback.open {
            self.form_char(c);
            return true;
        }
        let Some(text) = &mut self.length_edit else { return false };
        // A leading space is dropped: Space opens the field from the
        // keyboard, and its WM_CHAR arrives right after.
        let allowed = c.is_ascii_alphanumeric() || c == ':' || (c == ' ' && !text.is_empty());
        if allowed && text.chars().count() < LENGTH_MAX_CHARS {
            text.push(c);
            self.length_error = None;
        }
        true
    }

    pub fn wants_hand_cursor(&self) -> bool {
        self.hover.is_some()
    }

    /// The pointer is over the feedback form's text box.
    pub fn wants_ibeam(&self) -> bool {
        self.hover == Some(Id::Form(Part::Text))
    }

    /// Start or stop listening for a hotkey, telling the app to suspend or
    /// restore its global hotkeys on the transitions only.
    fn set_capture(&mut self, capture: Option<HotkeyField>, out: &mut Vec<Effect>) {
        self.capture = capture;
        self.sync_hotkeys(out);
    }

    /// Suspended while a hotkey field listens or the feedback form is open,
    /// so neither typing nor a captured combination fires a global hotkey.
    pub(super) fn sync_hotkeys(&mut self, out: &mut Vec<Effect>) {
        let want = self.capture.is_some() || self.feedback.open;
        if want != self.hotkeys_suspended {
            self.hotkeys_suspended = want;
            out.push(Effect::Send(Action::SuspendHotkeys(want)));
        }
    }

    fn finish_capture(&mut self, field: HotkeyField, mods: Mods, vk: u16, out: &mut Vec<Effect>) {
        if vk == VK_F4 && mods.alt && !mods.ctrl && !mods.shift && !mods.win {
            self.hotkey_error = Some("Alt+F4 closes windows. Pick another combination.".into());
            return;
        }
        match format::hotkey(mods, vk) {
            Ok(text) if Hotkey::parse(&text).is_ok() => {
                self.set_capture(None, out);
                self.edit(|c| *field.get_mut(c) = text);
                self.hotkey_error = duplicate_hotkeys(self.settings());
            }
            Ok(_) => self.hotkey_error = Some(format::HotkeyError::UnsupportedKey.message().into()),
            // Stay listening so the user can just try again.
            Err(e) => self.hotkey_error = Some(e.message().into()),
        }
    }

    /// Parse the custom length. With `keep_editing`, a bad value leaves the
    /// field open so it can be corrected; otherwise the edit is dropped.
    fn commit_length(&mut self, keep_editing: bool) {
        let Some(text) = self.length_edit.take() else { return };
        if text.trim().is_empty() {
            self.length_error = None;
            return;
        }
        let (min, max) = LENGTH_RANGE;
        match format::parse_length(&text) {
            Some(secs) if (min..=max).contains(&secs) => {
                self.length_error = None;
                self.edit(|c| c.replay.seconds = secs);
            }
            // Kept for fixing, or dropped along with its error.
            _ if keep_editing => {
                self.length_error = Some("Type a length from 5 s to 30 min, like 3:30, 90s or 4m.".into());
                self.length_edit = Some(text);
            }
            _ => self.length_error = None,
        }
    }

    fn switch_tab(&mut self, tab: Tab, out: &mut Vec<Effect>) {
        if self.tab != tab {
            self.tab = tab;
            self.dropdown = None;
            self.set_capture(None, out);
            self.commit_length(false);
            self.focus = None;
        }
    }

    /// Edit the draft, creating it from the current settings on first use,
    /// and save it shortly (see `tick`).
    fn edit(&mut self, f: impl FnOnce(&mut Config)) {
        if self.draft.is_none() {
            self.quality_source = Some(QualitySource::of(&self.model.settings));
        }
        let draft = self.draft.get_or_insert_with(|| self.model.settings.clone());
        f(draft);
        self.status = None;
        self.save_at = Some(Instant::now() + AUTOSAVE_DELAY);
    }

    /// The next or previous control in the order laid out. While the
    /// feedback form is open, only its own controls.
    pub(super) fn move_focus(&mut self, forward: bool) {
        self.focus_visible = true;
        let form = self.feedback.open;
        let mut order: Vec<Id> = Vec::new();
        for item in &self.items {
            if let Some(id) = item.id
                && item.enabled
                && !matches!(id, Id::Choice(..))
                && (!form || matches!(id, Id::Form(_)))
                && !order.contains(&id)
            {
                order.push(id);
            }
        }
        if order.is_empty() {
            return;
        }
        let next = match self.focus.and_then(|f| order.iter().position(|&o| o == f)) {
            Some(i) if forward => (i + 1) % order.len(),
            Some(i) => (i + order.len() - 1) % order.len(),
            None if forward => 0,
            None => order.len() - 1,
        };
        self.focus = Some(order[next]);
        self.scroll_into_view(order[next]);
    }

    fn scroll_into_view(&mut self, id: Id) {
        let Some(item) = self.items.iter().find(|i| i.id == Some(id)) else { return };
        let (Some(clip), rect) = (item.clip, item.rect) else { return };
        // A form item scrolls the form's body, never what is behind it.
        if matches!(id, Id::Form(_)) {
            return self.scroll_body_to(rect, clip);
        }
        let t = self.tab.index();
        let margin = 8.0;
        if rect.y < clip.y {
            self.scroll[t] -= clip.y - rect.y + margin;
        } else if rect.bottom() > clip.bottom() {
            self.scroll[t] += rect.bottom() - clip.bottom() + margin;
        }
        self.scroll[t] = self.scroll[t].clamp(0.0, self.scroll_max[t]);
    }

    fn clip_path(&self, index: usize) -> Option<PathBuf> {
        self.model.clips.get(index).map(|c| c.path.clone())
    }

    fn activate(&mut self, id: Id) -> Vec<Effect> {
        let mut out = Vec::new();
        match id {
            Id::Close => out.push(Effect::Close),
            Id::Tab(t) => self.switch_tab(t, &mut out),
            Id::SaveClip => out.push(Effect::Send(Action::SaveClip)),
            Id::Record => out.push(Effect::Send(Action::ToggleRecording)),
            Id::Replay | Id::PauseReplay => out.push(Effect::Send(Action::ToggleReplay)),
            Id::OpenFolder => out.push(Effect::Send(Action::OpenClipsFolder)),
            Id::Card(i) => out.extend(self.clip_path(i).map(|p| Effect::Send(Action::PlayClip(p)))),
            Id::Reveal(i) => out.extend(self.clip_path(i).map(|p| Effect::Send(Action::RevealClip(p)))),
            Id::Delete(i) => {
                if let Some(path) = self.clip_path(i) {
                    let armed = self
                        .confirm_delete
                        .as_ref()
                        .is_some_and(|(p, at)| *p == path && at.elapsed() < CONFIRM_WINDOW);
                    if armed {
                        self.confirm_delete = None;
                        out.push(Effect::Send(Action::DeleteClip(path)));
                    } else {
                        self.confirm_delete = Some((path, Instant::now()));
                    }
                }
            }
            // A length being typed is dropped (a click commits it first;
            // see `mouse_down`), then the saved one steps.
            Id::LengthDown | Id::LengthUp => {
                self.length_edit = None;
                self.length_error = None;
                let up = id == Id::LengthUp;
                self.edit(|c| c.replay.seconds = step_length(c.replay.seconds, up));
            }
            Id::LengthField => {
                if self.length_edit.is_none() {
                    self.length_edit = Some(String::new());
                }
            }
            // Nothing to do: their tooltips show on hover and focus. The
            // volume slider moves with the pointer and the arrow keys.
            Id::BufferInfo | Id::QualityInfo | Id::Volume => {}
            Id::Mute => self.toggle_mute(&mut out),
            // Changes nothing: the chime at the level shown. It answers for
            // a volume key still held, as the mute button does.
            Id::TestChime => {
                self.volume_stepped = None;
                out.extend(self.preview_chime());
            }
            Id::Select(select) => {
                if self.dropdown.is_some_and(|d| d.select == select) {
                    self.close_dropdown();
                } else {
                    self.open_dropdown(select);
                }
            }
            Id::Choice(select, i) => self.choose(select, i, &mut out),
            Id::Hotkey(field) => {
                let next = if self.capture == Some(field) { None } else { Some(field) };
                self.hotkey_error = None;
                self.set_capture(next, &mut out);
            }
            Id::HotkeyReset(field) => {
                self.set_capture(None, &mut out);
                self.edit(|c| *field.get_mut(c) = field.default_value());
                self.hotkey_error = duplicate_hotkeys(self.settings());
            }
            Id::UpdateButton => self.install(&mut out),
            Id::Feedback => self.toggle_feedback(&mut out),
            Id::Form(part) => self.form_activate(part, &mut out),
        }
        out
    }

    /// Validate the draft and send it to the app, which saves and applies
    /// it. A problem is shown where it can be fixed, and nothing is sent
    /// until the next change.
    fn save(&mut self, out: &mut Vec<Effect>) {
        self.save_at = None;
        if !self.dirty() {
            return;
        }
        let cfg = self.settings().clone();
        // Checked first for a friendlier message than `validate`'s, shown
        // where it can be fixed.
        if let Some(e) = duplicate_hotkeys(&cfg) {
            self.hotkey_error = Some(e);
            self.set_status(Status::Error("Not saved: fix the hotkeys.".into()));
            return;
        }
        match cfg.validate() {
            Ok(()) => {
                // "Saving…" until the app reports them back (`set_model`).
                self.status = None;
                self.hotkey_error = None;
                let restart = self.model.settings.needs_capture_restart(&cfg, self.model.running);
                self.sent = Some(Sent { at: Instant::now(), settings: cfg.clone(), restart });
                out.push(Effect::Send(Action::ApplySettings(Box::new(cfg))));
            }
            Err(e) => {
                let msg = sentence(&format!("{e:#}"));
                if msg.to_ascii_lowercase().contains("hotkey") {
                    self.hotkey_error = Some(msg);
                    self.set_status(Status::Error("Not saved: fix the hotkeys.".into()));
                } else {
                    self.set_status(Status::Error(format!("Not saved: {msg}")));
                }
            }
        }
    }
}

/// The first pair of hotkeys that are the same combination, as a message.
pub fn duplicate_hotkeys(cfg: &Config) -> Option<String> {
    let fields = HotkeyField::ALL;
    for (i, a) in fields.iter().enumerate() {
        for b in &fields[i + 1..] {
            let (ka, kb) = (a.get(cfg), b.get(cfg));
            if let (Ok(pa), Ok(pb)) = (Hotkey::parse(ka), Hotkey::parse(kb))
                && pa == pb
            {
                return Some(format!(
                    "{ka} is set for both \"{}\" and \"{}\". Pick a different combination for one of them.",
                    a.label(),
                    b.label()
                ));
            }
        }
    }
    None
}

/// The replay length's - and +: to the next length on a grid of 15 s
/// below a minute, 30 s up to 5 minutes and whole minutes above, within
/// `LENGTH_RANGE`. A typed length off the grid steps to the grid.
pub fn step_length(secs: u32, up: bool) -> u32 {
    let (min, max) = LENGTH_RANGE;
    let next = if up {
        let grid = match secs {
            ..60 => 15,
            60..300 => 30,
            _ => 60,
        };
        (secs / grid + 1) * grid
    } else {
        let grid = match secs {
            ..=60 => 15,
            61..=300 => 30,
            _ => 60,
        };
        (secs - 1) / grid * grid
    };
    next.clamp(min, max)
}

/// A reading in two runs (`Panel::max_reading`) as one text, for the list.
fn one_line((label, number): (String, Option<String>)) -> String {
    match number {
        Some(number) => format!("{label} {number}"),
        None => label,
    }
}

/// Validation errors start lower-case ("video.fps must be..."); the panel
/// shows them as sentences.
fn sentence(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::test_release as release;
    use super::super::test_text::Text;
    use crate::max_bitrate::{Running, pixel_rate};
    use crate::rate_control::{NORMAL_BUSY_MBPS, NORMAL_H264_BUSY_MBPS, ULTRA_H264_BUSY_MBPS, clip_bytes};
    use crate::update::CheckOutcome;
    use super::super::view::{ButtonStyle, DROPDOWN_MAX_W, Icon, IconFace, MENU_DIVIDER_H, Mark};

    fn panel(cfg: Config) -> Panel {
        let mut p = Panel::new(super::super::test_model(cfg), (920.0, 944.0), super::super::TEST_SYSTEM);
        p.tab = Tab::Settings;
        p
    }

    fn with_length(secs: u32) -> Config {
        let mut cfg = Config::default();
        cfg.replay.seconds = secs;
        cfg
    }

    #[test]
    fn length_steps() {
        let up = |s| step_length(s, true);
        let down = |s| step_length(s, false);
        assert_eq!((up(5), up(45), up(60), up(290), up(300), up(1800)), (15, 60, 90, 300, 360, 1800));
        assert_eq!((down(5), down(15), down(20), down(60), down(90), down(300), down(330)), (5, 5, 15, 45, 60, 270, 300));
    }

    #[test]
    fn minus_and_plus_step_the_length() {
        let mut p = panel(with_length(60));
        p.activate(Id::LengthUp);
        assert_eq!(p.settings().replay.seconds, 90);
        p.activate(Id::LengthDown);
        p.activate(Id::LengthDown);
        assert_eq!(p.settings().replay.seconds, 45);
    }

    #[test]
    fn typing_a_length() {
        let mut p = panel(with_length(120));
        p.activate(Id::LengthField);
        assert_eq!(p.length_edit.as_deref(), Some(""));
        for c in "3:30".chars() {
            p.char_input(c);
        }
        p.key_down(VK_RETURN, Mods::default());
        assert_eq!(p.settings().replay.seconds, 210);
    }

    #[test]
    fn escape_drops_a_length_being_typed() {
        let mut p = panel(with_length(120));
        p.activate(Id::LengthField);
        p.char_input('5');
        p.key_down(VK_ESCAPE, Mods::default());
        assert!(p.length_edit.is_none());
        assert_eq!(p.settings().replay.seconds, 120);
    }

    #[test]
    fn a_bad_length_keeps_the_field_with_an_error() {
        let mut p = panel(with_length(120));
        p.activate(Id::LengthField);
        p.char_input('9');
        p.char_input('9');
        p.char_input('h');
        p.key_down(VK_RETURN, Mods::default());
        assert!(p.length_error.is_some());
        assert_eq!(p.length_edit.as_deref(), Some("99h"));
        assert_eq!(p.settings().replay.seconds, 120);
    }

    #[test]
    fn clip_and_recording_audio_are_separate() {
        let mut p = panel(Config::default());
        assert_eq!(p.select_label(Select::ClipAudio), "One track");
        assert_eq!(p.select_label(Select::RecordingAudio), "Mix + separate");
        assert_eq!(p.choices(Select::RecordingAudio).len(), 4);
        p.activate(Id::Choice(Select::ClipAudio, 2));
        assert_eq!(p.settings().clip_layout().unwrap(), TrackLayout::Three);
        assert_eq!(p.settings().recording_layout().unwrap(), TrackLayout::MixSeparate);
        p.activate(Id::Choice(Select::RecordingAudio, 1));
        assert_eq!(p.settings().recording_layout().unwrap(), TrackLayout::Two);
        assert_eq!(p.select_label(Select::RecordingAudio), "Two tracks");
        assert_eq!(p.choices(Select::ClipAudio)[3].detail.as_deref(), Some("mixed first, then each apart"));
    }

    #[test]
    fn notice_corner_dropdown() {
        let mut p = panel(Config::default());
        assert_eq!(p.select_label(Select::Notice), "Bottom left");
        assert_eq!(p.choices(Select::Notice)[0].detail, None);
        p.activate(Id::Choice(Select::Notice, 3));
        assert_eq!(p.settings().notice_corner().unwrap(), NoticeCorner::TopRight);
        assert_eq!(p.select_label(Select::Notice), "Top right");
    }

    #[test]
    fn overlay_monitor_dropdown() {
        let mut p = panel(Config::default());
        assert_eq!(p.select_label(Select::OverlayMonitor), "Primary monitor");
        p.activate(Id::Choice(Select::OverlayMonitor, 1));
        assert_eq!(p.settings().overlay_monitor().unwrap(), OverlayMonitor::Focused);
        assert_eq!(p.select_label(Select::OverlayMonitor), "Where you're working");
    }

    #[test]
    fn storage_and_fps_dropdowns() {
        let mut p = panel(Config::default());
        let storage = p.choices(Select::Storage);
        assert_eq!(storage[0].detail.as_deref(), Some("a few MB of RAM"));
        p.activate(Id::Choice(Select::Storage, 1));
        assert_eq!(p.settings().storage().unwrap(), ReplayStorage::Memory);

        assert_eq!(p.select_label(Select::Fps), "120 fps");
        p.activate(Id::Choice(Select::Fps, 2));
        assert_eq!(p.settings().video.fps, FPS_CHOICES[2]);

        // A rate set by hand in the settings file is listed, and chosen.
        let mut odd = Config::default();
        odd.video.fps = 90;
        let p = panel(odd);
        assert_eq!(p.fps_choices().last(), Some(&90));
        assert_eq!(p.select_label(Select::Fps), "90 fps");
    }

    fn sends_settings(effects: &[Effect]) -> bool {
        writes(effects) > 0
    }

    /// How many times the settings were sent to be saved.
    fn writes(effects: &[Effect]) -> usize {
        effects.iter().filter(|e| matches!(e, Effect::Send(Action::ApplySettings(_)))).count()
    }

    #[test]
    fn changes_save_after_a_pause() {
        let mut p = panel(Config::default());
        p.activate(Id::Choice(Select::MaxBitrate, 2));
        p.activate(Id::Choice(Select::MaxBitrate, 3));
        assert!(p.save_pending());
        assert!(!sends_settings(&p.tick()), "saved before the delay");
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(sends_settings(&p.tick()));
        assert!(!p.save_pending());
        assert!(!sends_settings(&p.tick()), "saved twice");
    }

    #[test]
    fn no_save_while_typing_a_length_and_on_close_it_flushes() {
        let mut p = panel(Config::default());
        p.activate(Id::Choice(Select::Fps, 0));
        p.activate(Id::LengthField);
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(!sends_settings(&p.tick()), "saved while the field was open");
        assert!(sends_settings(&p.on_close()));
    }

    #[test]
    fn no_save_while_the_feedback_form_is_open_and_closing_it_saves() {
        let mut p = panel(Config::default());
        p.activate(Id::Choice(Select::MaxBitrate, 2));
        // The form opens within the autosave delay, which then passes.
        let opened = p.activate(Id::Feedback);
        assert!(sends(&opened, |a| matches!(a, Action::SuspendHotkeys(true))));
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(!sends_settings(&p.tick()), "applied while the form keeps the hotkeys suspended");
        assert!(p.save_pending());
        // Closing the form saves, then restores the hotkeys.
        let mut closed = Vec::new();
        p.close_feedback(&mut closed);
        assert!(matches!(closed.first(), Some(Effect::Send(Action::ApplySettings(_)))));
        assert!(matches!(closed.last(), Some(Effect::Send(Action::SuspendHotkeys(false)))));
        assert!(!p.save_pending());
    }

    /// The app registers the hotkeys on `SuspendHotkeys(false)`, and on a
    /// successful `ApplySettings` only while they aren't suspended.
    #[test]
    fn every_way_of_closing_the_form_restores_the_hotkeys_once() {
        use super::super::feedback_form::SENT_FOR;
        use crate::feedback::Phase;
        type Close = fn(&mut Panel) -> Vec<Effect>;
        let routes: [(&str, Close); 4] = [
            ("Cancel", |p| p.activate(Id::Form(Part::Cancel))),
            ("Escape", |p| p.key_down(VK_ESCAPE, Mods::default()).unwrap()),
            ("closed after sending", |p| {
                p.feedback.sends.phase = Phase::Sent { number: None, shown: Some(Instant::now() - SENT_FOR) };
                p.tick()
            }),
            ("overlay closed", |p| p.on_close()),
        ];
        for (route, close) in routes {
            for valid in [true, false] {
                let mut p = panel(Config::default());
                if valid {
                    p.activate(Id::Choice(Select::MaxBitrate, 2));
                } else {
                    // A change the overlay refuses to send.
                    let save = Config::default().hotkeys.save_clip;
                    p.edit(|c| c.hotkeys.record = save);
                }
                assert!(sends(&p.activate(Id::Feedback), |a| matches!(a, Action::SuspendHotkeys(true))));
                p.save_at = Some(Instant::now() - Duration::from_millis(1));
                let out = close(&mut p);
                let at = |f: fn(&Action) -> bool| -> Vec<usize> {
                    out.iter().enumerate().filter(|(_, e)| matches!(e, Effect::Send(a) if f(a))).map(|(i, _)| i).collect()
                };
                let restored = at(|a| matches!(a, Action::SuspendHotkeys(false)));
                let applied = at(|a| matches!(a, Action::ApplySettings(_)));
                assert_eq!(restored.len(), 1, "{route}, valid {valid}: restored {} times", restored.len());
                assert_eq!(applied.len(), usize::from(valid), "{route}, valid {valid}");
                assert!(applied.iter().all(|&i| i < restored[0]), "{route}: applied after the hotkeys came back");
                assert!(at(|a| matches!(a, Action::SuspendHotkeys(true))).is_empty(), "{route}");
                assert!(!p.feedback.open, "{route}");
            }
        }
    }

    #[test]
    fn duplicate_hotkeys_are_not_saved() {
        let mut p = panel(Config::default());
        let save = Config::default().hotkeys.save_clip;
        p.edit(|c| c.hotkeys.record = save);
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(!sends_settings(&p.tick()));
        assert!(p.hotkey_error.is_some());
        assert!(matches!(p.status, Some(Status::Error(_))));
    }

    fn sends(effects: &[Effect], f: impl Fn(&Action) -> bool) -> bool {
        effects.iter().any(|e| matches!(e, Effect::Send(a) if f(a)))
    }

    fn installs(effects: &[Effect]) -> bool {
        sends(effects, |a| matches!(a, Action::InstallUpdate))
    }

    /// Row `i` of the settings menu as (label, detail, enabled).
    fn menu_row(p: &Panel, i: usize) -> (String, String, bool) {
        let c = &p.choices(Select::Menu)[i];
        (c.label.clone(), c.detail.clone().unwrap_or_default(), c.enabled)
    }

    #[test]
    fn settings_menu() {
        let mut p = panel(Config::default());
        assert_eq!(p.choices(Select::Menu).len(), 3);
        assert_eq!(menu_row(&p, 0).0, "Start with Windows");
        assert_eq!(menu_row(&p, 1).0, "Change clips folder\u{2026}");
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), format!("Reverie {}", crate::update::CURRENT_VERSION), true));
        // A checkbox, not a chosen value; the divider follows it.
        assert_eq!(p.chosen(Select::Menu), None);
        assert_eq!(p.choices(Select::Menu).iter().map(|c| (c.checkbox, c.divider_after)).collect::<Vec<_>>(), [(Some(false), true), (None, false), (None, false)]);
        assert!(p.choices(Select::Quality).iter().all(|c| c.checkbox.is_none() && !c.divider_after));

        // The checkbox toggles and the menu stays open, both ways.
        p.activate(Id::Select(Select::Menu));
        let out = p.activate(Id::Choice(Select::Menu, 0));
        assert!(sends(&out, |a| matches!(a, Action::SetAutostart(true))));
        assert!(p.dropdown.is_some());
        p.model.autostart = true;
        let out = p.key_down(VK_SPACE, Mods::default()).unwrap();
        assert!(sends(&out, |a| matches!(a, Action::SetAutostart(false))));
        assert!(p.dropdown.is_some());

        // A check keeps the menu open too; the folder picker closes it.
        let out = p.activate(Id::Choice(Select::Menu, 2));
        assert!(sends(&out, |a| matches!(a, Action::CheckForUpdates)));
        assert!(p.dropdown.is_some());
        let out = p.activate(Id::Choice(Select::Menu, 1));
        assert!(out.iter().any(|e| matches!(e, Effect::PickFolder)));
        assert!(p.dropdown.is_none());
    }

    #[test]
    fn the_updates_row_changes_in_place() {
        let mut p = panel(Config::default());
        p.activate(Id::Select(Select::Menu));
        p.activate(Id::Choice(Select::Menu, 2));
        let mut m = p.model.clone();
        m.update.checking = true;
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), "Checking...".into(), false));
        assert!(p.activate(Id::Choice(Select::Menu, 2)).is_empty());

        // Found: the same row, three rows still, the menu still open.
        m.update.checking = false;
        m.update.available = Some(release("9.9.9"));
        p.set_model(m.clone());
        assert!(p.dropdown.is_some());
        assert_eq!(p.choices(Select::Menu).len(), 3);
        assert_eq!(menu_row(&p, 2), ("Update to 9.9.9".into(), "restarts Reverie".into(), true));

        // During a recording, and while it downloads: faded, with why.
        m.recording = Some(Duration::from_secs(5));
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Update to 9.9.9".into(), "stop recording first".into(), false));
        m.recording = None;
        m.update.downloading = true;
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Update to 9.9.9".into(), "Downloading...".into(), false));
        // A failed install says why, and the row checks again (fresh
        // release details) rather than retrying the release it has.
        m.update.downloading = false;
        m.update.install_error = Some("the folder can't be written to\nmore".into());
        p.set_model(m.clone());
        let failed = "Not updated: the folder can't be written to".to_string();
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), failed.clone(), true));
        let out = p.activate(Id::Choice(Select::Menu, 2));
        assert!(sends(&out, |a| matches!(a, Action::CheckForUpdates)) && !installs(&out));
        m.update.checking = true;
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), "Checking...".into(), false));
        // A check that fails keeps it there.
        m.update.finish_check(Err("offline".into()));
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), failed.clone(), true));
        // One that finds the same release, too fast for the panel to see it
        // checking, offers the install again, after the usual pause.
        p.install_armed_at = None;
        m.update.finish_check(Ok(Some(release("9.9.9"))));
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Update to 9.9.9".into(), "restarts Reverie".into(), true));
        assert!(!installs(&p.activate(Id::Choice(Select::Menu, 2))));
        p.install_armed_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(installs(&p.activate(Id::Choice(Select::Menu, 2))));
        // The same failure again, its download never seen: back to Check.
        m.update.begin_download();
        m.update.install_failed("the folder can't be written to".into());
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), failed, true));

        // Up to date, then a failed check: back to the check, with the status.
        let mut p = panel(Config::default());
        let mut m = p.model.clone();
        m.update.checking = true;
        p.set_model(m.clone());
        m.update.finish_check(Ok(None));
        p.set_model(m.clone());
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), "Up to date".into(), true));
        m.update.finish_check(Err("offline".into()));
        p.set_model(m);
        assert_eq!(menu_row(&p, 2), ("Check for updates".into(), "Couldn't check: offline".into(), true));
    }

    #[test]
    fn the_updates_row_in_every_update_state() {
        let outcomes = [None, Some(CheckOutcome::UpToDate), Some(CheckOutcome::Failed("offline".into()))];
        for bits in 0..32 {
            for last_check in outcomes.clone() {
                let on = |bit: u32| bits & (1 << bit) != 0;
                let mut p = panel(Config::default());
                let u = &mut p.model.update;
                (u.checking, u.downloading, u.last_check) = (on(0), on(1), last_check);
                u.available = on(2).then(|| release("9.9.9"));
                u.install_error = on(3).then(|| "the folder can't be written to\nmore".into());
                p.model.recording = on(4).then(|| Duration::from_secs(5));
                let row = menu_row(&p, 2);
                // After a failed install the row is just what it is with no
                // update known: the check.
                if on(3) {
                    let mut unknown = p.model.clone();
                    unknown.update.available = None;
                    assert_eq!(row, menu_row(&Panel::new(unknown, p.size, super::super::TEST_SYSTEM), 2), "state {bits:05b} {:?}", p.model.update.last_check);
                }
                // A click installs exactly when the row is enabled and reads
                // "Update to"; otherwise an enabled row checks.
                p.activate(Id::Select(Select::Menu));
                let out = p.activate(Id::Choice(Select::Menu, 2));
                let offers = row.2 && row.0.starts_with("Update to");
                assert_eq!(installs(&out), offers, "state {bits:05b}");
                assert_eq!(sends(&out, |a| matches!(a, Action::CheckForUpdates)), row.2 && !offers, "state {bits:05b}");
            }
        }
    }

    #[test]
    fn a_double_click_on_check_for_updates_never_installs() {
        let mut p = panel(Config::default());
        p.activate(Id::Select(Select::Menu));
        // First click: the check, which finds an update before the second.
        assert!(sends(&p.activate(Id::Choice(Select::Menu, 2)), |a| matches!(a, Action::CheckForUpdates)));
        let mut m = p.model.clone();
        m.update.available = Some(release("9.9.9"));
        p.set_model(m.clone());
        // Second click, on what is now "Update to 9.9.9": ignored, and so
        // is Enter, and the header's button.
        assert!(!installs(&p.activate(Id::Choice(Select::Menu, 2))));
        if let Some(d) = &mut p.dropdown {
            d.highlight = 2;
        }
        let out = p.key_down(VK_RETURN, Mods::default()).unwrap();
        assert!(!installs(&out) && !sends(&out, |a| matches!(a, Action::SetAutostart(_))));
        assert!(!installs(&p.activate(Id::UpdateButton)));
        // Half a second on, a click installs.
        p.install_armed_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(installs(&p.activate(Id::Choice(Select::Menu, 2))));

        // A recording ending re-arms it the same way.
        m.recording = Some(Duration::from_secs(5));
        p.set_model(m.clone());
        assert!(!installs(&p.activate(Id::Choice(Select::Menu, 2))));
        m.recording = None;
        p.set_model(m);
        assert!(!installs(&p.activate(Id::Choice(Select::Menu, 2))));

        // An update already known when the panel opens can be installed
        // straight away.
        let mut cfg_panel = panel(Config::default());
        cfg_panel.model.update.available = Some(release("9.9.9"));
        assert!(installs(&cfg_panel.activate(Id::UpdateButton)));
    }

    #[test]
    fn two_quick_autostart_clicks_end_where_they_started() {
        let mut p = panel(Config::default());
        p.activate(Id::Select(Select::Menu));
        let stale = p.model.clone();
        let out = p.activate(Id::Choice(Select::Menu, 0));
        assert!(sends(&out, |a| matches!(a, Action::SetAutostart(true))));
        // The refresh right after the click still has the old value: the
        // box keeps the new one.
        p.set_model(stale.clone());
        assert!(p.autostart());
        let out = p.activate(Id::Choice(Select::Menu, 0));
        assert!(sends(&out, |a| matches!(a, Action::SetAutostart(false))));
        assert!(!p.autostart());
        // A change the app never confirms gives way to the model.
        p.activate(Id::Choice(Select::Menu, 0));
        p.set_model(stale.clone());
        assert!(p.autostart());
        p.autostart_sent = p.autostart_sent.map(|(on, _)| (on, Instant::now() - AUTOSTART_WAIT));
        p.set_model(stale);
        assert!(!p.autostart());
    }

    #[test]
    fn enter_on_the_header_button_opens_the_menu_instead_of_installing() {
        let mut p = panel(Config::default());
        p.model.update.available = Some(release("9.9.9"));
        p.focus = Some(Id::UpdateButton);
        for key in [VK_RETURN, VK_SPACE] {
            p.dropdown = None;
            p.focus = Some(Id::UpdateButton);
            let out = p.key_down(key, Mods::default()).unwrap();
            assert!(!installs(&out));
            let d = p.dropdown.expect("the menu");
            assert_eq!((d.select, d.highlight), (Select::Menu, 2));
        }
        // Holding the key changes nothing more; a second press, on the
        // highlighted row, installs.
        assert!(p.key_repeat(VK_RETURN, Mods::default()).unwrap().is_empty());
        assert_eq!(p.dropdown.map(|d| d.highlight), Some(2));
        assert!(installs(&p.key_down(VK_RETURN, Mods::default()).unwrap()));
    }

    #[test]
    fn the_header_button_installs_without_the_menu() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.model.update.available = Some(release("9.9.9"));
        p.relayout(&text);
        let header = p.items.iter().find(|i| i.id == Some(Id::UpdateButton)).expect("the header button");
        assert!(header.enabled);
        assert!(matches!(header.kind, Kind::IconButton { icon: Icon::Download, face: IconFace::Accent }));
        assert_eq!(p.tooltip(Id::UpdateButton).unwrap(), ["Update to 9.9.9", "Downloads it and restarts Reverie."]);
        let out = p.activate(Id::UpdateButton);
        assert!(installs(&out));
        assert!(p.dropdown.is_none(), "it opened the menu");

        // During a recording: there, but faded and not clickable.
        p.model.recording = Some(Duration::from_secs(5));
        p.relayout(&text);
        let header = p.items.iter().find(|i| i.id == Some(Id::UpdateButton)).unwrap();
        assert!(!header.enabled);
        assert!(p.items.iter().any(|i| matches!(&i.kind, Kind::Label { text, .. } if text == "stop recording first")));
        assert!(!installs(&p.activate(Id::UpdateButton)));

        // Downloading: the same, with the status.
        p.model.recording = None;
        p.model.update.downloading = true;
        p.relayout(&text);
        assert!(p.items.iter().any(|i| i.id == Some(Id::UpdateButton) && !i.enabled));
        assert!(p.items.iter().any(|i| matches!(&i.kind, Kind::Label { text, .. } if text == "Downloading...")));

        // No update known: no button.
        p.model.update = Default::default();
        p.relayout(&text);
        assert!(!p.items.iter().any(|i| i.id == Some(Id::UpdateButton)));
    }

    #[test]
    fn a_crowded_header_hides_the_wordmark_before_a_chip() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        let word = |p: &Panel| p.items.iter().any(|i| matches!(i.kind, Kind::Glyph { icon: Icon::Wordmark, .. }));
        let mark = |p: &Panel| p.items.iter().any(|i| matches!(i.kind, Kind::Glyph { icon: Icon::Logo, .. }));
        let chips = |p: &Panel| p.items.iter().filter(|i| matches!(i.kind, Kind::Chip { .. })).count();
        p.relayout(&text);
        assert!(word(&p) && mark(&p));
        assert_eq!(chips(&p), 1);
        // Recording, a game and a blocked update: all three chips fit only
        // without the word. The mark stays.
        p.model.recording = Some(Duration::from_secs(754));
        p.model.game = Some("Destiny 2: Renegades".into());
        p.model.update.available = Some(release("9.9.9"));
        p.relayout(&text);
        assert!(!word(&p) && mark(&p));
        assert_eq!(chips(&p), 3);
        // A game name too long to fit either way: the word stays, as hiding
        // it would gain nothing.
        p.model.game = Some("Destiny 2: The Final Shape, Collector's Edition with every season pass".into());
        p.relayout(&text);
        assert!(word(&p));
        assert_eq!(chips(&p), 2);
    }

    #[test]
    fn the_menu_divider_is_not_a_row() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.tab = Tab::Clips;
        p.focus = Some(Id::Select(Select::Menu));
        p.key_down(VK_DOWN, Mods::default());
        p.relayout(&text);
        let row = |p: &Panel, i: usize| p.items.iter().find(|it| it.id == Some(Id::Choice(Select::Menu, i))).unwrap().rect;
        let (first, second, third) = (row(&p, 0), row(&p, 1), row(&p, 2));
        // The divider sits in a gap between the first two rows only; the
        // labels of all three line up.
        assert_eq!(second.y - first.bottom(), MENU_DIVIDER_H);
        assert_eq!(third.y, second.bottom());
        assert_eq!((first.x, second.x), (third.x, third.x));
        let line = p
            .items
            .iter()
            .find(|it| matches!(it.kind, Kind::Fill { .. }) && it.rect.h == 1.0 && it.rect.y > first.bottom() && it.rect.y < second.y)
            .expect("the divider");
        assert!(line.id.is_none());
        // Pointing at it highlights nothing and clicking it changes nothing.
        let (x, y) = (line.rect.x + line.rect.w / 2.0, line.rect.y);
        assert_eq!(p.hit(x, y), None);
        p.mouse_down(x, y);
        assert!(p.mouse_up(x, y).is_empty());
        assert!(p.dropdown.is_some());
        // Arrow keys go from the checkbox straight to the next row.
        assert_eq!(p.dropdown.unwrap().highlight, 0);
        p.key_down(VK_DOWN, Mods::default());
        assert_eq!(p.dropdown.unwrap().highlight, 1);
        p.key_down(VK_UP, Mods::default());
        assert_eq!(p.dropdown.unwrap().highlight, 0);
        // Escape closes the menu, back on the gear.
        p.key_down(VK_ESCAPE, Mods::default());
        assert!(p.dropdown.is_none());
        assert_eq!(p.focus, Some(Id::Select(Select::Menu)));
    }

    fn sent_settings(effects: Vec<Effect>) -> Option<Config> {
        effects.into_iter().find_map(|e| match e {
            Effect::Send(Action::ApplySettings(cfg)) => Some(*cfg),
            _ => None,
        })
    }

    #[test]
    fn saved_only_once_the_app_reports_it() {
        let mut p = panel(Config::default());
        p.activate(Id::Choice(Select::MaxBitrate, 1));
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        let sent = sent_settings(p.tick()).expect("sent");
        assert!(p.saving());
        assert!(p.status.is_none(), "\"Saved\" before the app saved");
        // A refresh from before the app handled it changes nothing.
        p.set_model(p.model.clone());
        assert!(p.saving());
        let mut m = p.model.clone();
        m.settings = sent;
        m.settings_pending = true;
        p.set_model(m);
        assert!(!p.saving());
        assert!(p.draft.is_none());
        assert!(matches!(&p.status, Some(Status::Info(s)) if s.contains("when the recording stops")), "{:?}", p.status.as_ref().map(|_| ()));
    }

    #[test]
    fn a_save_never_reported_back_keeps_newer_edits() {
        let mut p = panel(Config::default());
        p.activate(Id::Choice(Select::MaxBitrate, 1));
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(sent_settings(p.tick()).is_some());
        // Another change, not yet saved, when the first save times out.
        p.activate(Id::Choice(Select::MaxBitrate, 2));
        if let Some(sent) = &mut p.sent {
            sent.at = Instant::now() - SAVE_TIMEOUT;
        }
        p.save_at = Some(Instant::now() + Duration::from_secs(60));
        p.tick();
        assert!(matches!(p.status, Some(Status::Error(_))));
        assert!(p.dirty(), "the newer change was dropped");
        // A save that times out with no change since drops the draft.
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(sent_settings(p.tick()).is_some());
        if let Some(sent) = &mut p.sent {
            sent.at = Instant::now() - SAVE_TIMEOUT;
        }
        p.tick();
        assert!(!p.dirty());
    }

    #[test]
    fn codec_dropdown() {
        let mut p = panel(Config::default());
        assert_eq!(p.settings().codec().unwrap(), VideoCodec::Av1);
        assert_eq!(p.select_label(Select::Codec), "AV1");
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!(p.settings().video.codec, "hevc");
        assert_eq!(p.settings().codec().unwrap(), VideoCodec::Hevc);
        assert_eq!(p.select_label(Select::Codec), "HEVC");
        p.activate(Id::Choice(Select::Codec, 2));
        assert_eq!(p.settings().video.codec, "h264");
        assert_eq!(p.select_label(Select::Codec), "H.264");
        p.activate(Id::Choice(Select::Codec, 0));
        assert_eq!(p.settings().codec().unwrap(), VideoCodec::Av1);
    }

    #[test]
    fn codec_change_moves_a_quality_level_to_the_new_scale() {
        // AV1 60 is past HEVC's 51: kept as is, the settings couldn't save.
        let cfg = Config::from_toml("[video]\nrate_control = \"quality\"\nquality = 60\n").unwrap();
        let mut p = panel(cfg);
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!(p.settings().video.quality, Some(49));
        assert!(p.settings().validate().is_ok());
        p.activate(Id::Choice(Select::Codec, 0));
        // Back to the saved codec: the saved level exactly, not 49 moved
        // back (61), so nothing is left to save and capture isn't restarted.
        assert_eq!(p.settings().video.quality, Some(60));
        assert_eq!(p.settings(), &p.model.settings);
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(!sends_settings(&p.tick()));
        // HEVC to AV1 and back, from the defaults' pairing.
        let cfg = Config::from_toml("[video]\ncodec = \"hevc\"\nrate_control = \"quality\"\nquality = 20\n").unwrap();
        let mut p = panel(cfg);
        p.activate(Id::Choice(Select::Codec, 0));
        assert_eq!(p.settings().video.quality, Some(25));
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!(p.settings().video.quality, Some(20));
        // Unset stays unset (each codec has its own default), and choosing
        // the codec already in use changes nothing.
        let mut p = panel(Config::default());
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!(p.settings().video.quality, None);
        let mut p = panel(Config::from_toml("[video]\nrate_control = \"flat\"\nquality = 33\n").unwrap());
        p.activate(Id::Choice(Select::Codec, 0));
        assert_eq!(p.settings().video.quality, Some(33));
        // An inactive level past the scale, which flat mode accepts,
        // comes back as it was too.
        let mut p = panel(Config::from_toml("[video]\nrate_control = \"flat\"\nquality = 99\n").unwrap());
        p.activate(Id::Choice(Select::Codec, 2));
        p.activate(Id::Choice(Select::Codec, 0));
        assert_eq!(p.settings(), &p.model.settings);
        let mut p = panel(Config::from_toml("[video]\nrate_control = \"flat\"\nquality = 33\n").unwrap());
        p.activate(Id::Choice(Select::Codec, 0));
        // An inactive level in flat mode round-trips the same way.
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!(p.settings().video.quality, Some(27));
        p.activate(Id::Choice(Select::Codec, 0));
        assert_eq!(p.settings(), &p.model.settings);
        // Every option stays the same option on H.264, at its own levels.
        for option in QualityOption::ALL {
            let level = option.level(VideoCodec::Av1);
            let mut p = panel(Config::from_toml(&format!("[video]\nrate_control = \"quality\"\nquality = {level}\n")).unwrap());
            p.activate(Id::Choice(Select::Codec, 2));
            assert_eq!(p.settings().video.quality, Some(option.level(VideoCodec::H264)));
            assert_eq!(p.settings().quality_option(), Some(option));
        }
        // A Custom level that lands on another codec's option on the way
        // comes back as it was, so capture isn't restarted.
        for (video, there) in [("codec = \"hevc\"\nquality = 15\n", 2), ("quality = 19\n", 2), ("codec = \"AVC\"\n", 0)] {
            let mut p = panel(Config::from_toml(&format!("[video]\nrate_control = \"quality\"\n{video}")).unwrap());
            let back = p.settings().codec().unwrap();
            let back = CODEC_CHOICES.iter().position(|c| c.0 == back).unwrap();
            p.activate(Id::Choice(Select::Codec, there));
            assert!(p.settings().quality_option().is_some(), "{video}: {:?}", p.settings().video.quality);
            p.activate(Id::Choice(Select::Codec, back));
            assert_eq!(p.settings(), &p.model.settings, "{video}");
            p.save_at = Some(Instant::now() - Duration::from_millis(1));
            assert!(!sends_settings(&p.tick()), "{video}");
        }
        // Settings put back underneath an edited draft (a save that failed
        // to apply) don't change where the draft's level came from: its
        // Ultra or Insane stays so.
        for option in [QualityOption::Ultra, QualityOption::Insane] {
            let level = option.level(VideoCodec::Av1);
            let mut p = panel(Config::from_toml(&format!("[video]\nrate_control = \"quality\"\nquality = {level}\n")).unwrap());
            p.activate(Id::Choice(Select::Storage, 1));
            p.model.settings = Config::from_toml("[video]\nrate_control = \"quality\"\nquality = 40\n").unwrap();
            p.activate(Id::Choice(Select::Codec, 2));
            assert_eq!(p.settings().video.quality, Some(option.level(VideoCodec::H264)));
        }
        // High picked over that Custom level stays High through the same trip.
        let mut p = panel(Config::from_toml("[video]\ncodec = \"hevc\"\nrate_control = \"quality\"\nquality = 15\n").unwrap());
        p.activate(Id::Choice(Select::Quality, 1));
        p.activate(Id::Choice(Select::Codec, 2));
        assert_eq!(p.settings().video.quality, Some(QualityOption::High.level(VideoCodec::H264)));
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!(p.settings().video.quality, Some(QualityOption::High.level(VideoCodec::Hevc)));
    }

    #[test]
    fn quality_shows_an_option_or_custom_and_writes_the_codec_level() {
        let load = |video: &str| panel(Config::from_toml(&format!("[video]\n{video}")).unwrap());
        // High by default, unset or set, for either codec.
        for video in ["", "quality = 20\n", "codec = \"hevc\"\n", "codec = \"hevc\"\nquality = 16\n"] {
            assert_eq!(load(video).select_label(Select::Quality), "High", "{video:?}");
        }
        // 15 was Ultra until 17 took the name: the same level, now Insane,
        // with nothing to do. 17 was Custom, and is Ultra.
        let h264_ultra = QualityOption::Ultra.level(VideoCodec::H264);
        for (video, label) in [
            ("quality = 15\n".to_string(), "Insane"),
            ("codec = \"hevc\"\nquality = 12\n".to_string(), "Insane"),
            ("codec = \"h264\"\nquality = 12\n".to_string(), "Insane"),
            ("quality = 17\n".to_string(), "Ultra"),
            ("codec = \"hevc\"\nquality = 14\n".to_string(), "Ultra"),
            (format!("codec = \"h264\"\nquality = {h264_ultra}\n"), "Ultra"),
            ("quality = 25\n".to_string(), "Normal"),
            ("codec = \"hevc\"\nquality = 20\n".to_string(), "Normal"),
            ("codec = \"h264\"\nquality = 18\n".to_string(), "Normal"),
        ] {
            let p = load(&video);
            assert_eq!(p.select_label(Select::Quality), label, "{video:?}");
            assert!(p.draft.is_none(), "{video:?}");
        }
        let labels = |p: &Panel| p.choices(Select::Quality).into_iter().map(|c| c.label).collect::<Vec<_>>();
        assert_eq!(labels(&load("")), ["Normal", "High", "Ultra", "Insane"]);

        // Anything else shows as Custom, and stays as it is until a pick.
        for video in ["quality = 30\n", "quality = 24\n", "codec = \"hevc\"\nquality = 25\n", "rate_control = \"flat\"\n", "rate_control = \"peak\"\n"] {
            let p = load(video);
            assert_eq!((p.select_label(Select::Quality), p.chosen(Select::Quality)), ("Custom".to_string(), None), "{video:?}");
            assert!(p.draft.is_none());
        }

        // Picking writes quality mode and the level for the codec in use.
        for (video, pick, rate_control, level) in [
            ("rate_control = \"flat\"\n", 1, "quality", 20),
            ("rate_control = \"peak\"\naverage_mbps = 100\n", 3, "quality", 15),
            ("rate_control = \"peak\"\naverage_mbps = 100\n", 2, "quality", 17),
            ("codec = \"hevc\"\nquality = 30\n", 3, "quality", 12),
            ("codec = \"hevc\"\nquality = 30\n", 2, "quality", 14),
            ("codec = \"hevc\"\n", 1, "quality", 16),
            ("", 0, "quality", 25),
            ("codec = \"hevc\"\n", 0, "quality", 20),
        ] {
            let mut p = load(video);
            p.activate(Id::Choice(Select::Quality, pick));
            let cfg = p.settings();
            assert_eq!((cfg.video.rate_control.as_str(), cfg.video.quality), (rate_control, Some(level)), "{video:?}");
            assert_eq!(p.select_label(Select::Quality), ["Normal", "High", "Ultra", "Insane"][pick]);
            assert!(cfg.validate().is_ok());
        }
        // Leaving flat restarts capture (the encoder changes); High over the
        // default doesn't, but is saved.
        let mut p = load("rate_control = \"flat\"\n");
        p.activate(Id::Choice(Select::Quality, 2));
        assert!(p.model.settings.needs_capture_restart(p.settings(), None));
        let mut p = load("");
        p.activate(Id::Choice(Select::Quality, 1));
        assert!(!p.model.settings.needs_capture_restart(p.settings(), None));
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(sends_settings(&p.tick()));

        // A codec change keeps the option, through each codec and back, and
        // High unset stays unset.
        for (pick, label) in [(0, "Normal"), (2, "Ultra"), (3, "Insane")] {
            let option = QUALITY_CHOICES[pick].0;
            let mut p = load("");
            p.activate(Id::Choice(Select::Quality, pick));
            for (index, codec) in [(1, VideoCodec::Hevc), (2, VideoCodec::H264), (0, VideoCodec::Av1)] {
                p.activate(Id::Choice(Select::Codec, index));
                assert_eq!((p.select_label(Select::Quality), p.settings().video.quality), (label.to_string(), Some(option.level(codec))));
            }
        }
        let mut p = load("");
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!((p.select_label(Select::Quality), p.settings().video.quality), ("High".to_string(), None));
    }

    #[test]
    fn quality_info_button_holds_the_size_tooltip() {
        let mut p = panel(Config::from_toml("[video]\nmax_mbps = 300\n[replay]\nseconds = 90\n").unwrap());
        p.model.capture_size = Some((2560, 1440));
        let expected = format::quality_tooltip(p.settings(), p.model.capture_size, p.estimate_codec());
        assert_eq!(p.tooltip(Id::QualityInfo), Some(expected));
        // In one place only: the dropdowns themselves have none.
        assert_eq!(p.tooltip(Id::Select(Select::Quality)), None);
        assert_eq!(p.tooltip(Id::Select(Select::MaxBitrate)), None);
        // It follows the draft: Auto at 60 fps says what Auto picked.
        p.activate(Id::Choice(Select::MaxBitrate, 0));
        p.activate(Id::Choice(Select::Fps, 0));
        let auto = p.tooltip(Id::QualityInfo).unwrap();
        assert!(auto.iter().any(|l| l == "Max: Auto picks the maximum from the resolution and frame rate, 180 Mbps here."), "{auto:?}");
    }

    #[test]
    fn quality_tooltip_never_covers_its_button_on_a_short_panel() {
        // 1280x720 at 175% leaves a panel 347 DIPs high; Auto's tooltip is
        // the longest (seven lines), and must fit above or below.
        let text = Text::new().unwrap();
        for height in [347.0, 400.0, 944.0] {
            let mut p = Panel::new(super::super::test_model(Config::default()), (920.0, height), super::super::TEST_SYSTEM);
            p.tab = Tab::Settings;
            p.model.capture_size = Some((2560, 1440));
            p.relayout(&text);
            p.hover = Some(Id::QualityInfo);
            p.relayout(&text);
            let button = p.items.iter().find(|i| i.id == Some(Id::QualityInfo)).unwrap().rect;
            let tip = p.items.iter().find(|i| matches!(i.kind, Kind::Tooltip { .. })).unwrap().rect;
            assert!(!tip.intersects(&button), "{height}: {tip:?} covers {button:?}");
        }
    }

    #[test]
    fn quality_list_shows_each_options_estimated_clip_size() {
        let details = |p: &Panel| p.choices(Select::Quality).into_iter().map(|c| c.detail.unwrap()).collect::<Vec<_>>();
        let mut p = panel(Config::from_toml("[video]\nmax_mbps = 300\n[replay]\nseconds = 90\n").unwrap());
        p.model.capture_size = Some((2560, 1440));
        let normal = format::bytes(clip_bytes(NORMAL_BUSY_MBPS, 90));
        assert_eq!(
            details(&p),
            [
                format!("est. {normal} per 1 min 30 s clip"),
                "est. 2.1 GB per 1 min 30 s clip".to_string(),
                "est. 2.8 GB per 1 min 30 s clip".to_string(),
                "est. 3.2 GB per 1 min 30 s clip".to_string(),
            ]
        );
        // The same figures as the tooltip's, for the replay length.
        let tooltip = p.tooltip(Id::QualityInfo).unwrap();
        for (detail, line) in details(&p).iter().zip(&tooltip[..4]) {
            let size = detail.strip_prefix("est. ").unwrap().strip_suffix(" per 1 min 30 s clip").unwrap();
            assert!(line.ends_with(&format!(", {size} a 1 min 30 s clip.")), "{line} / {detail}");
        }
        // They follow the draft: the replay length, the frame rate and the
        // maximum, which caps every option alike.
        p.activate(Id::Choice(Select::MaxBitrate, 1));
        assert_eq!(details(&p), ["est. 1.1 GB per 1 min 30 s clip"; 4]);
        p.activate(Id::Choice(Select::MaxBitrate, 0));
        p.activate(Id::Choice(Select::Fps, 0));
        p.edit(|c| c.replay.seconds = 60);
        let high60 = clip_bytes(QualityOption::High.busy_mbps(pixel_rate((2560, 1440), 60), 180, VideoCodec::Av1), 60);
        assert_eq!(details(&p)[1], format!("est. {} per 1 min clip", format::bytes(high60)));
        // Capture size not known yet: 1440p120's figures, whatever the frame
        // rate, and the row says so, as the tooltip does.
        p.model.capture_size = None;
        assert_eq!(details(&p)[1], "est. 1.4 GB per 1 min clip (1440p120)");
        assert!(p.tooltip(Id::QualityInfo).unwrap()[4].starts_with("Estimates for a busy game at 1440p 120 fps,"));
        // Custom settings get no estimate: what each option is for instead.
        let p = panel(Config::from_toml("[video]\nquality = 30\n").unwrap());
        assert_eq!(
            details(&p),
            [
                "everyday clips, smallest files",
                "clean in fast action, smaller files",
                "between High and Insane, larger files",
                "finest detail for editing, largest files",
            ]
        );
    }

    #[test]
    fn quality_estimates_are_for_the_codec_capture_runs_with() {
        let details = |p: &Panel| p.choices(Select::Quality).into_iter().map(|c| c.detail.unwrap()).collect::<Vec<_>>();
        let est = |mbps| format!("est. {} per 30 s clip", format::bytes(clip_bytes(mbps, 30)));
        let mut p = panel(Config::from_toml("[video]\nmax_mbps = 300\n[replay]\nseconds = 30\n").unwrap());
        p.model.capture_size = Some((2560, 1440));
        let av1 = details(&p);
        assert_eq!(av1[0], est(NORMAL_BUSY_MBPS));
        // AV1 set, but this GPU has none and encodes H.264: its sizes, in the
        // list and the tooltip alike.
        p.model.codec_fallback = Some((VideoCodec::Av1, VideoCodec::H264));
        assert_eq!(p.estimate_codec(), VideoCodec::H264);
        let h264 = details(&p);
        assert_eq!(h264, [est(NORMAL_H264_BUSY_MBPS), est(222.0), est(ULTRA_H264_BUSY_MBPS), est(300.0)]);
        assert_ne!(h264[..3], av1[..3]);
        let tooltip = p.tooltip(Id::QualityInfo).unwrap();
        assert_eq!(tooltip, format::quality_tooltip(p.settings(), p.model.capture_size, VideoCodec::H264));
        // Another codec picked in the draft: that one's, as it will run.
        p.activate(Id::Choice(Select::Codec, 1));
        assert_eq!(p.estimate_codec(), VideoCodec::Hevc);
        assert_eq!(details(&p), av1, "HEVC is estimated as AV1");
        p.activate(Id::Choice(Select::Codec, 2));
        assert_eq!(details(&p), h264);
        // Back to the codec that fell back: the running one's again.
        p.activate(Id::Choice(Select::Codec, 0));
        assert_eq!(details(&p), h264);
        // No fallback: the codec set.
        p.model.codec_fallback = None;
        assert_eq!(details(&p), av1);
    }

    fn labels(p: &Panel) -> Vec<String> {
        p.choices(Select::MaxBitrate).into_iter().map(|c| c.label).collect()
    }

    #[test]
    fn the_maximum_is_auto_or_a_number() {
        let mut p = panel(Config::default());
        // Auto by default. Its number needs the capture size.
        assert_eq!(p.max_button(), ("Max: Auto".to_string(), None));
        assert_eq!(one_line(p.max_button()), "Max: Auto");
        assert_eq!(labels(&p), ["Auto", "100 Mbps", "150 Mbps", "200 Mbps", "300 Mbps", "400 Mbps"]);
        assert_eq!(p.chosen(Select::MaxBitrate), Some(0));
        p.model.capture_size = Some((2560, 1440));
        assert_eq!(p.max_button(), ("Max: Auto".to_string(), Some("(300 Mbps)".to_string())));
        assert_eq!(one_line(p.max_button()), "Max: Auto (300 Mbps)");
        assert_eq!(labels(&p)[0], "Auto (300 Mbps)");
        // Auto's number follows the frame rate being chosen.
        p.activate(Id::Choice(Select::Fps, 0));
        assert_eq!(one_line(p.max_button()), "Max: Auto (180 Mbps)");

        // A number: fixed, whatever the capture or frame rate.
        p.activate(Id::Choice(Select::MaxBitrate, 3));
        assert_eq!(p.settings().video.max_mbps, Some(200));
        assert_eq!(p.max_button(), ("Max: 200 Mbps".to_string(), None));
        assert_eq!(p.chosen(Select::MaxBitrate), Some(3));
        p.activate(Id::Choice(Select::Fps, 3));
        assert_eq!(one_line(p.max_button()), "Max: 200 Mbps");
        // The Auto row still shows what Auto would pick.
        assert_eq!(labels(&p)[0], "Auto (400 Mbps)");
        // And back to Auto.
        p.activate(Id::Choice(Select::MaxBitrate, 0));
        assert_eq!(p.settings().video.max_mbps, None);
        assert_eq!(p.chosen(Select::MaxBitrate), Some(0));
        // Choosing a fixed 300 where Auto picks 300 is saved, but capture
        // keeps running: the encoder and buffer stay the same.
        let mut p = panel(Config::default());
        p.model.capture_size = Some((2560, 1440));
        p.model.running = Some(Running { max_mbps: p.model.settings.max_mbps(p.model.capture_size), size: p.model.capture_size });
        p.activate(Id::Choice(Select::MaxBitrate, 4));
        assert_eq!(p.settings().video.max_mbps, Some(300));
        assert!(!p.model.settings.needs_capture_restart(p.settings(), p.model.running));
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert_eq!(sent_settings(p.tick()).map(|c| c.video.max_mbps), Some(Some(300)));
        // A different number restarts capture.
        assert!(p.model.settings.needs_capture_restart(&Config::from_toml("[video]\nmax_mbps = 200\n").unwrap(), p.model.running));
    }

    #[test]
    fn a_hand_set_maximum_is_listed_in_order_while_in_use() {
        for (video, list, chosen) in [
            ("max_mbps = 250\n", vec!["Auto", "100 Mbps", "150 Mbps", "200 Mbps", "250 Mbps", "300 Mbps", "400 Mbps"], 4),
            ("max_mbps = 50\n", vec!["Auto", "50 Mbps", "100 Mbps", "150 Mbps", "200 Mbps", "300 Mbps", "400 Mbps"], 1),
            ("max_mbps = 1000\n", vec!["Auto", "100 Mbps", "150 Mbps", "200 Mbps", "300 Mbps", "400 Mbps", "1000 Mbps"], 6),
            // A 0.4.6 file's own number, carried over.
            ("bitrate_mbps = 250\n", vec!["Auto", "100 Mbps", "150 Mbps", "200 Mbps", "250 Mbps", "300 Mbps", "400 Mbps"], 4),
            // One that is offered anyway is not listed twice.
            ("max_mbps = 150\n", vec!["Auto", "100 Mbps", "150 Mbps", "200 Mbps", "300 Mbps", "400 Mbps"], 2),
        ] {
            let mut p = panel(Config::from_toml(&format!("[video]\n{video}")).unwrap());
            assert_eq!(labels(&p), list, "{video:?}");
            assert_eq!(p.chosen(Select::MaxBitrate), Some(chosen), "{video:?}");
            assert_eq!(one_line(p.max_button()), format!("Max: {}", list[chosen]));
            assert!(p.draft.is_none(), "listing it changes nothing");
            // Once another is chosen it is gone from the list.
            if list.len() == 7 {
                p.activate(Id::Choice(Select::MaxBitrate, 0));
                assert_eq!(labels(&p).len(), 6);
            }
        }
    }

    /// The open list's rows' marks.
    fn marks(p: &Panel) -> Vec<Mark> {
        let mark = |i: &Item| if let Kind::MenuRow { mark, .. } = &i.kind { Some(*mark) } else { None };
        p.items.iter().filter_map(mark).collect()
    }

    #[test]
    fn only_the_settings_menu_s_actions_have_no_check_column() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        p.activate(Id::Select(Select::Menu));
        p.relayout(&text);
        assert_eq!(marks(&p), [Mark::Checkbox(false), Mark::NoColumn, Mark::NoColumn]);
        // A pick-one list keeps the column for every row.
        p.activate(Id::Select(Select::Codec));
        p.relayout(&text);
        let marks = marks(&p);
        assert!(marks.contains(&Mark::Check) && marks.iter().all(|m| matches!(m, Mark::Check | Mark::None)), "{marks:?}");
    }

    #[test]
    fn a_detail_too_long_for_the_list_is_shown_whole_past_it() {
        let text = Text::new().unwrap();
        let reason = "the update feed points somewhere other than Reverie's GitHub releases";
        let list = |p: &Panel| p.items.iter().find(|i| matches!(i.kind, Kind::Popover { .. })).unwrap().rect;
        let tip = |i: &Item| if let Kind::MenuTip { row, lines } = &i.kind { Some((*row, lines.join(" "), i.rect)) } else { None };
        let tips = |p: &Panel| p.items.iter().filter_map(tip).collect::<Vec<_>>();
        let menu = |size: (f32, f32), failed: bool| {
            let mut p = Panel::new(super::super::test_model(Config::default()), size, super::super::TEST_SYSTEM);
            if failed {
                p.model.update.finish_check(Err(reason.into()));
            }
            p.relayout(&text);
            p.activate(Id::Select(Select::Menu));
            p.relayout(&text);
            p
        };
        // Short details fit: nothing is cut, so nothing is repeated.
        let short = menu((920.0, 944.0), false);
        assert!(list(&short).w < DROPDOWN_MAX_W, "{:?}", list(&short));
        assert_eq!(tips(&short), []);
        // A long reason stops the list at the widest button's width; it is
        // whole in a box as wide as the list, under it.
        let long = menu((920.0, 944.0), true);
        let r = list(&long);
        assert_eq!((r.w, r.right()), (DROPDOWN_MAX_W, list(&short).right()));
        let tips_long = tips(&long);
        let [(row, said, tip)] = tips_long.as_slice() else { panic!("{tips_long:?}") };
        assert_eq!((*row, said), (2, &format!("Couldn't check: {reason}")));
        assert_eq!((tip.x, tip.w), (r.x, r.w));
        assert!(tip.y >= r.bottom(), "{tip:?} under {r:?}");
        // With no room under the list there is no box: it would cover rows.
        let low = menu((920.0, 190.0), true);
        assert_eq!(marks(&low).len(), 3);
        assert_eq!(tips(&low), []);
    }

    #[test]
    fn the_maximum_list_works_from_the_keyboard() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.model.capture_size = Some((2560, 1440));
        p.relayout(&text);
        // Tab goes frame rate, quality, maximum, info, then on to codec.
        p.focus = Some(Id::Select(Select::Fps));
        let mut order = Vec::new();
        for _ in 0..4 {
            p.key_down(VK_TAB, Mods::default());
            order.push(p.focus);
        }
        assert_eq!(
            order,
            [Some(Id::Select(Select::Quality)), Some(Id::Select(Select::MaxBitrate)), Some(Id::QualityInfo), Some(Id::Select(Select::Codec))]
        );
        // Down opens the list on the current choice (Auto), Down again
        // moves to 100, Enter picks it and leaves focus on the button.
        p.focus = Some(Id::Select(Select::MaxBitrate));
        p.key_down(VK_DOWN, Mods::default());
        assert_eq!(p.dropdown, Some(Dropdown { select: Select::MaxBitrate, highlight: 0, first: 0 }));
        p.key_down(VK_DOWN, Mods::default());
        p.key_down(VK_RETURN, Mods::default());
        assert_eq!(p.settings().video.max_mbps, Some(100));
        assert_eq!(p.dropdown, None);
        assert_eq!(p.focus, Some(Id::Select(Select::MaxBitrate)));
        // Esc closes without a change; Home and Space pick Auto again.
        p.key_down(VK_DOWN, Mods::default());
        p.key_down(VK_END, Mods::default());
        p.key_down(VK_ESCAPE, Mods::default());
        assert_eq!(p.settings().video.max_mbps, Some(100));
        p.key_down(VK_DOWN, Mods::default());
        p.key_down(VK_HOME, Mods::default());
        p.key_down(VK_SPACE, Mods::default());
        assert_eq!(p.settings().video.max_mbps, None);
        // The open list sits under its button.
        p.relayout(&text);
        p.key_down(VK_DOWN, Mods::default());
        p.relayout(&text);
        let rect = |kind: fn(&Kind) -> bool| p.items.iter().find(|i| kind(&i.kind)).map(|i| i.rect).unwrap();
        let button = p.items.iter().find(|i| i.id == Some(Id::Select(Select::MaxBitrate))).unwrap().rect;
        let list = rect(|k| matches!(k, Kind::Popover { .. }));
        assert_eq!(list.x, button.x);
        assert!(list.y >= button.bottom() && list.y <= button.bottom() + 8.0, "{list:?} under {button:?}");
    }

    #[test]
    fn the_quality_row_fits_the_panel() {
        let text = Text::new().unwrap();
        let mut widths = Vec::new();
        for size in [Some((2560, 1440)), None] {
            for max in [None, Some(250), Some(1000)] {
                let mut cfg = Config::default();
                cfg.video.max_mbps = max;
                let mut p = panel(cfg);
                p.model.capture_size = size;
                p.relayout(&text);
                let rect = |id| p.items.iter().find(|i| i.id == Some(id)).unwrap().rect;
                let row = [Id::Select(Select::Fps), Id::Select(Select::Quality), Id::Select(Select::MaxBitrate), Id::QualityInfo].map(rect);
                for pair in row.windows(2) {
                    assert!(pair[0].right() <= pair[1].x, "{pair:?}");
                    assert_eq!(pair[0].y, pair[1].y);
                }
                assert!(row[3].right() <= p.size.0 - 24.0);
                widths.push(row[2].w);
            }
        }
        // The button keeps its width, so nothing after it moves.
        assert!(widths.iter().all(|&w| w == widths[0]), "{widths:?}");
    }

    #[test]
    fn choosing_a_maximum_never_rewrites_the_peak_average() {
        let mut p = panel(Config::from_toml("[video]\nbitrate_mbps = 160\nrate_control = \"peak\"\naverage_mbps = 155\n").unwrap());
        p.model.capture_size = Some((2560, 1440));
        p.activate(Id::Choice(Select::MaxBitrate, 2));
        let draft = p.settings();
        assert_eq!((draft.video.max_mbps, draft.video.average_mbps), (Some(150), Some(155)));
        assert_eq!(draft.rate_control(draft.max_mbps(p.model.capture_size)).unwrap(), RateControl::Peak { average_mbps: 150 });
        assert!(draft.validate().is_ok());
        p.activate(Id::Choice(Select::MaxBitrate, 0));
        assert_eq!(p.settings().video.average_mbps, Some(155));
        let back = p.settings();
        assert_eq!(back.rate_control(back.max_mbps(p.model.capture_size)).unwrap(), RateControl::Peak { average_mbps: 155 });
    }

    #[test]
    fn arrow_keys_and_enter_pick_from_the_list() {
        let mut p = panel(Config::default());
        p.focus = Some(Id::Select(Select::RecordingAudio));
        p.key_down(VK_DOWN, Mods::default());
        assert_eq!(p.dropdown.map(|d| d.highlight), Some(3));
        p.key_down(VK_UP, Mods::default());
        p.key_down(VK_RETURN, Mods::default());
        assert_eq!(p.settings().recording_layout().unwrap(), TrackLayout::Three);
        assert_eq!(p.focus, Some(Id::Select(Select::RecordingAudio)));
    }

    #[test]
    fn a_missing_device_keeps_its_not_connected_label() {
        let mut cfg = Config::default();
        cfg.audio.mic_device = "{gone}".into();
        cfg.audio.mic_device_name = "Headset".into();
        let p = panel(cfg);
        assert_eq!(p.select_label(Select::Device(DeviceKind::Mic)), "Headset (not connected)");
        assert_eq!(p.choices(Select::Device(DeviceKind::Mic))[0].label, "Windows default");
    }

    /// The chime's volume previews the panel asked for, in order.
    fn previews(effects: &[Effect]) -> Vec<u8> {
        effects.iter().filter_map(|e| if let Effect::Send(Action::PreviewChime(v)) = e { Some(*v) } else { None }).collect()
    }

    /// Says `s` somewhere on the panel.
    fn shows(p: &Panel, s: &str) -> bool {
        p.items.iter().any(|i| matches!(&i.kind, Kind::Label { text, .. } if text == s))
    }

    /// The volume slider's value and drag state, as laid out to be painted.
    fn slider_shown(p: &Panel) -> (u8, bool) {
        p.items
            .iter()
            .find_map(|i| match i.kind {
                Kind::Slider { value, dragging } if i.id == Some(Id::Volume) => Some((value, dragging)),
                _ => None,
            })
            .expect("the volume slider")
    }

    /// A pointer move as `ui.rs` handles it.
    fn move_to(p: &mut Panel, text: &Text, x: f32, y: f32) {
        if p.mouse_move(x, y) == Redraw::Layout {
            p.relayout(text);
        }
    }

    #[test]
    fn slider_positions_and_values_agree() {
        let r = super::super::theme::Rect::new(100.0, 0.0, 220.0, 32.0);
        for v in 0..=100 {
            assert_eq!(slider_value(r, slider_x(r, v)), v);
        }
        // The thumb stays inside the control; past an end reads as the end.
        assert_eq!(slider_x(r, 0), 108.0);
        assert_eq!(slider_x(r, 100), 312.0);
        assert_eq!(slider_value(r, -500.0), 0);
        assert_eq!(slider_value(r, 5000.0), 100);
    }

    #[test]
    fn a_click_on_the_volume_track_jumps_there_and_is_heard_once_let_go() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let y = r.center_y();
        assert!(previews(&p.mouse_down(slider_x(r, 25), y)).is_empty());
        assert_eq!(p.settings().notice.volume, 25);
        assert_eq!(previews(&p.mouse_up(slider_x(r, 25), y)), [25]);
        assert!(p.volume_grab.is_none());
        assert!(p.dirty());
    }

    #[test]
    fn the_volume_thumb_and_its_reading_follow_a_drag() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());

        // Taken off-centre, the thumb doesn't jump.
        p.mouse_down(at(67) + 5.0, y);
        assert_eq!(p.settings().notice.volume, 67);
        // Each move that changes the volume is laid out, so the thumb and
        // the percentage are painted where the pointer is.
        move_to(&mut p, &text, at(40) + 5.0, y + 30.0);
        assert_eq!(p.settings().notice.volume, 40);
        assert_eq!(slider_shown(&p), (40, true));
        assert!(shows(&p, "40%") && !shows(&p, "67%"));
        // In steps of 1, silently.
        assert_eq!(p.mouse_move(at(40) + 5.3, y + 30.0), Redraw::None);
        // Outside the window too (the mouse is captured).
        p.mouse_leave();
        move_to(&mut p, &text, 5000.0, -200.0);
        assert_eq!(slider_shown(&p), (100, true));
        assert!(shows(&p, "100%"));
        assert_eq!(previews(&p.mouse_up(5000.0, -200.0)), [100]);
        p.relayout(&text);
        assert_eq!(slider_shown(&p), (100, false));
    }

    #[test]
    fn the_volume_is_where_the_button_is_let_go() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());
        // The last move reports 30%, the release comes past the left end:
        // Off, so nothing to hear.
        p.mouse_down(at(67) - 3.0, y);
        p.mouse_move(at(30) - 3.0, y);
        assert_eq!(p.settings().notice.volume, 30);
        assert!(previews(&p.mouse_up(-300.0, y)).is_empty());
        assert_eq!(p.settings().notice.volume, 0);
        // With the grab offset: taken 3 to the left of the thumb's centre.
        p.mouse_down(at(0) + 3.0, y);
        p.mouse_move(at(20) + 3.0, y);
        assert_eq!(previews(&p.mouse_up(at(45) + 3.0, y)), [45]);
    }

    #[test]
    fn losing_the_mouse_capture_ends_a_volume_drag_where_it_is() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());
        p.mouse_down(at(50), y);
        assert_eq!(previews(&p.end_volume_drag()), [50]);
        assert!(p.end_volume_drag().is_empty());
        p.mouse_move(at(80), y);
        assert_eq!(p.settings().notice.volume, 50);
    }

    #[test]
    fn a_volume_drag_ends_when_the_keyboard_takes_the_focus() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());
        p.mouse_down(at(67), y);
        p.mouse_move(at(50), y);
        // Shift+Tab to the mute button ends the drag, heard as if let go.
        let back = Mods { shift: true, ..Mods::default() };
        assert_eq!(previews(&p.key_down(VK_TAB, back).unwrap()), [50]);
        assert!(p.volume_grab.is_none());
        assert_eq!(p.focus, Some(Id::Mute));
        // Once more to the saved notice, silently.
        assert!(previews(&p.key_down(VK_TAB, back).unwrap()).is_empty());
        assert_eq!(p.focus, Some(Id::Select(Select::Notice)));
        // Down opens its list; the pointer still held changes nothing
        // behind it, and letting go is not heard.
        p.relayout(&text);
        p.key_down(VK_DOWN, Mods::default());
        assert!(p.dropdown.is_some());
        p.mouse_move(at(90), y);
        assert!(previews(&p.mouse_up(at(90), y)).is_empty());
        assert_eq!(p.settings().notice.volume, 50);
    }

    #[test]
    fn a_volume_key_takes_over_a_drag() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());
        p.mouse_down(at(67), y);
        p.mouse_move(at(40), y);
        // Home while the thumb is held: off, and it stays off when the
        // button is let go where it was.
        assert!(previews(&p.key_down(VK_HOME, Mods::default()).unwrap()).is_empty());
        assert!(p.volume_grab.is_none());
        assert!(previews(&p.key_up(VK_HOME, Mods::default()).unwrap()).is_empty());
        assert!(previews(&p.mouse_up(at(40), y)).is_empty());
        assert_eq!(p.settings().notice.volume, 0);
    }

    #[test]
    fn a_held_thumb_over_another_control_is_painted_again() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (x, y) = (slider_x(r, 67), r.center_y());
        p.mouse_down(x, y);
        // Straight up onto the saved notice: the volume is the same, but
        // what is under the pointer is not.
        let above = p.rect_of(Id::Select(Select::Notice)).unwrap().center_y();
        assert_eq!(p.mouse_move(x, above), Redraw::Paint);
        assert_eq!(p.mouse_move(x, above), Redraw::None);
        assert_eq!(p.settings().notice.volume, 67);
    }

    #[test]
    fn a_volume_drag_says_saving_only_once_it_ends() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());
        p.mouse_down(at(67), y);
        move_to(&mut p, &text, at(40), y);
        assert!(!shows(&p, "Saving\u{2026}"), "held: nothing is being saved yet");
        p.mouse_up(at(40), y);
        p.relayout(&text);
        assert!(shows(&p, "Saving\u{2026}"));
    }

    #[test]
    fn a_volume_drag_saves_once_when_it_ends() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());
        p.mouse_down(at(67), y);
        p.mouse_move(at(50), y);
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(!sends_settings(&p.tick()), "saved during the drag");
        p.mouse_up(at(50), y);
        assert_eq!(sent_settings(p.tick()).expect("saved once let go").notice.volume, 50);
        assert!(!sends_settings(&p.tick()), "saved twice");
    }

    #[test]
    fn back_to_off_while_a_save_is_in_flight_is_saved_on_close() {
        let text = Text::new().unwrap();
        let mut cfg = Config::default();
        cfg.notice.volume = 0;
        let mut p = panel(cfg);
        p.relayout(&text);
        let r = p.rect_of(Id::Volume).unwrap();
        let (at, y) = (|v| slider_x(r, v), r.center_y());
        // Dragged to 50% and let go: saved, not yet reported back.
        p.mouse_down(at(0), y);
        p.mouse_move(at(50), y);
        p.mouse_up(at(50), y);
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert_eq!(sent_settings(p.tick()).expect("sent").notice.volume, 50);
        // Back to Off, the model's own value, and Esc before the app
        // reports 50% back: Off is sent, or 50% would stay.
        p.mouse_down(at(50), y);
        p.mouse_move(at(0), y);
        p.mouse_up(at(0), y);
        assert_eq!(p.settings().notice.volume, 0);
        assert_eq!(sent_settings(p.on_close()).expect("Off saved").notice.volume, 0);
    }

    #[test]
    fn the_volume_slider_from_the_keyboard() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        // In the tab order, right after the mute button.
        p.focus = Some(Id::Mute);
        p.key_down(VK_TAB, Mods::default());
        assert_eq!(p.focus, Some(Id::Volume));
        assert!(p.focus_visible);

        // Each press steps at once and is heard once let go.
        let press = |p: &mut Panel, vk| {
            assert!(previews(&p.key_down(vk, Mods::default()).expect("used")).is_empty());
            previews(&p.key_up(vk, Mods::default()).expect("used"))
        };
        assert_eq!(press(&mut p, VK_RIGHT), [72]);
        assert_eq!(press(&mut p, VK_LEFT), [67]);
        assert_eq!(press(&mut p, VK_END), [100]);
        assert_eq!(press(&mut p, VK_RIGHT), [100], "at the end: the same level again");
        assert!(press(&mut p, VK_HOME).is_empty(), "off: nothing to hear");
        assert_eq!(p.settings().notice.volume, 0);
        assert!(press(&mut p, VK_LEFT).is_empty());
        assert_eq!(press(&mut p, VK_RIGHT), [5]);

        // Held: it keeps stepping, silently, and is heard once on release.
        assert!(previews(&p.key_down(VK_RIGHT, Mods::default()).unwrap()).is_empty());
        assert!(previews(&p.key_repeat(VK_RIGHT, Mods::default()).unwrap()).is_empty());
        assert!(previews(&p.key_repeat(VK_RIGHT, Mods::default()).unwrap()).is_empty());
        assert_eq!(p.settings().notice.volume, 20);
        assert_eq!(previews(&p.key_up(VK_RIGHT, Mods::default()).unwrap()), [20]);

        // Let go once the focus has moved on: not heard.
        p.key_down(VK_RIGHT, Mods::default());
        p.key_down(VK_TAB, Mods::default());
        assert_ne!(p.focus, Some(Id::Volume));
        assert!(p.key_up(VK_RIGHT, Mods::default()).is_none());
        assert_eq!(p.settings().notice.volume, 25);

        // A key another control had when it went down isn't heard here.
        p.focus = Some(Id::Select(Select::Notice));
        p.key_down(VK_END, Mods::default());
        p.focus = Some(Id::Volume);
        assert!(previews(&p.key_up(VK_END, Mods::default()).unwrap_or_default()).is_empty());
        assert_eq!(p.settings().notice.volume, 25);

        // Enter and Space do nothing to it; the arrows elsewhere aren't used.
        p.focus = Some(Id::Volume);
        assert!(previews(&p.key_down(VK_RETURN, Mods::default()).unwrap()).is_empty());
        assert_eq!(p.settings().notice.volume, 25);
        p.focus = Some(Id::Select(Select::Notice));
        assert!(p.key_down(VK_RIGHT, Mods::default()).is_none());
        assert_eq!(p.settings().notice.volume, 25);
    }

    #[test]
    fn the_volume_slider_reads_off_and_is_disabled_while_the_sound_is() {
        let text = Text::new().unwrap();
        let mut cfg = Config::default();
        let mut p = panel(cfg.clone());
        p.relayout(&text);
        assert!(shows(&p, "67%") && shows(&p, "Chime volume"));
        assert!(!shows(&p, "Off"));
        cfg.notice.volume = 0;
        p = panel(cfg.clone());
        p.relayout(&text);
        assert!(shows(&p, "Off"));
        assert!(p.items.iter().any(|i| i.id == Some(Id::Volume) && i.enabled));

        // `notice.sound = false`: dimmed and out of reach.
        cfg.notice.volume = 40;
        cfg.notice.sound = false;
        p = panel(cfg);
        p.relayout(&text);
        let item = p.items.iter().find(|i| i.id == Some(Id::Volume)).unwrap();
        assert!(!item.enabled);
        assert!(matches!(item.kind, Kind::Slider { value: 40, dragging: false }));
        assert!(shows(&p, "Off"));
        let r = item.rect;
        assert_eq!(p.hit(slider_x(r, 40), r.center_y()), None);
        p.mouse_down(slider_x(r, 90), r.center_y());
        assert!(previews(&p.mouse_up(slider_x(r, 90), r.center_y())).is_empty());
        assert_eq!(p.settings().notice.volume, 40);
        p.focus = Some(Id::Select(Select::Notice));
        p.key_down(VK_TAB, Mods::default());
        assert_ne!(p.focus, Some(Id::Volume));
        p.focus = Some(Id::Volume);
        assert!(p.key_down(VK_RIGHT, Mods::default()).is_none());
        assert_eq!(p.settings().notice.volume, 40);
    }

    /// A click on a control as `ui.rs` delivers it: down, then up, in its
    /// middle. Returns what the release did.
    fn click(p: &mut Panel, id: Id) -> Vec<Effect> {
        let r = p.rect_of(id).expect("laid out");
        let mut out = p.mouse_down(r.x + r.w / 2.0, r.center_y());
        out.extend(p.mouse_up(r.x + r.w / 2.0, r.center_y()));
        out
    }

    /// The mute button's icon, as laid out.
    fn mute_icon(p: &Panel) -> Icon {
        p.items
            .iter()
            .find_map(|i| match i.kind {
                Kind::IconButton { icon, .. } if i.id == Some(Id::Mute) => Some(icon),
                _ => None,
            })
            .expect("the mute button")
    }

    fn enabled(p: &Panel, id: Id) -> bool {
        p.items.iter().find(|i| i.id == Some(id)).expect("laid out").enabled
    }

    fn chime(sound: bool, volume: u8) -> Config {
        let mut cfg = Config::default();
        cfg.notice.sound = sound;
        cfg.notice.volume = volume;
        cfg
    }

    #[test]
    fn the_chime_row_reads_mute_slider_value_test_and_fits() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let rect = |id| p.items.iter().find(|i| i.id == Some(id)).unwrap().rect;
        let row = [Id::Mute, Id::Volume, Id::TestChime].map(rect);
        for pair in row.windows(2) {
            assert!(pair[0].right() < pair[1].x, "{pair:?}");
            assert_eq!((pair[0].y, pair[0].h), (pair[1].y, pair[1].h));
        }
        // The mute button and the slider are as wide as the dropdowns
        // above them, and the mute button is an info button's size.
        let notice = rect(Id::Select(Select::Notice));
        assert_eq!((row[0].x, row[1].right()), (notice.x, notice.right()));
        assert_eq!((row[0].w, row[0].h), (rect(Id::QualityInfo).w, rect(Id::QualityInfo).h));
        // The value between the slider and Test.
        let value = p.items.iter().find(|i| matches!(&i.kind, Kind::Label { text, .. } if text == "67%")).unwrap().rect;
        assert!(row[1].right() < value.x && value.right() < row[2].x);
        // Narrower than the quality row, so it fits wherever that does.
        assert!(row[2].right() <= rect(Id::QualityInfo).right());
        assert!(row[2].right() <= p.size.0 - 24.0);
    }

    #[test]
    fn the_mute_button_turns_a_heard_chime_off_silently_and_keeps_its_volume() {
        let text = Text::new().unwrap();
        let mut p = panel(chime(true, 40));
        p.relayout(&text);
        assert_eq!(mute_icon(&p), Icon::Speaker);
        assert_eq!(p.tooltip(Id::Mute), Some(vec!["Mute the chime".to_string()]));
        assert!(enabled(&p, Id::TestChime));

        let out = click(&mut p, Id::Mute);
        assert!(previews(&out).is_empty(), "muting is silent");
        assert_eq!(writes(&out), 0, "saved before the pause");
        assert!(p.save_pending(), "the click sets the pause before the save");
        assert!(!p.settings().notice.sound);
        assert_eq!(p.settings().notice.volume, 40);
        p.relayout(&text);
        // The slider's own off state: dimmed at its kept value, "Off".
        assert_eq!(mute_icon(&p), Icon::SpeakerMuted);
        assert_eq!(p.tooltip(Id::Mute), Some(vec!["Unmute the chime".to_string()]));
        assert_eq!(slider_shown(&p), (40, false));
        assert!(!enabled(&p, Id::Volume) && !enabled(&p, Id::TestChime));
        assert!(shows(&p, "Off") && !shows(&p, "40%"));
        // Saved the usual way: once, after the pause.
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        let tick = p.tick();
        assert_eq!(writes(&tick), 1);
        let saved = sent_settings(tick).expect("saved");
        assert_eq!((saved.notice.sound, saved.notice.volume), (false, 40));
        assert_eq!(writes(&p.tick()) + writes(&p.on_close()), 0, "saved twice");
    }

    #[test]
    fn unmuting_turns_the_chime_on_and_is_heard_once_at_its_level() {
        let text = Text::new().unwrap();
        // Off in the settings file, at 40: on at 40, heard at 40.
        let mut p = panel(chime(false, 40));
        p.relayout(&text);
        assert_eq!(mute_icon(&p), Icon::SpeakerMuted);
        assert_eq!(previews(&click(&mut p, Id::Mute)), [40]);
        assert_eq!((p.settings().notice.sound, p.settings().notice.volume), (true, 40));
        p.relayout(&text);
        assert_eq!(mute_icon(&p), Icon::Speaker);
        assert!(enabled(&p, Id::Volume) && enabled(&p, Id::TestChime) && shows(&p, "40%"));

        // Off, and at 0 as well: on at the default, so it can be heard.
        let mut p = panel(chime(false, 0));
        p.relayout(&text);
        assert_eq!(previews(&click(&mut p, Id::Mute)), [crate::chime_volume::DEFAULT]);
        assert_eq!((p.settings().notice.sound, p.settings().notice.volume), (true, crate::chime_volume::DEFAULT));
    }

    #[test]
    fn the_mute_button_at_volume_0_brings_back_the_default() {
        let text = Text::new().unwrap();
        let mut p = panel(chime(true, 0));
        p.relayout(&text);
        assert_eq!(mute_icon(&p), Icon::SpeakerMuted);
        assert_eq!(p.tooltip(Id::Mute), Some(vec!["Unmute the chime".to_string()]));
        // The slider stays usable at 0; Test has nothing to play.
        assert!(enabled(&p, Id::Volume) && !enabled(&p, Id::TestChime));
        assert_eq!(previews(&click(&mut p, Id::Mute)), [67]);
        assert_eq!((p.settings().notice.sound, p.settings().notice.volume), (true, 67));
        p.relayout(&text);
        assert_eq!(slider_shown(&p), (67, false));
        assert!(shows(&p, "67%"));
    }

    #[test]
    fn test_plays_the_chime_at_the_level_shown_and_changes_nothing() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let out = click(&mut p, Id::TestChime);
        assert_eq!(previews(&out), [67]);
        assert!(p.draft.is_none() && !p.save_pending() && !p.dirty());
        // Nothing is written at the click, after the pause, or on closing.
        assert_eq!(writes(&out) + writes(&p.tick()) + writes(&p.on_close()), 0);

        // A level not saved yet is the one heard.
        let mut p = panel(Config::default());
        p.relayout(&text);
        p.focus = Some(Id::Volume);
        p.key_down(VK_LEFT, Mods::default());
        p.key_up(VK_LEFT, Mods::default());
        p.relayout(&text);
        assert_eq!(previews(&click(&mut p, Id::TestChime)), [62]);
        assert_eq!(p.settings().notice.volume, 62);
    }

    #[test]
    fn test_is_disabled_while_the_chime_cannot_be_heard() {
        let text = Text::new().unwrap();
        for (sound, volume) in [(false, 67), (true, 0)] {
            let mut p = panel(chime(sound, volume));
            p.relayout(&text);
            let item = p.items.iter().find(|i| i.id == Some(Id::TestChime)).unwrap();
            assert!(!item.enabled);
            assert!(matches!(&item.kind, Kind::Button { label, style: ButtonStyle::Secondary, .. } if label == "Test"));
            let r = item.rect;
            assert_eq!(p.hit(r.x + r.w / 2.0, r.center_y()), None);
            p.mouse_down(r.x + r.w / 2.0, r.center_y());
            assert!(previews(&p.mouse_up(r.x + r.w / 2.0, r.center_y())).is_empty());
            // Not reached from the keyboard either.
            p.focus = Some(Id::TestChime);
            assert!(previews(&p.key_down(VK_RETURN, Mods::default()).unwrap_or_default()).is_empty());
            assert!(p.draft.is_none());
        }
    }

    #[test]
    fn the_chime_row_in_the_tab_order() {
        let text = Text::new().unwrap();
        let tab = |p: &mut Panel, forward: bool| {
            p.key_down(VK_TAB, Mods { shift: !forward, ..Mods::default() });
            p.focus
        };
        let mut p = panel(Config::default());
        p.relayout(&text);
        p.focus = Some(Id::Select(Select::Notice));
        assert_eq!(tab(&mut p, true), Some(Id::Mute));
        assert!(p.focus_visible);
        assert_eq!(tab(&mut p, true), Some(Id::Volume));
        assert_eq!(tab(&mut p, true), Some(Id::TestChime));
        assert_eq!(tab(&mut p, false), Some(Id::Volume));
        assert_eq!(tab(&mut p, false), Some(Id::Mute));
        assert_eq!(tab(&mut p, false), Some(Id::Select(Select::Notice)));

        // Muted: the slider and Test are passed over.
        let mut p = panel(chime(false, 67));
        p.relayout(&text);
        p.focus = Some(Id::Select(Select::Notice));
        assert_eq!(tab(&mut p, true), Some(Id::Mute));
        let next = tab(&mut p, true);
        assert!(!matches!(next, Some(Id::Volume | Id::TestChime)), "{next:?}");
    }

    #[test]
    fn enter_and_space_press_the_chime_buttons_once_per_press() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        let none = Mods::default();
        p.focus = Some(Id::Mute);
        // Enter mutes; held, it doesn't unmute again.
        assert!(previews(&p.key_down(VK_RETURN, none).unwrap()).is_empty());
        assert!(!p.settings().notice.sound);
        assert!(p.key_repeat(VK_RETURN, none).unwrap().is_empty());
        assert!(!p.settings().notice.sound);
        p.key_up(VK_RETURN, none);
        p.relayout(&text);
        // Space unmutes, heard once; held, nothing more.
        assert_eq!(previews(&p.key_down(VK_SPACE, none).unwrap()), [67]);
        assert!(p.settings().notice.sound);
        assert!(p.key_repeat(VK_SPACE, none).unwrap().is_empty());
        assert!(p.key_up(VK_SPACE, none).is_none_or(|out| previews(&out).is_empty()));
        assert_eq!(p.focus, Some(Id::Mute));
        p.relayout(&text);

        p.focus = Some(Id::TestChime);
        for vk in [VK_RETURN, VK_SPACE] {
            assert_eq!(previews(&p.key_down(vk, none).unwrap()), [67]);
            assert!(p.key_repeat(vk, none).unwrap().is_empty());
            assert!(p.key_up(vk, none).is_none_or(|out| previews(&out).is_empty()));
        }
        assert!(p.settings().notice.sound && p.settings().notice.volume == 67);
    }

    #[test]
    fn a_press_on_a_chime_button_ends_a_drag_whose_release_was_lost() {
        let text = Text::new().unwrap();
        for button in [Id::TestChime, Id::Mute] {
            let mut p = panel(Config::default());
            p.relayout(&text);
            let r = p.rect_of(Id::Volume).unwrap();
            let (at, y) = (|v| slider_x(r, v), r.center_y());
            p.mouse_down(at(67), y);
            p.mouse_move(at(50), y);
            // No button-up: the next press is on the button.
            let out = click(&mut p, button);
            assert!(p.volume_grab.is_none());
            // The slider stays where the drag left it, never under the
            // button; Test plays that level once, Mute is silent.
            assert_eq!(p.settings().notice.volume, 50);
            let heard = previews(&out);
            if button == Id::TestChime {
                assert_eq!(heard, [50]);
                assert!(p.settings().notice.sound);
            } else {
                assert!(heard.is_empty());
                assert!(!p.settings().notice.sound);
            }
            // And it is saved once, as a drag's end would be.
            assert_eq!(writes(&out), 0, "saved before the pause");
            assert!(p.save_pending(), "the press sets the pause before the save");
            p.save_at = Some(Instant::now() - Duration::from_millis(1));
            let tick = p.tick();
            assert_eq!(writes(&tick), 1);
            assert_eq!(sent_settings(tick).expect("saved once").notice.volume, 50);
            assert_eq!(writes(&p.tick()) + writes(&p.on_close()), 0, "saved twice");
        }
    }

    #[test]
    fn a_volume_key_held_over_a_button_press_is_not_heard_again() {
        let text = Text::new().unwrap();
        let none = Mods::default();
        // Home to Off, the mute button brings back the default and plays
        // it; Home let go back on the slider has nothing left to say.
        let mut p = panel(Config::default());
        p.relayout(&text);
        p.focus = Some(Id::Volume);
        p.key_down(VK_HOME, none);
        p.relayout(&text);
        assert_eq!(previews(&click(&mut p, Id::Mute)), [67]);
        p.focus = Some(Id::Volume);
        assert!(p.key_up(VK_HOME, none).is_none_or(|out| previews(&out).is_empty()));

        // The same for Test: the step to 62 is heard once, at the click.
        let mut p = panel(Config::default());
        p.relayout(&text);
        p.focus = Some(Id::Volume);
        p.key_down(VK_LEFT, none);
        p.relayout(&text);
        assert_eq!(previews(&click(&mut p, Id::TestChime)), [62]);
        p.focus = Some(Id::Volume);
        assert!(p.key_up(VK_LEFT, none).is_none_or(|out| previews(&out).is_empty()));
    }

    #[test]
    fn an_earlier_save_reported_back_does_not_call_a_newer_change_saved() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        click(&mut p, Id::Mute);
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        let muted = sent_settings(p.tick()).expect("sent");
        // Unmuted again before the app reports the mute back.
        p.relayout(&text);
        click(&mut p, Id::Mute);
        let mut m = p.model.clone();
        m.settings = muted;
        p.set_model(m);
        assert!(p.status.is_none(), "\"Saved.\" over a change still to be saved");
        assert!(p.save_pending() && p.settings().notice.sound);
        // The unmute's own save is the one that says so.
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        let unmuted = sent_settings(p.tick()).expect("sent");
        let mut m = p.model.clone();
        m.settings = unmuted;
        p.set_model(m);
        assert!(matches!(&p.status, Some(Status::Info(s)) if s.starts_with("Saved.")));
    }

    #[test]
    fn on_a_narrow_panel_test_stays_inside_the_window_or_is_left_out() {
        let text = Text::new().unwrap();
        let at = |w: f32| {
            let mut p = Panel::new(super::super::test_model(Config::default()), (w, 944.0), super::super::TEST_SYSTEM);
            p.tab = Tab::Settings;
            p.relayout(&text);
            p
        };
        // A 720-wide portrait screen at 150%: the slider gives way and
        // Test still ends inside the panel's padding.
        let p = at(416.0);
        let (slider, test) = (p.rect_of(Id::Volume).unwrap(), p.rect_of(Id::TestChime).expect("Test fits"));
        assert!(slider.w >= 2.0 * super::super::view::SLIDER_THUMB && slider.w < at(920.0).rect_of(Id::Volume).unwrap().w);
        assert!(slider.right() < test.x && test.right() <= 416.0 - 24.0 + 0.5, "{test:?}");

        // Too narrow for that: no Test, and Tab from the slider leaves the row.
        let mut p = at(360.0);
        assert!(p.rect_of(Id::TestChime).is_none());
        p.focus = Some(Id::Volume);
        p.key_down(VK_TAB, Mods::default());
        assert_ne!(p.focus, Some(Id::TestChime));
    }

    #[test]
    fn the_chime_buttons_during_a_save_in_flight() {
        let text = Text::new().unwrap();
        let mut p = panel(Config::default());
        p.relayout(&text);
        p.focus = Some(Id::Volume);
        p.key_down(VK_HOME, Mods::default());
        p.key_down(VK_END, Mods::default());
        p.key_up(VK_END, Mods::default());
        p.save_at = Some(Instant::now() - Duration::from_millis(1));
        assert_eq!(sent_settings(p.tick()).expect("sent").notice.volume, 100);
        assert!(p.saving());
        p.relayout(&text);

        // Test sends nothing and leaves the save in flight alone.
        assert_eq!(previews(&click(&mut p, Id::TestChime)), [100]);
        assert!(!sends_settings(&p.tick()) && !p.save_pending() && p.saving());
        assert!(!p.dirty());

        // Mute before the app reports 100% back: muted at 100% is what is
        // sent, on close as on the next tick.
        click(&mut p, Id::Mute);
        let saved = sent_settings(p.on_close()).expect("muted saved");
        assert_eq!((saved.notice.sound, saved.notice.volume), (false, 100));
    }
}
