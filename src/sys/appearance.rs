//! Windows 11 Appearance, Dark/Light Mode, Night Shift (Night Light),
//! Wallpaper switching, and Launch-at-Login helpers.
//!
//! Pure Win32 Registry + `SendMessageTimeoutW` + `SystemParametersInfoW`
//! (zero new crate features, zero UI-thread stalls).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, Interface, HSTRING};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, LPARAM, WPARAM};
use windows::Win32::Security::{
    GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenUser,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegGetValueW, RegOpenKeyExW, RegQueryValueExW, RegSetKeyValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_DWORD, REG_SZ, REG_VALUE_TYPE,
    RRF_RT_REG_DWORD,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, SystemParametersInfoW, HWND_BROADCAST, SMTO_ABORTIFHUNG, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
    SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER, WM_SETTINGCHANGE,
};

use crate::config;

const PERSONALIZE_KEY: windows::core::PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");

const NIGHT_LIGHT_STATE_KEY: windows::core::PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate");

// ---------------------------------------------------------------- Dark / Light Mode

/// Returns `true` when Windows 11 is in Dark Mode (`AppsUseLightTheme == 0`).
pub fn is_windows_dark() -> bool {
    let apps_light = reg_get_dword(PERSONALIZE_KEY, w!("AppsUseLightTheme"));
    let sys_light = reg_get_dword(PERSONALIZE_KEY, w!("SystemUsesLightTheme"));
    match (apps_light, sys_light) {
        (Some(a), _) => a == 0,
        (None, Some(s)) => s == 0,
        (None, None) => true,
    }
}

/// Switch Windows 11 Dark / Light mode for both Apps and System Shell, then
/// broadcast `WM_SETTINGCHANGE("ImmersiveColorSet")` off the UI thread so
/// Explorer, Edge, Settings, Terminal, and all apps update immediately.
pub fn set_windows_dark(dark: bool) {
    let val: u32 = if dark { 0 } else { 1 };
    unsafe {
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PERSONALIZE_KEY,
            w!("AppsUseLightTheme"),
            REG_DWORD.0,
            Some(&val as *const u32 as *const _),
            4,
        );
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PERSONALIZE_KEY,
            w!("SystemUsesLightTheme"),
            REG_DWORD.0,
            Some(&val as *const u32 as *const _),
            4,
        );
    }
    std::thread::spawn(|| unsafe {
        let param: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
        let mut _res = 0usize;
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(param.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1500,
            Some(&mut _res),
        );
    });
}

fn reg_get_dword(subkey: windows::core::PCWSTR, value: windows::core::PCWSTR) -> Option<u32> {
    unsafe {
        let mut v: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        );
        r.is_ok().then_some(v)
    }
}

// ---------------------------------------------------------------- Night Shift (Windows Night Light)

fn read_night_light_blob() -> Option<Vec<u8>> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, NIGHT_LIGHT_STATE_KEY, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut ty = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        let ok = RegQueryValueExW(hkey, w!("Data"), None, Some(&mut ty), None, Some(&mut len)).is_ok()
            && ty == REG_BINARY
            && len >= 25
            && len <= 256;
        let out = if ok {
            let mut buf = vec![0u8; len as usize];
            if RegQueryValueExW(hkey, w!("Data"), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len)).is_ok()
            {
                buf.truncate(len as usize);
                Some(buf)
            } else {
                None
            }
        } else {
            None
        };
        let _ = RegCloseKey(hkey);
        out
    }
}

/// Pure function: inspect a Windows 10/11 CloudStore `bluelightreductionstate` blob.
pub(crate) fn night_light_blob_is_on(data: &[u8]) -> bool {
    data.len() >= 25 && data[23] == 0x10 && data[24] == 0x00
}

/// Pure function: produce the updated CloudStore `bluelightreductionstate` blob for `want_on`.
///
/// Format verified on Windows 11 24H2:
/// - `data[0..10]`  = fixed CloudStore header (`43 42 01 00 0A 02 01 00 2A 06`)
/// - `data[10..15]` = 5-byte LEB128 varint Unix timestamp (seconds)
/// - `data[15..18]` = `2A 2B 0E`
/// - `data[18]`     = inner payload length (`0x13` = 19 when OFF, `0x15` = 21 when ON)
/// - `data[19..23]` = `43 42 01 00`
/// - `data[23..]`   = `10 00 ...` when ON; `...` (without `10 00`) when OFF
pub(crate) fn night_light_blob_set(data: &[u8], want_on: bool, now_secs: u64) -> Option<Vec<u8>> {
    if data.len() < 25 {
        return None;
    }
    let currently_on = night_light_blob_is_on(data);
    let mut out = if want_on && !currently_on {
        let mut v = Vec::with_capacity(data.len() + 2);
        v.extend_from_slice(&data[..23]);
        v.push(0x10);
        v.push(0x00);
        v.extend_from_slice(&data[23..]);
        v[18] = v[18].saturating_add(2);
        v
    } else if !want_on && currently_on {
        let mut v = Vec::with_capacity(data.len() - 2);
        v.extend_from_slice(&data[..23]);
        v.extend_from_slice(&data[25..]);
        v[18] = v[18].saturating_sub(2);
        v
    } else {
        data.to_vec()
    };

    // Update the 5-byte LEB128 timestamp at bytes 10..15 so DisplayEnhancementService
    // immediately recognizes this state as newer and applies the warm gamma ramp.
    if out.len() >= 15 && out[8] == 0x2A && out[9] == 0x06 {
        let prev = decode_leb128_5(&out[10..15]);
        let ts = now_secs.max(prev.saturating_add(1));
        encode_leb128_5(ts, &mut out[10..15]);
    }
    Some(out)
}

fn decode_leb128_5(b: &[u8]) -> u64 {
    let mut val = 0u64;
    for (i, &byte) in b.iter().take(5).enumerate() {
        val |= ((byte & 0x7F) as u64) << (i * 7);
    }
    val
}

fn encode_leb128_5(mut val: u64, dst: &mut [u8]) {
    for i in 0..4 {
        dst[i] = ((val & 0x7F) as u8) | 0x80;
        val >>= 7;
    }
    dst[4] = (val & 0x7F) as u8;
}

/// Returns `true` when Windows Night Light (Night Shift) is active.
pub fn is_night_shift_on() -> bool {
    read_night_light_blob().map(|b| night_light_blob_is_on(&b)).unwrap_or(false)
}

/// Toggle Windows 11 Night Light (Night Shift). Returns `true` if the registry write succeeded.
pub fn set_night_shift(on: bool) -> bool {
    let Some(blob) = read_night_light_blob() else {
        return false;
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(1_800_000_000);
    let Some(updated) = night_light_blob_set(&blob, on, now) else {
        return false;
    };
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, NIGHT_LIGHT_STATE_KEY, 0, KEY_SET_VALUE, &mut hkey).is_err() {
            return false;
        }
        let ok = RegSetValueExW(hkey, w!("Data"), 0, REG_BINARY, Some(&updated)).is_ok();
        let _ = RegCloseKey(hkey);
        ok
    }
}

// ---------------------------------------------------------------- Wallpapers

#[derive(Clone, Debug)]
pub struct WallpaperEntry {
    pub name: String,
    pub path: PathBuf,
    pub dark_variant: bool,
    pub swatch_top: u32,
    pub swatch_bot: u32,
}

fn pretty_wallpaper_name(stem: &str) -> String {
    let trimmed = stem.strip_prefix("kaa-").unwrap_or(stem);
    trimmed
        .split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut ch = w.chars();
            match ch.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), ch.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn wallpaper_swatch(name_lower: &str, dark: bool) -> (u32, u32) {
    if name_lower.contains("emerald") {
        (0x0E3A2F, 0x268C68)
    } else if name_lower.contains("sierra") || name_lower.contains("starry") {
        (0x0D1530, 0x2C3F78)
    } else if name_lower.contains("tahoe-dusk") || name_lower.contains("dusk") {
        (0x1E2548, 0x6C4A78)
    } else if name_lower.contains("tahoe-dawn") || name_lower.contains("dawn") {
        (0x5288D8, 0xE5A482)
    } else if name_lower.contains("twilight") || name_lower.contains("mauve") {
        (0x281D3D, 0x7A4B7E)
    } else if name_lower.contains("golden") || name_lower.contains("lavender") {
        (0x8872B8, 0xE8B472)
    } else if name_lower.contains("lilac") {
        (0x8E92D6, 0xD8B4E8)
    } else if name_lower.contains("mirror") || name_lower.contains("lake") {
        (0x286694, 0x7CB4D2)
    } else if name_lower.contains("rose") {
        (0x843E68, 0xE292A4)
    } else if dark {
        (0x141B2E, 0x2E3D5E)
    } else {
        (0x3D6BA8, 0x8EB8E5)
    }
}

/// Current Windows desktop wallpaper path (if readable).
pub fn current_wallpaper() -> Option<PathBuf> {
    let mut buf = [0u16; 520];
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut _),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// List wallpapers from `%APPDATA%\kaa\wallpapers` (including `dark/`), deduplicated by filename
/// with dark-curated ones prioritized first.
pub fn list_wallpapers() -> Vec<WallpaperEntry> {
    let root = config::dir().join("wallpapers");
    let dark_dir = root.join("dark");
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut scan = |dir: &Path, is_dark: bool| {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        // No webp: Windows can't always set it as wallpaper (needs an optional codec).
                        .map(|e| is_image_ext(e))
                        .unwrap_or(false)
            })
            .collect();
        files.sort();
        for p in files {
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
            if !seen.insert(fname.clone()) {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Wallpaper");
            let (st, sb) = wallpaper_swatch(&fname, is_dark);
            out.push(WallpaperEntry {
                name: pretty_wallpaper_name(stem),
                path: p,
                dark_variant: is_dark,
                swatch_top: st,
                swatch_bot: sb,
            });
        }
    };

    scan(&dark_dir, true);
    scan(&root, false);
    out
}

fn is_image_ext(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "bmp")
}

/// Apply a desktop wallpaper off the UI thread, then tell the bar/widgets/Settings.
pub fn set_wallpaper(path: PathBuf) {
    std::thread::spawn(move || {
        let wide = HSTRING::from(path.as_os_str());
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(wide.as_ptr() as *mut _),
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            );
        }
        crate::app::post_status();
    });
}

// ---------------------------------------------------------------- Windows User Profile Photo

fn current_user_sid_string() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut _), needed, &mut needed).is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid = tu.User.Sid;
        let auth_ptr = GetSidIdentifierAuthority(sid);
        let count_ptr = GetSidSubAuthorityCount(sid);
        if auth_ptr.is_null() || count_ptr.is_null() {
            return None;
        }
        let v = (*auth_ptr).Value;
        let auth: u64 = ((v[0] as u64) << 40)
            | ((v[1] as u64) << 32)
            | ((v[2] as u64) << 24)
            | ((v[3] as u64) << 16)
            | ((v[4] as u64) << 8)
            | (v[5] as u64);
        let mut out = format!("S-1-{auth}");
        let count = *count_ptr as u32;
        for i in 0..count {
            let sub = *GetSidSubAuthority(sid, i);
            out.push_str(&format!("-{sub}"));
        }
        Some(out)
    }
}

fn reg_get_hklm_string(subkey: &str, value: &str) -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w = HSTRING::from(subkey);
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &sub_w, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let val_w = HSTRING::from(value);
        let mut typ = REG_VALUE_TYPE(0);
        let mut size = 0u32;
        let ok = RegQueryValueExW(hkey, &val_w, None, Some(&mut typ), None, Some(&mut size)).is_ok();
        if !ok || size < 2 || typ != REG_SZ {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (size as usize / 2) + 1];
        let ok2 = RegQueryValueExW(
            hkey,
            &val_w,
            None,
            Some(&mut typ),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok2 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Locate the current Windows user's real account profile picture (JPEG/PNG).
pub fn user_avatar_path() -> Option<PathBuf> {
    if let Some(sid) = current_user_sid_string() {
        let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AccountPicture\Users\{sid}");
        for val in ["Image192", "Image240", "Image208", "Image96", "Image448", "Image64"] {
            if let Some(p) = reg_get_hklm_string(&key, val) {
                let pb = PathBuf::from(&p);
                if pb.is_file() {
                    return Some(pb);
                }
            }
        }
        // Fallback: scan C:\Users\Public\AccountPictures\<SID> directly.
        let dir = PathBuf::from(r"C:\Users\Public\AccountPictures").join(&sid);
        if let Ok(rd) = std::fs::read_dir(dir) {
            let mut files: Vec<PathBuf> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()).map(is_image_ext).unwrap_or(false))
                .collect();
            files.sort();
            for needle in ["Image192", "Image240", "Image96", "Image448"] {
                if let Some(found) = files
                    .iter()
                    .find(|p| p.file_name().and_then(|s| s.to_str()).map(|s| s.contains(needle)).unwrap_or(false))
                {
                    return Some(found.clone());
                }
            }
            if let Some(first) = files.pop() {
                return Some(first);
            }
        }
    }
    None
}

// ---------------------------------------------------------------- Launch at Login

fn startup_shortcut_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
            .join("kaa.lnk"),
    )
}

pub fn is_launch_at_login() -> bool {
    startup_shortcut_path().map(|p| p.exists()).unwrap_or(false)
}

/// Explicitly called only when the user clicks the "Launch kaa at Login" toggle
/// in System Settings. Synchronous (a few ms of in-process COM), so the toggle
/// can read the real state back straight away.
pub fn set_launch_at_login(enabled: bool) {
    let Some(lnk) = startup_shortcut_path() else { return };
    if !enabled {
        let _ = std::fs::remove_file(&lnk);
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let workdir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    if let Some(parent) = lnk.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    unsafe {
        // Balanced only if this call initialised COM (S_OK / S_FALSE); a
        // different apartment already set up on this thread is fine too.
        let inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let _ = write_shortcut(&lnk, &exe, &workdir);
        if inited {
            CoUninitialize();
        }
    }
}

unsafe fn write_shortcut(lnk: &Path, target: &Path, workdir: &Path) -> windows::core::Result<()> {
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
    link.SetPath(&HSTRING::from(target.as_os_str()))?;
    link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()))?;
    let file: IPersistFile = link.cast()?;
    file.Save(&HSTRING::from(lnk.as_os_str()), BOOL::from(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_light_blob_roundtrip_off_to_on_to_off() {
        let off_sample: Vec<u8> = vec![
            0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06,
            0x80, 0x87, 0xFC, 0xD8, 0x06, 0x2A, 0x2B, 0x0E, 0x13, 0x43,
            0x42, 0x01, 0x00, 0xD0, 0x0A, 0x02, 0xC6, 0x14, 0x83, 0x85,
            0xF8, 0xA7, 0xAA, 0xE8, 0xE2, 0xEE, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        assert!(!night_light_blob_is_on(&off_sample));

        let on_blob = night_light_blob_set(&off_sample, true, 1_800_000_000).unwrap();
        assert_eq!(on_blob.len(), off_sample.len() + 2);
        assert_eq!(on_blob[18], 0x15);
        assert_eq!(&on_blob[23..25], &[0x10, 0x00]);
        assert!(night_light_blob_is_on(&on_blob));

        let back_off = night_light_blob_set(&on_blob, false, 1_800_000_010).unwrap();
        assert_eq!(back_off.len(), off_sample.len());
        assert_eq!(back_off[18], 0x13);
        assert!(!night_light_blob_is_on(&back_off));
        assert_eq!(&back_off[23..], &off_sample[23..]);
    }
}
