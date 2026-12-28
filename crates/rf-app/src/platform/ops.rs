//! File operations, high-speed Linux copy/move, FreeDesktop Trash, permanent delete, and
//! benchmark helpers routed to `rf_linux`.

pub mod fileops {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use rf_platform::{ConflictPolicy, PlatformFs as _, PlatformTrash as _, TransferKind, TransferRequest};

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub enum Transfer {
        #[default]
        Copy,
        Move,
    }

    pub fn set_dialog_owner(_hwnd: isize) {}

    #[derive(Default)]
    pub struct ByteProgress {
        done: std::sync::atomic::AtomicU64,
        total: std::sync::atomic::AtomicU64,
    }

    impl ByteProgress {
        pub fn set(&self, done: u64, total: u64) {
            self.total.store(total, std::sync::atomic::Ordering::Relaxed);
            self.done.store(done.min(total), std::sync::atomic::Ordering::Relaxed);
        }

        pub fn get(&self) -> (u64, u64) {
            let done = self.done.load(std::sync::atomic::Ordering::Relaxed);
            let total = self.total.load(std::sync::atomic::Ordering::Relaxed);
            (done.min(total), total)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Held {
        Delete,
        Move,
    }

    #[derive(Debug, Clone)]
    pub struct HeldSkipped {
        pub held: Held,
        pub left: Vec<PathBuf>,
    }

    impl std::fmt::Display for HeldSkipped {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let verb = if self.held == Held::Delete { "deleted" } else { "moved" };
            write!(f, "{} item(s) skipped; the rest was {verb}", self.left.len())
        }
    }

    impl std::error::Error for HeldSkipped {}

    pub struct Tracker {
        pub bytes: Arc<ByteProgress>,
        pub on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>,
        pub cancel: Arc<AtomicBool>,
        pub results: std::sync::Mutex<Vec<(PathBuf, PathBuf)>>,
        pub paused: Arc<AtomicBool>,
        pub limit: std::sync::atomic::AtomicU64,
        pub verify: std::sync::atomic::AtomicU8,
        #[allow(clippy::type_complexity)]
        pub ask: Option<Box<dyn Fn(&[super::fastcopy::Conflict]) -> Option<Vec<super::fastcopy::Resolve>> + Send + Sync>>,
        pub failures: std::sync::Mutex<Vec<(i32, Option<PathBuf>)>>,
        pub in_use: Option<Box<dyn Fn(&[PathBuf], Held) -> bool + Send + Sync>>,
        pub retitle: Option<Box<dyn Fn(String) + Send + Sync>>,
    }

    impl Tracker {
        pub fn new(on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>, cancel: Arc<AtomicBool>) -> Self {
            Self {
                bytes: Arc::new(ByteProgress::default()),
                on_progress,
                cancel,
                results: std::sync::Mutex::new(Vec::new()),
                paused: Arc::new(AtomicBool::new(false)),
                limit: std::sync::atomic::AtomicU64::new(0),
                verify: std::sync::atomic::AtomicU8::new(0),
                ask: None,
                failures: std::sync::Mutex::new(Vec::new()),
                in_use: None,
                retitle: None,
            }
        }

        pub fn set_verify(&self, v: super::fastcopy::Verify) {
            self.verify.store(v as u8, std::sync::atomic::Ordering::Relaxed);
        }

        pub fn verify_mode(&self) -> super::fastcopy::Verify {
            match self.verify.load(std::sync::atomic::Ordering::Relaxed) {
                1 => super::fastcopy::Verify::Quick,
                2 => super::fastcopy::Verify::Full,
                _ => super::fastcopy::Verify::Off,
            }
        }
    }

    pub fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
        if to.symlink_metadata().is_ok() {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "target exists"));
        }
        std::fs::rename(from, to)
    }

    pub fn rename(path: &Path, new_name: &str) -> anyhow::Result<bool> {
        let Some(parent) = path.parent() else { return Ok(false) };
        let dst = parent.join(new_name);
        rename_no_replace(path, &dst)?;
        Ok(true)
    }

    pub fn unique_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
        let dot_ext = if ext.is_empty() {
            String::new()
        } else if ext.starts_with('.') {
            ext.to_string()
        } else {
            format!(".{ext}")
        };
        let first = dir.join(format!("{stem}{dot_ext}"));
        if !first.exists() {
            return first;
        }
        for i in 2..100_000u32 {
            let cand = dir.join(format!("{stem} ({i}){dot_ext}"));
            if !cand.exists() {
                return cand;
            }
        }
        first
    }

    pub fn new_folder(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
        let path = unique_name(dir, name, "");
        std::fs::create_dir(&path)?;
        Ok(path)
    }

    pub fn new_text_file(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
        let path = unique_name(dir, name, "txt");
        std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        Ok(path)
    }

    pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<bool> {
        let cancel = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(Tracker::new(Box::new(|_, _, _| {}), cancel));
        transfer_tracked(kind, sources, dest_dir, tracker)
    }

    pub fn transfer_tracked(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
        let req = TransferRequest {
            kind: match kind {
                Transfer::Copy => TransferKind::Copy,
                Transfer::Move => TransferKind::Move,
            },
            sources: sources.to_vec(),
            dest_dir: dest_dir.to_path_buf(),
            conflict: ConflictPolicy::KeepBoth,
        };
        let sink_bytes = tracker.bytes.clone();
        let sink_cancel = tracker.cancel.clone();
        let sink_cb: rf_platform::ProgressCallback = Box::new(move |done, total, _cur| {
            sink_bytes.set(done, total);
        });
        let sink = rf_platform::ProgressSink::new(sink_cancel, sink_cb);
        let report = rf_linux::LinuxPlatform.transfer_items(&req, Some(&sink))?;
        let cancelled = tracker.cancel.load(std::sync::atomic::Ordering::Relaxed);
        (tracker.on_progress)(report.completed_files as u32, report.completed_files as u32, None);
        let pairs: Vec<(PathBuf, PathBuf)> = sources
            .iter()
            .filter_map(|s| s.file_name().map(|n| (s.clone(), dest_dir.join(n))))
            .collect();
        *tracker.results.lock().unwrap() = pairs;
        Ok(!cancelled)
    }

    #[derive(Debug, Clone, Copy)]
    pub struct InUse;

    impl std::fmt::Display for InUse {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("The file is in use by another process")
        }
    }

    impl std::error::Error for InUse {}

    pub fn new_folder_in_shell(_parsing: &str, _name: &str) -> anyhow::Result<bool> {
        Ok(false)
    }

    pub fn delete(paths: &[PathBuf], permanent: bool) -> anyhow::Result<bool> {
        let cancel = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(Tracker::new(Box::new(|_, _, _| {}), cancel));
        delete_tracked(paths, permanent, tracker)
    }

    pub fn delete_tracked(paths: &[PathBuf], permanent: bool, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
        if permanent {
            super::fastdelete::delete_permanent(paths, tracker, 4)
        } else {
            let trashed = rf_linux::LinuxPlatform.trash_items(paths, None)?;
            let pairs = trashed.into_iter().map(|t| (t.original_path, PathBuf::from(t.backend_id))).collect();
            *tracker.results.lock().unwrap() = pairs;
            Ok(true)
        }
    }
}

pub mod fastcopy {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::SystemTime;

    use super::fileops::{Tracker, Transfer};

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub enum Verify {
        #[default]
        Off,
        Quick,
        Full,
    }

    #[derive(Debug, Clone)]
    pub struct Conflict {
        pub src: PathBuf,
        pub dst: PathBuf,
        pub src_dir: bool,
        pub dst_dir: bool,
        pub src_size: u64,
        pub dst_size: u64,
        pub src_time: Option<SystemTime>,
        pub dst_time: Option<SystemTime>,
    }

    impl Conflict {
        pub fn mismatched(&self) -> bool {
            self.src_dir != self.dst_dir
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Resolve {
        Replace,
        Skip,
        KeepBoth,
        As(String),
    }

    #[derive(Debug, Clone, Default)]
    pub struct Interrupted {
        pub journal: PathBuf,
        pub kind: Transfer,
        pub verify: Verify,
        pub sources: Vec<PathBuf>,
        pub dest: PathBuf,
        pub files: usize,
        pub done: usize,
    }

    pub static DROP_WSL_ZONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub const NOT_VERIFIED: &str = "Doğrulanamayan dosyalar";
    pub const VERIFYING: &str = "Doğrulanıyor…";

    pub fn set_journal_dir(_dir: PathBuf) {}
    pub fn interrupted() -> Vec<Interrupted> {
        Vec::new()
    }
    pub fn discard(_journal: &Path) {}
    pub fn resume(_journal: &Path, _tracker: Arc<Tracker>) -> anyhow::Result<bool> {
        Ok(false)
    }

    pub fn set_disk_overrides(_list: Vec<(String, crate::platform::drives::DiskKind)>) {}
    pub fn kind_for(p: &Path) -> crate::platform::drives::DiskKind {
        crate::platform::drives::disk_kind(p)
    }
    pub fn threads_for_kind(_kind: crate::platform::drives::DiskKind, _cores: usize) -> usize {
        6
    }

    pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
        super::fileops::transfer_tracked(kind, sources, dest_dir, tracker)
    }
}

pub mod fastrecycle {
    use std::path::PathBuf;
    use std::sync::Arc;

    use rf_platform::PlatformTrash as _;

    pub fn recycle(paths: &[PathBuf], tracker: &Arc<super::fileops::Tracker>) -> Vec<PathBuf> {
        match rf_linux::LinuxPlatform.trash_items(paths, None) {
            Ok(records) => {
                *tracker.results.lock().unwrap() = records.into_iter().map(|r| (r.original_path, PathBuf::from(r.backend_id))).collect();
                Vec::new()
            }
            Err(_) => paths.to_vec(),
        }
    }

    pub fn bin_refuses_any(_paths: &[PathBuf]) -> bool {
        false
    }
}

pub mod fastdelete {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    pub fn threads_for(_paths: &[PathBuf]) -> usize {
        4
    }

    pub fn delete_permanent(paths: &[PathBuf], tracker: Arc<super::fileops::Tracker>, _threads: usize) -> anyhow::Result<bool> {
        let total = paths.len() as u32;
        for (idx, p) in paths.iter().enumerate() {
            if tracker.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            while tracker.paused.load(Ordering::Relaxed) && !tracker.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
            (tracker.on_progress)(total, idx as u32, name);
            if p.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
                std::fs::remove_dir_all(p)?;
            } else if p.symlink_metadata().is_ok() {
                std::fs::remove_file(p)?;
            }
        }
        (tracker.on_progress)(total, total, None);
        Ok(true)
    }

    pub fn delete_without_shell(paths: &[PathBuf], tracker: Arc<super::fileops::Tracker>, threads: usize) -> anyhow::Result<bool> {
        delete_permanent(paths, tracker, threads)
    }

    pub fn remove_verified(files: &[PathBuf], dirs: &[PathBuf]) -> bool {
        let mut ok = true;
        for f in files {
            if std::fs::remove_file(f).is_err() {
                ok = false;
            }
        }
        for d in dirs.iter().rev() {
            if std::fs::remove_dir_all(d).is_err() {
                ok = false;
            }
        }
        ok
    }
}

pub mod recycle {
    use std::path::{Path, PathBuf};

    use rf_platform::PlatformTrash as _;

    #[derive(Debug, Clone)]
    pub struct RecycleItem {
        pub name: String,
        pub original_location: String,
        pub deleted_ms: i64,
        pub size: u64,
        pub parsing_path: String,
        pub is_dir: bool,
    }

    #[derive(Debug, Clone, Default)]
    pub struct Restored {
        pub done: usize,
        pub gone: usize,
        pub taken: Vec<(PathBuf, PathBuf)>,
    }

    pub struct ShellBin;

    impl rf_core::recycle_bin::BinBackend for ShellBin {
        fn list_keys(&self) -> anyhow::Result<Vec<String>> {
            Ok(list()?.into_iter().map(|i| i.parsing_path).collect())
        }
        fn delete_keys(&self, keys: &[String]) -> anyhow::Result<()> {
            delete_by_keys(keys)
        }
    }

    pub fn list() -> anyhow::Result<Vec<RecycleItem>> {
        let items = rf_linux::LinuxPlatform.list_trash()?;
        Ok(items
            .into_iter()
            .map(|t| RecycleItem {
                name: t.name,
                original_location: t.original_location.parent().map(|p| p.display().to_string()).unwrap_or_default(),
                deleted_ms: t.deleted_ms,
                size: t.size,
                parsing_path: t.backend_id,
                is_dir: t.is_dir,
            })
            .collect())
    }

    pub fn restore(items: &[RecycleItem]) -> anyhow::Result<()> {
        let all = rf_linux::LinuxPlatform.list_trash()?;
        let ids: std::collections::HashSet<&str> = items.iter().map(|i| i.parsing_path.as_str()).collect();
        let restore_set: Vec<_> = all.into_iter().filter(|t| ids.contains(t.backend_id.as_str())).collect();
        rf_linux::LinuxPlatform.restore_items(&restore_set)
    }

    pub fn restore_moved(pairs: &[(PathBuf, PathBuf)], cancel: &dyn Fn() -> bool) -> Restored {
        let mut out = Restored::default();
        for (orig, bin_item) in pairs {
            if cancel() {
                break;
            }
            if bin_item.symlink_metadata().is_err() {
                out.gone += 1;
                continue;
            }
            if orig.symlink_metadata().is_ok() {
                out.taken.push((orig.clone(), bin_item.clone()));
                continue;
            }
            if let Some(p) = orig.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            if std::fs::rename(bin_item, orig).is_ok() {
                out.done += 1;
            } else {
                out.taken.push((orig.clone(), bin_item.clone()));
            }
        }
        out
    }

    pub fn empty(_confirm: bool) -> anyhow::Result<()> {
        rf_linux::LinuxPlatform.empty_trash()
    }

    pub fn info() -> anyhow::Result<(u64, u64)> {
        let items = list()?;
        let bytes: u64 = items.iter().map(|i| i.size).sum();
        Ok((items.len() as u64, bytes))
    }

    pub fn in_bin(path: &Path) -> bool {
        path.components().any(|c| c.as_os_str() == "Trash")
    }

    pub fn cut(_items: &[RecycleItem]) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn drag_out(_owner: isize, _ui_thread: u32, _keys: &[String]) -> anyhow::Result<u32> {
        Ok(0)
    }

    pub fn drop_into(_owner: isize, _dir: &Path, _bin_paths: &[PathBuf]) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn delete_by_keys(keys: &[String]) -> anyhow::Result<()> {
        for k in keys {
            let p = Path::new(k);
            if p.is_dir() {
                std::fs::remove_dir_all(p)?;
            } else if p.exists() {
                std::fs::remove_file(p)?;
            }
        }
        Ok(())
    }
}

pub mod recycle_settings {
    pub struct SystemBinSettings;
    impl rf_core::recycle_bin::BinSettingsStore for SystemBinSettings {
        fn read(&self) -> anyhow::Result<rf_core::recycle_bin::BinSettings> {
            Ok(rf_core::recycle_bin::BinSettings {
                volumes: Vec::new(),
                confirm_delete: false,
                confirm_locked: true,
            })
        }
        fn write(&self, _changes: &rf_core::recycle_bin::Changes) -> anyhow::Result<()> {
            Ok(())
        }
    }
}

pub mod bench {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    pub const QUIET: Duration = Duration::from_millis(500);
    pub const SIZE: (i32, i32) = (1200, 800);

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    pub enum AppKind {
        Rustyfiles,
        Explorer,
        Files,
        FilePilot,
        Arke,
        ExplorerPlusPlus,
        DoubleCommander,
        Sigma,
    }

    impl AppKind {
        pub fn name(self) -> &'static str {
            match self {
                AppKind::Rustyfiles => "Rust Files",
                AppKind::Explorer => "File Explorer",
                AppKind::Files => "Files",
                AppKind::FilePilot => "File Pilot",
                AppKind::Arke => "Arke",
                AppKind::ExplorerPlusPlus => "Explorer++",
                AppKind::DoubleCommander => "Double Commander",
                AppKind::Sigma => "Sigma File Manager",
            }
        }

        pub fn opens_a_folder(self) -> bool {
            self != AppKind::Sigma
        }
    }

    #[derive(Debug, Clone)]
    pub struct App {
        pub kind: AppKind,
        pub exe: PathBuf,
        pub env: Vec<(String, String)>,
    }

    #[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
    pub struct OpenResult {
        pub settled_ms: f64,
        pub window_ms: f64,
        pub cpu_ms: f64,
        pub ram: u64,
        pub peak_ram: u64,
        #[serde(default)]
        pub private: u64,
        #[serde(default)]
        pub private_ws: u64,
        pub shared: bool,
        pub timed_out: bool,
        pub changes: Vec<f64>,
        pub process: String,
    }

    #[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
    pub struct Machine {
        pub cpu: String,
        pub cores: u32,
        pub ram_gb: u32,
        pub windows: String,
        pub disk: String,
    }

    #[derive(Debug, Clone)]
    pub struct Picture {
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
        pub png: Vec<u8>,
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct InProcess {
        pub ms: f64,
        pub cpu_ms: f64,
        pub extra_mb: f64,
    }

    pub fn detect() -> Vec<App> {
        let mut out = Vec::new();
        if let Ok(me) = std::env::current_exe() {
            out.push(App {
                kind: AppKind::Rustyfiles,
                exe: me,
                env: vec![("RUSTYFILES_MULTI_INSTANCE".into(), "1".into())],
            });
        }
        out
    }

    pub fn is_arke_exe(_file: &str) -> bool {
        false
    }

    pub fn measure_open(_app: &App, folder: &Path, _timeout: Duration, cancel: &AtomicBool) -> anyhow::Result<OpenResult> {
        use rf_platform::PlatformFs as _;
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            anyhow::bail!("cancelled");
        }
        let mut count = 0usize;
        let (res, cost) = measure_in_process(|| {
            rf_linux::LinuxPlatform.list_dir(
                folder,
                4096,
                &|| cancel.load(std::sync::atomic::Ordering::Relaxed),
                &mut |batch| count += batch.len(),
            )
        });
        res.map_err(|e| anyhow::anyhow!("listing failed: {e}"))?;
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            anyhow::bail!("cancelled");
        }
        let rss = rf_linux::bench::process_rss_bytes();
        Ok(OpenResult {
            settled_ms: cost.ms,
            window_ms: cost.ms,
            cpu_ms: cost.cpu_ms,
            ram: rss,
            peak_ram: rss,
            private: rss,
            private_ws: rss,
            shared: false,
            timed_out: false,
            changes: vec![count as f64],
            process: "rust-files".into(),
        })
    }

    pub fn measure_launch(_app: &App, _arg: &OsStr, _title: &str, _quiet: Duration, _timeout: Duration, _cancel: &AtomicBool) -> anyhow::Result<OpenResult> {
        anyhow::bail!("external window launch timing is not used on Linux")
    }

    pub fn machine(test_dir: &Path) -> Machine {
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).map(|v| v.trim().to_string()))
            .unwrap_or_else(|| "Linux CPU".to_string());
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let ram_gb = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("MemTotal:"))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|kb| kb.parse::<u64>().ok())
                    .map(|kb| (kb / (1024 * 1024)) as u32)
            })
            .unwrap_or(0);
        Machine {
            cpu,
            cores,
            ram_gb,
            windows: rf_linux::bench::os_pretty_name(),
            disk: rf_linux::bench::disk_label(test_dir),
        }
    }

    pub fn shell_copy_quiet(sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<()> {
        rf_linux::bench::copy_sources_sequential(sources, dest_dir)
    }

    pub fn trash_folder_isolated(folder: &Path, trash_root: &Path) -> anyhow::Result<()> {
        rf_linux::bench::trash_folder_isolated(folder, trash_root)
    }

    pub fn search_shared_index(root: &Path, query: &str, cancel: &AtomicBool) -> anyhow::Result<rf_linux::bench::SearchBenchStats> {
        rf_linux::bench::index_and_search(root, query, cancel)
    }

    pub fn render_card(svg: &str, scale: f32, fonts: &'static [&'static [u8]]) -> anyhow::Result<Picture> {
        use resvg::{tiny_skia, usvg};
        let mut opt = usvg::Options::default();
        let mut db = usvg::fontdb::Database::new();
        for data in fonts {
            db.load_font_data((*data).to_vec());
        }
        db.load_system_fonts();
        opt.fontdb = std::sync::Arc::new(db);
        let tree = usvg::Tree::from_data(svg.as_bytes(), &opt).map_err(|e| anyhow::anyhow!("svg parse: {e}"))?;
        let s = tree.size();
        let scale = scale.max(0.25);
        let width = (s.width() * scale).round().max(1.0) as u32;
        let height = (s.height() * scale).round().max(1.0) as u32;
        let mut pix = tiny_skia::Pixmap::new(width, height).ok_or_else(|| anyhow::anyhow!("invalid card pixmap size"))?;
        resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pix.as_mut());
        let png = pix.encode_png().map_err(|e| anyhow::anyhow!("encode png: {e}"))?;
        let mut bgra = pix.take();
        for px in bgra.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
            px.swap(0, 2);
        }
        Ok(Picture { width, height, rgba: bgra, png })
    }

    pub fn close_test_windows() -> usize {
        0
    }

    pub fn measure_in_process<T>(f: impl FnOnce() -> T) -> (T, InProcess) {
        let rss0 = rf_linux::bench::process_rss_bytes();
        let cpu0 = rf_linux::bench::process_cpu_ms();
        let t0 = Instant::now();
        let val = f();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = (rf_linux::bench::process_cpu_ms() - cpu0).max(0.0);
        let rss1 = rf_linux::bench::process_rss_bytes();
        let extra_mb = rss1.saturating_sub(rss0) as f64 / (1024.0 * 1024.0);
        (val, InProcess { ms, cpu_ms, extra_mb })
    }
}
