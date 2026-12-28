//! Clean Linux no-ops for Windows-only infrastructure (`sta` COM pump, `single_instance` named
//! pipes, `handover`, `default_fm`, `dialog_reg`, `apppkg`, converter COM hosts, etc.).

pub mod sta {
    pub fn run(f: impl FnOnce(isize) + Send + 'static) {
        std::thread::spawn(move || f(0));
    }
    pub fn run_drag(f: impl FnOnce(isize) + Send + 'static) {
        std::thread::spawn(move || f(0));
    }
    pub fn run_preview(f: impl FnOnce(isize) + Send + 'static) {
        std::thread::spawn(move || f(0));
    }
    pub fn call<R: Send + 'static>(_limit: std::time::Duration, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
        Some(f())
    }
}

pub mod single_instance {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    pub struct InstanceGuard {
        sock: Option<PathBuf>,
        stop: Arc<AtomicBool>,
    }

    impl InstanceGuard {
        pub(crate) fn noop() -> Self {
            Self {
                sock: None,
                stop: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(sock) = &self.sock {
                let _ = std::fs::remove_file(sock);
            }
        }
    }

    pub struct Presence;

    pub enum Role {
        Primary(InstanceGuard),
        Forwarded,
    }

    pub fn instance_name() -> String {
        match std::env::var("RUSTYFILES_INSTANCE") {
            Ok(x) if !x.is_empty() => format!("rustyfiles-{x}"),
            _ => "rustyfiles-linux".into(),
        }
    }

    pub(crate) fn socket_path(app: &str) -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let safe: String = app
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        dir.join(format!("rf-{safe}.sock"))
    }

    pub fn acquire_app(app: &str, message: &str) -> Role {
        let sock = socket_path(app);
        if send_to_path(&sock, message) {
            return Role::Forwarded;
        }
        let _ = std::fs::remove_file(&sock);
        Role::Primary(InstanceGuard {
            sock: Some(sock),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn serve_app(app: &str, on_message: impl Fn(String) + Send + Sync + 'static) {
        let sock = socket_path(app);
        let _ = std::fs::remove_file(&sock);
        let Ok(listener) = UnixListener::bind(&sock) else {
            return;
        };
        let on_message = Arc::new(on_message);
        std::thread::Builder::new()
            .name(format!("ipc-{app}"))
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let cb = Arc::clone(&on_message);
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_ok() {
                        let msg = line.trim_end_matches(['\r', '\n']).to_string();
                        cb(msg);
                    }
                }
            })
            .ok();
    }

    fn send_to_path(sock: &std::path::Path, message: &str) -> bool {
        let Ok(mut stream) = UnixStream::connect(sock) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
        if stream.write_all(message.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
            return false;
        }
        let _ = stream.flush();
        true
    }

    pub fn send_to(app: &str, message: &str) -> bool {
        send_to_path(&socket_path(app), message)
    }

    pub fn announce(_what: &str) -> Option<Presence> {
        None
    }
    pub fn is_announced(_what: &str) -> bool {
        false
    }
    pub fn runs_elevated_elsewhere(_app: &str) -> bool {
        false
    }
    pub fn notice(_title: &str, _text: &str) {}
    pub fn wait_until_gone(_what: &str) -> bool {
        true
    }

    #[cfg(test)]
    mod tests {
        use std::sync::{Arc, Mutex};

        #[test]
        fn unix_socket_single_instance_forwards_messages() {
            let app = format!("dl-test-{}", std::process::id());
            let _guard = match super::acquire_app(&app, "") {
                super::Role::Primary(g) => g,
                super::Role::Forwarded => panic!("unique socket name should acquire primary"),
            };
            let got = Arc::new(Mutex::new(Vec::new()));
            let got_cb = Arc::clone(&got);
            super::serve_app(&app, move |msg| got_cb.lock().unwrap().push(msg));
            std::thread::sleep(std::time::Duration::from_millis(30));
            assert!(super::send_to(&app, "ping-directlook"));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if !got.lock().unwrap().is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(got.lock().unwrap().as_slice(), &["ping-directlook"]);
        }
    }
}

pub mod handover {
    pub use super::single_instance::Role;

    #[derive(Debug, Default)]
    pub struct Ack;
    impl Ack {
        pub fn done(self) -> bool {
            false
        }
        pub fn accepted(&mut self) {}
        pub fn refused(self) {}
        pub fn refuse(self) -> bool {
            false
        }
    }

    pub struct Gate;
    impl Gate {
        pub fn begin_closing(&self) {}
        pub fn is_closing(&self) -> bool {
            false
        }
        pub fn try_leave(&self) -> bool {
            true
        }
        pub fn leave_now(&self) {}
    }
    pub static GATE: Gate = Gate;

    pub fn acquire(_message: &str) -> Role {
        Role::Primary(crate::platform::single_instance::InstanceGuard::noop())
    }
    pub fn serve(_on_message: impl Fn(String, Ack) + Send + Sync + 'static) {}
    pub fn send_followup(_message: &str) -> bool {
        false
    }
    pub fn trace(_step: &str) {}
}

pub mod default_fm {
    use std::path::PathBuf;

    pub const CLASSES: &str = "";
    pub const APP_NAME: &str = "Rust Files";

    #[derive(Debug, Clone)]
    pub struct OtherHandler {
        pub command: String,
        pub program: Option<PathBuf>,
        pub program_exists: bool,
    }

    pub fn is_enabled(_classes_root: &str) -> bool {
        false
    }
    pub fn enable(_exe: &str, _classes_root: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn disable(_classes_root: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn heal(_current: &str, _classes_root: &str) -> bool {
        false
    }
    pub fn add_archives(_exe: &str, _classes_root: &str) -> bool {
        false
    }
    pub fn take_over_folders(_exe: &str, _classes_root: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn other_folder_handler(_classes_root: &str) -> Option<OtherHandler> {
        None
    }
    pub fn forwarded_recently(_arg: &str) -> bool {
        false
    }
    pub fn note_forward(_arg: &str) {}
}

pub mod dialog_reg {
    pub const CLASSES: &str = "";
    pub const DLL_NAME: &str = "rustyfiles_dialog.dll";
    pub fn is_enabled(_classes_root: &str) -> bool {
        false
    }
    pub fn any_ours(_classes_root: &str) -> bool {
        false
    }
    pub fn registered_paths(_classes_root: &str) -> Vec<String> {
        Vec::new()
    }
    pub fn point_to(_dll: &str, _classes_root: &str) -> bool {
        false
    }
    pub fn drop_dangling(_classes_root: &str) -> bool {
        false
    }
    pub fn enable(_dll: &str, _classes_root: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn disable(_classes_root: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod explorer_catch {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    #[derive(Debug, Clone)]
    pub struct Caught {
        pub folder: PathBuf,
        pub selected: Option<PathBuf>,
    }

    pub fn quiet_for(_d: Duration) {}
    pub fn set(_on: bool, _found: impl Fn(Caught) + Send + 'static) {}
    pub fn args_for(_c: &Caught) -> Vec<OsString> {
        Vec::new()
    }
}

pub mod engine_guard {
    pub fn not_run_without_shell(_test: &str) -> bool {
        false
    }
    pub fn shell_present() -> bool {
        false
    }
}

pub mod shellhost {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ShellMode {
        Explorer,
        Shellless,
    }
    pub fn ready() -> bool {
        false
    }
    pub fn appcmd() {}
}

pub mod shell_switch {
    use std::path::{Path, PathBuf};

    pub fn guard_next_to(_exe: &Path) -> Option<PathBuf> {
        None
    }
    pub fn is_on(_guard: &Path) -> bool {
        false
    }
    pub fn set(_guard: &Path, _on: bool) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn undo_for_uninstall() -> bool {
        false
    }
}

pub mod settingscat {
    use std::path::Path;
    use std::sync::Arc;

    #[derive(Debug, Clone)]
    pub enum Launch {
        Page(String),
        Control(String),
        Command(String),
        Shell(String),
    }

    impl Launch {
        pub fn encode(&self) -> String {
            match self {
                Launch::Page(p) => format!("page:{p}"),
                Launch::Control(c) => format!("cpl:{c}"),
                Launch::Command(c) => format!("cmd:{c}"),
                Launch::Shell(s) => format!("shell:{s}"),
            }
        }
        pub fn decode(s: &str) -> Option<Launch> {
            let (kind, rest) = s.split_once(':')?;
            if rest.is_empty() {
                return None;
            }
            Some(match kind {
                "page" => Launch::Page(rest.to_string()),
                "cpl" => Launch::Control(rest.to_string()),
                "cmd" => Launch::Command(rest.to_string()),
                "shell" => Launch::Shell(rest.to_string()),
                _ => return None,
            })
        }
        pub fn is_classic(&self) -> bool {
            !matches!(self, Launch::Page(_))
        }
    }

    #[derive(Debug, Clone)]
    pub struct Entry {
        pub name: String,
        pub place: String,
        pub keywords: String,
        pub launch: Launch,
    }

    pub fn get_or_start(_cache_dir: &Path) -> Option<Arc<Vec<Entry>>> {
        None
    }
    pub fn open(_launch: &Launch) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod statepipe {
    use std::time::Duration;

    pub fn serve(_answer: impl Fn() -> String + Send + 'static) -> bool {
        false
    }
    pub fn ask(_wait: Duration) -> Option<String> {
        None
    }
}

pub mod taskbar_autohide {
    use std::path::Path;
    pub fn release(_dir: &Path) {}
}

pub mod taskbar_progress {
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum State {
        None,
        Busy,
        Normal(f32),
        Paused(f32),
        Error(f32),
    }
    pub fn set(_hwnd: isize, _state: State) {}
}

pub mod tasklist {
    use std::path::Path;

    pub struct Task;
    pub fn processes_with_task_windows(_exe: &Path) -> Vec<u32> {
        Vec::new()
    }
}

pub mod desktop {
    pub mod cover {
        pub fn is_cover(_hwnd: isize) -> bool {
            false
        }
    }
}

pub mod dock {
    pub fn foreground_root() -> isize {
        0
    }
    pub mod layout {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum DockEdge {
            Bottom,
            Right,
        }
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
        pub struct Rect {
            pub left: i32,
            pub top: i32,
            pub right: i32,
            pub bottom: i32,
        }
        impl Rect {
            pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
                Self { left, top, right, bottom }
            }
            pub const fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
                Self { left: x, top: y, right: x + w, bottom: y + h }
            }
            pub const fn width(&self) -> i32 {
                self.right - self.left
            }
            pub const fn height(&self) -> i32 {
                self.bottom - self.top
            }
            pub const fn covers(&self, other: &Rect) -> bool {
                self.left <= other.left && self.top <= other.top && self.right >= other.right && self.bottom >= other.bottom
            }
            pub const fn contains(&self, x: i32, y: i32) -> bool {
                x >= self.left && x < self.right && y >= self.top && y < self.bottom
            }
        }
        pub fn set_radius(_r: f32) {}
    }
    pub mod monitors {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum AppsWhere {
            Everywhere,
            WindowMonitor,
        }
        pub fn monitor_of_window(_hwnd: isize) -> Option<isize> {
            None
        }
    }
    pub mod magnify {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum Strength {
            Off,
            Subtle,
            Full,
        }
    }
    pub mod preview {
        pub fn set_size(_px: f32) {}
    }
    pub mod panel {
        pub fn any_button_down() -> bool {
            false
        }
        pub fn cursor() -> Option<(i32, i32)> {
            crate::platform::host::cursor_pos()
        }
        pub fn menu_orphaned(_outside: bool, _front_is_ours: bool, _elapsed_ms: u64) -> bool {
            false
        }
        pub fn show_at(_hwnd: isize, _r: super::layout::Rect) -> bool {
            false
        }
        pub fn hide(_hwnd: isize) {}
    }
    pub mod island {
        pub fn make_popup(_hwnd: isize) -> anyhow::Result<()> {
            Ok(())
        }
        pub fn place(_hwnd: isize, _r: super::layout::Rect) -> bool {
            false
        }
        pub fn raise(_hwnd: isize) {}
    }
    pub mod spring {
        pub fn curve_with(x: f32, _bounce: f32) -> f32 {
            x.clamp(0.0, 1.0)
        }
        pub fn curve(x: f32) -> f32 {
            x.clamp(0.0, 1.0)
        }
    }
    pub mod startlist {
        pub fn compare(a: &str, b: &str, _turkish: bool) -> std::cmp::Ordering {
            rf_core::sort::natural_cmp(a, b)
        }
    }
    pub mod startrecent {
        use std::path::PathBuf;
        pub fn recent_dir() -> Option<PathBuf> {
            None
        }
        pub fn recent_tracking_on() -> bool {
            false
        }
    }
    pub mod startuser {
        pub fn current_sid() -> Option<String> {
            None
        }
    }
}

pub mod glass {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum GlassState {
        Off,
        Starting,
        Running,
        Failed(String),
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum CaptureMode {
        #[default]
        Off,
        Affinity,
        Private,
        Public,
    }
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct LookParams {
        pub frost: f32,
        pub tint: f32,
        pub refraction: f32,
        pub saturation: f32,
    }
    impl LookParams {
        pub const DEFAULT: Self = Self { frost: 52.0, tint: 50.0, refraction: 67.0, saturation: 62.0 };
    }
    pub fn attach(_hwnd: isize, _dark: bool) -> bool {
        false
    }
    pub fn detach(_hwnd: isize) {}
    pub fn state(_hwnd: isize) -> GlassState {
        GlassState::Off
    }
    pub fn set_dark(_hwnd: isize, _dark: bool) {}
    pub fn set_freezable(_hwnd: isize, _freezable: bool) {}
    pub fn capture_mode() -> CaptureMode {
        CaptureMode::Off
    }
    pub fn pointer_over(_hwnd: isize) -> bool {
        false
    }
    pub fn set_look(_params: LookParams) {}
    pub fn set_freeze_when_behind(_on: bool) {}
}

pub mod switcher {
    pub mod activate {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Outcome {
            Activated,
            Flashed,
            Gone,
        }
        pub struct Win32Ops;
        pub fn activate(_ops: &mut Win32Ops, _hwnd: isize) -> Outcome {
            Outcome::Gone
        }
    }
}
pub mod snip {}
pub mod sysstatus {}
pub mod weather {}

pub mod weather_location {
    pub const SETTINGS_PAGE: &str = "";
}

pub mod autoplay {}

pub mod appvolume {
    pub fn wheel_lines() -> u32 {
        3
    }
    pub fn notches_of_lines(lines: f32, lines_per_notch: u32) -> f32 {
        lines / lines_per_notch.max(1) as f32
    }
}

pub mod ethernet {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Outcome {
        Done,
        Declined,
        Failed,
    }
    pub fn set_enabled(_name: &str, _on: bool) -> Outcome {
        Outcome::Failed
    }
}

pub mod jumplist {
    use std::path::Path;

    pub const NEW_WINDOW_ARG: &str = "--new-window";
    pub type Category = (String, Vec<(String, std::path::PathBuf)>);

    pub fn set(_exe: &Path, _tasks: &[(&str, &str)], _categories: &[Category]) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod winkey {}
pub mod keys {
    pub fn left_button_down() -> bool {
        false
    }
    pub fn shifted_char(_vk: u16) -> Option<String> {
        None
    }
}

pub mod lockers {
    use std::path::PathBuf;

    #[derive(Debug, Clone)]
    pub struct Locker {
        pub pid: u32,
        pub name: String,
    }

    pub fn who_holds(_paths: &[PathBuf]) -> anyhow::Result<Vec<Locker>> {
        Ok(Vec::new())
    }
    pub fn can_close(_l: &Locker) -> bool {
        false
    }
    pub fn ask_to_close(_pid: u32) -> usize {
        0
    }
    pub fn end(_pid: u32) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn running(_pid: u32) -> bool {
        false
    }
}

pub mod holders {
    pub fn own_handles_on(_letter: char) -> Vec<String> {
        Vec::new()
    }
}

pub mod libraries {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct Library {
        pub file: PathBuf,
        pub name: String,
        pub folders: Vec<PathBuf>,
        pub default_save: Option<PathBuf>,
    }

    pub fn load(_file: &Path) -> Option<Library> {
        None
    }
    pub fn list() -> Vec<Library> {
        Vec::new()
    }
}

pub mod folder_custom {
    use std::path::Path;

    #[derive(Debug, Clone)]
    pub struct FolderIcon {
        pub file: String,
        pub index: i32,
        pub localized: bool,
    }

    pub fn folder_icon_info(_dir: &Path) -> Option<FolderIcon> {
        None
    }
    pub fn folder_icon(_dir: &Path) -> Option<(String, i32)> {
        None
    }
    pub fn set_folder_icon(_dir: &Path, _icon: Option<(&str, i32)>) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn expand_env(s: &str) -> String {
        s.to_string()
    }
    pub fn pick_icon(_owner: isize, _file: &str, _index: i32) -> Option<(String, i32)> {
        None
    }
}

pub mod picker_uia {
    #[derive(Debug, Clone)]
    pub enum PickerUiaCmd {
        SetName(String),
        Accept,
        Cancel,
    }
    #[derive(Debug, Clone)]
    pub struct PickerUiaConfig {
        pub title: String,
        pub edit_label: String,
        pub ok_label: String,
        pub cancel_label: String,
        pub initial_name: String,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PickerPart {
        Name,
        Accept,
        Cancel,
    }
    pub struct PickerUiaHandle;
    impl PickerUiaHandle {
        pub fn focus_changed(&self, _part: PickerPart) {}
        pub fn set_bounds(&self, _part: PickerPart, _rect: (i32, i32, i32, i32)) {}
        pub fn set_name(&self, _name: &str) {}
    }
    pub fn attach(_hwnd: isize, _cfg: PickerUiaConfig, _on_cmd: impl Fn(PickerUiaCmd) + Send + Sync + 'static) -> Option<PickerUiaHandle> {
        None
    }
}

pub mod ownfolder {
    pub fn leave() -> Option<std::path::PathBuf> {
        None
    }
}

pub mod neighbours {
    use std::path::Path;

    pub const ARG: &str = "--open-with-folder";
    pub fn helper_main() -> i32 {
        0
    }
    pub fn launch(_path: &Path, _property: &str, _ascending: bool) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod activate {}

pub mod wide {
    use std::ffi::OsStr;

    pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().to_string_lossy().encode_utf16().chain([0]).collect()
    }
}
