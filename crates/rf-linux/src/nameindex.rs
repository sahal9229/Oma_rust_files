//! Memory-efficient deduplicated file-name search index for Linux (`NameIndex` + `SharedNameIndex`).
//!
//! * **Compact layout:** 9 bytes per indexed entry (`dir_id: u32`, `name_id: u32`, `flags: u8`)
//!   plus a deduplicated `Names` arena (original UTF-8 + pre-lowercased bytes) and a deduplicated
//!   `DirTable` (`DirId -> path`).
//! * **Fast parallel crawl:** uses `getdents64` (`O_RDONLY | O_DIRECTORY | O_CLOEXEC`) without
//!   per-file `stat` syscalls, skipping virtual/noisy directories (`/proc`, `/sys`, `/dev`, `/run`,
//!   `.git`, `node_modules`, `target`, `.cache`).
//! * **SIMD query engine:** uses `memchr::memmem::Finder` over pre-lowercased arenas with
//!   multi-token matching, relevance ranking, top-K selection, and `AtomicBool` cancellation.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use memchr::memmem;
use parking_lot::RwLock;
use rayon::prelude::*;

const NONE: u32 = u32::MAX;
const FLAG_DIR: u8 = 1;
const FLAG_HIDDEN: u8 = 2;
const FLAG_SYMLINK: u8 = 4;
const FLAG_REMOVED: u8 = 128;

const DIRENT_RECLEN_OFF: usize = 16;
const DIRENT_TYPE_OFF: usize = 18;
const DIRENT_NAME_OFF: usize = 19;

/// Default excluded directory names and virtual filesystem roots skipped during indexing.
pub const DEFAULT_EXCLUDED_DIRS: &[&str] = &[".git", "node_modules", "target", ".cache"];
pub const DEFAULT_EXCLUDED_PATHS: &[&str] = &["/proc", "/sys", "/dev", "/run"];

/// Browser cache directory names skipped during indexing and `inotify` watching to avoid churn.
const BROWSER_CACHE_DIRS: &[&str] = &[
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "CacheStorage",
    "cache2",
];

/// Relative `(parent, child)` directory pairs (e.g. `.config/google-chrome`) excluded from
/// indexing and `inotify` watching.
const EXCLUDED_SUBPATHS: &[(&str, &str)] = &[
    (".config", "google-chrome"),
    (".config", "google-chrome-beta"),
    (".config", "google-chrome-unstable"),
    (".config", "chromium"),
    (".config", "BraveSoftware"),
    (".config", "microsoft-edge"),
    (".config", "vivaldi"),
    (".config", "opera"),
    (".mozilla", "firefox"),
];

fn has_browser_cache_component(path: &Path) -> bool {
    let mut prev: Option<String> = None;
    for comp in path.components() {
        if let std::path::Component::Normal(os) = comp {
            let name = os.to_string_lossy();
            if BROWSER_CACHE_DIRS.contains(&name.as_ref()) {
                return true;
            }
            if let Some(p) = &prev
                && EXCLUDED_SUBPATHS.iter().any(|&(a, b)| p == a && name == b)
            {
                return true;
            }
            prev = Some(name.into_owned());
        } else {
            prev = None;
        }
    }
    false
}

/// Returns true if `path` falls under `.cache`, `.config/google-chrome`, or other browser cache
/// directories that should not be registered with `inotify`.
pub fn is_excluded_watch_path(path: &Path) -> bool {
    if has_browser_cache_component(path) {
        return true;
    }
    for comp in path.components() {
        if let std::path::Component::Normal(os) = comp
            && os == ".cache"
        {
            return true;
        }
    }
    false
}

/// Configuration controlling crawl exclusions.
#[derive(Debug, Clone)]
pub struct IndexConfig {
    pub excluded_dir_names: HashSet<String>,
    pub excluded_paths: Vec<PathBuf>,
    pub include_hidden_dirs: bool,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            excluded_dir_names: DEFAULT_EXCLUDED_DIRS.iter().map(|s| (*s).to_string()).collect(),
            excluded_paths: DEFAULT_EXCLUDED_PATHS.iter().map(PathBuf::from).collect(),
            include_hidden_dirs: true,
        }
    }
}

impl IndexConfig {
    /// Returns true if directory `path` (with filename `name`) should be skipped from indexing.
    pub fn should_skip_dir(&self, path: &Path, name: &str) -> bool {
        if !self.include_hidden_dirs && name.starts_with('.') {
            return true;
        }
        if self.excluded_dir_names.contains(name) || BROWSER_CACHE_DIRS.contains(&name) {
            return true;
        }
        if has_browser_cache_component(path) {
            return true;
        }
        self.excluded_paths.iter().any(|p| path == p.as_path() || path.starts_with(p))
    }

    /// Returns true if any ancestor component of `path` under `root` is excluded.
    pub fn is_excluded_path(&self, root: &Path, path: &Path) -> bool {
        if self.excluded_paths.iter().any(|p| path == p.as_path() || path.starts_with(p)) {
            return true;
        }
        let rel = path.strip_prefix(root).unwrap_or(path);
        if has_browser_cache_component(rel) {
            return true;
        }
        for comp in rel.components() {
            if let std::path::Component::Normal(os) = comp {
                let name = os.to_string_lossy();
                if self.excluded_dir_names.contains(name.as_ref()) {
                    return true;
                }
            }
        }
        false
    }
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Compact open-addressing 4-byte-per-slot hash table mapping strings in `Names` to `u32` IDs.
#[derive(Debug, Default, Clone)]
struct IdTable {
    slots: Vec<u32>,
    len: usize,
}

impl IdTable {
    fn mask(&self) -> usize {
        self.slots.len() - 1
    }

    fn find(&self, hash: u64, pred: impl Fn(u32) -> bool) -> Option<u32> {
        if self.slots.is_empty() {
            return None;
        }
        let mut at = hash as usize & self.mask();
        loop {
            match self.slots[at] {
                NONE => return None,
                id if pred(id) => return Some(id),
                _ => at = (at + 1) & self.mask(),
            }
        }
    }

    fn insert(&mut self, hash: u64, id: u32, hash_of: impl Fn(u32) -> u64) {
        if (self.len + 1) * 8 > self.slots.len() * 7 {
            self.grow((self.len + 1).max(64), &hash_of);
        }
        let mut at = hash as usize & self.mask();
        while self.slots[at] != NONE {
            at = (at + 1) & self.mask();
        }
        self.slots[at] = id;
        self.len += 1;
    }

    fn grow(&mut self, n: usize, hash_of: &impl Fn(u32) -> u64) {
        let size = (n * 8 / 7 + 1).next_power_of_two().max(64);
        if size <= self.slots.len() {
            return;
        }
        let old = std::mem::replace(&mut self.slots, vec![NONE; size]);
        let mask = size - 1;
        for id in old.into_iter().filter(|&id| id != NONE) {
            let mut at = hash_of(id) as usize & mask;
            while self.slots[at] != NONE {
                at = (at + 1) & mask;
            }
            self.slots[at] = id;
        }
    }

    fn memory_bytes(&self) -> usize {
        self.slots.capacity() * std::mem::size_of::<u32>()
    }
}

/// Deduplicated filename string arena storing both original UTF-8 bytes and pre-lowercased bytes
/// contiguously for zero-allocation SIMD queries.
#[derive(Debug, Clone)]
struct Names {
    orig_bytes: Vec<u8>,
    orig_offs: Vec<u32>,
    lower_bytes: Vec<u8>,
    lower_offs: Vec<u32>,
    table: IdTable,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            orig_bytes: Vec::new(),
            orig_offs: vec![0],
            lower_bytes: Vec::new(),
            lower_offs: vec![0],
            table: IdTable::default(),
        }
    }
}

impl Names {
    fn len(&self) -> usize {
        self.orig_offs.len().saturating_sub(1)
    }

    #[inline]
    fn orig(&self, id: u32) -> &[u8] {
        let i = id as usize;
        let start = self.orig_offs[i] as usize;
        let end = self.orig_offs[i + 1] as usize;
        &self.orig_bytes[start..end]
    }

    #[inline]
    fn lower(&self, id: u32) -> &[u8] {
        let i = id as usize;
        let start = self.lower_offs[i] as usize;
        let end = self.lower_offs[i + 1] as usize;
        &self.lower_bytes[start..end]
    }

    fn intern(&mut self, name: &str) -> u32 {
        let raw = name.as_bytes();
        let h = hash_bytes(raw);
        if let Some(id) = self.table.find(h, |id| self.orig(id) == raw) {
            return id;
        }
        let id = self.len() as u32;
        self.orig_bytes.extend_from_slice(raw);
        self.orig_offs.push(self.orig_bytes.len() as u32);

        if name.is_ascii() {
            let start = self.lower_bytes.len();
            self.lower_bytes.extend_from_slice(raw);
            self.lower_bytes[start..].make_ascii_lowercase();
        } else {
            let lowered = name.to_lowercase();
            self.lower_bytes.extend_from_slice(lowered.as_bytes());
        }
        self.lower_offs.push(self.lower_bytes.len() as u32);

        let orig_bytes = &self.orig_bytes;
        let orig_offs = &self.orig_offs;
        self.table.insert(h, id, |other| {
            let i = other as usize;
            hash_bytes(&orig_bytes[orig_offs[i] as usize..orig_offs[i + 1] as usize])
        });
        id
    }

    fn memory_bytes(&self) -> usize {
        self.orig_bytes.capacity()
            + self.orig_offs.capacity() * 4
            + self.lower_bytes.capacity()
            + self.lower_offs.capacity() * 4
            + self.table.memory_bytes()
    }
}

#[derive(Debug, Clone)]
struct DirRecord {
    path: PathBuf,
    path_lower: String,
    depth: u16,
    removed: bool,
}

/// Deduplicated parent directory table (`DirId -> PathBuf`).
#[derive(Debug, Default, Clone)]
struct DirTable {
    dirs: Vec<DirRecord>,
    by_path: HashMap<PathBuf, u32>,
}

impl DirTable {
    fn intern(&mut self, root_depth: usize, path: PathBuf) -> u32 {
        if let Some(&id) = self.by_path.get(&path) {
            if self.dirs[id as usize].removed {
                self.dirs[id as usize].removed = false;
            }
            return id;
        }
        let id = self.dirs.len() as u32;
        let path_lower = path.to_string_lossy().to_lowercase();
        let depth = path.components().count().saturating_sub(root_depth).min(u16::MAX as usize) as u16;
        self.by_path.insert(path.clone(), id);
        self.dirs.push(DirRecord {
            path,
            path_lower,
            depth,
            removed: false,
        });
        id
    }

    fn get_id(&self, path: &Path) -> Option<u32> {
        self.by_path.get(path).copied().filter(|&id| !self.dirs[id as usize].removed)
    }

    fn memory_bytes(&self) -> usize {
        let records_heap: usize = self
            .dirs
            .iter()
            .map(|d| d.path.capacity() + d.path_lower.capacity() + std::mem::size_of::<DirRecord>())
            .sum();
        records_heap + self.by_path.capacity() * (std::mem::size_of::<PathBuf>() + 8)
    }
}

/// Query parameters for [`NameIndex::search`].
#[derive(Debug, Clone)]
pub struct SearchOptions<'a> {
    pub query: &'a str,
    pub under: Option<&'a Path>,
    pub include_hidden: bool,
    pub max_results: usize,
    pub cancel: Option<&'a AtomicBool>,
}

/// Ranked search hit returned by [`NameIndex::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub score: i32,
}

/// Result summary for a search query.
#[derive(Debug, Clone, Default)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub cancelled: bool,
    pub scanned_entries: usize,
}

/// Live incremental filesystem event applied from `inotify` watcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexFsEvent {
    Created(PathBuf),
    Removed(PathBuf),
    Renamed { from: PathBuf, to: PathBuf },
    RescanDir(PathBuf),
}

/// Memory-efficient deduplicated file-name index for Linux.
#[derive(Debug, Clone)]
pub struct NameIndex {
    root: PathBuf,
    root_depth: usize,
    config: IndexConfig,
    /// Struct-of-arrays entry storage: 9 bytes per entry (`dir_id`, `name_id`, `flags`).
    dir_ids: Vec<u32>,
    name_ids: Vec<u32>,
    flags: Vec<u8>,
    dirs: DirTable,
    names: Names,
    /// `(dir_id, name_id)` -> entry index for O(1) incremental `inotify` create/remove/rename.
    entry_lookup: HashMap<(u32, u32), u32>,
    removed_count: usize,
}

impl NameIndex {
    /// Creates an empty index rooted at `root`.
    pub fn new(root: PathBuf, config: IndexConfig) -> Self {
        let root_depth = root.components().count();
        let mut idx = Self {
            root: root.clone(),
            root_depth,
            config,
            dir_ids: Vec::new(),
            name_ids: Vec::new(),
            flags: Vec::new(),
            dirs: DirTable::default(),
            names: Names::default(),
            entry_lookup: HashMap::new(),
            removed_count: 0,
        };
        idx.dirs.intern(root_depth, root);
        idx
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &IndexConfig {
        &self.config
    }

    /// Number of active (non-removed) entries in the index.
    pub fn active_len(&self) -> usize {
        self.dir_ids.len().saturating_sub(self.removed_count)
    }

    /// Number of distinct deduplicated filenames in the `Names` arena.
    pub fn unique_names_len(&self) -> usize {
        self.names.len()
    }

    /// Number of tracked parent directories.
    pub fn dirs_len(&self) -> usize {
        self.dirs.dirs.len()
    }

    /// All currently active non-excluded indexed directory paths (used to register `inotify` watches).
    pub fn active_dir_paths(&self) -> Vec<PathBuf> {
        self.dirs
            .dirs
            .iter()
            .filter(|d| !d.removed)
            .map(|d| d.path.clone())
            .collect()
    }

    /// Approximate heap memory consumed by the index in bytes.
    pub fn estimated_memory_bytes(&self) -> usize {
        self.dir_ids.capacity() * 4
            + self.name_ids.capacity() * 4
            + self.flags.capacity()
            + self.names.memory_bytes()
            + self.dirs.memory_bytes()
            + self.entry_lookup.capacity() * 16
    }

    /// Pre-allocates capacity for synthetic or bulk population.
    pub fn reserve(&mut self, entries: usize) {
        self.dir_ids.reserve(entries);
        self.name_ids.reserve(entries);
        self.flags.reserve(entries);
    }

    /// Interns a directory path into the deduplicated directory table and returns its `DirId`.
    pub fn intern_dir(&mut self, dir: PathBuf) -> u32 {
        self.dirs.intern(self.root_depth, dir)
    }

    /// Interns a parent directory and appends an entry (`9` bytes per entry in SoA arrays).
    /// Set `track_lookup` to `false` during bulk initial crawl/benchmark if incremental lookup map is built lazily or skipped.
    pub fn push_entry_in_dir(&mut self, dir_id: u32, name: &str, is_dir: bool, is_hidden: bool, is_symlink: bool, track_lookup: bool) -> u32 {
        let name_id = self.names.intern(name);
        let mut f = 0u8;
        if is_dir {
            f |= FLAG_DIR;
        }
        if is_hidden || name.starts_with('.') {
            f |= FLAG_HIDDEN;
        }
        if is_symlink {
            f |= FLAG_SYMLINK;
        }
        if track_lookup && let Some(&existing) = self.entry_lookup.get(&(dir_id, name_id)) {
            if self.flags[existing as usize] & FLAG_REMOVED != 0 {
                self.removed_count = self.removed_count.saturating_sub(1);
            }
            self.flags[existing as usize] = f;
            return existing;
        }
        let idx = self.dir_ids.len() as u32;
        self.dir_ids.push(dir_id);
        self.name_ids.push(name_id);
        self.flags.push(f);
        if track_lookup {
            self.entry_lookup.insert((dir_id, name_id), idx);
        }
        idx
    }

    /// Interns `parent_dir` and inserts an entry.
    pub fn insert_path_parts(&mut self, parent_dir: &Path, name: &str, is_dir: bool, is_symlink: bool) -> u32 {
        let dir_id = self.dirs.intern(self.root_depth, parent_dir.to_path_buf());
        self.push_entry_in_dir(dir_id, name, is_dir, name.starts_with('.'), is_symlink, true)
    }

    /// Ensures the `entry_lookup` map is populated for incremental `inotify` updates.
    pub fn ensure_lookup(&mut self) {
        if self.entry_lookup.len() >= self.active_len() && !self.dir_ids.is_empty() {
            return;
        }
        self.entry_lookup.clear();
        self.entry_lookup.reserve(self.active_len());
        for i in 0..self.dir_ids.len() {
            if self.flags[i] & FLAG_REMOVED == 0 {
                self.entry_lookup.insert((self.dir_ids[i], self.name_ids[i]), i as u32);
            }
        }
    }

    /// Crawls `root` in parallel using `getdents64`, skipping virtual/noisy trees per `config`.
    pub fn crawl(root: &Path, config: IndexConfig, cancel: Option<&AtomicBool>) -> anyhow::Result<Self> {
        let abs_root = if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir()?.join(root)
        };
        let mut idx = Self::new(abs_root.clone(), config.clone());
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Ok(idx);
        }

        let dir_batches = crawl_parallel(&abs_root, &config, cancel);
        let total_entries: usize = dir_batches.iter().map(|b| b.entries.len()).sum();
        idx.reserve(total_entries);

        for batch in dir_batches {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                break;
            }
            let dir_id = idx.dirs.intern(idx.root_depth, batch.dir);
            for item in batch.entries {
                idx.push_entry_in_dir(dir_id, &item.name, item.is_dir, item.is_hidden, item.is_symlink, false);
            }
        }
        idx.ensure_lookup();
        Ok(idx)
    }

    /// Marks an entry removed by `(parent_dir, name)`, and if directory, marks its subtree removed.
    pub fn remove_path(&mut self, path: &Path) {
        self.ensure_lookup();
        let Some(parent) = path.parent() else { return };
        let Some(name) = path.file_name().and_then(OsStr::to_str) else { return };
        if let Some(parent_id) = self.dirs.get_id(parent) {
            let raw = name.as_bytes();
            let h = hash_bytes(raw);
            if let Some(name_id) = self.names.table.find(h, |id| self.names.orig(id) == raw)
                && let Some(&idx) = self.entry_lookup.get(&(parent_id, name_id))
            {
                let slot = idx as usize;
                if self.flags[slot] & FLAG_REMOVED == 0 {
                    self.flags[slot] |= FLAG_REMOVED;
                    self.removed_count += 1;
                }
                self.entry_lookup.remove(&(parent_id, name_id));
            }
        }

        // If `path` was an indexed directory, mark it and all descendant directories removed.
        if self.dirs.get_id(path).is_some() {
            for d in &mut self.dirs.dirs {
                if !d.removed && (d.path == path || d.path.starts_with(path)) {
                    d.removed = true;
                }
            }
        }
    }

    /// Applies an incremental filesystem event (Create, Remove, Rename, RescanDir).
    pub fn apply_event(&mut self, ev: &IndexFsEvent) -> Vec<PathBuf> {
        let mut new_dirs_to_watch = Vec::new();
        match ev {
            IndexFsEvent::Created(p) => {
                if self.config.is_excluded_path(&self.root, p) || !p.starts_with(&self.root) {
                    return new_dirs_to_watch;
                }
                let Ok(meta) = std::fs::symlink_metadata(p) else { return new_dirs_to_watch };
                let is_link = meta.file_type().is_symlink();
                let is_dir = !is_link && meta.is_dir();
                if let (Some(parent), Some(name)) = (p.parent(), p.file_name().and_then(OsStr::to_str)) {
                    if is_dir && self.config.should_skip_dir(p, name) {
                        return new_dirs_to_watch;
                    }
                    self.insert_path_parts(parent, name, is_dir, is_link);
                    if is_dir {
                        let batches = crawl_parallel(p, &self.config, None);
                        for batch in batches {
                            let d_id = self.dirs.intern(self.root_depth, batch.dir.clone());
                            new_dirs_to_watch.push(batch.dir);
                            for item in batch.entries {
                                self.push_entry_in_dir(d_id, &item.name, item.is_dir, item.is_hidden, item.is_symlink, true);
                            }
                        }
                    }
                }
            }
            IndexFsEvent::Removed(p) => {
                self.remove_path(p);
            }
            IndexFsEvent::Renamed { from, to } => {
                self.remove_path(from);
                let mut added = self.apply_event(&IndexFsEvent::Created(to.clone()));
                new_dirs_to_watch.append(&mut added);
            }
            IndexFsEvent::RescanDir(dir) => {
                if self.config.is_excluded_path(&self.root, dir) || !dir.starts_with(&self.root) {
                    return new_dirs_to_watch;
                }
                if let Some(dir_id) = self.dirs.get_id(dir) {
                    self.ensure_lookup();
                    for i in 0..self.dir_ids.len() {
                        if self.dir_ids[i] == dir_id && self.flags[i] & FLAG_REMOVED == 0 {
                            self.flags[i] |= FLAG_REMOVED;
                            self.removed_count += 1;
                            self.entry_lookup.remove(&(dir_id, self.name_ids[i]));
                        }
                    }
                }
                let batches = crawl_parallel(dir, &self.config, None);
                for batch in batches {
                    let d_id = self.dirs.intern(self.root_depth, batch.dir.clone());
                    new_dirs_to_watch.push(batch.dir);
                    for item in batch.entries {
                        self.push_entry_in_dir(d_id, &item.name, item.is_dir, item.is_hidden, item.is_symlink, true);
                    }
                }
            }
        }
        new_dirs_to_watch
    }

    /// Searches indexed entries with case-insensitive multi-token matching, relevance ranking,
    /// top-K truncation, and `AtomicBool` keystroke cancellation.
    pub fn search(&self, opts: &SearchOptions<'_>) -> SearchResult {
        let cancel = opts.cancel;
        let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        if is_cancelled() {
            return SearchResult {
                hits: Vec::new(),
                cancelled: true,
                scanned_entries: 0,
            };
        }

        let trimmed = opts.query.trim();
        if trimmed.is_empty() || opts.max_results == 0 {
            return SearchResult::default();
        }

        let query_lower = trimmed.to_lowercase();
        let tokens: Vec<String> = query_lower
            .split_whitespace()
            .take(64)
            .map(str::to_string)
            .collect();
        if tokens.is_empty() {
            return SearchResult::default();
        }

        let multi_token = tokens.len() > 1;
        let all_bits: u64 = if tokens.len() == 64 {
            u64::MAX
        } else {
            (1u64 << tokens.len()) - 1
        };

        // 1. Pre-compute subtree scope across `dirs` (typically a few thousand dirs).
        let under_lower = opts.under.map(|u| u.to_string_lossy().to_lowercase());
        let mut dir_allowed = vec![false; self.dirs.dirs.len()];
        let mut dir_mask = if multi_token {
            vec![0u64; self.dirs.dirs.len()]
        } else {
            Vec::new()
        };

        let finders: Vec<memmem::Finder<'_>> = tokens.iter().map(|t| memmem::Finder::new(t.as_bytes())).collect();

        for (i, d) in self.dirs.dirs.iter().enumerate() {
            if d.removed {
                continue;
            }
            let in_scope = match (&opts.under, &under_lower) {
                (Some(u), _) => d.path == *u || d.path.starts_with(u),
                (None, _) => true,
            };
            if !in_scope {
                continue;
            }
            dir_allowed[i] = true;
            if multi_token {
                let hay = d.path_lower.as_bytes();
                let mut m = 0u64;
                for (ti, finder) in finders.iter().enumerate() {
                    if finder.find(hay).is_some() {
                        m |= 1u64 << ti;
                    }
                }
                dir_mask[i] = m;
            }
        }

        // 2. Parallel SIMD scan over deduplicated `Names` arena.
        let num_names = self.names.len();
        let mut name_mask = vec![0u64; num_names];
        let mut name_base_score = vec![0i16; num_names];
        let first_tok = tokens[0].as_bytes();
        let exact_query = query_lower.as_bytes();

        let cancelled_flag = AtomicBool::new(false);
        let chunk_size = 4096usize;
        name_mask
            .par_chunks_mut(chunk_size)
            .zip(name_base_score.par_chunks_mut(chunk_size))
            .enumerate()
            .for_each(|(chunk_idx, (mask_chunk, score_chunk))| {
                if cancelled_flag.load(Ordering::Relaxed) || is_cancelled() {
                    cancelled_flag.store(true, Ordering::Relaxed);
                    return;
                }
                let base_id = chunk_idx * chunk_size;
                for local in 0..mask_chunk.len() {
                    let nid = (base_id + local) as u32;
                    let hay = self.names.lower(nid);
                    let mut m = 0u64;
                    let mut first_pos: Option<usize> = None;
                    for (ti, finder) in finders.iter().enumerate() {
                        if let Some(pos) = finder.find(hay) {
                            m |= 1u64 << ti;
                            if ti == 0 {
                                first_pos = Some(pos);
                            }
                        }
                    }
                    mask_chunk[local] = m;
                    if m != 0 {
                        let mut sc: i16 = 0;
                        if hay == exact_query {
                            sc += 1000;
                        } else if hay.starts_with(first_tok) {
                            sc += 600;
                        } else if let Some(pos) = first_pos {
                            sc += 200;
                            if pos > 0 && matches!(hay[pos - 1], b'_' | b'-' | b'.' | b' ') {
                                sc += 120;
                            }
                        }
                        if m == all_bits {
                            sc += 400;
                        }
                        sc -= (hay.len().min(120)) as i16;
                        score_chunk[local] = sc;
                    }
                }
            });

        if cancelled_flag.load(Ordering::Relaxed) || is_cancelled() {
            return SearchResult {
                hits: Vec::new(),
                cancelled: true,
                scanned_entries: 0,
            };
        }

        // 3. Parallel O(1)-lookup scan over compact `dir_ids`/`name_ids`/`flags` arrays.
        let total = self.dir_ids.len();
        let threads = rayon::current_num_threads().max(1);
        let per_thread = total.div_ceil(threads).max(4096);
        let max_k = opts.max_results;
        let include_hidden = opts.include_hidden;

        let local_hits: Vec<Vec<(i32, u32)>> = (0..total)
            .into_par_iter()
            .step_by(per_thread)
            .map(|lo| {
                let hi = (lo + per_thread).min(total);
                let mut best: Vec<(i32, u32)> = Vec::new();
                let mut min_score = i32::MIN;
                for i in lo..hi {
                    if (i & 4095) == 0 && (cancelled_flag.load(Ordering::Relaxed) || is_cancelled()) {
                        cancelled_flag.store(true, Ordering::Relaxed);
                        break;
                    }
                    let f = self.flags[i];
                    if f & FLAG_REMOVED != 0 {
                        continue;
                    }
                    if !include_hidden && (f & FLAG_HIDDEN != 0) {
                        continue;
                    }
                    let did = self.dir_ids[i] as usize;
                    if !dir_allowed[did] {
                        continue;
                    }
                    let nid = self.name_ids[i] as usize;
                    let nm = name_mask[nid];
                    if nm == 0 {
                        continue;
                    }
                    let combined = if multi_token { nm | dir_mask[did] } else { nm };
                    if combined != all_bits {
                        continue;
                    }
                    let depth = self.dirs.dirs[did].depth as i32;
                    let dir_bonus = if f & FLAG_DIR != 0 { 20 } else { 0 };
                    let score = name_base_score[nid] as i32 + dir_bonus - depth * 4;
                    if best.len() < max_k || score > min_score {
                        best.push((score, i as u32));
                        if best.len() > max_k * 4 {
                            best.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                            best.truncate(max_k);
                            min_score = best.last().map_or(i32::MIN, |x| x.0);
                        }
                    }
                }
                best
            })
            .collect();

        if cancelled_flag.load(Ordering::Relaxed) || is_cancelled() {
            return SearchResult {
                hits: Vec::new(),
                cancelled: true,
                scanned_entries: total,
            };
        }

        let mut merged: Vec<(i32, u32)> = local_hits.into_iter().flatten().collect();
        merged.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        merged.truncate(max_k);

        let hits = merged
            .into_iter()
            .map(|(score, idx)| {
                let i = idx as usize;
                let dir_path = &self.dirs.dirs[self.dir_ids[i] as usize].path;
                let name = String::from_utf8_lossy(self.names.orig(self.name_ids[i])).into_owned();
                let is_dir = (self.flags[i] & FLAG_DIR) != 0;
                let path = dir_path.join(&name);
                SearchHit {
                    path,
                    name,
                    is_dir,
                    score,
                }
            })
            .collect();

        SearchResult {
            hits,
            cancelled: false,
            scanned_entries: total,
        }
    }
}

/// Thread-safe shared wrapper allowing concurrent lock-free-feeling searches alongside
/// background crawling and `inotify` incremental updates.
#[derive(Debug, Clone)]
pub struct SharedNameIndex {
    inner: Arc<RwLock<NameIndex>>,
}

impl SharedNameIndex {
    pub fn new(index: NameIndex) -> Self {
        Self {
            inner: Arc::new(RwLock::new(index)),
        }
    }

    pub fn crawl(root: &Path, config: IndexConfig, cancel: Option<&AtomicBool>) -> anyhow::Result<Self> {
        Ok(Self::new(NameIndex::crawl(root, config, cancel)?))
    }

    pub fn search(&self, opts: &SearchOptions<'_>) -> SearchResult {
        let guard = self.inner.read();
        guard.search(opts)
    }

    pub fn apply_events(&self, events: &[IndexFsEvent]) -> Vec<PathBuf> {
        let mut guard = self.inner.write();
        let mut new_dirs = Vec::new();
        for ev in events {
            new_dirs.extend(guard.apply_event(ev));
        }
        new_dirs
    }

    pub fn active_dir_paths(&self) -> Vec<PathBuf> {
        self.inner.read().active_dir_paths()
    }

    pub fn active_len(&self) -> usize {
        self.inner.read().active_len()
    }

    pub fn estimated_memory_bytes(&self) -> usize {
        self.inner.read().estimated_memory_bytes()
    }

    pub fn root(&self) -> PathBuf {
        self.inner.read().root().to_path_buf()
    }

    pub fn config(&self) -> IndexConfig {
        self.inner.read().config().clone()
    }
}

struct CrawledItem {
    name: String,
    is_dir: bool,
    is_hidden: bool,
    is_symlink: bool,
}

struct CrawledDir {
    dir: PathBuf,
    entries: Vec<CrawledItem>,
}

fn open_dir_fd(path: &Path) -> Option<OwnedFd> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.contains(&0) {
        return None;
    }
    let mut stack = [0u8; 512];
    let fd = if bytes.len() < stack.len() {
        stack[..bytes.len()].copy_from_slice(bytes);
        stack[bytes.len()] = 0;
        unsafe { libc::open(stack.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }
    } else {
        let mut heap = Vec::with_capacity(bytes.len() + 1);
        heap.extend_from_slice(bytes);
        heap.push(0);
        unsafe { libc::open(heap.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }
    };
    if fd < 0 {
        None
    } else {
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn d_type_fallback_is_dir_or_link(dir_fd: libc::c_int, name_z: &[u8]) -> (bool, bool) {
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::statx(
            dir_fd,
            name_z.as_ptr() as *const libc::c_char,
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_DONT_SYNC,
            libc::STATX_TYPE,
            &mut stx,
        )
    };
    if rc != 0 {
        return (false, false);
    }
    let fmt = stx.stx_mode as libc::mode_t & libc::S_IFMT;
    (fmt == libc::S_IFDIR, fmt == libc::S_IFLNK)
}

fn crawl_one_dir(dir: &Path, config: &IndexConfig) -> (CrawledDir, Vec<PathBuf>) {
    let mut items = Vec::new();
    let mut subdirs = Vec::new();
    let Some(fd) = open_dir_fd(dir) else {
        return (CrawledDir { dir: dir.to_path_buf(), entries: items }, subdirs);
    };
    let raw_fd = fd.as_raw_fd();
    let mut buf = vec![0u8; 64 * 1024];

    loop {
        let n = unsafe { libc::syscall(libc::SYS_getdents64, raw_fd, buf.as_mut_ptr(), buf.len()) };
        if n <= 0 {
            break;
        }
        let total = n as usize;
        let mut pos = 0usize;
        while pos + DIRENT_NAME_OFF < total {
            let reclen = u16::from_ne_bytes([buf[pos + DIRENT_RECLEN_OFF], buf[pos + DIRENT_RECLEN_OFF + 1]]) as usize;
            if reclen <= DIRENT_NAME_OFF || pos + reclen > total {
                break;
            }
            let d_type = buf[pos + DIRENT_TYPE_OFF];
            let name_slice = &buf[pos + DIRENT_NAME_OFF..pos + reclen];
            if let Some(nul) = name_slice.iter().position(|&b| b == 0) {
                let name_bytes = &name_slice[..nul];
                if name_bytes != b"." && name_bytes != b".." && !name_bytes.is_empty() {
                    let (is_dir, is_symlink) = match d_type {
                        libc::DT_DIR => (true, false),
                        libc::DT_LNK => (false, true),
                        libc::DT_REG | libc::DT_FIFO | libc::DT_CHR | libc::DT_BLK | libc::DT_SOCK => (false, false),
                        _ => d_type_fallback_is_dir_or_link(raw_fd, &name_slice[..=nul]),
                    };
                    let name = String::from_utf8_lossy(name_bytes).into_owned();
                    let is_hidden = name.starts_with('.');
                    if is_dir && !is_symlink {
                        let sub = dir.join(&name);
                        if !config.should_skip_dir(&sub, &name) {
                            subdirs.push(sub);
                        } else {
                            // Excluded directory itself is skipped from crawl
                            pos += reclen;
                            continue;
                        }
                    }
                    items.push(CrawledItem {
                        name,
                        is_dir,
                        is_hidden,
                        is_symlink,
                    });
                }
            }
            pos += reclen;
        }
    }
    (CrawledDir { dir: dir.to_path_buf(), entries: items }, subdirs)
}

fn crawl_parallel(root: &Path, config: &IndexConfig, cancel: Option<&AtomicBool>) -> Vec<CrawledDir> {
    if config.is_excluded_path(root, root) {
        return Vec::new();
    }
    let out = parking_lot::Mutex::new(Vec::new());
    let mut frontier = vec![root.to_path_buf()];

    while !frontier.is_empty() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        let next_frontier: Vec<PathBuf> = frontier
            .par_iter()
            .flat_map_iter(|dir| {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Vec::new();
                }
                let (crawled, subs) = crawl_one_dir(dir, config);
                out.lock().push(crawled);
                subs
            })
            .collect();
        frontier = next_frontier;
    }

    out.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn crawl_skips_excluded_dirs_and_ranks_multi_token_queries() {
        let base = std::env::temp_dir().join(format!("rf-linux-idx-crawl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("crates/rf-linux")).unwrap();
        std::fs::create_dir_all(base.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(base.join(".git/objects")).unwrap();
        std::fs::create_dir_all(base.join("target/debug")).unwrap();
        std::fs::create_dir_all(base.join(".cache/thumbs")).unwrap();
        std::fs::create_dir_all(base.join(".config/google-chrome/Default/Code Cache")).unwrap();
        std::fs::create_dir_all(base.join("projects/app/GPUCache")).unwrap();
        let _g = Guard(base.clone());

        std::fs::write(base.join("crates/rf-linux/Cargo.toml"), b"").unwrap();
        std::fs::write(base.join("crates/rf-linux/rusty_cargo_helper.rs"), b"").unwrap();
        std::fs::write(base.join("node_modules/pkg/cargo.js"), b"").unwrap();
        std::fs::write(base.join(".git/objects/cargo_obj"), b"").unwrap();
        std::fs::write(base.join("target/debug/cargo_bin"), b"").unwrap();
        std::fs::write(base.join(".cache/thumbs/cargo_thumb"), b"").unwrap();
        std::fs::write(base.join(".config/google-chrome/Default/Code Cache/cargo_chrome"), b"").unwrap();
        std::fs::write(base.join("projects/app/GPUCache/cargo_gpu"), b"").unwrap();

        let idx = NameIndex::crawl(&base, IndexConfig::default(), None).unwrap();

        let res = idx.search(&SearchOptions {
            query: "cargo",
            under: None,
            include_hidden: true,
            max_results: 20,
            cancel: None,
        });
        assert!(!res.cancelled);
        assert_eq!(res.hits.len(), 2, "excluded dirs must not appear: {:?}", res.hits);
        // Exact/prefix match "Cargo.toml" ranks ahead of substring "rusty_cargo_helper.rs"
        assert_eq!(res.hits[0].name, "Cargo.toml");

        // Multi-token across filename and/or dir path
        let multi = idx.search(&SearchOptions {
            query: "rusty cargo",
            under: None,
            include_hidden: true,
            max_results: 20,
            cancel: None,
        });
        assert_eq!(multi.hits.len(), 1);
        assert_eq!(multi.hits[0].name, "rusty_cargo_helper.rs");

        let dir_tok = idx.search(&SearchOptions {
            query: "rf-linux cargo",
            under: None,
            include_hidden: true,
            max_results: 20,
            cancel: None,
        });
        assert_eq!(dir_tok.hits.len(), 2);
    }

    #[test]
    fn search_respects_cancellation_token() {
        let mut idx = NameIndex::new(PathBuf::from("/tmp/mock"), IndexConfig::default());
        let d = idx.dirs.intern(2, PathBuf::from("/tmp/mock"));
        for i in 0..1000 {
            idx.push_entry_in_dir(d, &format!("sample_{i}.rs"), false, false, false, false);
        }
        let cancel = AtomicBool::new(true);
        let res = idx.search(&SearchOptions {
            query: "sample",
            under: None,
            include_hidden: true,
            max_results: 10,
            cancel: Some(&cancel),
        });
        assert!(res.cancelled);
        assert!(res.hits.is_empty());
    }
}
