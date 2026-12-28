# RustyFiles (Omarchy / Arch Linux)

Fast Rust + Wayland (`gpui-kit`) file manager and `directlook` previewer tailored for Omarchy Linux (Arch + Hyprland).

> Based on upstream [rustyfiles](https://github.com/gelenmedya/rustyfiles) (MIT), stripped down and adapted for native Linux desktop workflows.

## Key Features

- **Native Linux / Wayland desktop integration (`rf-linux`):**
  - POSIX path handling, FreeDesktop Trash, `inotify` live watching (excluding `.cache` and browser cache churn), XDG MIME lookup, `wl-clipboard`, and `xdg-open` / desktop entry integration.
  - In-window floating overlays for context menus, Settings dropdowns, popups, and the Properties modal so Hyprland never tiles them as separate windows.
- **Native File Conversion (`rf-convert` + Linux tools):**
  - **Pictures:** PNG, JPEG, WebP, BMP, TIFF, GIF (animated preserved), QOI, ICO, AVIF, JXL, plus `magick`/`ffmpeg` fallbacks for HEIC/HEIF/RAW/SVG/EXR/PSD.
  - **Documents & PDFs:** Images → PDF, PDF → PNG/JPEG (`pdftoppm` / `gs`), TXT/MD/HTML → PDF (using system fonts), and Office formats via LibreOffice headless.
  - **Audio & Video:** MP3, M4A/AAC, FLAC, WAV, OGG, Opus, MP4, WebM, MKV, MOV, AVI, GIF, and single-frame extraction via `ffmpeg`/`ffprobe`, with pure-Rust WAV/FLAC fallback.
  - **Other format…:** Context-menu prompt to convert supported files to any available extension.
- **Disk Usage & Duplicate Finder (`rf-linux::diskusage`):**
  - Fast parallel scanner skipping symlinks and pseudo-filesystems (`/proc`, `/sys`, `/dev`, `/run`, ...) with hard-link deduplication for `Size on disk`.
  - **Usage** treemap with interactive category bar strip, **Categories** breakdown (`Videos`, `Images`, `Audio`, `Documents`, `Archives`, `Code`, `Apps`, `App Data & Caches`, `Other`), **Apps** (per-app data/caches + installed Arch `pacman` packages), **Files** (largest files), and SHA-256 **Duplicates**.

## Repository Layout

- `crates/rf-app` — Main GUI (`rustyfiles`) and previewer (`directlook`)
- `crates/rf-linux` — Linux backend (filesystem, trash, watcher, search index, disk usage, shell)
- `crates/rf-core` — Shared domain types, history, and organization logic
- `crates/rf-platform` — Platform abstraction traits
- `crates/rf-convert` — Pure-Rust image, audio, text, table, and PDF converters
- `crates/rf-archive` — Archive reading/writing (`zip`, `7z`, `tar.zst`, `iso`, ...)
- `crates/rf-player`, `crates/rustdecoder`, `crates/rf-jxl`, `crates/rf-nearby` — Media, JXL, and LAN transfer crates
- `crates/rf-dialog`, `crates/rf-win`, `crates/rf-elevate`, `crates/rf-launcher`, `crates/rf-shellguard`, `vendor/velopack`, `tools/gpustress` — Kept for `Cargo.toml` / `Cargo.lock` workspace integrity
- `packaging/arch/` — Arch Linux `PKGBUILD`, desktop entry, and install notes

## Build & Test

```bash
# Run Linux unit tests
cargo test -p rf-convert -p rf-linux -p rf-app --lib

# Build release binaries
cargo build --release -p rf-app --bin rustyfiles --bin directlook
```

## Install on Arch / Omarchy

See [packaging/arch/README.md](packaging/arch/README.md) for `makepkg -si`, Hyprland floating rules for `directlook`, and setting `rustyfiles` as the default file manager.

### Optional Runtime Dependencies

- `ffmpeg` / `ffprobe` — audio & video conversions (MP3, M4A, OGG, Opus, WebM, MKV, MOV, AVI, GIF, frame grabs)
- `imagemagick` (`magick`) — RAW, HEIC/HEIF, SVG, PSD, and EXR picture decoding/conversion
- `poppler` (`pdftoppm`) or `ghostscript` (`gs`) — PDF → image page rendering
- `libreoffice-fresh` / `libreoffice-still` (`soffice`) — Office document conversions

## License

MIT — see [LICENSE](LICENSE).
