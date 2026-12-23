//! Running app enumeration, AUMID/UWP grouping, event hooks, launching,
//! Recycle Bin helpers and pinned-list persistence.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::core::{w, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, STGM_READ,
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
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_Videos, IShellLinkW, SHEmptyRecycleBinW, SHGetKnownFolderPath,
    SHGetNameFromIDList, SHQueryRecycleBinW, ShellExecuteW, ShellLink, KNOWN_FOLDER_FLAG, SHQUERYRBINFO,
    SIGDN_DESKTOPABSOLUTEPARSING,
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

// ---------------------------------------------------------------- COM + known folders

/// Initialises COM (STA, no OLE1 DDE) for the current thread and balances it on drop.
/// Safe on threads that already have COM: a mismatched apartment is left alone.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn sta() -> ComGuard {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        ComGuard(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownFolder {
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Home,
}

impl KnownFolder {
    pub const ALL: [KnownFolder; 7] = [
        KnownFolder::Home,
        KnownFolder::Desktop,
        KnownFolder::Documents,
        KnownFolder::Downloads,
        KnownFolder::Pictures,
        KnownFolder::Music,
        KnownFolder::Videos,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KnownFolder::Desktop => "Desktop",
            KnownFolder::Documents => "Documents",
            KnownFolder::Downloads => "Downloads",
            KnownFolder::Pictures => "Pictures",
            KnownFolder::Music => "Music",
            KnownFolder::Videos => "Videos",
            KnownFolder::Home => "Home",
        }
    }
}

fn user_profile() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\"))
}

/// Real location of a user folder. Asks the shell (SHGetKnownFolderPath) so folders
/// redirected to OneDrive (`%USERPROFILE%\OneDrive\Desktop` etc.) resolve correctly.
pub fn known_folder(kind: KnownFolder) -> PathBuf {
    let id = match kind {
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::Downloads => &FOLDERID_Downloads,
        KnownFolder::Pictures => &FOLDERID_Pictures,
        KnownFolder::Music => &FOLDERID_Music,
        KnownFolder::Videos => &FOLDERID_Videos,
        KnownFolder::Home => &FOLDERID_Profile,
    };
    let from_shell = unsafe {
        match SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None) {
            Ok(pw) => {
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const _));
                s.filter(|v| !v.is_empty()).map(PathBuf::from)
            }
            Err(_) => None,
        }
    };
    if let Some(p) = from_shell {
        return p;
    }
    let home = user_profile();
    if kind == KnownFolder::Home {
        return home;
    }
    let od = home.join("OneDrive").join(kind.label());
    if matches!(kind, KnownFolder::Desktop | KnownFolder::Documents | KnownFolder::Pictures) && od.is_dir() {
        od
    } else {
        home.join(kind.label())
    }
}

/// True for File Explorer launch specs: `explorer`, `explorer.exe`, `...\explorer.exe`,
/// the `Microsoft.Windows.Explorer` AUMID and `File Explorer.lnk` shortcuts.
pub fn is_explorer_spec(spec: &str) -> bool {
    let l = spec.trim().trim_matches('"').to_ascii_lowercase();
    l == "explorer"
        || l == "explorer.exe"
        || l.ends_with("\\explorer.exe")
        || l.ends_with("/explorer.exe")
        || l == EXPLORER_AUMID
        || l == "shell:appsfolder\\microsoft.windows.explorer"
        || l.ends_with("\\file explorer.lnk")
        || l == "file explorer.lnk"
}

// ---------------------------------------------------------------- clipboard (no extra crate features)

type GlobalAllocFn = unsafe extern "system" fn(u32, usize) -> isize;
type GlobalLockFn = unsafe extern "system" fn(isize) -> *mut u8;
type GlobalUnlockFn = unsafe extern "system" fn(isize) -> i32;
type GlobalFreeFn = unsafe extern "system" fn(isize) -> isize;
type OpenClipFn = unsafe extern "system" fn(HWND) -> i32;
type EmptyClipFn = unsafe extern "system" fn() -> i32;
type SetClipFn = unsafe extern "system" fn(u32, isize) -> isize;
type GetClipFn = unsafe extern "system" fn(u32) -> isize;
type CloseClipFn = unsafe extern "system" fn() -> i32;
type IsClipFmtFn = unsafe extern "system" fn(u32) -> i32;
type RegClipFmtFn = unsafe extern "system" fn(PCWSTR) -> u32;

struct ClipApi {
    alloc: GlobalAllocFn,
    lock: GlobalLockFn,
    unlock: GlobalUnlockFn,
    free: GlobalFreeFn,
    open: OpenClipFn,
    empty: EmptyClipFn,
    set: SetClipFn,
    get: GetClipFn,
    close: CloseClipFn,
    available: IsClipFmtFn,
    register: RegClipFmtFn,
}

fn clip_api() -> Option<&'static ClipApi> {
    static API: std::sync::OnceLock<Option<ClipApi>> = std::sync::OnceLock::new();
    API.get_or_init(|| unsafe {
        use windows::core::s;
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let k32 = GetModuleHandleW(w!("kernel32.dll")).ok()?;
        let u32m = GetModuleHandleW(w!("user32.dll")).ok()?;
        Some(ClipApi {
            alloc: std::mem::transmute(GetProcAddress(k32, s!("GlobalAlloc"))?),
            lock: std::mem::transmute(GetProcAddress(k32, s!("GlobalLock"))?),
            unlock: std::mem::transmute(GetProcAddress(k32, s!("GlobalUnlock"))?),
            free: std::mem::transmute(GetProcAddress(k32, s!("GlobalFree"))?),
            open: std::mem::transmute(GetProcAddress(u32m, s!("OpenClipboard"))?),
            empty: std::mem::transmute(GetProcAddress(u32m, s!("EmptyClipboard"))?),
            set: std::mem::transmute(GetProcAddress(u32m, s!("SetClipboardData"))?),
            get: std::mem::transmute(GetProcAddress(u32m, s!("GetClipboardData"))?),
            close: std::mem::transmute(GetProcAddress(u32m, s!("CloseClipboard"))?),
            available: std::mem::transmute(GetProcAddress(u32m, s!("IsClipboardFormatAvailable"))?),
            register: std::mem::transmute(GetProcAddress(u32m, s!("RegisterClipboardFormatW"))?),
        })
    })
    .as_ref()
}

const CF_UNICODETEXT: u32 = 13;

/// Put text on the clipboard. `owner` should be one of our windows.
pub fn clipboard_set_text(owner: HWND, text: &str) -> bool {
    let Some(api) = clip_api() else { return false };
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if (api.open)(owner) == 0 {
            return false;
        }
        let _ = (api.empty)();
        let mut ok = false;
        let hmem = (api.alloc)(0x0002, bytes); // GMEM_MOVEABLE
        if hmem != 0 {
            let ptr = (api.lock)(hmem);
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr, bytes);
                let _ = (api.unlock)(hmem);
                ok = (api.set)(CF_UNICODETEXT, hmem) != 0;
            }
            if !ok {
                // Ownership only passes to the system when SetClipboardData succeeds.
                let _ = (api.free)(hmem);
            }
        }
        let _ = (api.close)();
        ok
    }
}

/// Read Unicode text from the clipboard.
pub fn clipboard_get_text(owner: HWND) -> Option<String> {
    let api = clip_api()?;
    unsafe {
        if (api.open)(owner) == 0 {
            return None;
        }
        let mut out = None;
        let h = (api.get)(CF_UNICODETEXT);
        if h != 0 {
            let ptr = (api.lock)(h) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while len < 1 << 20 && *ptr.add(len) != 0 {
                    len += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)));
                let _ = (api.unlock)(h);
            }
        }
        let _ = (api.close)();
        out
    }
}

const CF_HDROP: u32 = 15;
/// DROPFILES header: pFiles u32, pt POINT, fNC BOOL, fWide BOOL.
const DROPFILES_SIZE: usize = 20;

fn preferred_drop_effect_format(api: &ClipApi) -> u32 {
    unsafe { (api.register)(w!("Preferred DropEffect")) }
}

/// Put files on the clipboard the way File Explorer does (CF_HDROP + "Preferred DropEffect"),
/// so they can be pasted in Explorer, Finder or any app. `cut` marks them for a move.
pub fn clipboard_set_files(owner: HWND, paths: &[PathBuf], cut: bool) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let Some(api) = clip_api() else { return false };
    if paths.is_empty() {
        return false;
    }
    let mut wide: Vec<u16> = Vec::new();
    for p in paths {
        wide.extend(p.as_os_str().encode_wide());
        wide.push(0);
    }
    wide.push(0);
    let bytes = DROPFILES_SIZE + wide.len() * 2;
    unsafe {
        if (api.open)(owner) == 0 {
            return false;
        }
        let _ = (api.empty)();
        let mut ok = false;
        let hmem = (api.alloc)(0x0042, bytes); // GMEM_MOVEABLE | GMEM_ZEROINIT
        if hmem != 0 {
            let ptr = (api.lock)(hmem);
            if !ptr.is_null() {
                std::ptr::write_unaligned(ptr as *mut u32, DROPFILES_SIZE as u32);
                std::ptr::write_unaligned(ptr.add(16) as *mut u32, 1); // fWide
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr.add(DROPFILES_SIZE), wide.len() * 2);
                let _ = (api.unlock)(hmem);
                ok = (api.set)(CF_HDROP, hmem) != 0;
            }
            if !ok {
                let _ = (api.free)(hmem);
            }
        }
        if ok {
            let fmt = preferred_drop_effect_format(api);
            if fmt != 0 {
                let h2 = (api.alloc)(0x0042, 4);
                if h2 != 0 {
                    let p2 = (api.lock)(h2);
                    let mut set = false;
                    if !p2.is_null() {
                        // DROPEFFECT_MOVE, or COPY | LINK like Explorer.
                        std::ptr::write_unaligned(p2 as *mut u32, if cut { 2 } else { 5 });
                        let _ = (api.unlock)(h2);
                        set = (api.set)(fmt, h2) != 0;
                    }
                    if !set {
                        let _ = (api.free)(h2);
                    }
                }
            }
        }
        let _ = (api.close)();
        ok
    }
}

/// Files on the clipboard and whether they were cut (move) rather than copied.
pub fn clipboard_get_files(owner: HWND) -> Option<(Vec<PathBuf>, bool)> {
    let api = clip_api()?;
    unsafe {
        if (api.available)(CF_HDROP) == 0 || (api.open)(owner) == 0 {
            return None;
        }
        let mut files = Vec::new();
        let h = (api.get)(CF_HDROP);
        if h != 0 {
            let ptr = (api.lock)(h);
            if !ptr.is_null() {
                let off = std::ptr::read_unaligned(ptr as *const u32) as usize;
                let is_wide = std::ptr::read_unaligned(ptr.add(16) as *const u32) != 0;
                if is_wide && off >= DROPFILES_SIZE && off < 4096 {
                    let mut cur = ptr.add(off) as *const u16;
                    for _ in 0..100_000 {
                        let mut len = 0usize;
                        while len < 32_768 && std::ptr::read_unaligned(cur.add(len)) != 0 {
                            len += 1;
                        }
                        if len == 0 {
                            break;
                        }
                        let mut buf = vec![0u16; len];
                        std::ptr::copy_nonoverlapping(cur as *const u8, buf.as_mut_ptr() as *mut u8, len * 2);
                        files.push(PathBuf::from(String::from_utf16_lossy(&buf)));
                        cur = cur.add(len + 1);
                    }
                }
                let _ = (api.unlock)(h);
            }
        }
        let mut cut = false;
        let fmt = preferred_drop_effect_format(api);
        if fmt != 0 {
            let h2 = (api.get)(fmt);
            if h2 != 0 {
                let p2 = (api.lock)(h2);
                if !p2.is_null() {
                    let eff = std::ptr::read_unaligned(p2 as *const u32);
                    cut = eff & 2 != 0 && eff & 1 == 0;
                    let _ = (api.unlock)(h2);
                }
            }
        }
        let _ = (api.close)();
        (!files.is_empty()).then_some((files, cut))
    }
}

/// The clipboard holds files (cheap: no clipboard open).
pub fn clipboard_has_files() -> bool {
    clip_api().map(|api| unsafe { (api.available)(CF_HDROP) != 0 }).unwrap_or(false)
}

pub fn clipboard_clear(owner: HWND) {
    let Some(api) = clip_api() else { return };
    unsafe {
        if (api.open)(owner) != 0 {
            let _ = (api.empty)();
            let _ = (api.close)();
        }
    }
}

/// Invoke a shell verb ("properties", "openas", "eject", ...) on a worker thread.
/// The thread stays alive (pumping messages) while it owns windows, because some
/// verbs host their dialog on the calling thread and close when it exits.
pub fn shell_verb(owner: HWND, path: &str, verb: &str) {
    let raw = owner.0 as isize;
    let path = path.to_string();
    let verb = verb.to_string();
    let _ = std::thread::Builder::new().name("kaa-shell-verb".into()).spawn(move || unsafe {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
        let _com = ComGuard::sta();
        let wverb = HSTRING::from(verb.as_str());
        let wfile = HSTRING::from(path.as_str());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC,
            hwnd: HWND(raw as *mut _),
            lpVerb: PCWSTR(wverb.as_ptr()),
            lpFile: PCWSTR(wfile.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut info).is_err() {
            return;
        }
        unsafe extern "system" fn any_window(hwnd: HWND, lp: LPARAM) -> BOOL {
            if IsWindowVisible(hwnd).as_bool() {
                *(lp.0 as *mut bool) = true;
                return BOOL(0);
            }
            BOOL(1)
        }
        let tid = GetCurrentThreadId();
        let start = std::time::Instant::now();
        let mut msg = MSG::default();
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut has = false;
            let _ = EnumThreadWindows(tid, Some(any_window), LPARAM(&mut has as *mut bool as isize));
            let age = start.elapsed().as_secs();
            if (!has && age >= 3) || age > 6 * 3600 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    });
}

/// Open a folder in Windows File Explorer (the explicit escape hatch).
pub fn open_folder_in_explorer(path: &str) {
    let p = path.trim_end_matches('\\');
    let arg = if p.ends_with(':') { format!("{p}\\") } else { format!("\"{p}\"") };
    let _ = std::thread::spawn(move || unsafe {
        let _com = ComGuard::sta();
        let warg = HSTRING::from(arg);
        let _ = ShellExecuteW(None, w!("open"), w!("explorer.exe"), &warg, None, SW_SHOWNORMAL);
    });
}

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

impl LaunchTarget {
    /// True when launching this would open Windows File Explorer.
    pub fn is_explorer(&self) -> bool {
        match self {
            LaunchTarget::AppsFolder(id) => {
                let l = id.to_ascii_lowercase();
                l == EXPLORER_AUMID || l.ends_with("\\explorer.exe")
            }
            LaunchTarget::Exe(p) | LaunchTarget::Shell(p) => is_explorer_spec(p),
        }
    }

    /// True when launching this would open Windows Settings.
    pub fn is_windows_settings(&self) -> bool {
        match self {
            LaunchTarget::AppsFolder(id) => id.to_ascii_lowercase().contains("immersivecontrolpanel"),
            LaunchTarget::Shell(s) | LaunchTarget::Exe(s) => s.trim().to_ascii_lowercase().starts_with("ms-settings:"),
        }
    }
}

/// Shared check used by Spotlight, the dock and widgets.
pub fn is_explorer_launch(target: &LaunchTarget) -> bool {
    target.is_explorer()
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

    // File Explorer given as a bare name, AUMID or explorer.exe path.
    if lower == EXPLORER_AUMID || lower == "explorer" || lower == "explorer.exe" || lower.ends_with("\\explorer.exe") {
        let exp = if Path::new(trimmed).is_absolute() {
            trimmed.to_string()
        } else {
            search_path("explorer.exe").unwrap_or_else(|| r"C:\Windows\explorer.exe".to_string())
        };
        return PinnedEntry {
            raw: raw.to_string(),
            key: exp.to_ascii_lowercase(),
            display_name: "File Explorer".to_string(),
            aumid: Some(EXPLORER_AUMID.to_string()),
            exe_path: Some(exp.clone()),
            launch: LaunchTarget::Exe(exp.clone()),
            icon_source: IconSource::Parse(exp),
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

/// Target path of a `.lnk` shortcut (environment variables expanded), or `None`
/// for shortcuts without a file-system target. Works on any thread.
pub fn resolve_lnk_target(lnk_path: &str) -> Option<String> {
    let _com = ComGuard::sta();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = windows::core::Interface::cast(&link).ok()?;
        persist.Load(&HSTRING::from(lnk_path), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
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
        let _com = ComGuard::sta();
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
        let _com = ComGuard::sta();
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
        let _com = ComGuard::sta();
        let _ = ShellExecuteW(None, w!("open"), w!("shell:RecycleBinFolder"), None, None, SW_SHOWNORMAL);
    });
}

pub fn empty_recycle_bin(owner: HWND) {
    let raw = owner.0 as isize;
    let _ = std::thread::Builder::new().name("kaa-empty-bin".into()).spawn(move || unsafe {
        let _com = ComGuard::sta();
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
    if ctx.overlapped {
        return true;
    }
    // kaa's own Finder / System Settings windows count as app windows for auto-hide.
    let own = [crate::panels::finder::window_hwnd(), crate::panels::settings::window_hwnd()];
    for h in own.into_iter().flatten() {
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                continue;
            }
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_err() {
                continue;
            }
            let d = dock_rect;
            if r.right > d.left + 2 && r.left < d.right - 2 && r.bottom > d.top + 2 && r.top < d.bottom {
                return true;
            }
        }
    }
    false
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
    let list = pinned.to_vec();
    let _ = config::update(move |c| c.dock.pinned = list);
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
