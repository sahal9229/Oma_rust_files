//! Linux / Wayland UI adapter (`PlatformUi` implementation).
//!
//! Isolates `gpui-pre-windows` and `velopack` assumptions from `rf-app` so the Linux build runs on
//! `gpui-pre-linux` (Wayland + wgpu + ashpd) and package-managed Arch updates (`PKGBUILD`).

use rf_platform::{DndEffect, DndEffects, PlatformCapabilities, PlatformUi, UpdateInfo};

use crate::LinuxPlatform;

impl PlatformUi for LinuxPlatform {
    fn set_window_dark_frame(&self, _dark: bool) {}

    fn keep_active_look(&self, _keep: bool) {}

    fn set_smooth_scroll(&self, _enabled: bool) {}

    fn set_dnd_effect(&self, _effect: DndEffect) {}

    fn dnd_allowed_effects(&self) -> DndEffects {
        DndEffects {
            copy: true,
            move_op: true,
            link: true,
        }
    }

    fn check_updates(&self, _repo_url: &str, _beta: bool) -> anyhow::Result<Option<UpdateInfo>> {
        // Updates on Omarchy/Arch Linux are managed through pacman / AUR PKGBUILD.
        Ok(None)
    }

    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities {
            has_shell_replacement: false,
            has_mft_journal: false,
            supports_reflink: true,
            native_wayland: true,
        }
    }
}
