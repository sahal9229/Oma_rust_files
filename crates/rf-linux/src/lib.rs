//! `rf-linux`: native Linux / Omarchy (Arch Linux + Hyprland Wayland + PipeWire) platform backend.
//!
//! Every filesystem, watcher, and shell method here may perform blocking I/O and MUST NOT be called
//! on the UI thread.

pub mod bench;
pub mod diskusage;
pub mod fs;
pub mod host;
pub mod nameindex;
pub mod shell;
pub mod transfer;
pub mod trash;
pub mod ui;
pub mod undo;
pub mod watcher;

/// Zero-sized default Linux backend implementing all [`rf_platform`] traits.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxPlatform;

#[cfg(test)]
mod tests {
    use super::LinuxPlatform;
    use rf_platform::{PlatformBackend, PlatformUi};

    fn assert_backend<T: PlatformBackend>() {}

    #[test]
    fn linux_platform_implements_full_platform_backend() {
        assert_backend::<LinuxPlatform>();
        let caps = LinuxPlatform.capabilities();
        assert!(caps.native_wayland);
        assert!(!caps.has_shell_replacement);
    }
}
