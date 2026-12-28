//! Debounced `inotify` directory watcher (`PlatformWatcher`) and live [`IndexWatcher`]
//! feeding incremental Create/Remove/Rename updates into [`SharedNameIndex`] with graceful
//! `ENOSPC` (`fs.inotify.max_user_watches`) handling.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};
use rf_platform::{DirChanges, PlatformWatcher, WatchCallback, WatchHandle};

use crate::LinuxPlatform;
use crate::nameindex::{IndexFsEvent, SharedNameIndex, is_excluded_watch_path};

const MAX_NAMES: usize = 256;

struct NotifyHandle {
    _watcher: RecommendedWatcher,
}

impl WatchHandle for NotifyHandle {}

/// Returns true if `err` indicates `inotify` watch exhaustion (`ENOSPC` / `MaxFilesWatch`).
pub fn is_watch_limit_error(err: &notify::Error) -> bool {
    match &err.kind {
        notify::ErrorKind::MaxFilesWatch => true,
        notify::ErrorKind::Io(io_err) => io_err.raw_os_error() == Some(libc::ENOSPC),
        _ => false,
    }
}

impl PlatformWatcher for LinuxPlatform {
    fn watch_dir(&self, dir: &Path, debounce: Duration, on_change: WatchCallback) -> anyhow::Result<Box<dyn WatchHandle>> {
        enum Ev {
            Paths(Vec<PathBuf>),
            Rescan,
        }
        let (tx, rx) = crossbeam_channel::unbounded::<Ev>();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
            Ok(ev) => {
                if !matches!(ev.kind, EventKind::Access(_)) {
                    let _ = tx.send(if ev.need_rescan() || ev.paths.is_empty() {
                        Ev::Rescan
                    } else {
                        Ev::Paths(ev.paths)
                    });
                }
            }
            Err(e) => {
                if matches!(e.kind, notify::ErrorKind::WatchNotFound) {
                    return;
                }
                if is_watch_limit_error(&e) {
                    log::warn!("inotify watch limit reached (ENOSPC); increase fs.inotify.max_user_watches: {e}");
                }
                let _ = tx.send(Ev::Rescan);
            }
        })?;
        if let Err(e) = watcher.watch(dir, RecursiveMode::NonRecursive) {
            if is_watch_limit_error(&e) {
                log::warn!("inotify ENOSPC watching {}: {e}", dir.display());
                return Err(anyhow::anyhow!("inotify watch limit reached (ENOSPC); increase fs.inotify.max_user_watches"));
            }
            return Err(e.into());
        }

        let root = dir.to_path_buf();
        let on_change = Arc::new(on_change);
        std::thread::Builder::new()
            .name("rf-linux-watch".into())
            .spawn(move || {
                let cap = debounce * 5;
                while let Ok(first) = rx.recv() {
                    let mut burst = vec![first];
                    let burst_start = Instant::now();
                    loop {
                        let left = cap.saturating_sub(burst_start.elapsed());
                        if left.is_zero() {
                            break;
                        }
                        match rx.recv_timeout(debounce.min(left)) {
                            Ok(ev) => burst.push(ev),
                            Err(_) => break,
                        }
                    }
                    let mut out = DirChanges::default();
                    for ev in burst {
                        match ev {
                            Ev::Rescan => out.rescan = true,
                            Ev::Paths(ps) => {
                                for p in ps {
                                    if p == root {
                                        out.rescan = true;
                                    } else if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned())
                                        && !out.names.contains(&name)
                                    {
                                        out.names.push(name);
                                    }
                                }
                            }
                        }
                    }
                    if out.names.len() > MAX_NAMES {
                        out.rescan = true;
                        out.names.clear();
                    }
                    on_change(out);
                }
            })?;

        Ok(Box::new(NotifyHandle { _watcher: watcher }))
    }
}

/// Live watcher status surfaced to UI/diagnostics without panicking on `ENOSPC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatcherStatus {
    Active {
        watched_dirs: usize,
    },
    WatchLimitReached {
        watched_dirs: usize,
        missed_dirs: usize,
        warning: String,
    },
}

fn translate_notify_event(ev: &notify::Event, root: &Path, out: &mut Vec<IndexFsEvent>) {
    if ev.need_rescan() {
        out.push(IndexFsEvent::RescanDir(root.to_path_buf()));
        return;
    }
    if !ev.paths.is_empty() && ev.paths.iter().all(|p| is_excluded_watch_path(p)) {
        return;
    }
    match ev.kind {
        EventKind::Create(_) => {
            for p in &ev.paths {
                out.push(IndexFsEvent::Created(p.clone()));
            }
        }
        EventKind::Remove(_) => {
            for p in &ev.paths {
                out.push(IndexFsEvent::Removed(p.clone()));
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if ev.paths.len() >= 2 => {
            out.push(IndexFsEvent::Renamed {
                from: ev.paths[0].clone(),
                to: ev.paths[1].clone(),
            });
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
            for p in &ev.paths {
                out.push(IndexFsEvent::Removed(p.clone()));
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
            for p in &ev.paths {
                out.push(IndexFsEvent::Created(p.clone()));
            }
        }
        EventKind::Modify(ModifyKind::Name(_)) => {
            for p in &ev.paths {
                if std::fs::symlink_metadata(p).is_ok() {
                    out.push(IndexFsEvent::Created(p.clone()));
                } else {
                    out.push(IndexFsEvent::Removed(p.clone()));
                }
            }
        }
        _ => {}
    }
}

/// Background `inotify` watcher keeping a [`SharedNameIndex`] synchronized in real time.
pub struct IndexWatcher {
    stop: Arc<AtomicBool>,
    status: Arc<RwLock<WatcherStatus>>,
    worker: Option<JoinHandle<()>>,
    _watcher: Arc<Mutex<RecommendedWatcher>>,
}

impl IndexWatcher {
    /// Starts watching all active non-excluded directories in `index`, debouncing bursts over `debounce`.
    /// Gracefully degrades on `ENOSPC` (`fs.inotify.max_user_watches` exhaustion) without panicking.
    pub fn start(index: SharedNameIndex, debounce: Duration) -> anyhow::Result<Self> {
        let (tx, rx) = crossbeam_channel::unbounded::<notify::Event>();
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(RwLock::new(WatcherStatus::Active { watched_dirs: 0 }));

        let status_cb = status.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
            Ok(ev) => {
                if !matches!(ev.kind, EventKind::Access(_)) {
                    let _ = tx.send(ev);
                }
            }
            Err(e) => {
                if matches!(e.kind, notify::ErrorKind::WatchNotFound) {
                    return;
                }
                if is_watch_limit_error(&e) {
                    let mut st = status_cb.write();
                    let watched = match *st {
                        WatcherStatus::Active { watched_dirs } | WatcherStatus::WatchLimitReached { watched_dirs, .. } => watched_dirs,
                    };
                    *st = WatcherStatus::WatchLimitReached {
                        watched_dirs: watched,
                        missed_dirs: 1,
                        warning: format!("inotify watch limit reached (ENOSPC); increase fs.inotify.max_user_watches: {e}"),
                    };
                    log::warn!("index watcher ENOSPC: {e}");
                }
            }
        })?;

        let watcher = Arc::new(Mutex::new(watcher));
        let dirs = index.active_dir_paths();
        register_watches(&watcher, &dirs, &status);

        let root = index.root();
        let stop_worker = stop.clone();
        let status_worker = status.clone();
        let watcher_worker = watcher.clone();
        let worker = std::thread::Builder::new()
            .name("rf-linux-idx-watch".into())
            .spawn(move || {
                while !stop_worker.load(Ordering::Relaxed) {
                    let first = match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(ev) => ev,
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    };
                    let mut events = Vec::new();
                    translate_notify_event(&first, &root, &mut events);
                    let deadline = Instant::now() + debounce;
                    while Instant::now() < deadline {
                        let left = deadline.saturating_duration_since(Instant::now());
                        match rx.recv_timeout(left) {
                            Ok(ev) => translate_notify_event(&ev, &root, &mut events),
                            Err(_) => break,
                        }
                    }
                    if !events.is_empty() {
                        let new_dirs = index.apply_events(&events);
                        if !new_dirs.is_empty() {
                            register_watches(&watcher_worker, &new_dirs, &status_worker);
                        }
                    }
                }
            })?;

        Ok(Self {
            stop,
            status,
            worker: Some(worker),
            _watcher: watcher,
        })
    }

    pub fn status(&self) -> WatcherStatus {
        self.status.read().clone()
    }
}

impl Drop for IndexWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn register_watches(watcher: &Arc<Mutex<RecommendedWatcher>>, dirs: &[PathBuf], status: &Arc<RwLock<WatcherStatus>>) {
    let mut w = watcher.lock();
    let mut watched_added = 0usize;
    let mut missed_added = 0usize;
    let mut last_warn = None;

    for dir in dirs {
        if is_excluded_watch_path(dir) {
            continue;
        }
        match w.watch(dir, RecursiveMode::NonRecursive) {
            Ok(()) => watched_added += 1,
            Err(e) if is_watch_limit_error(&e) => {
                missed_added += 1;
                last_warn = Some(format!(
                    "inotify watch limit reached (ENOSPC); increase fs.inotify.max_user_watches: {e}"
                ));
            }
            Err(_) => {}
        }
    }

    let mut st = status.write();
    match &*st {
        WatcherStatus::Active { watched_dirs } => {
            let total_watched = watched_dirs + watched_added;
            if missed_added > 0 {
                let msg = last_warn.unwrap_or_default();
                log::warn!("{msg} (watched={total_watched}, missed={missed_added})");
                *st = WatcherStatus::WatchLimitReached {
                    watched_dirs: total_watched,
                    missed_dirs: missed_added,
                    warning: msg,
                };
            } else {
                *st = WatcherStatus::Active {
                    watched_dirs: total_watched,
                };
            }
        }
        WatcherStatus::WatchLimitReached {
            watched_dirs,
            missed_dirs,
            warning,
        } => {
            *st = WatcherStatus::WatchLimitReached {
                watched_dirs: watched_dirs + watched_added,
                missed_dirs: missed_dirs + missed_added,
                warning: last_warn.unwrap_or_else(|| warning.clone()),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nameindex::{IndexConfig, SearchOptions};

    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn enospc_errors_are_detected_gracefully() {
        let e1 = notify::Error::new(notify::ErrorKind::MaxFilesWatch);
        assert!(is_watch_limit_error(&e1));

        let io_enospc = std::io::Error::from_raw_os_error(libc::ENOSPC);
        let e2 = notify::Error::io(io_enospc);
        assert!(is_watch_limit_error(&e2));

        let io_enoent = std::io::Error::from_raw_os_error(libc::ENOENT);
        let e3 = notify::Error::io(io_enoent);
        assert!(!is_watch_limit_error(&e3));
    }

    #[test]
    fn live_inotify_watcher_applies_create_rename_and_delete() {
        let base = std::env::temp_dir().join(format!("rf-linux-idx-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let _g = Guard(base.clone());

        let idx = SharedNameIndex::crawl(&base, IndexConfig::default(), None).unwrap();
        let watcher = IndexWatcher::start(idx.clone(), Duration::from_millis(30)).unwrap();

        let wait_for = |query: &str, expect_len: usize| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let res = idx.search(&SearchOptions {
                    query,
                    under: None,
                    include_hidden: true,
                    max_results: 10,
                    cancel: None,
                });
                if res.hits.len() == expect_len {
                    return res.hits;
                }
                if Instant::now() >= deadline {
                    panic!("timed out waiting for '{query}' count={expect_len}, got {:?}", res.hits);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        };

        // 1. Create
        let created = base.join("live_alpha.txt");
        std::fs::write(&created, b"hi").unwrap();
        let hits = wait_for("live_alpha", 1);
        assert_eq!(hits[0].path, created);

        // 2. Rename
        let renamed = base.join("live_beta.txt");
        std::fs::rename(&created, &renamed).unwrap();
        wait_for("live_alpha", 0);
        let hits = wait_for("live_beta", 1);
        assert_eq!(hits[0].path, renamed);

        // 3. Delete
        std::fs::remove_file(&renamed).unwrap();
        wait_for("live_beta", 0);

        assert!(matches!(watcher.status(), WatcherStatus::Active { .. }));
    }

    #[test]
    fn excludes_cache_and_browser_cache_dirs_from_watch_registration() {
        assert!(is_excluded_watch_path(Path::new("/home/user/.cache")));
        assert!(is_excluded_watch_path(Path::new("/home/user/.cache/thumbnails")));
        assert!(is_excluded_watch_path(Path::new("/home/user/.config/google-chrome")));
        assert!(is_excluded_watch_path(Path::new("/home/user/.config/google-chrome/Default/Cache")));
        assert!(is_excluded_watch_path(Path::new("/home/user/.config/chromium/Default/Code Cache")));
        assert!(is_excluded_watch_path(Path::new("/home/user/.mozilla/firefox/default/cache2")));
        assert!(is_excluded_watch_path(Path::new("/home/user/app/GPUCache")));
        assert!(!is_excluded_watch_path(Path::new("/home/user/Downloads")));
        assert!(!is_excluded_watch_path(Path::new("/home/user/.config/hypr")));
    }
}
