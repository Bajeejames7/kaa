//! Friendly name of the foreground app ("Microsoft Edge", "File Explorer",
//! "Desktop"), resolved via version-info `FileDescription` with exe-stem fallback
//! and cached by PID. Ignores kaa's own windows and the Windows taskbar/shell.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, GA_ROOTOWNER,
    EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

const MAX_PID_CACHE: usize = 256;

struct State {
    last: Option<String>,
    pid_cache: HashMap<u32, String>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State { last: None, pid_cache: HashMap::new() }))
}

struct HookSlot {
    hook: isize,
    callback: Option<fn()>,
}

static HOOK: Mutex<HookSlot> = Mutex::new(HookSlot { hook: 0, callback: None });

/// Friendly name of the app that owns the foreground window.
pub fn app_name() -> Option<String> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return state().lock().ok().and_then(|s| s.last.clone());
    }

    // kaa's own Finder / System Settings windows are real apps from the user's point of view.
    if let Some(name) = kaa_app_name(hwnd) {
        let name = name.to_string();
        if let Ok(mut st) = state().lock() {
            st.last = Some(name.clone());
        }
        return Some(name);
    }

    let class = window_class(hwnd);
    if is_ignored_class(&class) {
        return state().lock().ok().and_then(|s| s.last.clone());
    }

    if is_desktop_class(&class) {
        let desktop = "Desktop".to_string();
        if let Ok(mut st) = state().lock() {
            st.last = Some(desktop.clone());
        }
        return Some(desktop);
    }

    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return state().lock().ok().and_then(|s| s.last.clone());
    }

    // UWP / Packaged apps are hosted inside ApplicationFrameHost.exe; resolve
    // the real app process from the child CoreWindow (or distinct-PID child).
    if class == "ApplicationFrameWindow" {
        if let Some(child_pid) = find_uwp_child_pid(hwnd, pid) {
            pid = child_pid;
        }
    }

    if let Ok(mut st) = state().lock() {
        if let Some(cached) = st.pid_cache.get(&pid).cloned() {
            st.last = Some(cached.clone());
            return Some(cached);
        }
    }

    let resolved = resolve_pid_name(pid);
    if let Ok(mut st) = state().lock() {
        if let Some(name) = resolved {
            if st.pid_cache.len() >= MAX_PID_CACHE {
                st.pid_cache.clear();
            }
            st.pid_cache.insert(pid, name.clone());
            st.last = Some(name.clone());
            return Some(name);
        }
        return st.last.clone();
    }

    None
}

/// Install a WinEvent hook so the bar can update instantly on focus change.
/// Calls `on_change` on the UI thread (out-of-context hooks execute on the
/// installing thread's message loop).
pub fn watch(on_change: fn()) {
    let Ok(mut slot) = HOOK.lock() else {
        return;
    };
    if slot.hook != 0 {
        unsafe {
            let _ = UnhookWinEvent(HWINEVENTHOOK(slot.hook as *mut c_void));
        }
        slot.hook = 0;
    }
    slot.callback = Some(on_change);
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    slot.hook = hook.0 as isize;
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let cb = HOOK.lock().ok().and_then(|s| s.callback);
    if let Some(f) = cb {
        f();
    }
}

/// "Finder" / "System Settings" when `hwnd` is (or is owned by) kaa's Finder or Settings window.
pub fn kaa_app_name(hwnd: HWND) -> Option<&'static str> {
    if hwnd.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOTOWNER) };
    let matches = |target: Option<HWND>| match target {
        Some(t) if !t.0.is_null() => t == hwnd || t == root,
        _ => false,
    };
    if matches(crate::panels::finder::window_hwnd()) {
        return Some("Finder");
    }
    if matches(crate::panels::settings::window_hwnd()) {
        return Some("System Settings");
    }
    None
}

fn is_ignored_class(class: &str) -> bool {
    class.starts_with("kaa_")
        || class == "Shell_TrayWnd"
        || class == "Shell_SecondaryTrayWnd"
        || class == "NotifyIconOverflowWindow"
}

fn is_desktop_class(class: &str) -> bool {
    class == "Progman" || class == "WorkerW"
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

struct UwpSearch {
    host_pid: u32,
    core_pid: Option<u32>,
    fallback_pid: Option<u32>,
}

fn find_uwp_child_pid(parent: HWND, host_pid: u32) -> Option<u32> {
    let mut search = UwpSearch { host_pid, core_pid: None, fallback_pid: None };
    unsafe {
        let _ = EnumChildWindows(
            parent,
            Some(enum_uwp_child),
            LPARAM(&mut search as *mut UwpSearch as isize),
        );
    }
    search.core_pid.or(search.fallback_pid)
}

unsafe extern "system" fn enum_uwp_child(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = &mut *(lparam.0 as *mut UwpSearch);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && pid != search.host_pid {
        let class = window_class(hwnd);
        if class == "Windows.UI.Core.CoreWindow" {
            search.core_pid = Some(pid);
            return BOOL(0); // stop enumeration
        }
        if search.fallback_pid.is_none() {
            search.fallback_pid = Some(pid);
        }
    }
    BOOL(1)
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn resolve_pid_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let _guard = OwnedHandle(handle);

    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()?;
    }
    let path_str = String::from_utf16_lossy(&buf[..len as usize]);
    let path = Path::new(&path_str);

    if let Some(file_name) = path.file_name().and_then(|s| s.to_str()) {
        if file_name.eq_ignore_ascii_case("explorer.exe") {
            return Some(clean_app_name("File Explorer"));
        }
    }

    if let Some(desc) = file_description(&path_str) {
        return Some(clean_app_name(&desc));
    }

    let stem = path.file_stem()?.to_str()?;
    Some(clean_app_name(&capitalize_first(stem)))
}

fn clean_app_name(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "windows terminal host" | "windowsterminal" | "windows terminal" => "Terminal".into(),
        "microsoft edge" => "Microsoft Edge".into(),
        "visual studio code" => "VS Code".into(),
        "windows explorer" | "file explorer" => "Finder".into(),
        "application frame host" => "App".into(),
        "whatsapp" | "whatsapp desktop" => "WhatsApp".into(),
        "winword" | "microsoft word" => "Word".into(),
        "nearby_share" | "quick share" => "Quick Share".into(),
        _ => trimmed.to_string(),
    }
}

fn file_description(exe_path: &str) -> Option<String> {
    let path_h = HSTRING::from(exe_path);
    let size = unsafe { GetFileVersionInfoSizeW(&path_h, None) };
    if size == 0 {
        return None;
    }

    // u32 storage keeps the block 4-byte aligned, as VerQueryValueW results assume.
    let mut data = vec![0u32; (size as usize).div_ceil(4)];
    unsafe {
        GetFileVersionInfoW(&path_h, 0, size, data.as_mut_ptr().cast()).ok()?;
    }
    let base = data.as_ptr() as usize;
    let end = base + size as usize;
    // A returned pointer must lie inside our buffer, be u16-aligned, and hold `bytes` bytes.
    let in_bounds = |ptr: *mut c_void, bytes: usize| -> bool {
        let p = ptr as usize;
        !ptr.is_null() && p % 2 == 0 && p >= base && p.checked_add(bytes).map_or(false, |e| e <= end)
    };

    // Read translation table (\VarFileInfo\Translation): array of (lang_id, codepage) u16 pairs.
    let mut trans_ptr: *mut c_void = std::ptr::null_mut();
    let mut trans_bytes: u32 = 0;
    let mut pairs: Vec<(u16, u16)> = Vec::new();
    unsafe {
        if VerQueryValueW(
            data.as_ptr().cast(),
            w!("\\VarFileInfo\\Translation"),
            &mut trans_ptr,
            &mut trans_bytes,
        )
        .as_bool()
            && trans_bytes >= 4
            && in_bounds(trans_ptr, (trans_bytes as usize / 4) * 4)
        {
            let count = (trans_bytes as usize) / 4;
            let words = std::slice::from_raw_parts(trans_ptr as *const u16, count * 2);
            for chunk in words.chunks_exact(2) {
                pairs.push((chunk[0], chunk[1]));
            }
        }
    }

    // Add standard US-English fallbacks in case the translation table is missing or empty.
    for fallback in [(0x0409u16, 0x04B0u16), (0x0409u16, 0x04E4u16), (0x0000u16, 0x04B0u16)] {
        if !pairs.contains(&fallback) {
            pairs.push(fallback);
        }
    }

    for (lang, cp) in pairs {
        let subblock = HSTRING::from(format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"));
        let mut val_ptr: *mut c_void = std::ptr::null_mut();
        let mut val_len: u32 = 0;
        let ok = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                PCWSTR(subblock.as_ptr()),
                &mut val_ptr,
                &mut val_len,
            )
            .as_bool()
        };
        if ok && val_len > 0 && in_bounds(val_ptr, val_len as usize * 2) {
            let slice = unsafe { std::slice::from_raw_parts(val_ptr as *const u16, val_len as usize) };
            let trimmed_len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..trimmed_len]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }

    None
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn foreground_app_name_and_cache() {
        let first = app_name();
        let t0 = Instant::now();
        let second = app_name();
        let elapsed = t0.elapsed();
        println!("foreground={first:?}, cached={second:?} ({elapsed:?})");
        assert_eq!(capitalize_first("spotify"), "Spotify");
        assert!(is_ignored_class("kaa_bar"));
        assert!(is_ignored_class("Shell_TrayWnd"));
        assert!(is_desktop_class("Progman"));
        assert!(is_desktop_class("WorkerW"));
    }
}
