//! The replay buffer's file on the SSD: `%LOCALAPPDATA%\reverie\replay.buf`.
//!
//! An ordinary file in Reverie's own folder, opened by Reverie only, as the
//! current user. No privileges: in particular no SE_MANAGE_VOLUME_NAME and
//! no SetFileValidData (see ANTICHEAT.md). How it is opened:
//!
//! - `FILE_FLAG_NO_BUFFERING`: writes go straight to the drive, bypassing
//!   the Windows file cache, so the buffer doesn't reappear in RAM as cache
//!   (which would defeat the point). Offsets, lengths and buffers must then
//!   be sector-aligned; `disk_ring` only ever moves whole 1 MiB blocks at
//!   block offsets from buffers aligned to the sector size.
//! - No `FILE_FLAG_WRITE_THROUGH`: it makes every write wait for the drive
//!   to commit it to flash (FUA), which costs latency and buys nothing for a
//!   scratch file that is deleted on close anyway.
//! - `FILE_ATTRIBUTE_TEMPORARY` and `FILE_FLAG_DELETE_ON_CLOSE`: Windows
//!   deletes the file when the last handle closes, which includes the
//!   process crashing or being killed. Only a power cut can leave it
//!   behind, and `remove_stale` deletes it at the next start.
//! - A second handle (read-only, also unbuffered) serves clip saves, so a
//!   save never queues behind a write on the writer's handle.
//!
//! Preallocation uses `SetFileInformationByHandle(FileAllocationInfo)`: it
//! reserves the clusters up front (so the free-space check is honest and a
//! filling drive can't fail a write later) but leaves the file's end and
//! valid data length at 0, so nothing is zero-filled. The first lap
//! appends sequentially into the reserved space (always at the valid data
//! length, so NTFS never zero-fills a gap), and later laps overwrite in
//! place. Setting the end of file instead would also avoid zero-filling,
//! but only while every write stays sequential; reserving is simpler to
//! reason about.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ALLOCATION_INFO, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_NO_BUFFERING,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STORAGE_INFO, FileAllocationInfo, FileStorageInfo,
    GetDiskFreeSpaceExW, GetFileInformationByHandleEx, SetFileInformationByHandle,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::HSTRING;

use crate::disk_ring::{BLOCK, DiskOptions, DiskRing, FileStore, WriteStats, check_free_space};

/// Sector size assumed when the volume won't say.
const DEFAULT_SECTOR: usize = 4096;

/// Held while a buffer file is created and handed to its buffer, so a
/// minute-ly retry and a capture restart never create it at once.
static CREATING: Mutex<()> = Mutex::new(());

pub fn creation_lock() -> MutexGuard<'static, ()> {
    CREATING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The local date as a number, for the "written today" count.
pub fn day_key() -> i64 {
    let t = unsafe { GetLocalTime() };
    t.wYear as i64 * 10_000 + t.wMonth as i64 * 100 + t.wDay as i64
}

/// Delete a buffer file a power cut left behind.
pub fn remove_stale(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => log::info!("deleted a stale replay buffer file {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("couldn't delete the stale replay buffer file {}: {e}", path.display()),
    }
}

/// Free and total bytes on the drive holding `dir`.
pub fn free_space(dir: &Path) -> Result<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), Some(&mut total), None) }
        .with_context(|| format!("reading free space on {}", dir.display()))?;
    Ok((free, total))
}

/// The alignment unbuffered I/O on this file needs: the volume's physical
/// sector size (at least 4096; 4096 if Windows won't say).
fn sector_size(file: &File) -> usize {
    let mut info = FILE_STORAGE_INFO::default();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileStorageInfo,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<FILE_STORAGE_INFO>() as u32,
        )
    };
    if ok.is_err() {
        return DEFAULT_SECTOR;
    }
    let reported = info
        .PhysicalBytesPerSectorForPerformance
        .max(info.FileSystemEffectivePhysicalBytesPerSectorForAtomicity)
        .max(info.LogicalBytesPerSector) as usize;
    if reported.is_power_of_two() { reported.max(DEFAULT_SECTOR) } else { DEFAULT_SECTOR }
}

/// Create the buffer file (`bytes` long, a multiple of the block size) and
/// a disk ring over it keeping `max_duration` HNS. Call with
/// `creation_lock` held. Refuses if the drive would be left with less than
/// max(20 GB, 10%) free. Returns the ring and the sector size used.
pub fn open(path: &Path, bytes: u64, max_duration: i64, stats: Arc<WriteStats>) -> Result<(DiskRing, usize)> {
    let dir = path.parent().context("buffer file has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;

    // A stale file counts against free space; delete it before measuring.
    let _ = std::fs::remove_file(path);
    let (free, total) = free_space(dir)?;
    check_free_space(bytes, free, total).map_err(anyhow::Error::msg)?;

    // A previous buffer's file can take a moment to go: it is deleted only
    // when its last handle closes (its writer finishing, a save reading).
    // CREATE_NEW guarantees we never open that file instead of a new one.
    let deadline = Instant::now() + Duration::from_secs(2);
    let writer = loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_NO_BUFFERING.0 | FILE_FLAG_DELETE_ON_CLOSE.0)
            .attributes(FILE_ATTRIBUTE_TEMPORARY.0)
            .open(path);
        match opened {
            Ok(f) => break f,
            Err(e) if Instant::now() < deadline => {
                log::debug!("replay buffer file busy ({e}); retrying");
                std::thread::sleep(Duration::from_millis(100));
                let _ = std::fs::remove_file(path);
            }
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        }
    };

    let sector = sector_size(&writer);
    if !BLOCK.is_multiple_of(sector) {
        bail!("the drive's {sector}-byte sectors don't fit Reverie's {BLOCK}-byte blocks");
    }
    let alloc = FILE_ALLOCATION_INFO { AllocationSize: bytes as i64 };
    unsafe {
        SetFileInformationByHandle(
            HANDLE(writer.as_raw_handle()),
            FileAllocationInfo,
            &alloc as *const _ as *const _,
            std::mem::size_of::<FILE_ALLOCATION_INFO>() as u32,
        )
    }
    .with_context(|| format!("reserving {} MB for {}", bytes / 1_000_000, path.display()))?;

    let reader = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_NO_BUFFERING.0)
        .open(path)
        .with_context(|| format!("opening {} for reading", path.display()))?;

    let store = Arc::new(FileStore::new(writer, reader, bytes, sector));
    let ring = DiskRing::new(store, max_duration, DiskOptions::default(), stats).context("starting the disk writer")?;
    Ok((ring, sector))
}
