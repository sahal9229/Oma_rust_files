//! Clean Linux no-op stubs for the Windows shell-replacement modules gated in `lib.rs`
//! (`admin_helper`, `desktop_page`, `dock`, `dock_page`, `glass`, `glass_watch`, `shell`,
//! `shell_view`, `shellless`, `snip`), keeping core UI files free of `#[cfg]` scatter.

pub mod glass {
    use gpui_kit::*;

    pub const SLOT_SIDEBAR: u8 = 0;
    pub const SLOT_TAB: u8 = 1;
    pub const SLOT_NEW_TAB: u8 = 2;
    pub const SLOT_SETTINGS: u8 = 3;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LensPhase {
        Rest,
        Moving,
    }

    #[derive(Debug, Clone, Copy)]
    pub enum LensShape {
        Row,
        Tab { radius: f32 },
        Circle,
    }

    pub struct StripFrame {
        pub on_screen: bool,
        pub tab_claimed: bool,
        pub plus_claimed: bool,
    }

    #[derive(Debug, Default)]
    pub struct LensPlan {
        pub clear_sidebar: Option<bool>,
        pub clear_tab: Option<bool>,
        pub clear_new_tab: Option<bool>,
        pub settings_owner: bool,
    }

    pub fn forced() -> bool {
        false
    }
    pub fn shown(_hwnd: isize) -> bool {
        false
    }
    pub fn liquid(_hwnd: isize) -> bool {
        false
    }
    pub fn set_shown(_hwnd: isize, _on: bool) {}
    pub fn forget_window(_hwnd: isize) {}
    pub fn set_failure(_why: Option<String>) {}
    pub fn failure() -> Option<String> {
        None
    }
    pub fn key_of<T: ?Sized>(_v: &T) -> u64 {
        0
    }
    pub fn row_radius(_h: f32) -> Pixels {
        crate::theme::RADIUS_SM
    }
    pub fn lens_phase(_hwnd: isize, _slot: u8) -> LensPhase {
        LensPhase::Rest
    }
    pub fn lens_stand_in(_dark: bool, _h: f32) -> Div {
        div()
    }
    pub fn lens_probe(_slot: u8, _key: u64) -> Div {
        div()
    }
    pub fn lens_probe_shaped(_slot: u8, _key: u64, _shape: LensShape) -> Div {
        div()
    }
    pub fn lens_plan(
        _glass_on: bool,
        _sidebar_want: bool,
        _sidebar_claimed: bool,
        _settings_tab: bool,
        _strip: StripFrame,
    ) -> LensPlan {
        LensPlan::default()
    }
    pub fn clear_lens(_hwnd: isize, _slot: u8, _animate: bool) {}
    pub fn attach(_hwnd: isize, _dark: bool, _backdrop: crate::settings::BackdropPref, _surface: u8, _corners: bool) -> bool {
        false
    }
    pub fn detach(_hwnd: isize) {}
    pub fn is_running(_hwnd: isize) -> bool {
        false
    }
    pub fn keep_out_of_capture(_hwnd: isize) {}
    pub fn apply_palette(_hwnd: isize, _p: &mut crate::theme::Palette) {}
}

pub mod glass_watch {
    use gpui_kit::{App, Context, Hsla, Task, Window};

    #[derive(Default)]
    pub struct Scope {
        _h: isize,
    }
    impl Scope {
        pub fn enter(_hwnd: isize, _dark: bool) -> Self {
            Self { _h: 0 }
        }
    }

    pub struct PopupGlass;
    impl PopupGlass {
        pub fn start(_hwnd: isize, _dark: bool) -> Self {
            Self
        }
        pub fn start_panel(_hwnd: isize, _dark: bool) -> Self {
            Self
        }
        pub fn start_panel_thin_rim(_hwnd: isize, _dark: bool, _rim_cap: f32) -> Self {
            Self
        }
        pub fn start_panel_shaped(_hwnd: isize, _dark: bool, _shape: [f32; 4], _radius_px: f32) -> Self {
            Self
        }
        pub fn start_dock_panel(_hwnd: isize, _dark: bool) -> Self {
            Self
        }
        pub fn start_dock_panel_thin_rim(_hwnd: isize, _dark: bool, _rim_cap: f32) -> Self {
            Self
        }
        pub fn start_dock_panel_shaped(_hwnd: isize, _dark: bool, _shape: [f32; 4], _radius_px: f32) -> Self {
            Self
        }
        pub fn fallback(&self) -> bool {
            true
        }
        pub fn done(&self) -> bool {
            true
        }
        pub fn settled(&self) -> bool {
            true
        }
        pub fn tick(&mut self) -> bool {
            false
        }
        pub fn release(&mut self) {}
    }

    pub fn panel_fill(dark: bool, _fallback: bool) -> Hsla {
        if dark {
            crate::theme::Palette::dark().window_bg
        } else {
            crate::theme::Palette::light().window_bg
        }
    }
    pub fn dock_panel_fill(dark: bool, fallback: bool) -> Hsla {
        panel_fill(dark, fallback)
    }
    pub fn watch<T: 'static>(cx: &mut Context<T>, _glass: fn(&mut T) -> Option<&mut PopupGlass>) -> Task<()> {
        cx.spawn(async move |_, _| {})
    }
    pub fn install(_window: &mut Window, _cx: &mut App) {}
    pub fn attach_and_watch(_hwnd: isize, _dark: bool, _cx: &mut App) {}
    pub fn watch_existing(_hwnd: isize, _cx: &mut App) {}
    pub fn detach(_hwnd: isize) {}
    pub fn for_window(_window: &Window) -> isize {
        0
    }
}

pub mod admin_helper {
    use std::sync::atomic::AtomicBool;

    pub const OFFERED: bool = false;
    pub static ON: AtomicBool = AtomicBool::new(false);
    pub static WOULD_HELP: AtomicBool = AtomicBool::new(false);

    pub fn busy() -> bool {
        false
    }
    pub fn toggle(_on: bool, _cx: &mut gpui_kit::App) {}
    pub fn note() -> Option<String> {
        None
    }
    pub fn start_with(_cx: &mut gpui_kit::App) {}
    pub fn stop() {}
    pub fn available() -> bool {
        false
    }
    pub fn fast_tree(
        _root: &std::path::Path,
        _cancel: &AtomicBool,
        _progress: &crate::platform::diskusage::Progress,
    ) -> Option<crate::platform::diskusage::DiskTree> {
        None
    }
}

pub mod dock {
    pub mod size_pref {
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum DockSizePref {
            Small,
            #[default]
            Medium,
            Large,
        }
    }
    pub mod parts {
        use std::sync::atomic::Ordering;
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Part {
            Desktop,
            Taskbar,
            WinKey,
            Switcher,
            TrayHost,
        }
        impl Part {
            pub const ALL: [Part; 0] = [];
            pub fn field(self) -> &'static str {
                ""
            }
            pub fn from_field(_s: &str) -> Option<Self> {
                None
            }
            pub fn set_own_value(self, _s: &mut crate::settings::Settings, _on: bool) {}
        }
        pub fn hold_on_as_shell(_s: &mut crate::settings::Settings) {
            let _ = Ordering::Relaxed;
        }
    }
    pub mod actions {
        use std::path::Path;

        pub fn show_in_folder_args(path: &Path) -> Vec<String> {
            vec![path.display().to_string()]
        }

        pub fn run_rustyfiles(args: Vec<String>) {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).args(args).spawn();
            }
        }
    }
    pub mod control {
        pub const APP: &str = "rustyfiles-dock";
        pub fn sync_process(_s: &crate::settings::Settings) {}
        pub fn start_early(_s: &crate::settings::Settings) -> bool {
            false
        }
        pub fn stop_now() -> bool {
            true
        }
        pub fn stop() {}
    }
    pub mod size_slider {
        use gpui_kit::*;
        pub fn control(_p: &crate::theme::Palette, _s: &crate::settings::Settings, _cx: &mut App) -> AnyElement {
            div().into_any_element()
        }
    }
    pub mod side_card {
        use gpui_kit::*;
        pub fn card(_p: &crate::theme::Palette, _s: &crate::settings::Settings, _cx: &mut App) -> AnyElement {
            div().into_any_element()
        }
    }
    pub mod parts_status {
        pub fn poll(_cx: &mut gpui_kit::App) {}
    }
    pub mod weather_card {
        use gpui_kit::*;
        pub fn cards(_p: &crate::theme::Palette, _s: &crate::settings::Settings) -> Vec<AnyElement> {
            Vec::new()
        }
    }
}

pub mod dock_page {
    use gpui_kit::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Section {
        All,
    }
    impl Section {
        pub const ALL: [Section; 0] = [];
        pub fn sub(self) -> crate::settings_nav::Sub {
            crate::settings_nav::Sub::DockGeneral
        }
    }

    pub struct SearchEntry {
        pub title: &'static str,
        pub field: &'static str,
        pub desc: Option<&'static str>,
        pub section: Section,
    }

    pub fn entries() -> Vec<SearchEntry> {
        Vec::new()
    }
    pub fn page(
        _p: &crate::theme::Palette,
        _s: &crate::settings::Settings,
        _size: Option<AnyElement>,
        _side: Option<AnyElement>,
    ) -> Vec<AnyElement> {
        Vec::new()
    }
    pub fn switch_on_for_shell(_cx: &mut App) {}
    pub fn while_turkish<R>(f: impl FnOnce() -> R) -> R {
        f()
    }
}

pub mod desktop_page {
    use gpui_kit::*;

    pub struct SearchEntry {
        pub title: &'static str,
        pub field: &'static str,
    }

    pub fn entries() -> Vec<SearchEntry> {
        Vec::new()
    }
    pub fn page(_p: &crate::theme::Palette, _s: &crate::settings::Settings) -> Vec<AnyElement> {
        Vec::new()
    }
}

pub mod snip {
    use gpui_kit::*;

    pub fn settings_cards(_p: &crate::theme::Palette, _s: &crate::settings::Settings) -> Vec<AnyElement> {
        Vec::new()
    }
    pub fn run(_cx: &mut App) {}
}

pub mod shellless {
    pub fn active() -> bool {
        false
    }
    pub fn op_failure_text(err: &anyhow::Error) -> String {
        format!("{err:#}")
    }
}

pub mod shell_view {
    use std::path::Path;

    pub fn is_shell_view(_hwnd: isize) -> bool {
        false
    }
    pub fn show(_dir: &Path, _cx: &mut gpui_kit::App) {}
    pub fn open_for(_path: &Path) -> bool {
        false
    }
    pub fn read_only_notice(_cx: &mut gpui_kit::App) {}
    pub fn device_copy_pending() -> bool {
        false
    }
    pub fn copy_items(_cx: &mut gpui_kit::App, _items: Vec<crate::platform::shellfolder::ShellChild>, _cut: bool) {}
    pub fn copy_ftp(_cx: &mut gpui_kit::App, _items: Vec<(String, bool)>, _cut: bool) {}

    impl crate::folder_view::FolderView {
        pub fn show_shell_folder_menu(&mut self, _background: bool, _cx: &mut gpui_kit::Context<Self>) {}
    }
}

pub mod shell {
    pub mod desktop {
        pub use crate::_desktop_typeahead as typeahead;

        pub fn window_open(_cx: &gpui_kit::App) -> bool {
            false
        }

        pub mod open {
            pub fn mark(_msg: &str) {}
        }
    }
    pub fn run(_cx: &mut gpui_kit::App) {}
}
