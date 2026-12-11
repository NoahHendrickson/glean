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

use crate::config::{Config, Hotkey, NoticeCorner, OverlayMonitor, ReplayStorage, TrackLayout};
use crate::media::VideoCodec;

use super::format::{self, Mods};
use super::render::Text;
use super::view::{Item, Kind};
use super::{Action, Model};

/// How long "Click again to delete" stays armed.
const CONFIRM_WINDOW: Duration = Duration::from_secs(3);

/// How long "Up to date" shows after a check.
const UP_TO_DATE_FOR: Duration = Duration::from_secs(4);

/// Scroll distance for one wheel notch, in DIPs (six grid units).
const WHEEL_STEP: f32 = 48.0;

pub const FPS_CHOICES: [u32; 4] = [60, 120, 144, 240];
/// (min, max, step) in Mbps.
pub const BITRATE_RANGE: (u32, u32, u32) = (20, 400, 10);
/// Replay length presets, in seconds.
pub const LENGTH_PRESETS: [u32; 5] = [30, 60, 120, 300, 600];
/// What `Config::validate` accepts for `replay.seconds`.
pub const LENGTH_RANGE: (u32, u32) = (5, 1800);
/// The custom length field holds at most this many characters.
const LENGTH_MAX_CHARS: usize = 12;

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_UP: u16 = 0x26;
const VK_DOWN: u16 = 0x28;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_F4: u16 = 0x73;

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
    /// AV1 or HEVC.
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
/// by default; HEVC for players that can't open AV1. (A GPU without AV1
/// encodes HEVC either way; the capture label says so.)
const CODEC_CHOICES: [(VideoCodec, &str, &str); 2] = [
    (VideoCodec::Av1, "AV1", "smallest files"),
    (VideoCodec::Hevc, "HEVC", "plays almost everywhere"),
];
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
}

impl Choice {
    fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), detail: None }
    }

    /// A choice from a table; an empty detail means none.
    fn detailed<T>(&(_, label, detail): &(T, &str, &str)) -> Self {
        Self { label: label.into(), detail: (!detail.is_empty()).then(|| detail.into()) }
    }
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
    BitrateDown,
    BitrateUp,
    /// A frame rate segment.
    Fps(u32),
    /// A replay length preset segment.
    Length(u32),
    /// The "Custom" replay length segment: opens the field.
    LengthCustom,
    /// The custom replay length field.
    LengthField,
    /// The info button beside the replay buffer: hovering or focusing it
    /// shows what the running buffer is doing.
    BufferInfo,
    /// A dropdown's button.
    Select(Select),
    /// A row in the open dropdown's list.
    Choice(Select, usize),
    Hotkey(HotkeyField),
    HotkeyReset(HotkeyField),
    ChangeFolder,
    /// "Check for updates automatically".
    AutoUpdate,
    CheckUpdates,
    /// "Update to X.Y.Z".
    InstallUpdate,
    /// "Update available" in the header: shows the Updates section.
    UpdateLink,
    Apply,
    Revert,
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
}

pub enum Status {
    Error(String),
    Info(String),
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
    pointer: Option<(f32, f32)>,
    /// Per-tab scroll offset, and the maximum computed by the last layout.
    pub scroll: [f32; 2],
    pub scroll_max: [f32; 2],
    pub confirm_delete: Option<(PathBuf, Instant)>,
    /// Edited settings; None while they match the model.
    pub draft: Option<Config>,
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
    /// Shown next to Save.
    pub status: Option<Status>,
    /// The open dropdown, if any.
    pub dropdown: Option<Dropdown>,
    /// Rows the open dropdown shows at once; set by layout.
    pub dropdown_rows: usize,
    /// When an update check last finished while the panel was open. "Up
    /// to date" shows for a few seconds after it, then goes away.
    check_finished: Option<Instant>,
}

impl Panel {
    pub fn new(model: Model, size: (f32, f32)) -> Self {
        Self {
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
            capture: None,
            hotkeys_suspended: false,
            hotkey_error: None,
            length_edit: None,
            length_error: None,
            status: None,
            dropdown: None,
            dropdown_rows: usize::MAX,
            check_finished: None,
        }
    }

    /// The settings shown on the Settings tab: the draft if any.
    pub fn settings(&self) -> &Config {
        self.draft.as_ref().unwrap_or(&self.model.settings)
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

    /// The rows of a dropdown's list.
    pub fn choices(&self, select: Select) -> Vec<Choice> {
        match select {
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
        let i = self.chosen(select).unwrap_or(0);
        self.choices(select).into_iter().nth(i).map(|c| c.label).unwrap_or_default()
    }

    /// The saved replay length isn't one of the presets.
    pub fn custom_length(&self) -> bool {
        !LENGTH_PRESETS.contains(&self.settings().replay.seconds)
    }

    /// "Custom" is the selected length segment and its field is on screen:
    /// being typed into, or holding a length that isn't a preset.
    pub fn length_field_shown(&self) -> bool {
        self.length_edit.is_some() || self.custom_length()
    }

    /// Whether "Up to date" (the one quiet update status) should still
    /// show: only for a few seconds after a check finished.
    pub fn show_up_to_date(&self) -> bool {
        self.check_finished.is_some_and(|at| at.elapsed() < UP_TO_DATE_FOR)
    }

    fn open_dropdown(&mut self, select: Select) {
        let highlight = self.chosen(select).unwrap_or(0);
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

    /// Pick row `index` of a dropdown's list and close it.
    fn choose(&mut self, select: Select, index: usize) {
        self.close_dropdown();
        match select {
            Select::Codec => {
                if let Some(&(codec, ..)) = CODEC_CHOICES.get(index) {
                    self.edit(|c| c.video.codec = codec.config_name().into());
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
    fn dropdown_key(&mut self, d: Dropdown, vk: u16, mods: Mods) {
        let count = self.choices(d.select).len();
        let last = count.saturating_sub(1);
        let page = self.dropdown_rows.clamp(1, count.max(1));
        let highlight = match vk {
            VK_ESCAPE => return self.close_dropdown(),
            VK_RETURN | VK_SPACE => return self.choose(d.select, d.highlight),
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

    pub fn dirty(&self) -> bool {
        self.draft.as_ref().is_some_and(|d| *d != self.model.settings)
    }

    pub fn set_model(&mut self, model: Model) {
        if self.model.update.checking && !model.update.checking {
            self.check_finished = Some(Instant::now());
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
        // After Save the app saves the settings and reports them back;
        // once they match, the draft has done its job.
        if self.draft.as_ref() == Some(&self.model.settings) {
            self.draft = None;
        }
        if let Some((path, _)) = &self.confirm_delete
            && !self.model.clips.iter().any(|c| &c.path == path)
        {
            self.confirm_delete = None;
        }
    }

    /// Time-based state. Called from the refresh timer.
    pub fn tick(&mut self) {
        if let Some((_, at)) = &self.confirm_delete
            && at.elapsed() >= CONFIRM_WINDOW
        {
            self.confirm_delete = None;
        }
    }

    /// The overlay is closing: release the global hotkeys if a field still
    /// holds them.
    pub fn on_close(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        self.set_capture(None, &mut out);
        self.dropdown = None;
        out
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

    pub fn relayout(&mut self, text: &Text) {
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
        // An open dropdown is modal: only its rows and its own button
        // respond.
        match (self.dropdown, id) {
            (None, id) => id,
            (Some(d), Some(Id::Choice(s, i))) if s == d.select => Some(Id::Choice(s, i)),
            (Some(d), Some(Id::Select(s))) if s == d.select => Some(Id::Select(s)),
            (Some(_), _) => None,
        }
    }

    /// Returns true if the hover changed and the panel needs a repaint.
    pub fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        self.pointer = Some((x, y));
        let hover = self.hit(x, y);
        let changed = hover != self.hover;
        self.hover = hover;
        // The pointer drives the picker's highlight, as in a menu.
        if let (Some(Id::Choice(_, i)), Some(d)) = (hover, &mut self.dropdown)
            && d.highlight != i
        {
            d.highlight = i;
            return true;
        }
        changed
    }

    pub fn mouse_leave(&mut self) {
        self.pointer = None;
        self.hover = None;
        self.pressed = None;
    }

    pub fn mouse_down(&mut self, x: f32, y: f32) -> Vec<Effect> {
        let mut out = Vec::new();
        self.pointer = Some((x, y));
        let id = self.hit(x, y);
        // A click outside an open picker only closes it; one on the list's
        // padding does nothing.
        if self.dropdown.is_some() && id.is_none() {
            let on_list = self.items.iter().any(|i| matches!(i.kind, Kind::Popover { .. }) && i.rect.contains(x, y));
            if on_list {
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
        let id = self.hit(x, y);
        let pressed = self.pressed.take();
        match id {
            Some(id) if pressed == Some(id) => self.activate(id),
            _ => Vec::new(),
        }
    }

    /// `notches` is positive when the wheel turns away from the user.
    pub fn wheel(&mut self, notches: f32) {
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
            self.dropdown_key(d, vk, mods);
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
            // A preset was set or the edit cancelled, and the field went
            // away: focus the Custom segment instead.
            if self.focus == Some(Id::LengthField) && !self.length_field_shown() {
                self.focus = Some(Id::LengthCustom);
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
            VK_RETURN | VK_SPACE => {
                if let Some(id) = self.focus {
                    out = self.activate(id);
                }
            }
            _ => return None,
        }
        Some(out)
    }

    /// Returns effects if the key was used.
    pub fn key_up(&mut self, vk: u16, mods: Mods) -> Option<Vec<Effect>> {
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

    /// Start or stop listening for a hotkey, telling the app to suspend or
    /// restore its global hotkeys on the transitions only.
    fn set_capture(&mut self, capture: Option<HotkeyField>, out: &mut Vec<Effect>) {
        self.capture = capture;
        let want = capture.is_some();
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

    /// Edit the draft, creating it from the current settings on first use.
    fn edit(&mut self, f: impl FnOnce(&mut Config)) {
        let draft = self.draft.get_or_insert_with(|| self.model.settings.clone());
        f(draft);
        self.status = None;
    }

    fn move_focus(&mut self, forward: bool) {
        self.focus_visible = true;
        let mut order: Vec<Id> = Vec::new();
        for item in &self.items {
            if let Some(id) = item.id
                && item.enabled
                && !matches!(id, Id::Choice(..))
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
            Id::BitrateDown => self.edit(|c| c.video.bitrate_mbps = step(c.video.bitrate_mbps, BITRATE_RANGE, false)),
            Id::BitrateUp => self.edit(|c| c.video.bitrate_mbps = step(c.video.bitrate_mbps, BITRATE_RANGE, true)),
            Id::Fps(v) => self.edit(|c| c.video.fps = v),
            Id::Length(secs) => {
                self.length_edit = None;
                self.length_error = None;
                self.edit(|c| c.replay.seconds = secs);
            }
            // "Custom": select it, show the field and type into it.
            Id::LengthCustom => {
                if self.length_edit.is_none() {
                    self.length_edit = Some(String::new());
                }
                self.focus = Some(Id::LengthField);
            }
            Id::LengthField => {
                if self.length_edit.is_none() {
                    self.length_edit = Some(String::new());
                }
            }
            // Nothing to do: its tooltip shows on hover and focus.
            Id::BufferInfo => {}
            Id::Select(select) => {
                if self.dropdown.is_some_and(|d| d.select == select) {
                    self.close_dropdown();
                } else {
                    self.open_dropdown(select);
                }
            }
            Id::Choice(select, i) => self.choose(select, i),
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
            Id::ChangeFolder => out.push(Effect::PickFolder),
            Id::AutoUpdate => self.edit(|c| c.updates.check_automatically = !c.updates.check_automatically),
            Id::CheckUpdates => out.push(Effect::Send(Action::CheckForUpdates)),
            Id::InstallUpdate => out.push(Effect::Send(Action::InstallUpdate)),
            Id::UpdateLink => {
                self.switch_tab(Tab::Settings, &mut out);
                // The Updates section is last: scroll to the end (layout
                // clamps it). Focus is deliberately not moved to "Update to
                // X.Y.Z", so a stray Enter can't start an install.
                self.scroll[Tab::Settings.index()] = f32::MAX;
            }
            Id::Apply => self.apply(&mut out),
            Id::Revert => {
                self.draft = None;
                self.dropdown = None;
                self.set_capture(None, &mut out);
                self.length_edit = None;
                self.length_error = None;
                self.hotkey_error = None;
                self.status = None;
            }
        }
        out
    }

    fn apply(&mut self, out: &mut Vec<Effect>) {
        self.set_capture(None, out);
        self.dropdown = None;
        self.commit_length(true);
        if self.length_edit.is_some() {
            return; // invalid length: its error is showing under the field
        }
        let cfg = self.settings().clone();
        // Checked first for a friendlier message than `validate`'s, shown
        // where it can be fixed.
        if let Some(e) = duplicate_hotkeys(&cfg) {
            self.hotkey_error = Some(e);
            self.status = Some(Status::Error("Fix the hotkeys before saving.".into()));
            return;
        }
        match cfg.validate() {
            Ok(()) => {
                let note = if self.model.settings.needs_capture_restart(&cfg) {
                    "Saved. The replay buffer is restarting."
                } else {
                    "Saved."
                };
                self.status = Some(Status::Info(note.into()));
                self.hotkey_error = None;
                self.draft = Some(cfg.clone());
                out.push(Effect::Send(Action::ApplySettings(Box::new(cfg))));
            }
            Err(e) => {
                let msg = sentence(&format!("{e:#}"));
                if msg.to_ascii_lowercase().contains("hotkey") {
                    self.hotkey_error = Some(msg);
                    self.status = Some(Status::Error("Fix the hotkeys before saving.".into()));
                } else {
                    self.status = Some(Status::Error(msg));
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

/// One step up or down a (min, max, step) range. Values off the grid snap
/// to the neighbouring grid value in the chosen direction.
pub fn step(v: u32, (min, max, step): (u32, u32, u32), up: bool) -> u32 {
    let next = if up {
        (v / step + 1) * step
    } else if v.is_multiple_of(step) {
        v.saturating_sub(step)
    } else {
        v - v % step
    };
    next.clamp(min, max)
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
    use super::super::{AudioDevices, StorageInfo};

    fn panel(cfg: Config) -> Panel {
        let model = Model {
            replay_on: true,
            buffered: Duration::ZERO,
            buffer_max: Duration::from_secs(120),
            buffer_bytes: 0,
            recording: None,
            capture_label: String::new(),
            game: None,
            clips: Vec::new(),
            clips_bytes: 0,
            settings: cfg,
            notice: None,
            system_ram_mb: 32_768,
            storage: StorageInfo::default(),
            audio_devices: AudioDevices::default(),
            update: Default::default(),
        };
        let mut p = Panel::new(model, (920.0, 944.0));
        p.tab = Tab::Settings;
        p
    }

    fn with_length(secs: u32) -> Config {
        let mut cfg = Config::default();
        cfg.replay.seconds = secs;
        cfg
    }

    #[test]
    fn length_presets_then_custom() {
        let mut p = panel(with_length(120));
        assert!(!p.length_field_shown());
        p.activate(Id::Length(300));
        assert_eq!(p.settings().replay.seconds, 300);
        assert!(!p.custom_length());
    }

    #[test]
    fn choosing_custom_opens_and_focuses_the_field() {
        let mut p = panel(with_length(120));
        p.activate(Id::LengthCustom);
        assert_eq!(p.length_edit.as_deref(), Some(""));
        assert_eq!(p.focus, Some(Id::LengthField));
        assert!(p.length_field_shown());

        for c in "3:30".chars() {
            p.char_input(c);
        }
        p.key_down(VK_RETURN, Mods::default());
        assert_eq!(p.settings().replay.seconds, 210);
        assert!(p.custom_length() && p.length_field_shown());
    }

    #[test]
    fn cancelling_custom_hands_focus_back_to_the_segment() {
        let mut p = panel(with_length(120));
        p.activate(Id::LengthCustom);
        p.key_down(VK_ESCAPE, Mods::default());
        assert!(p.length_edit.is_none());
        assert!(!p.length_field_shown());
        assert_eq!(p.focus, Some(Id::LengthCustom));
        assert_eq!(p.settings().replay.seconds, 120);
    }

    #[test]
    fn a_bad_custom_length_keeps_the_field_with_an_error() {
        let mut p = panel(with_length(120));
        p.activate(Id::LengthCustom);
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
    fn storage_dropdown_and_fps_segments() {
        let mut p = panel(Config::default());
        let storage = p.choices(Select::Storage);
        assert_eq!(storage[0].detail.as_deref(), Some("a few MB of RAM"));
        p.activate(Id::Choice(Select::Storage, 1));
        assert_eq!(p.settings().storage().unwrap(), ReplayStorage::Memory);

        p.activate(Id::Fps(FPS_CHOICES[2]));
        assert_eq!(p.settings().video.fps, FPS_CHOICES[2]);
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
        p.activate(Id::Choice(Select::Codec, 0));
        assert_eq!(p.settings().codec().unwrap(), VideoCodec::Av1);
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
}
