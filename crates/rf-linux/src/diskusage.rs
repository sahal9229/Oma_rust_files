//! Fast parallel Linux disk usage scanner with category breakdown, per-app aggregation,
//! largest-files ranking, and installed Arch (`pacman`) package sizes.
//!
//! Built as a compact struct-of-arrays tree (id 0 is `root`, every directory owns a contiguous
//! child range reserved before descending, so totals aggregate in one backwards linear pass
//! without recursion). Symlinks and pseudo-filesystems (`/proc`, `/sys`, `/dev`, `/run`, ...)
//! are skipped; hard-linked files (`nlink > 1`) are counted only once for `OnDisk` allocation.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use parking_lot::Mutex;

const DIR: u8 = 1;
const NONE: u32 = u32::MAX;

/// Which size metric ranks and measures entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Metric {
    /// Logical file length (`st_size`).
    #[default]
    Logical,
    /// Allocated bytes on disk (`st_blocks * 512`), deduplicating hard links.
    OnDisk,
}

/// High-level, mutually exclusive disk usage categories (every file belongs to exactly one).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsageCategory {
    Videos,
    Images,
    Audio,
    Documents,
    Archives,
    Code,
    Apps,
    AppData,
    Other,
}

impl UsageCategory {
    pub const ALL: [UsageCategory; 9] = [
        Self::Videos,
        Self::Images,
        Self::Audio,
        Self::Documents,
        Self::Archives,
        Self::Code,
        Self::Apps,
        Self::AppData,
        Self::Other,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryStat {
    pub category: UsageCategory,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStat {
    pub name: String,
    pub bytes: u64,
    pub files: u64,
    pub config_bytes: u64,
    pub cache_bytes: u64,
    pub data_bytes: u64,
    pub install_bytes: u64,
    /// Representative path (biggest directory belonging to this app inside the scan).
    pub primary_path: PathBuf,
    pub primary_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageStat {
    pub name: String,
    pub version: String,
    pub desc: String,
    pub size: u64,
}

#[derive(Default)]
pub struct Progress {
    pub entries: AtomicU64,
    pub bytes: AtomicU64,
}

struct Chunk {
    base: u32,
    parent: u32,
    names: Vec<u8>,
    lens: Vec<u16>,
    sizes: Vec<u64>,
    allocs: Vec<u64>,
    flags: Vec<u8>,
}

struct Build<'a> {
    next: &'a AtomicU32,
    chunks: &'a Mutex<Vec<Chunk>>,
    cancel: &'a AtomicBool,
    progress: &'a Progress,
    skipped: &'a AtomicU32,
    seen_links: &'a Mutex<HashSet<(u64, u64)>>,
    skip_mounts: &'a HashSet<PathBuf>,
}

/// Pseudo-filesystems that should never be traversed when scanning `/` or parent roots.
fn pseudo_mount_points(root: &Path) -> HashSet<PathBuf> {
    const PSEUDO_FS: &[&str] = &[
        "proc", "sysfs", "devtmpfs", "devpts", "cgroup", "cgroup2", "debugfs", "tracefs",
        "securityfs", "pstore", "bpf", "configfs", "fusectl", "nsfs", "mqueue", "hugetlbfs",
        "rpc_pipefs", "efivarfs", "autofs", "ramfs", "procfs",
    ];
    let mut out = HashSet::new();
    let Ok(raw) = std::fs::read_to_string("/proc/mounts") else { return out };
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let (_src, mp, fstype) = match (parts.next(), parts.next(), parts.next()) {
            (Some(s), Some(m), Some(t)) => (s, m, t),
            _ => continue,
        };
        if !PSEUDO_FS.contains(&fstype) {
            continue;
        }
        let decoded = unescape_mount_path(mp);
        let p = PathBuf::from(decoded);
        if p != root {
            out.insert(p);
        }
    }
    out
}

fn unescape_mount_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len()
            && let (Some(a), Some(b), Some(c)) = (
                (bytes[i + 1] as char).to_digit(8),
                (bytes[i + 2] as char).to_digit(8),
                (bytes[i + 3] as char).to_digit(8),
            )
            && let Some(ch) = char::from_u32(a * 64 + b * 8 + c)
        {
            out.push(ch);
            i += 4;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn walk<'s>(sc: &rayon::Scope<'s>, b: &'s Build<'s>, dir: PathBuf, id: u32) {
    if b.cancel.load(Ordering::Relaxed) {
        return;
    }
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => {
            b.skipped.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    let mut names = Vec::new();
    let mut lens = Vec::new();
    let mut sizes = Vec::new();
    let mut allocs = Vec::new();
    let mut flags = Vec::new();
    let mut subs = Vec::new();
    let (mut bytes, mut entries) = (0u64, 0u64);

    for item in rd {
        if b.cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = item else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        let name_bytes = name.as_bytes();
        let take = name_bytes.len().min(u16::MAX as usize);
        let is_dir = ft.is_dir();
        let child_path = dir.join(&name_os);
        if is_dir && b.skip_mounts.contains(&child_path) {
            continue;
        }
        let (size, alloc) = if is_dir {
            subs.push((flags.len() as u32, child_path));
            (0, 0)
        } else {
            match entry.metadata() {
                Ok(m) => {
                    let logical = m.len();
                    let raw_alloc = m.blocks().saturating_mul(512);
                    let disk_alloc = if m.nlink() > 1 {
                        if b.seen_links.lock().insert((m.dev(), m.ino())) { raw_alloc } else { 0 }
                    } else {
                        raw_alloc
                    };
                    (logical, disk_alloc)
                }
                Err(_) => (0, 0),
            }
        };
        lens.push(take as u16);
        names.extend_from_slice(&name_bytes[..take]);
        sizes.push(size);
        allocs.push(alloc);
        flags.push(if is_dir { DIR } else { 0 });
        bytes = bytes.saturating_add(size);
        entries += 1;
    }

    let count = flags.len() as u32;
    if count == 0 {
        return;
    }
    let base = b.next.fetch_add(count, Ordering::Relaxed);
    b.progress.entries.fetch_add(entries, Ordering::Relaxed);
    b.progress.bytes.fetch_add(bytes, Ordering::Relaxed);
    b.chunks.lock().push(Chunk { base, parent: id, names, lens, sizes, allocs, flags });
    for (off, sub_path) in subs {
        let sub_id = base + off;
        sc.spawn(move |sc| walk(sc, b, sub_path, sub_id));
    }
}

/// Completed compact disk usage tree. Id `0` is `root`.
pub struct DiskTree {
    root: PathBuf,
    parent: Vec<u32>,
    name_off: Vec<u32>,
    name_len: Vec<u16>,
    size: Vec<u64>,
    alloc: Vec<u64>,
    slot: Vec<u32>,
    dir_files: Vec<u32>,
    dir_first: Vec<u32>,
    dir_count: Vec<u32>,
    flags: Vec<u8>,
    names: Vec<u8>,
    skipped: u32,
    cancelled: bool,
}

impl Default for DiskTree {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            parent: vec![NONE],
            name_off: vec![0],
            name_len: vec![0],
            size: vec![0],
            alloc: vec![0],
            slot: vec![0],
            dir_files: vec![0],
            dir_first: vec![0],
            dir_count: vec![0],
            flags: vec![DIR],
            names: Vec::new(),
            skipped: 0,
            cancelled: false,
        }
    }
}

impl DiskTree {
    pub fn build(root: &Path, cancel: &AtomicBool, progress: &Progress) -> Self {
        let next = AtomicU32::new(1);
        let chunks = Mutex::new(Vec::new());
        let skipped = AtomicU32::new(0);
        let seen_links = Mutex::new(HashSet::new());
        let skip_mounts = pseudo_mount_points(root);
        let build = Build {
            next: &next,
            chunks: &chunks,
            cancel,
            progress,
            skipped: &skipped,
            seen_links: &seen_links,
            skip_mounts: &skip_mounts,
        };
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 6);
        let root_buf = root.to_path_buf();
        match rayon::ThreadPoolBuilder::new().num_threads(threads).thread_name(|i| format!("rf-du-{i}")).build() {
            Ok(pool) => pool.install(|| rayon::scope(|sc| walk(sc, &build, root_buf.clone(), 0))),
            Err(_) => rayon::scope(|sc| walk(sc, &build, root_buf.clone(), 0)),
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        let total = next.load(Ordering::Relaxed) as usize;
        let chunks = chunks.into_inner();
        let total_name_bytes: usize = chunks.iter().map(|c| c.names.len()).sum();

        let mut parent = vec![NONE; total];
        let mut name_off = vec![0u32; total];
        let mut name_len = vec![0u16; total];
        let mut size = vec![0u64; total];
        let mut alloc = vec![0u64; total];
        let mut flags = vec![0u8; total];
        let mut slot = vec![NONE; total];
        let mut names = Vec::with_capacity(total_name_bytes);
        let root_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
        let root_len = root_name.len().min(u16::MAX as usize);
        names.extend_from_slice(&root_name.as_bytes()[..root_len]);
        name_len[0] = root_len as u16;
        flags[0] = DIR;

        for c in &chunks {
            let mut off = names.len();
            names.extend_from_slice(&c.names);
            let n = c.flags.len();
            for k in 0..n {
                let id = c.base as usize + k;
                let len = c.lens[k];
                parent[id] = c.parent;
                name_off[id] = off as u32;
                name_len[id] = len;
                size[id] = c.sizes[k];
                alloc[id] = c.allocs[k];
                flags[id] = c.flags[k];
                off += len as usize;
            }
        }

        let mut dir_first: Vec<u32> = Vec::new();
        let mut dir_count: Vec<u32> = Vec::new();
        let mut dir_files: Vec<u32> = Vec::new();
        for id in 0..total {
            if flags[id] & DIR != 0 {
                slot[id] = dir_first.len() as u32;
                dir_first.push(0);
                dir_count.push(0);
                dir_files.push(0);
            }
        }
        for c in &chunks {
            let s = slot[c.parent as usize] as usize;
            dir_first[s] = c.base;
            dir_count[s] = c.flags.len() as u32;
        }

        // Single bottom-up aggregation pass: parent id is always strictly smaller than child id.
        for id in (1..total).rev() {
            let p = parent[id];
            if p == NONE {
                continue;
            }
            let ps = slot[p as usize] as usize;
            size[p as usize] = size[p as usize].saturating_add(size[id]);
            alloc[p as usize] = alloc[p as usize].saturating_add(alloc[id]);
            if flags[id] & DIR != 0 {
                let cs = slot[id] as usize;
                dir_files[ps] = dir_files[ps].saturating_add(dir_files[cs]);
            } else {
                dir_files[ps] = dir_files[ps].saturating_add(1);
            }
        }

        Self {
            root: root_buf,
            parent,
            name_off,
            name_len,
            size,
            alloc,
            slot,
            dir_files,
            dir_first,
            dir_count,
            flags,
            names,
            skipped: skipped.load(Ordering::Relaxed),
            cancelled,
        }
    }

    pub fn root_path(&self) -> &Path {
        &self.root
    }

    pub fn len(&self) -> usize {
        self.flags.len()
    }

    pub fn is_empty(&self) -> bool {
        self.flags.is_empty()
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn skipped(&self) -> u32 {
        self.skipped
    }

    pub fn memory(&self) -> usize {
        self.parent.capacity() * 4
            + self.name_off.capacity() * 4
            + self.name_len.capacity() * 2
            + self.size.capacity() * 8
            + self.alloc.capacity() * 8
            + self.slot.capacity() * 4
            + self.dir_files.capacity() * 4
            + self.dir_first.capacity() * 4
            + self.dir_count.capacity() * 4
            + self.flags.capacity()
            + self.names.capacity()
    }

    pub fn name(&self, i: u32) -> &str {
        let idx = i as usize;
        let off = self.name_off[idx] as usize;
        let len = self.name_len[idx] as usize;
        std::str::from_utf8(&self.names[off..off + len]).unwrap_or("")
    }

    pub fn is_dir(&self, i: u32) -> bool {
        self.flags[i as usize] & DIR != 0
    }

    pub fn parent(&self, i: u32) -> Option<u32> {
        let p = self.parent[i as usize];
        (p != NONE).then_some(p)
    }

    pub fn size(&self, i: u32) -> u64 {
        self.size[i as usize]
    }

    pub fn allocated(&self, i: u32) -> u64 {
        self.alloc[i as usize]
    }

    pub fn weight(&self, i: u32, m: Metric) -> u64 {
        match m {
            Metric::Logical => self.size[i as usize],
            Metric::OnDisk => self.alloc[i as usize],
        }
    }

    pub fn files(&self, i: u32) -> u32 {
        let s = self.slot[i as usize];
        if s == NONE { 0 } else { self.dir_files[s as usize] }
    }

    pub fn children(&self, i: u32) -> Range<u32> {
        let s = self.slot[i as usize];
        if s == NONE {
            return 0..0;
        }
        let first = self.dir_first[s as usize];
        let count = self.dir_count[s as usize];
        first..first + count
    }

    pub fn sorted_children(&self, i: u32, m: Metric) -> Vec<u32> {
        let mut out: Vec<u32> = self.children(i).collect();
        out.sort_unstable_by(|&a, &b| self.weight(b, m).cmp(&self.weight(a, m)).then_with(|| a.cmp(&b)));
        out
    }

    pub fn path(&self, i: u32) -> PathBuf {
        if i == 0 {
            return self.root.clone();
        }
        let mut parts = Vec::new();
        let mut cur = i;
        while cur != 0 {
            parts.push(self.name(cur));
            match self.parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
        let mut out = self.root.clone();
        for part in parts.into_iter().rev() {
            out.push(part);
        }
        out
    }

    pub fn find(&self, path: &Path) -> Option<u32> {
        let rel = path.strip_prefix(&self.root).ok()?;
        let mut cur = 0u32;
        for comp in rel.components() {
            let want = comp.as_os_str().to_str()?;
            let next = self.children(cur).find(|&c| self.name(c) == want)?;
            cur = next;
        }
        Some(cur)
    }

    /// Visits every descendant file id under `under` (iterative DFS, no recursion).
    pub fn visit_files(&self, under: u32, mut f: impl FnMut(u32)) {
        if !self.is_dir(under) {
            f(under);
            return;
        }
        let mut stack = vec![under];
        while let Some(id) = stack.pop() {
            for child in self.children(id) {
                if self.is_dir(child) {
                    stack.push(child);
                } else {
                    f(child);
                }
            }
        }
    }

    /// Builds a fast relative path segments helper for `id` (from filesystem root components).
    fn full_components(&self, id: u32) -> Vec<&str> {
        let mut out = Vec::new();
        for comp in self.root.components() {
            if let std::path::Component::Normal(s) = comp
                && let Some(st) = s.to_str()
            {
                out.push(st);
            }
        }
        if id != 0 {
            let mut tail = Vec::new();
            let mut cur = id;
            while cur != 0 {
                tail.push(self.name(cur));
                match self.parent(cur) {
                    Some(p) => cur = p,
                    None => break,
                }
            }
            out.extend(tail.into_iter().rev());
        }
        out
    }

    /// Mutually exclusive category totals for all files under `under`, sorted biggest first.
    pub fn category_totals(&self, under: u32, metric: Metric) -> Vec<CategoryStat> {
        let mut stats: HashMap<UsageCategory, (u64, u64)> = HashMap::new();
        for cat in UsageCategory::ALL {
            stats.insert(cat, (0, 0));
        }
        self.visit_files_with_path(under, |id, comps| {
            let cat = classify_file(comps, self.name(id));
            let w = self.weight(id, metric);
            let entry = stats.entry(cat).or_default();
            entry.0 = entry.0.saturating_add(w);
            entry.1 += 1;
        });
        let mut out: Vec<CategoryStat> = stats
            .into_iter()
            .filter(|(_, (b, f))| *b > 0 || *f > 0)
            .map(|(category, (bytes, files))| CategoryStat { category, bytes, files })
            .collect();
        out.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes));
        out
    }

    /// Top `limit` largest individual files under `under` (optionally filtered to one category).
    pub fn top_files(&self, under: u32, category: Option<UsageCategory>, metric: Metric, limit: usize) -> Vec<(u32, u64, UsageCategory)> {
        let mut files: Vec<(u32, u64, UsageCategory)> = Vec::new();
        self.visit_files_with_path(under, |id, comps| {
            let cat = classify_file(comps, self.name(id));
            if category.is_some_and(|want| want != cat) {
                return;
            }
            let w = self.weight(id, metric);
            if w > 0 {
                files.push((id, w, cat));
            }
        });
        files.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        files.truncate(limit);
        files
    }

    /// Per-app usage aggregated across `.config`, `.cache`, `.local/share`, `.local/state`,
    /// `.var/app`, `/opt`, Steam games, and common developer toolchains under `under`.
    pub fn app_usage(&self, under: u32, metric: Metric) -> Vec<AppStat> {
        let mut apps: HashMap<String, (u64, u64, u64, u64, u64, u64, u64, u32)> = HashMap::new();
        // Precompute root components up to `under`.
        let base_comps = self.full_components(under);
        let mut stack: Vec<(u32, Vec<String>, Option<(String, AppBucket, u32)>)> = Vec::new();
        let initial_tag = detect_app_bucket(&base_comps).map(|(n, b)| (n, b, under));
        stack.push((under, base_comps.into_iter().map(String::from).collect(), initial_tag));

        while let Some((id, comps, tag)) = stack.pop() {
            if !self.is_dir(id) {
                continue;
            }
            for child in self.children(id) {
                let name = self.name(child);
                if self.is_dir(child) {
                    let mut child_comps = comps.clone();
                    child_comps.push(name.to_string());
                    let next_tag = if tag.is_some() {
                        tag.clone()
                    } else {
                        let refs: Vec<&str> = child_comps.iter().map(String::as_str).collect();
                        detect_app_bucket(&refs).map(|(n, b)| (n, b, child))
                    };
                    if let Some((ref app_name, bucket, bucket_id)) = next_tag
                        && tag.is_none()
                    {
                        let w = self.weight(child, metric);
                        let fc = self.files(child) as u64;
                        if w > 0 || fc > 0 {
                            let entry = apps.entry(app_name.clone()).or_insert((0, 0, 0, 0, 0, 0, 0, bucket_id));
                            entry.0 = entry.0.saturating_add(w);
                            entry.1 = entry.1.saturating_add(fc);
                            match bucket {
                                AppBucket::Config => entry.2 = entry.2.saturating_add(w),
                                AppBucket::Cache => entry.3 = entry.3.saturating_add(w),
                                AppBucket::Data => entry.4 = entry.4.saturating_add(w),
                                AppBucket::Install => entry.5 = entry.5.saturating_add(w),
                            }
                            if w > entry.6 {
                                entry.6 = w;
                                entry.7 = bucket_id;
                            }
                        }
                        // Already accounted for entire subtree of this app bucket.
                        continue;
                    }
                    stack.push((child, child_comps, next_tag));
                } else if let Some((ref app_name, bucket, bucket_id)) = tag {
                    let w = self.weight(child, metric);
                    if w > 0 {
                        let entry = apps.entry(app_name.clone()).or_insert((0, 0, 0, 0, 0, 0, 0, bucket_id));
                        entry.0 = entry.0.saturating_add(w);
                        entry.1 += 1;
                        match bucket {
                            AppBucket::Config => entry.2 = entry.2.saturating_add(w),
                            AppBucket::Cache => entry.3 = entry.3.saturating_add(w),
                            AppBucket::Data => entry.4 = entry.4.saturating_add(w),
                            AppBucket::Install => entry.5 = entry.5.saturating_add(w),
                        }
                    }
                }
            }
        }

        let mut out: Vec<AppStat> = apps
            .into_iter()
            .filter(|(_, v)| v.0 > 0)
            .map(|(name, (bytes, files, config_bytes, cache_bytes, data_bytes, install_bytes, _, primary_id))| AppStat {
                name,
                bytes,
                files,
                config_bytes,
                cache_bytes,
                data_bytes,
                install_bytes,
                primary_path: self.path(primary_id),
                primary_id,
            })
            .collect();
        out.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes));
        out
    }

    fn visit_files_with_path(&self, under: u32, mut f: impl FnMut(u32, &[String])) {
        if !self.is_dir(under) {
            let comps: Vec<String> = self.full_components(under).into_iter().map(String::from).collect();
            f(under, &comps);
            return;
        }
        let base_comps: Vec<String> = self.full_components(under).into_iter().map(String::from).collect();
        let mut stack = vec![(under, base_comps)];
        while let Some((id, comps)) = stack.pop() {
            for child in self.children(id) {
                if self.is_dir(child) {
                    let mut next = comps.clone();
                    next.push(self.name(child).to_string());
                    stack.push((child, next));
                } else {
                    f(child, &comps);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppBucket {
    Config,
    Cache,
    Data,
    Install,
}

fn friendly_dot_app(name: &str) -> Option<&'static str> {
    Some(match name {
        ".cargo" => "Cargo (Rust)",
        ".rustup" => "Rustup",
        ".npm" => "npm",
        ".bun" => "Bun",
        ".nvm" => "nvm (Node)",
        ".pyenv" => "pyenv",
        ".gradle" => "Gradle",
        ".m2" => "Maven",
        ".docker" => "Docker",
        ".vscode" => "VS Code",
        ".vscode-oss" => "Code - OSS",
        ".cursor" => "Cursor",
        ".gemini" => "Gemini / Antigravity",
        ".mozilla" => "Firefox",
        ".thunderbird" => "Thunderbird",
        ".steam" => "Steam",
        ".wine" => "Wine",
        ".ollama" => "Ollama",
        ".android" => "Android SDK",
        ".nuget" => "NuGet (.NET)",
        ".dotnet" => ".NET",
        ".conda" => "Conda",
        _ => return None,
    })
}

fn normalize_app_key(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "google-chrome" | "chrome" => "Google Chrome".into(),
        "chromium" => "Chromium".into(),
        "bravesoftware" | "brave" => "Brave".into(),
        "firefox" | "mozilla" => "Firefox".into(),
        "code" | "vscode" | "com.visualstudio.code" => "VS Code".into(),
        "discord" => "Discord".into(),
        "slack" => "Slack".into(),
        "spotify" => "Spotify".into(),
        "steam" => "Steam".into(),
        "telegramdesktop" | "telegram" => "Telegram".into(),
        "antigravity" => "Antigravity".into(),
        "rustyfiles" | "rust-files" => "Rust Files".into(),
        "omarchy" => "Omarchy".into(),
        "trash" => "Trash".into(),
        _ => raw.to_string(),
    }
}

/// Detects if `dir_comps` (directory path components from root, no leading `/`) is the top-level
/// folder of a recognizable app/cache/data bucket.
fn detect_app_bucket(dir_comps: &[&str]) -> Option<(String, AppBucket)> {
    let n = dir_comps.len();
    if n == 0 {
        return None;
    }
    // /opt/<app>
    if n == 2 && dir_comps[0] == "opt" {
        return Some((normalize_app_key(dir_comps[1]), AppBucket::Install));
    }
    // /var/cache/pacman -> Pacman cache
    if n == 3 && dir_comps[0] == "var" && dir_comps[1] == "cache" {
        return Some((format!("{} cache", normalize_app_key(dir_comps[2])), AppBucket::Cache));
    }
    // /usr/lib/<pkg> or /var/lib/flatpak or /var/lib/docker
    if n == 3 && dir_comps[0] == "var" && dir_comps[1] == "lib" && matches!(dir_comps[2], "docker" | "flatpak" | "containerd" | "libvirt" | "postgresql" | "mysql") {
        return Some((normalize_app_key(dir_comps[2]), AppBucket::Data));
    }
    // /home/<user>/...
    if n >= 3 && dir_comps[0] == "home" {
        let rest = &dir_comps[2..];
        if rest.len() == 1 && let Some(label) = friendly_dot_app(rest[0]) {
            return Some((label.to_string(), AppBucket::Data));
        }
        if rest.len() == 2 && rest[0] == ".config" {
            return Some((normalize_app_key(rest[1]), AppBucket::Config));
        }
        if rest.len() == 2 && rest[0] == ".cache" {
            return Some((normalize_app_key(rest[1]), AppBucket::Cache));
        }
        if rest.len() == 3 && rest[0] == ".local" && rest[1] == "share" {
            if rest[2] == "flatpak" || rest[2] == "Steam" || rest[2] == "Trash" {
                return Some((normalize_app_key(rest[2]), AppBucket::Data));
            }
            return Some((normalize_app_key(rest[2]), AppBucket::Data));
        }
        if rest.len() == 3 && rest[0] == ".local" && rest[1] == "state" {
            return Some((normalize_app_key(rest[2]), AppBucket::Data));
        }
        if rest.len() == 3 && rest[0] == ".var" && rest[1] == "app" {
            return Some((normalize_app_key(rest[2]), AppBucket::Data));
        }
    }
    None
}

fn is_app_data_dir(dir_comps: &[&str]) -> bool {
    for (i, &c) in dir_comps.iter().enumerate() {
        if matches!(c, ".cache" | ".config" | ".var") {
            return true;
        }
        if c == ".local" && dir_comps.get(i + 1).is_some_and(|&n| n == "share" || n == "state") {
            // Keep Trash/files distinguishable or treat as AppData
            return true;
        }
        if i == 0 && c == "var" && dir_comps.get(1).is_some_and(|&n| n == "cache" || n == "log" || n == "tmp") {
            return true;
        }
    }
    false
}

fn is_app_install_dir(dir_comps: &[&str]) -> bool {
    match dir_comps {
        ["opt", ..] => true,
        ["usr", "bin" | "lib" | "lib32" | "lib64" | "libexec" | "share", ..] => true,
        ["home", _, ".cargo" | ".rustup" | ".npm" | ".bun" | ".nvm" | ".pyenv" | ".gradle" | ".m2" | ".steam" | ".wine", ..] => true,
        _ => false,
    }
}

/// Classifies a single file into a mutually exclusive [`UsageCategory`].
pub fn classify_file(dir_comps: &[String], file_name: &str) -> UsageCategory {
    let ext = file_name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let refs: Vec<&str> = dir_comps.iter().map(String::as_str).collect();

    // Media and user files inside regular directories keep their media type.
    if is_app_data_dir(&refs) {
        return UsageCategory::AppData;
    }
    match ext.as_str() {
        "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" | "mxf"
        | "m2ts" | "mts" | "3gp" | "3g2" | "braw" | "r3d" | "vob" | "ogv" => UsageCategory::Videos,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "heic" | "heif"
        | "avif" | "svg" | "svgz" | "psd" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "jfif"
        | "exr" | "hdr" | "jxl" | "jxr" | "tga" | "dds" => UsageCategory::Images,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "oga" | "m4a" | "wma" | "opus" | "aiff" | "aif"
        | "mid" | "midi" | "alac" | "ape" => UsageCategory::Audio,
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "pages" | "ppt" | "pptx" | "key" | "odp" | "xls"
        | "xlsx" | "csv" | "tsv" | "ods" | "numbers" | "txt" | "md" | "markdown" | "epub" | "mobi"
        | "azw3" | "djvu" | "log" | "nfo" | "srt" | "vtt" => UsageCategory::Documents,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso" | "img"
        | "qcow2" | "vdi" | "vmdk" | "vhd" | "vhdx" => UsageCategory::Archives,
        "appimage" | "deb" | "rpm" | "flatpak" | "snap" | "so" | "dll" | "exe" | "msi" | "appx"
        | "msix" | "jar" | "apk" | "wasm" | "desktop" | "bin" | "run" | "elf" => UsageCategory::Apps,
        "rs" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "cs" | "js" | "jsx" | "ts" | "tsx"
        | "mjs" | "cjs" | "py" | "go" | "java" | "kt" | "swift" | "rb" | "php" | "html" | "htm"
        | "css" | "scss" | "sass" | "json" | "toml" | "yaml" | "yml" | "xml" | "sh" | "bash"
        | "zsh" | "fish" | "lua" | "sql" | "vue" | "svelte" | "dart" | "zig" | "ini" | "cfg"
        | "conf" | "lock" | "rlib" | "rmeta" | "o" | "a" | "whl" => UsageCategory::Code,
        _ if is_app_install_dir(&refs) => UsageCategory::Apps,
        _ => UsageCategory::Other,
    }
}

/// Reads installed Arch packages and their exact installed sizes from `/var/lib/pacman/local/*/desc`.
pub fn pacman_packages() -> Vec<PackageStat> {
    let Ok(rd) = std::fs::read_dir("/var/lib/pacman/local") else { return Vec::new() };
    let mut pkgs = Vec::new();
    for entry in rd.flatten() {
        let desc_path = entry.path().join("desc");
        let Ok(raw) = std::fs::read_to_string(&desc_path) else { continue };
        let mut name = String::new();
        let mut version = String::new();
        let mut desc = String::new();
        let mut size = 0u64;
        let mut field = "";
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                field = "";
                continue;
            }
            if line.starts_with('%') && line.ends_with('%') {
                field = line;
                continue;
            }
            match field {
                "%NAME%" => name = line.to_string(),
                "%VERSION%" => version = line.to_string(),
                "%DESC%" => desc = line.to_string(),
                "%SIZE%" => size = line.parse().unwrap_or(0),
                _ => {}
            }
        }
        if !name.is_empty() && size > 0 {
            pkgs.push(PackageStat { name, version, desc, size });
        }
    }
    pkgs.sort_unstable_by(|a, b| b.size.cmp(&a.size));
    pkgs
}

/// Background disk usage scan handle.
pub struct DiskScan {
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    result: Arc<Mutex<Option<DiskTree>>>,
}

impl DiskScan {
    pub fn start(root: PathBuf) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        let result = Arc::new(Mutex::new(None));
        let (c, p, r) = (cancel.clone(), progress.clone(), result.clone());
        let _ = std::thread::Builder::new().name("rf-disk-usage".into()).spawn(move || {
            let tree = DiskTree::build(&root, &c, &p);
            *r.lock() = Some(tree);
        });
        Self { cancel, progress, result }
    }

    pub fn start_with<F>(root: PathBuf, _fast: F) -> Self {
        Self::start(root)
    }

    pub fn progress(&self) -> (u64, u64) {
        (self.progress.entries.load(Ordering::Relaxed), self.progress.bytes.load(Ordering::Relaxed))
    }

    pub fn take(&self) -> Option<DiskTree> {
        self.result.lock().take()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for DiskScan {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_tree_scans_aggregates_categorizes_and_detects_apps() {
        let dir = std::env::temp_dir().join(format!("rf-du-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("videos")).unwrap();
        std::fs::create_dir_all(dir.join("pics")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join(".cache/google-chrome")).unwrap();
        std::fs::write(dir.join("videos/clip.mp4"), vec![1u8; 4000]).unwrap();
        std::fs::write(dir.join("pics/photo.png"), vec![2u8; 1500]).unwrap();
        std::fs::write(dir.join("docs/report.pdf"), vec![3u8; 500]).unwrap();
        std::fs::write(dir.join(".cache/google-chrome/cache.bin"), vec![4u8; 2000]).unwrap();

        let cancel = AtomicBool::new(false);
        let prog = Progress::default();
        let tree = DiskTree::build(&dir, &cancel, &prog);

        assert_eq!(tree.size(0), 8000);
        assert_eq!(tree.files(0), 4);
        assert!(tree.allocated(0) >= 8000);
        assert_eq!(tree.sorted_children(0, Metric::Logical).len(), 4);

        let clip_id = tree.find(&dir.join("videos/clip.mp4")).unwrap();
        assert_eq!(tree.path(clip_id), dir.join("videos/clip.mp4"));
        assert_eq!(tree.size(clip_id), 4000);

        let cats = tree.category_totals(0, Metric::Logical);
        let sum: u64 = cats.iter().map(|c| c.bytes).sum();
        assert_eq!(sum, 8000);
        assert_eq!(cats[0].category, UsageCategory::Videos);
        assert_eq!(cats[0].bytes, 4000);

        let top = tree.top_files(0, None, Metric::Logical, 2);
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].1, 4000);
        assert_eq!(top[1].1, 2000);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_and_app_buckets_cover_linux_paths() {
        let home_cache: Vec<String> = ["home", "user", ".cache", "google-chrome"].into_iter().map(String::from).collect();
        assert_eq!(classify_file(&home_cache, "blob"), UsageCategory::AppData);
        assert_eq!(detect_app_bucket(&["home", "user", ".cache", "google-chrome"]), Some(("Google Chrome".into(), AppBucket::Cache)));
        assert_eq!(detect_app_bucket(&["home", "user", ".config", "google-chrome"]), Some(("Google Chrome".into(), AppBucket::Config)));
        assert_eq!(detect_app_bucket(&["opt", "discord"]), Some(("Discord".into(), AppBucket::Install)));
        assert_eq!(classify_file(&["home".into(), "user".into(), "Videos".into()], "movie.mkv"), UsageCategory::Videos);
        assert_eq!(classify_file(&["home".into(), "user".into(), "Downloads".into()], "app.AppImage"), UsageCategory::Apps);
        assert_eq!(classify_file(&["usr".into(), "lib".into(), "foo".into()], "libfoo.so"), UsageCategory::Apps);
    }
}
