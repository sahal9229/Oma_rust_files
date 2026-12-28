//! Platform Bridge Layer for `rf-app`.
//!
//! - On Windows: re-exports `rf_win::*` unchanged and wraps small Win32 OS primitives in [`host`].
//! - On Linux / Omarchy: routes filesystem, transfer, trash, undo, watcher, search index, and
//!   desktop shell operations to `rf-linux` (`LinuxPlatform` + `rf-platform` traits), provides
//!   Wayland-friendly UI/dark-mode defaults, typed Phase 3.3-3.4 adapters, and clean no-ops for
//!   Windows-only shell/COM/registry infrastructure.

#[cfg(windows)]
pub use rf_win::*;

pub mod host;

#[cfg(not(windows))]
#[path = "adapters.rs"]
mod adapters_mod;
#[cfg(not(windows))]
#[path = "convert_linux.rs"]
pub mod convert_linux;
#[cfg(not(windows))]
#[path = "fs.rs"]
mod fs_mod;
#[cfg(not(windows))]
#[path = "ops.rs"]
mod ops_mod;
#[cfg(not(windows))]
#[path = "shell.rs"]
mod shell_mod;
#[cfg(not(windows))]
#[path = "ui.rs"]
mod ui_mod;
#[cfg(not(windows))]
#[path = "win_only.rs"]
mod win_only_mod;
#[cfg(not(windows))]
pub mod win_shell_stubs;

#[cfg(not(windows))]
pub use self::{
    adapters_mod::{
        cert, clipboard, compat, ctxmenu, design, diskusage, dnd, docs, elf, embedded_thumb,
        folder_procs, ftp, git, git_program, internet_shortcut, look, media, network, organize,
        overlays, pe, pkgverbs, press_activate, preview_host, propcols, props, removal, rotate,
        security, sendto, share, shell_window, shellfolder, shortcut, signature, syncroots,
        thumb_disk, thumbs, vfiles, volume,
    },
    fs_mod::{
        drives, drives::{Drive, DriveKind}, duplicates, everything, foldersize, has_subfolder,
        indexer, list_dir, listing, nameindex, search, stat_entry, tree_watch, watch, wsearch,
    },
    ops_mod::{bench, fastcopy, fastdelete, fastrecycle, fileops, recycle, recycle_settings},
    shell_mod::{
        apppkg, apps, collate, complete, datefmt, editors, encoding, fileactions, fileinfo, hash,
        known, known::KnownFolder, known_folders, localized, openrules, runcmd, runfind, shell,
        wt_profiles,
    },
    ui_mod::{
        accent, app_icon, dialogs, explorer_age_ms, hotkey, inputlang, memory, menu_theme, osver,
        package, portable, process_age_ms, scrollbars, sound, sysparams, toast_post, toasts, tr,
        tray, trayhost, ui_watch, window,
    },
    convert_linux::{convert, convert_audio, convert_documents, convert_video},
    win_only_mod::{
        activate, appvolume, autoplay,
        default_fm, desktop, dialog_reg, dock, engine_guard, ethernet, explorer_catch, folder_custom,
        glass, handover, holders, jumplist, keys, libraries, lockers, neighbours, ownfolder,
        picker_uia, settingscat, shell_switch, shellhost, single_instance, snip, sta, statepipe,
        switcher, sysstatus, taskbar_autohide, taskbar_progress, tasklist, weather,
        weather_location, wide, winkey,
    },
};
