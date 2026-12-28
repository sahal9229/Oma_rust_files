//! Desktop shell actions, known XDG folders, open rules, editors, file metadata, hashing, and
//! localization helpers routed to `rf_linux::LinuxPlatform`.

pub mod shell {
    use std::path::{Path, PathBuf};

    use rf_platform::PlatformShell as _;

    pub fn ensure_com() {}
    pub fn mark_ui_thread() {}
    pub fn suppress_critical_error_dialogs() {}
    pub fn note_recent(_path: &Path) {}
    pub fn notify_updated(_dir: &Path) {}
    pub fn set_terminal(_program: &str, _profile: &str) {}
    pub fn is_windows_terminal(_program: &str) -> bool {
        false
    }

    pub fn open(path: &Path) -> anyhow::Result<()> {
        rf_linux::LinuxPlatform.open_path(path)
    }

    pub fn open_with(path: &Path) -> anyhow::Result<()> {
        if let Some(app) = rf_linux::shell::default_app_for_path(path) {
            return rf_linux::shell::launch_desktop_app(&app, &[path.to_path_buf()]);
        }
        rf_linux::LinuxPlatform.open_path(path)
    }

    pub fn open_with_dialog(_owner: isize, path: &Path) -> anyhow::Result<()> {
        open_with(path)
    }

    pub fn properties(path: &Path) -> anyhow::Result<()> {
        rf_linux::LinuxPlatform.show_properties(&[path.to_path_buf()])
    }

    pub fn open_terminal(dir: &Path) -> anyhow::Result<()> {
        rf_linux::LinuxPlatform.open_terminal(dir)
    }

    pub fn open_terminal_admin(dir: &Path) -> anyhow::Result<()> {
        rf_linux::LinuxPlatform.open_terminal(dir)
    }

    pub fn resolve_shell_path(s: &str) -> Option<PathBuf> {
        let p = Path::new(s);
        p.exists().then(|| p.to_path_buf())
    }
}

pub mod known {
    use std::path::PathBuf;

    use rf_platform::{KnownFolderKind, PlatformShell as _};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum KnownFolder {
        Desktop,
        Downloads,
        Documents,
        Pictures,
        Music,
        Videos,
        Profile,
    }

    impl KnownFolder {
        pub const PINNED_DEFAULTS: [KnownFolder; 6] = [
            KnownFolder::Desktop,
            KnownFolder::Downloads,
            KnownFolder::Documents,
            KnownFolder::Pictures,
            KnownFolder::Music,
            KnownFolder::Videos,
        ];

        pub fn title(self) -> &'static str {
            match self {
                KnownFolder::Desktop => "Masaüstü",
                KnownFolder::Downloads => "İndirilenler",
                KnownFolder::Documents => "Belgeler",
                KnownFolder::Pictures => "Resimler",
                KnownFolder::Music => "Müzik",
                KnownFolder::Videos => "Videolar",
                KnownFolder::Profile => "Kullanıcı",
            }
        }

        pub fn this_pc_name(self) -> &'static str {
            self.title()
        }

        pub fn path(self) -> Option<PathBuf> {
            let kind = match self {
                KnownFolder::Desktop => KnownFolderKind::Desktop,
                KnownFolder::Downloads => KnownFolderKind::Downloads,
                KnownFolder::Documents => KnownFolderKind::Documents,
                KnownFolder::Pictures => KnownFolderKind::Pictures,
                KnownFolder::Music => KnownFolderKind::Music,
                KnownFolder::Videos => KnownFolderKind::Videos,
                KnownFolder::Profile => KnownFolderKind::Home,
            };
            rf_linux::LinuxPlatform
                .known_folders()
                .into_iter()
                .find(|kf| kf.kind == kind)
                .map(|kf| kf.path)
        }
    }

    pub fn known_folders() -> Vec<(KnownFolder, PathBuf)> {
        rf_linux::LinuxPlatform
            .known_folders()
            .into_iter()
            .filter_map(|kf| {
                let kind = match kf.kind {
                    KnownFolderKind::Desktop => KnownFolder::Desktop,
                    KnownFolderKind::Downloads => KnownFolder::Downloads,
                    KnownFolderKind::Documents => KnownFolder::Documents,
                    KnownFolderKind::Pictures => KnownFolder::Pictures,
                    KnownFolderKind::Music => KnownFolder::Music,
                    KnownFolderKind::Videos => KnownFolder::Videos,
                    KnownFolderKind::Home => KnownFolder::Profile,
                };
                Some((kind, kf.path))
            })
            .collect()
    }
}

pub use known::known_folders;

pub mod openrules {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::{Arc, OnceLock};

    use parking_lot::RwLock;
    use rf_core::openrules::OpenRule;

    fn store() -> &'static RwLock<Arc<Vec<OpenRule>>> {
        static RULES: OnceLock<RwLock<Arc<Vec<OpenRule>>>> = OnceLock::new();
        RULES.get_or_init(|| RwLock::new(Arc::new(Vec::new())))
    }

    pub fn set(rules: Vec<OpenRule>) {
        *store().write() = Arc::new(rules);
    }

    pub fn rules() -> Arc<Vec<OpenRule>> {
        store().read().clone()
    }

    pub fn programs_for(path: &Path) -> Vec<String> {
        let _ = path;
        Vec::new()
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Opened {
        Default,
        With(String),
        Fallback { program: String, error: String },
    }

    pub fn open(path: &Path) -> anyhow::Result<Opened> {
        super::shell::open(path)?;
        Ok(Opened::Default)
    }

    pub fn open_in_order(path: &Path, _key: rf_core::sort::SortKey, _ascending: bool) -> anyhow::Result<Opened> {
        open(path)
    }

    pub fn open_many(files: Vec<std::path::PathBuf>) {
        for f in files {
            let _ = open(&f);
        }
    }

    pub fn open_in(program: &str, file: &Path) -> anyhow::Result<()> {
        use rf_platform::PlatformShell as _;
        if program.ends_with(".desktop") {
            return rf_linux::LinuxPlatform.open_with(file, program);
        }
        Command::new(program)
            .arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
}

pub mod editors {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct Editor {
        pub name: &'static str,
        pub exe: PathBuf,
    }

    const KNOWN: [(&str, &str); 6] = [
        ("VS Code", "code"),
        ("Zed", "zeditor"),
        ("Cursor", "cursor"),
        ("Neovim", "nvim"),
        ("Helix", "hx"),
        ("Nano", "nano"),
    ];

    pub fn registered_program(_name: &str, exe: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        std::env::split_paths(&path_var).map(|d| d.join(exe)).find(|p| p.is_file())
    }

    pub fn installed() -> Vec<Editor> {
        KNOWN
            .iter()
            .filter_map(|&(name, bin)| registered_program(name, bin).map(|exe| Editor { name, exe }))
            .collect()
    }

    pub fn peek() -> (Vec<Editor>, bool) {
        (installed(), true)
    }

    pub fn refresh() -> bool {
        false
    }

    pub fn name_of<'a>(list: &'a [Editor], exe: &Path) -> Option<&'static str> {
        list.iter().find(|e| e.exe == exe).map(|e| e.name)
    }
}

pub mod apps {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct App {
        pub name: String,
        pub id: String,
    }

    impl App {
        pub fn parsing(&self) -> String {
            self.id.clone()
        }
    }

    pub fn list() -> anyhow::Result<Vec<App>> {
        Ok(rf_linux::shell::discover_desktop_apps()
            .into_iter()
            .map(|a| App { name: a.name, id: a.id })
            .collect())
    }

    pub fn launch(app: &App) -> anyhow::Result<()> {
        if let Some(desktop) = rf_linux::shell::discover_desktop_apps().into_iter().find(|a| a.id == app.id) {
            return rf_linux::shell::launch_desktop_app(&desktop, &[]);
        }
        if app.id.ends_with(".desktop") {
            std::process::Command::new("gtk-launch").arg(&app.id).spawn()?;
            return Ok(());
        }
        std::process::Command::new(&app.id).spawn()?;
        Ok(())
    }
}

pub mod apppkg {
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        Msix,
        MsixBundle,
        Apk,
        Ipa,
        Nuget,
    }

    #[derive(Debug, Clone, Default)]
    pub struct AppInfo {
        pub name: Option<String>,
        pub id: Option<String>,
        pub version: Option<String>,
        pub publisher: Option<String>,
        pub arch: Vec<String>,
        pub min_os: Option<String>,
        pub permissions: usize,
        pub description: Option<String>,
        pub icon_png: Option<Vec<u8>>,
    }

    pub fn kind_of(path: &Path) -> Option<Kind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "apk" => Some(Kind::Apk),
            "ipa" => Some(Kind::Ipa),
            "nupkg" => Some(Kind::Nuget),
            "msix" => Some(Kind::Msix),
            "msixbundle" => Some(Kind::MsixBundle),
            _ => None,
        }
    }

    pub fn info(_path: &Path) -> Option<(Kind, AppInfo)> {
        None
    }

    pub fn icon(bytes: &[u8], max: u32) -> Option<crate::platform::thumbs::Bgra> {
        let img = image::load_from_memory(bytes).ok()?.thumbnail(max, max).to_rgba8();
        let (w, h) = img.dimensions();
        let mut data = img.into_raw();
        for p in data.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
        Some(crate::platform::thumbs::Bgra { width: w, height: h, data })
    }
}

pub mod fileinfo {
    use std::path::Path;

    pub const ARCHIVE: u32 = 0x20;
    pub const NOT_INDEXED: u32 = 0x2000;
    pub const COMPRESSED: u32 = 0x800;
    pub const ENCRYPTED: u32 = 0x4000;

    #[derive(Debug, Clone, Default)]
    pub struct Info {
        pub is_dir: bool,
        pub size: u64,
        pub size_on_disk: Option<u64>,
        pub created_ms: i64,
        pub modified_ms: i64,
        pub accessed_ms: i64,
        pub attrs: u32,
        pub opens_with: Option<String>,
    }

    pub fn info(path: &Path) -> std::io::Result<Info> {
        let m = std::fs::metadata(path)?;
        let accessed_ms = m
            .accessed()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as i64);
        Ok(Info {
            is_dir: m.is_dir(),
            size: m.len(),
            size_on_disk: Some(m.len()),
            created_ms: crate::platform::host::created_ms(&m),
            modified_ms: crate::platform::host::modified_ms(&m),
            accessed_ms,
            attrs: crate::platform::host::file_attributes(path, &m),
            opens_with: if m.is_dir() { None } else { opens_with(path) },
        })
    }

    pub fn opens_with(path: &Path) -> Option<String> {
        rf_linux::shell::default_app_for_path(path).map(|a| a.name)
    }

    pub fn zone_blocked(_path: &Path) -> bool {
        false
    }

    pub fn streams(_path: &Path) -> Vec<(String, u64)> {
        Vec::new()
    }

    pub fn mark_downloaded(_path: &Path, _from: &str) -> std::io::Result<()> {
        Ok(())
    }

    pub fn unblock(_path: &Path) -> std::io::Result<()> {
        Ok(())
    }

    pub fn set_attrs(_path: &Path, _set: u32, _clear: u32) -> std::io::Result<()> {
        Ok(())
    }

    pub fn set_attrs_tree(_dir: &Path, _set: u32, _clear: u32, _cancel: &dyn Fn() -> bool) -> std::io::Result<usize> {
        Ok(0)
    }

    pub fn set_compressed(_path: &Path, _on: bool) -> std::io::Result<()> {
        Ok(())
    }

    pub fn set_encrypted(_path: &Path, _on: bool) -> std::io::Result<()> {
        Ok(())
    }

    pub fn share_of(_dir: &Path) -> Option<String> {
        None
    }

    pub fn volume_caps(_path: &Path) -> (bool, bool) {
        (false, false)
    }
}

pub mod fileactions {
    use std::path::{Path, PathBuf};

    pub fn is_image(p: &Path) -> bool {
        matches!(
            p.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
            Some("png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "avif" | "jxl" | "tiff" | "tif")
        )
    }

    pub fn is_font(p: &Path) -> bool {
        matches!(
            p.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
            Some("ttf" | "otf" | "ttc" | "woff" | "woff2")
        )
    }

    pub fn is_runnable(p: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            p.metadata().is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        }
        #[cfg(not(unix))]
        {
            let _ = p;
            false
        }
    }

    pub fn is_msi(p: &Path) -> bool {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("msi"))
    }

    pub fn is_disk_image(p: &Path) -> bool {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("iso"))
    }

    pub fn has_verb(_p: &Path, _verb: &str) -> bool {
        false
    }

    pub fn has_drop_handler(_p: &Path) -> bool {
        false
    }

    pub fn set_wallpaper(path: &Path) -> anyhow::Result<()> {
        if std::process::Command::new("swww").arg("img").arg(path).status().is_ok_and(|s| s.success()) {
            return Ok(());
        }
        if std::process::Command::new("hyprctl")
            .args(["hyprpaper", "wallpaper", &format!(",{}", path.display())])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
        anyhow::bail!("Hyprland wallpaper setter can be configured via swww or hyprpaper")
    }

    pub fn install_font_for_user(path: &Path) -> anyhow::Result<PathBuf> {
        let dir = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("fonts");
        std::fs::create_dir_all(&dir)?;
        let dst = dir.join(path.file_name().unwrap_or_default());
        std::fs::copy(path, &dst)?;
        let _ = std::process::Command::new("fc-cache").arg("-f").spawn();
        Ok(dst)
    }
}

pub mod localized {
    use std::path::Path;
    use std::sync::Arc;

    pub fn folder_label(_dir: &Path, _attrs: Option<u32>) -> Option<Arc<str>> {
        None
    }

    pub fn label_if_known(_dir: &Path) -> Option<Arc<str>> {
        None
    }

    pub fn is_known(_dir: &Path) -> bool {
        false
    }

    pub fn warm<I: IntoIterator<Item = std::path::PathBuf>>(_dirs: I) -> usize {
        0
    }

    pub fn is_network(p: &Path) -> bool {
        crate::platform::drives::is_network_path(p)
    }

    pub fn expand_env(s: &str) -> String {
        s.to_string()
    }
}

pub mod datefmt {
    use chrono::{DateTime, Local};

    pub fn short_date_time(dt: &DateTime<Local>) -> Option<String> {
        Some(dt.format("%Y-%m-%d %H:%M").to_string())
    }

    pub fn short_date(dt: &DateTime<Local>) -> Option<String> {
        Some(dt.format("%Y-%m-%d").to_string())
    }
}

pub mod collate {
    use std::cmp::Ordering;

    pub fn compare_chars(a: char, b: char) -> Ordering {
        let la = a.to_lowercase().to_string();
        let lb = b.to_lowercase().to_string();
        la.cmp(&lb).then_with(|| a.cmp(&b))
    }

    pub fn compare_strs(a: &str, b: &str) -> Ordering {
        a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
    }
}

pub mod hash {
    use std::io::Read;
    use std::path::Path;

    use md5::Md5;
    use sha2::{Digest, Sha256, Sha512};

    #[derive(Debug, Clone, Default)]
    pub struct Hashes {
        pub md5: String,
        pub sha1: String,
        pub sha256: String,
        pub sha384: String,
        pub sha512: String,
        pub crc32: String,
        pub size: u64,
    }

    #[derive(Debug)]
    pub struct Cancelled;

    impl std::fmt::Display for Cancelled {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Cancelled")
        }
    }

    impl std::error::Error for Cancelled {}

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn compute(
        path: &Path,
        progress: &mut dyn FnMut(u64, u64),
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<Hashes> {
        let f = std::fs::File::open(path)?;
        let total = f.metadata()?.len();
        let mut r = std::io::BufReader::new(f);
        let mut buf = [0u8; 64 * 1024];
        let mut done = 0u64;
        let mut md5 = Md5::new();
        let mut s1 = sha1::Sha1::new();
        let mut s256 = Sha256::new();
        let mut s384 = sha2::Sha384::new();
        let mut s512 = Sha512::new();
        let mut crc = crc32fast::Hasher::new();
        loop {
            if cancelled() {
                return Err(Cancelled.into());
            }
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            md5.update(chunk);
            s1.update(chunk);
            s256.update(chunk);
            s384.update(chunk);
            s512.update(chunk);
            crc.update(chunk);
            done += n as u64;
            progress(done, total);
        }
        Ok(Hashes {
            md5: hex(&md5.finalize()),
            sha1: hex(&s1.finalize()),
            sha256: hex(&s256.finalize()),
            sha384: hex(&s384.finalize()),
            sha512: hex(&s512.finalize()),
            crc32: format!("{:08x}", crc.finalize()),
            size: done,
        })
    }
}

pub mod encoding {
    pub fn decode_text(raw: &[u8]) -> String {
        String::from_utf8_lossy(raw).into_owned()
    }

    pub fn user_locale_is_turkish() -> bool {
        std::env::var("LANG").is_ok_and(|l| l.starts_with("tr"))
    }
}

pub mod complete {
    use std::path::PathBuf;

    pub fn completable(p: &str) -> bool {
        p.starts_with('/') || p.starts_with('~')
    }

    pub fn complete_dirs(input: &str, limit: usize, include_hidden: bool) -> Vec<PathBuf> {
        let p = PathBuf::from(input);
        let (parent, prefix) = if input.ends_with('/') {
            (p.as_path(), "")
        } else {
            (p.parent().unwrap_or(std::path::Path::new("/")), p.file_name().and_then(|n| n.to_str()).unwrap_or(""))
        };
        let Ok(rd) = std::fs::read_dir(parent) else { return Vec::new() };
        let pref = prefix.to_lowercase();
        let mut out = Vec::new();
        for ent in rd.flatten() {
            if !ent.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = ent.file_name().to_string_lossy().into_owned();
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            if name.to_lowercase().starts_with(&pref) {
                out.push(ent.path());
                if out.len() >= limit {
                    break;
                }
            }
        }
        out.sort();
        out
    }
}

pub mod runcmd {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct Found {
        pub exe: PathBuf,
        pub args: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Started {
        Yes,
        Declined,
        Pending,
        Failed(String),
    }

    pub fn find(_readings: &[rf_core::addrcmd::CommandLine], _work_dir: &Path) -> Option<Found> {
        None
    }

    pub fn start(found: &Found, work_dir: &Path) -> Started {
        match std::process::Command::new(&found.exe).current_dir(work_dir).spawn() {
            Ok(_) => Started::Yes,
            Err(e) => Started::Failed(e.to_string()),
        }
    }
}

pub mod runfind {
    use std::path::{Path, PathBuf};

    pub fn search_dirs() -> Vec<PathBuf> {
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default()
    }

    pub fn is_program_file(p: &Path) -> bool {
        super::fileactions::is_runnable(p)
    }

    pub fn find(readings: &[rf_core::addrcmd::CommandLine], _work_dir: &Path) -> Option<super::runcmd::Found> {
        for r in readings {
            let p = Path::new(&r.program);
            let exe = if p.is_absolute() && p.is_file() {
                Some(p.to_path_buf())
            } else {
                search_dirs().into_iter().map(|d| d.join(&r.program)).find(|cand| is_program_file(cand))
            };
            if let Some(exe) = exe {
                return Some(super::runcmd::Found { exe, args: r.args.clone() });
            }
        }
        None
    }
}

pub mod wt_profiles {
    #[derive(Debug, Clone)]
    pub struct Profile {
        pub name: String,
        pub id: String,
        pub icon: Option<crate::platform::thumbs::Bgra>,
    }

    pub fn profiles(_px: u32) -> Vec<Profile> {
        Vec::new()
    }
}
