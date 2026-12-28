//! Filesystem listing, drives, folder sizes, watchers, search index, and duplicate scanning
//! routed to `rf_linux` (`LinuxPlatform` + `rf_platform` traits).

pub mod listing {
    use std::path::Path;

    use rf_core::Entry;
    use rf_platform::PlatformFs as _;

    #[derive(Debug)]
    pub enum ListError {
        NotFound,
        AccessDenied,
        InvalidName,
        NotReady,
        NetworkPath,
        ServerSilent,
        Os(String),
        Cancelled,
    }

    impl std::fmt::Display for ListError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::NotFound => f.write_str("Klasör bulunamadı"),
                Self::AccessDenied => f.write_str("Erişim reddedildi"),
                Self::InvalidName => f.write_str("Geçersiz klasör adı"),
                Self::NotReady => f.write_str("Sürücü hazır değil"),
                Self::NetworkPath => f.write_str("Ağ yolu bulunamadı"),
                Self::ServerSilent => f.write_str("Sunucu cevap vermiyor"),
                Self::Os(code) => write!(f, "Listeleme hatası ({code})"),
                Self::Cancelled => f.write_str("İptal edildi"),
            }
        }
    }

    impl std::error::Error for ListError {}

    impl From<rf_platform::ListError> for ListError {
        fn from(e: rf_platform::ListError) -> Self {
            match e {
                rf_platform::ListError::NotFound => Self::NotFound,
                rf_platform::ListError::AccessDenied => Self::AccessDenied,
                rf_platform::ListError::InvalidName => Self::InvalidName,
                rf_platform::ListError::NotReady => Self::NotReady,
                rf_platform::ListError::NetworkPath => Self::NetworkPath,
                rf_platform::ListError::ServerSilent => Self::ServerSilent,
                rf_platform::ListError::Os(c) => Self::Os(c),
                rf_platform::ListError::Cancelled => Self::Cancelled,
            }
        }
    }

    pub fn list_dir(
        dir: &Path,
        batch_size: usize,
        cancelled: &dyn Fn() -> bool,
        on_batch: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<usize, ListError> {
        let mut count = 0usize;
        rf_linux::LinuxPlatform
            .list_dir(dir, batch_size, cancelled, &mut |batch| {
                count += batch.len();
                on_batch(batch);
            })
            .map_err(ListError::from)?;
        Ok(count)
    }

    pub fn has_subfolder(dir: &Path) -> Option<bool> {
        let rd = std::fs::read_dir(dir).ok()?;
        for entry in rd.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                return Some(true);
            }
        }
        Some(false)
    }

    pub fn stat_entry(dir: &Path, name: &str) -> Result<Option<Entry>, ListError> {
        let p = dir.join(name);
        let Ok(m) = std::fs::symlink_metadata(&p) else {
            return Ok(None);
        };
        let kind = if m.is_dir() { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
        let size = if m.is_dir() { 0 } else { m.len() };
        Ok(Some(Entry::new(
            name,
            kind,
            size,
            crate::platform::host::modified_ms(&m),
            crate::platform::host::created_ms(&m),
            crate::platform::host::file_attributes(&p, &m),
        )))
    }
}

pub use listing::list_dir;
pub use listing::has_subfolder;
pub use listing::stat_entry;

pub mod drives {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use rf_platform::PlatformFs as _;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum DriveKind {
        Fixed,
        Removable,
        Network,
        Optical,
        RamDisk,
        Unknown,
    }

    #[derive(Debug, Clone)]
    pub struct Drive {
        pub root: PathBuf,
        pub letter: char,
        pub label: String,
        pub kind: DriveKind,
        pub total: u64,
        pub free: u64,
        pub fs: String,
        pub external: bool,
        pub no_media: bool,
    }

    impl Drive {
        pub fn display_name(&self) -> String {
            if !self.label.is_empty() {
                self.label.clone()
            } else {
                self.root.display().to_string()
            }
        }

        pub fn used_fraction(&self) -> f32 {
            if self.total == 0 {
                0.0
            } else {
                1.0 - self.free as f32 / self.total as f32
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Bus {
        Nvme,
        Sata,
        Usb,
        Sd,
        Raid,
        Spaces,
        Scsi,
        Virtual,
        Other(u32),
    }

    #[derive(Debug, Clone, Default)]
    pub struct DiskInfo {
        pub bus: Option<Bus>,
        pub model: Option<String>,
        pub seek_penalty: Option<bool>,
        pub removable: bool,
        pub host_memory_buffer_kib: Option<(u32, u32)>,
    }

    impl DiskInfo {
        pub fn dramless(&self) -> Option<bool> {
            self.host_memory_buffer_kib.map(|(preferred, min)| preferred > 0 || min > 0)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub enum DiskKind {
        Hdd,
        SataSsd,
        NvmeSsd,
        DramlessSsd,
        UsbStick,
        Network,
        Unknown,
    }

    impl DiskKind {
        pub const CHOICES: [DiskKind; 6] = [
            DiskKind::Hdd,
            DiskKind::SataSsd,
            DiskKind::NvmeSsd,
            DiskKind::DramlessSsd,
            DiskKind::UsbStick,
            DiskKind::Network,
        ];
    }

    static HIDDEN: AtomicU32 = AtomicU32::new(0);

    pub fn letter_bit(letter: char) -> Option<u32> {
        let l = letter.to_ascii_uppercase();
        l.is_ascii_uppercase().then(|| 1u32 << (l as u8 - b'A'))
    }

    pub fn mask_of_letters<S: AsRef<str>>(letters: &[S]) -> u32 {
        let mut mask = 0u32;
        for s in letters {
            if let Some(c) = s.as_ref().chars().next().and_then(letter_bit) {
                mask |= c;
            }
        }
        mask
    }

    pub fn letters_of_mask(mask: u32) -> Vec<char> {
        (0..26u8)
            .filter(|i| mask & (1u32 << i) != 0)
            .map(|i| (b'A' + i) as char)
            .collect()
    }

    pub fn set_hidden(mask: u32) {
        HIDDEN.store(mask, Ordering::Relaxed);
    }

    pub fn hidden() -> u32 {
        HIDDEN.load(Ordering::Relaxed)
    }

    pub fn policy_hidden() -> u32 {
        0
    }

    pub fn list_drives() -> Vec<Drive> {
        rf_linux::LinuxPlatform
            .list_drives()
            .into_iter()
            .map(|d| Drive {
                root: d.root,
                letter: '/',
                label: d.label,
                kind: match d.kind {
                    rf_platform::DriveKind::Fixed => DriveKind::Fixed,
                    rf_platform::DriveKind::Removable => DriveKind::Removable,
                    rf_platform::DriveKind::Network => DriveKind::Network,
                    rf_platform::DriveKind::Optical => DriveKind::Optical,
                    rf_platform::DriveKind::RamDisk => DriveKind::RamDisk,
                    rf_platform::DriveKind::Unknown => DriveKind::Unknown,
                },
                total: d.total,
                free: d.free,
                fs: d.fs,
                external: d.external,
                no_media: false,
            })
            .collect()
    }

    pub fn visible_drives() -> Vec<Drive> {
        list_drives()
    }

    pub fn letter_present(_letter: char) -> bool {
        false
    }

    pub fn share_label(_share: &str) -> Option<String> {
        None
    }

    pub fn mapped_label(_share: &str) -> Option<String> {
        None
    }

    pub fn set_mapped_label(_share: &str, _label: &str) -> std::io::Result<()> {
        Ok(())
    }

    pub fn share_of(_letter: char) -> Option<String> {
        None
    }

    pub fn mapped_drives() -> Vec<(char, String)> {
        Vec::new()
    }

    pub fn is_network_path(p: &std::path::Path) -> bool {
        let s = p.to_string_lossy();
        s.starts_with("//") || s.starts_with("smb://") || s.starts_with("sftp://")
    }

    pub fn is_removable(_path: &std::path::Path) -> bool {
        false
    }

    pub fn slow_to_read(path: &std::path::Path) -> bool {
        is_network_path(path)
    }

    pub fn drive_mask() -> u32 {
        0
    }

    pub fn seek_penalty(_path: &std::path::Path) -> Option<bool> {
        Some(false)
    }

    pub fn disk_info(_path: &std::path::Path) -> DiskInfo {
        DiskInfo { bus: Some(Bus::Nvme), model: None, seek_penalty: Some(false), removable: false, host_memory_buffer_kib: Some((0, 0)) }
    }

    pub fn kind_from(i: &DiskInfo) -> DiskKind {
        if i.removable {
            DiskKind::UsbStick
        } else if i.seek_penalty == Some(true) {
            DiskKind::Hdd
        } else if matches!(i.bus, Some(Bus::Nvme)) {
            DiskKind::NvmeSsd
        } else {
            DiskKind::SataSsd
        }
    }

    pub fn disk_kind(path: &std::path::Path) -> DiskKind {
        if is_network_path(path) {
            DiskKind::Network
        } else {
            DiskKind::NvmeSsd
        }
    }
}

pub mod foldersize {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use parking_lot::Mutex;
    use rf_platform::PlatformFs as _;

    pub const PERSIST_LIMIT: usize = 20_000;

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct FolderSize {
        pub bytes: u64,
        pub files: u64,
        pub dirs: u64,
        pub allocated: Option<u64>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SizeState {
        Partial(u64),
        Provisional(FolderSize),
        Done(FolderSize),
    }

    pub struct FolderSizeCache {
        map: Mutex<HashMap<PathBuf, FolderSize>>,
    }

    impl FolderSizeCache {
        pub fn new(_capacity: usize) -> Self {
            Self { map: Mutex::new(HashMap::new()) }
        }

        pub fn get(&self, dir: &Path) -> Option<FolderSize> {
            self.map.lock().get(dir).copied()
        }

        pub fn provisional(&self, dir: &Path) -> Option<FolderSize> {
            self.get(dir)
        }

        pub fn insert(&self, dir: &Path, size: FolderSize) {
            self.map.lock().insert(dir.to_path_buf(), size);
        }

        pub fn invalidate(&self, dir: &Path) {
            self.map.lock().remove(dir);
        }

        pub fn invalidate_up(&self, dir: &Path) {
            let mut m = self.map.lock();
            let mut cur = Some(dir);
            while let Some(d) = cur {
                m.remove(d);
                cur = d.parent();
            }
        }

        pub fn clear(&self) {
            self.map.lock().clear();
        }

        pub fn save_to(&self, _path: &Path, _limit: usize) -> std::io::Result<()> {
            Ok(())
        }

        pub fn load_from(&self, _path: &Path) -> usize {
            0
        }

        pub fn persist(&'static self, _path: PathBuf) {}

        pub fn get_or_compute(
            &self,
            dir: &Path,
            cancelled: &dyn Fn() -> bool,
            progress: &mut dyn FnMut(&FolderSize),
        ) -> anyhow::Result<FolderSize> {
            if let Some(s) = self.get(dir) {
                progress(&s);
                return Ok(s);
            }
            let info = rf_linux::LinuxPlatform.folder_size(dir, cancelled)?;
            let fs = FolderSize { bytes: info.bytes, files: info.files, dirs: info.dirs, allocated: info.allocated };
            progress(&fs);
            self.insert(dir, fs);
            Ok(fs)
        }
    }

    pub fn shared_cache() -> &'static FolderSizeCache {
        static CACHE: OnceLock<FolderSizeCache> = OnceLock::new();
        CACHE.get_or_init(|| FolderSizeCache::new(PERSIST_LIMIT))
    }

    pub fn folder_size(
        dir: &Path,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(&FolderSize),
    ) -> Option<FolderSize> {
        let info = rf_linux::LinuxPlatform.folder_size(dir, cancelled).ok()?;
        let fs = FolderSize { bytes: info.bytes, files: info.files, dirs: info.dirs, allocated: info.allocated };
        progress(&fs);
        shared_cache().insert(dir, fs);
        Some(fs)
    }

    pub struct SizeBatch {
        states: Vec<Mutex<SizeState>>,
        done_count: AtomicUsize,
        cancel: Arc<AtomicBool>,
    }

    impl SizeBatch {
        pub fn start(dirs: Vec<PathBuf>) -> Arc<Self> {
            let n = dirs.len();
            let states = dirs
                .iter()
                .map(|d| {
                    Mutex::new(match shared_cache().provisional(d) {
                        Some(fs) => SizeState::Provisional(fs),
                        None => SizeState::Partial(0),
                    })
                })
                .collect();
            let b = Arc::new(Self {
                states,
                done_count: AtomicUsize::new(0),
                cancel: Arc::new(AtomicBool::new(false)),
            });
            for (i, dir) in dirs.into_iter().enumerate() {
                let batch = b.clone();
                    std::thread::Builder::new()
                    .name("rf-foldersize".into())
                    .spawn(move || {
                        let c = batch.cancel.clone();
                        if let Ok(inf) = rf_linux::LinuxPlatform.folder_size(&dir, &|| c.load(Ordering::Relaxed)) {
                            let fs = FolderSize { bytes: inf.bytes, files: inf.files, dirs: inf.dirs, allocated: inf.allocated };
                            shared_cache().insert(&dir, fs);
                            *batch.states[i].lock() = SizeState::Done(fs);
                        } else {
                            *batch.states[i].lock() = SizeState::Done(FolderSize::default());
                        }
                        batch.done_count.fetch_add(1, Ordering::Relaxed);
                    })
                    .ok();
            }
            let _ = n;
            b
        }

        pub fn len(&self) -> usize {
            self.states.len()
        }

        pub fn is_empty(&self) -> bool {
            self.states.is_empty()
        }

        pub fn state(&self, i: usize) -> SizeState {
            *self.states[i].lock()
        }

        pub fn totals(&self, i: usize) -> FolderSize {
            match *self.states[i].lock() {
                SizeState::Done(fs) | SizeState::Provisional(fs) => fs,
                SizeState::Partial(b) => FolderSize { bytes: b, ..Default::default() },
            }
        }

        pub fn finished(&self) -> bool {
            self.done_count.load(Ordering::Relaxed) >= self.states.len()
        }

        pub fn cancel(&self) {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
}

pub mod watch {
    use std::path::Path;
    use std::time::Duration;

    use rf_platform::PlatformWatcher as _;

    pub struct DirWatch {
        _w: Box<dyn rf_platform::WatchHandle>,
    }

    #[derive(Debug, Default, Clone)]
    pub struct Changes {
        pub names: Vec<String>,
        pub rescan: bool,
    }

    pub fn watch_dir(dir: &Path, debounce: Duration, on_change: impl Fn() + Send + Sync + 'static) -> anyhow::Result<DirWatch> {
        let w = rf_linux::LinuxPlatform.watch_dir(dir, debounce, Box::new(move |_| on_change()))?;
        Ok(DirWatch { _w: w })
    }

    pub fn watch_dir_changes(
        dir: &Path,
        debounce: Duration,
        on_change: impl Fn(Changes) + Send + Sync + 'static,
    ) -> anyhow::Result<DirWatch> {
        let w = rf_linux::LinuxPlatform.watch_dir(
            dir,
            debounce,
            Box::new(move |dc| {
                on_change(Changes { names: dc.names, rescan: dc.rescan });
            }),
        )?;
        Ok(DirWatch { _w: w })
    }
}

pub mod tree_watch {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub struct TreeWatch {
        _w: crate::platform::watch::DirWatch,
    }

    #[derive(Debug, Default, Clone)]
    pub struct TreeChanges {
        pub paths: Vec<PathBuf>,
        pub rescan: bool,
    }

    pub fn watch_tree(
        dir: &Path,
        debounce: Duration,
        on_change: impl Fn(TreeChanges) + Send + Sync + 'static,
    ) -> anyhow::Result<TreeWatch> {
        let root = dir.to_path_buf();
        let w = crate::platform::watch::watch_dir_changes(dir, debounce, move |c| {
            let paths = c.names.into_iter().map(|n| root.join(n)).collect();
            on_change(TreeChanges { paths, rescan: c.rescan });
        })?;
        Ok(TreeWatch { _w: w })
    }
}

pub mod nameindex {
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use parking_lot::{Mutex, RwLock};

    static EXCLUDED: OnceLock<RwLock<Vec<PathBuf>>> = OnceLock::new();

    fn excluded_store() -> &'static RwLock<Vec<PathBuf>> {
        EXCLUDED.get_or_init(|| RwLock::new(Vec::new()))
    }

    pub fn bench_plain_listing(_on: bool) {}

    pub fn set_excluded(dirs: &[PathBuf]) {
        *excluded_store().write() = dirs.to_vec();
    }

    pub fn default_excluded_names() -> &'static [&'static str] {
        &[".git", "node_modules", "target", ".cache"]
    }

    pub fn skipped(dir: &Path) -> bool {
        let mut cfg = rf_linux::nameindex::IndexConfig::default();
        cfg.excluded_paths.extend(excluded_store().read().iter().cloned());
        cfg.is_excluded_path(Path::new("/"), dir)
    }

    pub struct RefreshPlan;
    pub struct Refresh;

    pub fn read_refresh(_plan: RefreshPlan, _cancel: &AtomicBool) -> Refresh {
        Refresh
    }

    pub struct Index {
        inner: rf_linux::nameindex::SharedNameIndex,
        root: PathBuf,
    }

    impl Index {
        pub fn build(root: &Path, cancel: &AtomicBool) -> Self {
            let mut cfg = rf_linux::nameindex::IndexConfig::default();
            cfg.excluded_paths.extend(excluded_store().read().iter().cloned());
            let idx = rf_linux::nameindex::SharedNameIndex::crawl(root, cfg.clone(), Some(cancel))
                .unwrap_or_else(|_| rf_linux::nameindex::SharedNameIndex::new(rf_linux::nameindex::NameIndex::new(root.to_path_buf(), cfg)));
            Self { inner: idx, root: root.to_path_buf() }
        }

        pub fn shared(&self) -> &rf_linux::nameindex::SharedNameIndex {
            &self.inner
        }

        pub fn root(&self) -> &Path {
            &self.root
        }

        pub fn len(&self) -> usize {
            self.inner.active_len()
        }

        pub fn is_empty(&self) -> bool {
            self.inner.active_len() == 0
        }

        pub fn live(&self) -> usize {
            self.inner.active_len()
        }

        pub fn memory(&self) -> usize {
            self.inner.estimated_memory_bytes()
        }

        pub fn search_with_cancel(
            &self,
            pattern: &str,
            under: Option<&Path>,
            include_hidden: bool,
            max: usize,
            cancel: &AtomicBool,
        ) -> Option<Vec<PathBuf>> {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let res = self.inner.search(&rf_linux::nameindex::SearchOptions {
                query: pattern,
                under,
                include_hidden,
                max_results: max,
                cancel: Some(cancel),
            });
            if res.cancelled && res.hits.is_empty() {
                return None;
            }
            Some(res.hits.into_iter().map(|h| h.path).collect())
        }

        pub fn search(&self, pattern: &str, under: Option<&Path>, include_hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
            let cancel = AtomicBool::new(false);
            self.search_with_cancel(pattern, under, include_hidden, max, &cancel)
        }

        pub fn search_ranked_with_cancel(
            &self,
            pattern: &str,
            under: Option<&Path>,
            include_hidden: bool,
            max: usize,
            cancel: &AtomicBool,
            rank: &(dyn Fn(&str) -> Option<i32> + Sync),
        ) -> Option<Vec<(i32, PathBuf)>> {
            let paths = self.search_with_cancel(pattern, under, include_hidden, max, cancel)?;
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let mut out: Vec<_> = paths
                .into_iter()
                .filter_map(|p| {
                    let name = p.file_name()?.to_string_lossy();
                    Some((rank(&name)?, p))
                })
                .collect();
            out.sort_by(|a, b| b.0.cmp(&a.0));
            Some(out)
        }

        pub fn search_ranked(
            &self,
            pattern: &str,
            under: Option<&Path>,
            include_hidden: bool,
            max: usize,
            rank: &(dyn Fn(&str) -> Option<i32> + Sync),
        ) -> Option<Vec<(i32, PathBuf)>> {
            let cancel = AtomicBool::new(false);
            self.search_ranked_with_cancel(pattern, under, include_hidden, max, &cancel, rank)
        }

        pub fn refresh_dirs(&mut self, _dirs: &[PathBuf], _cancel: &AtomicBool) {}
        pub fn plan_refresh(&self, _dirs: &[PathBuf]) -> RefreshPlan {
            RefreshPlan
        }
        pub fn apply_refresh(&mut self, _r: Refresh) -> bool {
            false
        }
        pub fn compact(&mut self) {}
        pub fn save(&self, _path: &Path) -> std::io::Result<()> {
            Ok(())
        }
        pub fn load(path: &Path) -> std::io::Result<Self> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, path.display().to_string()))
        }
        pub fn heaviest(&self, _n: usize, _depth_limit: usize) -> Vec<(PathBuf, usize)> {
            Vec::new()
        }
    }

    pub fn refresh_locked(lock: &parking_lot::RwLock<Option<Index>>, dirs: &[PathBuf], cancel: &AtomicBool) {
        if let Some(first) = dirs.first() {
            let built = Index::build(first, cancel);
            *lock.write() = Some(built);
        }
    }

    pub fn catch_up_locked(_lock: &parking_lot::RwLock<Option<Index>>, _cancel: &AtomicBool) -> Result<usize, ()> {
        Ok(0)
    }

    static _DUMMY: Mutex<()> = Mutex::new(());
}

pub mod indexer {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, OnceLock};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    use parking_lot::RwLock;
    use rf_linux::watcher::{IndexWatcher, WatcherStatus};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum State {
        Building,
        Ready,
        Failed,
    }

    struct GlobalIndexer {
        roots: RwLock<Vec<(PathBuf, State, Arc<RwLock<Option<super::nameindex::Index>>>)>>,
        watchers: RwLock<Vec<IndexWatcher>>,
        warning: RwLock<Option<String>>,
        epoch: AtomicU64,
        cancel: AtomicBool,
    }

    fn global() -> &'static GlobalIndexer {
        static IDX: OnceLock<GlobalIndexer> = OnceLock::new();
        IDX.get_or_init(|| GlobalIndexer {
            roots: RwLock::new(Vec::new()),
            watchers: RwLock::new(Vec::new()),
            warning: RwLock::new(None),
            epoch: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
        })
    }

    pub fn release_drive(_letter: char) -> usize {
        0
    }

    pub fn start(roots: Vec<PathBuf>, _dir: PathBuf) {
        let g = global();
        let epoch = g.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        g.cancel.store(false, Ordering::Relaxed);
        g.watchers.write().clear();
        *g.warning.write() = None;
        let entries: Vec<_> = roots
            .iter()
            .map(|r| (r.clone(), State::Building, Arc::new(RwLock::new(None))))
            .collect();
        *g.roots.write() = entries.clone();
        for (idx, (root, _, slot)) in entries.into_iter().enumerate() {
            std::thread::Builder::new()
                .name("rf-linux-indexer".into())
                .spawn(move || {
                    let built = super::nameindex::Index::build(&root, &global().cancel);
                    if global().cancel.load(Ordering::Relaxed) || global().epoch.load(Ordering::Acquire) != epoch {
                        return;
                    }
                    let shared = built.shared().clone();
                    *slot.write() = Some(built);
                    if let Some(entry) = global().roots.write().get_mut(idx) {
                        entry.1 = State::Ready;
                    }
                    match IndexWatcher::start(shared, Duration::from_millis(120)) {
                        Ok(w) => {
                            if let WatcherStatus::WatchLimitReached { warning, .. } = w.status() {
                                log::warn!("quick search index watcher: {warning}");
                                let mut warn_slot = global().warning.write();
                                if warn_slot.is_none() {
                                    *warn_slot = Some(warning);
                                }
                            }
                            if !global().cancel.load(Ordering::Relaxed) && global().epoch.load(Ordering::Acquire) == epoch {
                                global().watchers.write().push(w);
                            }
                        }
                        Err(e) => {
                            let msg = format!("index watcher unavailable: {e}");
                            log::warn!("{msg}");
                            let mut warn_slot = global().warning.write();
                            if warn_slot.is_none() {
                                *warn_slot = Some(msg);
                            }
                        }
                    }
                })
                .ok();
        }
    }

    pub fn stop() {
        let g = global();
        g.epoch.fetch_add(1, Ordering::AcqRel);
        g.cancel.store(true, Ordering::Relaxed);
        g.watchers.write().clear();
        g.roots.write().clear();
        *g.warning.write() = None;
    }

    /// Returns any active `inotify` watch-limit (`ENOSPC`) or watcher warning message.
    pub fn watch_warning() -> Option<String> {
        let g = global();
        for w in g.watchers.read().iter() {
            if let WatcherStatus::WatchLimitReached { warning, .. } = w.status() {
                return Some(warning);
            }
        }
        g.warning.read().clone()
    }

    pub fn search(pattern: &str, under: &Path, include_hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
        let roots = global().roots.read();
        let mut out = Vec::new();
        for (root, st, idx) in roots.iter() {
            if *st != State::Ready {
                continue;
            }
            if under.starts_with(root) || root.starts_with(under) {
                if let Some(guard) = idx.read().as_ref()
                    && let Some(mut hits) = guard.search(pattern, Some(under), include_hidden, max.saturating_sub(out.len()))
                {
                    out.append(&mut hits);
                }
            }
            if out.len() >= max {
                break;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn search_ranked_cancelable(
        pattern: &str,
        under: &Path,
        include_hidden: bool,
        max: usize,
        cancel: &AtomicBool,
        rank: &(dyn Fn(&str) -> Option<i32> + Sync),
    ) -> Option<Vec<(i32, PathBuf)>> {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let roots = global().roots.read();
        let mut out = Vec::new();
        for (root, st, idx) in roots.iter() {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if *st != State::Ready {
                continue;
            }
            if under.starts_with(root) || root.starts_with(under) {
                if let Some(guard) = idx.read().as_ref()
                    && let Some(mut hits) =
                        guard.search_ranked_with_cancel(pattern, Some(under), include_hidden, max.saturating_sub(out.len()), cancel, rank)
                {
                    out.append(&mut hits);
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn search_ranked(
        pattern: &str,
        under: &Path,
        include_hidden: bool,
        max: usize,
        rank: &(dyn Fn(&str) -> Option<i32> + Sync),
    ) -> Option<Vec<(i32, PathBuf)>> {
        let cancel = AtomicBool::new(false);
        search_ranked_cancelable(pattern, under, include_hidden, max, &cancel, rank)
    }

    pub fn status() -> Vec<(PathBuf, State, usize, usize)> {
        global()
            .roots
            .read()
            .iter()
            .map(|(r, st, idx)| {
                let guard = idx.read();
                let (len, mem) = guard.as_ref().map_or((0, 0), |i| (i.live(), i.memory()));
                (r.clone(), *st, len, mem)
            })
            .collect()
    }

    pub fn local_roots(_hard_drives: bool) -> Vec<PathBuf> {
        dirs::home_dir().into_iter().collect()
    }

    pub fn network_roots() -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn roots_for_letters(_letters: &[String]) -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn running() -> bool {
        !global().roots.read().is_empty()
    }
}

pub mod search {
    use std::path::PathBuf;

    use rf_core::Entry;

    #[derive(Debug, Clone)]
    pub struct SearchQuery {
        pub root: PathBuf,
        pub pattern: String,
        pub include_hidden: bool,
        pub max_results: usize,
    }

    #[derive(Debug, Clone)]
    pub struct SearchHit {
        pub path: PathBuf,
        pub entry: Entry,
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct SearchStats {
        pub dirs_scanned: usize,
        pub entries_scanned: usize,
        pub hits: usize,
        pub skipped_dirs: usize,
        pub truncated: bool,
        pub cancelled: bool,
    }

    pub fn search(
        q: &SearchQuery,
        cancelled: &dyn Fn() -> bool,
        on_batch: &mut dyn FnMut(Vec<SearchHit>),
    ) -> anyhow::Result<SearchStats> {
        let mut stats = SearchStats::default();
        let needle = q.pattern.to_lowercase();
        let mut stack = vec![q.root.clone()];
        let mut batch = Vec::with_capacity(64);
        while let Some(dir) = stack.pop() {
            if cancelled() {
                stats.cancelled = true;
                break;
            }
            stats.dirs_scanned += 1;
            let Ok(rd) = std::fs::read_dir(&dir) else {
                stats.skipped_dirs += 1;
                continue;
            };
            for ent in rd.flatten() {
                if cancelled() {
                    stats.cancelled = true;
                    break;
                }
                stats.entries_scanned += 1;
                let name = ent.file_name().to_string_lossy().into_owned();
                if !q.include_hidden && name.starts_with('.') {
                    continue;
                }
                let p = ent.path();
                let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
                if m.is_dir() && !m.file_type().is_symlink() {
                    stack.push(p.clone());
                }
                if name.to_lowercase().contains(&needle) {
                    let kind = if m.is_dir() { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
                    let e = Entry::new(
                        &name,
                        kind,
                        if m.is_dir() { 0 } else { m.len() },
                        crate::platform::host::modified_ms(&m),
                        crate::platform::host::created_ms(&m),
                        crate::platform::host::file_attributes(&p, &m),
                    );
                    batch.push(SearchHit { path: p, entry: e });
                    stats.hits += 1;
                    if batch.len() >= 64 {
                        on_batch(std::mem::take(&mut batch));
                    }
                    if stats.hits >= q.max_results {
                        stats.truncated = true;
                        break;
                    }
                }
            }
            if stats.truncated || stats.cancelled {
                break;
            }
        }
        if !batch.is_empty() {
            on_batch(batch);
        }
        Ok(stats)
    }
}

pub mod duplicates {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

    use parking_lot::Mutex;

    pub const HEAD: u64 = 64 * 1024;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Phase {
        Sizes = 0,
        Starts = 1,
        Whole = 2,
        Done = 3,
    }

    #[derive(Default)]
    pub struct Progress {
        phase: AtomicU8,
        pub files_done: AtomicU64,
        pub files_total: AtomicU64,
        pub bytes_done: AtomicU64,
        pub bytes_total: AtomicU64,
    }

    impl Progress {
        pub fn phase(&self) -> Phase {
            match self.phase.load(Ordering::Relaxed) {
                0 => Phase::Sizes,
                1 => Phase::Starts,
                2 => Phase::Whole,
                _ => Phase::Done,
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct Dup {
        pub path: PathBuf,
        pub modified: u64,
        pub links: Vec<PathBuf>,
    }

    #[derive(Debug, Clone)]
    pub struct Group {
        pub size: u64,
        pub files: Vec<Dup>,
    }

    impl Group {
        pub fn wasted(&self) -> u64 {
            self.size.saturating_mul(self.files.len().saturating_sub(1) as u64)
        }
    }

    #[derive(Debug, Clone, Default)]
    pub struct Outcome {
        pub groups: Vec<Group>,
        pub skipped: u32,
        pub cancelled: bool,
    }

    #[derive(Debug, Clone)]
    pub struct Candidate {
        pub path: PathBuf,
        pub size: u64,
    }

    pub fn size_groups(
        tree: &crate::platform::diskusage::DiskTree,
        under: u32,
        min: u64,
        cancel: &AtomicBool,
    ) -> Vec<Vec<Candidate>> {
        use std::collections::HashMap;
        let mut by_size: HashMap<u64, Vec<Candidate>> = HashMap::new();
        tree.visit_files(under, |id| {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let sz = tree.size(id);
            if sz >= min && sz > 0 {
                by_size.entry(sz).or_default().push(Candidate { path: tree.path(id), size: sz });
            }
        });
        by_size.into_values().filter(|g| g.len() >= 2).collect()
    }

    pub fn unchanged(path: &Path, size: u64, modified: u64) -> bool {
        let Ok(m) = std::fs::symlink_metadata(path) else { return false };
        let ms = crate::platform::host::modified_ms(&m).max(0) as u64;
        m.len() == size && ms == modified
    }

    fn hash_prefix(path: &Path, limit: Option<u64>) -> anyhow::Result<[u8; 32]> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut f = std::fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut rem = limit;
        loop {
            let want = match rem {
                Some(0) => break,
                Some(r) => (r as usize).min(buf.len()),
                None => buf.len(),
            };
            let n = f.read(&mut buf[..want])?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            if let Some(r) = &mut rem {
                *r -= n as u64;
            }
        }
        Ok(hasher.finalize().into())
    }

    pub fn find(
        groups: Vec<Vec<Candidate>>,
        _threads: usize,
        cancel: &AtomicBool,
        progress: &Progress,
    ) -> Outcome {
        use std::collections::HashMap;
        progress.phase.store(1, Ordering::Relaxed);
        let head_total: u64 = groups.iter().map(|g| g.len() as u64).sum();
        progress.files_total.store(head_total, Ordering::Relaxed);
        let mut skipped = 0u32;
        let mut by_head: Vec<Vec<Candidate>> = Vec::new();
        for g in groups {
            if cancel.load(Ordering::Relaxed) {
                progress.phase.store(3, Ordering::Relaxed);
                return Outcome { groups: Vec::new(), skipped, cancelled: true };
            }
            let sz = g[0].size;
            let mut map: HashMap<[u8; 32], Vec<Candidate>> = HashMap::new();
            for c in g {
                if cancel.load(Ordering::Relaxed) {
                    progress.phase.store(3, Ordering::Relaxed);
                    return Outcome { groups: Vec::new(), skipped, cancelled: true };
                }
                match hash_prefix(&c.path, Some(HEAD)) {
                    Ok(h) => map.entry(h).or_default().push(c),
                    Err(_) => skipped += 1,
                }
                progress.files_done.fetch_add(1, Ordering::Relaxed);
                progress.bytes_done.fetch_add(sz.min(HEAD), Ordering::Relaxed);
            }
            by_head.extend(map.into_values().filter(|v| v.len() >= 2));
        }

        progress.phase.store(2, Ordering::Relaxed);
        let whole_files: u64 = by_head.iter().map(|g| g.len() as u64).sum();
        let whole_bytes: u64 = by_head.iter().map(|g| g.iter().map(|c| c.size).sum::<u64>()).sum();
        progress.files_done.store(0, Ordering::Relaxed);
        progress.files_total.store(whole_files, Ordering::Relaxed);
        progress.bytes_done.store(0, Ordering::Relaxed);
        progress.bytes_total.store(whole_bytes, Ordering::Relaxed);

        let mut out_groups = Vec::new();
        for g in by_head {
            if cancel.load(Ordering::Relaxed) {
                progress.phase.store(3, Ordering::Relaxed);
                return Outcome { groups: Vec::new(), skipped, cancelled: true };
            }
            let sz = g[0].size;
            let mut map: HashMap<[u8; 32], Vec<Dup>> = HashMap::new();
            for c in g {
                if cancel.load(Ordering::Relaxed) {
                    progress.phase.store(3, Ordering::Relaxed);
                    return Outcome { groups: Vec::new(), skipped, cancelled: true };
                }
                let hash = if sz <= HEAD { hash_prefix(&c.path, Some(HEAD)) } else { hash_prefix(&c.path, None) };
                match hash {
                    Ok(h) => {
                        let modified = std::fs::symlink_metadata(&c.path)
                            .ok()
                            .map(|m| crate::platform::host::modified_ms(&m).max(0) as u64)
                            .unwrap_or(0);
                        map.entry(h).or_default().push(Dup { path: c.path, modified, links: Vec::new() });
                    }
                    Err(_) => skipped += 1,
                }
                progress.files_done.fetch_add(1, Ordering::Relaxed);
                progress.bytes_done.fetch_add(sz, Ordering::Relaxed);
            }
            for files in map.into_values() {
                if files.len() >= 2 {
                    out_groups.push(Group { size: sz, files });
                }
            }
        }
        out_groups.sort_unstable_by(|a, b| b.wasted().cmp(&a.wasted()));
        progress.phase.store(3, Ordering::Relaxed);
        Outcome { groups: out_groups, skipped, cancelled: false }
    }

    pub fn readers_for(_root: &Path) -> usize {
        4
    }

    pub struct DupScan {
        cancel: Arc<AtomicBool>,
        progress: Arc<Progress>,
        result: Arc<Mutex<Option<Outcome>>>,
    }

    impl DupScan {
        pub fn start(tree: Arc<crate::platform::diskusage::DiskTree>, under: u32, min: u64) -> Self {
            let cancel = Arc::new(AtomicBool::new(false));
            let progress = Arc::new(Progress::default());
            let result = Arc::new(Mutex::new(None));
            let c = cancel.clone();
            let p = progress.clone();
            let r = result.clone();
            std::thread::spawn(move || {
                let groups = size_groups(&tree, under, min, &c);
                let out = find(groups, 4, &c, &p);
                *r.lock() = Some(out);
            });
            Self { cancel, progress, result }
        }

        pub fn progress(&self) -> &Progress {
            &self.progress
        }

        pub fn take(&self) -> Option<Outcome> {
            self.result.lock().take()
        }

        pub fn cancel(&self) {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
}

pub mod everything {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    pub fn forget(_parent: &Path) {}

    pub fn available() -> bool {
        false
    }

    pub fn folder_sizes(_dirs: &[PathBuf]) -> HashMap<PathBuf, u64> {
        HashMap::new()
    }
}

pub mod wsearch {
    use std::path::Path;

    pub fn is_indexed(_root: &Path) -> bool {
        false
    }

    pub fn search(
        _root: &Path,
        _query: &str,
        _max_results: usize,
        _cancelled: &dyn Fn() -> bool,
        _on_batch: &mut dyn FnMut(Vec<super::search::SearchHit>),
    ) -> anyhow::Result<u64> {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::nameindex;

    #[test]
    fn nameindex_respects_cancel_and_exclusions() {
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("rf-fs-idx-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = CleanDir(dir);
        let src = tmp.0.join("src");
        let nm = tmp.0.join("node_modules");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(src.join("alpha.rs"), b"fn a() {}").unwrap();
        std::fs::write(nm.join("alpha.js"), b"// ignored").unwrap();

        let cancel = AtomicBool::new(false);
        let idx = nameindex::Index::build(&tmp.0, &cancel);
        let hits = idx.search_with_cancel("alpha", Some(&tmp.0), true, 16, &cancel).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].ends_with("alpha.rs"));
        assert!(idx.memory() > 0);

        let aborted = AtomicBool::new(true);
        assert!(idx.search_with_cancel("alpha", Some(&tmp.0), true, 16, &aborted).is_none());
    }

    #[test]
    fn duplicates_finds_identical_and_skips_same_size_different_content() {
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("rf-dup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = CleanDir(dir);

        let payload = vec![42u8; 4096];
        let mut other = vec![42u8; 4096];
        other[2000] = 99;
        std::fs::write(tmp.0.join("a.bin"), &payload).unwrap();
        std::fs::write(tmp.0.join("b.bin"), &payload).unwrap();
        std::fs::write(tmp.0.join("c.bin"), &other).unwrap();
        std::fs::write(tmp.0.join("unique.bin"), vec![1u8; 100]).unwrap();

        let cancel = AtomicBool::new(false);
        let du_prog = crate::platform::diskusage::Progress::default();
        let tree = crate::platform::diskusage::DiskTree::build(&tmp.0, &cancel, &du_prog);
        let groups = super::duplicates::size_groups(&tree, 0, 1, &cancel);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 3);

        let dup_prog = super::duplicates::Progress::default();
        let out = super::duplicates::find(groups, 2, &cancel, &dup_prog);
        assert!(!out.cancelled);
        assert_eq!(out.groups.len(), 1);
        assert_eq!(out.groups[0].files.len(), 2);
        assert_eq!(out.groups[0].size, 4096);
    }
}
