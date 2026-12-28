//! Platform-agnostic debounced directory change watcher traits.

use std::path::Path;
use std::time::Duration;

/// Debounced change notification for a watched directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DirChanges {
    /// Direct child names created, removed, renamed, or modified.
    pub names: Vec<String>,
    /// True if events overflowed or the directory itself changed requiring a full rescan.
    pub rescan: bool,
}

/// Callback invoked from a background watcher thread when changes settle.
pub type WatchCallback = Box<dyn Fn(DirChanges) + Send + Sync>;

/// RAII handle keeping a directory watch alive until dropped.
pub trait WatchHandle: Send + Sync {}

/// Directory change notification backend (`inotify` via `notify` on Linux).
pub trait PlatformWatcher: Send + Sync {
    /// Starts watching `dir` with `debounce` and invokes `on_change` on a background thread.
    fn watch_dir(&self, dir: &Path, debounce: Duration, on_change: WatchCallback) -> anyhow::Result<Box<dyn WatchHandle>>;
}
