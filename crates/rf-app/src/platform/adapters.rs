//! Clean typed adapters for Phase 3.3-3.4 features (`thumbs`, `ctxmenu`, `dnd`, `clipboard`,
//! `look`, `preview_host`, etc.) and secondary OS inspectors (`git`, `elf`, `diskusage`, etc.).

pub mod thumbs {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Debug, Clone)]
    pub struct Bgra {
        pub width: u32,
        pub height: u32,
        pub data: Vec<u8>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        Icon,
        Thumbnail,
        ThumbnailOnly,
    }

    pub fn has_provider(_ext: &str) -> bool {
        false
    }
    pub fn keep_gdiplus_alive() {}
    pub fn set_video_thumbnail(_f: fn(&Path, u32) -> Option<Bgra>) {}

    pub fn get_image(path: &Path, size: u32, kind: Kind) -> anyhow::Result<Bgra> {
        if let Some(bgra) = picture_only(path, size) {
            return Ok(bgra);
        }
        if matches!(kind, Kind::ThumbnailOnly) {
            anyhow::bail!("no thumbnail for {}", path.display())
        }
        anyhow::bail!("shell icon lookup scheduled for Phase 3.4: {}", path.display())
    }

    pub fn picture_only(path: &Path, size: u32) -> Option<Bgra> {
        let img = image::open(path).ok()?.thumbnail(size.max(16), size.max(16)).to_rgba8();
        let (width, height) = img.dimensions();
        let mut data = img.into_raw();
        for px in data.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some(Bgra { width, height, data })
    }

    pub fn folder_has_own_icon(_attrs: u32) -> bool {
        false
    }

    pub fn has_unique_icon(_ext: &str) -> bool {
        false
    }

    #[derive(Debug, Clone)]
    pub struct Request {
        pub key: u64,
        pub path: PathBuf,
        pub size: u32,
        pub kind: Kind,
        pub urgent: bool,
        pub fit: Option<u32>,
    }

    impl Request {
        pub fn new(key: u64, path: PathBuf, size: u32, kind: Kind) -> Self {
            Self { key, path, size, kind, urgent: false, fit: None }
        }
    }

    #[derive(Debug, Clone)]
    pub struct Response {
        pub key: u64,
        pub image: Option<Arc<Bgra>>,
        pub dropped: bool,
        pub waited: std::time::Duration,
        pub took: std::time::Duration,
        pub urgent: bool,
    }

    pub struct ThumbPool {
        tx: crossbeam_channel::Sender<Request>,
        dropped: Arc<AtomicBool>,
    }

    impl ThumbPool {
        pub fn new(workers: usize, on_done: impl Fn(Response) + Send + Sync + 'static) -> Self {
            let (tx, rx) = crossbeam_channel::unbounded::<Request>();
            let on_done = Arc::new(on_done);
            let dropped = Arc::new(AtomicBool::new(false));
            for _ in 0..workers.clamp(1, 4) {
                let rx = rx.clone();
                let on_done = on_done.clone();
                let dropped = dropped.clone();
                std::thread::Builder::new()
                    .name("rf-linux-thumb".into())
                    .spawn(move || {
                        while let Ok(req) = rx.recv() {
                            if dropped.load(Ordering::Relaxed) {
                                break;
                            }
                            let t0 = std::time::Instant::now();
                            let img = get_image(&req.path, req.fit.unwrap_or(req.size), req.kind).ok().map(Arc::new);
                            on_done(Response {
                                key: req.key,
                                image: img,
                                dropped: false,
                                waited: std::time::Duration::ZERO,
                                took: t0.elapsed(),
                                urgent: req.urgent,
                            });
                        }
                    })
                    .ok();
            }
            Self { tx, dropped }
        }

        pub fn request(&self, req: Request) {
            let _ = self.tx.send(req);
        }

        pub fn clear(&self) {
            self.dropped.store(false, Ordering::Relaxed);
        }
    }
}

pub mod thumb_disk {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    pub const DEFAULT_LIMIT_MB: u64 = 512;
    pub const MAX_PX: u32 = 512;
    pub const MIN_COST: std::time::Duration = std::time::Duration::from_millis(2);

    pub struct Key;
    pub struct Store;

    pub fn configure(_dir: Option<PathBuf>, _enabled: bool, _limit_mb: u64) {}
    pub fn store() -> Option<Arc<Store>> {
        None
    }
    pub fn usage() -> Option<(u64, u64)> {
        None
    }
    pub fn clear_async(_dir: Option<PathBuf>) {}
}

pub mod ctxmenu {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MenuOutcome {
        Dismissed,
        Rename,
        Invoked(String),
        Custom(u32),
        OpenLocation(PathBuf),
    }

    #[derive(Debug, Clone)]
    pub struct ExtraItem {
        pub id: u32,
        pub label: String,
        pub enabled: bool,
    }

    #[derive(Debug, Clone)]
    pub enum ShellTarget {
        Items(Vec<PathBuf>),
        One(PathBuf),
        Background(PathBuf),
    }

    #[derive(Debug, Clone)]
    pub struct ShellIcon {
        pub width: u32,
        pub height: u32,
        pub bgra: Vec<u8>,
        pub monochrome: bool,
    }

    #[derive(Debug, Clone)]
    pub struct ShellItem {
        pub id: u32,
        pub label: String,
        pub hint: Option<String>,
        pub mnemonic: Option<char>,
        pub verb: String,
        pub icon: Option<ShellIcon>,
        pub enabled: bool,
        pub separator: bool,
        pub children: Vec<ShellItem>,
        pub deferred: Option<u8>,
    }

    pub const MAX_DEFERRED: usize = 4;

    static NEXT_SESSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    static SESSIONS: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<u64, std::collections::HashMap<u32, (String, Vec<PathBuf>)>>>> =
        std::sync::OnceLock::new();

    fn sessions() -> &'static parking_lot::Mutex<std::collections::HashMap<u64, std::collections::HashMap<u32, (String, Vec<PathBuf>)>>> {
        SESSIONS.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
    }

    pub fn show_for_items(_owner: isize, _items: &[PathBuf], _screen: (i32, i32), _extended: bool, _extra: &[ExtraItem]) -> anyhow::Result<MenuOutcome> {
        Ok(MenuOutcome::Dismissed)
    }
    pub fn show_for_one(_owner: isize, _item: &Path, _screen: (i32, i32), _extended: bool, _extra: &[ExtraItem]) -> anyhow::Result<MenuOutcome> {
        Ok(MenuOutcome::Dismissed)
    }
    pub fn show_for_background(_owner: isize, _dir: &Path, _screen: (i32, i32), _extended: bool, _extra: &[ExtraItem]) -> anyhow::Result<MenuOutcome> {
        Ok(MenuOutcome::Dismissed)
    }
    pub fn build(_owner: isize, target: &ShellTarget, _extended: bool) -> anyhow::Result<(u64, Vec<ShellItem>)> {
        build_deferring(_owner, target)
    }
    pub fn build_deferring(_owner: isize, target: &ShellTarget) -> anyhow::Result<(u64, Vec<ShellItem>)> {
        let paths: Vec<PathBuf> = match target {
            ShellTarget::One(p) => vec![p.clone()],
            ShellTarget::Items(v) => v.clone(),
            ShellTarget::Background(_) => return Ok((0, Vec::new())),
        };
        let Some(first) = paths.first() else {
            return Ok((0, Vec::new()));
        };
        let apps = rf_linux::shell::apps_for_path(first);
        if apps.is_empty() {
            return Ok((0, Vec::new()));
        }
        let sid = NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut actions = std::collections::HashMap::new();
        let mut children = Vec::with_capacity(apps.len() + 2);
        for (i, app) in apps.into_iter().take(12).enumerate() {
            let id = (i + 1) as u32;
            actions.insert(id, (app.id.clone(), paths.clone()));
            children.push(ShellItem {
                id,
                label: app.name,
                hint: None,
                mnemonic: None,
                verb: "open-desktop".into(),
                icon: None,
                enabled: true,
                separator: false,
                children: Vec::new(),
                deferred: None,
            });
        }
        children.push(ShellItem {
            id: 0,
            label: String::new(),
            hint: None,
            mnemonic: None,
            verb: String::new(),
            icon: None,
            enabled: false,
            separator: true,
            children: Vec::new(),
            deferred: None,
        });
        children.push(ShellItem {
            id: 9000,
            label: crate::t!("Varsayılan uygulamayla aç").into(),
            hint: None,
            mnemonic: None,
            verb: "openas".into(),
            icon: None,
            enabled: true,
            separator: false,
            children: Vec::new(),
            deferred: None,
        });
        sessions().lock().insert(sid, actions);
        let top = ShellItem {
            id: 0,
            label: crate::t!("Şununla aç").into(),
            hint: None,
            mnemonic: None,
            verb: String::new(),
            icon: None,
            enabled: true,
            separator: false,
            children,
            deferred: None,
        };
        Ok((sid, vec![top]))
    }
    pub fn fill_deferred(_session: u64) -> anyhow::Result<Vec<(u8, Vec<ShellItem>)>> {
        Ok(Vec::new())
    }
    pub fn invoke(_owner: isize, session: u64, id: u32, _screen: (i32, i32)) -> anyhow::Result<MenuOutcome> {
        use rf_platform::PlatformShell as _;
        let entry = sessions().lock().get(&session).and_then(|m| m.get(&id).cloned());
        if let Some((app_id, paths)) = entry {
            let apps = rf_linux::shell::discover_desktop_apps();
            if let Some(app) = apps.into_iter().find(|a| a.id == app_id) {
                rf_linux::shell::launch_desktop_app(&app, &paths)?;
            } else if let Some(first) = paths.first() {
                rf_linux::LinuxPlatform.open_with(first, &app_id)?;
            }
            return Ok(MenuOutcome::Invoked(app_id));
        }
        Ok(MenuOutcome::Dismissed)
    }
    pub fn release(session: u64) {
        if session != 0 {
            sessions().lock().remove(&session);
        }
    }
    pub fn invoke_verb(_owner: isize, target: &ShellTarget, verb: &str, _screen: (i32, i32)) -> anyhow::Result<()> {
        if verb.eq_ignore_ascii_case("open") {
            let first = match target {
                ShellTarget::One(p) => Some(p),
                ShellTarget::Items(v) => v.first(),
                ShellTarget::Background(d) => Some(d),
            };
            if let Some(p) = first {
                crate::platform::shell::open(p)?;
            }
        }
        Ok(())
    }
    pub fn invoke_default(_owner: isize, target: &ShellTarget) -> anyhow::Result<()> {
        if let ShellTarget::One(p) = target {
            crate::platform::shell::open(p)?;
        }
        Ok(())
    }
    pub fn parse_label(raw: &str) -> (String, Option<String>, Option<char>) {
        (raw.replace('&', ""), None, None)
    }
    pub fn show_simple(_owner: isize, _screen: (i32, i32), _items: &[ExtraItem]) -> Option<u32> {
        None
    }
}

pub mod dnd {
    use std::path::{Path, PathBuf};

    use crate::platform::fileops::Transfer;

    static OUR_DRAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    #[derive(Debug, Clone, Copy, Default)]
    pub struct DropEffect(pub u32);

    pub fn data_object(_items: &[PathBuf]) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn drag_out(_owner: isize, _ui_thread: u32, _items: &[PathBuf]) -> anyhow::Result<DropEffect> {
        Ok(DropEffect(0))
    }
    pub fn drag_out_copy_only(_owner: isize, _ui_thread: u32, _items: &[PathBuf]) -> anyhow::Result<DropEffect> {
        Ok(DropEffect(0))
    }
    pub fn drag_asked() {
        OUR_DRAG.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn drag_ended() {
        OUR_DRAG.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn our_drag_running() -> bool {
        OUR_DRAG.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn sweep_drag_images() {}
    pub fn set_plain_drag(_kind: u8) {}
    pub fn parse_uri_list(raw: &str) -> Vec<PathBuf> {
        rf_linux::shell::decode_uri_list(raw)
    }
    pub fn default_transfer(sources: &[PathBuf], dest_dir: &Path, ctrl: bool, shift: bool) -> Transfer {
        if shift {
            return Transfer::Move;
        }
        if ctrl {
            return Transfer::Copy;
        }
        if sources.first().is_some_and(|s| rf_linux::shell::same_filesystem(s, dest_dir)) {
            Transfer::Move
        } else {
            Transfer::Copy
        }
    }
    pub fn is_invalid_drop(sources: &[PathBuf], dest_dir: &Path) -> bool {
        sources.iter().any(|s| s == dest_dir || dest_dir.starts_with(s))
    }
    pub fn is_invalid_drop_as(sources: &[PathBuf], dest_dir: &Path, _kind: Transfer) -> bool {
        is_invalid_drop(sources, dest_dir)
    }
}

pub mod vfiles {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Clash {
        KeepBoth,
        Skip,
        Replace,
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct Progress<'a> {
        pub bytes: (u64, u64),
        pub files: (usize, usize),
        pub current: Option<&'a str>,
    }

    #[derive(Debug, Clone, Default)]
    pub struct Pasted {
        pub arrived: Vec<PathBuf>,
        pub failed: usize,
        pub first_error: Option<String>,
        pub cancelled: bool,
    }

    pub fn clipboard_has() -> bool {
        false
    }
    pub fn clipboard_clashes(_dest: &Path) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }
    pub fn paste_clipboard_with(_dest: &Path, _clash: Clash, _progress: &mut dyn FnMut(Progress), _cancel: &AtomicBool) -> anyhow::Result<Pasted> {
        Ok(Pasted::default())
    }
    pub fn drag_paths(_data: *mut std::ffi::c_void, _fetch: bool) -> Option<Vec<PathBuf>> {
        None
    }
    pub fn keep_dropped(paths: Vec<PathBuf>) -> Vec<PathBuf> {
        paths
    }
}

pub mod clipboard {
    use std::path::PathBuf;

    use rf_platform::PlatformShell as _;

    use crate::platform::fileops::Transfer;

    #[derive(Debug, Clone)]
    pub enum Content {
        Png(Vec<u8>),
        Rgba { w: u32, h: u32, rgba: Vec<u8> },
        Text(String),
    }

    pub fn clear(_owner: isize) -> anyhow::Result<()> {
        rf_linux::shell::clipboard_clear()
    }
    pub fn sequence() -> u32 {
        rf_linux::shell::clipboard_sequence()
    }
    pub fn set_files(_owner: isize, paths: &[PathBuf], kind: Transfer) -> anyhow::Result<()> {
        rf_linux::LinuxPlatform.clipboard_copy_files(paths, kind == Transfer::Move)
    }
    pub fn has_files() -> bool {
        rf_linux::shell::clipboard_has_files()
    }
    pub fn can_paste() -> bool {
        has_files() || rf_linux::shell::clipboard_get_png().is_some() || rf_linux::shell::clipboard_get_text().is_some()
    }
    pub fn get_content(_owner: isize) -> anyhow::Result<Option<Content>> {
        if let Some(png) = rf_linux::shell::clipboard_get_png() {
            return Ok(Some(Content::Png(png)));
        }
        if let Some(text) = rf_linux::shell::clipboard_get_text() {
            return Ok(Some(Content::Text(text)));
        }
        Ok(None)
    }
    pub fn get_files(_owner: isize) -> anyhow::Result<Option<(Vec<PathBuf>, Transfer)>> {
        let Some(cf) = rf_linux::LinuxPlatform.clipboard_get_files()? else {
            return Ok(None);
        };
        let kind = if cf.cut { Transfer::Move } else { Transfer::Copy };
        Ok(Some((cf.paths, kind)))
    }
    pub fn set_image(_owner: isize, _w: u32, _h: u32, _rgba: &[u8], png: &[u8]) -> anyhow::Result<()> {
        rf_linux::shell::clipboard_set_png(png)
    }
}

pub mod look {
    pub mod decode {
        use std::path::Path;

        use image::GenericImageView;

        use crate::platform::thumbs::Bgra;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum DecodedSource {
            Image,
            WindowsCodec,
            EmbeddedJpeg,
            ShellThumbnail,
            ShellImage,
        }

        pub struct Decoded {
            pub source: DecodedSource,
            pub frames: Vec<(Bgra, u32)>,
            pub orientation: u8,
            pub exif: Vec<(String, String)>,
            pub width: u32,
            pub height: u32,
        }

        pub fn is_raw(ext: &str) -> bool {
            matches!(
                ext,
                "arw" | "cr2" | "cr3" | "crw" | "dng" | "erf" | "kdc" | "mef" | "mos" | "mrw" | "nef" | "nrw" | "orf" | "pef"
                    | "raf" | "raw" | "rw2" | "rwl" | "sr2" | "srf" | "srw" | "x3f"
            )
        }

        pub fn decode_raw_preview(_path: &Path, _max_side: u32) -> Option<Decoded> {
            None
        }

        pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
            image::image_dimensions(path).ok()
        }

        pub fn decode_full(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
            let img = image::open(path)?;
            let (orig_w, orig_h) = img.dimensions();
            let resized = if orig_w > max_side || orig_h > max_side {
                img.thumbnail(max_side, max_side)
            } else {
                img
            };
            let rgba = resized.to_rgba8();
            let (w, h) = rgba.dimensions();
            let mut data = rgba.into_raw();
            for px in data.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            Ok(Decoded {
                source: DecodedSource::Image,
                frames: vec![(Bgra { width: w, height: h, data }, 0)],
                orientation: 1,
                exif: Vec::new(),
                width: orig_w,
                height: orig_h,
            })
        }

        pub fn decode_raw_detail(path: &Path, max_side: u32, _preview_orientation: u8, _preview_size: (u32, u32)) -> anyhow::Result<Decoded> {
            decode_full(path, max_side)
        }

        pub fn decode_picture(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
            decode_full(path, max_side)
        }

        pub fn same_raw_aspect((w, h): (u32, u32), (nw, nh): (u32, u32)) -> bool {
            let a = u64::from(nw) * u64::from(h);
            let b = u64::from(w) * u64::from(nh);
            a != 0 && b != 0 && a.abs_diff(b) <= a.max(b) / 100
        }
    }

    pub mod keys {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum LookAction {
            Toggle,
            RunAndClose,
            Close,
            Reload,
            Fullscreen,
            SelectionMoved,
        }
    }

    pub mod target {
        use std::path::{Path, PathBuf};

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum TargetKind {
            Explorer,
            Desktop,
            Dialog,
            Everything,
            DirectoryOpus,
            None,
        }

        pub fn selected_path(_kind: TargetKind, _hwnd: isize) -> Option<PathBuf> {
            None
        }
    }

    pub mod hook {
        use super::keys::LookAction;
        use super::target::TargetKind;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct LookEvent {
            pub action: LookAction,
            pub target: TargetKind,
            pub hwnd: isize,
        }

        pub struct HookHandle;
        impl HookHandle {
            pub fn stop(self) {}
        }

        pub fn set_own_windows(_hwnds: Vec<isize>) {}
        pub fn pointer_in_preview() {}
        pub fn start(_on_event: impl Fn(LookEvent) + Send + 'static) -> HookHandle {
            HookHandle
        }
    }

    pub mod win {
        pub fn allow_any_foreground() {}
        pub fn pointer_in_top_strip(_hwnd: isize, _strip_px: i32) -> bool {
            false
        }
        pub fn process_running(_exe_name: &str) -> bool {
            false
        }
        pub fn raise_without_focus(_hwnd: isize) {}
        pub fn set_rect(_hwnd: isize, _rect: [f32; 4], _scale: f32) {}
        pub fn set_show_in_taskbar(_hwnd: isize, _show: bool) {}
        pub fn set_topmost(_hwnd: isize, _on: bool) {}
        pub fn work_area_at_cursor() -> [f32; 4] {
            [0.0, 0.0, 1920.0, 1080.0]
        }
        pub fn work_area_of(_hwnd: isize) -> [f32; 4] {
            [0.0, 0.0, 1920.0, 1080.0]
        }
    }

    pub mod pdf {
        use std::path::Path;

        use crate::platform::thumbs::Bgra;

        pub const MAX_WIDTH: u32 = 4096;

        pub struct Pdf;

        #[derive(Debug, PartialEq, Eq)]
        pub enum PdfError {
            Password,
            Other(String),
        }

        impl std::fmt::Display for PdfError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    Self::Password => f.write_str("Password required"),
                    Self::Other(s) => f.write_str(s),
                }
            }
        }

        impl std::error::Error for PdfError {}

        impl Pdf {
            pub fn open(path: &Path, _password: Option<&str>) -> anyhow::Result<Self> {
                let _ = path;
                Err(anyhow::Error::new(PdfError::Other("PDF rendering on Linux will be wired in Phase 3.3".into())))
            }
            pub fn page_count(&self) -> u32 {
                0
            }
            pub fn page_size(&self, _index: u32) -> anyhow::Result<(f32, f32)> {
                Ok((612.0, 792.0))
            }
            pub fn render(&self, _index: u32, _width: u32) -> anyhow::Result<Bgra> {
                anyhow::bail!("PDF rendering on Linux will be wired in Phase 3.3")
            }
        }
    }
}

pub mod preview_host {
    use std::path::{Path, PathBuf};

    use crate::platform::host::ScreenRect;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MediaEvent {
        Playing(bool),
        DoubleClick,
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq)]
    pub struct MediaState {
        pub playing: bool,
        pub position: f64,
        pub duration: f64,
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct Colors {
        pub background: u32,
        pub text: u32,
    }

    pub fn handler_for(_path: &Path) -> Option<()> {
        None
    }
    pub fn set_media_events(_f: impl Fn(MediaEvent) + Send + 'static) {}
    pub fn is_playable(_path: &Path) -> bool {
        false
    }
    pub fn mf_decodes(_codec: &str) -> bool {
        false
    }
    pub fn media_play(_owner: isize, _path: &Path, _rect: Option<ScreenRect>) {}
    pub fn media_play_from(_owner: isize, _path: &Path, _rect: Option<ScreenRect>, _start: Option<f64>) {}
    pub fn media_pause() {}
    pub fn media_toggle() -> Option<bool> {
        None
    }
    pub fn media_seek(_fraction: f64) {}
    pub fn media_state() -> Option<MediaState> {
        None
    }
    pub fn media_reposition(_rect: ScreenRect) {}
    pub fn begin_show(_owner: isize) -> u64 {
        0
    }
    pub fn show_gen(_epoch: u64, _owner: isize, _path: &Path, _rect: ScreenRect, _colors: &Colors) -> bool {
        false
    }
    pub fn set_holes(_holes: Vec<ScreenRect>) {}
    pub fn host_exists() -> bool {
        false
    }
    pub fn hide() {}
    pub fn release_paths(_paths: &[PathBuf], _limit: std::time::Duration) -> bool {
        true
    }
    pub fn detach_for_hide() {}
    pub fn detach_from(_owner: isize) {}
    pub fn reposition(_rect: ScreenRect) {}
}

pub mod props {
    use std::path::Path;

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Editable {
        pub title: String,
        pub subject: String,
        pub tags: String,
        pub comment: String,
        pub authors: String,
    }

    pub fn media_props(_path: &Path) -> Vec<(&'static str, String)> {
        Vec::new()
    }
    pub fn editable(_path: &Path) -> Option<Editable> {
        None
    }
    pub fn set_editable(_path: &Path, _old: &Editable, _new: &Editable) -> anyhow::Result<()> {
        anyhow::bail!("Metadata editing is unavailable on this platform")
    }
}

pub mod propcols {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use rf_core::propcols::{PropCell, PropKind};

    #[derive(Debug, Clone)]
    pub struct PropInfo {
        pub canonical: String,
        pub display: String,
        pub kind: PropKind,
        pub default_width: u16,
        pub multiple: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Listing {
        Viewable,
        Column,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ReadFail {
        Timeout,
        Unavailable,
        OnlineOnly,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum BatchEnd {
        Finished,
        Cancelled,
        Stalled,
    }

    pub struct SystemSource;
    impl SystemSource {
        pub fn new(_limit: std::time::Duration) -> Self {
            Self
        }
    }

    pub trait PropSource: Send + Sync {
        fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail>;
    }
    impl PropSource for SystemSource {
        fn read(&self, _path: &Path, _names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> {
            Err(ReadFail::Unavailable)
        }
    }

    #[derive(Debug, Clone)]
    pub struct QueueJob {
        pub path: PathBuf,
        pub size: u64,
        pub modified_ms: i64,
    }

    #[derive(Debug, Clone)]
    pub struct Done {
        pub job: QueueJob,
        pub names: Arc<[Arc<str>]>,
        pub result: Result<Vec<PropCell>, ReadFail>,
    }

    pub struct ReadQueue;
    impl ReadQueue {
        pub fn new(_src: Arc<dyn PropSource>, _sink: impl Fn(Done) + Send + Sync + 'static) -> Self {
            Self
        }
        pub fn replace(&self, _names: Arc<[Arc<str>]>, _jobs: Vec<QueueJob>) {}
        pub fn clear(&self) {}
        pub fn waiting(&self) -> usize {
            0
        }
        pub fn paused(&self) -> bool {
            false
        }
    }

    type FakeAnswer = dyn Fn(&Path, &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> + Send + Sync;

    pub struct FakeSource {
        answer: Box<FakeAnswer>,
        pub calls: std::sync::atomic::AtomicUsize,
    }

    impl FakeSource {
        pub fn new(answer: impl Fn(&Path, &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> + Send + Sync + 'static) -> Self {
            Self { answer: Box::new(answer), calls: std::sync::atomic::AtomicUsize::new(0) }
        }
    }

    impl PropSource for FakeSource {
        fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (self.answer)(path, names)
        }
    }

    pub fn is_online_only(_attributes: u32) -> bool {
        false
    }
    pub fn list_properties(_which: Listing) -> Vec<PropInfo> {
        Vec::new()
    }
    pub fn describe(names: &[Arc<str>]) -> Vec<Option<PropInfo>> {
        vec![None; names.len()]
    }
    pub fn precheck(_attributes: u32) -> Result<(), ReadFail> {
        Ok(())
    }
    pub fn read_batch<T>(
        src: &dyn PropSource,
        jobs: impl IntoIterator<Item = (T, PathBuf)>,
        names: &[Arc<str>],
        cancel: &AtomicBool,
        mut on_result: impl FnMut(T, Result<Vec<PropCell>, ReadFail>),
    ) -> BatchEnd {
        for (id, path) in jobs {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return BatchEnd::Cancelled;
            }
            on_result(id, src.read(&path, names));
        }
        BatchEnd::Finished
    }
}

pub mod embedded_thumb {
    use std::path::Path;

    pub fn set_enabled(_on: bool) {}
    pub fn handles(_path: &Path) -> bool {
        false
    }
    pub fn thumbnail(_path: &Path, _size: u32) -> Option<super::thumbs::Bgra> {
        None
    }
}

pub mod docs {
    use std::path::Path;

    #[derive(Debug, Clone)]
    pub enum Doc {
        Markdown(String),
        Html(String),
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        Docx,
        Xlsx,
        Pptx,
        Odf,
        Rtf,
        Html,
        Sqlite,
        Minidump,
        Prefetch,
    }

    pub type Tr<'a> = &'a dyn Fn(&'static str) -> String;

    pub fn kind_of(ext: &str, head: &[u8]) -> Option<Kind> {
        if head.starts_with(b"MDMP") {
            return Some(Kind::Minidump);
        }
        if head.starts_with(b"SQLite format 3\0") {
            return Some(Kind::Sqlite);
        }
        match ext.to_ascii_lowercase().as_str() {
            "docx" => Some(Kind::Docx),
            "xlsx" => Some(Kind::Xlsx),
            "pptx" => Some(Kind::Pptx),
            "odt" | "ods" | "odp" => Some(Kind::Odf),
            "rtf" => Some(Kind::Rtf),
            "html" | "htm" => Some(Kind::Html),
            "sqlite" | "sqlite3" | "db" => Some(Kind::Sqlite),
            "dmp" | "mdmp" => Some(Kind::Minidump),
            "pf" => Some(Kind::Prefetch),
            _ => None,
        }
    }

    pub fn read(path: &Path, kind: Kind, _tr: Tr) -> anyhow::Result<Doc> {
        if matches!(kind, Kind::Html) {
            return Ok(Doc::Html(std::fs::read_to_string(path)?));
        }
        anyhow::bail!("Document preview for {:?} will be wired in Phase 3.3", kind)
    }
}

pub mod git {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FileState {
        Modified,
        Added,
        Deleted,
        Renamed,
        Untracked,
        Ignored,
        Conflicted,
    }

    impl FileState {
        pub fn label(self) -> &'static str {
            match self {
                Self::Modified => "M",
                Self::Added => "A",
                Self::Deleted => "D",
                Self::Renamed => "R",
                Self::Untracked => "U",
                Self::Ignored => "I",
                Self::Conflicted => "!",
            }
        }
    }

    #[derive(Debug, Clone, Default)]
    pub struct GitStatus {
        pub root: PathBuf,
        pub branch: String,
        pub ahead: u32,
        pub behind: u32,
        pub files: HashMap<PathBuf, FileState>,
        pub dirs: HashMap<PathBuf, FileState>,
    }

    impl GitStatus {
        pub fn is_clean(&self) -> bool {
            self.files.is_empty() && self.dirs.is_empty()
        }
    }

    #[derive(Debug, Clone)]
    pub struct Commit {
        pub sha: String,
        pub message: String,
        pub author: String,
        pub time_ms: i64,
    }

    #[derive(Debug, Clone)]
    pub struct Branch {
        pub name: String,
        pub is_remote: bool,
        pub is_head: bool,
        pub upstream: Option<String>,
        pub ahead: u32,
        pub behind: u32,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CheckoutMode {
        Normal,
        Stash,
        Discard,
    }

    pub fn repo_root(dir: &Path) -> Option<PathBuf> {
        let mut cur = Some(dir);
        while let Some(d) = cur {
            if d.join(".git").exists() {
                return Some(d.to_path_buf());
            }
            cur = d.parent();
        }
        None
    }

    pub fn status(root: &Path) -> anyhow::Result<GitStatus> {
        Ok(GitStatus { root: root.to_path_buf(), branch: "main".into(), ..Default::default() })
    }

    pub fn state_for_child(st: &GitStatus, dir: &Path, name: &str) -> Option<FileState> {
        let rel = dir.join(name).strip_prefix(&st.root).ok()?.to_path_buf();
        st.files.get(&rel).copied().or_else(|| st.dirs.get(&rel).copied())
    }

    pub fn states_in(st: &GitStatus, dir: &Path) -> Vec<FileState> {
        let Ok(rel) = dir.strip_prefix(&st.root) else { return Vec::new() };
        st.files
            .iter()
            .filter(|(p, _)| p.parent() == Some(rel))
            .map(|(_, s)| *s)
            .collect()
    }

    pub fn last_commits_of_children(_root: &Path, _dir: &Path, _names: &[String], _max: usize) -> HashMap<String, Commit> {
        HashMap::new()
    }

    pub fn branches(_root: &Path) -> anyhow::Result<Vec<Branch>> {
        Ok(Vec::new())
    }
    pub fn checkout(_root: &Path, _branch: &str, _mode: CheckoutMode) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn is_valid_branch_name(name: &str) -> bool {
        !name.is_empty()
            && !name.starts_with('.')
            && !name.ends_with('.')
            && !name.ends_with(".lock")
            && !name.contains("..")
            && !name.contains("//")
            && !name.chars().any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
    }
    pub fn create_branch(_root: &Path, _name: &str, _from: Option<&str>, _checkout: bool) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn delete_branch(_root: &Path, _name: &str, _force: bool) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn fetch(_root: &Path, _on_progress: &mut dyn FnMut(&str)) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn pull(_root: &Path, _on_progress: &mut dyn FnMut(&str)) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn push(_root: &Path, _on_progress: &mut dyn FnMut(&str)) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn sync(_root: &Path, _on_progress: &mut dyn FnMut(&str)) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn remote_url(_root: &Path) -> Option<String> {
        None
    }
    pub fn connect_remote(_root: &Path, _url: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn has_changes(_root: &Path) -> bool {
        false
    }
    pub fn commit_all(_root: &Path, _message: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn init(_dir: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn clone(_url: &str, _dest_parent: &Path, _on_progress: &mut dyn FnMut(&str)) -> anyhow::Result<PathBuf> {
        anyhow::bail!("Git clone helper pending")
    }
}

pub mod git_program {
    pub fn set(_program: &str) {}
    pub fn peek(_setting: &str) -> (Option<Option<String>>, bool) {
        (None, true)
    }
    pub fn refresh(_setting: &str) -> bool {
        false
    }
    pub fn forget(_setting: &str) {}
}

pub mod network {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct Share {
        pub name: String,
        pub remark: String,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LinkType {
        Wifi,
        Ethernet,
        Other,
    }

    pub fn server_root(_path: &Path) -> Option<String> {
        None
    }
    pub fn shares(_server: &str) -> std::io::Result<Vec<Share>> {
        Ok(Vec::new())
    }
    pub fn network_shortcuts() -> Vec<(String, PathBuf)> {
        Vec::new()
    }
    pub fn map_drive_dialog(_owner: isize) {}
    pub fn disconnect_drive_dialog(_owner: isize) {}
    pub fn lan_link() -> Option<(LinkType, u32)> {
        None
    }
}

pub mod ftp {
    use std::path::{Path, PathBuf};

    use rf_core::Entry;

    pub fn is_ftp(p: &Path) -> bool {
        let s = p.to_string_lossy();
        s.starts_with("ftp://") || s.starts_with("ftps://")
    }
    pub fn list(_url: &str) -> std::io::Result<Vec<Entry>> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn delete(_url: &str, _is_dir: bool) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn rename(_url: &str, _new_name: &str) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn make_dir(_dir_url: &str, _name: &str) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn download_into(_url: &str, _is_dir: bool, _dest_dir: &Path) -> std::io::Result<PathBuf> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn upload_tree(_local: &Path, _dir_url: &str) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn download(_url: &str, _dest: &Path) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn upload(_local: &Path, _dir_url: &str) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FTP unavailable"))
    }
    pub fn wininet_message(e: &std::io::Error) -> String {
        e.to_string()
    }
}

pub mod media {}

pub mod pe {
    use std::path::Path;

    #[derive(Debug, Clone, Default)]
    pub struct PeInfo {
        pub arch: &'static str,
        pub version: Option<String>,
        pub product: Option<String>,
        pub company: Option<String>,
        pub description: Option<String>,
        pub product_version: Option<String>,
        pub copyright: Option<String>,
        pub original_filename: Option<String>,
        pub language: Option<String>,
        pub trademarks: Option<String>,
        pub internal_name: Option<String>,
    }

    pub fn info(_path: &Path) -> Option<PeInfo> {
        None
    }
}

pub mod elf {
    use std::path::Path;

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub enum Kind {
        #[default]
        Unknown,
        Relocatable,
        Executable,
        Shared,
        Core,
    }

    #[derive(Debug, Clone, Default)]
    pub struct ElfInfo {
        pub bits: u8,
        pub little_endian: bool,
        pub machine: String,
        pub kind: Kind,
        pub os: Option<&'static str>,
        pub interpreter: Option<String>,
        pub soname: Option<String>,
        pub needed: Vec<String>,
    }

    pub fn is_elf(path: &Path) -> bool {
        let Ok(mut f) = std::fs::File::open(path) else { return false };
        let mut magic = [0u8; 4];
        std::io::Read::read_exact(&mut f, &mut magic).is_ok() && &magic == b"\x7fELF"
    }

    pub fn info(path: &Path) -> Option<ElfInfo> {
        is_elf(path).then(|| ElfInfo { bits: 64, little_endian: true, machine: "x86-64".into(), kind: Kind::Executable, ..Default::default() })
    }
}

pub mod cert {
    use std::path::Path;

    #[derive(Debug, Clone)]
    pub struct CertInfo {
        pub subject: String,
        pub issuer: String,
        pub not_before: i64,
        pub not_after: i64,
    }

    pub fn info(_path: &Path) -> Option<CertInfo> {
        None
    }
}

pub mod design {
    const EXTENSIONS: &[&str] = &[
        "cdr", "cdrt", "ai", "eps", "epsf", "fig", "kra", "ora", "sketch", "xd", "xmind", "pdn", "pip", "pix", "procreate",
    ];
    const DOS_EPS: [u8; 4] = [0xC5, 0xD0, 0xD3, 0xC6];

    pub fn is_design_ext(ext: &str) -> bool {
        EXTENSIONS.contains(&ext)
    }

    pub fn sniff(ext: &str, head: &[u8]) -> bool {
        let contains = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
        match ext {
            "ai" => head.starts_with(b"%!PS") && contains(head, b"xmpGImg:image"),
            "eps" | "epsf" => head.starts_with(&DOS_EPS) || (head.starts_with(b"%!PS") && contains(head, b"xmpGImg:image")),
            "pdn" => head.starts_with(b"PDN"),
            "cdr" if head.starts_with(b"RIFF") && head.get(8..11) == Some(b"CDR") => true,
            e if is_design_ext(e) => head.starts_with(b"PK\x03\x04"),
            _ => false,
        }
    }
}

pub mod organize {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use crate::platform::fileops::Tracker;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Why {
        Gone,
        NotAFile,
        Hidden,
        Partial,
        OutsideRoot,
        Link,
        InUse,
        TooYoung,
        NoRecycleBin,
        BinRefuses,
        Changed,
    }

    impl Why {
        pub fn text(self) -> &'static str {
            match self {
                Why::Gone => "Dosya artık yok",
                Why::NotAFile => "Dosya değil",
                Why::Hidden => "Gizli ya da sistem dosyası",
                Why::Partial => "Henüz yazılıyor (kısmi indirme)",
                Why::OutsideRoot => "İzlenen klasörün dışında",
                Why::Link => "Bağlantı (sembolik) dosya",
                Why::InUse => "Başka bir uygulama kullanıyor",
                Why::TooYoung => "Az önce değişti: biraz beklenecek",
                Why::NoRecycleBin => "Bu sürücüde Geri Dönüşüm Kutusu yok",
                Why::BinRefuses => "Geri Dönüşüm Kutusu kapalı ya da bu dosya için fazla büyük",
                Why::Changed => "Planlandıktan sonra değişti",
            }
        }
        pub fn retry_later(self) -> bool {
            matches!(self, Why::InUse | Why::TooYoung | Why::Changed)
        }
    }

    #[derive(Debug, Clone)]
    pub struct Skip {
        pub path: PathBuf,
        pub why: Why,
    }

    #[derive(Debug, Clone)]
    pub struct Failure {
        pub path: PathBuf,
        pub message: String,
    }

    #[derive(Debug, Clone, Default)]
    pub struct Record {
        pub token: u64,
        pub moves: Vec<(PathBuf, PathBuf)>,
        pub recycled: Vec<(PathBuf, PathBuf)>,
        pub created_dirs: Vec<PathBuf>,
    }

    impl Record {
        pub fn count(&self) -> usize {
            self.moves.len() + self.recycled.len()
        }
    }

    #[derive(Debug, Clone, Default)]
    pub struct Report {
        pub record: Record,
        pub failed: Vec<Failure>,
        pub skipped: Vec<Skip>,
        pub deferred_by_cap: usize,
        pub cancelled: bool,
    }

    impl Report {
        pub fn retry_later(&self) -> Vec<PathBuf> {
            self.skipped.iter().filter(|s| s.why.retry_later()).map(|s| s.path.clone()).collect()
        }
    }

    #[derive(Debug, Clone, Copy)]
    pub struct RunOptions {
        pub automatic: bool,
        pub cap: usize,
        pub now_ms: i64,
    }

    impl RunOptions {
        pub fn manual(now_ms: i64) -> Self {
            Self { automatic: false, cap: usize::MAX, now_ms }
        }
        pub fn automatic(now_ms: i64) -> Self {
            Self { automatic: true, cap: 500, now_ms }
        }
    }

    pub struct ShellRecycler {
        pub tracker: Arc<Tracker>,
    }

    #[derive(Debug, Clone, Default)]
    pub struct UndoReport {
        pub restored: usize,
        pub failed: Vec<Failure>,
    }

    pub fn scan<T>(
        _root: &Path,
        _subfolders: bool,
        _classify: fn(&str) -> rf_core::organize::FileKind,
        _protected: &T,
        _cancelled: &dyn Fn() -> bool,
    ) -> Vec<rf_core::organize::FileFact> {
        Vec::new()
    }

    pub fn facts_for_names(_dir: &Path, _names: &[String], _classify: fn(&str) -> rf_core::organize::FileKind) -> Vec<rf_core::organize::FileFact> {
        Vec::new()
    }

    pub fn facts_for_paths(_paths: &[PathBuf], _classify: fn(&str) -> rf_core::organize::FileKind) -> Vec<rf_core::organize::FileFact> {
        Vec::new()
    }

    pub fn run<S>(_steps: &[S], _opts: &RunOptions, _recycler: &ShellRecycler, _progress: &dyn Fn(usize, usize, &str), _cancel: &AtomicBool) -> Report {
        Report::default()
    }

    pub fn undo_moves(_rec: &Record) -> UndoReport {
        UndoReport::default()
    }

    pub fn redo_moves(_rec: &Record) -> UndoReport {
        UndoReport::default()
    }

    pub fn folder_problem(_root: &Path) -> Option<String> {
        None
    }

    pub fn exists(p: &Path) -> bool {
        p.exists()
    }
}

pub mod compat {
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Mode {
        Win95,
        Win98,
        WinXpSp2,
        WinXpSp3,
        Vista,
        VistaSp1,
        VistaSp2,
        Win7,
        Win8,
    }

    impl Mode {
        pub const ALL: [Mode; 9] = [
            Mode::Win95,
            Mode::Win98,
            Mode::WinXpSp2,
            Mode::WinXpSp3,
            Mode::Vista,
            Mode::VistaSp1,
            Mode::VistaSp2,
            Mode::Win7,
            Mode::Win8,
        ];

        pub fn layer(self) -> &'static str {
            match self {
                Mode::Win95 => "WIN95",
                Mode::Win98 => "WIN98",
                Mode::WinXpSp2 => "WINXPSP2",
                Mode::WinXpSp3 => "WINXPSP3",
                Mode::Vista => "VISTARTM",
                Mode::VistaSp1 => "VISTASP1",
                Mode::VistaSp2 => "VISTASP2",
                Mode::Win7 => "WIN7RTM",
                Mode::Win8 => "WIN8RTM",
            }
        }

        pub fn label(self) -> &'static str {
            match self {
                Mode::Win95 => "Windows 95",
                Mode::Win98 => "Windows 98 / Windows ME",
                Mode::WinXpSp2 => "Windows XP (Service Pack 2)",
                Mode::WinXpSp3 => "Windows XP (Service Pack 3)",
                Mode::Vista => "Windows Vista",
                Mode::VistaSp1 => "Windows Vista (Service Pack 1)",
                Mode::VistaSp2 => "Windows Vista (Service Pack 2)",
                Mode::Win7 => "Windows 7",
                Mode::Win8 => "Windows 8",
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Color {
        C256,
        C16Bit,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Dpi {
        Application,
        System,
        SystemEnhanced,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Compat {
        pub mode: Option<Mode>,
        pub color: Option<Color>,
        pub res_640: bool,
        pub disable_fso: bool,
        pub run_as_admin: bool,
        pub register_restart: bool,
        pub legacy_icc: bool,
        pub dpi: Option<Dpi>,
        pub other: Vec<String>,
    }

    pub fn read(_exe: &Path) -> Compat {
        Compat::default()
    }
    pub fn read_all_users(_exe: &Path) -> Compat {
        Compat::default()
    }
    pub fn write(_exe: &Path, _c: &Compat) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod folder_procs {
    use std::path::{Path, PathBuf};

    pub fn running_in(_dir: &Path) -> Vec<(u32, PathBuf)> {
        Vec::new()
    }
    pub fn end_in(_dir: &Path, _wait: std::time::Duration) -> usize {
        0
    }
}

pub mod sendto {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct Target {
        pub path: PathBuf,
        pub name: String,
    }

    pub fn folder() -> Option<PathBuf> {
        None
    }
    pub fn targets() -> Vec<Target> {
        Vec::new()
    }
    pub fn send(_owner: isize, _target: &Path, _items: &[PathBuf]) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn drop_on(_owner: isize, _target: &Path, _items: &[PathBuf]) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod shortcut {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, Default)]
    pub struct ShortcutInfo {
        pub target: PathBuf,
        pub args: String,
        pub working_dir: PathBuf,
        pub icon: String,
        pub icon_index: i32,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Details {
        pub target: String,
        pub args: String,
        pub working_dir: String,
        pub comment: String,
        pub show: i32,
        pub hotkey: u16,
        pub icon: String,
        pub icon_index: i32,
        pub run_as_admin: bool,
    }

    pub fn resolve(path: &Path) -> anyhow::Result<ShortcutInfo> {
        let target = std::fs::read_link(path)?;
        Ok(ShortcutInfo { target, ..Default::default() })
    }

    pub fn create(link_path: &Path, target: &Path) -> anyhow::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link_path)?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (link_path, target);
            anyhow::bail!("unsupported")
        }
    }

    pub fn details(_path: &Path) -> anyhow::Result<Details> {
        anyhow::bail!("Windows .lnk details not applicable on Linux")
    }

    pub fn save(_path: &Path, _d: &Details) -> anyhow::Result<()> {
        anyhow::bail!("Windows .lnk editing not applicable on Linux")
    }
}

pub mod internet_shortcut {
    use std::path::Path;

    #[derive(Debug, Clone, Default)]
    pub struct InternetShortcut {
        pub url: String,
    }

    pub fn read(_path: &Path) -> Result<InternetShortcut, String> {
        Err("Not a .url file".into())
    }
    pub fn save(_path: &Path, _s: &InternetShortcut, _url: &str) -> Result<InternetShortcut, String> {
        Err("Not supported".into())
    }
}

pub mod overlays {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    pub fn indexes(_dir: &Path, _names: Vec<String>, _cancel: Arc<AtomicBool>) -> Vec<(String, i32)> {
        Vec::new()
    }
    pub fn picture(_index: i32, _px: u32) -> Option<super::thumbs::Bgra> {
        None
    }
}

pub mod pkgverbs {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct IconSpec;

    #[derive(Debug, Clone)]
    pub struct Shown {
        pub id: usize,
        pub title: String,
        pub icon: Option<IconSpec>,
        pub enabled: bool,
        pub sub: Vec<Shown>,
    }

    pub fn for_items(_items: &[PathBuf], _background: bool) -> Vec<Shown> {
        Vec::new()
    }
    pub fn invoke(_id: usize) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn load_icon(_spec: &IconSpec, _size: u32) -> Option<super::thumbs::Bgra> {
        None
    }
}

pub mod press_activate {
    pub fn install(_hwnd: isize) {}
    pub fn press_on_item() {}
}

pub mod removal {
    use std::sync::mpsc::Sender;

    pub fn start(_on_query_remove: impl Fn(char, Sender<()>) + Send + 'static) {}
}

pub mod rotate {
    use std::path::Path;

    pub fn can_rotate(p: &Path) -> bool {
        crate::platform::fileactions::is_image(p)
    }

    pub fn rotate(_path: &Path, _clockwise: bool) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod security {
    use std::path::Path;

    #[derive(Debug, Clone)]
    pub struct Entry {
        pub name: String,
        pub sid: String,
        pub allow: u32,
        pub deny: u32,
    }

    #[derive(Debug, Clone, Default)]
    pub struct Security {
        pub owner: Option<String>,
        pub entries: Vec<Entry>,
        pub null_dacl: bool,
        pub protected: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Right {
        Full,
        Modify,
        ReadExecute,
        List,
        Read,
        Write,
        Special,
    }

    pub const RIGHTS: [Right; 7] = [
        Right::Full,
        Right::Modify,
        Right::ReadExecute,
        Right::List,
        Right::Read,
        Right::Write,
        Right::Special,
    ];

    pub fn read(_path: &Path) -> anyhow::Result<Security> {
        Ok(Security::default())
    }
    pub fn ticks(_mask: u32, _is_dir: bool) -> Vec<Right> {
        Vec::new()
    }
}

pub mod share {
    use std::path::{Path, PathBuf};

    pub struct Prepared;

    pub fn prepare(_paths: &[PathBuf]) -> anyhow::Result<Prepared> {
        Ok(Prepared)
    }
    pub fn show(_hwnd: isize, _items: Prepared, _title: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod shellfolder {
    use std::path::{Path, PathBuf};

    pub const THIS_PC: &str = "computer://";
    pub const NETWORK: &str = "network://";

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ShellChild {
        pub name: String,
        pub parsing: String,
        pub is_folder: bool,
        pub fs_path: Option<PathBuf>,
        pub size: Option<u64>,
        pub modified_ms: Option<i64>,
        pub created_ms: Option<i64>,
    }

    #[derive(Debug, Clone)]
    pub struct Place {
        pub parsing: String,
        pub name: String,
        pub fs_path: Option<PathBuf>,
    }

    pub fn display_name(parsing: &str) -> Option<String> {
        Some(parsing.to_string())
    }
    pub fn parent(_parsing: &str) -> Option<Place> {
        None
    }
    pub fn to_lines(_children: &[ShellChild]) -> String {
        String::new()
    }
    pub fn from_lines(_text: &str) -> Vec<ShellChild> {
        Vec::new()
    }

    pub fn browsable(_s: &str) -> Option<Place> {
        None
    }
    pub fn devices() -> Vec<ShellChild> {
        Vec::new()
    }
    pub fn open(_parsing: &str) -> anyhow::Result<()> {
        Ok(())
    }
    pub fn list(_parsing: &str, _cancel: &dyn Fn() -> bool, _on_batch: &mut dyn FnMut(Vec<ShellChild>)) -> anyhow::Result<usize> {
        Ok(0)
    }
    pub fn copy_out(_sources: &[String], _dest: &Path) -> anyhow::Result<bool> {
        Ok(false)
    }
}

pub mod shell_window {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub fn wait_for_select(_folder: &Path, _wait: Duration) -> Option<PathBuf> {
        None
    }
}

pub mod signature {
    use std::path::Path;

    #[derive(Debug, Clone)]
    pub struct Signature {
        pub signer: String,
        pub issuer: String,
        pub digest: String,
        pub timestamp_ms: Option<i64>,
    }

    #[derive(Debug, Clone)]
    pub struct Signatures {
        pub list: Vec<Signature>,
        pub verdict: Result<(), String>,
    }

    pub fn read(_path: &Path) -> Option<Signatures> {
        None
    }
}

pub mod syncroots {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone)]
    pub struct SyncRoot {
        pub name: String,
        pub path: PathBuf,
        pub provider: String,
    }

    pub fn list() -> Vec<SyncRoot> {
        Vec::new()
    }
    pub fn pinned_folders() -> Vec<SyncRoot> {
        Vec::new()
    }
}

pub mod volume {
    use std::path::Path;

    #[derive(Debug, Clone, Default)]
    pub struct VolumeInfo {
        pub root: std::path::PathBuf,
        pub label: String,
        pub filesystem: String,
        pub serial: u32,
        pub total: u64,
        pub free: u64,
        pub drive_type: String,
    }

    pub fn volume_info(root: &Path) -> anyhow::Result<VolumeInfo> {
        use rf_platform::PlatformFs;
        let drives = rf_linux::LinuxPlatform.list_drives();
        let norm = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if let Some(d) = drives.into_iter().filter(|d| norm == d.root || norm.starts_with(&d.root)).max_by_key(|d| d.root.as_os_str().len()) {
            return Ok(VolumeInfo {
                root: d.root,
                label: d.label,
                filesystem: d.fs,
                serial: 0,
                total: d.total,
                free: d.free,
                drive_type: format!("{:?}", d.kind),
            });
        }
        Ok(VolumeInfo {
            root: root.to_path_buf(),
            label: root.display().to_string(),
            filesystem: "linux".into(),
            serial: 0,
            total: 0,
            free: crate::platform::host::free_disk_space(root),
            drive_type: "Fixed".into(),
        })
    }
    pub fn set_label(_root: &Path, _label: &str) -> std::io::Result<()> {
        Ok(())
    }
    pub fn bitlocker_locked(_letter: char) -> bool {
        false
    }
    pub fn bitlocker_unlock_prompt(_letter: char) -> std::io::Result<()> {
        Ok(())
    }
    pub fn eject(_drive_letter: char) -> anyhow::Result<()> {
        Ok(())
    }
}

pub use rf_linux::diskusage;

#[cfg(test)]
mod phase3_4_tests {
    use std::path::PathBuf;

    use crate::platform::fileops::Transfer;

    #[test]
    fn dnd_uri_list_parsing_and_same_fs_semantics() {
        let parsed = super::dnd::parse_uri_list("file:///tmp/alpha%201.txt\r\n# ignore\r\nfile:///tmp/%E2%9C%93.rs\r\n");
        assert_eq!(parsed, vec![PathBuf::from("/tmp/alpha 1.txt"), PathBuf::from("/tmp/✓.rs")]);

        let same_dir = std::env::temp_dir();
        let src = same_dir.join("some-file");
        assert_eq!(super::dnd::default_transfer(&[src.clone()], &same_dir, false, false), Transfer::Move);
        assert_eq!(super::dnd::default_transfer(&[src.clone()], &same_dir, true, false), Transfer::Copy);
        assert_eq!(super::dnd::default_transfer(&[src], &same_dir, false, true), Transfer::Move);
    }

    #[test]
    fn clipboard_copy_and_clear_advance_sequence() {
        let before = super::clipboard::sequence();
        super::clipboard::set_files(0, &[PathBuf::from("/tmp/a.txt")], Transfer::Move).unwrap();
        let after_set = super::clipboard::sequence();
        assert!(after_set > before);
        super::clipboard::clear(0).unwrap();
        assert!(super::clipboard::sequence() > after_set);
    }
}
