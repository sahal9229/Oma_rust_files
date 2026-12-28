//! Low-level POSIX OS helpers for `rf-app` so `rf-app` avoids direct `libc` unsafe code.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Available space in bytes for non-privileged users on the filesystem containing `path`.
pub fn free_disk_space(path: &Path) -> u64 {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return 0;
    };
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) == 0 {
            (st.f_bavail as u64).saturating_mul(st.f_frsize as u64)
        } else {
            0
        }
    }
}

/// Sets modification timestamp on a directory (without opening for write, which fails on directories).
pub fn set_dir_modified(path: &Path, time: SystemTime) -> std::io::Result<()> {
    let d = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let times = [
        libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
        libc::timespec {
            tv_sec: d.as_secs() as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        },
    ];
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Polls until process `pid` exits or `timeout_ms` elapses.
pub fn wait_pid_exit(pid: u32, timeout_ms: u32) {
    let start = Instant::now();
    let limit = Duration::from_millis(u64::from(timeout_ms));
    while start.elapsed() < limit {
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) == 0 };
        if !alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Lowers current process/thread scheduling priority (`nice(10)`).
pub fn lower_process_priority() {
    unsafe {
        let _ = libc::nice(10);
    }
}
