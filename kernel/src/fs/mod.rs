//! FAT32 config and log storage.
//!
//! The board supplies the block device: virtio-blk on QEMU virt, EMMC on
//! the Pi 4 image, and sdio1 on the Pi 5 image.
//! `CONFIG.JSN` is the main config. A leftover `CONFIG.TXT`
//! is migrated once. `BLOCK.JSN` is the block-list config. `LOG.JSN` is the
//! log service config. `LOG.TXT` is the active log; when it reaches the
//! configured size it is renamed to `LOG1.TXT`, and older archives shift
//! up to `LOG16.TXT`.

use alloc::string::String;
use alloc::vec::Vec;
use embedded_sdmmc::{Mode, RawFile, TimeSource, Timestamp, VolumeIdx, VolumeManager};
use spin::Mutex;

use crate::board::DiskDev;

pub const CONFIG_NAME: &str = "CONFIG.JSN";
pub const LEGACY_CONFIG: &str = "CONFIG.TXT";
pub const BLOCK_CONFIG_NAME: &str = "BLOCK.JSN";
pub const LOG_CONFIG_NAME: &str = "LOG.JSN";
pub const LOG_NAME: &str = "LOG.TXT";

#[derive(Debug)]
pub enum FsError {
    NotInitialized,
    Io { op: &'static str, detail: String },
}

impl core::fmt::Display for FsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FsError::NotInitialized => write!(f, "filesystem not mounted"),
            FsError::Io { op, detail } => write!(f, "{op}: {detail}"),
        }
    }
}

fn fs_err(op: &'static str, err: impl core::fmt::Debug) -> FsError {
    let detail = alloc::format!("{err:?}");
    log::warn!("FAT {op} failed: {detail}");
    FsError::Io { op, detail }
}

struct Clock;

impl TimeSource for Clock {
    fn get_timestamp(&self) -> Timestamp {
        let (year, month, day, hours, minutes, seconds) = crate::clock::fat_parts();
        Timestamp {
            year_since_1970: (year - 1970) as u8,
            zero_indexed_month: month - 1,
            zero_indexed_day: day - 1,
            hours,
            minutes,
            seconds,
        }
    }
}

type Mgr = VolumeManager<DiskDev, Clock, 4, 4, 1>;

static FS: Mutex<Option<Mgr>> = Mutex::new(None);

/// Take `FS`, noting the Pi 4 stall checkpoint while another core holds
/// the volume. A syscall waiter has DAIF.I set, so this wait also runs
/// with IRQs unmasked: otherwise the hang check sees `irqs=off` and a
/// stale PC from the last EMMC poll.
fn fs_guard() -> spin::MutexGuard<'static, Option<Mgr>> {
    loop {
        if let Some(guard) = FS.try_lock() {
            return guard;
        }
        #[cfg(feature = "board-pi4")]
        crate::act::note_core(crate::percpu::id());
        core::hint::spin_loop();
    }
}

fn with_fs_irqs<R>(body: impl FnOnce() -> R) -> R {
    #[cfg(feature = "board-pi4")]
    crate::act::note_core(crate::percpu::id());
    crate::interrupts::with_irqs(body)
}

/// Where the last walk of one file stopped. Opening a file starts the
/// FAT chain over, so a 1 KiB append at the end of a multi-megabyte list
/// would otherwise reread every cluster. Touched only while `FS` is held.
struct ChainHint {
    name: [u8; 16],
    name_n: u8,
    offset: u32,
    cluster_off: u32,
    cluster: u32,
}

static CHAIN: Mutex<Option<ChainHint>> = Mutex::new(None);

fn same_chain(hint: &ChainHint, name: &str) -> bool {
    hint.name_n as usize == name.len() && &hint.name[..name.len()] == name.as_bytes()
}

fn chain_for_read(name: &str, offset: u32) -> Option<(u32, u32)> {
    let guard = CHAIN.lock();
    let hint = guard.as_ref()?;
    if !same_chain(hint, name) || hint.cluster_off > offset {
        return None;
    }
    Some((hint.cluster_off, hint.cluster))
}

fn chain_for_append(name: &str, len: u32) -> Option<(u32, u32)> {
    let guard = CHAIN.lock();
    let hint = guard.as_ref()?;
    if !same_chain(hint, name) || hint.offset != len || hint.cluster_off > len {
        return None;
    }
    Some((hint.cluster_off, hint.cluster))
}

fn remember_chain(mgr: &Mgr, file: RawFile, name: &str) {
    if name.len() > 16 {
        return;
    }
    let Ok((offset, cluster_off, cluster)) = mgr.file_chain_pos(file) else {
        return;
    };
    let mut hint = ChainHint {
        name: [0; 16],
        name_n: name.len() as u8,
        offset,
        cluster_off,
        cluster,
    };
    hint.name[..name.len()].copy_from_slice(name.as_bytes());
    *CHAIN.lock() = Some(hint);
}

fn forget_chain(name: &str) {
    let mut guard = CHAIN.lock();
    if guard.as_ref().is_some_and(|hint| same_chain(hint, name)) {
        *guard = None;
    }
}

pub fn init() -> Result<(), FsError> {
    with_fs_irqs(init_locked)
}

fn init_locked() -> Result<(), FsError> {
    let found = crate::board::probe_disk();
    if !found {
        log::info!("No block device, filesystem not mounted");
        crate::disklog::line("sd no block device");
        crate::disklog::fail_if_empty("no block device");
        crate::disklog::set_mounted(false);
        return Err(FsError::NotInitialized);
    }

    let mut mgr = VolumeManager::new(crate::board::disk(), Clock);
    match mgr.open_raw_volume(VolumeIdx(0)) {
        Ok(volume) => {
            // Prove the volume can be opened, then put the slot back. A later
            // save needs that only slot. release() always drops it.
            if let Err(err) = release(&mut mgr, volume, None, None) {
                log::warn!("FAT mount close failed: {err}");
            }
            *fs_guard() = Some(mgr);
            log::info!("FAT32 filesystem mounted");
            crate::disklog::line("sd fat mounted");
            crate::disklog::set_mounted(true);
            append_log("boot");
            Ok(())
        }
        Err(err) => {
            log::warn!("FAT32 mount failed: {err:?}");
            crate::disklog::line("sd fat mount failed");
            crate::disklog::note_error("fat mount");
            crate::disklog::set_mounted(false);
            Err(FsError::NotInitialized)
        }
    }
}

pub fn read_text(name: &str) -> Result<String, FsError> {
    let bytes = read_file(name)?;
    String::from_utf8(bytes).map_err(|err| fs_err("config encoding", err))
}

pub fn write_config(data: &str) -> Result<(), String> {
    replace_file(CONFIG_NAME, data.as_bytes()).map_err(|err| alloc::format!("save failed: {err}"))
}

/// Write `data` to a temp name, then swing the directory entry onto `name`.
/// A power loss leaves either the previous file or `CFG.OLD` / `LOGC.OLD`.
pub fn replace_file(name: &str, data: &[u8]) -> Result<(), FsError> {
    if crate::sd_files::cleaning() {
        return Err(FsError::Io {
            op: "replace",
            detail: String::from("busy"),
        });
    }
    let (tmp, old) = scratch(name).ok_or_else(|| FsError::Io {
        op: "replace",
        detail: String::from("unsupported name"),
    })?;
    write_file(tmp, data)?;
    // The spare name is the crash copy of the live file. Delete it only
    // after that live file has been swung aside and the new bytes are in
    // place. A missing live file leaves the spare alone: `BLK.OLD` is the
    // recovery copy when `BLOCK.JSN` never got installed.
    let lived = file_exists(name)?;
    if lived {
        let _ = delete_file(old);
        rename_file(name, old)?;
    }
    commit_replace(
        lived,
        rename_file(tmp, name),
        || {
            let _ = rename_file(old, name);
        },
        || {
            let _ = delete_file(old);
        },
    )
}

/// After the live file has been moved to the spare name, a failed install of
/// the temp file puts that spare back. A successful install drops the spare.
fn commit_replace(
    lived: bool,
    installed: Result<(), FsError>,
    restore_old: impl FnOnce(),
    drop_old: impl FnOnce(),
) -> Result<(), FsError> {
    match installed {
        Ok(()) => {
            if lived {
                drop_old();
            }
            Ok(())
        }
        Err(err) => {
            if lived {
                restore_old();
            }
            Err(err)
        }
    }
}

/// `CRASH/CRASHnnn.TXT`. Creates the directory when it is missing.
pub fn save_crash(name: &str, data: &[u8]) -> Result<(), FsError> {
    with_crash_file(name, Mode::ReadWriteCreateOrTruncate, true, |mgr, file| {
        if !data.is_empty() {
            mgr.write(file, data).map_err(|err| fs_err("write", err))?;
        }
        Ok(())
    })
}

pub fn crash_exists(name: &str) -> bool {
    with_crash_file(name, Mode::ReadOnly, false, |mgr, file| {
        mgr.file_length(file)
            .map_err(|err| fs_err("file length", err))?;
        Ok(())
    })
    .is_ok()
}

/// Remove one `CRASH/CRASHnnn.TXT`. A missing file or directory is success.
pub fn delete_crash(name: &str) -> Result<(), FsError> {
    with_fs_irqs(|| delete_crash_locked(name))
}

fn delete_crash_locked(name: &str) -> Result<(), FsError> {
    let mut guard = fs_guard();
    let mgr = guard.as_mut().ok_or(FsError::NotInitialized)?;
    let volume = match mgr.open_raw_volume(VolumeIdx(0)) {
        Ok(volume) => volume,
        Err(err) => return Err(fs_err("open volume", err)),
    };
    let root = match mgr.open_root_dir(volume) {
        Ok(dir) => dir,
        Err(err) => {
            let _ = mgr.close_volume(volume);
            return Err(fs_err("open root", err));
        }
    };
    let crash = match mgr.open_dir(root, "CRASH") {
        Ok(dir) => dir,
        Err(err) => {
            let _ = mgr.close_dir(root);
            let _ = mgr.close_volume(volume);
            if matches!(err, embedded_sdmmc::Error::NotFound) {
                return Ok(());
            }
            return Err(fs_err("open crash", err));
        }
    };
    let result = match mgr.delete_file_in_dir(crash, name) {
        Ok(()) => Ok(()),
        Err(err) if matches!(err, embedded_sdmmc::Error::NotFound) => Ok(()),
        Err(err) => Err(fs_err("delete", err)),
    };
    let _ = mgr.close_dir(crash);
    let _ = mgr.close_dir(root);
    let _ = mgr.close_volume(volume);
    result
}

pub fn read_crash(name: &str, out: &mut [u8]) -> Result<usize, FsError> {
    with_crash_file(name, Mode::ReadOnly, false, |mgr, file| {
        let n = mgr.read(file, out).map_err(|err| fs_err("read", err))?;
        Ok(n)
    })
}

fn with_crash_file<R>(
    name: &str,
    mode: Mode,
    create_dir: bool,
    f: impl FnOnce(&mut Mgr, RawFile) -> Result<R, FsError>,
) -> Result<R, FsError> {
    with_fs_irqs(|| with_crash_file_locked(name, mode, create_dir, f))
}

fn with_crash_file_locked<R>(
    name: &str,
    mode: Mode,
    create_dir: bool,
    f: impl FnOnce(&mut Mgr, RawFile) -> Result<R, FsError>,
) -> Result<R, FsError> {
    let mut guard = fs_guard();
    let mgr = guard.as_mut().ok_or(FsError::NotInitialized)?;
    let volume = match mgr.open_raw_volume(VolumeIdx(0)) {
        Ok(volume) => volume,
        Err(err) => return Err(fs_err("open volume", err)),
    };
    let root = match mgr.open_root_dir(volume) {
        Ok(dir) => dir,
        Err(err) => {
            let _ = mgr.close_volume(volume);
            return Err(fs_err("open root", err));
        }
    };
    let crash = match mgr.open_dir(root, "CRASH") {
        Ok(dir) => dir,
        Err(err) => {
            if !create_dir {
                let _ = mgr.close_dir(root);
                let _ = mgr.close_volume(volume);
                if matches!(err, embedded_sdmmc::Error::NotFound) {
                    return Err(FsError::Io {
                        op: "open crash",
                        detail: String::from("NotFound"),
                    });
                }
                return Err(fs_err("open crash", err));
            }
            if let Err(err) = mgr.make_dir_in_dir(root, "CRASH") {
                let _ = mgr.close_dir(root);
                let _ = mgr.close_volume(volume);
                return Err(fs_err("make crash", err));
            }
            match mgr.open_dir(root, "CRASH") {
                Ok(dir) => dir,
                Err(err) => {
                    let _ = mgr.close_dir(root);
                    let _ = mgr.close_volume(volume);
                    return Err(fs_err("open crash", err));
                }
            }
        }
    };
    let file = match mgr.open_file_in_dir(crash, name, mode) {
        Ok(file) => file,
        Err(err) => {
            let _ = mgr.close_dir(crash);
            let _ = mgr.close_dir(root);
            let _ = mgr.close_volume(volume);
            // A probe of an unused CRASH00n slot is not a disk error.
            if !create_dir && matches!(err, embedded_sdmmc::Error::NotFound) {
                return Err(FsError::Io {
                    op: "open file",
                    detail: String::from("NotFound"),
                });
            }
            return Err(fs_err("open file", err));
        }
    };
    let result = f(mgr, file);
    let _ = mgr.close_file(file);
    let _ = mgr.close_dir(crash);
    let _ = mgr.close_dir(root);
    let _ = mgr.close_volume(volume);
    result
}

pub fn file_exists(name: &str) -> Result<bool, FsError> {
    match file_len(name) {
        Ok(_) => Ok(true),
        Err(FsError::Io { detail, .. }) if detail == "NotFound" => Ok(false),
        Err(err) => Err(err),
    }
}

pub fn file_len(name: &str) -> Result<u32, FsError> {
    with_file(name, Mode::ReadOnly, |mgr, file| {
        mgr.file_length(file)
            .map_err(|err| fs_err("file length", err))
    })
}

pub fn delete_file(name: &str) -> Result<(), FsError> {
    match with_dir(|mgr, dir| {
        mgr.delete_file_in_dir(dir, name).map_err(|err| {
            // A missing file is the successful outcome of delete. Scrub of
            // leftover temp names hits this on every boot.
            if matches!(err, embedded_sdmmc::Error::NotFound) {
                FsError::Io {
                    op: "delete",
                    detail: String::from("NotFound"),
                }
            } else {
                fs_err("delete", err)
            }
        })
    }) {
        Err(FsError::Io { detail, .. }) if detail.contains("NotFound") => Ok(()),
        other => other,
    }
}

pub fn rename_file(from: &str, to: &str) -> Result<(), FsError> {
    with_dir(|mgr, dir| {
        mgr.rename_file_in_dir(dir, from, to)
            .map_err(|err| fs_err("rename", err))
    })
}

pub fn digest(name: &str) -> Result<fwupd::Digest, FsError> {
    with_file(name, Mode::ReadOnly, |mgr, file| {
        let mut sha = fwupd::Sha256::new();
        let mut head = [0u8; 64];
        let mut len = 0u32;
        let mut buf = [0u8; 512];
        loop {
            let n = mgr
                .read(file, &mut buf)
                .map_err(|err| fs_err("read", err))?;
            if n == 0 {
                break;
            }
            if len < 64 {
                let want = (64 - len as usize).min(n);
                head[len as usize..len as usize + want].copy_from_slice(&buf[..want]);
            }
            sha.update(&buf[..n]);
            len = len.saturating_add(n as u32);
            if len > 8 * 1024 * 1024 {
                return Err(fs_err("read", "oversized"));
            }
        }
        Ok(fwupd::Digest {
            len,
            sha: sha.finish(),
            head,
        })
    })
}

/// Read `name` until EOF. `step` sees each chunk and returns false to stop.
/// The file stays open, so a multi-megabyte image is not reopened per chunk.
pub fn read_through(name: &str, mut step: impl FnMut(&[u8]) -> bool) -> Result<(), FsError> {
    with_file(name, Mode::ReadOnly, |mgr, file| {
        let mut buf = [0u8; 4096];
        loop {
            let n = mgr
                .read(file, &mut buf)
                .map_err(|err| fs_err("read", err))?;
            if n == 0 || !step(&buf[..n]) {
                break;
            }
        }
        Ok(())
    })
}

/// Read `out.len()` bytes starting at `offset`. A short file returns a short
/// slice. The file is not loaded into the heap.
pub fn read_at(name: &str, offset: u32, out: &mut [u8]) -> Result<usize, FsError> {
    if out.is_empty() {
        return Ok(0);
    }
    with_file(name, Mode::ReadOnly, |mgr, file| {
        if offset > 0 {
            mgr.file_seek_from_start(file, offset)
                .map_err(|err| fs_err("seek", err))?;
        }
        if let Some((cluster_off, cluster)) = chain_for_read(name, offset) {
            let _ = mgr.file_resume_chain(file, cluster_off, cluster);
        }
        let n = mgr.read(file, out).map_err(|err| fs_err("read", err))?;
        remember_chain(mgr, file, name);
        Ok(n)
    })
}

pub fn read_named(name: &str, out: &mut [u8]) -> Result<usize, FsError> {
    if out.is_empty() {
        return Ok(0);
    }
    with_file(name, Mode::ReadOnly, |mgr, file| {
        let mut got = 0;
        let mut buf = [0u8; 512];
        loop {
            if got >= out.len() {
                break;
            }
            let n = mgr
                .read(file, &mut buf)
                .map_err(|err| fs_err("read", err))?;
            if n == 0 {
                break;
            }
            let copy = n.min(out.len() - got);
            out[got..got + copy].copy_from_slice(&buf[..copy]);
            got += copy;
        }
        Ok(got)
    })
}

pub fn write_named(name: &str, data: &[u8], append: bool) -> Result<(), FsError> {
    if append {
        maybe_rotate(name);
    }
    let mode = if append {
        Mode::ReadWriteCreateOrAppend
    } else {
        Mode::ReadWriteCreateOrTruncate
    };
    with_file(name, mode, |mgr, file| {
        if data.is_empty() {
            return Ok(());
        }
        mgr.write(file, data).map_err(|err| fs_err("write", err))?;
        Ok(())
    })
}

pub fn append_log(message: &str) {
    if fs_guard().is_none() {
        return;
    }
    if crate::task::log_live() {
        crate::logger::post(1, 1, message.as_bytes());
        return;
    }
    append_log_direct(message);
}

pub fn append_log_direct(message: &str) {
    let mut line = alloc::string::String::from(message);
    while line.len() < 72 {
        line.push(' ');
    }
    line.push('\n');
    let _ = write_named(LOG_NAME, line.as_bytes(), true);
}

fn maybe_rotate(name: &str) {
    if name != LOG_NAME {
        return;
    }
    let _ = rotate_log();
}

fn rotate_log() -> Result<(), FsError> {
    let len = match file_len(LOG_NAME) {
        Ok(len) => len,
        Err(_) => return Ok(()),
    };
    let (max, archives) = crate::config_manager::log_limits();
    if len < max {
        return Ok(());
    }
    if archives == 0 {
        write_file(LOG_NAME, b"")?;
        log::info!("Truncated log at {len} bytes");
        return Ok(());
    }
    let _ = delete_archive(archives);
    let mut index = archives;
    while index > 1 {
        let from = archive_name(index - 1);
        let to = archive_name(index);
        if file_exists(from)? {
            let _ = delete_file(to);
            rename_file(from, to)?;
        }
        index -= 1;
    }
    if file_exists(LOG_NAME)? {
        let to = archive_name(1);
        let _ = delete_file(to);
        rename_file(LOG_NAME, to)?;
    }
    log::info!("Rotated log ({len} bytes, {archives} archives)");
    Ok(())
}

fn delete_archive(index: u32) -> Result<(), FsError> {
    delete_file(archive_name(index))
}

/// `LOG.TXT` or `LOG1.TXT`..`LOG16.TXT`. Nothing else is a saved log.
pub fn log_disk_ok(name: &str) -> bool {
    if name == LOG_NAME {
        return true;
    }
    let mut index = 1u32;
    while index <= 16 {
        if name == archive_name(index) {
            return true;
        }
        index += 1;
    }
    false
}

pub fn log_archive_name(index: u32) -> &'static str {
    archive_name(index)
}

fn archive_name(index: u32) -> &'static str {
    match index {
        1 => "LOG1.TXT",
        2 => "LOG2.TXT",
        3 => "LOG3.TXT",
        4 => "LOG4.TXT",
        5 => "LOG5.TXT",
        6 => "LOG6.TXT",
        7 => "LOG7.TXT",
        8 => "LOG8.TXT",
        9 => "LOG9.TXT",
        10 => "LOG10.TXT",
        11 => "LOG11.TXT",
        12 => "LOG12.TXT",
        13 => "LOG13.TXT",
        14 => "LOG14.TXT",
        15 => "LOG15.TXT",
        _ => "LOG16.TXT",
    }
}

fn scratch(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        CONFIG_NAME => Some(("CFG.TMP", "CFG.OLD")),
        LOG_CONFIG_NAME => Some(("LOGC.TMP", "LOGC.OLD")),
        BLOCK_CONFIG_NAME => Some(("BLK.TMP", "BLK.OLD")),
        _ => None,
    }
}

fn read_file(name: &str) -> Result<Vec<u8>, FsError> {
    with_file(name, Mode::ReadOnly, |mgr, file| {
        let mut out = Vec::new();
        let mut buf = [0u8; 512];
        // Other text files stay at 16 KiB. `BLOCK.JSN` and the spare copy
        // left by a replace are pretty-printed and can hold dozens of lists.
        let cap = if name == BLOCK_CONFIG_NAME || name == "BLK.OLD" || name == "BLK.TMP" {
            config::BLOCK_DOC_MAX
        } else {
            16384
        };
        loop {
            let n = mgr
                .read(file, &mut buf)
                .map_err(|err| fs_err("read", err))?;
            if n == 0 || out.len() >= cap {
                break;
            }
            let room = cap - out.len();
            let take = n.min(room);
            out.extend_from_slice(&buf[..take]);
            if take < n {
                break;
            }
        }
        Ok(out)
    })
}

fn write_file(name: &str, data: &[u8]) -> Result<(), FsError> {
    with_file(name, Mode::ReadWriteCreateOrTruncate, |mgr, file| {
        mgr.write(file, data).map_err(|err| fs_err("write", err))?;
        Ok(())
    })
}

/// One open volume, directory, and file, closed on every return path.
///
/// `VolumeManager` is built with a single volume slot. Dropping a `RawVolume`
/// does not free it. `release` is the only place that closes, so a missing
/// `CONFIG.TXT`, a failed log write, or an error from the callback cannot
/// leave the slot taken.
fn with_file<R>(
    name: &str,
    mode: Mode,
    f: impl FnOnce(&mut Mgr, RawFile) -> Result<R, FsError>,
) -> Result<R, FsError> {
    with_fs_irqs(|| with_file_locked(name, mode, f))
}

fn with_file_locked<R>(
    name: &str,
    mode: Mode,
    f: impl FnOnce(&mut Mgr, RawFile) -> Result<R, FsError>,
) -> Result<R, FsError> {
    let mut guard = fs_guard();
    let mgr = guard.as_mut().ok_or(FsError::NotInitialized)?;
    let volume = match mgr.open_raw_volume(VolumeIdx(0)) {
        Ok(volume) => volume,
        Err(err) => return Err(fs_err("open volume", err)),
    };
    let dir = match mgr.open_root_dir(volume) {
        Ok(dir) => dir,
        Err(err) => {
            let _ = release(mgr, volume, None, None);
            return Err(fs_err("open root", err));
        }
    };
    let file = match mgr.open_file_in_dir(dir, name, mode) {
        Ok(file) => file,
        Err(err) => {
            let closed = release(mgr, volume, Some(dir), None);
            // A missing CONFIG.TXT on a fresh volume is normal.
            if matches!(err, embedded_sdmmc::Error::NotFound) {
                return closed.and(Err(FsError::Io {
                    op: "open file",
                    detail: String::from("NotFound"),
                }));
            }
            return Err(closed.err().unwrap_or_else(|| fs_err("open file", err)));
        }
    };
    let result = f(mgr, file);
    let closed = release(mgr, volume, Some(dir), Some(file));
    match (result, closed) {
        (Err(err), _) => Err(err),
        (Ok(_), Err(err)) => Err(err),
        (Ok(value), Ok(())) => Ok(value),
    }
}

fn with_dir<R>(
    f: impl FnOnce(&mut Mgr, embedded_sdmmc::RawDirectory) -> Result<R, FsError>,
) -> Result<R, FsError> {
    with_fs_irqs(|| with_dir_locked(f))
}

fn with_dir_locked<R>(
    f: impl FnOnce(&mut Mgr, embedded_sdmmc::RawDirectory) -> Result<R, FsError>,
) -> Result<R, FsError> {
    let mut guard = fs_guard();
    let mgr = guard.as_mut().ok_or(FsError::NotInitialized)?;
    let volume = match mgr.open_raw_volume(VolumeIdx(0)) {
        Ok(volume) => volume,
        Err(err) => return Err(fs_err("open volume", err)),
    };
    let dir = match mgr.open_root_dir(volume) {
        Ok(dir) => dir,
        Err(err) => {
            let _ = release(mgr, volume, None, None);
            return Err(fs_err("open root", err));
        }
    };
    let result = f(mgr, dir);
    let closed = release(mgr, volume, Some(dir), None);
    match (result, closed) {
        (Err(err), _) => Err(err),
        (Ok(_), Err(err)) => Err(err),
        (Ok(value), Ok(())) => Ok(value),
    }
}

fn release(
    mgr: &mut Mgr,
    volume: embedded_sdmmc::RawVolume,
    dir: Option<embedded_sdmmc::RawDirectory>,
    file: Option<RawFile>,
) -> Result<(), FsError> {
    let mut error = None;
    if let Some(file) = file {
        if let Err(err) = mgr.close_file(file) {
            error = Some(fs_err("close file", err));
        }
    }
    if let Some(dir) = dir {
        if let Err(err) = mgr.close_dir(dir) {
            error.get_or_insert_with(|| fs_err("close dir", err));
        }
    }
    if let Err(err) = mgr.close_volume(volume) {
        error.get_or_insert_with(|| fs_err("close volume", err));
    }
    match error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

pub fn write_new(name: &str, data: &[u8]) -> Result<(), FsError> {
    forget_chain(name);
    with_file(name, Mode::ReadWriteCreateOrTruncate, |mgr, file| {
        if !data.is_empty() {
            mgr.write(file, data).map_err(|err| fs_err("write", err))?;
        }
        remember_chain(mgr, file, name);
        Ok(())
    })
}

pub fn append_bytes(name: &str, data: &[u8]) -> Result<(), FsError> {
    with_file(name, Mode::ReadWriteCreateOrAppend, |mgr, file| {
        if data.is_empty() {
            return Ok(());
        }
        let len = mgr
            .file_length(file)
            .map_err(|err| fs_err("file length", err))?;
        if let Some((cluster_off, cluster)) = chain_for_append(name, len) {
            let _ = mgr.file_resume_chain(file, cluster_off, cluster);
        }
        mgr.write(file, data).map_err(|err| fs_err("write", err))?;
        remember_chain(mgr, file, name);
        Ok(())
    })
}

pub fn file_time(name: &str) -> Result<Timestamp, FsError> {
    with_dir(|mgr, dir| {
        let entry = mgr.find_directory_entry(dir, name).map_err(|err| {
            if matches!(err, embedded_sdmmc::Error::NotFound) {
                FsError::Io {
                    op: "stat",
                    detail: String::from("NotFound"),
                }
            } else {
                fs_err("stat", err)
            }
        })?;
        Ok(entry.mtime)
    })
}

/// Walk the FAT root. `f` sees each 8.3 name, size, and directory flag.
/// Volume labels, `.` and `..` are skipped. The callback must not call
/// back into this module: the volume lock is held for the walk.
pub fn list_root(mut f: impl FnMut(&str, u32, bool)) -> Result<(), FsError> {
    with_dir(|mgr, dir| {
        mgr.iterate_dir(dir, |entry| {
            if entry.attributes.is_volume() {
                return;
            }
            let mut buf = [0u8; 12];
            let Some(n) = fat_name(entry, &mut buf) else {
                return;
            };
            let Ok(name) = core::str::from_utf8(&buf[..n]) else {
                return;
            };
            if name == "." || name == ".." {
                return;
            }
            f(name, entry.size, entry.attributes.is_directory());
        })
        .map_err(|err| fs_err("list root", err))
    })
}

/// Re-list the root, then delete `want` only when `ok` still accepts the
/// live entry. `ok` also sees whether `CONFIG.JSN`, `LOG.JSN`, and
/// `BLOCK.JSN` are present on this walk. The volume lock stays held from
/// the classify through the delete.
pub fn delete_root_if(
    want: &str,
    mut ok: impl FnMut(&str, u32, bool, bool, bool, bool) -> bool,
) -> Result<Option<u32>, FsError> {
    with_dir(|mgr, dir| {
        let mut found: Option<([u8; 12], usize, u32, bool)> = None;
        let mut config_jsn = false;
        let mut log_jsn = false;
        let mut block_jsn = false;
        mgr.iterate_dir(dir, |entry| {
            if entry.attributes.is_volume() {
                return;
            }
            let mut buf = [0u8; 12];
            let Some(n) = fat_name(entry, &mut buf) else {
                return;
            };
            let Ok(name) = core::str::from_utf8(&buf[..n]) else {
                return;
            };
            if name == "." || name == ".." {
                return;
            }
            if !entry.attributes.is_directory() {
                if eq_ci_name(name, CONFIG_NAME) {
                    config_jsn = true;
                } else if eq_ci_name(name, LOG_CONFIG_NAME) {
                    log_jsn = true;
                } else if eq_ci_name(name, BLOCK_CONFIG_NAME) {
                    block_jsn = true;
                }
            }
            if found.is_none() && eq_ci_name(name, want) {
                found = Some((buf, n, entry.size, entry.attributes.is_directory()));
            }
        })
        .map_err(|err| fs_err("list root", err))?;
        let Some((buf, n, size, is_dir)) = found else {
            return Ok(None);
        };
        let name = core::str::from_utf8(&buf[..n]).unwrap_or("");
        if !ok(name, size, is_dir, config_jsn, log_jsn, block_jsn) {
            return Ok(None);
        }
        match mgr.delete_file_in_dir(dir, name) {
            Ok(()) => Ok(Some(size)),
            Err(err) if matches!(err, embedded_sdmmc::Error::NotFound) => Ok(None),
            Err(err) => Err(fs_err("delete", err)),
        }
    })
}

fn fat_name(entry: &embedded_sdmmc::DirEntry, buf: &mut [u8; 12]) -> Option<usize> {
    let base = entry.name.base_name();
    let ext = entry.name.extension();
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return None;
    }
    buf[..base.len()].copy_from_slice(base);
    let mut n = base.len();
    if !ext.is_empty() {
        buf[n] = b'.';
        n += 1;
        buf[n..n + ext.len()].copy_from_slice(ext);
        n += ext.len();
    }
    Some(n)
}

fn eq_ci_name(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .all(|(a, b)| a.eq_ignore_ascii_case(&b))
}

pub fn swing_file(from: &str, to: &str) -> Result<(), FsError> {
    if file_exists(to)? {
        delete_file(to)?;
    }
    forget_chain(from);
    forget_chain(to);
    rename_file(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    fn rename_failed() -> FsError {
        FsError::Io {
            op: "rename",
            detail: String::from("failed"),
        }
    }

    #[test]
    fn failed_log_jsn_rename_restores_logc_old() {
        let restored = Cell::new(false);
        let dropped = Cell::new(false);
        let err = commit_replace(
            true,
            Err(rename_failed()),
            || restored.set(true),
            || dropped.set(true),
        )
        .unwrap_err();
        assert!(matches!(err, FsError::Io { op: "rename", .. }));
        assert!(restored.get(), "LOGC.OLD must be renamed back to LOG.JSN");
        assert!(
            !dropped.get(),
            "the spare copy stays until restore finishes"
        );
    }

    #[test]
    fn successful_replace_drops_the_spare_copy() {
        let restored = Cell::new(false);
        let dropped = Cell::new(false);
        commit_replace(true, Ok(()), || restored.set(true), || dropped.set(true)).unwrap();
        assert!(dropped.get());
        assert!(!restored.get());
    }

    #[test]
    fn failed_replace_without_a_live_file_does_not_restore() {
        let restored = Cell::new(false);
        let dropped = Cell::new(false);
        let err = commit_replace(
            false,
            Err(rename_failed()),
            || restored.set(true),
            || dropped.set(true),
        );
        assert!(err.is_err());
        assert!(!restored.get());
        assert!(!dropped.get());
    }
}
