//! Linux / Omarchy desktop shell integration: XDG MIME & `.desktop` discovery, Wayland
//! `text/uri-list` + `x-special/gnome-copied-files` clipboard, terminal launch, XDG Desktop Portal
//! (`OpenURI` / notifications), and `PlatformShell` implementation.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use rf_platform::{BgraImage, ClipboardFiles, InstanceRole, KnownFolder, KnownFolderKind, PlatformShell, ThumbKind};

use crate::LinuxPlatform;

const TERMINAL_CANDIDATES: &[&str] = &["ghostty", "alacritty", "kitty", "foot", "wezterm", "xterm"];

#[derive(Debug, Clone)]
struct ClipboardRecord {
    paths: Vec<PathBuf>,
    cut: bool,
}

static CLIP_SEQ: AtomicU32 = AtomicU32::new(1);
static LAST_CLIP: OnceLock<Mutex<Option<ClipboardRecord>>> = OnceLock::new();

fn last_clip() -> &'static Mutex<Option<ClipboardRecord>> {
    LAST_CLIP.get_or_init(|| Mutex::new(None))
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let p = Path::new(bin);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|d| d.join(bin))
        .find(|cand| cand.is_file())
}

/// Resolves the preferred terminal emulator (`$TERMINAL` first, then Omarchy/Wayland fallbacks).
pub fn find_terminal() -> Option<String> {
    if let Ok(term) = std::env::var("TERMINAL") {
        let trimmed = term.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    TERMINAL_CANDIDATES
        .iter()
        .find(|bin| find_in_path(bin).is_some())
        .map(|s| (*s).to_string())
}

/// Returns `true` when `a` and `b` reside on the same mounted filesystem (`st_dev`), resolving
/// the nearest existing ancestor when a target path does not yet exist.
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    fn dev_of(mut p: &Path) -> Option<u64> {
        loop {
            if let Ok(m) = std::fs::symlink_metadata(p) {
                return Some(m.dev());
            }
            p = p.parent()?;
        }
    }
    match (dev_of(a), dev_of(b)) {
        (Some(da), Some(db)) => da == db,
        _ => false,
    }
}

// -------------------------------------------------------------------------------------------------
// RFC 3986 file:// URI, text/uri-list, and x-special/gnome-copied-files codecs
// -------------------------------------------------------------------------------------------------

/// Percent-encodes a local filesystem path as a `file:///...` URI per RFC 3986.
pub fn encode_file_uri(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let mut out = String::with_capacity("file://".len() + bytes.len() * 2);
    out.push_str("file://");
    if !bytes.starts_with(b"/") {
        out.push('/');
    }
    for &b in bytes {
        let keep = matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decodes a `file://` URI (or `file://localhost/...`) back into raw Unix path bytes.
pub fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let rest = trimmed.strip_prefix("file://")?;
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
        after_host
    } else if rest.starts_with('/') {
        rest
    } else {
        return None;
    };

    // Strip optional query/fragment if any client appended them (rare for local files).
    let path_part = path_part.split(['?', '#']).next().unwrap_or(path_part);
    let mut raw = Vec::with_capacity(path_part.len() + 1);
    if !path_part.starts_with('/') {
        raw.push(b'/');
    }
    let bytes = path_part.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                raw.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        raw.push(bytes[i]);
        i += 1;
    }
    (!raw.is_empty()).then(|| PathBuf::from(OsString::from_vec(raw)))
}

/// Encodes paths as a `text/uri-list` payload (`\r\n`-terminated lines per RFC 2483).
pub fn encode_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for p in paths {
        out.push_str(&encode_file_uri(p));
        out.push_str("\r\n");
    }
    out
}

/// Decodes a `text/uri-list` payload into local filesystem paths, ignoring comments and blanks.
pub fn decode_uri_list(raw: &str) -> Vec<PathBuf> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(decode_file_uri)
        .collect()
}

/// Encodes paths as `x-special/gnome-copied-files` (`"copy\nfile://..."` or `"cut\nfile://..."`).
pub fn encode_gnome_copied_files(paths: &[PathBuf], cut: bool) -> String {
    let mut out = String::from(if cut { "cut" } else { "copy" });
    for p in paths {
        out.push('\n');
        out.push_str(&encode_file_uri(p));
    }
    out
}

/// Decodes `x-special/gnome-copied-files`, returning `(paths, is_cut)`.
pub fn decode_gnome_copied_files(raw: &str) -> Option<(Vec<PathBuf>, bool)> {
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let mode = lines.next()?;
    let cut = match mode {
        "copy" => false,
        "cut" => true,
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines.filter_map(decode_file_uri).collect();
    (!paths.is_empty()).then_some((paths, cut))
}

// -------------------------------------------------------------------------------------------------
// Wayland clipboard (wl-copy / wl-paste) + in-process fallback
// -------------------------------------------------------------------------------------------------

fn wayland_available() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && find_in_path("wl-copy").is_some()
        && find_in_path("wl-paste").is_some()
}

fn wl_copy_bytes(mime: &str, data: &[u8]) -> anyhow::Result<()> {
    let mut child = Command::new("wl-copy")
        .arg("--type")
        .arg(mime)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        stdin.write_all(data)?;
    }
    // `wl-copy` forks/stays alive to serve the selection; `wait` finishes after fork setup.
    let _ = child.wait();
    Ok(())
}

fn wl_paste_list_types() -> Vec<String> {
    let Ok(out) = Command::new("wl-paste")
        .arg("--list-types")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn wl_paste_type(mime: &str) -> Option<Vec<u8>> {
    let out = Command::new("wl-paste")
        .arg("--no-newline")
        .arg("--type")
        .arg(mime)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

pub fn clipboard_sequence() -> u32 {
    CLIP_SEQ.load(Ordering::Relaxed)
}

pub fn clipboard_clear() -> anyhow::Result<()> {
    *last_clip().lock().unwrap() = None;
    CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && find_in_path("wl-copy").is_some()
    {
        let _ = Command::new("wl-copy")
            .arg("--clear")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    Ok(())
}

pub fn clipboard_has_files() -> bool {
    matches!(LinuxPlatform.clipboard_get_files(), Ok(Some(cf)) if !cf.paths.is_empty())
}

pub fn clipboard_set_text(text: &str) -> anyhow::Result<()> {
    *last_clip().lock().unwrap() = None;
    CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
    if wayland_available() {
        wl_copy_bytes("text/plain;charset=utf-8", text.as_bytes())?;
    }
    Ok(())
}

pub fn clipboard_set_png(png: &[u8]) -> anyhow::Result<()> {
    *last_clip().lock().unwrap() = None;
    CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
    if wayland_available() {
        wl_copy_bytes("image/png", png)?;
    }
    Ok(())
}

pub fn clipboard_get_text() -> Option<String> {
    if !wayland_available() {
        return None;
    }
    let types = wl_paste_list_types();
    for mime in ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"] {
        if types.iter().any(|t| t == mime)
            && let Some(bytes) = wl_paste_type(mime)
        {
            return String::from_utf8(bytes).ok();
        }
    }
    None
}

pub fn clipboard_get_png() -> Option<Vec<u8>> {
    if !wayland_available() {
        return None;
    }
    let types = wl_paste_list_types();
    if types.iter().any(|t| t == "image/png") {
        return wl_paste_type("image/png");
    }
    None
}

// -------------------------------------------------------------------------------------------------
// XDG MIME detection & .desktop discovery / Exec expansion
// -------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopApp {
    /// Desktop entry ID (e.g. `org.gnome.Loupe.desktop`).
    pub id: String,
    pub name: String,
    pub exec: String,
    pub icon: Option<String>,
    pub mime_types: Vec<String>,
    pub terminal: bool,
    pub desktop_path: PathBuf,
}

/// Ordered XDG application directories (highest precedence first).
pub fn application_dirs() -> Vec<PathBuf> {
    let mut dirs_out = Vec::new();
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")));
    if let Some(dh) = data_home {
        dirs_out.push(dh.join("applications"));
    }

    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for entry in data_dirs.split(':').filter(|s| !s.is_empty()) {
        dirs_out.push(Path::new(entry).join("applications"));
    }
    dirs_out
}

/// Parses a `.desktop` file `[Desktop Entry]` section cleanly, returning `None` if hidden,
/// `NoDisplay=true`, non-Application, missing `Name`/`Exec`, or excluded for `current_desktop`.
pub fn parse_desktop_entry_str(id: &str, desktop_path: &Path, raw: &str, current_desktop: Option<&str>) -> Option<DesktopApp> {
    let mut in_entry = false;
    let mut kind = String::new();
    let mut name = String::new();
    let mut exec = String::new();
    let mut icon = None;
    let mut mime_types = Vec::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut terminal = false;
    let mut only_show_in: Vec<String> = Vec::new();
    let mut not_show_in: Vec<String> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Type" => kind = val.to_string(),
            "Name" => name = val.to_string(),
            "Exec" => exec = val.to_string(),
            "Icon" if !val.is_empty() => icon = Some(val.to_string()),
            "MimeType" => {
                mime_types = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_ascii_lowercase())
                    .collect();
            }
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = val.eq_ignore_ascii_case("true"),
            "OnlyShowIn" => {
                only_show_in = val.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            }
            "NotShowIn" => {
                not_show_in = val.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            }
            _ => {}
        }
    }

    if kind != "Application" || no_display || hidden || name.is_empty() || exec.is_empty() {
        return None;
    }

    if let Some(cur) = current_desktop {
        let active: Vec<&str> = cur.split(':').map(str::trim).filter(|s| !s.is_empty()).collect();
        if !only_show_in.is_empty() && !only_show_in.iter().any(|d| active.iter().any(|a| a.eq_ignore_ascii_case(d))) {
            return None;
        }
        if not_show_in.iter().any(|d| active.iter().any(|a| a.eq_ignore_ascii_case(d))) {
            return None;
        }
    } else if !only_show_in.is_empty() {
        return None;
    }

    Some(DesktopApp {
        id: id.to_string(),
        name,
        exec,
        icon,
        mime_types,
        terminal,
        desktop_path: desktop_path.to_path_buf(),
    })
}

fn collect_desktop_files_in(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_desktop_files_in(base, &p, out);
        } else if p.extension().is_some_and(|e| e == "desktop")
            && let Ok(rel) = p.strip_prefix(base)
        {
            // Nested subdirs map to `-`-joined IDs per the Desktop Entry spec.
            let id = rel.to_string_lossy().replace('/', "-");
            out.push((id, p));
        }
    }
}

/// Discovers valid visible desktop applications across standard XDG `applications/` directories.
pub fn discover_desktop_apps() -> Vec<DesktopApp> {
    discover_desktop_apps_in(&application_dirs())
}

pub fn discover_desktop_apps_in(dirs: &[PathBuf]) -> Vec<DesktopApp> {
    let cur_desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let mut seen_ids = HashSet::new();
    let mut apps = Vec::new();

    for base in dirs {
        let mut files = Vec::new();
        collect_desktop_files_in(base, base, &mut files);
        for (id, path) in files {
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(app) = parse_desktop_entry_str(&id, &path, &raw, cur_desktop.as_deref()) {
                apps.push(app);
            }
        }
    }
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    apps
}

fn split_exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = exec.chars().peekable();

    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, q @ ('"' | '\'')) => {
                quote = Some(q);
                in_token = true;
            }
            (Some(q), c) if c == q => {
                quote = None;
            }
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
                in_token = true;
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
                in_token = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            (_, c) => {
                cur.push(c);
                in_token = true;
            }
        }
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

/// Expands a `.desktop` `Exec=` line into argv tokens (`%f`, `%F`, `%u`, `%U`, `%c`, `%k`, `%%`).
pub fn expand_exec(exec: &str, name: &str, desktop_path: Option<&Path>, paths: &[PathBuf]) -> Option<Vec<String>> {
    let raw_tokens = split_exec_tokens(exec);
    if raw_tokens.is_empty() {
        return None;
    }
    let mut argv = Vec::with_capacity(raw_tokens.len() + paths.len());
    let mut placed_targets = false;

    for tok in raw_tokens {
        match tok.as_str() {
            "%f" => {
                placed_targets = true;
                if let Some(first) = paths.first() {
                    argv.push(first.to_string_lossy().into_owned());
                }
            }
            "%F" => {
                placed_targets = true;
                for p in paths {
                    argv.push(p.to_string_lossy().into_owned());
                }
            }
            "%u" => {
                placed_targets = true;
                if let Some(first) = paths.first() {
                    argv.push(encode_file_uri(first));
                }
            }
            "%U" => {
                placed_targets = true;
                for p in paths {
                    argv.push(encode_file_uri(p));
                }
            }
            "%i" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {
                // Icon / deprecated fields are dropped per Desktop Entry specification.
            }
            "%c" => argv.push(name.to_string()),
            "%k" => {
                if let Some(dp) = desktop_path {
                    argv.push(dp.to_string_lossy().into_owned());
                }
            }
            _ => {
                let mut expanded = String::with_capacity(tok.len());
                let mut chars = tok.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '%' {
                        match chars.peek().copied() {
                            Some('%') => {
                                chars.next();
                                expanded.push('%');
                            }
                            Some('f') => {
                                chars.next();
                                placed_targets = true;
                                if let Some(first) = paths.first() {
                                    expanded.push_str(&first.to_string_lossy());
                                }
                            }
                            Some('u') => {
                                chars.next();
                                placed_targets = true;
                                if let Some(first) = paths.first() {
                                    expanded.push_str(&encode_file_uri(first));
                                }
                            }
                            Some('c') => {
                                chars.next();
                                expanded.push_str(name);
                            }
                            Some('k') => {
                                chars.next();
                                if let Some(dp) = desktop_path {
                                    expanded.push_str(&dp.to_string_lossy());
                                }
                            }
                            Some('F' | 'U' | 'i' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {
                                chars.next();
                            }
                            _ => expanded.push('%'),
                        }
                    } else {
                        expanded.push(c);
                    }
                }
                if !expanded.is_empty() {
                    argv.push(expanded);
                }
            }
        }
    }

    if argv.is_empty() {
        return None;
    }
    if !placed_targets && !paths.is_empty() {
        for p in paths {
            argv.push(p.to_string_lossy().into_owned());
        }
    }
    Some(argv)
}

fn globs2_map() -> &'static HashMap<String, String> {
    static GLOBS: OnceLock<HashMap<String, String>> = OnceLock::new();
    GLOBS.get_or_init(|| {
        let mut best: HashMap<String, (u32, String)> = HashMap::new();
        let mut files = Vec::new();
        if let Some(dh) = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
        {
            files.push(dh.join("mime/globs2"));
        }
        let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        for d in data_dirs.split(':').filter(|s| !s.is_empty()) {
            files.push(Path::new(d).join("mime/globs2"));
        }
        for file in files {
            let Ok(raw) = std::fs::read_to_string(&file) else {
                continue;
            };
            for line in raw.lines() {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut parts = line.splitn(4, ':');
                let (Some(weight_s), Some(mime), Some(pattern)) = (parts.next(), parts.next(), parts.next()) else {
                    continue;
                };
                let weight: u32 = weight_s.parse().unwrap_or(50);
                if let Some(ext) = pattern.strip_prefix("*.") {
                    if !ext.contains(['*', '?', '[']) {
                        let ext_l = ext.to_ascii_lowercase();
                        let replace = best.get(&ext_l).is_none_or(|(w, _)| weight >= *w);
                        if replace {
                            best.insert(ext_l, (weight, mime.to_ascii_lowercase()));
                        }
                    }
                }
            }
        }
        best.into_iter().map(|(k, (_, m))| (k, m)).collect()
    })
}

fn fallback_mime_for_ext(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "txt" | "log" | "cfg" | "conf" | "ini" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "rs" => "text/x-rust",
        "py" => "text/x-python",
        "js" | "mjs" => "text/javascript",
        "ts" => "text/typescript",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/yaml",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "jxl" => "image/jxl",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "xz" => "application/x-xz",
        "zst" => "application/zstd",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "iso" => "application/vnd.efi.iso",
        _ => return None,
    })
}

/// Resolves the MIME type for a path without unnecessary blocking subprocesses.
pub fn mime_for_path(path: &Path) -> String {
    if path.is_dir() {
        return "inode/directory".into();
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_l = ext.to_ascii_lowercase();
        if let Some(m) = globs2_map().get(&ext_l) {
            return m.clone();
        }
        if let Some(m) = fallback_mime_for_ext(&ext_l) {
            return m.to_string();
        }
    }
    if path.is_file()
        && find_in_path("xdg-mime").is_some()
        && let Ok(out) = Command::new("xdg-mime").arg("query").arg("filetype").arg(path).output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase();
        if !s.is_empty() {
            return s;
        }
    }
    "application/octet-stream".into()
}

fn mimeapps_paths() -> Vec<PathBuf> {
    let mut files = Vec::new();
    let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")));
    if let Some(c) = cfg_home {
        files.push(c.join("mimeapps.list"));
    }
    if let Some(dh) = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
    {
        files.push(dh.join("applications/mimeapps.list"));
    }
    files.push(PathBuf::from("/etc/xdg/mimeapps.list"));
    files
}

fn mimeapps_associations_for(mime: &str, files: &[PathBuf]) -> (Vec<String>, Vec<String>, HashSet<String>) {
    let mut defaults = Vec::new();
    let mut added = Vec::new();
    let mut removed = HashSet::new();

    for file in files {
        let Ok(raw) = std::fs::read_to_string(file) else {
            continue;
        };
        let mut section = String::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed.to_string();
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            if !k.trim().eq_ignore_ascii_case(mime) {
                continue;
            }
            let ids = v.split(';').map(str::trim).filter(|s| !s.is_empty());
            match section.as_str() {
                "[Default Applications]" => defaults.extend(ids.map(str::to_string)),
                "[Added Associations]" => added.extend(ids.map(str::to_string)),
                "[Removed Associations]" => removed.extend(ids.map(str::to_string)),
                _ => {}
            }
        }
    }
    (defaults, added, removed)
}

fn mime_matches(pattern: &str, mime: &str) -> bool {
    if pattern == mime {
        return true;
    }
    if let Some((pmaj, _)) = pattern.split_once("/*")
        && let Some((mmaj, _)) = mime.split_once('/')
    {
        return pmaj == mmaj;
    }
    false
}

/// Returns candidate applications for `mime`, sorted with the user default first.
pub fn apps_for_mime_with(mime: &str, all_apps: &[DesktopApp], mimeapps: &[PathBuf]) -> Vec<DesktopApp> {
    let mime_l = mime.to_ascii_lowercase();
    let (defaults, added, removed) = mimeapps_associations_for(&mime_l, mimeapps);
    let mut by_id: HashMap<&str, &DesktopApp> = HashMap::new();
    for a in all_apps {
        by_id.insert(a.id.as_str(), a);
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_id = |id: &str| {
        if !removed.contains(id) && seen.insert(id.to_string())
            && let Some(app) = by_id.get(id)
        {
            out.push((*app).clone());
        }
    };

    for id in &defaults {
        push_id(id);
    }
    for id in &added {
        push_id(id);
    }

    // Exact MIME matches before major/* wildcards.
    for app in all_apps {
        if !removed.contains(&app.id)
            && !seen.contains(&app.id)
            && app.mime_types.iter().any(|m| m == &mime_l)
        {
            seen.insert(app.id.clone());
            out.push(app.clone());
        }
    }
    for app in all_apps {
        if !removed.contains(&app.id)
            && !seen.contains(&app.id)
            && app.mime_types.iter().any(|m| mime_matches(m, &mime_l))
        {
            seen.insert(app.id.clone());
            out.push(app.clone());
        }
    }
    out
}

/// Returns `.desktop` applications capable of opening `path` (default first).
pub fn apps_for_path(path: &Path) -> Vec<DesktopApp> {
    let mime = mime_for_path(path);
    let all = discover_desktop_apps();
    apps_for_mime_with(&mime, &all, &mimeapps_paths())
}

/// Returns the default `.desktop` application for `path`, if known.
pub fn default_app_for_path(path: &Path) -> Option<DesktopApp> {
    apps_for_path(path).into_iter().next()
}

/// Launches a parsed `.desktop` application with the given filesystem targets.
pub fn launch_desktop_app(app: &DesktopApp, paths: &[PathBuf]) -> anyhow::Result<()> {
    let argv = expand_exec(&app.exec, &app.name, Some(&app.desktop_path), paths)
        .ok_or_else(|| anyhow::anyhow!("empty Exec line in {}", app.id))?;
    if app.terminal {
        let term = find_terminal().ok_or_else(|| anyhow::anyhow!("no terminal emulator found for {}", app.id))?;
        Command::new(term)
            .arg("-e")
            .args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        return Ok(());
    }
    if Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    // Fallback to `gtk-launch` with the desktop ID if the Exec binary isn't directly resolvable.
    let mut cmd = Command::new("gtk-launch");
    cmd.arg(&app.id);
    for p in paths {
        cmd.arg(p);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    Ok(())
}

// -------------------------------------------------------------------------------------------------
// XDG Desktop Portal helpers (OpenURI + Freedesktop desktop notifications)
// -------------------------------------------------------------------------------------------------

/// Sends a Freedesktop desktop notification (via `notify-send`, or D-Bus `Notifications` fallback).
pub fn send_notification(title: &str, body: &str) -> anyhow::Result<()> {
    if find_in_path("notify-send").is_some()
        && Command::new("notify-send")
            .args(["-a", "Rust Files", title, body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    {
        return Ok(());
    }
    if find_in_path("gdbus").is_some() {
        Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.Notifications",
                "--object-path",
                "/org/freedesktop/Notifications",
                "--method",
                "org.freedesktop.Notifications.Notify",
                "Rust Files",
                "0",
                "",
                title,
                body,
                "[]",
                "{}",
                "5000",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        return Ok(());
    }
    anyhow::bail!("no Freedesktop notification tool found (notify-send / gdbus)")
}

/// Opens a file or URL using `xdg-open`, falling back to `gio open` or XDG Portal `OpenURI`.
pub fn open_via_portal_or_xdg(path: &Path) -> anyhow::Result<()> {
    if find_in_path("xdg-open").is_some()
        && Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    {
        return Ok(());
    }
    if find_in_path("gio").is_some()
        && Command::new("gio")
            .arg("open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    {
        return Ok(());
    }
    if find_in_path("gdbus").is_some() {
        let uri = {
            let s = path.to_string_lossy();
            if s.contains("://") {
                s.into_owned()
            } else {
                encode_file_uri(path)
            }
        };
        let status = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--timeout",
                "2",
                "--dest",
                "org.freedesktop.portal.Desktop",
                "--object-path",
                "/org/freedesktop/portal/desktop",
                "--method",
                "org.freedesktop.portal.OpenURI.OpenURI",
                "",
                &uri,
                "{}",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            return Ok(());
        }
    }
    anyhow::bail!("unable to launch {}", path.display())
}

// -------------------------------------------------------------------------------------------------
// PlatformShell impl
// -------------------------------------------------------------------------------------------------

impl PlatformShell for LinuxPlatform {
    fn open_path(&self, path: &Path) -> anyhow::Result<()> {
        open_via_portal_or_xdg(path)
    }

    fn open_with(&self, path: &Path, app_id: &str) -> anyhow::Result<()> {
        let apps = discover_desktop_apps();
        if let Some(app) = apps
            .into_iter()
            .find(|a| a.id == app_id || a.id.trim_end_matches(".desktop") == app_id.trim_end_matches(".desktop"))
        {
            return launch_desktop_app(&app, &[path.to_path_buf()]);
        }
        if Command::new("gtk-launch")
            .arg(app_id)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
        Command::new(app_id)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }

    fn open_terminal(&self, dir: &Path) -> anyhow::Result<()> {
        let term = find_terminal().ok_or_else(|| anyhow::anyhow!("no terminal emulator found ($TERMINAL or known Wayland terminals)"))?;
        Command::new(term)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }

    fn show_properties(&self, _paths: &[PathBuf]) -> anyhow::Result<()> {
        anyhow::bail!("properties are displayed in-app on Linux")
    }

    fn known_folders(&self) -> Vec<KnownFolder> {
        let specs = [
            (KnownFolderKind::Home, "Home", dirs::home_dir()),
            (KnownFolderKind::Desktop, "Desktop", dirs::desktop_dir()),
            (KnownFolderKind::Documents, "Documents", dirs::document_dir()),
            (KnownFolderKind::Downloads, "Downloads", dirs::download_dir()),
            (KnownFolderKind::Music, "Music", dirs::audio_dir()),
            (KnownFolderKind::Pictures, "Pictures", dirs::picture_dir()),
            (KnownFolderKind::Videos, "Videos", dirs::video_dir()),
        ];
        specs
            .into_iter()
            .filter_map(|(kind, name, path)| {
                path.map(|p| KnownFolder {
                    kind,
                    name: name.to_string(),
                    path: p,
                })
            })
            .collect()
    }

    fn clipboard_copy_files(&self, paths: &[PathBuf], cut: bool) -> anyhow::Result<()> {
        *last_clip().lock().unwrap() = Some(ClipboardRecord {
            paths: paths.to_vec(),
            cut,
        });
        CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
        if wayland_available() && !paths.is_empty() {
            // `text/uri-list` interoperates cleanly with Wayland terminals, editors, and browsers.
            let uri_list = encode_uri_list(paths);
            if let Err(e) = wl_copy_bytes("text/uri-list", uri_list.as_bytes()) {
                log::warn!("wl-copy text/uri-list failed: {e}");
            }
        }
        Ok(())
    }

    fn clipboard_get_files(&self) -> anyhow::Result<Option<ClipboardFiles>> {
        let cached = last_clip().lock().unwrap().clone();
        if wayland_available() {
            let types = wl_paste_list_types();
            if types.iter().any(|t| t == "x-special/gnome-copied-files")
                && let Some(bytes) = wl_paste_type("x-special/gnome-copied-files")
                && let Some((paths, cut)) = decode_gnome_copied_files(&String::from_utf8_lossy(&bytes))
            {
                return Ok(Some(ClipboardFiles { paths, cut }));
            }
            if types.iter().any(|t| t == "text/uri-list")
                && let Some(bytes) = wl_paste_type("text/uri-list")
            {
                let paths = decode_uri_list(&String::from_utf8_lossy(&bytes));
                if !paths.is_empty() {
                    let cut = cached.as_ref().is_some_and(|c| c.cut && c.paths == paths);
                    return Ok(Some(ClipboardFiles { paths, cut }));
                }
            }
        }
        Ok(cached.map(|c| ClipboardFiles { paths: c.paths, cut: c.cut }))
    }

    fn load_thumbnail(&self, _path: &Path, _size_px: u32, _kind: ThumbKind) -> anyhow::Result<BgraImage> {
        anyhow::bail!("Linux thumbnail loader is handled by image crate / rf-app cache")
    }

    fn acquire_single_instance(&self, _app_id: &str, _message: &str) -> anyhow::Result<InstanceRole> {
        Ok(InstanceRole::Primary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CleanDir(PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> CleanDir {
        let dir = std::env::temp_dir().join(format!("rf-linux-shell-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        CleanDir(dir)
    }

    #[test]
    fn uri_list_and_gnome_copied_files_round_trip_with_spaces_and_unicode() {
        let paths = vec![
            PathBuf::from("/home/user/My Documents/résumé 2026 #1?.pdf"),
            PathBuf::from("/tmp/日本語 ファイル/note%check.txt"),
        ];
        let uri_list = encode_uri_list(&paths);
        assert!(uri_list.contains("file:///home/user/My%20Documents/r%C3%A9sum%C3%A9%202026%20%231%3F.pdf"));
        assert!(uri_list.contains("note%25check.txt"));
        assert_eq!(decode_uri_list(&format!("# comment\r\n{uri_list}\r\n")), paths);

        for cut in [false, true] {
            let gnome = encode_gnome_copied_files(&paths, cut);
            let (decoded, decoded_cut) = decode_gnome_copied_files(&gnome).unwrap();
            assert_eq!(decoded, paths);
            assert_eq!(decoded_cut, cut);
        }
        assert_eq!(decode_gnome_copied_files("invalid\nfile:///tmp/a"), None);
        assert_eq!(decode_file_uri("file://localhost/tmp/hello%20world"), Some(PathBuf::from("/tmp/hello world")));
    }

    #[test]
    fn desktop_entry_parsing_and_exec_expansion_handle_field_codes_and_visibility() {
        let d = temp_dir("desktop");
        let hidden_path = d.0.join("hidden.desktop");
        let app_path = d.0.join("viewer.desktop");

        std::fs::write(
            &hidden_path,
            "[Desktop Entry]\nType=Application\nName=Hidden Tool\nExec=tool %f\nNoDisplay=true\n",
        )
        .unwrap();
        std::fs::write(
            &app_path,
            "[Desktop Entry]\nType=Application\nName=Omarchy Viewer\nExec=\"/usr/bin/my viewer\" -i %i -c %c -- %U\nMimeType=image/png;image/webp;\nIcon=loupe\nOnlyShowIn=Hyprland;GNOME;\n",
        )
        .unwrap();

        assert!(parse_desktop_entry_str("hidden.desktop", &hidden_path, &std::fs::read_to_string(&hidden_path).unwrap(), Some("Hyprland")).is_none());
        assert!(parse_desktop_entry_str("viewer.desktop", &app_path, &std::fs::read_to_string(&app_path).unwrap(), Some("KDE")).is_none());

        let app = parse_desktop_entry_str("viewer.desktop", &app_path, &std::fs::read_to_string(&app_path).unwrap(), Some("Hyprland")).unwrap();
        assert_eq!(app.name, "Omarchy Viewer");
        assert_eq!(app.mime_types, vec!["image/png", "image/webp"]);

        let argv = expand_exec(
            &app.exec,
            &app.name,
            Some(&app.desktop_path),
            &[PathBuf::from("/tmp/a b.png"), PathBuf::from("/tmp/c.webp")],
        )
        .unwrap();
        assert_eq!(
            argv,
            vec![
                "/usr/bin/my viewer",
                "-i",
                "-c",
                "Omarchy Viewer",
                "--",
                "file:///tmp/a%20b.png",
                "file:///tmp/c.webp",
            ]
        );

        // Exec without field codes appends file arguments at the end.
        let appended = expand_exec("nvim -R", "Neovim", None, &[PathBuf::from("/tmp/note.txt")]).unwrap();
        assert_eq!(appended, vec!["nvim", "-R", "/tmp/note.txt"]);
    }

    #[test]
    fn mime_open_with_lookup_orders_default_then_exact_then_wildcard() {
        let d = temp_dir("mime");
        let apps_dir = d.0.join("apps");
        std::fs::create_dir_all(&apps_dir).unwrap();
        let make = |id: &str, name: &str, mimes: &str| {
            let p = apps_dir.join(id);
            let raw = format!("[Desktop Entry]\nType=Application\nName={name}\nExec={name} %F\nMimeType={mimes}\n");
            parse_desktop_entry_str(id, &p, &raw, None).unwrap()
        };
        let all = vec![
            make("wild.desktop", "WildViewer", "image/*;"),
            make("exact1.desktop", "Loupe", "image/png;image/jpeg;"),
            make("exact2.desktop", "GIMP", "image/png;"),
            make("other.desktop", "MPV", "video/mp4;"),
        ];
        let mimeapps = d.0.join("mimeapps.list");
        std::fs::write(&mimeapps, "[Default Applications]\nimage/png=exact2.desktop;\n").unwrap();

        let ranked = apps_for_mime_with("image/png", &all, &[mimeapps]);
        let ids: Vec<&str> = ranked.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["exact2.desktop", "exact1.desktop", "wild.desktop"]);
    }

    #[test]
    fn in_memory_clipboard_copy_cut_round_trip() {
        let sample = vec![PathBuf::from("/tmp/file one.txt"), PathBuf::from("/tmp/two.rs")];
        LinuxPlatform.clipboard_copy_files(&sample, true).unwrap();
        // Verify cached fallback state directly when WAYLAND_DISPLAY is absent or external clipboard didn't override it.
        let rec = last_clip().lock().unwrap().clone().unwrap();
        assert_eq!(rec.paths, sample);
        assert!(rec.cut);
    }
}
