//! The Windows half of moving from glean (see `crate::rename`): where
//! glean's folders are, its "Start with Windows" entry, and the message
//! shown while it runs. Goes when `crate::rename` does. glean's lock is in
//! `tray::single_instance`, with Reverie's.

use std::path::Path;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{KEY_READ, KEY_SET_VALUE, REG_VALUE_TYPE, RegQueryValueExW, RegSetValueExW};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

use super::paths::{Dirs, expand};
use super::tray::{RUN_VALUE, RunKey, exe_command};
use crate::rename::{Autostart, GleanDirs, Import, RunEntries, RunValue, Targets};

/// Says that Reverie won't start while glean runs, in a message box, and
/// returns once it is closed.
pub fn say_glean_is_running() {
    unsafe {
        MessageBoxW(
            None,
            w!("glean, Reverie's old version, is running. Both can't run at once.\n\nQuit glean (right-click its icon in the notification area, then Exit) and start Reverie again."),
            w!("Reverie"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// The first start's carry-over (`crate::rename::Import`), from glean's
/// folders into `dirs`. Call once the settings folder exists.
pub fn begin_import(dirs: &Dirs) -> Import {
    let glean = GleanDirs::under(Path::new(&expand("%APPDATA%")), Path::new(&expand("%LOCALAPPDATA%")));
    let to = Targets {
        settings_dir: dirs.settings_dir.clone(),
        config_file: dirs.config_file.clone(),
        thumbs: dirs.thumbs.clone(),
    };
    Import::begin(glean, to)
}

/// glean's "Start with Windows" entry becomes Reverie's, running this exe
/// (see `crate::rename::take_over_autostart`).
pub fn take_over_autostart() -> Autostart {
    let result = exe_command().and_then(|command| {
        let mut key = RunKey::open(KEY_READ | KEY_SET_VALUE)?;
        Ok(crate::rename::take_over_autostart(&mut key, RUN_VALUE, &command))
    });
    let autostart = result.unwrap_or_else(|e| Autostart::Failed(format!("{e:#}")));
    match &autostart {
        Autostart::Off => {}
        Autostart::TakenOver => log::info!("rename: glean's startup entry is now Reverie's"),
        Autostart::Failed(e) => log::error!("rename: glean's startup entry stays glean's: {e}"),
    }
    autostart
}

/// Turning "Start with Windows" on while glean's entry is still there
/// moves that entry over instead, so the two never both start at sign-in.
/// None if glean has no entry.
pub fn enable_autostart() -> Option<Result<()>> {
    match take_over_autostart() {
        Autostart::Off => None,
        Autostart::TakenOver => Some(Ok(())),
        Autostart::Failed(e) => Some(Err(anyhow!("glean's entry couldn't be moved to Reverie: {e}"))),
    }
}

impl RunEntries for RunKey {
    fn get(&self, name: &str) -> Result<Option<RunValue>> {
        let name = HSTRING::from(name);
        let (mut kind, mut size) = (REG_VALUE_TYPE::default(), 0u32);
        let found = unsafe { RegQueryValueExW(self.0, &name, None, Some(&mut kind), None, Some(&mut size)) };
        if found == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        found.ok()?;
        let mut data = vec![0u8; size as usize];
        unsafe { RegQueryValueExW(self.0, &name, None, Some(&mut kind), Some(data.as_mut_ptr()), Some(&mut size)) }.ok()?;
        data.truncate(size as usize);
        Ok(Some(RunValue { kind: kind.0, data }))
    }

    fn set(&mut self, name: &str, command: &str) -> Result<()> {
        RunKey::set(self, name, command)
    }

    fn restore(&mut self, name: &str, value: &RunValue) -> Result<()> {
        Ok(unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_VALUE_TYPE(value.kind), Some(&value.data)) }.ok()?)
    }

    fn delete(&mut self, name: &str) -> Result<()> {
        RunKey::delete(self, name)
    }
}
