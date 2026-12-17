//! Where Reverie keeps its files, and small helpers around them.
//!
//! - Settings: `%APPDATA%\reverie\reverie.toml` (created with defaults on
//!   first run, or copied from glean's: see `crate::rename`)
//! - Log: `%LOCALAPPDATA%\reverie\reverie.log`
//! - Replay buffer file (SSD mode): `%LOCALAPPDATA%\reverie\replay.buf`,
//!   deleted when Reverie closes it, even after a crash

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::HSTRING;

use crate::config::Config;

pub struct Dirs {
    /// `%APPDATA%\reverie`. Created by `platform::start` once this process
    /// holds the single-instance lock, so a Reverie that won't start while
    /// glean runs leaves nothing there.
    pub settings_dir: PathBuf,
    pub config_file: PathBuf,
    pub log_file: PathBuf,
    /// Gallery thumbnails, one JPEG per clip.
    pub thumbs: PathBuf,
    /// The replay buffer's file when it lives on the SSD.
    pub replay_buffer: PathBuf,
}

impl Dirs {
    /// Creates the log's folder, not the settings folder (see above).
    pub fn resolve() -> Result<Self> {
        let roaming = PathBuf::from(expand("%APPDATA%")).join("reverie");
        let local = PathBuf::from(expand("%LOCALAPPDATA%")).join("reverie");
        std::fs::create_dir_all(&local).context("creating log folder")?;
        Ok(Self {
            config_file: roaming.join("reverie.toml"),
            settings_dir: roaming,
            log_file: local.join("reverie.log"),
            thumbs: local.join("thumbs"),
            replay_buffer: local.join("replay.buf"),
        })
    }
}

pub fn expand(s: &str) -> String {
    let src = HSTRING::from(s);
    let mut buf = vec![0u16; 1024];
    let n = unsafe { ExpandEnvironmentStringsW(&src, Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(&buf[..n.saturating_sub(1)])
}

const HEADER: &str = "\
# Reverie settings. Change them here or in the overlay (Alt+O > Settings).
# Edits made in this file apply the next time Reverie starts.
#
# video.codec          \"av1\" (default), \"h264\" or \"hevc\". A GPU without AV1 records HEVC instead (H.264
#                      if HEVC can't start); H.264 past the GPU's H.264 size limit records HEVC. H.264
#                      plays most widely, in the largest files; Windows may need a paid extension for HEVC.
# video.fps            output frame rate (constant), e.g. 60, 120, 144, 240
# video.max_mbps       maximum bitrate, 1-1000; unset (the default) is Auto, picked from the resolution and
#                      frame rate (300 at 1440p120). The buffer holds about maximum x replay.seconds / 8.
#                      Until 0.4.6 this was video.bitrate_mbps: still read, 120 meaning Auto.
#                      Versions 0.4.6 and earlier refuse a file with max_mbps, like the keys below.
# video.rate_control   how the bitrate moves under the maximum: \"quality\" (default; holds video.quality),
#                      or by hand \"flat\" (busy scenes run at the maximum) or \"peak\" (averages
#                      video.average_mbps, half the maximum unless set, the maximum if set above it,
#                      and climbs in hard scenes)
# video.quality        AV1 1-63 / HEVC and H.264 1-51, lower is finer. Settings' Normal = AV1 25 / HEVC 20 /
#                      H.264 18, High = AV1 20 / HEVC 16 / H.264 15 (the default when unset),
#                      Ultra = AV1 17 / HEVC 14 / H.264 14, Insane = AV1 15 / HEVC 12 / H.264 12
#                      (called Ultra before 17 was); other levels show as Custom.
#                      Versions 0.4.3 and earlier refuse a file with rate_control, quality or average_mbps
#                      and start from defaults.
# video.monitor        0 = primary, 1.. = other monitors
# replay.seconds       how much history the buffer keeps
# replay.storage       \"disk\" (default): a fixed-size file on the SSD, few MB of RAM; \"memory\": all in RAM
# replay.max_ram_mb    RAM cap when the buffer is in RAM (memory mode or a fallback); 0 = automatic
# audio.clip_tracks       tracks of saved clips: \"one\" (default), \"two\", \"three\" or \"mix_separate\"
# audio.recording_tracks  tracks of recordings: \"mix_separate\" (default) or another layout
#                      one = Mix; two = PC sound, Mic; three = Game, PC sounds, Mic;
#                      mix_separate = Mix, Game, PC sounds, Mic. Players use only the first track.
# audio.mic_device     mic endpoint ID (pick it in the overlay); empty = Windows default
# audio.system_device  output to record, as an endpoint ID; empty = Windows default
# hotkeys.*           save_clip / record / overlay, e.g. \"Alt+F10\", \"Ctrl+Shift+S\"
# output.folder        where clips are saved
# notice.corner        where the \"Clip saved\" card shows on the monitor that isn't recorded:
#                      \"bottom_left\" (default), \"bottom_right\", \"top_left\", \"top_right\" or \"off\"
# notice.sound         a short chime once a clip or recording is saved (default true)
# notice.volume        the chime's volume, 0 (silent) to 100:
#                      67 (default) plays it as designed, 100 is 12 dB louder
# overlay.monitor      where the overlay opens: \"primary\" (default) or \"focused\" (the monitor you're using)
# updates.check_automatically  look for a new version at startup and daily; installs only on your click

";

/// Also returns a problem to tell the user about: a settings file that
/// doesn't load (a typo in a hand edit, or not UTF-8) is renamed to
/// `reverie.toml.bad` and replaced with the defaults, so Reverie still
/// starts. The problem is None only if the file loaded as it is or was
/// missing.
pub fn load_or_create_config(path: &Path) -> Result<(Config, Option<String>)> {
    match std::fs::read(path) {
        Ok(bytes) => match Config::from_file(&bytes) {
            Ok(cfg) => Ok((cfg, None)),
            Err(e) => {
                let bad = path.with_extension("toml.bad");
                log::error!("settings: {} doesn't load ({e:#}); moving it to {} and using the defaults", path.display(), bad.display());
                std::fs::rename(path, &bad).with_context(|| format!("moving {} aside", path.display()))?;
                let cfg = Config::default();
                std::fs::write(path, format!("{HEADER}{}", cfg.to_toml()))
                    .with_context(|| format!("writing {}", path.display()))?;
                let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                Ok((cfg, Some(format!("{} had an error ({e:#}), so Reverie is using the default settings. The old file is {}.", name(path), name(&bad)))))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let cfg = Config::default();
            std::fs::write(path, format!("{HEADER}{}", cfg.to_toml()))
                .with_context(|| format!("writing {}", path.display()))?;
            log::info!("wrote default settings to {}", path.display());
            Ok((cfg, None))
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Write settings (with the explanatory header), replacing the file
/// atomically so a crash mid-write can't leave it half-written.
pub fn save_config(path: &Path, cfg: &Config) -> Result<()> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, format!("{HEADER}{}", cfg.to_toml())).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Local time as "2026-12-10 21-03-05", for file names: Windows forbids
/// colons in them.
pub fn timestamp() -> String {
    stamp('-')
}

/// Local time as "2026-12-10 21:03:05", for the log.
pub fn log_timestamp() -> String {
    stamp(':')
}

fn stamp(sep: char) -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}{sep}{:02}{sep}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_file_that_isnt_utf8_is_set_aside() {
        let dir = std::env::temp_dir().join(format!("reverie-paths-utf16-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("reverie.toml");
        // As Notepad saves UTF-16: a byte-order mark, which isn't UTF-8.
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("[video]\nfps = 60\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        std::fs::write(&path, &utf16).unwrap();
        let (cfg, problem) = load_or_create_config(&path).unwrap();
        assert_eq!(cfg, Config::default());
        assert!(problem.is_some_and(|p| p.contains("reverie.toml.bad")));
        assert_eq!(std::fs::read(path.with_extension("toml.bad")).unwrap(), utf16);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
