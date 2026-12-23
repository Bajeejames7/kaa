//! Native background / system tray app enumeration and actions.
//!
//! Reads `HKCU\Control Panel\NotifyIconSettings` and cross-references against
//! currently running processes so the macOS Liquid Glass tray popover shows
//! live tray apps (OneDrive, Windows Security, Windhawk, WhatsApp, Kiungo...)
//! without EVER unhiding or triggering the legacy Windows taskbar.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
    WPARAM,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_EXPAND_SZ,
    REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};

use crate::sys::apps::{self, LaunchTarget};
use crate::sys::icons::{self, IconSource};
use crate::sys::power;

#[derive(Clone, Debug)]
pub struct TrayApp {
    pub key: String,
    pub name: String,
    pub subtitle: String,
    pub exe_path: String,
    pub aumid: Option<String>,
    pub pids: Vec<u32>,
    pub icon_source: IconSource,
}

struct ProcInfo {
    exe_path: String,
    aumid: Option<String>,
    pids: Vec<u32>,
}

/// Enumerate currently running apps that have registered a Windows system tray icon.
pub fn list_running_tray_apps() -> Vec<TrayApp> {
    let running = running_processes_by_exe();
    if running.is_empty() {
        return Vec::new();
    }

    // Secondary lookup by WindowsApps package prefix (e.g. `5319275a.whatsappdesktop_`)
    // so Store apps whose version changed since their NotifyIconSettings entry still match.
    let mut by_pkg_prefix: HashMap<String, String> = HashMap::new();
    for lower_path in running.keys() {
        if let Some(prefix) = windowsapps_pkg_prefix(lower_path) {
            by_pkg_prefix.insert(prefix, lower_path.clone());
        }
    }

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut out: Vec<TrayApp> = Vec::new();

    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Control Panel\NotifyIconSettings"),
            0,
            KEY_READ,
            &mut root,
        )
        .is_err()
        {
            return out;
        }

        let mut idx = 0u32;
        let mut name_buf = [0u16; 256];
        loop {
            let mut name_len = name_buf.len() as u32;
            let res = RegEnumKeyExW(
                root,
                idx,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            );
            idx += 1;
            if res == ERROR_NO_MORE_ITEMS {
                break;
            }
            if res != ERROR_SUCCESS {
                continue;
            }

            let mut sub = HKEY::default();
            if RegOpenKeyExW(root, windows::core::PCWSTR(name_buf.as_ptr()), 0, KEY_READ, &mut sub).is_err() {
                continue;
            }
            let raw_exe = reg_read_string(sub, w!("ExecutablePath"));
            let raw_tip = reg_read_string(sub, w!("InitialTooltip"));
            let _ = RegCloseKey(sub);

            let Some(raw_exe) = raw_exe else { continue };
            let expanded = expand_known_folder_path(&raw_exe);
            let lower = expanded.to_ascii_lowercase();

            // Find matching live running process (exact path first, then WindowsApps package prefix).
            let matched_lower = if running.contains_key(&lower) {
                Some(lower)
            } else {
                windowsapps_pkg_prefix(&lower).and_then(|pfx| by_pkg_prefix.get(&pfx).cloned())
            };

            let Some(live_key) = matched_lower else { continue };
            if is_ignored_tray_exe(&live_key) {
                continue;
            }
            if !seen_keys.insert(live_key.clone()) {
                continue;
            }

            let Some(proc_info) = running.get(&live_key) else { continue };
            let stem = Path::new(&proc_info.exe_path)
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();

            let (name, subtitle) = friendly_label(&stem, &proc_info.exe_path, raw_tip.as_deref());
            let icon_source = match &proc_info.aumid {
                Some(a) if a.contains('!') => {
                    IconSource::Aumid { aumid: a.clone(), fallback: Some(proc_info.exe_path.clone()) }
                }
                _ => IconSource::Parse(proc_info.exe_path.clone()),
            };

            out.push(TrayApp {
                key: live_key,
                name,
                subtitle,
                exe_path: proc_info.exe_path.clone(),
                aumid: proc_info.aumid.clone(),
                pids: proc_info.pids.clone(),
                icon_source,
            });
        }

        let _ = RegCloseKey(root);
    }

    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out
}

/// Bring an existing window of this tray app to front, or open its main UI cleanly.
pub fn open_tray_app(app: &TrayApp) {
    let lower_exe = app.exe_path.to_ascii_lowercase();

    // 1. Check if the app already has an open/minimized window (even SecurityHealthSystray -> SecHealthUI).
    let running = apps::enumerate_apps();
    for grp in &running {
        let aumid_match = app
            .aumid
            .as_deref()
            .zip(grp.aumid.as_deref())
            .map(|(a, b)| a.eq_ignore_ascii_case(b))
            .unwrap_or(false);
        let exe_match = grp
            .exe_path
            .as_deref()
            .map(|p| p.eq_ignore_ascii_case(&app.exe_path))
            .unwrap_or(false);
        let defender_match = lower_exe.ends_with("\\securityhealthsystray.exe")
            && grp
                .aumid
                .as_deref()
                .map(|a| a.to_ascii_lowercase().contains("sechealthui"))
                .unwrap_or(false);
        if (aumid_match || exe_match || defender_match) && !grp.windows.is_empty() {
            apps::activate_window(grp.windows[0].hwnd);
            return;
        }
    }

    // 2. Otherwise launch/activate its main UI.
    if lower_exe.ends_with("\\securityhealthsystray.exe") {
        power::open("windowsdefender:");
    } else if let Some(a) = &app.aumid {
        if a.contains('!') {
            apps::launch(&LaunchTarget::AppsFolder(a.clone()));
            return;
        }
        apps::launch(&LaunchTarget::Exe(app.exe_path.clone()));
    } else {
        apps::launch(&LaunchTarget::Exe(app.exe_path.clone()));
    }
}

/// How long a tray app gets to exit after WM_CLOSE before it is terminated.
const QUIT_GRACE_MS: u32 = 1500;

/// Close/quit a background tray app cleanly: WM_CLOSE to its windows (visible and
/// hidden), wait up to 1.5 s, and only then terminate processes that are still
/// running *and* still the same executable (PIDs can be reused).
pub fn quit_tray_app(app: &TrayApp) {
    let running = apps::enumerate_apps();
    for grp in &running {
        let matches = app
            .aumid
            .as_deref()
            .zip(grp.aumid.as_deref())
            .map(|(a, b)| a.eq_ignore_ascii_case(b))
            .unwrap_or(false)
            || grp
                .exe_path
                .as_deref()
                .map(|p| p.eq_ignore_ascii_case(&app.exe_path))
                .unwrap_or(false);
        if matches {
            for w in &grp.windows {
                apps::close_window(w.hwnd);
            }
        }
    }

    let pids = app.pids.clone();
    let exe = app.exe_path.clone();
    let _ = std::thread::Builder::new().name("kaa-tray-quit".into()).spawn(move || unsafe {
        // Tray apps usually own only hidden windows; ask those to close too.
        post_close_to_pid_windows(&pids);
        for pid in pids {
            let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            else {
                continue;
            };
            if !process_image_is(h, &exe) {
                let _ = CloseHandle(h);
                continue;
            }
            if WaitForSingleObject(h, QUIT_GRACE_MS) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(h, 0);
            }
            let _ = CloseHandle(h);
        }
    });
}

/// True when the process behind `h` still runs `exe` (case-insensitive full path).
unsafe fn process_image_is(h: HANDLE, exe: &str) -> bool {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    if QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len).is_err() || len == 0 {
        return false;
    }
    String::from_utf16_lossy(&buf[..len as usize]).eq_ignore_ascii_case(exe)
}

unsafe fn post_close_to_pid_windows(pids: &[u32]) {
    struct Ctx<'a> {
        pids: &'a [u32],
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let ctx = &*(lp.0 as *const Ctx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 && ctx.pids.contains(&pid) {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        BOOL(1)
    }
    let ctx = Ctx { pids };
    let _ = EnumWindows(Some(cb), LPARAM(&ctx as *const Ctx as isize));
}

// ---------------------------------------------------------------- helpers

fn is_ignored_tray_exe(lower_path: &str) -> bool {
    let stem = Path::new(lower_path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        stem.as_str(),
        "explorer"
            | "kaa"
            | "sihost"
            | "runtimebroker"
            | "shellexperiencehost"
            | "officeclicktorun"
            | "searchhost"
            | "startmenuexperiencehost"
    )
}

fn friendly_label(stem: &str, exe_path: &str, raw_tip: Option<&str>) -> (String, String) {
    match stem {
        "securityhealthsystray" => ("Windows Security".into(), "Device protection active".into()),
        "onedrive" => ("OneDrive".into(), "Cloud sync running".into()),
        "windhawk" => ("Windhawk".into(), "Windows customization".into()),
        "whatsapp.root" | "whatsapp" => ("WhatsApp".into(), "Background messaging".into()),
        "kiungo" | "kiungo-agent" => ("Kiungo".into(), "Remote access ready".into()),
        "sunshine" => ("Sunshine".into(), "Game streaming host".into()),
        "rainmeter" => ("Rainmeter".into(), "Desktop widgets".into()),
        _ => {
            let clean_tip = raw_tip
                .map(|t| {
                    t.chars()
                        .filter(|c| !matches!(*c, '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}'))
                        .collect::<String>()
                })
                .map(|s| s.lines().next().unwrap_or("").trim().to_string())
                .filter(|s| !s.is_empty() && s.chars().count() <= 40);

            let name = icons::file_description(exe_path)
                .or_else(|| clean_tip.clone())
                .or_else(|| icons::file_stem(exe_path))
                .unwrap_or_else(|| stem.to_string());
            let sub = clean_tip
                .filter(|t| !t.eq_ignore_ascii_case(&name))
                .unwrap_or_else(|| "Running in background".into());
            (name, sub)
        }
    }
}

fn windowsapps_pkg_prefix(lower_path: &str) -> Option<String> {
    let idx = lower_path.find("\\windowsapps\\")?;
    let rest = &lower_path[idx + "\\windowsapps\\".len()..];
    let folder = rest.split('\\').next()?;
    let pkg_name = folder.split('_').next()?;
    if pkg_name.is_empty() {
        None
    } else {
        Some(pkg_name.to_string())
    }
}

fn expand_known_folder_path(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('{') {
        if let Some(end) = rest.find('}') {
            let guid = rest[..end].to_ascii_uppercase();
            let tail = &rest[end + 1..];
            let base = match guid.as_str() {
                "6D809377-6AF0-444B-8957-A3773F02200E" | "905E63B6-C1BF-494E-B29C-65B732D3D21A" => {
                    std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into())
                }
                "7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E" => {
                    std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into())
                }
                "1AC14E77-02E7-4E5D-B744-2EB1AE5198B7" => {
                    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
                    format!(r"{win}\System32")
                }
                "D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27" => {
                    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
                    format!(r"{win}\SysWOW64")
                }
                "F38BF404-1D43-42F2-9305-67DE0B28FC23" => {
                    std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
                }
                "F1B32785-6FBA-4FCF-9D55-7B8E7F157091" => {
                    std::env::var("LOCALAPPDATA").unwrap_or_default()
                }
                "3EB685DB-65F9-4CF6-A03A-E3EF65729F3D" => {
                    std::env::var("APPDATA").unwrap_or_default()
                }
                "5E6C858F-0E22-4760-9AFE-EA3317B67173" => {
                    std::env::var("USERPROFILE").unwrap_or_default()
                }
                _ => String::new(),
            };
            if !base.is_empty() {
                return format!("{base}{tail}");
            }
        }
    }
    s.to_string()
}

unsafe fn reg_read_string(hkey: HKEY, name: windows::core::PCWSTR) -> Option<String> {
    let mut kind = REG_VALUE_TYPE(0);
    let mut bytes = 0u32;
    if RegQueryValueExW(hkey, name, None, Some(&mut kind), None, Some(&mut bytes)).is_err()
        || (kind != REG_SZ && kind != REG_EXPAND_SZ)
        || bytes < 2
        || bytes > 8192
    {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize + 1) / 2];
    if RegQueryValueExW(hkey, name, None, Some(&mut kind), Some(buf.as_mut_ptr() as *mut u8), Some(&mut bytes)).is_err()
    {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let mut s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    if kind == REG_EXPAND_SZ {
        s = expand_env_vars(&s);
    }
    if s.is_empty() { None } else { Some(s) }
}

/// Expand `%VAR%` references (REG_EXPAND_SZ). Unknown variables are left as-is.
fn expand_env_vars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn running_processes_by_exe() -> HashMap<String, ProcInfo> {
    let mut map: HashMap<String, ProcInfo> = HashMap::new();
    let own_pid = unsafe { GetCurrentProcessId() };
    // EnumProcesses cannot report the needed size: grow until the result no longer fills the buffer.
    let mut pids = vec![0u32; 1024];
    let mut count;
    loop {
        let mut returned = 0u32;
        let ok = unsafe {
            EnumProcesses(pids.as_mut_ptr(), (pids.len() * std::mem::size_of::<u32>()) as u32, &mut returned).is_ok()
        };
        if !ok {
            return map;
        }
        count = (returned as usize / std::mem::size_of::<u32>()).min(pids.len());
        if count < pids.len() || pids.len() >= 65_536 {
            break;
        }
        pids = vec![0u32; pids.len() * 2];
    }
    for &pid in &pids[..count] {
        if pid == 0 || pid == own_pid {
            continue;
        }
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { continue };
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let got = QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let aumid = if got && len > 0 { read_proc_aumid(h) } else { None };
            let _ = CloseHandle(h);

            if !got || len == 0 {
                continue;
            }
            let exe = String::from_utf16_lossy(&buf[..len as usize]);
            let lower = exe.to_ascii_lowercase();
            let entry = map.entry(lower).or_insert_with(|| ProcInfo {
                exe_path: exe,
                aumid: None,
                pids: Vec::new(),
            });
            entry.pids.push(pid);
            if entry.aumid.is_none() && aumid.is_some() {
                entry.aumid = aumid;
            }
        }
    }
    map
}

unsafe fn read_proc_aumid(h: windows::Win32::Foundation::HANDLE) -> Option<String> {
    let mut len = 0u32;
    let err = GetApplicationUserModelId(h, &mut len, PWSTR::null());
    if err == ERROR_INSUFFICIENT_BUFFER && len > 0 {
        let mut buf = vec![0u16; len as usize];
        if GetApplicationUserModelId(h, &mut len, PWSTR(buf.as_mut_ptr())) == ERROR_SUCCESS {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let s = String::from_utf16_lossy(&buf[..end]);
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}
