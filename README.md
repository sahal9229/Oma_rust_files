<p align="center">
  <img alt="Rust Files logo" src="crates/rf-app/assets/rustyfiles.svg" width="84">
</p>

<h1 align="center">Rust Files</h1>

<p align="center">
  <b>A file manager that never waits on the disk.</b><br>
  Tabs, dual panes, archives that open like folders, universal file conversion, full disk usage and a preview on <kbd>Space</kbd>.<br>
  Built in Rust with Wayland/GPUI for Omarchy (Arch Linux + Hyprland).
</p>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>100% Rust</h3>native Wayland &amp; GPUI desktop app<br><sub>built for Omarchy / Hyprland</sub></td>
    <td align="center" width="25%"><h3>Any Format</h3>pictures, PDF, audio, video &amp; office<br><sub>pure Rust + ffmpeg / magick / LibreOffice</sub></td>
    <td align="center" width="25%"><h3>9 Categories</h3>full disk usage &amp; per-app breakdown<br><sub>plus installed pacman packages</sub></td>
    <td align="center" width="25%"><h3>840 Tests</h3>passing across the Linux crates<br><sub>rf-app · rf-convert · rf-linux</sub></td>
  </tr>
</table>

<p align="center">
  <img alt="Arch Linux / Omarchy" src="https://img.shields.io/badge/Arch_Linux-Omarchy-ff6a1a?labelColor=232326">
  <img alt="Wayland / Hyprland" src="https://img.shields.io/badge/Wayland-Hyprland-3d3d44?labelColor=232326">
  <img alt="Rust / gpui-kit" src="https://img.shields.io/badge/Rust-gpui--kit-3d3d44?labelColor=232326">
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
</p>

<p align="center">
  <a href="#install"><img alt="Install on Arch / Omarchy" src="https://img.shields.io/badge/Install_on_Arch_%2F_Omarchy-FF6A1A?style=for-the-badge&logo=archlinux&logoColor=white"></a>
  <a href="#build-from-source"><img alt="Build from source" src="https://img.shields.io/badge/Build_from_source-232326?style=for-the-badge&logo=rust&logoColor=white"></a>
  <a href="#under-the-hood"><img alt="Under the hood" src="https://img.shields.io/badge/Under_the_hood-232326?style=for-the-badge&logo=linux&logoColor=white"></a>
  <br>
  <sub>Clean Omarchy Linux port of <a href="https://github.com/gelenmedya/rustyfiles">gelenmedya/rustyfiles</a>, focused solely on native Linux workflows.</sub>
</p>

> [!IMPORTANT]
> **Built for Omarchy / Hyprland on Wayland.**
> Context menus, Settings dropdowns, flyouts, tooltips, and the Properties dialog render as in-window floating overlays instead of separate `xdg_toplevel` surfaces, so Hyprland never tiles popups as extra windows. Windows-only UI controls (Quick setup, Dock and shell, HyperGlass, Explorer replacement) are hidden on Linux.

<table>
  <tr>
    <td width="33%" valign="top">
      <b>Never waits on the disk</b><br>
      Listing, icons, thumbnails, context menus, conversions, disk scans, and duplicate hashing all run off the UI thread so large folders stay responsive.
    </td>
    <td width="33%" valign="top">
      <b>Built-in conversion &amp; disk usage</b><br>
      Convert pictures, PDFs, audio, video, tables, archives, and Office docs from the right-click menu, and inspect space by category, app, package, or largest file.
    </td>
    <td width="33%" valign="top">
      <b>Native Linux integration</b><br>
      POSIX <code>/</code> paths everywhere, FreeDesktop Trash, <code>inotify</code> live watching (skipping cache churn), XDG MIME lookup, <code>wl-clipboard</code>, and <code>pacman</code> package sizes.
    </td>
  </tr>
</table>

## What it does

- **Browsing.** Tabs you can reorder or detach, saved sessions, dual pane, Details, grid, list, column and Photos views, grouping, a preview pane, colour tags, the Shelf, FTP and SFTP.
- **Files.** Undo and redo, bulk rename, folder sizes on demand, FreeDesktop Trash, in-window Properties modal, and full drag and drop.
- **Archives.** ZIP, 7z, RAR, tar and ISO open like folders; ZIP, 7z and tar can be edited and created right inside the app.
- **Convert.** Right-click › Convert turns pictures, PDFs, sound, video, documents, tables and archives into other formats — plus **Other format…** for any available extension.
- **Disk usage.** Interactive treemap, **Categories** breakdown, **Apps** (per-app config/cache/data + installed `pacman` packages), **Files** (largest files), and SHA-256 **Duplicates**.
- **Search.** Fast local name index and quick search (<kbd>Ctrl</kbd>+<kbd>K</kbd> / <kbd>Alt</kbd>+<kbd>Space</kbd>) so it doesn't collide with Omarchy's <kbd>Super</kbd>+<kbd>Space</kbd> launcher.
- **Preview.** Press <kbd>Space</kbd> to open DirectLook — images, text, code, archives, audio, video, and email previews in a lightweight floating window.

<details>
<summary><b>Every feature in detail</b></summary>

**Browsing.** Tabs with pinning, renaming, drag-to-reorder, and saved sessions. Dual pane (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>) with folder comparison (<kbd>Shift</kbd>+<kbd>F2</kbd>). Details, grid, list, column, cards, and Photos views, grouping, preview pane, search, colour tags, the Shelf, and FTP/SFTP. On-demand folder sizes and a Git status column.

**Linux desktop.** Native `rf-linux` backend with POSIX `/` path normalization, FreeDesktop Trash with restore/empty, `inotify` watching that excludes `.cache` and browser cache churn (preventing `WatchNotFound` spam), XDG MIME / `.desktop` entry handling, `xdg-open`, and `wl-clipboard` copy/cut support.

**Wayland overlays.** Context menus, Settings dropdowns, flyouts, Status Center, hover tooltips, and Properties render inside the current window as floating overlays so tiling compositors like Hyprland keep everything in place.

**Archives.** Browse ZIP, 7z, RAR, tar family, and ISO like folders; extract, create, and edit ZIP, 7z, and tar.zst using pure-Rust crates.

**Languages.** Multi-language JSON tables in `crates/rf-app/locales/`, following the system language or the override chosen in Settings › General.

</details>

## DirectLook

Select a file and press <kbd>Space</kbd> to open **DirectLook**: video and audio playback, images, syntax-highlighted source code, archive listings, email (`.eml`) previews, and file details. Arrow keys step through the folder while it stays open. It runs as its own binary (`directlook`) so heavy media never weighs down the main window.

## Convert

Right-click any supported selection › **Convert** to write converted files next to the originals without overwriting existing files:

- **Pictures:** PNG, JPEG, WebP, BMP, TIFF, GIF (animated frames preserved), QOI, ICO, AVIF, JXL — with EXIF orientation, 16-bit PNG/TIFF, EXIF carry-over, and `magick` / `ffmpeg` fallbacks for HEIC/HEIF, RAW, SVG, PSD, and EXR.
- **Documents & PDFs:** Images → PDF (pure Rust), PDF → PNG/JPEG pages (`pdftoppm` or `gs`), TXT/MD/HTML → PDF (using system fonts on Arch/Linux), and Office formats (`doc`, `docx`, `odt`, `rtf`, `ppt`, `pptx`, `odp`, `xls`, `xlsx`, `ods`) via headless LibreOffice.
- **Audio:** MP3, M4A/AAC, FLAC, WAV, OGG (Vorbis), Opus, AIFF, AC3, WMA via `ffmpeg` + `ffprobe` progress/cancel (plus pure-Rust WAV/FLAC fallback when `ffmpeg` is absent).
- **Video:** MP4 (H.264/HEVC), WebM, MKV, MOV, AVI, OGV, extracted audio (MP3/M4A/WAV), animated GIF, and single image frame grabs via `ffmpeg`.
- **Tables & Archives:** CSV, TSV, XLSX, ODS, JSON, HTML, Markdown, ZIP, 7z, and tar.zst.
- **Other format…:** Enter any target extension supported by `rf-convert`, `ffmpeg`, ImageMagick, or LibreOffice.

## Disk usage

Open **Show disk usage** on any folder or drive to run a parallel compact struct-of-arrays scan (`rf-linux::diskusage`) that skips symlinks and pseudo-filesystems (`/proc`, `/sys`, `/dev`, `/run`, ...) and deduplicates hard links (`st_blocks * 512`) for **Size on disk**:

- **Usage:** Interactive treemap and child list with a clickable category bar strip.
- **Categories:** Mutually exclusive breakdown across `Videos`, `Images`, `Audio`, `Documents`, `Archives`, `Code`, `Apps`, `App Data & Caches`, and `Other`, with the largest files in each category.
- **Apps:** Switch between **App data & caches in folder** (`.config`, `.cache`, `.local/share`, `.local/state`, `.var/app`, `/opt`, and developer toolchains) and **Installed packages (pacman)** read from `/var/lib/pacman/local/*/desc`.
- **Files:** Top 250 largest individual files with category badges and folder share.
- **Duplicates:** Size-grouped SHA-256 duplicate finder (head + full content hash) with live progress and cancellation.

## Install

### Arch Linux / Omarchy (`makepkg`)

```bash
cd packaging/arch
makepkg -si
```

This builds `rust-files` and `directlook` with `options+=(!lto)` (avoiding GCC LTO link failures with `ring`/`zstd-sys`) and installs:
- `/usr/bin/rust-files` and `/usr/bin/directlook`
- `/usr/share/applications/rust-files.desktop`
- Icons under `/usr/share/icons/hicolor/`
- MIT license under `/usr/share/licenses/rust-files/LICENSE`

See [packaging/arch/README.md](packaging/arch/README.md) for full details.

<details>
<summary><b>Optional runtime dependencies</b></summary>

| Package / tool | Purpose |
|---|---|
| `ffmpeg` / `ffprobe` | Audio and video conversions (MP3, M4A, OGG, Opus, WebM, MKV, MOV, AVI, GIF, frame grabs) |
| `imagemagick` (`magick`) | RAW, HEIC/HEIF, SVG, PSD, and EXR image decoding/conversion |
| `poppler` (`pdftoppm`) or `ghostscript` (`gs`) | PDF → PNG/JPEG page rendering |
| `libreoffice-fresh` / `libreoffice-still` (`soffice`) | Office document conversions |
| `libnotify` | Desktop notifications for background transfers |
| `xdg-desktop-portal` + `xdg-desktop-portal-hyprland` | Native portal support |
| `fontconfig`, `hicolor-icon-theme` | Font cache and icon theme directories |

</details>

<details>
<summary><b>Hyprland rules, default file manager &amp; keybind</b></summary>

Keep `directlook` floating and centered on Hyprland:

```ini
windowrulev2 = float, class:^(directlook)$
windowrulev2 = center, class:^(directlook)$
windowrulev2 = stayfocused, class:^(rust-files)$, initialTitle:^$
```

Make `rust-files` the default handler for folders:

```bash
xdg-mime default rust-files.desktop inode/directory
```

</details>

<details id="build-from-source">
<summary><b>Build from source</b></summary>

Requires Rust (stable), `pkgconf`, `clang`, Wayland/XKB/Vulkan dev libraries, and `wl-clipboard`.

```bash
# Run Linux unit tests
cargo test -p rf-convert -p rf-linux -p rf-app --lib

# Build release binaries
cargo build --release -p rf-app --bin rust-files --bin directlook

# Run directly
./target/release/rust-files
```

</details>

## Under the hood

<details>
<summary><b>Keyboard</b></summary>

| Keys | Action |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> | New tab, close tab, reopen closed tab |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> or <kbd>Alt</kbd>+<kbd>D</kbd> | Address bar |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Search (<kbd>Enter</kbd> searches subfolders too) |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> or <kbd>Alt</kbd>+<kbd>Space</kbd> | Quick search |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> or <kbd>F1</kbd> | Command palette |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | Find a visited folder, find a tab |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>6</kbd> | Details, grid, columns, cards, list, Photos |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>, <kbd>F6</kbd> | Dual pane, switch pane |
| <kbd>Shift</kbd>+<kbd>F5</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | Copy, move to the other pane |
| <kbd>Shift</kbd>+<kbd>F2</kbd> | Compare the two panes |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>D</kbd> | Duplicate |
| <kbd>Alt</kbd>+<kbd>P</kbd>, <kbd>Ctrl</kbd>+<kbd>B</kbd> | Preview pane, sidebar |
| <kbd>Space</kbd> | DirectLook |
| <kbd>F2</kbd> | Rename (bulk rename with several items selected) |
| <kbd>Ctrl</kbd>+<kbd>Z</kbd> / <kbd>Ctrl</kbd>+<kbd>Y</kbd> | Undo, redo |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | Show hidden items |

Every shortcut can be changed in Settings › Actions.

</details>

<details>
<summary><b>Project layout</b></summary>

| Path | What it holds |
|---|---|
| `crates/rf-app` | Main GUI (`rust-files`), previewer (`directlook`), Wayland overlays, conversion & disk usage views |
| `crates/rf-linux` | Native Linux backend: filesystem, Trash, `inotify` watcher, search index, `diskusage`, shell/MIME |
| `crates/rf-core` | Shared model: locations, history, entries, formats, organize rules |
| `crates/rf-platform` | Cross-platform trait definitions |
| `crates/rf-convert` | Pure-Rust image, audio, text, table, and PDF conversion core |
| `crates/rf-archive` | Archive browsing, extraction, creation, and editing (`zip`, `7z`, `tar.zst`, `iso`, ...) |
| `crates/rf-player`, `crates/rustdecoder` | DirectLook media playback and decoding |
| `crates/rf-jxl`, `crates/rf-nearby` | JPEG XL encoding and Ferry LAN transfer |
| `packaging/arch/` | Arch Linux `PKGBUILD`, desktop entry, and Omarchy install guide |
| `crates/rf-dialog`, `crates/rf-win`, `crates/rf-elevate`, `crates/rf-launcher`, `crates/rf-shellguard`, `vendor/velopack`, `tools/gpustress` | Retained for `Cargo.toml` / `Cargo.lock` workspace integrity |

</details>

<details>
<summary><b>Environment variables</b></summary>

| Variable | Effect |
|---|---|
| `RUSTYFILES_RENDERER` = `gpu`, `cpu` or `auto` | Force where the window is drawn |
| `RUSTYFILES_CONFIG_DIR` = folder | Store `settings.toml` and `directlook.toml` in another folder |
| `RUSTYFILES_MULTI_INSTANCE=1` | Allow several instances at once |
| `RUSTYFILES_FRAME_LOG=1` | Log frame times |
| `RUSTYFILES_LOOK_TRACE=1` | Log DirectLook timings to stderr |
| `RUSTYFILES_MUTE=1` | Play media in DirectLook without sound |

</details>

## Status

Active personal Omarchy / Arch Linux build maintained at `sahal9229/Oma_rust_files`. All Windows-only CI/release workflows, MSIX packaging, SignPath configs, and unused upstream docs have been removed from the repository.

## Thanks

Built on the work of upstream [rustyfiles](https://github.com/gelenmedya/rustyfiles) and inspired by [Files](https://github.com/files-community/Files), [GPUI](https://gpui.rs) / [Zed](https://github.com/zed-industries/zed), [Lucide](https://lucide.dev), `image`, `zip`, `sevenz-rust2`, `tar`, `notify`, and the Rust ecosystem. Fonts in `crates/rf-app/assets/fonts` include Bricolage Grotesque, Doto, and Cal Sans UI (SIL OFL 1.1).

## License

MIT — see [LICENSE](LICENSE).
