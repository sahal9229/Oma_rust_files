//! Platform-agnostic traits separating RustyFiles' UI and core domain logic from OS-specific
//! implementations (`rf-win` on Windows, `rf-linux` on Omarchy/Arch Linux).

pub mod fs;
pub mod shell;
pub mod trash;
pub mod ui;
pub mod watcher;

pub use fs::{
    ConflictPolicy, DriveInfo, DriveKind, FolderSizeInfo, ListError, PlatformFs, ProgressCallback, ProgressSink, TransferKind,
    TransferReport, TransferRequest,
};
pub use shell::{BgraImage, ClipboardFiles, InstanceRole, KnownFolder, KnownFolderKind, PlatformShell, ThumbKind};
pub use trash::{PlatformTrash, TrashItem, TrashedRecord};
pub use ui::{DndEffect, DndEffects, PlatformCapabilities, PlatformUi, RendererMode, UpdateInfo};
pub use watcher::{DirChanges, PlatformWatcher, WatchCallback, WatchHandle};

/// Unified platform backend facade implemented by OS crates (`rf-linux`, `rf-win`).
pub trait PlatformBackend: PlatformFs + PlatformTrash + PlatformWatcher + PlatformShell + PlatformUi + Send + Sync {}

impl<T> PlatformBackend for T where T: PlatformFs + PlatformTrash + PlatformWatcher + PlatformShell + PlatformUi + Send + Sync {}
