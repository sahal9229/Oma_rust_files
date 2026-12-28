//! Wayland / Linux UI helpers: dark-mode default accent/palette, window no-op helpers, XDG file
//! picker hooks, translator bridge, and lightweight stubs for Windows-specific desktop chrome.

pub mod window {
    use std::sync::atomic::{AtomicBool, Ordering};

    static FRAME_DARK: AtomicBool = AtomicBool::new(true);

    pub fn set_topmost(_hwnd: isize, _on: bool) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn is_topmost(_hwnd: isize) -> bool {
        false
    }
    pub fn app_in_front() -> bool {
        true
    }
    pub fn rect(_hwnd: isize) -> Option<([i32; 4], bool)> {
        None
    }
    pub fn place(_hwnd: isize, _r: [i32; 4]) {}
    pub fn place_quietly(_hwnd: isize, _r: [i32; 4]) {}
    pub fn root_window_at(_own: isize, _x: i32, _y: i32) -> Option<(isize, (i32, i32))> {
        None
    }
    pub fn is_minimized(_hwnd: isize) -> bool {
        false
    }
    pub fn maximize(_hwnd: isize) {}
    pub fn set_min_size(_hwnd: isize, _size: Option<(u16, u16)>) {}
    pub fn set_app_id(_id: &str) {}
    pub fn set_rounded_no_border(_hwnd: isize) {}
    pub fn set_border_color(_hwnd: isize, _colorref: u32) {}
    pub fn set_dark_mode(_hwnd: isize, dark: bool) {
        FRAME_DARK.store(dark, Ordering::Relaxed);
    }
    pub fn set_cloaked(_hwnd: isize, _cloaked: bool) {}
    pub fn set_system_corners(_hwnd: isize) {}
    pub fn set_owner(_hwnd: isize, _owner: isize) {}
    pub fn raise_above_owner(_hwnd: isize) {}
    pub fn owner_chain_topmost(_hwnd: isize) -> bool {
        false
    }
    pub fn enable(_hwnd: isize) {}
    pub fn hand_foreground(owner: isize) -> (isize, bool) {
        (owner, false)
    }
    pub fn bring_to_front(_hwnd: isize) {}
    pub fn bring_to_front_quietly(_hwnd: isize) {}
    pub fn is_foreground(_hwnd: isize) -> bool {
        true
    }
    pub fn screen_color(_hwnd: isize, _x: i32, _y0: i32, _y1: i32) -> Option<[u8; 3]> {
        None
    }
    pub fn describe(hwnd: isize) -> String {
        format!("wayland:{hwnd}")
    }
    pub fn owner_of(_hwnd: isize) -> isize {
        0
    }
    pub fn is_above(_a: isize, _b: isize) -> Option<bool> {
        None
    }
    pub fn exists(_hwnd: isize) -> bool {
        true
    }
    pub fn foreground() -> isize {
        0
    }
    pub fn set_click_through(_hwnd: isize) {}
    pub fn rect_of(_hwnd: isize) -> Option<[i32; 4]> {
        None
    }
}

pub mod accent {
    use std::sync::atomic::{AtomicU32, Ordering};

    pub const DEFAULT_ACCENT: u32 = 0x60CDFF;
    const NONE: u32 = u32::MAX;
    static OVERRIDE: AtomicU32 = AtomicU32::new(NONE);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AccentPalette {
        pub shades: [u32; 7],
    }

    impl AccentPalette {
        pub fn light3(self) -> u32 {
            self.shades[0]
        }
        pub fn light2(self) -> u32 {
            self.shades[1]
        }
        pub fn light1(self) -> u32 {
            self.shades[2]
        }
        pub fn accent(self) -> u32 {
            self.shades[3]
        }
        pub fn dark1(self) -> u32 {
            self.shades[4]
        }
        pub fn dark2(self) -> u32 {
            self.shades[5]
        }
        pub fn dark3(self) -> u32 {
            self.shades[6]
        }
    }

    pub fn from_color(base: u32) -> AccentPalette {
        let base = base & 0x00FF_FFFF;
        AccentPalette { shades: [base; 7] }
    }

    pub fn system_palette() -> Option<AccentPalette> {
        Some(from_color(DEFAULT_ACCENT))
    }

    pub fn set_override(color: Option<u32>) {
        OVERRIDE.store(color.map_or(NONE, |c| c & 0x00FF_FFFF), Ordering::Relaxed);
    }

    pub fn override_color() -> Option<u32> {
        let v = OVERRIDE.load(Ordering::Relaxed);
        (v != NONE).then_some(v)
    }

    pub fn parse_hex(text: &str) -> Option<u32> {
        let s = text.trim().trim_start_matches('#');
        if !s.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        match s.len() {
            6 => u32::from_str_radix(s, 16).ok(),
            3 => {
                let d: Vec<u32> = s.chars().filter_map(|c| c.to_digit(16)).collect();
                Some((d[0] * 17) << 16 | (d[1] * 17) << 8 | d[2] * 17)
            }
            _ => None,
        }
    }

    pub fn to_hex(color: u32) -> String {
        format!("#{:06X}", color & 0x00FF_FFFF)
    }

    pub fn system_is_dark() -> bool {
        true
    }

    pub fn apps_use_dark() -> bool {
        true
    }
}

pub mod app_icon {
    use std::path::PathBuf;

    pub fn apply(_wanted: Option<&str>) -> usize {
        0
    }
    pub fn apply_to(_links: &[PathBuf], _wanted: Option<&str>) -> usize {
        0
    }
}

pub mod tray {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TrayEvent {
        Open,
        NewWindow,
        Settings,
        Quit,
    }

    #[derive(Debug, Clone, Default)]
    pub struct Labels {
        pub tooltip: String,
        pub open: String,
        pub new_window: String,
        pub settings: String,
        pub quit: String,
    }

    pub fn set_handler(_f: impl Fn(TrayEvent) + Send + 'static) {}
    pub fn show(_labels: Labels) {}
    pub fn hide() {}
    pub fn notify(title: &str, body: &str) {
        if let Err(e) = rf_linux::shell::send_notification(title, body) {
            log::debug!("notification skipped: {e}");
        }
    }
}

pub mod trayhost {
    #[derive(Debug, Clone)]
    pub struct IconBitmap {
        pub width: u32,
        pub height: u32,
        pub bgra: Vec<u8>,
    }

    pub struct TrayIcon;
}

pub mod toast_post {
    #[derive(Debug, Clone)]
    pub struct Button {
        pub label: String,
        pub argument: String,
    }

    pub struct Toast<'a> {
        pub tag: &'a str,
        pub title: &'a str,
        pub lines: &'a [&'a str],
        pub launch: &'a str,
        pub buttons: &'a [Button],
        pub stays: bool,
    }

    pub fn show(_app_id: &str, toast: &Toast, _on_activate: impl Fn(String) + Send + Sync + 'static) -> anyhow::Result<()> {
        let body = toast.lines.join("\n");
        rf_linux::shell::send_notification(toast.title, &body)
    }

    pub fn remove(_app_id: &str, _tag: &str) {}
}

pub mod toasts {
    pub fn show(_title: &str, _body: &str) {}
}

pub mod dialogs {
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    pub enum Pick<'a> {
        File { filters: &'a [(&'a str, &'a str)] },
        Folder,
        Save { filters: &'a [(&'a str, &'a str)], default_name: &'a str },
    }

    pub struct PortalPickRequest {
        pub title: String,
        pub directories: bool,
        pub save_default: Option<String>,
    }

    static PORTAL_PICKER: OnceLock<futures::channel::mpsc::UnboundedSender<(PortalPickRequest, std::sync::mpsc::SyncSender<Option<PathBuf>>)>> =
        OnceLock::new();

    pub(crate) fn set_portal_picker(
        tx: futures::channel::mpsc::UnboundedSender<(PortalPickRequest, std::sync::mpsc::SyncSender<Option<PathBuf>>)>,
    ) {
        let _ = PORTAL_PICKER.set(tx);
    }

    pub fn pick(_owner: isize, title: &str, kind: Pick<'_>) -> Option<PathBuf> {
        let tx = PORTAL_PICKER.get()?;
        let req = match kind {
            Pick::Folder => PortalPickRequest { title: title.to_string(), directories: true, save_default: None },
            Pick::File { .. } => PortalPickRequest { title: title.to_string(), directories: false, save_default: None },
            Pick::Save { default_name, .. } => PortalPickRequest {
                title: title.to_string(),
                directories: false,
                save_default: Some(default_name.to_string()),
            },
        };
        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(1);
        tx.unbounded_send((req, ack_tx)).ok()?;
        ack_rx.recv().ok().flatten()
    }

    pub fn starts_with_windows() -> bool {
        false
    }

    pub fn starts_with_windows_as(_name: &str) -> bool {
        false
    }

    pub fn set_start_with_windows(_exe: &Path, _on: bool) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn set_start_with_windows_as(_name: &str, _exe: &Path, _args: &[&str], _on: bool) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod hotkey {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HotkeyError {
        Invalid,
        Taken,
    }

    pub fn set_handler(_f: impl Fn() + Send + 'static) {}
    pub fn set(_keys: Option<&str>) -> Result<(), HotkeyError> {
        Ok(())
    }
}

pub mod inputlang {
    pub const SETTINGS_ARG: &str = "--ime-settings";
    pub fn settings_helper_main(_args: &[String]) -> i32 {
        0
    }
}

pub mod menu_theme {
    pub fn set_wanted(_dark: Option<bool>) {}
}

pub mod scrollbars {
    pub fn always_shown() -> bool {
        false
    }
}

pub mod sysparams {
    pub fn client_area_animation() -> bool {
        true
    }
    pub fn snap_to_default_button() -> bool {
        false
    }
    pub fn put_pointer_in(_hwnd: isize, _x: i32, _y: i32) -> bool {
        false
    }
}

pub mod ui_watch {
    pub fn start(_what: &'static str) {}
}

pub mod memory {
    pub fn trim_working_set() {}
}

pub mod sound {
    pub fn notify() {}
    pub fn error() {}
}

pub mod tr {
    use std::sync::atomic::{AtomicPtr, Ordering};

    static FN: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());

    pub fn set_translator(f: fn(&'static str) -> &'static str) {
        FN.store(f as *mut (), Ordering::Relaxed);
    }

    pub fn tr(text: &'static str) -> &'static str {
        let p = FN.load(Ordering::Relaxed);
        if p.is_null() {
            text
        } else {
            let f: fn(&'static str) -> &'static str = unsafe { std::mem::transmute(p) };
            f(text)
        }
    }
}

pub mod osver {
    pub fn build() -> u32 {
        0
    }
    pub fn system_backdrops() -> bool {
        false
    }
}

pub mod portable {
    use std::path::PathBuf;

    pub fn data_dir() -> Option<PathBuf> {
        None
    }
    pub fn mark_window(_hwnd: isize, _app_id: &str) {}
}

pub mod package {
    use std::path::Path;

    pub fn full_name() -> Option<String> {
        None
    }
    pub fn store_update_available() -> anyhow::Result<bool> {
        Ok(false)
    }
    pub fn launch_path(exe: &Path) -> std::path::PathBuf {
        exe.to_path_buf()
    }
    pub fn is_packaged() -> bool {
        false
    }
}

pub fn process_age_ms() -> u64 {
    0
}

pub fn explorer_age_ms() -> Option<u64> {
    None
}
