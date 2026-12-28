//! Small cross-platform OS primitives that replace inline `windows::*`, `windows_registry::*`,
//! and `std::os::windows::*` calls across `rf-app`.

use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
pub type RawHwnd = windows::Win32::Foundation::HWND;
#[cfg(not(windows))]
pub type RawHwnd = isize;

pub fn hwnd(h: isize) -> RawHwnd {
    #[cfg(windows)]
    {
        windows::Win32::Foundation::HWND(h as *mut _)
    }
    #[cfg(not(windows))]
    {
        h
    }
}

#[cfg(windows)]
pub type OsRect = windows::Win32::Foundation::RECT;
#[cfg(not(windows))]
pub type OsRect = ScreenRect;

pub fn os_rect(left: i32, top: i32, right: i32, bottom: i32) -> OsRect {
    #[cfg(windows)]
    {
        windows::Win32::Foundation::RECT { left, top, right, bottom }
    }
    #[cfg(not(windows))]
    {
        ScreenRect { left, top, right, bottom }
    }
}

/// Rectangular screen region (pixels), ABI-compatible with Win32 `RECT`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[cfg(windows)]
impl From<ScreenRect> for windows::Win32::Foundation::RECT {
    fn from(r: ScreenRect) -> Self {
        Self { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }
}

#[cfg(windows)]
impl From<windows::Win32::Foundation::RECT> for ScreenRect {
    fn from(r: windows::Win32::Foundation::RECT) -> Self {
        Self { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }
}

/// Suppresses spawning a console window for child CLI helpers on Windows; no-op on Linux.
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
    cmd
}

pub fn raw_arg_compat(cmd: &mut Command, s: &std::ffi::OsStr) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(s);
    }
    #[cfg(not(windows))]
    {
        cmd.arg(s);
    }
}

/// Runs `cmd` in IDE/terminal fallback.
pub fn spawn_default_ide(dir: &Path) -> std::io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new("cmd")
            .args(["/c", "code", "."])
            .current_dir(dir)
            .creation_flags(0x0800_0000)
            .spawn()
    }
    #[cfg(not(windows))]
    {
        Command::new("code").arg(".").current_dir(dir).spawn()
    }
}

pub fn file_size(meta: &Metadata) -> u64 {
    meta.len()
}

fn to_unix_ms(t: std::io::Result<SystemTime>) -> i64 {
    t.ok()
        .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

pub fn modified_ms(meta: &Metadata) -> i64 {
    to_unix_ms(meta.modified())
}

pub fn created_ms(meta: &Metadata) -> i64 {
    to_unix_ms(meta.created())
}

pub fn file_attributes(path: &Path, meta: &Metadata) -> u32 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let _ = path;
        meta.file_attributes()
    }
    #[cfg(not(windows))]
    {
        let mut attrs = 0u32;
        if meta.is_dir() {
            attrs |= 0x10;
        }
        if meta.file_type().is_symlink() {
            attrs |= 0x400;
        }
        if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
            attrs |= 0x2;
        }
        if meta.permissions().readonly() {
            attrs |= 0x1;
        }
        attrs
    }
}

pub fn is_dir_reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

pub fn hide_file(path: &Path) -> std::io::Result<()> {
    std::fs::write(path, b"")?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        unsafe {
            let _ = windows::Win32::Storage::FileSystem::SetFileAttributesW(
                windows::core::PCWSTR(w.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN,
            );
        }
    }
    Ok(())
}

pub fn free_disk_space(path: &Path) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        unsafe {
            let _ = windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                windows::core::PCWSTR(w.as_ptr()),
                Some(&mut free),
                None,
                None,
            );
        }
        free
    }
    #[cfg(target_os = "linux")]
    {
        rf_linux::host::free_disk_space(path)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = path;
        0
    }
}

pub fn set_path_modified(path: &Path, time: SystemTime) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .access_mode(0x100)
            .custom_flags(0x0200_0000)
            .open(path)?
            .set_modified(time)
    }
    #[cfg(target_os = "linux")]
    {
        if !path.is_dir() {
            return std::fs::OpenOptions::new().write(true).open(path)?.set_modified(time);
        }
        rf_linux::host::set_dir_modified(path, time)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        std::fs::OpenOptions::new().write(true).open(path)?.set_modified(time)
    }
}

pub fn open_exclusive_for_test(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::OpenOptions::new().read(true).open(path)
    }
}

pub fn open_exclusive_write(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path)
    }
}

pub fn is_window_valid(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(windows::Win32::Foundation::HWND(hwnd as _))) }.as_bool()
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        true
    }
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        let mut pt = windows::Win32::Foundation::POINT::default();
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.ok()?;
        Some((pt.x, pt.y))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn shift_down() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
        unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn ctrl_down() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
        unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn shift_async_down() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
        unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn modifier_state() -> (bool, bool, bool, bool) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_LBUTTON, VK_RBUTTON, VK_SHIFT};
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let lbtn = unsafe { GetKeyState(VK_LBUTTON.0 as i32) < 0 };
        let rbtn = unsafe { GetKeyState(VK_RBUTTON.0 as i32) < 0 };
        (shift, ctrl, lbtn, rbtn)
    }
    #[cfg(not(windows))]
    {
        (false, false, false, false)
    }
}

pub fn async_modifiers_ctrl_shift() -> (bool, bool) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT};
        let ctrl = (unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000) != 0;
        let shift = (unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000) != 0;
        (ctrl, shift)
    }
    #[cfg(not(windows))]
    {
        (false, false)
    }
}

pub fn drop_modifiers_ctrl_shift_alt() -> (bool, bool, bool) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
        let ctrl = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 };
        let shift = unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 };
        let alt = unsafe { GetAsyncKeyState(VK_MENU.0 as i32) < 0 };
        (ctrl, shift, alt)
    }
    #[cfg(not(windows))]
    {
        (false, false, false)
    }
}

pub fn double_click_time_ms() -> u64 {
    #[cfg(windows)]
    {
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() as u64 }
    }
    #[cfg(not(windows))]
    {
        400
    }
}

pub fn mouse_hover_time_ms() -> u32 {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{SPI_GETMOUSEHOVERTIME, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
        let mut ms = 400u32;
        unsafe {
            let _ = SystemParametersInfoW(SPI_GETMOUSEHOVERTIME, 0, Some((&mut ms as *mut u32).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
        ms.max(50)
    }
    #[cfg(not(windows))]
    {
        400
    }
}

pub fn current_thread_id() -> u32 {
    #[cfg(windows)]
    {
        unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub fn release_capture() {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
    }
}

pub fn hwnd_rect(hwnd: isize) -> Option<ScreenRect> {
    #[cfg(windows)]
    {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(windows::Win32::Foundation::HWND(hwnd as *mut _), &mut r) }.ok()?;
        Some(r.into())
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

pub fn foreground_is_self() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
        pid == unsafe { windows::Win32::System::Threading::GetCurrentProcessId() }
    }
    #[cfg(not(windows))]
    {
        true
    }
}

pub fn window_owner_desc(hwnd: isize) -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowThreadProcessId};
        if hwnd == 0 {
            return "no window".into();
        }
        let h = HWND(hwnd as *mut _);
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        format!("{class} (pid {pid})")
    }
    #[cfg(not(windows))]
    {
        format!("wayland:{hwnd}")
    }
}

pub fn wait_pid_exit(pid: u32, timeout_ms: u32) {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        if let Ok(h) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            unsafe {
                WaitForSingleObject(h, timeout_ms);
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        rf_linux::host::wait_pid_exit(pid, timeout_ms);
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (pid, timeout_ms);
    }
}

pub fn lower_process_priority() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass};
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        }
    }
    #[cfg(target_os = "linux")]
    {
        rf_linux::host::lower_process_priority();
    }
}

pub fn system_cpu_times() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::GetSystemTimes;
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()? };
        let n = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        Some((n(idle), n(kernel) + n(user)))
    }
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/proc/stat").ok()?;
        let line = s.lines().next()?;
        let nums: Vec<u64> = line.split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
        if nums.len() >= 4 {
            let idle = nums[3];
            let total: u64 = nums.iter().sum();
            Some((idle, total))
        } else {
            None
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

pub fn process_facts_summary(_what: &str) -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetPriorityClass, GetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
        };
        unsafe {
            let me = GetCurrentProcess();
            let class = GetPriorityClass(me);
            let mut st = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: 0, StateMask: 0 };
            let ok = GetProcessInformation(
                me,
                ProcessPowerThrottling,
                &mut st as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
            .is_ok();
            Some(format!(
                "{_what}: process priority class 0x{class:x} (0x20 normal, 0x4000 below normal, 0x40 idle), power throttling control 0x{:x} state 0x{:x} (asked ok: {ok})",
                st.ControlMask, st.StateMask
            ))
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn user_locale_tag() -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
        let mut buf = [0u16; 85];
        let n = unsafe { LCIDToLocaleName(GetUserDefaultUILanguage() as u32, Some(&mut buf), 0) };
        (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
    }
    #[cfg(not(windows))]
    {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
            .map(|v| v.split('.').next().unwrap_or(&v).replace('_', "-"))
    }
}

pub fn split_cmdline_arguments(text: &str) -> anyhow::Result<Vec<OsString>> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::UI::Shell::CommandLineToArgvW;
        use windows::core::PCWSTR;
        anyhow::ensure!(!text.contains('\0'), "Invalid command arguments");
        let line = format!("program {text}");
        let wide: Vec<u16> = OsStr::new(&line).encode_wide().chain([0]).collect();
        let mut count = 0;
        unsafe {
            let argv = CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count);
            if argv.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let args = std::slice::from_raw_parts(argv, count as usize).iter().skip(1).map(|p| OsString::from_wide(p.as_wide())).collect();
            let _ = LocalFree(Some(HLOCAL(argv.cast())));
            Ok(args)
        }
    }
    #[cfg(not(windows))]
    {
        anyhow::ensure!(!text.contains('\0'), "Invalid command arguments");
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), c) if c == q => quote = None,
                (None, c) if c.is_whitespace() => {
                    if !cur.is_empty() {
                        out.push(OsString::from(std::mem::take(&mut cur)));
                    }
                }
                (_, '\\') => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                (_, c) => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(OsString::from(cur));
        }
        Ok(out)
    }
}

pub fn encode_wide_u16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn decode_wide_u16(units: &[u16]) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(units)
    }
    #[cfg(not(windows))]
    {
        OsString::from(String::from_utf16_lossy(units))
    }
}

pub fn encode_os_wide_u16(s: &std::ffi::OsStr) -> Vec<u16> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().collect()
    }
    #[cfg(not(windows))]
    {
        s.to_string_lossy().encode_utf16().collect()
    }
}

pub struct NamedLock {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    _file: Option<std::fs::File>,
}

impl NamedLock {
    pub fn acquire(path: &Path) -> Option<NamedLock> {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
            use windows::core::PCWSTR;
            let key = path.to_string_lossy().to_lowercase();
            let mut h: u32 = 0x811c_9dc5;
            for b in key.bytes() {
                h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
            }
            let name = rf_win::wide::wide(format!("Local\\rustyfiles-settings-{h:08x}"));
            let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.ok()?;
            let got = unsafe { WaitForSingleObject(handle, 3_000) };
            if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
                Some(NamedLock { handle })
            } else {
                log::warn!("settings: the save lock could not be had in 3 s; saving without it");
                let _ = unsafe { CloseHandle(handle) };
                None
            }
        }
        #[cfg(not(windows))]
        {
            let lock_path = path.with_extension("lock");
            if let Some(parent) = lock_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let file = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&lock_path).ok()?;
            // Wait up to 3 seconds for exclusive advisory lock across threads and processes.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                match file.try_lock() {
                    Ok(()) => return Some(NamedLock { _file: Some(file) }),
                    Err(std::fs::TryLockError::WouldBlock) => {
                        if std::time::Instant::now() >= deadline {
                            log::warn!("settings: the save lock could not be had in 3 s; saving without it");
                            return None;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(std::fs::TryLockError::Error(_)) => return None,
                }
            }
        }
    }
}

#[cfg(windows)]
impl Drop for NamedLock {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::ReleaseMutex;
        unsafe {
            let _ = ReleaseMutex(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}

pub fn wsl_distros() -> Vec<(String, PathBuf)> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        if let Ok(lxss) = windows_registry::CURRENT_USER.open(r"Software\Microsoft\Windows\CurrentVersion\Lxss")
            && let Ok(keys) = lxss.keys()
        {
            for k in keys {
                if let Ok(d) = lxss.open(&k)
                    && let Ok(name) = d.get_string("DistributionName")
                {
                    let path = PathBuf::from(format!(r"\\wsl.localhost\{name}"));
                    out.push((name, path));
                }
            }
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

pub fn quicklook_store_installed(_family: &str, _publisher: &str) -> bool {
    #[cfg(windows)]
    {
        let Ok(packages) = windows_registry::CURRENT_USER
            .open(r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages")
        else {
            return false;
        };
        packages.keys().is_ok_and(|mut keys| keys.any(|k| k.starts_with(_family) && k.ends_with(_publisher)))
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn register_browser_host_keys(keys: &[&str], host_name: &str, manifest_path: &Path) {
    #[cfg(windows)]
    {
        for key in keys {
            if let Ok(k) = windows_registry::CURRENT_USER.create(format!("{key}\\{host_name}")) {
                let _ = k.set_string("", manifest_path.to_string_lossy().as_ref());
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (keys, host_name, manifest_path);
}

pub fn unregister_browser_host_keys(keys: &[&str], host_name: &str) {
    #[cfg(windows)]
    {
        for key in keys {
            if let Ok(k) = windows_registry::CURRENT_USER.options().read().write().open(key) {
                let _ = k.remove_tree(host_name);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (keys, host_name);
}

pub fn registered_app_path(exe: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        [windows_registry::CURRENT_USER, windows_registry::LOCAL_MACHINE]
            .iter()
            .find_map(|root| root.open(&key).ok()?.get_string("").ok())
            .map(|p| PathBuf::from(p.trim().trim_matches('"')))
            .filter(|p| p.is_file())
    }
    #[cfg(not(windows))]
    {
        let bin = exe.strip_suffix(".exe").unwrap_or(exe);
        let path_var = std::env::var_os("PATH")?;
        std::env::split_paths(&path_var)
            .map(|d| d.join(bin))
            .find(|p| p.is_file())
    }
}

pub fn write_stdout_or_console(text: &str) {
    use std::io::Write;
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetStdHandle(which: u32) -> isize;
            fn AttachConsole(pid: u32) -> i32;
        }
        const STD_OUTPUT: u32 = -11i32 as u32;
        const PARENT: u32 = u32::MAX;
        let redirected = unsafe { GetStdHandle(STD_OUTPUT) };
        if redirected != 0 && redirected != -1 {
            let mut out = std::io::stdout();
            let _ = writeln!(out, "{text}");
            let _ = out.flush();
            return;
        }
        if unsafe { AttachConsole(PARENT) } != 0
            && let Ok(mut con) = std::fs::OpenOptions::new().write(true).open("CONOUT$")
        {
            let _ = writeln!(con, "{text}");
        }
    }
    #[cfg(not(windows))]
    {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{text}");
        let _ = out.flush();
    }
}
