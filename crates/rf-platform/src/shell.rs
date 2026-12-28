//! Platform-agnostic OS shell integration: MIME launch, terminal, clipboard, thumbnails, known folders, IPC.

use std::path::{Path, PathBuf};

/// Standard user directory roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnownFolderKind {
    Home,
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
}

/// Resolved user directory entry for the sidebar and quick places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownFolder {
    pub kind: KnownFolderKind,
    pub name: String,
    pub path: PathBuf,
}

/// Straight-alpha BGRA pixel buffer returned by thumbnail/icon loaders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgraImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Requested icon or thumbnail fidelity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbKind {
    Icon,
    Thumbnail,
    ThumbnailOnly,
}

/// File paths read from the OS clipboard alongside whether they were cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardFiles {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

/// Single-instance acquisition outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceRole {
    Primary,
    Forwarded,
}

/// OS shell integration abstraction (XDG/DBus/Wayland on Linux, Shell COM/Win32 on Windows).
pub trait PlatformShell: Send + Sync {
    /// Opens a file or folder with the default OS handler.
    fn open_path(&self, path: &Path) -> anyhow::Result<()>;

    /// Opens a file using a specific application identifier or desktop entry.
    fn open_with(&self, path: &Path, app_id: &str) -> anyhow::Result<()>;

    /// Launches the user's terminal emulator inside `dir`.
    fn open_terminal(&self, dir: &Path) -> anyhow::Result<()>;

    /// Opens native OS properties dialog or returns unsupported when handled in-app.
    fn show_properties(&self, paths: &[PathBuf]) -> anyhow::Result<()>;

    /// Returns standard user folders (Home, Downloads, Documents, etc.).
    fn known_folders(&self) -> Vec<KnownFolder>;

    /// Copies or cuts file paths onto the system clipboard.
    fn clipboard_copy_files(&self, paths: &[PathBuf], cut: bool) -> anyhow::Result<()>;

    /// Reads copied/cut file paths from the system clipboard, if present.
    fn clipboard_get_files(&self) -> anyhow::Result<Option<ClipboardFiles>>;

    /// Decodes an icon or thumbnail for `path` at `size_px` off the UI thread.
    fn load_thumbnail(&self, path: &Path, size_px: u32, kind: ThumbKind) -> anyhow::Result<BgraImage>;

    /// Coordinates single-instance hand-over over local IPC (Unix socket / named pipe).
    fn acquire_single_instance(&self, app_id: &str, message: &str) -> anyhow::Result<InstanceRole>;
}
