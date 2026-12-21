//! Running app enumeration, AUMID/UWP grouping, event hooks, launching,
//! Recycle Bin helpers and pinned-list persistence.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use windows::core::{w, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemAlloc, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_BINARY, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow, PROPERTYKEY};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHEmptyRecycleBinW, SHGetNameFromIDList, SHQueryRecycleBinW, ShellExecuteW, ShellLink,
    SHQUERYRBINFO, SIGDN_DESKTOPABSOLUTEPARSING, SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config;
use crate::sys::icons::{self, IconSource};

/// `{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5` = System.AppUserModel.ID
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};

const SETTINGS_AUMID: &str = "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";
const EXPLORER_AUMID: &str = "microsoft.windows.explorer";

#[derive(Clone, Debug)]
pub struct AppWindow {
    pub hwnd: HWND,
    pub title: String,
    pub is_minimized: bool,
    pub is_foreground: bool,
}

#[derive(Clone, Debug)]
pub struct AppGroup {
    pub key: String,
    pub display_name: String,
    pub aumid: Option<String>,
    pub exe_path: Option<String>,
    pub icon_source: IconSource,
    pub windows: Vec<AppWindow>,
    pub is_foreground: bool,
}

#[derive(Clone, Debug)]
pub enum LaunchTarget {
    AppsFolder(String),
    Exe(String),
    Shell(String),
}

#[derive(Clone, Debug)]
pub struct PinnedEntry {
    pub raw: String,
    pub key: String,
    pub display_name: String,
    pub aumid: Option<String>,
    pub exe_path: Option<String>,
    pub launch: LaunchTarget,
    pub icon_source: IconSource,
}

impl PinnedEntry {
    pub fn matches(&self, group: &AppGroup) -> bool {
        if self.key == group.key {
            return true;
        }
        if let (Some(a), Some(b)) = (&self.aumid, &group.aumid) {
            if a.eq_ignore_ascii_case(b) {
                return true;
            }
        }
        if let (Some(a), Some(b)) = (&self.exe_path, &group.exe_path) {
            if a.eq_ignore_ascii_case(b) {
                return true;
            }
        }
        // Explorer windows sometimes carry Microsoft.Windows.Explorer AUMID.
        if self.is_explorer() && group.is_explorer() {
            return true;
        }
        false
    }

    fn is_explorer(&self) -> bool {
        self.exe_path
            .as_deref()
            .map(|p| p.to_ascii_lowercase().ends_with("\\explorer.exe"))
            .unwrap_or(false)
            || self.aumid.as_deref().map(|a| a.eq_ignore_ascii_case(EXPLORER_AUMID)).unwrap_or(false)
    }
}

impl AppGroup {
    fn is_explorer(&self) -> bool {
        self.exe_path
            .as_deref()
            .map(|p| p.to_ascii_lowercase().ends_with("\\explorer.exe"))
            .unwrap_or(false)
            || self.aumid.as_deref().map(|a| a.eq_ignore_ascii_case(EXPLORER_AUMID)).unwrap_or(false)
    }

    /// Best config string to save when pinning this running app.
    pub fn pin_spec(&self) -> String {
        if let Some(a) = &self.aumid {
            if a.contains('!') {
                return a.clone();
            }
        }
        if let Some(e) = &self.exe_path {
            return e.clone();
        }
        self.aumid.clone().unwrap_or_else(|| self.key.clone())
    }

    pub fn launch_target(&self) -> LaunchTarget {
        if let Some(a) = &self.aumid {
            if a.contains('!') {
                return LaunchTarget::AppsFolder(a.clone());
            }
        }
        if let Some(e) = &self.exe_path {
            return LaunchTarget::Exe(e.clone());
        }
        if let Some(a) = &self.aumid {
            return LaunchTarget::AppsFolder(a.clone());
        }
        LaunchTarget::Shell(self.key.clone())
    }
}

/// Resolve a config.toml `dock.pinned` entry into canonical matching + icon + launch info.
pub fn resolve_pinned(raw: &str) -> PinnedEntry {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Special protocol: Windows Settings.
    if lower == "ms-settings:" || lower.starts_with("ms-settings:") {
        return PinnedEntry {
            raw: raw.to_string(),
            key: SETTINGS_AUMID.to_string(),
            display_name: "Settings".to_string(),
            aumid: Some(SETTINGS_AUMID.to_string()),
            exe_path: None,
            launch: LaunchTarget::Shell(trimmed.to_string()),
            icon_source: IconSource::Aumid { aumid: SETTINGS_AUMID.to_string(), fallback: None },
        };
    }

    // AUMID (e.g. Microsoft.WindowsTerminal_8wekyb3d8bbwe!App)
    if trimmed.contains('!') && !trimmed.contains('\\') && !trimmed.contains('/') {
        let fallback_name = trimmed
            .split('_')
            .next()
            .unwrap_or(trimmed)
            .split('.')
            .last()
            .unwrap_or(trimmed)
            .to_string();
        return PinnedEntry {
            raw: raw.to_string(),
            key: lower,
            display_name: fallback_name,
            aumid: Some(trimmed.to_string()),
            exe_path: None,
            launch: LaunchTarget::AppsFolder(trimmed.to_string()),
            icon_source: IconSource::Aumid { aumid: trimmed.to_string(), fallback: None },
        };
    }

    // .lnk shortcut
    if lower.ends_with(".lnk") {
        let target_exe = resolve_lnk_target(trimmed);
        let name = icons::file_stem(trimmed).unwrap_or_else(|| trimmed.to_string());
        let is_explorer_lnk = name.eq_ignore_ascii_case("File Explorer")
            || target_exe
                .as_deref()
                .map(|p| p.to_ascii_lowercase().ends_with("\\explorer.exe"))
                .unwrap_or(false);
        if is_explorer_lnk {
            let exp = search_path("explorer.exe").unwrap_or_else(|| "explorer.exe".to_string());
            return PinnedEntry {
                raw: raw.to_string(),
                key: exp.to_ascii_lowercase(),
                display_name: "File Explorer".to_string(),
                aumid: Some(EXPLORER_AUMID.to_string()),
                exe_path: Some(exp),
                launch: LaunchTarget::Shell(trimmed.to_string()),
                icon_source: IconSource::Parse(trimmed.to_string()),
            };
        }
        let key = target_exe.as_deref().unwrap_or(trimmed).to_ascii_lowercase();
        return PinnedEntry {
            raw: raw.to_string(),
            key,
            display_name: name,
            aumid: None,
            exe_path: target_exe,
            launch: LaunchTarget::Shell(trimmed.to_string()),
            icon_source: IconSource::Parse(trimmed.to_string()),
        };
    }

    // Executable (full path or bare name like "explorer.exe")
    let resolved = if Path::new(trimmed).is_absolute() {
        trimmed.to_string()
    } else {
        search_path(trimmed).unwrap_or_else(|| trimmed.to_string())
    };
    let name = if resolved.to_ascii_lowercase().ends_with("\\explorer.exe") {
        "File Explorer".to_string()
    } else {
        icons::file_stem(&resolved).unwrap_or_else(|| trimmed.to_string())
    };
    let aumid = if resolved.to_ascii_lowercase().ends_with("\\explorer.exe") {
        Some(EXPLORER_AUMID.to_string())
    } else {
        None
    };

    PinnedEntry {
        raw: raw.to_string(),
        key: resolved.to_ascii_lowercase(),
        display_name: name,
        aumid,
        exe_path: Some(resolved.clone()),
        launch: LaunchTarget::Exe(resolved.clone()),
        icon_source: IconSource::Parse(resolved),
    }
}

fn search_path(name: &str) -> Option<String> {
    unsafe {
        let mut buf = [0u16; 512];
        let n = SearchPathW(None, &HSTRING::from(name), None, Some(&mut buf), None);
        if n > 0 && (n as usize) < buf.len() {
            Some(String::from_utf16_lossy(&buf[..n as usize]))
        } else {
            None
        }
    }
}

fn resolve_lnk_target(lnk_path: &str) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = windows::core::Interface::cast(&link).ok()?;
        persist.Load(&HSTRING::from(lnk_path), STGM_READ).ok()?;
        let mut buf = [0u16; 512];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

// ---------------------------------------------------------------- window enumeration

struct EnumCtx {
    own_pid: u32,
    fg_hwnd: HWND,
    order: Vec<String>,
    groups: HashMap<String, AppGroup>,
}

/// Enumerate all user-visible top-level application windows, grouped by AUMID or exe path.
pub fn enumerate_apps() -> Vec<AppGroup> {
    let mut ctx = EnumCtx {
        own_pid: unsafe { GetCurrentProcessId() },
        fg_hwnd: unsafe { GetForegroundWindow() },
        order: Vec::new(),
        groups: HashMap::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_win_proc), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }
    ctx.order.into_iter().filter_map(|k| ctx.groups.remove(&k)).collect()
}

unsafe extern "system" fn enum_win_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    let ctx = &mut *(lp.0 as *mut EnumCtx);
    if !is_app_window(hwnd, ctx.own_pid) {
        return TRUE;
    }

    let title = window_title(hwnd);
    if title.is_empty() {
        return TRUE;
    }

    let class = window_class(hwnd);
    if matches!(
        class.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "RainmeterMeterWindow"
    ) {
        return TRUE;
    }

    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == ctx.own_pid {
        return TRUE;
    }

    // UWP ApplicationFrameWindow: resolve through its Windows.UI.Core.CoreWindow child.
    // On Windows 11, minimized or newly-uncloaked UWP apps (Settings, Windows Security,
    // Store, Photos, etc.) detach their CoreWindow child while keeping their title and
    // PKEY_APP_USER_MODEL_ID on the ApplicationFrameWindow itself — never drop those!
    let is_uwp_frame = class == "ApplicationFrameWindow";
    let mut aumid = window_aumid(hwnd);
    let mut exe_path: Option<String> = None;

    if is_uwp_frame {
        let child_pid = find_uwp_child_pid(hwnd, pid)
            .or_else(|| find_detached_uwp_pid(&title, aumid.as_deref()));
        if let Some(cpid) = child_pid {
            if aumid.is_none() {
                aumid = process_aumid(cpid);
            }
            exe_path = process_exe(cpid);
        } else if aumid.is_none() && !IsIconic(hwnd).as_bool() {
            // Truly empty/suspended ApplicationFrameHost frame with no child and no AUMID.
            return TRUE;
        }
    } else {
        if aumid.is_none() {
            aumid = process_aumid(pid);
        }
        exe_path = process_exe(pid);
    }

    // Determine canonical grouping key.
    let key = if let Some(ref a) = aumid {
        a.to_ascii_lowercase()
    } else if let Some(ref e) = exe_path {
        e.to_ascii_lowercase()
    } else {
        format!("hwnd:{}", hwnd.0 as usize)
    };

    let is_fg = hwnd == ctx.fg_hwnd;
    let is_min = IsIconic(hwnd).as_bool();

    let win = AppWindow { hwnd, title: title.clone(), is_minimized: is_min, is_foreground: is_fg };

    if let Some(g) = ctx.groups.get_mut(&key) {
        g.windows.push(win);
        if is_fg {
            g.is_foreground = true;
        }
    } else {
        let icon_source = match (&aumid, &exe_path) {
            (Some(a), fallback) if a.contains('!') => {
                IconSource::Aumid { aumid: a.clone(), fallback: fallback.clone() }
            }
            (_, Some(e)) => IconSource::Parse(e.clone()),
            (Some(a), None) => IconSource::Aumid { aumid: a.clone(), fallback: None },
            (None, None) => IconSource::Parse(String::new()),
        };

        let display_name = if is_uwp_frame {
            title.clone()
        } else if let Some(ref e) = exe_path {
            if e.to_ascii_lowercase().ends_with("\\explorer.exe") {
                "File Explorer".to_string()
            } else {
                icons::file_stem(e).unwrap_or_else(|| title.clone())
            }
        } else {
            title.clone()
        };

        ctx.order.push(key.clone());
        ctx.groups.insert(
            key.clone(),
            AppGroup {
                key,
                display_name,
                aumid,
                exe_path,
                icon_source,
                windows: vec![win],
                is_foreground: is_fg,
            },
        );
    }

    TRUE
}

unsafe fn is_app_window(hwnd: HWND, own_pid: u32) -> bool {
    if !IsWindowVisible(hwnd).as_bool() {
        return false;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == own_pid {
        return false;
    }
    let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
    if !ex.contains(WS_EX_APPWINDOW) {
        if ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE) {
            return false;
        }
        // Unowned unless explicitly flagged WS_EX_APPWINDOW (matches Windows taskbar rules).
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if !owner.is_invalid() {
                return false;
            }
        }
    }
    // Not cloaked (e.g. windows on other virtual desktops), EXCEPT minimized windows
    // (Windows 11 cloaks minimised UWP ApplicationFrameWindows while iconic).
    if !IsIconic(hwnd).as_bool() {
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }
    }
    true
}

struct ChildSearch {
    frame_pid: u32,
    found_pid: Option<u32>,
}

unsafe fn find_uwp_child_pid(frame: HWND, frame_pid: u32) -> Option<u32> {
    let mut s = ChildSearch { frame_pid, found_pid: None };
    let _ = EnumChildWindows(frame, Some(enum_child_uwp), LPARAM(&mut s as *mut ChildSearch as isize));
    s.found_pid
}

unsafe extern "system" fn enum_child_uwp(hwnd: HWND, lp: LPARAM) -> BOOL {
    let s = &mut *(lp.0 as *mut ChildSearch);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && pid != s.frame_pid {
        let class = window_class(hwnd);
        if class == "Windows.UI.Core.CoreWindow" {
            s.found_pid = Some(pid);
            return FALSE;
        }
        // Fallback if a UWP child window uses a custom class.
        if s.found_pid.is_none() {
            s.found_pid = Some(pid);
        }
    }
    TRUE
}

struct DetachedSearch<'a> {
    title: &'a str,
    aumid: Option<&'a str>,
    found_pid: Option<u32>,
}

/// When a UWP app (Settings, Windows Security, etc.) is minimized on Windows 11,
/// its `Windows.UI.Core.CoreWindow` is detached to top-level and cloaked while
/// its `ApplicationFrameWindow` remains iconic. Match by AUMID or exact title.
unsafe fn find_detached_uwp_pid(title: &str, aumid: Option<&str>) -> Option<u32> {
    let mut s = DetachedSearch { title, aumid, found_pid: None };
    let _ = EnumWindows(Some(enum_detached_core), LPARAM(&mut s as *mut DetachedSearch as isize));
    s.found_pid
}

unsafe extern "system" fn enum_detached_core(hwnd: HWND, lp: LPARAM) -> BOOL {
    let s = &mut *(lp.0 as *mut DetachedSearch);
    if window_class(hwnd) != "Windows.UI.Core.CoreWindow" {
        return TRUE;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return TRUE;
    }
    if let Some(target_aumid) = s.aumid {
        if let Some(pa) = process_aumid(pid) {
            if pa.eq_ignore_ascii_case(target_aumid) {
                s.found_pid = Some(pid);
                return FALSE;
            }
        }
    }
    if !s.title.is_empty() && window_title(hwnd) == s.title {
        s.found_pid = Some(pid);
        return FALSE;
    }
    TRUE
}

pub fn window_title(hwnd: HWND) -> String {
    unsafe {
        // InternalGetWindowText reads directly from kernel memory without sending
        // synchronous WM_GETTEXT, so a busy/hung/minimising app can NEVER freeze kaa!
        let mut buf = [0u16; 256];
        let n = InternalGetWindowText(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize]).trim().to_string()
    }
}

fn window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

unsafe fn window_aumid(hwnd: HWND) -> Option<String> {
    let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
    let pv = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
    let s = pv.to_string();
    if s.is_empty() { None } else { Some(s) }
}

unsafe fn process_aumid(pid: u32) -> Option<String> {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut len = 0u32;
    let err = GetApplicationUserModelId(h, &mut len, PWSTR::null());
    let out = if err == ERROR_INSUFFICIENT_BUFFER && len > 0 {
        let mut buf = vec![0u16; len as usize];
        if GetApplicationUserModelId(h, &mut len, PWSTR(buf.as_mut_ptr())) == ERROR_SUCCESS {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let s = String::from_utf16_lossy(&buf[..end]);
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        }
    } else {
        None
    };
    let _ = CloseHandle(h);
    out
}

unsafe fn process_exe(pid: u32) -> Option<String> {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
    let _ = CloseHandle(h);
    if ok && len > 0 {
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    } else {
        None
    }
}

// ---------------------------------------------------------------- window actions

pub fn is_window_minimized(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd).as_bool() }
}

pub fn is_window_foreground(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd }
}

/// Returns the current foreground user application window (ignoring kaa, taskbar, and Desktop).
pub fn foreground_app_hwnd() -> Option<HWND> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }
        let cls = window_class(hwnd);
        if cls.starts_with("kaa_")
            || matches!(
                cls.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "RainmeterMeterWindow"
            )
        {
            return None;
        }
        Some(hwnd)
    }
}

/// Returns `true` if a user application window is currently fullscreen covering the primary monitor
/// (e.g., YouTube/browser F11, Movie Night video player, borderless fullscreen games).
pub fn is_foreground_fullscreen() -> bool {
    unsafe {
        let Some(hwnd) = foreground_app_hwnd() else { return false };
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let mon = crate::monitor::primary();
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        let covers_screen = r.left <= mon.rect.left + 1
            && r.top <= mon.rect.top + 1
            && r.right >= mon.rect.right - 1
            && r.bottom >= mon.rect.bottom - 1;
        if !covers_screen {
            return false;
        }
        // Normal maximized windows stop at mon.work.top (y = 28) and keep WS_CAPTION;
        // true fullscreen windows cover y = 0..mon.bottom and/or drop WS_CAPTION.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
        !has_caption || !IsZoomed(hwnd).as_bool()
    }
}

/// Returns `true` if the current foreground window belongs to `kaa` itself.
pub fn is_foreground_kaa() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

pub fn toggle_maximize(hwnd: HWND) {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return;
        }
        let cmd = if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE };
        let _ = ShowWindowAsync(hwnd, cmd);
    }
}

pub fn activate_window(hwnd: HWND) {
    let raw = hwnd.0 as isize;
    // Run off the UI thread with async Win32 calls so a slow/minimising target app
    // can NEVER freeze kaa, and reliably bypass Windows' foreground lock from our
    // WS_EX_NOACTIVATE dock!
    let _ = std::thread::spawn(move || unsafe {
        let h = HWND(raw as *mut _);
        if !IsWindow(h).as_bool() {
            return;
        }
        // SwitchToThisWindow reliably un-minimises and brings Win32 + UWP apps to
        // front in a single transition (avoiding a double restore zoom with ShowWindowAsync).
        SwitchToThisWindow(h, true);
        let _ = SetForegroundWindow(h);
        let _ = BringWindowToTop(h);
    });
}

pub fn minimize_window(hwnd: HWND) {
    unsafe {
        // ShowWindowAsync returns immediately without blocking on target app's message loop!
        let _ = ShowWindowAsync(hwnd, SW_MINIMIZE);
    }
}

pub fn close_window(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn launch(target: &LaunchTarget) {
    let owned = target.clone();
    // Never run ShellExecuteW synchronously on kaa's UI thread — COM/DDE activation can stall for seconds!
    let _ = std::thread::spawn(move || unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        match owned {
            LaunchTarget::AppsFolder(aumid) => {
                let arg = HSTRING::from(format!("shell:AppsFolder\\{aumid}"));
                let _ = ShellExecuteW(None, w!("open"), w!("explorer.exe"), &arg, None, SW_SHOWNORMAL);
            }
            LaunchTarget::Exe(path) => {
                let p = HSTRING::from(path.as_str());
                let _ = ShellExecuteW(None, w!("open"), &p, None, None, SW_SHOWNORMAL);
            }
            LaunchTarget::Shell(target) => {
                let p = HSTRING::from(target.as_str());
                let _ = ShellExecuteW(None, w!("open"), &p, None, None, SW_SHOWNORMAL);
            }
        }
    });
}

pub fn show_in_explorer(path: &str) {
    let owned = path.to_string();
    let _ = std::thread::spawn(move || unsafe {
        let arg = HSTRING::from(format!("/select,\"{owned}\""));
        let _ = ShellExecuteW(None, w!("open"), w!("explorer.exe"), &arg, None, SW_SHOWNORMAL);
    });
}

// ---------------------------------------------------------------- recycle bin

pub fn recycle_bin_is_empty() -> bool {
    unsafe {
        let mut info = SHQUERYRBINFO {
            cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
            ..Default::default()
        };
        if SHQueryRecycleBinW(PCWSTR::null(), &mut info).is_ok() {
            info.i64NumItems == 0
        } else {
            true
        }
    }
}

pub fn open_recycle_bin() {
    let _ = std::thread::spawn(|| unsafe {
        let _ = ShellExecuteW(None, w!("open"), w!("shell:RecycleBinFolder"), None, None, SW_SHOWNORMAL);
    });
}

pub fn empty_recycle_bin(owner: HWND) {
    let raw = owner.0 as isize;
    let _ = std::thread::Builder::new().name("kaa-empty-bin".into()).spawn(move || unsafe {
        let _ = SHEmptyRecycleBinW(HWND(raw as *mut _), PCWSTR::null(), 0);
    });
}

// ---------------------------------------------------------------- Windows 11 taskbar pin importer

/// Import the user's real pinned Windows 11 taskbar items in exact order by
/// parsing `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband\Favorites`
/// (which holds both Win32 `.lnk` shortcuts and UWP/MSIX AUMIDs). Falls back
/// to scanning `User Pinned\TaskBar\*.lnk` if the registry blob is unavailable.
pub fn import_windows_taskbar_pins() -> Vec<String> {
    let mut out = import_from_taskband_registry();
    if out.is_empty() {
        out = import_from_taskbar_folder();
    }
    out
}

fn import_from_taskband_registry() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband"),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return out;
        }
        let mut kind = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        if RegQueryValueExW(hkey, w!("Favorites"), None, Some(&mut kind), None, Some(&mut len)).is_ok()
            && kind == REG_BINARY
            && len > 5
            && len < 262_144
        {
            let mut data = vec![0u8; len as usize];
            if RegQueryValueExW(
                hkey,
                w!("Favorites"),
                None,
                Some(&mut kind),
                Some(data.as_mut_ptr()),
                Some(&mut len),
            )
            .is_ok()
            {
                let mut i = 0usize;
                while i < data.len() {
                    let tag = data[i];
                    if tag == 0xFF {
                        break;
                    }
                    if tag != 0x00 || i + 5 > data.len() {
                        break;
                    }
                    let pidl_len = u32::from_le_bytes([data[i + 1], data[i + 2], data[i + 3], data[i + 4]]) as usize;
                    i += 5;
                    if pidl_len == 0 || i + pidl_len > data.len() {
                        break;
                    }
                    if let Some(spec) = parse_pidl_spec(&data[i..i + pidl_len]) {
                        if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&spec)) {
                            out.push(spec);
                        }
                    }
                    i += pidl_len;
                }
            }
        }
        let _ = RegCloseKey(hkey);
    }
    out
}

unsafe fn parse_pidl_spec(bytes: &[u8]) -> Option<String> {
    let mem = CoTaskMemAlloc(bytes.len() + 2) as *mut u8;
    if mem.is_null() {
        return None;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), mem, bytes.len());
    *mem.add(bytes.len()) = 0;
    *mem.add(bytes.len() + 1) = 0;

    let res = SHGetNameFromIDList(mem as *const ITEMIDLIST, SIGDN_DESKTOPABSOLUTEPARSING);
    CoTaskMemFree(Some(mem as *const _));

    let pwstr = res.ok()?;
    let s = pwstr.to_string().ok();
    CoTaskMemFree(Some(pwstr.0 as *const _));
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn import_from_taskbar_folder() -> Vec<String> {
    let mut out = Vec::new();
    let Some(appdata) = std::env::var_os("APPDATA") else { return out };
    let dir = Path::new(&appdata).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("lnk")).unwrap_or(false) {
            if let Some(s) = p.to_str() {
                out.push(s.to_string());
            }
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------- intelligent auto-hide overlap check

struct OverlapCtx {
    own_pid: u32,
    dock_rect: RECT,
    overlapped: bool,
}

/// Returns `true` if any visible, non-minimised user application window overlaps `dock_rect` (physical px).
pub fn any_window_overlaps_rect(dock_rect: RECT) -> bool {
    let mut ctx = OverlapCtx { own_pid: unsafe { GetCurrentProcessId() }, dock_rect, overlapped: false };
    unsafe {
        let _ = EnumWindows(Some(overlap_enum_proc), LPARAM(&mut ctx as *mut OverlapCtx as isize));
    }
    ctx.overlapped
}

unsafe extern "system" fn overlap_enum_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    let ctx = &mut *(lp.0 as *mut OverlapCtx);
    if !is_app_window(hwnd, ctx.own_pid) || IsIconic(hwnd).as_bool() {
        return TRUE;
    }
    let class = window_class(hwnd);
    if matches!(
        class.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "RainmeterMeterWindow"
    ) {
        return TRUE;
    }
    if window_title(hwnd).is_empty() {
        return TRUE;
    }
    let mut r = RECT::default();
    let got_dwm = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut r as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok();
    if !got_dwm && GetWindowRect(hwnd, &mut r).is_err() {
        return TRUE;
    }
    // Ignore tiny off-screen or zero-area windows.
    if r.right - r.left < 60 || r.bottom - r.top < 60 {
        return TRUE;
    }
    // Check overlap with the dock rectangle (inset by 2px to avoid 1px edge artifacts).
    let d = ctx.dock_rect;
    if r.right > d.left + 2 && r.left < d.right - 2 && r.bottom > d.top + 2 && r.top < d.bottom {
        ctx.overlapped = true;
        return FALSE;
    }
    TRUE
}

// ---------------------------------------------------------------- config persistence

pub fn save_pinned(pinned: &[String]) {
    let mut cfg = config::load();
    cfg.dock.pinned = pinned.to_vec();
    let dir = config::dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(text) = toml::to_string_pretty(&cfg) {
        let _ = std::fs::write(dir.join("config.toml"), text);
    }
}

// ---------------------------------------------------------------- WinEventHook + ShellHook

thread_local! {
    static HOOK_TARGET: RefCell<Option<(HWND, u32)>> = const { RefCell::new(None) };
}

pub struct WindowWatcher {
    hooks: Vec<HWINEVENTHOOK>,
    shell_hwnd: HWND,
    pub shell_msg: u32,
}

impl WindowWatcher {
    pub fn start(notify: HWND, notify_msg: u32) -> WindowWatcher {
        HOOK_TARGET.with(|t| *t.borrow_mut() = Some((notify, notify_msg)));
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
            // UWP apps (Settings, Windows Security, Store) reuse pre-warmed
            // ApplicationFrameWindows and signal open/close via CLOAKED/UNCLOAKED!
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ];
        let mut hooks = Vec::new();
        unsafe {
            for (min, max) in ranges {
                let h = SetWinEventHook(min, max, None, Some(win_event_proc), 0, 0, flags);
                if !h.is_invalid() {
                    hooks.push(h);
                }
            }
            let _ = RegisterShellHookWindow(notify);
        }
        let shell_msg = unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) };
        WindowWatcher { hooks, shell_hwnd: notify, shell_msg }
    }

    pub fn stop(&mut self) {
        unsafe {
            for h in self.hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
            if !self.shell_hwnd.is_invalid() {
                let _ = DeregisterShellHookWindow(self.shell_hwnd);
                self.shell_hwnd = HWND::default();
            }
        }
        HOOK_TARGET.with(|t| *t.borrow_mut() = None);
    }
}

impl Drop for WindowWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.is_invalid() {
        return;
    }
    // For object events, only care about top-level windows.
    if event >= EVENT_OBJECT_CREATE && (id_object != OBJID_WINDOW.0 || id_child != 0) {
        return;
    }
    // Skip child windows.
    if GetAncestor(hwnd, GA_ROOT) != hwnd {
        return;
    }
    HOOK_TARGET.with(|t| {
        if let Some((target, msg)) = *t.borrow() {
            let _ = PostMessageW(target, msg, WPARAM(event as usize), LPARAM(hwnd.0 as isize));
        }
    });
}
