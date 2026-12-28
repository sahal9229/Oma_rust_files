//! Isolates `gpui-pre-windows` (`gpui_windows::*`) and `velopack` platform UI calls from `rf-app`
//! so Linux/Omarchy builds compile cleanly on `gpui-pre-linux` (Wayland + wgpu + ashpd).

#[cfg(not(windows))]
use std::sync::atomic::AtomicBool;
#[cfg(windows)]
use std::sync::atomic::Ordering;

pub use rf_platform::{PlatformUi, RendererMode};

#[cfg(windows)]
pub use gpui_windows::{KEEP_ACTIVE_LOOK, SMOOTH_SCROLL};

#[cfg(not(windows))]
pub static KEEP_ACTIVE_LOOK: AtomicBool = AtomicBool::new(false);

#[cfg(not(windows))]
pub static SMOOTH_SCROLL: AtomicBool = AtomicBool::new(true);

#[cfg(target_os = "linux")]
fn backend() -> &'static dyn PlatformUi {
    static LINUX: rf_linux::LinuxPlatform = rf_linux::LinuxPlatform;
    &LINUX
}

/// Drag-and-drop hint constants matching `gpui_windows::dnd_hint`.
pub mod dnd_hint {
    pub const NONE: u32 = 0;
    pub const COPY: u32 = 1;
    pub const MOVE: u32 = 2;
    pub const LINK: u32 = 4;

    pub fn set(bits: u32) {
        #[cfg(windows)]
        gpui_windows::dnd_hint::set(bits);
        #[cfg(not(windows))]
        {
            let eff = match bits {
                MOVE => rf_platform::DndEffect::Move,
                LINK => rf_platform::DndEffect::Link,
                COPY => rf_platform::DndEffect::Copy,
                _ => rf_platform::DndEffect::None,
            };
            #[cfg(target_os = "linux")]
            super::backend().set_dnd_effect(eff);
            #[cfg(not(target_os = "linux"))]
            let _ = eff;
        }
    }

    pub fn allowed() -> u32 {
        #[cfg(windows)]
        {
            gpui_windows::dnd_hint::allowed()
        }
        #[cfg(target_os = "linux")]
        {
            let e = super::backend().dnd_allowed_effects();
            let mut m = NONE;
            if e.copy {
                m |= COPY;
            }
            if e.move_op {
                m |= MOVE;
            }
            if e.link {
                m |= LINK;
            }
            m
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            COPY | MOVE | LINK
        }
    }

    pub fn right_button() -> bool {
        #[cfg(windows)]
        {
            gpui_windows::dnd_hint::right_button()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn set_virtual_reader(f: fn(*mut std::ffi::c_void, bool) -> Option<Vec<std::path::PathBuf>>) {
        #[cfg(windows)]
        gpui_windows::dnd_hint::set_virtual_reader(f);
        #[cfg(not(windows))]
        let _ = f;
    }

    pub fn set_drop_keeper(f: fn(Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf>) {
        #[cfg(windows)]
        gpui_windows::dnd_hint::set_drop_keeper(f);
        #[cfg(not(windows))]
        let _ = f;
    }
}

/// Sets whether transient popups keep the owner window visually active.
pub fn set_keep_active_look(keep: bool) {
    #[cfg(windows)]
    gpui_windows::KEEP_ACTIVE_LOOK.store(keep, Ordering::Relaxed);
    #[cfg(target_os = "linux")]
    backend().keep_active_look(keep);
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = keep;
}

/// Configures smooth scrolling behavior in the platform windowing backend.
pub fn set_smooth_scroll(enabled: bool) {
    #[cfg(windows)]
    gpui_windows::SMOOTH_SCROLL.store(enabled, Ordering::Relaxed);
    #[cfg(target_os = "linux")]
    backend().set_smooth_scroll(enabled);
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = enabled;
}

/// Hints dark window frame decorations (`Some(true)` = dark, `Some(false)` = light, `None` = system).
pub fn set_frame_dark(dark: Option<bool>) {
    #[cfg(windows)]
    gpui_windows::set_frame_dark(dark);
    #[cfg(target_os = "linux")]
    backend().set_window_dark_frame(dark.unwrap_or(true));
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = dark;
}

/// Renderer mode and telemetry bridge matching `gpui_windows::hybrid`.
pub mod hybrid {
    #[cfg(windows)]
    pub use gpui_windows::hybrid::{
        LoadSnapshot, RendererMode, current_backend_label, gpu_device_ms, load_snapshot, mode, set_fast_start, set_mode, switch_count,
    };

    #[cfg(not(windows))]
    use std::sync::atomic::{AtomicU8, Ordering};

    #[cfg(not(windows))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RendererMode {
        Auto,
        Gpu,
        Cpu,
    }

    #[cfg(not(windows))]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct LoadSnapshot {
        pub gpu_percent: Option<f32>,
        pub cpu_percent: Option<f32>,
        pub last_frame_ms: f32,
    }

    #[cfg(not(windows))]
    static MODE: AtomicU8 = AtomicU8::new(1);

    #[cfg(not(windows))]
    pub fn mode() -> RendererMode {
        match MODE.load(Ordering::Relaxed) {
            0 => RendererMode::Auto,
            2 => RendererMode::Cpu,
            _ => RendererMode::Gpu,
        }
    }

    #[cfg(not(windows))]
    pub fn set_mode(m: RendererMode) {
        let v = match m {
            RendererMode::Auto => 0,
            RendererMode::Gpu => 1,
            RendererMode::Cpu => 2,
        };
        MODE.store(v, Ordering::Relaxed);
    }

    #[cfg(not(windows))]
    pub fn set_fast_start(_enabled: bool) {}

    #[cfg(not(windows))]
    pub fn gpu_device_ms() -> Option<u32> {
        None
    }

    #[cfg(not(windows))]
    pub fn switch_count() -> u64 {
        0
    }

    #[cfg(not(windows))]
    pub fn current_backend_label() -> &'static str {
        "GPU (wgpu)"
    }

    #[cfg(not(windows))]
    pub fn load_snapshot() -> LoadSnapshot {
        LoadSnapshot::default()
    }
}

/// Enables/disables fast software-first startup when GPU device creation is slow.
pub fn set_fast_start(enabled: bool) {
    hybrid::set_fast_start(enabled);
}

/// Returns measured GPU device creation latency in ms if available.
pub fn gpu_device_ms() -> Option<u32> {
    hybrid::gpu_device_ms()
}

/// Switches the active renderer mode on platforms that support GPU/CPU hot-swap.
pub fn set_renderer_mode(mode: RendererMode) {
    use hybrid::RendererMode as M;
    hybrid::set_mode(match mode {
        RendererMode::Auto => M::Auto,
        RendererMode::Hardware => M::Gpu,
        RendererMode::Software => M::Cpu,
    });
}
