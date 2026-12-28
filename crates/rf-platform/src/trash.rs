//! Platform-agnostic Trash / Recycle Bin operations.

use std::path::PathBuf;

use crate::fs::ProgressSink;

/// One item stored in the system trash / recycle bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashItem {
    pub name: String,
    pub original_location: PathBuf,
    /// Deletion timestamp as Unix milliseconds (UTC), or 0 if unknown.
    pub deleted_ms: i64,
    pub size: u64,
    /// Opaque backend identifier (`.trashinfo` / `$R` path) used for restore and deletion.
    pub backend_id: String,
    pub is_dir: bool,
}

/// Record returned for each item moved to the trash so undo logs can restore it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedRecord {
    pub original_path: PathBuf,
    pub backend_id: String,
}

/// System Trash / Recycle Bin abstraction (FreeDesktop Trash on Linux, Recycle Bin on Windows).
pub trait PlatformTrash: Send + Sync {
    /// Moves `paths` to the system trash and returns undo records.
    fn trash_items(&self, paths: &[PathBuf], progress: Option<&ProgressSink>) -> anyhow::Result<Vec<TrashedRecord>>;

    /// Lists items currently in the system trash.
    fn list_trash(&self) -> anyhow::Result<Vec<TrashItem>>;

    /// Restores previously trashed items to their original locations.
    fn restore_items(&self, items: &[TrashItem]) -> anyhow::Result<()>;

    /// Permanently empties the system trash.
    fn empty_trash(&self) -> anyhow::Result<()>;
}
