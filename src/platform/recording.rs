//! Full-length recordings on disk: the writer thread, the free-space floor,
//! and making recordings a crash cut short playable at the next start.
//!
//! A recording is written to `<name>.mp4.part` with a journal beside it,
//! `<name>.mp4.journal` (see `crate::mux::recover_recording`). A finished
//! recording is renamed to `<name>.mp4` and its journal deleted, so a
//! journal found at startup means the recording never finished. Only files
//! in Reverie's own clips folder, with these names, are ever touched.

use std::fs::{File, OpenOptions};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};

use super::disk;
use crate::media::{AudioParams, Packet, VideoParams};
use crate::mux::{MovieTimes, Mp4Recorder, recover_recording};

const GB: u64 = 1_000_000_000;
/// A recording doesn't start with less free space than this on its drive.
pub const MIN_FREE_TO_START: u64 = 5 * GB;
/// A recording stops, and is saved, once free space falls below this. It
/// leaves room for `moov` (well under 100 MB even after hours) and for
/// Windows and the game.
pub const MIN_FREE_WHILE_RECORDING: u64 = 2 * GB;
/// How often the samples and their journal records are handed to the OS.
const CHECKPOINT_EVERY: Duration = Duration::from_secs(1);
const SPACE_CHECK_EVERY: Duration = Duration::from_secs(5);

/// A finished recording.
pub struct Saved {
    pub path: PathBuf,
    /// Why it stopped on its own (the drive was nearly full), if it did.
    pub stopped_early: Option<String>,
}

/// `<base>.mp4` in `dir`, or `<base> (2).mp4` and so on: the first name no
/// clip, unfinished save or recording uses. Times in names are to the
/// second, so two saves in one second would otherwise share a file.
pub fn unique_path(dir: &Path, base: &str) -> PathBuf {
    let mut n = 1u32;
    loop {
        let name = if n == 1 { format!("{base}.mp4") } else { format!("{base} ({n}).mp4") };
        let path = dir.join(name);
        if !path.exists() && !part_path(&path).exists() && !journal_path(&path).exists() {
            return path;
        }
        n += 1;
    }
}

pub fn part_path(path: &Path) -> PathBuf {
    path.with_extension("mp4.part")
}

fn journal_path(path: &Path) -> PathBuf {
    path.with_extension("mp4.journal")
}

/// "4.2 GB".
fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GB as f64)
}

/// Refuses when the clips folder's drive is too full to record.
pub fn check_space_to_start(dir: &Path) -> Result<()> {
    match disk::free_space(dir) {
        Ok((free, _)) if free < MIN_FREE_TO_START => bail!(
            "only {} free on the clips folder's drive; recording needs at least {}",
            gb(free),
            gb(MIN_FREE_TO_START)
        ),
        // If Windows can't say, record anyway: the check while recording
        // still stops it cleanly.
        _ => Ok(()),
    }
}

/// Creates the recording's files and starts its writer, which writes every
/// packet from `rx` until the sender is dropped, then finishes the file.
/// Returns early, finishing the file, if the drive is nearly full; on a
/// write error it returns the error, after saving what it can. Either way
/// `rx` is dropped, so the next send fails and the video thread ends the
/// recording.
pub fn start_writer(
    path: PathBuf,
    video: VideoParams,
    audio: Vec<(u8, AudioParams)>,
    rx: Receiver<Packet>,
) -> Result<JoinHandle<Result<Saved>>> {
    let part = part_path(&path);
    let journal = journal_path(&path);
    // The MP4's creation time; its modification time is when it finishes.
    let started = SystemTime::now();
    let file = File::create_new(&part).with_context(|| format!("creating {}", part.display()))?;
    let journal_file = File::create(&journal).with_context(|| format!("creating {}", journal.display()))?;
    let mut recorder = Mp4Recorder::with_journal(
        BufWriter::with_capacity(8 << 20, file),
        Box::new(BufWriter::with_capacity(64 << 10, journal_file)),
        video,
        audio,
    )?;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let writer = std::thread::Builder::new().name("recording".into()).spawn(move || {
        super::below_normal_thread();
        let result = (|| -> Result<Saved> {
            let mut last_checkpoint = Instant::now();
            let mut last_space_check = Instant::now();
            let mut stopped_early = None;
            for packet in &rx {
                recorder.push(&packet)?;
                if last_checkpoint.elapsed() >= CHECKPOINT_EVERY {
                    last_checkpoint = Instant::now();
                    recorder.checkpoint()?;
                }
                if last_space_check.elapsed() >= SPACE_CHECK_EVERY {
                    last_space_check = Instant::now();
                    if let Ok((free, _)) = disk::free_space(&dir)
                        && free < MIN_FREE_WHILE_RECORDING
                    {
                        stopped_early = Some(format!("Only {} was left free on the clips folder's drive", gb(free)));
                        break;
                    }
                }
            }
            drop(rx);
            let out = recorder.finish(MovieTimes { created: started, modified: SystemTime::now() })?;
            drop(out.into_inner().map_err(|e| anyhow!("closing the recording: {}", e.error()))?);
            std::fs::rename(&part, &path)?;
            let _ = std::fs::remove_file(&journal);
            Ok(Saved { path: path.clone(), stopped_early })
        })();
        match result {
            Ok(saved) => {
                match &saved.stopped_early {
                    Some(why) => log::warn!("recording stopped: {why}; saved {}", saved.path.display()),
                    None => log::info!("recording saved {}", saved.path.display()),
                }
                Ok(saved)
            }
            Err(e) => {
                log::error!("recording failed: {e:#}");
                // The recorder and its files are closed by now: make what
                // reached the disk playable straight away.
                match recover(&journal) {
                    Ok(Some((saved, kept))) => {
                        log::info!("recording: saved the {} recorded before the error", length(kept));
                        Err(anyhow!("{e:#}. The {} recorded before that is saved as {}", length(kept), file_name(&saved)))
                    }
                    Ok(None) => Err(e),
                    Err(re) => {
                        log::warn!("recording: couldn't save what was recorded yet: {re:#}");
                        Err(e)
                    }
                }
            }
        }
    })?;
    Ok(writer)
}

/// The journals in `dir`: recordings a crash cut short. List them at
/// startup before any recording can start, so a live recording's journal
/// is never among them.
pub fn unfinished(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.to_string_lossy().to_lowercase().ends_with(".mp4.journal"))
        .collect()
}

/// Makes the recordings `journals` belong to (from `unfinished`) playable.
/// Run on a background thread. Returns the recovered files and how much
/// each kept.
pub fn recover_all(journals: Vec<PathBuf>) -> Vec<(PathBuf, Duration)> {
    let mut recovered = Vec::new();
    for journal in journals {
        match recover(&journal) {
            Ok(Some((path, kept))) => {
                log::info!("recording: recovered {} ({}) left unfinished by a crash", path.display(), length(kept));
                recovered.push((path, kept));
            }
            Ok(None) => log::info!("recording: {} had no video yet; removed it", journal.display()),
            Err(e) => {
                log::warn!("recording: couldn't recover {}: {e:#}", journal.display());
                // Keep the data, but don't try again every start.
                let _ = std::fs::rename(&journal, journal.with_extension("journal.failed"));
            }
        }
    }
    recovered
}

/// Rebuilds the recording `journal` belongs to and renames it into place.
/// `None` (and both files removed) when it had no video.
fn recover(journal: &Path) -> Result<Option<(PathBuf, Duration)>> {
    // "<name>.mp4.journal" -> "<name>.mp4.part" and "<name>.mp4".
    let path = journal.with_extension("");
    let part = part_path(&path);
    if !part.is_file() {
        std::fs::remove_file(journal)?;
        return Ok(None);
    }
    let bytes = std::fs::read(journal).with_context(|| format!("reading {}", journal.display()))?;
    let times = part_times(&part);
    let kept = {
        let mut file = OpenOptions::new().read(true).write(true).open(&part)?;
        let Some(r) = recover_recording(&mut file, &bytes, times)? else {
            drop(file);
            std::fs::remove_file(&part)?;
            std::fs::remove_file(journal)?;
            return Ok(None);
        };
        file.set_len(r.len)?;
        file.sync_all()?;
        r.duration
    };
    let target = if path.exists() {
        unique_path(path.parent().unwrap_or(Path::new("")), &format!("{} (recovered)", stem(&path)))
    } else {
        path
    };
    std::fs::rename(&part, &target)?;
    std::fs::remove_file(journal)?;
    Ok(Some((target, kept)))
}

/// The creation and modification times for a recovered recording: when
/// its `.part` file was created (the recording started) and last written
/// (the last of it reached the disk), read before recovery writes `moov`.
/// The journal keeps sample times on the capture clock only, so the file's
/// own times are the only record of either. If Windows can't say when the
/// file was created, both are the last write; if it can't say either, both
/// are now.
fn part_times(part: &Path) -> MovieTimes {
    let meta = std::fs::metadata(part).ok();
    let Some(modified) = meta.as_ref().and_then(|m| m.modified().ok()) else {
        return MovieTimes::at(SystemTime::now());
    };
    let created = meta.and_then(|m| m.created().ok()).filter(|c| *c <= modified).unwrap_or(modified);
    MovieTimes { created, modified }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// "1 h 02 min", "12 min 05 s", "40 s".
pub fn length(d: Duration) -> String {
    let s = d.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s:02} s"),
        (h, m, _) => format!("{h} h {m:02} min"),
    }
}
