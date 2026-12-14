//! A clip save on its worker thread: the clip written to a file, and the
//! events that tell the UI thread how it is going (`SaveEvent`), which
//! decide the card and the chime (`super::save_card`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{Context, Result};

use crate::media::{AudioParams, TickSpan, VideoParams};
use crate::mux::MovieTimes;
use crate::replay::{ReplayBuffer, write_clip};

/// The result of a clip save, carried by `SaveEvent::Finished`.
pub type SaveResult = Result<PathBuf, String>;

/// What one clip save tells the UI thread, in this order: `Started` at
/// most once, then always `Finished`, even if the worker panics after
/// `Started` (`STOPPED`). Both come from the save's worker thread, or
/// `Finished` alone comes at once when the save is refused before it
/// starts. Saves can overlap; each has its own events.
#[derive(Debug)]
pub enum SaveEvent {
    /// The replay buffer has been snapshotted, so the clip's content is
    /// settled, and the file for `path` is being written: the time for the
    /// clip chime. Nothing captured from here on can be in this clip, from
    /// RAM or the SSD, even if the save starts over (`replay::write_clip`).
    Started { path: PathBuf },
    /// The save ended.
    Finished { result: SaveResult },
}

/// The error of a save whose worker panicked after `Started`.
pub const STOPPED: &str = "the save stopped unexpectedly";

/// Passes a save's events to `report`, and when dropped sends `Finished`
/// with `STOPPED` if `Started` went out and `Finished` did not: the worker
/// panicked in between (a retry's buffer lock poisoned, a muxer `expect`),
/// and the UI thread must not wait for that save forever.
struct Reporter<F: FnMut(SaveEvent)> {
    report: F,
    started: bool,
    finished: bool,
}

impl<F: FnMut(SaveEvent)> Reporter<F> {
    fn send(&mut self, event: SaveEvent) {
        match event {
            SaveEvent::Started { .. } => self.started = true,
            SaveEvent::Finished { .. } => self.finished = true,
        }
        (self.report)(event);
    }
}

impl<F: FnMut(SaveEvent)> Drop for Reporter<F> {
    fn drop(&mut self) {
        if self.started && !self.finished {
            log::error!("save failed: {STOPPED}");
            self.send(SaveEvent::Finished { result: Err(STOPPED.into()) });
        }
    }
}

/// A clip save's work, on its worker thread: writes the clip to `tmp`
/// (truncating it) and renames it to `path`, reporting its events through
/// `report`. Returns where the saved video lies in tick time, if it was
/// saved.
pub fn write_clip_file(
    buffer: &Mutex<ReplayBuffer>,
    duration: i64,
    video: impl Fn() -> Option<VideoParams>,
    audio: &[(u8, AudioParams)],
    tmp: &Path,
    path: PathBuf,
    report: impl FnMut(SaveEvent),
) -> Option<TickSpan> {
    let mut report = Reporter { report, started: false, finished: false };
    let result = (|| -> Result<(PathBuf, Option<TickSpan>)> {
        // Streamed: from the SSD each payload is read from the file
        // as the MP4 needs it, from RAM it is written straight from
        // the buffer. Capture keeps running. A read that races an
        // overwrite starts the file over (`File::create` truncates).
        // The MP4's creation time: when it is saved.
        let times = MovieTimes::at(SystemTime::now());
        // The snapshot is taken: tell the user now, not when the file is
        // written.
        let snapshotted = || report.send(SaveEvent::Started { path: path.clone() });
        let (out, span) = write_clip(buffer, duration, video, audio, times, snapshotted, || {
            let file = std::fs::File::create(tmp).with_context(|| format!("creating {}", tmp.display()))?;
            Ok(std::io::BufWriter::with_capacity(8 << 20, file))
        })?;
        drop(out); // flushed; closes the file before the rename
        std::fs::rename(tmp, &path)?;
        Ok((path, span))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    match result {
        Ok((p, span)) => {
            log::info!("saved {}", p.display());
            report.send(SaveEvent::Finished { result: Ok(p) });
            span
        }
        Err(e) => {
            log::error!("save failed: {e:#}");
            report.send(SaveEvent::Finished { result: Err(format!("{e:#}")) });
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_ring::tests::{MemStore, audio_tracks, stats, stream, video_params};
    use crate::disk_ring::{DiskOptions, DiskRing};
    use crate::media::HNS_PER_SECOND;
    use crate::mux::mp4_duration;
    use crate::platform::recording;

    /// A fresh, empty folder for one test's files.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reverie-save-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn filled(buffer: ReplayBuffer) -> Mutex<ReplayBuffer> {
        let buffer = Mutex::new(buffer);
        for p in stream(240, 30, 300) {
            buffer.lock().unwrap().push(p);
        }
        buffer
    }

    fn ram_buffer() -> Mutex<ReplayBuffer> {
        filled(ReplayBuffer::in_memory(HNS_PER_SECOND, usize::MAX))
    }

    /// One save to `path`, on this thread; its events in order.
    fn save(buffer: &Mutex<ReplayBuffer>, video: Option<VideoParams>, path: &Path) -> Vec<SaveEvent> {
        let mut events = Vec::new();
        let tmp = recording::part_path(path);
        write_clip_file(buffer, HNS_PER_SECOND, || video.clone(), &audio_tracks(), &tmp, path.to_path_buf(), |e| {
            events.push(e)
        });
        events
    }

    /// One save to `path`, on this thread: its events in order, each with
    /// whether the file had been made yet when it came.
    fn save_timed(buffer: &Mutex<ReplayBuffer>, path: &Path) -> Vec<(SaveEvent, bool)> {
        let mut events = Vec::new();
        let tmp = recording::part_path(path);
        let report = |e| events.push((e, tmp.exists() || path.exists()));
        write_clip_file(buffer, HNS_PER_SECOND, || Some(video_params()), &audio_tracks(), &tmp, path.to_path_buf(), report);
        events
    }

    /// "Started", the chime's moment, comes once the buffer is snapshotted
    /// and before the file is made, then "Finished" with the saved file;
    /// from RAM and from the SSD alike.
    #[test]
    fn a_save_starts_before_its_file_is_written() {
        let dir = folder("started");
        let dur = 10 * HNS_PER_SECOND;
        let ring = DiskRing::new(MemStore::new(256 * 4096, 512), dur, DiskOptions { block: 4096, queue_blocks: 4096 }, stats())
            .unwrap();
        let ssd = filled(ReplayBuffer::on_disk(dur, usize::MAX, ring));
        for (name, buffer) in [("ram", &ram_buffer()), ("ssd", &ssd)] {
            let path = dir.join(format!("Game {name} 2026-12-14 20-00-00.mp4"));
            let events = save_timed(buffer, &path);
            match &events[..] {
                [(SaveEvent::Started { path: started }, false), (SaveEvent::Finished { result: Ok(saved) }, true)] => {
                    assert!(started == &path && saved == &path, "{name}")
                }
                other => panic!("{name}: {other:?}"),
            }
            assert!(mp4_duration(&path).is_some(), "{name}");
            assert!(!recording::part_path(&path).exists(), "{name}");
        }
        ssd.lock().unwrap().shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save that fails after it started ends with the error (its chime
    /// came with "Started") and leaves no file behind.
    #[test]
    fn a_save_that_fails_after_it_started_reports_the_error() {
        let dir = folder("failed");
        // The file can't be made: its folder doesn't exist.
        let path = dir.join("missing").join("Game 2026-12-14 20-00-00.mp4");
        let events = save(&ram_buffer(), Some(video_params()), &path);
        match &events[..] {
            [SaveEvent::Started { .. }, SaveEvent::Finished { result: Err(e) }] => {
                assert!(e.contains("creating"), "{e}")
            }
            other => panic!("{other:?}"),
        }
        assert!(!path.exists() && !recording::part_path(&path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save whose worker panics while writing, after "Started", still
    /// ends with "Finished": the error that it stopped, so the card does
    /// not follow it forever.
    #[test]
    fn a_save_that_panics_after_it_started_still_finishes() {
        let dir = folder("panicked");
        let dur = 10 * HNS_PER_SECOND;
        let store = MemStore::new(256 * 4096, 512);
        let opts = DiskOptions { block: 4096, queue_blocks: 4096 };
        let mut ring = DiskRing::new(store.clone(), dur, opts, stats()).unwrap();
        for p in stream(240, 30, 300) {
            ring.push(&p).unwrap();
        }
        // The clip's payloads are read from the file; the first read panics.
        ring.wait_written();
        *store.on_read.lock().unwrap() = Some(Box::new(|| panic!("the write step panicked")));
        let buffer = Mutex::new(ReplayBuffer::on_disk(dur, usize::MAX, ring));
        let path = dir.join("Game 2026-12-14 20-00-00.mp4");
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::scope(|s| {
            s.spawn(|| {
                let tmp = recording::part_path(&path);
                let report = |e| tx.send(e).unwrap();
                let video = || Some(video_params());
                write_clip_file(&buffer, HNS_PER_SECOND, video, &audio_tracks(), &tmp, path.clone(), report)
            })
            .join()
        });
        assert!(worker.is_err(), "the worker should have panicked");
        match &rx.try_iter().collect::<Vec<_>>()[..] {
            [SaveEvent::Started { .. }, SaveEvent::Finished { result: Err(e) }] => assert_eq!(e, STOPPED),
            other => panic!("{other:?}"),
        }
        buffer.lock().unwrap().shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nothing to save, as no video parameters yet or an empty buffer (a
    /// pause cleared it): no "started", only the error, as before.
    #[test]
    fn a_save_with_nothing_recorded_reports_only_the_error() {
        let dir = folder("nothing");
        let path = dir.join("Game 2026-12-14 20-00-00.mp4");
        let cleared = ram_buffer();
        cleared.lock().unwrap().clear();
        for (buffer, video) in [(&ram_buffer(), None), (&cleared, Some(video_params()))] {
            match &save(buffer, video, &path)[..] {
                [SaveEvent::Finished { result: Err(e) }] => assert!(e.contains("nothing recorded yet"), "{e}"),
                other => panic!("{other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
