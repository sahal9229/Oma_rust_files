//! Linux filesystem engine (`PlatformFs` implementation).
//!
//! Uses Linux-native `getdents64` with 512 KiB buffers + `openat`/`statx` (`AT_SYMLINK_NOFOLLOW`
//! and `AT_STATX_DONT_SYNC`) passing the NUL-terminated `d_name` directly from the `getdents64`
//! buffer without intermediate copies. A dedicated 2-thread `statx` pool avoids VFS dentry/inode
//! lock contention on single directories while overlapping `getdents64` reads with `statx`.

use std::ffi::CStr;
use std::fs;
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rf_core::{Entry, EntryKind, attrs};
use rf_platform::{
    DriveInfo, DriveKind, FolderSizeInfo, ListError, PlatformFs, ProgressSink, TransferReport, TransferRequest,
};

use crate::LinuxPlatform;

/// 512 KiB `getdents64` read buffer: drains ~16k entries per syscall.
const GETDENTS_BUF_SIZE: usize = 512 * 1024;

/// Header offsets in `struct linux_dirent64`.
const DIRENT_RECLEN_OFF: usize = 16;
const DIRENT_TYPE_OFF: usize = 18;
const DIRENT_NAME_OFF: usize = 19;

/// Dedicated 3-thread pool (1 `getdents64` reader + 2 `statx` workers) so `statx` always gets
/// two parallel lanes without multi-core VFS dentry/inode lock contention on a single directory.
fn statx_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .thread_name(|i| format!("rf-linux-statx-{i}"))
            .build()
            .expect("build rf-linux statx thread pool")
    })
}

fn map_errno(errno: i32) -> ListError {
    match errno {
        libc::ENOENT | libc::ENOTDIR => ListError::NotFound,
        libc::EACCES | libc::EPERM => ListError::AccessDenied,
        libc::EINVAL | libc::ENAMETOOLONG => ListError::InvalidName,
        libc::ENODEV | libc::ENXIO => ListError::NotReady,
        libc::ENETUNREACH | libc::EHOSTUNREACH | libc::ETIMEDOUT => ListError::NetworkPath,
        _ => ListError::Os(std::io::Error::from_raw_os_error(errno).to_string()),
    }
}

fn map_io_err(err: std::io::Error) -> ListError {
    err.raw_os_error()
        .map(map_errno)
        .unwrap_or_else(|| match err.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => ListError::NotFound,
            ErrorKind::PermissionDenied => ListError::AccessDenied,
            ErrorKind::InvalidInput => ListError::InvalidName,
            _ => ListError::Os(err.to_string()),
        })
}

/// Opens `path` as an `O_RDONLY | O_DIRECTORY | O_CLOEXEC` file descriptor without allocating on short paths.
fn open_dir_fd(path: &Path) -> Result<OwnedFd, ListError> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.contains(&0) {
        return Err(ListError::InvalidName);
    }
    let mut stack = [0u8; 512];
    let fd = if bytes.len() < stack.len() {
        stack[..bytes.len()].copy_from_slice(bytes);
        stack[bytes.len()] = 0;
        unsafe { libc::open(stack.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }
    } else {
        let mut heap = Vec::with_capacity(bytes.len() + 1);
        heap.extend_from_slice(bytes);
        heap.push(0);
        unsafe { libc::open(heap.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }
    };
    if fd < 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        return Err(map_errno(errno));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[inline]
fn statx_cstr(dir_fd: libc::c_int, c_name: *const libc::c_char, follow_links: bool) -> Option<libc::statx> {
    let flags = libc::AT_STATX_DONT_SYNC | if follow_links { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    let mask = libc::STATX_BASIC_STATS | libc::STATX_BTIME;
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statx(dir_fd, c_name, flags, mask, &mut stx) };
    if rc == 0 { Some(stx) } else { None }
}

/// Calls `statx` relative to `dir_fd` for a non-NUL-terminated byte slice.
#[inline]
fn statx_at(dir_fd: libc::c_int, name: &[u8], follow_links: bool) -> Option<libc::statx> {
    if name.is_empty() || name.contains(&0) {
        return None;
    }
    let mut stack = [0u8; 256];
    if name.len() < stack.len() {
        stack[..name.len()].copy_from_slice(name);
        stack[name.len()] = 0;
        statx_cstr(dir_fd, stack.as_ptr() as *const libc::c_char, follow_links)
    } else {
        let mut heap = Vec::with_capacity(name.len() + 1);
        heap.extend_from_slice(name);
        heap.push(0);
        statx_cstr(dir_fd, heap.as_ptr() as *const libc::c_char, follow_links)
    }
}

#[inline]
fn statx_ts_ms(ts: libc::statx_timestamp) -> i64 {
    ts.tv_sec.saturating_mul(1000).saturating_add(ts.tv_nsec as i64 / 1_000_000)
}

#[inline]
fn build_entry_from_cstr(dir_fd: libc::c_int, name_with_nul: &[u8], d_type: u8) -> Option<Entry> {
    let c_ptr = name_with_nul.as_ptr() as *const libc::c_char;
    let lstat = statx_cstr(dir_fd, c_ptr, false)?;
    let is_link = d_type == libc::DT_LNK || (lstat.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFLNK;
    let stx = if is_link {
        statx_cstr(dir_fd, c_ptr, true).unwrap_or(lstat)
    } else {
        lstat
    };

    let mode = stx.stx_mode as libc::mode_t;
    let is_dir = (mode & libc::S_IFMT) == libc::S_IFDIR;
    let kind = if is_dir { EntryKind::Dir } else { EntryKind::File };
    let size = if is_dir { 0 } else { stx.stx_size };

    let name_bytes = &name_with_nul[..name_with_nul.len() - 1];
    let mut attr_bits = if is_dir { attrs::DIRECTORY } else { 0 };
    if name_bytes.starts_with(b".") {
        attr_bits |= attrs::HIDDEN;
    }
    if is_link {
        attr_bits |= attrs::REPARSE_POINT;
    }
    if (mode & 0o222) == 0 {
        attr_bits |= attrs::READONLY;
    }

    let modified_ms = if (stx.stx_mask & libc::STATX_MTIME) != 0 {
        statx_ts_ms(stx.stx_mtime)
    } else {
        0
    };
    let created_ms = if (stx.stx_mask & libc::STATX_BTIME) != 0 {
        statx_ts_ms(stx.stx_btime)
    } else {
        0
    };

    let mut entry = match std::str::from_utf8(name_bytes) {
        Ok(s) => Entry::new(s, kind, size, modified_ms, created_ms, attr_bits),
        Err(_) => {
            let owned = String::from_utf8_lossy(name_bytes);
            Entry::new(&owned, kind, size, modified_ms, created_ms, attr_bits)
        }
    };
    entry.link = is_link;
    Some(entry)
}

#[derive(Clone, Copy)]
struct BufDirent {
    /// Byte offset inside the `getdents64` buffer where `d_name` starts.
    name_off: u32,
    /// Length including trailing NUL byte (`name_len + 1`).
    name_zlen: u16,
    d_type: u8,
}

/// Reads one `getdents64` buffer and records offsets to NUL-terminated names in place (zero copy).
fn read_dirents_buf(dir_fd: libc::c_int, buf: &mut [u8], out: &mut Vec<BufDirent>) -> Result<bool, ListError> {
    out.clear();
    let n = unsafe { libc::syscall(libc::SYS_getdents64, dir_fd, buf.as_mut_ptr(), buf.len()) };
    if n < 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        return Err(map_errno(errno));
    }
    if n == 0 {
        return Ok(false);
    }
    let total = n as usize;
    let mut pos = 0usize;
    while pos + DIRENT_NAME_OFF < total {
        let reclen = u16::from_ne_bytes([buf[pos + DIRENT_RECLEN_OFF], buf[pos + DIRENT_RECLEN_OFF + 1]]) as usize;
        if reclen <= DIRENT_NAME_OFF || pos + reclen > total {
            break;
        }
        let d_type = buf[pos + DIRENT_TYPE_OFF];
        let name_slice = &buf[pos + DIRENT_NAME_OFF..pos + reclen];
        if let Some(nul_rel) = name_slice.iter().position(|&b| b == 0) {
            let name = &name_slice[..nul_rel];
            if name != b"." && name != b".." && !name.is_empty() {
                out.push(BufDirent {
                    name_off: (pos + DIRENT_NAME_OFF) as u32,
                    name_zlen: (nul_rel + 1).min(u16::MAX as usize) as u16,
                    d_type,
                });
            }
        }
        pos += reclen;
    }
    Ok(true)
}

fn process_buf_entries(raw_fd: libc::c_int, buf: &[u8], dirents: &[BufDirent]) -> Vec<Entry> {
    if dirents.is_empty() {
        return Vec::new();
    }
    if dirents.len() < 512 {
        let mut out = Vec::with_capacity(dirents.len());
        for d in dirents {
            let start = d.name_off as usize;
            let end = start + d.name_zlen as usize;
            if let Some(e) = build_entry_from_cstr(raw_fd, &buf[start..end], d.d_type) {
                out.push(e);
            }
        }
        return out;
    }
    let half = dirents.len() / 2;
    let (left, right) = dirents.split_at(half);
    let (mut a, b) = statx_pool().join(
        || {
            let mut out = Vec::with_capacity(left.len());
            for d in left {
                let start = d.name_off as usize;
                let end = start + d.name_zlen as usize;
                if let Some(e) = build_entry_from_cstr(raw_fd, &buf[start..end], d.d_type) {
                    out.push(e);
                }
            }
            out
        },
        || {
            let mut out = Vec::with_capacity(right.len());
            for d in right {
                let start = d.name_off as usize;
                let end = start + d.name_zlen as usize;
                if let Some(e) = build_entry_from_cstr(raw_fd, &buf[start..end], d.d_type) {
                    out.push(e);
                }
            }
            out
        },
    );
    a.extend(b);
    a
}

fn emit_batches(
    entries: Vec<Entry>,
    batch_size: usize,
    cancelled: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> Result<(), ListError> {
    if entries.is_empty() {
        return Ok(());
    }
    let emit_size = batch_size.max(1);
    if entries.len() <= emit_size {
        on_batch(entries);
    } else {
        let mut iter = entries.into_iter();
        loop {
            if cancelled() {
                return Err(ListError::Cancelled);
            }
            let chunk: Vec<Entry> = iter.by_ref().take(emit_size).collect();
            if chunk.is_empty() {
                break;
            }
            on_batch(chunk);
        }
    }
    Ok(())
}

fn classify_mount(fs_type: &str, mount_point: &Path) -> DriveKind {
    match fs_type {
        "tmpfs" | "ramfs" => DriveKind::RamDisk,
        "nfs" | "nfs4" | "cifs" | "smb3" | "sshfs" | "fuse.sshfs" | "9p" => DriveKind::Network,
        "iso9660" | "udf" => DriveKind::Optical,
        _ => {
            let s = mount_point.to_string_lossy();
            if s.starts_with("/run/media/") || s.starts_with("/media/") || s.starts_with("/mnt/") {
                DriveKind::Removable
            } else {
                DriveKind::Fixed
            }
        }
    }
}

impl PlatformFs for LinuxPlatform {
    fn list_dir(
        &self,
        dir: &Path,
        batch_size: usize,
        cancelled: &dyn Fn() -> bool,
        on_batch: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), ListError> {
        let dir_fd = open_dir_fd(dir)?;
        let raw_fd = dir_fd.as_raw_fd();
        let mut cur_buf = vec![0u8; GETDENTS_BUF_SIZE];
        let mut cur_dirents = Vec::with_capacity(16_384);

        if cancelled() {
            return Err(ListError::Cancelled);
        }
        if !read_dirents_buf(raw_fd, &mut cur_buf, &mut cur_dirents)? {
            return Ok(());
        }

        let mut next_buf = vec![0u8; GETDENTS_BUF_SIZE];
        let mut next_dirents = Vec::with_capacity(16_384);

        // Pipeline: read the next `getdents64` buffer on this thread while the 2-thread statx pool
        // processes the current buffer, overlapping directory enumeration with metadata fetches.
        loop {
            if cancelled() {
                return Err(ListError::Cancelled);
            }
            let (entries, next_res) = statx_pool().join(
                || process_buf_entries(raw_fd, &cur_buf, &cur_dirents),
                || read_dirents_buf(raw_fd, &mut next_buf, &mut next_dirents),
            );
            emit_batches(entries, batch_size, cancelled, on_batch)?;
            if !next_res? {
                break;
            }
            std::mem::swap(&mut cur_buf, &mut next_buf);
            std::mem::swap(&mut cur_dirents, &mut next_dirents);
        }
        Ok(())
    }

    fn stat_entry(&self, path: &Path) -> Result<Entry, ListError> {
        let bytes = path.as_os_str().as_bytes();
        if bytes.contains(&0) {
            return Err(ListError::InvalidName);
        }
        let mut c_path = Vec::with_capacity(bytes.len() + 1);
        c_path.extend_from_slice(bytes);
        c_path.push(0);
        let cstr = CStr::from_bytes_with_nul(&c_path).map_err(|_| ListError::InvalidName)?;

        let mut lstat: libc::statx = unsafe { std::mem::zeroed() };
        let mask = libc::STATX_BASIC_STATS | libc::STATX_BTIME;
        let rc = unsafe {
            libc::statx(
                libc::AT_FDCWD,
                cstr.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_DONT_SYNC,
                mask,
                &mut lstat,
            )
        };
        if rc != 0 {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            return Err(map_errno(errno));
        }

        let is_link = (lstat.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFLNK;
        let stx = if is_link {
            let mut target: libc::statx = unsafe { std::mem::zeroed() };
            let rc2 = unsafe { libc::statx(libc::AT_FDCWD, cstr.as_ptr(), libc::AT_STATX_DONT_SYNC, mask, &mut target) };
            if rc2 == 0 { target } else { lstat }
        } else {
            lstat
        };

        let mode = stx.stx_mode as libc::mode_t;
        let is_dir = (mode & libc::S_IFMT) == libc::S_IFDIR;
        let kind = if is_dir { EntryKind::Dir } else { EntryKind::File };
        let size = if is_dir { 0 } else { stx.stx_size };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());

        let mut attr_bits = if is_dir { attrs::DIRECTORY } else { 0 };
        if name.starts_with('.') {
            attr_bits |= attrs::HIDDEN;
        }
        if is_link {
            attr_bits |= attrs::REPARSE_POINT;
        }
        if (mode & 0o222) == 0 {
            attr_bits |= attrs::READONLY;
        }

        let modified_ms = if (stx.stx_mask & libc::STATX_MTIME) != 0 {
            statx_ts_ms(stx.stx_mtime)
        } else {
            0
        };
        let created_ms = if (stx.stx_mask & libc::STATX_BTIME) != 0 {
            statx_ts_ms(stx.stx_btime)
        } else {
            0
        };

        let mut entry = Entry::new(&name, kind, size, modified_ms, created_ms, attr_bits);
        entry.link = is_link;
        Ok(entry)
    }

    fn has_subfolder(&self, dir: &Path) -> bool {
        let Ok(dir_fd) = open_dir_fd(dir) else { return false };
        let raw_fd = dir_fd.as_raw_fd();
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = unsafe { libc::syscall(libc::SYS_getdents64, raw_fd, buf.as_mut_ptr(), buf.len()) };
            if n <= 0 {
                return false;
            }
            let total = n as usize;
            let mut pos = 0usize;
            while pos + DIRENT_NAME_OFF < total {
                let reclen = u16::from_ne_bytes([buf[pos + DIRENT_RECLEN_OFF], buf[pos + DIRENT_RECLEN_OFF + 1]]) as usize;
                if reclen <= DIRENT_NAME_OFF || pos + reclen > total {
                    break;
                }
                let d_type = buf[pos + DIRENT_TYPE_OFF];
                let name_slice = &buf[pos + DIRENT_NAME_OFF..pos + reclen];
                let nul_rel = name_slice.iter().position(|&b| b == 0).unwrap_or(name_slice.len());
                let name = &name_slice[..nul_rel];
                if name != b"." && name != b".." && !name.is_empty() {
                    if d_type == libc::DT_DIR {
                        return true;
                    }
                    if d_type == libc::DT_UNKNOWN
                        && let Some(stx) = statx_at(raw_fd, name, false)
                        && (stx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR
                    {
                        return true;
                    }
                }
                pos += reclen;
            }
        }
    }

    fn list_drives(&self) -> Vec<DriveInfo> {
        let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
            let (total, free) = statvfs_bytes(Path::new("/"));
            return vec![DriveInfo {
                root: PathBuf::from("/"),
                label: "System".into(),
                kind: DriveKind::Fixed,
                total,
                free,
                fs: String::new(),
                external: false,
                no_media: false,
            }];
        };
        let mut out = Vec::new();
        let mut seen_roots = std::collections::HashSet::new();
        for line in mounts.lines() {
            let mut parts = line.split_whitespace();
            let (Some(dev), Some(mnt), Some(fstype)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if !dev.starts_with('/') && !matches!(fstype, "nfs" | "nfs4" | "cifs" | "smb3" | "fuse.sshfs") {
                continue;
            }
            if matches!(fstype, "squashfs" | "overlay" | "devtmpfs") {
                continue;
            }
            let decoded = mnt.replace("\\040", " ");
            // Hide internal OS maintenance/subvolume mounts while keeping /, /home, removable media, and user mounts.
            if matches!(decoded.as_str(), "/boot" | "/boot/efi" | "/var/log" | "/.snapshots")
                || decoded.starts_with("/var/cache/")
                || decoded.starts_with("/snap/")
            {
                continue;
            }
            let root = PathBuf::from(&decoded);
            if !seen_roots.insert(root.clone()) {
                continue;
            }
            let kind = classify_mount(fstype, &root);
            let label = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "System".into());
            let (total, free) = statvfs_bytes(&root);
            out.push(DriveInfo {
                root,
                label,
                kind,
                total,
                free,
                fs: fstype.to_string(),
                external: kind == DriveKind::Removable,
                no_media: false,
            });
        }
        out
    }

    fn transfer_items(&self, req: &TransferRequest, progress: Option<&ProgressSink>) -> anyhow::Result<TransferReport> {
        crate::transfer::transfer_items(req, progress)
    }

    fn delete_permanent(&self, paths: &[PathBuf], progress: Option<&ProgressSink>) -> anyhow::Result<()> {
        for p in paths {
            if progress.is_some_and(ProgressSink::is_cancelled) {
                anyhow::bail!("cancelled");
            }
            let meta = fs::symlink_metadata(p).map_err(|e| anyhow::anyhow!(map_io_err(e)))?;
            if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::remove_dir_all(p)?;
            } else {
                fs::remove_file(p)?;
            }
        }
        Ok(())
    }

    fn folder_size(&self, dir: &Path, cancelled: &dyn Fn() -> bool) -> anyhow::Result<FolderSizeInfo> {
        let mut info = FolderSizeInfo::default();
        let mut stack = vec![dir.to_path_buf()];
        let mut buf = vec![0u8; 64 * 1024];
        let mut dirents = Vec::with_capacity(256);

        while let Some(cur) = stack.pop() {
            if cancelled() {
                anyhow::bail!("cancelled");
            }
            let Ok(dir_fd) = open_dir_fd(&cur) else { continue };
            let raw_fd = dir_fd.as_raw_fd();
            loop {
                if cancelled() {
                    anyhow::bail!("cancelled");
                }
                if !read_dirents_buf(raw_fd, &mut buf, &mut dirents).map_err(|e| anyhow::anyhow!(e))? {
                    break;
                }
                for d in &dirents {
                    let start = d.name_off as usize;
                    let end = start + d.name_zlen as usize;
                    let Some(stx) = statx_cstr(raw_fd, buf[start..end].as_ptr() as *const libc::c_char, false) else {
                        continue;
                    };
                    let fmt = stx.stx_mode as libc::mode_t & libc::S_IFMT;
                    if fmt == libc::S_IFLNK {
                        continue;
                    }
                    if fmt == libc::S_IFDIR {
                        info.dirs += 1;
                        let name_bytes = &buf[start..end - 1];
                        stack.push(cur.join(std::ffi::OsStr::from_bytes(name_bytes)));
                    } else {
                        info.files += 1;
                        info.bytes += stx.stx_size;
                        info.allocated = Some(info.allocated.unwrap_or(0) + stx.stx_blocks * 512);
                    }
                }
            }
        }
        Ok(info)
    }
}

fn statvfs_bytes(path: &Path) -> (u64, u64) {
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return (0, 0);
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return (0, 0);
    }
    let frsize = if stat.f_frsize > 0 { stat.f_frsize } else { stat.f_bsize };
    let total = (stat.f_blocks as u64).saturating_mul(frsize as u64);
    let free = (stat.f_bavail as u64).saturating_mul(frsize as u64);
    (total, free)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn list_drives_reports_root_capacity_and_filters_os_submounts() {
        let drives = LinuxPlatform.list_drives();
        let root = drives.iter().find(|d| d.root == Path::new("/")).expect("root mount must be present");
        assert!(root.total > 0, "root capacity should be queried via statvfs");
        assert!(drives.iter().all(|d| d.root != Path::new("/var/log") && d.root != Path::new("/var/cache/pacman/pkg")));
    }

    #[test]
    fn lists_and_stats_temp_directory() {
        let base = std::env::temp_dir().join(format!("rf-linux-fs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("hello.txt"), b"rustyfiles").unwrap();

        let mut entries = Vec::new();
        LinuxPlatform
            .list_dir(&base, 16, &|| false, &mut |batch| entries.extend(batch))
            .unwrap();
        assert_eq!(entries.len(), 2);
        assert!(LinuxPlatform.has_subfolder(&base));

        let st = LinuxPlatform.stat_entry(&base.join("hello.txt")).unwrap();
        assert_eq!(&*st.name, "hello.txt");
        assert_eq!(&*st.ext, "txt");
        assert_eq!(st.size, 10);

        let sz = LinuxPlatform.folder_size(&base, &|| false).unwrap();
        assert_eq!((sz.files, sz.dirs, sz.bytes), (1, 1, 10));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn handles_symlinks_hidden_files_cancellation_and_errors() {
        let base = std::env::temp_dir().join(format!("rf-linux-edge-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("real_dir")).unwrap();
        fs::write(base.join(".hidden"), b"abc").unwrap();
        symlink(base.join("real_dir"), base.join("link_to_dir")).unwrap();
        symlink(base.join("missing_target"), base.join("dangling_link")).unwrap();

        let mut entries = Vec::new();
        LinuxPlatform
            .list_dir(&base, 2, &|| false, &mut |batch| entries.extend(batch))
            .unwrap();
        assert_eq!(entries.len(), 4);

        let hidden = entries.iter().find(|e| &*e.name == ".hidden").unwrap();
        assert!(hidden.is_hidden());
        assert_eq!(hidden.size, 3);

        let dir_link = entries.iter().find(|e| &*e.name == "link_to_dir").unwrap();
        assert!(dir_link.link);
        assert!(dir_link.is_dir());

        let dangling = entries.iter().find(|e| &*e.name == "dangling_link").unwrap();
        assert!(dangling.link);
        assert!(!dangling.is_dir());

        let cancelled = LinuxPlatform.list_dir(&base, 1, &|| true, &mut |_| {});
        assert!(matches!(cancelled, Err(ListError::Cancelled)));

        let missing = LinuxPlatform.list_dir(&base.join("nope"), 16, &|| false, &mut |_| {});
        assert!(matches!(missing, Err(ListError::NotFound)));

        let _ = fs::remove_dir_all(&base);
    }
}
