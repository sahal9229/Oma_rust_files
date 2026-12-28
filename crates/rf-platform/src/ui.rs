//! Platform-agnostic UI, DnD hint, renderer, and updater adapter traits.

/// Drag-and-drop operation hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DndEffect {
    #[default]
    None,
    Copy,
    Move,
    Link,
}

/// Bitmask of allowed drag-and-drop operations from an external drag source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DndEffects {
    pub copy: bool,
    pub move_op: bool,
    pub link: bool,
}

/// Renderer preference passed to the windowing backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RendererMode {
    #[default]
    Auto,
    Hardware,
    Software,
}

/// Available application update metadata returned by [`PlatformUi::check_updates`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes_url: Option<String>,
}

/// Static capability flags describing what the host OS supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlatformCapabilities {
    pub has_shell_replacement: bool,
    pub has_mft_journal: bool,
    pub supports_reflink: bool,
    pub native_wayland: bool,
}

/// Platform UI adapter isolating `gpui-pre-windows` and `velopack` specifics from `rf-app`.
pub trait PlatformUi: Send + Sync {
    /// Hints the windowing layer to use dark window decorations/frame when available.
    fn set_window_dark_frame(&self, dark: bool);

    /// Keeps window active appearance while transient menus or flyouts are open.
    fn keep_active_look(&self, keep: bool);

    /// Toggles smooth scrolling behavior in the platform windowing backend.
    fn set_smooth_scroll(&self, enabled: bool);

    /// Reports the active DnD cursor/effect hint back to the platform drag loop.
    fn set_dnd_effect(&self, effect: DndEffect);

    /// Returns allowed DnD effects for the current drag session.
    fn dnd_allowed_effects(&self) -> DndEffects;

    /// Checks whether an update is available (no-op / package-managed on Arch Linux).
    fn check_updates(&self, repo_url: &str, beta: bool) -> anyhow::Result<Option<UpdateInfo>>;

    /// Returns static capability flags for this platform implementation.
    fn capabilities(&self) -> PlatformCapabilities;
}
