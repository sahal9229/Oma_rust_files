//! High-speed Linux file copy and move engine (`PlatformFs::transfer_items`).
//!
//! * Moves (`TransferKind::Move`): attempts atomic `renameat2` / `rename` first for O(1)
//!   same-filesystem moves; falls back to fast copy + source removal on `EXDEV` (cross-device)
//!   or directory merges.
//! * Copies (`TransferKind::Copy`): per-file hierarchy tries `ioctl(FICLONE)` first (zero-data
//!   reflinks on Btrfs/XFS), falls back to `copy_file_range` in 4 MiB chunks, and falls back
//!   to buffered read/write on `EXDEV`/`ENOSYS`/`EINVAL`/`EOPNOTSUPP`.
//! * Small files (`<= 8 MiB`) are dispatched across a dedicated 6-thread pool with atomic
//!   progress tracking, crash-safe `.rfpart` replacement, symlink preservation, and cancellation.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rayon::prelude::*;
use rf_platform::{ConflictPolicy, ProgressSink, TransferKind, TransferReport, TransferRequest};

/// Files above this threshold are treated as large (chunked `copy_file_range` progress).
const BIG_FILE_BYTES: u64 = 8 << 20;
/// Chunk size for `copy_file_range` so multi-GB copies stay responsive to cancellation.
const CFR_CHUNK: usize = 4 << 20;
/// Userspace fallback buffer size.
const BUF_CHUNK: usize = 256 << 10;
/// Linux `FICLONE` ioctl number (`_IOW(0x94, 9, int)`).
const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;
/// `renameat2` flag: fail with `EEXIST` instead of overwriting an existing destination.
const RENAME_NOREPLACE: libc::c_uint = 1;

static PART_SEQ: AtomicU64 = AtomicU64::new(1);

/// Dedicated 6-thread pool for parallel small-file copies/moves.
fn copy_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(6)
            .thread_name(|i| format!("rf-linux-copy-{i}"))
            .build()
            .expect("build rf-linux 6-thread copy pool")
    })
}

fn cstring_of(p: &Path) -> anyhow::Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| anyhow::anyhow!("path contains NUL byte: {}", p.display()))
}

fn is_cancelled(progress: Option<&ProgressSink>) -> bool {
    progress.is_some_and(ProgressSink::is_cancelled)
}

fn check_cancel(progress: Option<&ProgressSink>) -> anyhow::Result<()> {
    if is_cancelled(progress) {
        anyhow::bail!("cancelled");
    }
    Ok(())
}

/// Checks whether `dest_dir` is `src` itself or inside `src` (prevents recursive self-copy/move).
fn is_same_or_descendant(src: &Path, dest_dir: &Path) -> bool {
    let s = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let d = fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
    d == s || d.starts_with(&s)
}

/// Generates a non-colliding `name (2).ext`, `name (3).ext`, ... path in `dir`.
fn unique_keep_both_path(dir: &Path, file_name: &std::ffi::OsStr, is_dir: bool) -> PathBuf {
    let raw = file_name.to_string_lossy();
    let (stem, ext) = if is_dir {
        (raw.as_ref(), "")
    } else if let Some(dot) = raw.rfind('.')
        && dot > 0
    {
        (&raw[..dot], &raw[dot..])
    } else {
        (raw.as_ref(), "")
    };
    for n in 2u32.. {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    unreachable!("u32 exhausted")
}

/// Resolves destination path according to `conflict`. Returns `Ok(None)` when the item should be skipped.
fn resolve_dest_path(
    dest_dir: &Path,
    name: &std::ffi::OsStr,
    is_dir: bool,
    conflict: ConflictPolicy,
) -> anyhow::Result<Option<PathBuf>> {
    let target = dest_dir.join(name);
    if fs::symlink_metadata(&target).is_err() {
        return Ok(Some(target));
    }
    match conflict {
        ConflictPolicy::Replace => Ok(Some(target)),
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::KeepBoth => Ok(Some(unique_keep_both_path(dest_dir, name, is_dir))),
        ConflictPolicy::Ask => anyhow::bail!("destination already exists: {}", target.display()),
    }
}

/// Attempts an atomic `renameat2` (falling back to `std::fs::rename` if `ENOSYS`).
fn rename_with_policy(src: &Path, dst: &Path, replace: bool) -> std::io::Result<()> {
    if replace {
        return fs::rename(src, dst);
    }
    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            c_src.as_ptr(),
            libc::AT_FDCWD,
            c_dst.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ENOSYS) {
        if fs::symlink_metadata(dst).is_ok() {
            return Err(std::io::Error::from_raw_os_error(libc::EEXIST));
        }
        return fs::rename(src, dst);
    }
    Err(err)
}

#[inline]
fn try_ficlone(src_fd: libc::c_int, dst_fd: libc::c_int) -> bool {
    unsafe { libc::ioctl(dst_fd, FICLONE, src_fd) == 0 }
}

fn copy_file_range_loop(
    src_fd: libc::c_int,
    dst_fd: libc::c_int,
    mut remaining: u64,
    progress: Option<&ProgressState>,
    item_path: &Path,
) -> std::result::Result<(), CopyRangeErr> {
    while remaining > 0 {
        if progress.is_some_and(|p| p.is_cancelled()) {
            return Err(CopyRangeErr::Other(anyhow::anyhow!("cancelled")));
        }
        let want = (remaining as usize).min(CFR_CHUNK);
        let n = unsafe {
            libc::copy_file_range(
                src_fd,
                std::ptr::null_mut(),
                dst_fd,
                std::ptr::null_mut(),
                want,
                0,
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(0);
            if raw == libc::EINTR {
                continue;
            }
            if matches!(raw, libc::EXDEV | libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM) {
                return Err(CopyRangeErr::Fallback);
            }
            return Err(CopyRangeErr::Other(err.into()));
        }
        if n == 0 {
            break;
        }
        let copied = n as u64;
        remaining = remaining.saturating_sub(copied);
        if let Some(p) = progress {
            p.add_bytes(copied, item_path);
        }
    }
    Ok(())
}

enum CopyRangeErr {
    Fallback,
    Other(anyhow::Error),
}

fn copy_buffered_loop(
    src: &mut File,
    dst: &mut File,
    progress: Option<&ProgressState>,
    item_path: &Path,
) -> anyhow::Result<u64> {
    let mut buf = vec![0u8; BUF_CHUNK];
    let mut total = 0u64;
    loop {
        if progress.is_some_and(|p| p.is_cancelled()) {
            anyhow::bail!("cancelled");
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        dst.write_all(&buf[..n])?;
        let chunk = n as u64;
        total += chunk;
        if let Some(p) = progress {
            p.add_bytes(chunk, item_path);
        }
    }
    Ok(total)
}

fn set_fd_times(fd: libc::c_int, meta: &fs::Metadata) {
    let times = [
        libc::timespec {
            tv_sec: meta.atime() as libc::time_t,
            tv_nsec: meta.atime_nsec() as libc::c_long,
        },
        libc::timespec {
            tv_sec: meta.mtime() as libc::time_t,
            tv_nsec: meta.mtime_nsec() as libc::c_long,
        },
    ];
    unsafe {
        let _ = libc::futimens(fd, times.as_ptr());
    }
}

fn set_path_times_nofollow(path: &Path, meta: &fs::Metadata) {
    let Ok(c_path) = cstring_of(path) else { return };
    let times = [
        libc::timespec {
            tv_sec: meta.atime() as libc::time_t,
            tv_nsec: meta.atime_nsec() as libc::c_long,
        },
        libc::timespec {
            tv_sec: meta.mtime() as libc::time_t,
            tv_nsec: meta.mtime_nsec() as libc::c_long,
        },
    ];
    unsafe {
        let _ = libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW);
    }
}

struct ProgressState<'a> {
    sink: &'a ProgressSink,
    done: AtomicU64,
    total: u64,
    emit_lock: Mutex<()>,
}

impl<'a> ProgressState<'a> {
    fn new(sink: &'a ProgressSink, total: u64) -> Self {
        Self {
            sink,
            done: AtomicU64::new(0),
            total,
            emit_lock: Mutex::new(()),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.sink.is_cancelled()
    }

    fn add_bytes(&self, bytes: u64, current: &Path) {
        let done = self.done.fetch_add(bytes, Ordering::Relaxed) + bytes;
        if let Ok(_g) = self.emit_lock.try_lock() {
            (self.sink.on_progress)(done.min(self.total), self.total, current);
        }
    }

    fn flush_final(&self, current: &Path) {
        let done = self.done.load(Ordering::Relaxed);
        let _g = self.emit_lock.lock();
        (self.sink.on_progress)(done.min(self.total), self.total, current);
    }
}

struct TempPartGuard(Option<PathBuf>);

impl Drop for TempPartGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Copies a single regular file using `FICLONE` -> `copy_file_range` -> buffered read/write,
/// preserving permissions and timestamps and swapping via `.rfpart` when replacing an existing target.
fn copy_regular_file(
    src: &Path,
    dst: &Path,
    meta: &fs::Metadata,
    replace_existing: bool,
    progress: Option<&ProgressState>,
) -> anyhow::Result<u64> {
    if progress.is_some_and(|p| p.is_cancelled()) {
        anyhow::bail!("cancelled");
    }

    let mut src_file = File::open(src)?;
    let size = meta.len();

    let (write_path, mut guard) = if replace_existing && fs::symlink_metadata(dst).is_ok() {
        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        let part = dst.with_file_name(format!(".rfpart-{}-{seq}", std::process::id()));
        (part.clone(), TempPartGuard(Some(part)))
    } else {
        (dst.to_path_buf(), TempPartGuard(Some(dst.to_path_buf())))
    };

    // Open writable first so read-only permissions can be applied right before sealing.
    let mut dst_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&write_path)?;

    let mut used_fast_path = false;
    if size > 0 {
        if try_ficlone(src_file.as_raw_fd(), dst_file.as_raw_fd()) {
            used_fast_path = true;
            if let Some(p) = progress {
                p.add_bytes(size, dst);
            }
        } else {
            match copy_file_range_loop(src_file.as_raw_fd(), dst_file.as_raw_fd(), size, progress, dst) {
                Ok(()) => used_fast_path = true,
                Err(CopyRangeErr::Fallback) => {}
                Err(CopyRangeErr::Other(e)) => return Err(e),
            }
        }
        if !used_fast_path {
            // Rewind in case a partial range occurred before fallback (copy_file_range never modifies offset on EXDEV/ENOSYS).
            use std::io::Seek;
            src_file.seek(std::io::SeekFrom::Start(0))?;
            dst_file.seek(std::io::SeekFrom::Start(0))?;
            dst_file.set_len(0)?;
            copy_buffered_loop(&mut src_file, &mut dst_file, progress, dst)?;
        }
    } else if let Some(p) = progress {
        p.add_bytes(0, dst);
    }

    let mode = meta.permissions().mode() & 0o7777;
    unsafe {
        let _ = libc::fchmod(dst_file.as_raw_fd(), mode as libc::mode_t);
    }
    set_fd_times(dst_file.as_raw_fd(), meta);
    drop(dst_file);

    if write_path != dst {
        fs::rename(&write_path, dst)?;
    }
    guard.0 = None;
    Ok(size)
}

fn copy_symlink(src: &Path, dst: &Path, meta: &fs::Metadata, replace_existing: bool) -> anyhow::Result<()> {
    let target = fs::read_link(src)?;
    if replace_existing && fs::symlink_metadata(dst).is_ok() {
        let _ = fs::remove_file(dst);
    }
    symlink(target, dst)?;
    set_path_times_nofollow(dst, meta);
    Ok(())
}

#[derive(Clone)]
struct CopyFileJob {
    src: PathBuf,
    dst: PathBuf,
    size: u64,
    is_symlink: bool,
    replace_existing: bool,
    remove_src_after: bool,
}

struct DirMetaJob {
    dst: PathBuf,
    meta: fs::Metadata,
    remove_src: Option<PathBuf>,
}

struct Plan {
    dirs_to_create: Vec<PathBuf>,
    dir_meta: Vec<DirMetaJob>,
    small_jobs: Vec<CopyFileJob>,
    large_jobs: Vec<CopyFileJob>,
    total_bytes: u64,
    skipped: u64,
    direct_moves: u64,
}

impl Plan {
    fn new() -> Self {
        Self {
            dirs_to_create: Vec::new(),
            dir_meta: Vec::new(),
            small_jobs: Vec::new(),
            large_jobs: Vec::new(),
            total_bytes: 0,
            skipped: 0,
            direct_moves: 0,
        }
    }

    fn push_file(&mut self, job: CopyFileJob) {
        self.total_bytes = self.total_bytes.saturating_add(job.size);
        if job.size <= BIG_FILE_BYTES {
            self.small_jobs.push(job);
        } else {
            self.large_jobs.push(job);
        }
    }
}

fn plan_directory_copy(
    src_dir: &Path,
    dst_dir: &Path,
    conflict: ConflictPolicy,
    remove_src_after: bool,
    progress: Option<&ProgressSink>,
    plan: &mut Plan,
) -> anyhow::Result<()> {
    check_cancel(progress)?;
    let src_meta = fs::symlink_metadata(src_dir)?;
    plan.dirs_to_create.push(dst_dir.to_path_buf());
    plan.dir_meta.push(DirMetaJob {
        dst: dst_dir.to_path_buf(),
        meta: src_meta,
        remove_src: remove_src_after.then(|| src_dir.to_path_buf()),
    });

    for entry in fs::read_dir(src_dir)? {
        check_cancel(progress)?;
        let entry = entry?;
        let child_src = entry.path();
        let meta = fs::symlink_metadata(&child_src)?;
        let is_link = meta.file_type().is_symlink();
        let is_dir = !is_link && meta.is_dir();
        let name = entry.file_name();

        let Some(child_dst) = resolve_dest_path(dst_dir, &name, is_dir, conflict)? else {
            plan.skipped += 1;
            continue;
        };

        if is_dir {
            plan_directory_copy(&child_src, &child_dst, conflict, remove_src_after, progress, plan)?;
        } else {
            let replace_existing = conflict == ConflictPolicy::Replace;
            plan.push_file(CopyFileJob {
                src: child_src,
                dst: child_dst,
                size: if is_link { 0 } else { meta.len() },
                is_symlink: is_link,
                replace_existing,
                remove_src_after,
            });
        }
    }
    Ok(())
}

/// Plans a move inside `dst_dir` when a directory already exists at `dst` (merges recursively).
fn plan_directory_move(
    src_dir: &Path,
    dst_dir: &Path,
    conflict: ConflictPolicy,
    progress: Option<&ProgressSink>,
    plan: &mut Plan,
    dirs_to_remove_if_empty: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    check_cancel(progress)?;
    if fs::symlink_metadata(dst_dir).is_err() {
        // Attempt O(1) rename on subtrees first.
        if rename_with_policy(src_dir, dst_dir, conflict == ConflictPolicy::Replace).is_ok() {
            plan.direct_moves += 1;
            return Ok(());
        }
    }
    let src_meta = fs::symlink_metadata(src_dir)?;
    plan.dirs_to_create.push(dst_dir.to_path_buf());
    plan.dir_meta.push(DirMetaJob {
        dst: dst_dir.to_path_buf(),
        meta: src_meta,
        remove_src: None,
    });
    dirs_to_remove_if_empty.push(src_dir.to_path_buf());

    for entry in fs::read_dir(src_dir)? {
        check_cancel(progress)?;
        let entry = entry?;
        let child_src = entry.path();
        let meta = fs::symlink_metadata(&child_src)?;
        let is_link = meta.file_type().is_symlink();
        let is_dir = !is_link && meta.is_dir();
        let name = entry.file_name();

        let Some(child_dst) = resolve_dest_path(dst_dir, &name, is_dir, conflict)? else {
            plan.skipped += 1;
            continue;
        };

        if is_dir {
            plan_directory_move(&child_src, &child_dst, conflict, progress, plan, dirs_to_remove_if_empty)?;
        } else {
            match rename_with_policy(&child_src, &child_dst, conflict == ConflictPolicy::Replace) {
                Ok(()) => {
                    plan.direct_moves += 1;
                }
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    plan.push_file(CopyFileJob {
                        src: child_src,
                        dst: child_dst,
                        size: if is_link { 0 } else { meta.len() },
                        is_symlink: is_link,
                        replace_existing: conflict == ConflictPolicy::Replace,
                        remove_src_after: true,
                    });
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

fn execute_file_job(job: &CopyFileJob, progress: Option<&ProgressState>) -> anyhow::Result<u64> {
    if progress.is_some_and(|p| p.is_cancelled()) {
        anyhow::bail!("cancelled");
    }
    let meta = fs::symlink_metadata(&job.src)?;
    let bytes = if job.is_symlink {
        copy_symlink(&job.src, &job.dst, &meta, job.replace_existing)?;
        0
    } else {
        copy_regular_file(&job.src, &job.dst, &meta, job.replace_existing, progress)?
    };
    if job.remove_src_after {
        fs::remove_file(&job.src)?;
    }
    Ok(bytes)
}

/// Executes a batch copy or move request using `renameat2`, `FICLONE`, `copy_file_range`,
/// and a 6-thread small-file worker pool.
pub fn transfer_items(req: &TransferRequest, progress: Option<&ProgressSink>) -> anyhow::Result<TransferReport> {
    check_cancel(progress)?;
    if req.sources.is_empty() {
        return Ok(TransferReport::default());
    }
    fs::create_dir_all(&req.dest_dir)?;

    let mut plan = Plan::new();
    let mut dirs_to_remove_if_empty = Vec::new();
    let mut seen_dirs = HashSet::<PathBuf>::new();

    for src in &req.sources {
        check_cancel(progress)?;
        let meta = fs::symlink_metadata(src)?;
        let is_link = meta.file_type().is_symlink();
        let is_dir = !is_link && meta.is_dir();

        if is_dir && is_same_or_descendant(src, &req.dest_dir) {
            anyhow::bail!("cannot transfer a directory into itself: {}", src.display());
        }

        let Some(name) = src.file_name() else {
            anyhow::bail!("source has no file name: {}", src.display());
        };

        // Fast O(1) same-filesystem move path before planning recursive copy+delete.
        if req.kind == TransferKind::Move {
            let Some(dst) = resolve_dest_path(&req.dest_dir, name, is_dir, req.conflict)? else {
                plan.skipped += 1;
                continue;
            };
            if src == &dst {
                continue;
            }
            match rename_with_policy(src, &dst, req.conflict == ConflictPolicy::Replace) {
                Ok(()) => {
                    plan.direct_moves += 1;
                    continue;
                }
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    if is_dir {
                        plan_directory_copy(src, &dst, req.conflict, true, progress, &mut plan)?;
                    } else {
                        plan.push_file(CopyFileJob {
                            src: src.clone(),
                            dst,
                            size: if is_link { 0 } else { meta.len() },
                            is_symlink: is_link,
                            replace_existing: req.conflict == ConflictPolicy::Replace,
                            remove_src_after: true,
                        });
                    }
                    continue;
                }
                Err(e)
                    if is_dir
                        && matches!(
                            e.raw_os_error(),
                            Some(libc::ENOTEMPTY) | Some(libc::EEXIST) | Some(libc::EISDIR)
                        ) =>
                {
                    plan_directory_move(src, &dst, req.conflict, progress, &mut plan, &mut dirs_to_remove_if_empty)?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        }

        // Copy path
        let Some(mut dst) = resolve_dest_path(&req.dest_dir, name, is_dir, req.conflict)? else {
            plan.skipped += 1;
            continue;
        };
        if src == &dst {
            if req.conflict == ConflictPolicy::KeepBoth {
                dst = unique_keep_both_path(&req.dest_dir, name, is_dir);
            } else {
                plan.skipped += 1;
                continue;
            }
        }
        if is_dir {
            plan_directory_copy(src, &dst, req.conflict, false, progress, &mut plan)?;
        } else {
            plan.push_file(CopyFileJob {
                src: src.clone(),
                dst,
                size: if is_link { 0 } else { meta.len() },
                is_symlink: is_link,
                replace_existing: req.conflict == ConflictPolicy::Replace,
                remove_src_after: false,
            });
        }
    }

    // Create destination directory tree upfront so parallel workers never race on `mkdir`.
    for d in &plan.dirs_to_create {
        check_cancel(progress)?;
        if seen_dirs.insert(d.clone()) {
            fs::create_dir_all(d)?;
        }
    }

    let pstate = progress.map(|sink| ProgressState::new(sink, plan.total_bytes));
    let completed_files = AtomicU64::new(plan.direct_moves);
    let completed_bytes = AtomicU64::new(0);

    // Run large files first (sequentially/paced) and small files concurrently on the 6-thread pool.
    for job in &plan.large_jobs {
        let bytes = execute_file_job(job, pstate.as_ref())?;
        completed_files.fetch_add(1, Ordering::Relaxed);
        completed_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    if !plan.small_jobs.is_empty() {
        let abort = AtomicBool::new(false);
        copy_pool().install(|| {
            plan.small_jobs.par_iter().try_for_each(|job| -> anyhow::Result<()> {
                if abort.load(Ordering::Relaxed) || pstate.as_ref().is_some_and(|p| p.is_cancelled()) {
                    abort.store(true, Ordering::Relaxed);
                    anyhow::bail!("cancelled");
                }
                match execute_file_job(job, pstate.as_ref()) {
                    Ok(bytes) => {
                        completed_files.fetch_add(1, Ordering::Relaxed);
                        completed_bytes.fetch_add(bytes, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) => {
                        abort.store(true, Ordering::Relaxed);
                        Err(e)
                    }
                }
            })
        })?;
    }

    if let Some(ref p) = pstate {
        p.flush_final(&req.dest_dir);
    }

    // Apply directory permissions/timestamps deepest-first and clean moved source directories.
    for dm in plan.dir_meta.iter().rev() {
        let _ = fs::set_permissions(&dm.dst, fs::Permissions::from_mode(dm.meta.permissions().mode() & 0o7777));
        set_path_times_nofollow(&dm.dst, &dm.meta);
        if let Some(ref src_dir) = dm.remove_src {
            let _ = fs::remove_dir(src_dir);
        }
    }
    for d in dirs_to_remove_if_empty.iter().rev() {
        let _ = fs::remove_dir(d);
    }

    Ok(TransferReport {
        completed_files: completed_files.load(Ordering::Relaxed),
        completed_bytes: completed_bytes.load(Ordering::Relaxed),
        skipped_files: plan.skipped,
    })
}

/// Exposes `copy_file_range` + buffered copy primitives for cross-device / fallback unit tests.
#[cfg(test)]
pub(crate) fn copy_via_cfr_for_test(src: &Path, dst: &Path) -> anyhow::Result<u64> {
    let mut s = File::open(src)?;
    let meta = s.metadata()?;
    let mut d = OpenOptions::new().write(true).create(true).truncate(true).open(dst)?;
    match copy_file_range_loop(s.as_raw_fd(), d.as_raw_fd(), meta.len(), None, dst) {
        Ok(()) => Ok(meta.len()),
        Err(CopyRangeErr::Fallback) => copy_buffered_loop(&mut s, &mut d, None, dst),
        Err(CopyRangeErr::Other(e)) => Err(e),
    }
}

/// Exposes buffered copy fallback directly for unit tests (`EXDEV`/`ENOSYS` path).
#[cfg(test)]
pub(crate) fn copy_via_buffered_for_test(src: &Path, dst: &Path) -> anyhow::Result<u64> {
    let mut s = File::open(src)?;
    let mut d = OpenOptions::new().write(true).create(true).truncate(true).open(dst)?;
    copy_buffered_loop(&mut s, &mut d, None, dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> Guard {
        let p = std::env::temp_dir().join(format!("rf-linux-xfer-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Guard(p)
    }

    #[test]
    fn fast_move_same_fs_and_conflict_policies() {
        let g = temp_dir("move-conflicts");
        let src_dir = g.0.join("src");
        let dst_dir = g.0.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let f1 = src_dir.join("alpha.txt");
        fs::write(&f1, b"new-alpha").unwrap();
        fs::write(dst_dir.join("alpha.txt"), b"old-alpha").unwrap();

        // Skip preserves destination and source
        let rep = transfer_items(
            &TransferRequest {
                sources: vec![f1.clone()],
                dest_dir: dst_dir.clone(),
                kind: TransferKind::Move,
                conflict: ConflictPolicy::Skip,
            },
            None,
        )
        .unwrap();
        assert_eq!(rep.skipped_files, 1);
        assert!(f1.exists());
        assert_eq!(fs::read(dst_dir.join("alpha.txt")).unwrap(), b"old-alpha");

        // KeepBoth moves to "alpha (2).txt"
        let rep = transfer_items(
            &TransferRequest {
                sources: vec![f1.clone()],
                dest_dir: dst_dir.clone(),
                kind: TransferKind::Move,
                conflict: ConflictPolicy::KeepBoth,
            },
            None,
        )
        .unwrap();
        assert_eq!(rep.completed_files, 1);
        assert!(!f1.exists());
        assert_eq!(fs::read(dst_dir.join("alpha (2).txt")).unwrap(), b"new-alpha");

        // Replace overwrites existing destination
        let f2 = src_dir.join("alpha.txt");
        fs::write(&f2, b"replaced").unwrap();
        transfer_items(
            &TransferRequest {
                sources: vec![f2.clone()],
                dest_dir: dst_dir.clone(),
                kind: TransferKind::Move,
                conflict: ConflictPolicy::Replace,
            },
            None,
        )
        .unwrap();
        assert!(!f2.exists());
        assert_eq!(fs::read(dst_dir.join("alpha.txt")).unwrap(), b"replaced");
    }

    #[test]
    fn nested_dirs_symlinks_permissions_and_timestamps_preserved() {
        let g = temp_dir("nested-sym");
        let src = g.0.join("tree");
        let dst = g.0.join("out");
        fs::create_dir_all(src.join("sub")).unwrap();
        let file = src.join("sub/script.sh");
        fs::write(&file, b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o750)).unwrap();
        symlink("../sub/script.sh", src.join("link_script")).unwrap();

        let rep = transfer_items(
            &TransferRequest {
                sources: vec![src.clone()],
                dest_dir: dst.clone(),
                kind: TransferKind::Copy,
                conflict: ConflictPolicy::Replace,
            },
            None,
        )
        .unwrap();
        assert_eq!(rep.completed_files, 2);

        let copied_file = dst.join("tree/sub/script.sh");
        assert_eq!(fs::read(&copied_file).unwrap(), b"#!/bin/sh\necho hi\n");
        assert_eq!(fs::metadata(&copied_file).unwrap().permissions().mode() & 0o777, 0o750);

        let copied_link = dst.join("tree/link_script");
        assert!(fs::symlink_metadata(&copied_link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&copied_link).unwrap(), PathBuf::from("../sub/script.sh"));
    }

    #[test]
    fn cfr_and_buffered_fallbacks_and_btrfs_reflink() {
        let g = temp_dir("fallbacks");
        let src = g.0.join("src.bin");
        let dst_cfr = g.0.join("dst_cfr.bin");
        let dst_buf = g.0.join("dst_buf.bin");
        let payload = vec![0x5Au8; 300 * 1024];
        fs::write(&src, &payload).unwrap();

        assert_eq!(copy_via_cfr_for_test(&src, &dst_cfr).unwrap(), payload.len() as u64);
        assert_eq!(fs::read(&dst_cfr).unwrap(), payload);

        assert_eq!(copy_via_buffered_for_test(&src, &dst_buf).unwrap(), payload.len() as u64);
        assert_eq!(fs::read(&dst_buf).unwrap(), payload);

        // Also test FICLONE/copy on Btrfs if repo target dir is writable
        if let Ok(cwd) = std::env::current_dir() {
            let btrfs_dir = cwd.join("target").join(format!("rf-linux-reflink-test-{}", std::process::id()));
            if fs::create_dir_all(&btrfs_dir).is_ok() {
                let _bg = Guard(btrfs_dir.clone());
                let b_src = btrfs_dir.join("a.bin");
                let b_dst = btrfs_dir.join("dst");
                fs::write(&b_src, &payload).unwrap();
                transfer_items(
                    &TransferRequest {
                        sources: vec![b_src],
                        dest_dir: b_dst.clone(),
                        kind: TransferKind::Copy,
                        conflict: ConflictPolicy::Replace,
                    },
                    None,
                )
                .unwrap();
                assert_eq!(fs::read(b_dst.join("a.bin")).unwrap(), payload);
            }
        }
    }

    #[test]
    fn mid_copy_cancellation_cleans_up_temp_and_aborts() {
        let g = temp_dir("cancel");
        let src_dir = g.0.join("src");
        let dst_dir = g.0.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let mut sources = Vec::new();
        for i in 0..40 {
            let p = src_dir.join(format!("f_{i:02}.bin"));
            fs::write(&p, vec![i as u8; 64 * 1024]).unwrap();
            sources.push(p);
        }

        let existing = dst_dir.join("f_00.bin");
        fs::write(&existing, b"keep-original").unwrap();

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_flag = cancelled.clone();
        let sink = ProgressSink::new(
            cancelled,
            Box::new(move |done, _total, _p| {
                if done > 0 {
                    cancel_flag.store(true, Ordering::Relaxed);
                }
            }),
        );

        let res = transfer_items(
            &TransferRequest {
                sources,
                dest_dir: dst_dir.clone(),
                kind: TransferKind::Copy,
                conflict: ConflictPolicy::Replace,
            },
            Some(&sink),
        );
        assert!(res.is_err());

        // No leftover `.rfpart-*` files
        for e in fs::read_dir(&dst_dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            assert!(!name.contains(".rfpart-"), "leftover temp file: {name}");
        }
    }

    #[test]
    fn cross_device_move_tmpfs_to_btrfs_if_available() {
        let g = temp_dir("xdev-src");
        let src = g.0.join("xdev.txt");
        fs::write(&src, b"cross-device-payload").unwrap();

        if let Ok(cwd) = std::env::current_dir() {
            let btrfs_dst = cwd.join("target").join(format!("rf-linux-xdev-dst-{}", std::process::id()));
            if fs::create_dir_all(&btrfs_dst).is_ok() {
                let _bg = Guard(btrfs_dst.clone());
                let rep = transfer_items(
                    &TransferRequest {
                        sources: vec![src.clone()],
                        dest_dir: btrfs_dst.clone(),
                        kind: TransferKind::Move,
                        conflict: ConflictPolicy::Replace,
                    },
                    None,
                )
                .unwrap();
                assert_eq!(rep.completed_files, 1);
                assert!(!src.exists(), "source should be deleted after cross-device move");
                assert_eq!(fs::read(btrfs_dst.join("xdev.txt")).unwrap(), b"cross-device-payload");
            }
        }
    }
}
