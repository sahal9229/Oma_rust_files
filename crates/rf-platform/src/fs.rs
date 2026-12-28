//! Platform-agnostic filesystem enumeration, drive discovery, folder sizing, and fast transfer traits.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rf_core::Entry;

/// Errors returned while listing a directory.
#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error("folder not found")]
    NotFound,
    #[error("permission denied")]
    AccessDenied,
    #[error("invalid folder name")]
    InvalidName,
    #[error("device not ready")]
    NotReady,
    #[error("network path unavailable")]
    NetworkPath,
    #[error("server not responding")]
    ServerSilent,
    #[error("listing error: {0}")]
    Os(String),
    #[error("cancelled")]
    Cancelled,
}

/// Classification of a mounted drive or storage volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    RamDisk,
    Unknown,
}

/// Metadata for a mounted drive or filesystem root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    pub root: PathBuf,
    pub label: String,
    pub kind: DriveKind,
    pub total: u64,
    pub free: u64,
    pub fs: String,
    pub external: bool,
    pub no_media: bool,
}

impl DriveInfo {
    /// Returns fraction of storage used in `[0.0, 1.0]`.
    pub fn used_fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            1.0 - (self.free as f32 / self.total as f32)
        }
    }
}

/// Recursive folder size summary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderSizeInfo {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub allocated: Option<u64>,
}

/// Direction/kind of file transfer operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    Copy,
    Move,
}

/// Strategy when a destination file already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    #[default]
    Ask,
    Replace,
    Skip,
    KeepBoth,
}

/// Request parameters for batch copy or move operations.
#[derive(Debug, Clone)]
pub struct TransferRequest {
    pub sources: Vec<PathBuf>,
    pub dest_dir: PathBuf,
    pub kind: TransferKind,
    pub conflict: ConflictPolicy,
}

/// Outcome summary of a copy or move operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferReport {
    pub completed_files: u64,
    pub completed_bytes: u64,
    pub skipped_files: u64,
}

/// Progress callback invoked with `(done_bytes, total_bytes, current_item)`.
pub type ProgressCallback = Box<dyn Fn(u64, u64, &Path) + Send + Sync>;

/// Shared progress and cancellation handle passed to long-running filesystem operations.
pub struct ProgressSink {
    pub cancelled: Arc<AtomicBool>,
    pub on_progress: ProgressCallback,
}

impl ProgressSink {
    pub fn new(cancelled: Arc<AtomicBool>, on_progress: ProgressCallback) -> Self {
        Self { cancelled, on_progress }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Core filesystem abstraction implemented per OS (`rf-linux`, `rf-win`).
///
/// Every method may perform blocking disk or network I/O and MUST NOT be invoked on the UI thread.
pub trait PlatformFs: Send + Sync {
    /// Streams directory entries in batches to `on_batch` so callers can render incrementally.
    fn list_dir(
        &self,
        dir: &Path,
        batch_size: usize,
        cancelled: &dyn Fn() -> bool,
        on_batch: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), ListError>;

    /// Reads metadata for a single filesystem entry.
    fn stat_entry(&self, path: &Path) -> Result<Entry, ListError>;

    /// Returns whether `dir` contains at least one child directory.
    fn has_subfolder(&self, dir: &Path) -> bool;

    /// Lists currently mounted drives or volumes.
    fn list_drives(&self) -> Vec<DriveInfo>;

    /// Copies or moves items using the fastest OS-native path (e.g. `copy_file_range`/reflinks on Linux).
    fn transfer_items(&self, req: &TransferRequest, progress: Option<&ProgressSink>) -> anyhow::Result<TransferReport>;

    /// Permanently deletes items without moving them to the trash.
    fn delete_permanent(&self, paths: &[PathBuf], progress: Option<&ProgressSink>) -> anyhow::Result<()>;

    /// Measures total recursive size and counts for `dir`.
    fn folder_size(&self, dir: &Path, cancelled: &dyn Fn() -> bool) -> anyhow::Result<FolderSizeInfo>;
}
