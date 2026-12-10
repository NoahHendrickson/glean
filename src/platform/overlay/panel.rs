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

use crate::config::{Config, Hotkey, ReplayStorage};

use super::format::{self, Mods};
use super::render::Text;
use super::view::{Item, Kind};
use super::{Action, Model};

/// How long "Click again to delete" stays armed.
const CONFIRM_WINDOW: Duration = Duration::from_secs(3);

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Track {
    Mix,
    Game,
    Mic,
}

impl Track {
    pub const ALL: [Track; 3] = [Track::Mix, Track::Game, Track::Mic];

    pub fn label(self) -> &'static str {
        match self {
            Track::Mix => "Mix",
            Track::Game => "Game",
            Track::Mic => "Mic",
        }
    }

    pub fn get(self, cfg: &Config) -> bool {
        match self {
            Track::Mix => cfg.audio.mix_track,
            Track::Game => cfg.audio.game_track,
            Track::Mic => cfg.audio.mic_track,
        }
    }

    fn toggle(self, cfg: &mut Config) {
        let v = match self {
            Track::Mix => &mut cfg.audio.mix_track,
            Track::Game => &mut cfg.audio.game_track,
            Track::Mic => &mut cfg.audio.mic_track,
        };
        *v = !*v;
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

/// An open device picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dropdown {
    pub kind: DeviceKind,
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
    OpenFolder,
    Card(usize),
    Reveal(usize),
    Delete(usize),
    Fps(u32),
    BitrateDown,
    BitrateUp,
    Length(u32),
    LengthCustom,
    /// "SSD" or "Memory" for the replay buffer.
    Storage(ReplayStorage),
    TenBit,
    Track(Track),
    /// A device picker's button.
    Device(DeviceKind),
    /// A row in the open device picker's list.
    DeviceOption(DeviceKind, usize),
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
    /// Shown next to Apply.
    pub status: Option<Status>,
    /// The open device picker, if any.
    pub dropdown: Option<Dropdown>,
    /// Rows the open picker shows at once; set by layout.
    pub dropdown_rows: usize,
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

    fn open_dropdown(&mut self, kind: DeviceKind) {
        let options = self.device_options(kind);
        let highlight = self.device_selected(kind, &options);
        self.dropdown = Some(Dropdown { kind, highlight, first: 0 });
        self.focus = Some(Id::Device(kind));
        self.scroll_dropdown_to_highlight();
    }

    fn close_dropdown(&mut self) {
        if let Some(d) = self.dropdown.take() {
            self.focus = Some(Id::Device(d.kind));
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

    fn choose_device(&mut self, kind: DeviceKind, index: usize) {
        if let Some(o) = self.device_options(kind).into_iter().nth(index) {
            let (id, _) = kind.get(self.settings());
            if o.id != id {
                self.edit(|c| kind.set(c, o.id, o.name));
            }
        }
        self.close_dropdown();
    }

    /// Keys while a device picker is open: it takes them all, so Esc
    /// closes the list rather than the panel.
    fn dropdown_key(&mut self, d: Dropdown, vk: u16, mods: Mods) {
        let count = self.device_options(d.kind).len();
        let last = count.saturating_sub(1);
        let page = self.dropdown_rows.clamp(1, count.max(1));
        let highlight = match vk {
            VK_ESCAPE => return self.close_dropdown(),
            VK_RETURN | VK_SPACE => return self.choose_device(d.kind, d.highlight),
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
        self.model = model;
        // The device list can change while a picker is open.
        if let Some(d) = self.dropdown {
            let count = self.device_options(d.kind).len();
            if let Some(open) = &mut self.dropdown {
                open.highlight = d.highlight.min(count.saturating_sub(1));
                open.first = d.first.min(open.highlight);
            }
        }
        // After Apply the app saves the settings and reports them back;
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
        // An open picker is modal: only its rows and its own button respond.
        match (self.dropdown, id) {
            (None, id) => id,
            (Some(d), Some(Id::DeviceOption(k, i))) if k == d.kind => Some(Id::DeviceOption(k, i)),
            (Some(d), Some(Id::Device(k))) if k == d.kind => Some(Id::Device(k)),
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
        if let (Some(Id::DeviceOption(_, i)), Some(d)) = (hover, &mut self.dropdown)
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
        if !matches!(id, Some(Id::DeviceOption(..))) {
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
        if self.length_edit.is_some() && id != Some(Id::LengthCustom) {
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
            let count = self.device_options(d.kind).len();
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
            // Down (or Alt+Down) on a focused picker opens it, like a
            // Windows combo box.
            VK_DOWN | VK_UP if matches!(self.focus, Some(Id::Device(_))) => {
                if let Some(Id::Device(kind)) = self.focus {
                    self.focus_visible = true;
                    self.open_dropdown(kind);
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
                && !matches!(id, Id::DeviceOption(..))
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
            Id::Replay => out.push(Effect::Send(Action::ToggleReplay)),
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
            Id::Fps(v) => self.edit(|c| c.video.fps = v),
            Id::BitrateDown => self.edit(|c| c.video.bitrate_mbps = step(c.video.bitrate_mbps, BITRATE_RANGE, false)),
            Id::BitrateUp => self.edit(|c| c.video.bitrate_mbps = step(c.video.bitrate_mbps, BITRATE_RANGE, true)),
            Id::Length(secs) => {
                self.length_edit = None;
                self.length_error = None;
                self.edit(|c| c.replay.seconds = secs);
            }
            Id::LengthCustom => {
                if self.length_edit.is_none() {
                    self.length_edit = Some(String::new());
                }
            }
            Id::Storage(storage) => self.edit(|c| c.replay.storage = storage.as_str().into()),
            Id::TenBit => self.edit(|c| c.video.ten_bit = !c.video.ten_bit),
            Id::Track(t) => self.edit(|c| t.toggle(c)),
            Id::Device(kind) => {
                if self.dropdown.is_some_and(|d| d.kind == kind) {
                    self.close_dropdown();
                } else {
                    self.open_dropdown(kind);
                }
            }
            Id::DeviceOption(kind, i) => self.choose_device(kind, i),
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
            self.status = Some(Status::Error("Fix the hotkeys before applying.".into()));
            return;
        }
        match cfg.validate() {
            Ok(()) => {
                let note = if self.model.settings.needs_capture_restart(&cfg) {
                    "Applied. The replay buffer is restarting."
                } else {
                    "Applied."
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
                    self.status = Some(Status::Error("Fix the hotkeys before applying.".into()));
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
