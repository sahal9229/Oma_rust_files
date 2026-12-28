//! Linux performance telemetry and Speed Test stage helpers for `rf-app`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rf_platform::PlatformTrash;

use crate::nameindex::{IndexConfig, SearchOptions, SharedNameIndex};
use crate::trash::LinuxTrash;

/// Total user + system CPU time consumed by the current process in milliseconds.
pub fn process_cpu_ms() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return 0.0;
    }
    let user_ms = usage.ru_utime.tv_sec as f64 * 1000.0 + usage.ru_utime.tv_usec as f64 / 1000.0;
    let sys_ms = usage.ru_stime.tv_sec as f64 * 1000.0 + usage.ru_stime.tv_usec as f64 / 1000.0;
    user_ms + sys_ms
}

/// Current process resident set size (RSS) in bytes from `/proc/self/statm`.
pub fn process_rss_bytes() -> u64 {
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_bytes = if page_size > 0 { page_size as u64 } else { 4096 };
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let resident_pages = statm
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    resident_pages.saturating_mul(page_bytes)
}

/// Returns a concise OS & compositor description from `/etc/os-release` and Wayland env.
pub fn os_pretty_name() -> String {
    let pretty = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("PRETTY_NAME="))
                .map(|l| l.trim_start_matches("PRETTY_NAME=").trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".to_string());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok().filter(|v| !v.is_empty());
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    match (desktop, wayland) {
        (Some(d), true) => format!("{pretty} ({d} · Wayland)"),
        (None, true) => format!("{pretty} (Wayland)"),
        (Some(d), false) => format!("{pretty} ({d})"),
        (None, false) => pretty,
    }
}

/// Describes the storage backing `path` using `/proc/mounts` and `/sys/block`.
pub fn disk_label(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Ok(mounts) = std::fs::read_to_string("/proc/mounts") else {
        return "SSD".into();
    };
    let mut best: Option<(usize, &str, &str)> = None;
    for line in mounts.lines() {
        let mut parts = line.split_whitespace();
        let (Some(src), Some(mp), Some(fstype)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if canon == Path::new(mp) || canon.starts_with(mp) {
            let len = mp.len();
            if best.is_none_or(|(blen, _, _)| len > blen) {
                best = Some((len, src, fstype));
            }
        }
    }
    let Some((_, src, fstype)) = best else {
        return "SSD".into();
    };
    if fstype == "tmpfs" {
        return "tmpfs (RAM)".into();
    }
    let dev_name = src.rsplit('/').next().unwrap_or(src);
    if dev_name.starts_with("nvme") {
        return format!("NVMe SSD ({fstype})");
    }
    let base_dev = dev_name.trim_end_matches(|c: char| c.is_ascii_digit());
    let rot_path = Path::new("/sys/block").join(base_dev).join("queue/rotational");
    if let Ok(rot) = std::fs::read_to_string(&rot_path) {
        if rot.trim() == "1" {
            return format!("HDD ({fstype})");
        }
        return format!("SSD ({fstype})");
    }
    format!("SSD ({fstype})")
}

/// Baseline single-threaded recursive copy using `std::fs::copy` (without parallel small-file
/// worker pool or explicit `FICLONE` orchestration) for Speed Test comparison.
pub fn copy_sources_sequential(sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<()> {
    fn copy_entry(src: &Path, dst: &Path) -> anyhow::Result<()> {
        let meta = std::fs::symlink_metadata(src)?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(src)?;
            std::os::unix::fs::symlink(target, dst)?;
            return Ok(());
        }
        if meta.is_dir() {
            std::fs::create_dir_all(dst)?;
            for e in std::fs::read_dir(src)? {
                let e = e?;
                copy_entry(&e.path(), &dst.join(e.file_name()))?;
            }
            return Ok(());
        }
        std::fs::copy(src, dst)?;
        Ok(())
    }

    std::fs::create_dir_all(dest_dir)?;
    for src in sources {
        let Some(name) = src.file_name() else {
            anyhow::bail!("source has no file name: {}", src.display());
        };
        copy_entry(src, &dest_dir.join(name))?;
    }
    Ok(())
}

/// Trashes `folder` into an isolated FreeDesktop Trash root without touching `~/.local/share/Trash`.
pub fn trash_folder_isolated(folder: &Path, trash_root: &Path) -> anyhow::Result<()> {
    let trash = LinuxTrash::with_home_trash(trash_root.to_path_buf());
    trash.trash_items(&[folder.to_path_buf()], None)?;
    Ok(())
}

/// Output metrics of crawling and querying [`SharedNameIndex`] over a benchmark root.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchBenchStats {
    pub entries: usize,
    pub hits: usize,
    pub crawl_ms: f64,
    pub query_ms: f64,
    pub cpu_ms: f64,
    pub extra_mb: f64,
}

/// Crawls `root` into [`SharedNameIndex`] and times a case-insensitive query.
pub fn index_and_search(root: &Path, query: &str, cancel: &AtomicBool) -> anyhow::Result<SearchBenchStats> {
    let rss_before = process_rss_bytes();
    let cpu_before = process_cpu_ms();

    let t_crawl = Instant::now();
    let index = SharedNameIndex::crawl(root, IndexConfig::default(), Some(cancel))?;
    let crawl_ms = t_crawl.elapsed().as_secs_f64() * 1000.0;
    let entries = index.active_len();

    let t_query = Instant::now();
    let res = index.search(&SearchOptions {
        query,
        under: None,
        include_hidden: false,
        max_results: 50_000,
        cancel: Some(cancel),
    });
    let query_ms = t_query.elapsed().as_secs_f64() * 1000.0;

    let cpu_after = process_cpu_ms();
    let rss_after = process_rss_bytes();
    let extra_mb = rss_after.saturating_sub(rss_before) as f64 / (1024.0 * 1024.0);

    Ok(SearchBenchStats {
        entries,
        hits: res.hits.len(),
        crawl_ms,
        query_ms,
        cpu_ms: (cpu_after - cpu_before).max(0.0),
        extra_mb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CleanDir(PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn metrics_and_isolated_trash_and_search_work() {
        let dir = std::env::temp_dir().join(format!("rf-linux-bench-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = CleanDir(dir.clone());

        assert!(process_rss_bytes() > 0);
        assert!(process_cpu_ms() >= 0.0);
        assert!(!disk_label(&dir).is_empty());

        let folder = dir.join("batch");
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..50 {
            std::fs::write(folder.join(format!("item_{i:03}.txt")), b"abc").unwrap();
        }

        let cancel = AtomicBool::new(false);
        let stats = index_and_search(&dir, "item_02", &cancel).unwrap();
        assert!(stats.entries >= 51);
        assert_eq!(stats.hits, 10);
        assert!(stats.query_ms >= 0.0);

        let copied_dst = dir.join("copied");
        copy_sources_sequential(&[folder.clone()], &copied_dst).unwrap();
        assert!(copied_dst.join("batch/item_000.txt").is_file());

        let isolated_trash = dir.join("Trash");
        trash_folder_isolated(&folder, &isolated_trash).unwrap();
        assert!(!folder.exists());
        assert!(isolated_trash.join("files/batch/item_000.txt").is_file());
    }
}
