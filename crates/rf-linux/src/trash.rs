//! FreeDesktop.org Trash Specification 1.0 (`$XDG_DATA_HOME/Trash` / `~/.local/share/Trash`
//! and per-mount `<mount>/.Trash/$uid` or `<mount>/.Trash-$uid`).
//!
//! Trashing on the same mount uses `openat(O_CREAT | O_EXCL)` for `[Trash Info]` and
//! `renameat2(RENAME_NOREPLACE)` into `files/` for O(1) atomic moves without per-file `fsync`.
//! Batches of individual files are processed across a parallel worker pool.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::NaiveDateTime;
use rayon::prelude::*;
use rf_platform::{
    ConflictPolicy, PlatformFs, PlatformTrash, ProgressSink, TransferKind, TransferRequest, TrashItem, TrashedRecord,
};

use crate::LinuxPlatform;

const RENAME_NOREPLACE: libc::c_uint = 1;
static COLLISION_SEQ: AtomicU64 = AtomicU64::new(1);

/// Dedicated 4-thread pool for parallel `trash_items` / `empty_trash` batches.
fn trash_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .thread_name(|i| format!("rf-linux-trash-{i}"))
            .build()
            .expect("build rf-linux trash thread pool")
    })
}

/// Resolves the user's FreeDesktop home Trash directory (`$XDG_DATA_HOME/Trash` or `~/.local/share/Trash`).
pub fn user_trash_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("Trash"))
}

/// Configurable FreeDesktop Trash backend (`home_override` isolates tests/benchmarks from `~/.local/share/Trash`).
#[derive(Debug, Default, Clone)]
pub struct LinuxTrash {
    home_override: Option<PathBuf>,
}

impl LinuxTrash {
    /// Creates a backend targeting the user's real FreeDesktop Trash directories.
    pub fn new() -> Self {
        Self { home_override: None }
    }

    /// Creates an isolated backend rooted at `home_trash` (for tests and benchmarks).
    pub fn with_home_trash(home_trash: PathBuf) -> Self {
        Self {
            home_override: Some(home_trash),
        }
    }

    fn home_trash_dir(&self) -> anyhow::Result<PathBuf> {
        self.home_override
            .clone()
            .or_else(user_trash_dir)
            .ok_or_else(|| anyhow::anyhow!("unable to resolve $XDG_DATA_HOME/Trash"))
    }
}

#[derive(Clone)]
struct MountEntry {
    mount_point: PathBuf,
    dev_id: u64,
}

fn read_mounts() -> Vec<MountEntry> {
    let Ok(text) = fs::read_to_string("/proc/mounts") else {
        return Vec::new();
    };
    let mut mounts = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(_dev), Some(mnt)) = (parts.next(), parts.next()) else {
            continue;
        };
        let mount_point = PathBuf::from(mnt.replace("\\040", " "));
        if let Ok(meta) = fs::metadata(&mount_point) {
            mounts.push(MountEntry {
                mount_point,
                dev_id: meta.dev(),
            });
        }
    }
    mounts.sort_by(|a, b| b.mount_point.as_os_str().len().cmp(&a.mount_point.as_os_str().len()));
    mounts
}

fn ensure_trash_layout(dir: &Path) -> anyhow::Result<(PathBuf, PathBuf)> {
    let info = dir.join("info");
    let files = dir.join("files");
    fs::create_dir_all(&info)?;
    fs::create_dir_all(&files)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    Ok((info, files))
}

#[derive(Clone)]
struct ResolvedTrash {
    trash_dir: PathBuf,
    mount_root: Option<PathBuf>,
    info_fd: Arc<OwnedFd>,
    files_fd: Arc<OwnedFd>,
}

fn open_dir_fd(path: &Path) -> anyhow::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes())?;
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn resolve_trash_for_dev(
    home_trash: &Path,
    home_dev: Option<u64>,
    item_path: &Path,
    item_dev: u64,
    mounts: &[MountEntry],
    isolated: bool,
) -> anyhow::Result<ResolvedTrash> {
    if isolated || home_dev == Some(item_dev) {
        ensure_trash_layout(home_trash)?;
        return Ok(ResolvedTrash {
            trash_dir: home_trash.to_path_buf(),
            mount_root: None,
            info_fd: Arc::new(open_dir_fd(&home_trash.join("info"))?),
            files_fd: Arc::new(open_dir_fd(&home_trash.join("files"))?),
        });
    }

    let uid = unsafe { libc::geteuid() };
    let abs = if item_path.is_absolute() {
        item_path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(item_path)
    };
    let mount = mounts
        .iter()
        .find(|m| m.dev_id == item_dev && abs.starts_with(&m.mount_point))
        .or_else(|| mounts.iter().find(|m| m.dev_id == item_dev));

    if let Some(m) = mount {
        // Spec 1.0 method 1: $topdir/.Trash/$uid (only if .Trash is a real dir with sticky bit)
        let shared = m.mount_point.join(".Trash");
        if let Ok(meta) = fs::symlink_metadata(&shared)
            && !meta.file_type().is_symlink()
            && meta.is_dir()
            && (meta.permissions().mode() & 0o1000) != 0
        {
            let candidate = shared.join(uid.to_string());
            if ensure_trash_layout(&candidate).is_ok() {
                return Ok(ResolvedTrash {
                    trash_dir: candidate.clone(),
                    mount_root: Some(m.mount_point.clone()),
                    info_fd: Arc::new(open_dir_fd(&candidate.join("info"))?),
                    files_fd: Arc::new(open_dir_fd(&candidate.join("files"))?),
                });
            }
        }

        // Spec 1.0 method 2: $topdir/.Trash-$uid
        let user_top = m.mount_point.join(format!(".Trash-{uid}"));
        if ensure_trash_layout(&user_top).is_ok() {
            return Ok(ResolvedTrash {
                trash_dir: user_top.clone(),
                mount_root: Some(m.mount_point.clone()),
                info_fd: Arc::new(open_dir_fd(&user_top.join("info"))?),
                files_fd: Arc::new(open_dir_fd(&user_top.join("files"))?),
            });
        }
    }

    // Fallback: home trash (cross-device move will copy+unlink if EXDEV)
    ensure_trash_layout(home_trash)?;
    Ok(ResolvedTrash {
        trash_dir: home_trash.to_path_buf(),
        mount_root: None,
        info_fd: Arc::new(open_dir_fd(&home_trash.join("info"))?),
        files_fd: Arc::new(open_dir_fd(&home_trash.join("files"))?),
    })
}

/// Percent-encodes a filesystem path per RFC 3986 / FreeDesktop Trash Spec 1.0 (preserving `/`).
pub fn percent_encode_path(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let mut out = String::with_capacity(bytes.len() + 8);
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Decodes a percent-encoded path string from a `.trashinfo` `Path=` field.
pub fn percent_decode_path(encoded: &str) -> PathBuf {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn collision_name(base: &str, attempt: u32) -> String {
    if attempt == 0 {
        return base.to_string();
    }
    if attempt <= 8 {
        if let Some(dot) = base.rfind('.')
            && dot > 0
        {
            return format!("{} ({}){}", &base[..dot], attempt + 1, &base[dot..]);
        }
        return format!("{base} ({})", attempt + 1);
    }
    let seq = COLLISION_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(dot) = base.rfind('.')
        && dot > 0
    {
        format!("{}.{seq}{}", &base[..dot], &base[dot..])
    } else {
        format!("{base}.{seq}")
    }
}

/// Formats `[Trash Info]` payload bytes without extra heap allocations.
fn format_trashinfo_bytes(stored_path: &Path, deletion_date: &str) -> Vec<u8> {
    let enc = percent_encode_path(stored_path);
    let mut out = Vec::with_capacity(38 + enc.len() + deletion_date.len());
    out.extend_from_slice(b"[Trash Info]\nPath=");
    out.extend_from_slice(enc.as_bytes());
    out.extend_from_slice(b"\nDeletionDate=");
    out.extend_from_slice(deletion_date.as_bytes());
    out.push(b'\n');
    out
}

fn renameat2_noreplace(
    src_fd: libc::c_int,
    src_c: &CString,
    dst_fd: libc::c_int,
    dst_c: &CString,
) -> std::io::Result<()> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            src_fd,
            src_c.as_ptr(),
            dst_fd,
            dst_c.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ENOSYS) {
        let mut st: libc::statx = unsafe { std::mem::zeroed() };
        let exists = unsafe {
            libc::statx(
                dst_fd,
                dst_c.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_DONT_SYNC,
                libc::STATX_TYPE,
                &mut st,
            ) == 0
        };
        if exists {
            return Err(std::io::Error::from_raw_os_error(libc::EEXIST));
        }
        let rc2 = unsafe { libc::renameat(src_fd, src_c.as_ptr(), dst_fd, dst_c.as_ptr()) };
        if rc2 == 0 {
            return Ok(());
        }
        return Err(std::io::Error::last_os_error());
    }
    Err(err)
}

fn trash_one(
    src: &Path,
    resolved: &ResolvedTrash,
    deletion_date: &str,
) -> anyhow::Result<TrashedRecord> {
    let abs_src = if src.is_absolute() {
        src.to_path_buf()
    } else {
        std::env::current_dir()?.join(src)
    };
    let base_name = abs_src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| anyhow::anyhow!("cannot trash path without file name: {}", abs_src.display()))?;

    let stored_path = match &resolved.mount_root {
        Some(mount) => abs_src.strip_prefix(mount).unwrap_or(&abs_src).to_path_buf(),
        None => abs_src.clone(),
    };
    let info_payload = format_trashinfo_bytes(&stored_path, deletion_date);
    let src_c = CString::new(abs_src.as_os_str().as_bytes())?;
    let info_fd = resolved.info_fd.as_raw_fd();
    let files_fd = resolved.files_fd.as_raw_fd();

    for attempt in 0u32..1024 {
        let cand = collision_name(&base_name, attempt);
        let info_name = format!("{cand}.trashinfo");
        let info_c = CString::new(info_name.as_bytes())?;
        let file_c = CString::new(cand.as_bytes())?;

        // Spec 1.0: create `.trashinfo` exclusively before moving item into `files/`.
        let fd = unsafe {
            libc::openat(
                info_fd,
                info_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            return Err(err.into());
        }
        let write_ok = {
            let mut f = unsafe { File::from_raw_fd(fd) };
            f.write_all(&info_payload)
        };
        if let Err(e) = write_ok {
            unsafe {
                libc::unlinkat(info_fd, info_c.as_ptr(), 0);
            }
            return Err(e.into());
        }

        match renameat2_noreplace(libc::AT_FDCWD, &src_c, files_fd, &file_c) {
            Ok(()) => {
                let backend_id = resolved.trash_dir.join("info").join(&info_name).to_string_lossy().into_owned();
                return Ok(TrashedRecord {
                    original_path: abs_src,
                    backend_id,
                });
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::EEXIST) | Some(libc::ENOTEMPTY)) => {
                unsafe {
                    libc::unlinkat(info_fd, info_c.as_ptr(), 0);
                }
                continue;
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                let files_dir = resolved.trash_dir.join("files");
                let target_file = files_dir.join(&cand);
                if fs::symlink_metadata(&target_file).is_ok() {
                    unsafe {
                        libc::unlinkat(info_fd, info_c.as_ptr(), 0);
                    }
                    continue;
                }
                // Cross-device fallback: copy+unlink using high-speed transfer engine
                let res = LinuxPlatform.transfer_items(
                    &TransferRequest {
                        sources: vec![abs_src.clone()],
                        dest_dir: files_dir,
                        kind: TransferKind::Move,
                        conflict: ConflictPolicy::Skip,
                    },
                    None,
                );
                if let Err(err) = res {
                    unsafe {
                        libc::unlinkat(info_fd, info_c.as_ptr(), 0);
                    }
                    return Err(err);
                }
                // If collision rename happened during move, ensure target_file matches; ConflictPolicy::Skip guarantees exact name.
                if fs::symlink_metadata(&target_file).is_err() {
                    unsafe {
                        libc::unlinkat(info_fd, info_c.as_ptr(), 0);
                    }
                    continue;
                }
                let backend_id = resolved.trash_dir.join("info").join(&info_name).to_string_lossy().into_owned();
                return Ok(TrashedRecord {
                    original_path: abs_src,
                    backend_id,
                });
            }
            Err(e) => {
                unsafe {
                    libc::unlinkat(info_fd, info_c.as_ptr(), 0);
                }
                return Err(e.into());
            }
        }
    }

    anyhow::bail!("too many name collisions trashing {}", abs_src.display())
}

fn parse_trashinfo(content: &str, mount_root: Option<&Path>) -> Option<(PathBuf, i64)> {
    let mut in_section = false;
    let mut path_val = None;
    let mut date_val = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_section = line == "[Trash Info]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Path=") {
            path_val = Some(rest);
        } else if let Some(rest) = line.strip_prefix("DeletionDate=") {
            date_val = Some(rest);
        }
    }

    let raw_path = percent_decode_path(path_val?);
    let original_location = match (raw_path.is_relative(), mount_root) {
        (true, Some(mount)) => mount.join(raw_path),
        _ => raw_path,
    };
    let deleted_ms = date_val
        .and_then(|s| NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%dT%H:%M:%S").ok())
        .and_then(|dt| dt.and_local_timezone(chrono::Local).single())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0);

    Some((original_location, deleted_ms))
}

impl LinuxTrash {
    fn discover_trash_dirs(&self) -> anyhow::Result<Vec<(PathBuf, Option<PathBuf>)>> {
        let home = self.home_trash_dir()?;
        let mut dirs = vec![(home, None)];
        if self.home_override.is_some() {
            return Ok(dirs);
        }
        let uid = unsafe { libc::geteuid() };
        for m in read_mounts() {
            let shared = m.mount_point.join(".Trash").join(uid.to_string());
            if shared.is_dir() {
                dirs.push((shared, Some(m.mount_point.clone())));
            }
            let top = m.mount_point.join(format!(".Trash-{uid}"));
            if top.is_dir() {
                dirs.push((top, Some(m.mount_point)));
            }
        }
        Ok(dirs)
    }

    /// Restores items given exact `backend_id`s (used by [`UndoLog`] undo of Trash).
    pub fn restore_by_ids(&self, records: &[TrashedRecord]) -> anyhow::Result<()> {
        let items: Vec<TrashItem> = records
            .iter()
            .map(|r| TrashItem {
                name: r
                    .original_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                original_location: r.original_path.clone(),
                deleted_ms: 0,
                size: 0,
                backend_id: r.backend_id.clone(),
                is_dir: false,
            })
            .collect();
        self.restore_items(&items)
    }
}

impl PlatformTrash for LinuxTrash {
    fn trash_items(&self, paths: &[PathBuf], progress: Option<&ProgressSink>) -> anyhow::Result<Vec<TrashedRecord>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if progress.is_some_and(ProgressSink::is_cancelled) {
            anyhow::bail!("cancelled");
        }

        let home_trash = self.home_trash_dir()?;
        let isolated = self.home_override.is_some();
        let home_dev = fs::metadata(&home_trash)
            .ok()
            .or_else(|| home_trash.parent().and_then(|p| fs::metadata(p).ok()))
            .map(|m| m.dev());
        let mounts = if isolated { Vec::new() } else { read_mounts() };
        let deletion_date = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();

        // Pre-resolve trash destinations per device id once for the whole batch.
        let mut by_dev: HashMap<u64, ResolvedTrash> = HashMap::new();
        let mut jobs: Vec<(&PathBuf, ResolvedTrash)> = Vec::with_capacity(paths.len());
        for p in paths {
            let parent = p.parent().filter(|par| !par.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
            let meta = fs::symlink_metadata(p)?;
            let parent_dev = fs::metadata(parent).map(|m| m.dev()).unwrap_or_else(|_| meta.dev());
            let resolved = if let Some(existing) = by_dev.get(&parent_dev) {
                existing.clone()
            } else {
                let r = resolve_trash_for_dev(&home_trash, home_dev, p, parent_dev, &mounts, isolated)?;
                by_dev.insert(parent_dev, r.clone());
                r
            };
            jobs.push((p, resolved));
        }

        let total = jobs.len() as u64;
        if jobs.len() < 64 {
            let mut records = Vec::with_capacity(jobs.len());
            for (idx, (p, resolved)) in jobs.iter().enumerate() {
                if progress.is_some_and(ProgressSink::is_cancelled) {
                    anyhow::bail!("cancelled");
                }
                records.push(trash_one(p, resolved, &deletion_date)?);
                if let Some(sink) = progress {
                    (sink.on_progress)((idx + 1) as u64, total, p);
                }
            }
            return Ok(records);
        }

        let done = AtomicU64::new(0);
        let emit_lock = Mutex::new(());
        let records = trash_pool().install(|| {
            jobs.par_iter()
                .map(|(p, resolved)| -> anyhow::Result<TrashedRecord> {
                    if progress.is_some_and(ProgressSink::is_cancelled) {
                        anyhow::bail!("cancelled");
                    }
                    let rec = trash_one(p, resolved, &deletion_date)?;
                    let cur = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if let Some(sink) = progress
                        && (cur == total || cur % 256 == 0)
                        && let Ok(_g) = emit_lock.try_lock()
                    {
                        (sink.on_progress)(cur, total, p);
                    }
                    Ok(rec)
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })?;
        if let Some(sink) = progress
            && let Some(last) = paths.last()
        {
            (sink.on_progress)(total, total, last);
        }
        Ok(records)
    }

    fn list_trash(&self) -> anyhow::Result<Vec<TrashItem>> {
        let mut items = Vec::new();
        for (trash_dir, mount_root) in self.discover_trash_dirs()? {
            let info_dir = trash_dir.join("info");
            let files_dir = trash_dir.join("files");
            let Ok(rd) = fs::read_dir(&info_dir) else { continue };
            for entry in rd.flatten() {
                let info_path = entry.path();
                let fname = entry.file_name();
                let Some(fname_str) = fname.to_str() else { continue };
                let Some(trash_name) = fname_str.strip_suffix(".trashinfo") else { continue };
                let Ok(content) = fs::read_to_string(&info_path) else { continue };
                let Some((original_location, deleted_ms)) = parse_trashinfo(&content, mount_root.as_deref()) else {
                    continue;
                };
                let data_path = files_dir.join(trash_name);
                let Ok(meta) = fs::symlink_metadata(&data_path) else { continue };
                let is_dir = !meta.file_type().is_symlink() && meta.is_dir();
                let name = original_location
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| trash_name.to_string());
                items.push(TrashItem {
                    name,
                    original_location,
                    deleted_ms,
                    size: if is_dir { 0 } else { meta.len() },
                    backend_id: info_path.to_string_lossy().into_owned(),
                    is_dir,
                });
            }
        }
        Ok(items)
    }

    fn restore_items(&self, items: &[TrashItem]) -> anyhow::Result<()> {
        for item in items {
            let info_path = PathBuf::from(&item.backend_id);
            let trash_name = info_path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| s.strip_suffix(".trashinfo"))
                .ok_or_else(|| anyhow::anyhow!("invalid trash backend_id: {}", item.backend_id))?;
            let trash_dir = info_path
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| anyhow::anyhow!("invalid trashinfo path: {}", info_path.display()))?;
            let files_path = trash_dir.join("files").join(trash_name);

            if let Some(parent) = item.original_location.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::symlink_metadata(&item.original_location).is_ok() {
                anyhow::bail!("restore target already exists: {}", item.original_location.display());
            }

            let src_c = CString::new(files_path.as_os_str().as_bytes())?;
            let dst_c = CString::new(item.original_location.as_os_str().as_bytes())?;
            match renameat2_noreplace(libc::AT_FDCWD, &src_c, libc::AT_FDCWD, &dst_c) {
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    let parent = item
                        .original_location
                        .parent()
                        .ok_or_else(|| anyhow::anyhow!("restore target has no parent"))?;
                    LinuxPlatform.transfer_items(
                        &TransferRequest {
                            sources: vec![files_path],
                            dest_dir: parent.to_path_buf(),
                            kind: TransferKind::Move,
                            conflict: ConflictPolicy::Ask,
                        },
                        None,
                    )?;
                }
                Err(e) => return Err(e.into()),
            }
            let _ = fs::remove_file(&info_path);
        }
        Ok(())
    }

    fn empty_trash(&self) -> anyhow::Result<()> {
        let mut to_remove = Vec::new();
        for (trash_dir, _) in self.discover_trash_dirs()? {
            for sub in ["info", "files"] {
                let dir = trash_dir.join(sub);
                let Ok(rd) = fs::read_dir(&dir) else { continue };
                for entry in rd.flatten() {
                    to_remove.push(entry.path());
                }
            }
        }
        if to_remove.is_empty() {
            return Ok(());
        }
        trash_pool().install(|| {
            to_remove.par_iter().try_for_each(|p| -> anyhow::Result<()> {
                let meta = match fs::symlink_metadata(p) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(e) => return Err(e.into()),
                };
                if !meta.file_type().is_symlink() && meta.is_dir() {
                    fs::remove_dir_all(p)?;
                } else {
                    fs::remove_file(p)?;
                }
                Ok(())
            })
        })
    }
}

impl PlatformTrash for LinuxPlatform {
    fn trash_items(&self, paths: &[PathBuf], progress: Option<&ProgressSink>) -> anyhow::Result<Vec<TrashedRecord>> {
        LinuxTrash::new().trash_items(paths, progress)
    }

    fn list_trash(&self) -> anyhow::Result<Vec<TrashItem>> {
        LinuxTrash::new().list_trash()
    }

    fn restore_items(&self, items: &[TrashItem]) -> anyhow::Result<()> {
        LinuxTrash::new().restore_items(items)
    }

    fn empty_trash(&self) -> anyhow::Result<()> {
        LinuxTrash::new().empty_trash()
    }
}

#[allow(dead_code)]
fn _unused_open_options_marker(_: &OpenOptions) {}

#[cfg(test)]
mod tests {
    use super::*;

    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(tag: &str) -> Guard {
        let p = std::env::temp_dir().join(format!("rf-linux-trash-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Guard(p)
    }

    #[test]
    fn percent_encoding_handles_spaces_unicode_and_reserved_chars() {
        let p = Path::new("/home/user/My Docs/résumé #1 (100%)?.pdf");
        let enc = percent_encode_path(p);
        assert_eq!(enc, "/home/user/My%20Docs/r%C3%A9sum%C3%A9%20%231%20%28100%25%29%3F.pdf");
        assert_eq!(percent_decode_path(&enc), p);
    }

    #[test]
    fn trash_special_chars_collisions_restore_and_empty() {
        let g = temp_root("ops");
        let trash = LinuxTrash::with_home_trash(g.0.join("Trash"));
        let work = g.0.join("work");
        fs::create_dir_all(work.join("nested")).unwrap();

        let special = work.join("hello world #1 (test%).txt");
        fs::write(&special, b"special-bytes").unwrap();
        let dir_item = work.join("nested");
        fs::write(dir_item.join("inner.bin"), b"inner").unwrap();

        let recs = trash.trash_items(&[special.clone(), dir_item.clone()], None).unwrap();
        assert_eq!(recs.len(), 2);
        assert!(!special.exists());
        assert!(!dir_item.exists());

        // Second file with identical name collides in Trash and gets distinct suffix
        fs::write(&special, b"second-copy").unwrap();
        let recs2 = trash.trash_items(&[special.clone()], None).unwrap();
        assert_ne!(recs[0].backend_id, recs2[0].backend_id);

        let listed = trash.list_trash().unwrap();
        assert_eq!(listed.len(), 3);

        // Restore directory even if work/ was removed (recreates parent dir)
        fs::remove_dir_all(&work).unwrap();
        let dir_entry = listed.iter().find(|i| i.is_dir).unwrap().clone();
        trash.restore_items(&[dir_entry]).unwrap();
        assert_eq!(fs::read(dir_item.join("inner.bin")).unwrap(), b"inner");

        // Restore first file and leave second, then empty_trash
        let first_file = listed.iter().find(|i| i.backend_id == recs[0].backend_id).unwrap().clone();
        trash.restore_items(&[first_file]).unwrap();
        assert_eq!(fs::read(&special).unwrap(), b"special-bytes");

        trash.empty_trash().unwrap();
        assert!(trash.list_trash().unwrap().is_empty());
    }
}
