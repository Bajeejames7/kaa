//! Finder sidebar locations: cloud storage roots and drives.
//!
//! `scan()` touches the registry and every volume (network drives can stall for
//! seconds), so Finder only ever calls it on a worker thread.

use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::SHLoadIndirectString;

use crate::sys::apps::{self, KnownFolder};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceKind {
    Cloud,
    Fixed,
    Removable,
    Network,
    Optical,
}

#[derive(Clone, Debug)]
pub struct Place {
    pub label: String,
    pub sub: String,
    pub path: PathBuf,
    pub icon: char,
    pub color: u32,
    pub kind: PlaceKind,
}

/// (cloud roots, drives). Blocking: call off the UI thread.
pub fn scan() -> (Vec<Place>, Vec<Place>) {
    let _quiet = QuietErrors::new();
    let (drives, gdrive_roots) = scan_drives();
    let mut clouds = scan_clouds();
    for root in gdrive_roots {
        push_cloud(&mut clouds, "Google Drive".into(), root);
    }
    clouds.sort_by_key(|c| provider_rank(&c.label));
    (clouds, drives)
}

// ---------------------------------------------------------------- drives

/// Drives for the sidebar, plus Google Drive for desktop virtual volumes (listed as cloud).
fn scan_drives() -> (Vec<Place>, Vec<PathBuf>) {
    let mut out = Vec::new();
    let mut gdrive = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let wroot = HSTRING::from(&root);
        let dtype = unsafe { GetDriveTypeW(&wroot) };
        let mut label_buf = [0u16; 128];
        let mut fs_buf = [0u16; 32];
        let has_media = unsafe {
            GetVolumeInformationW(&wroot, Some(&mut label_buf), None, None, None, Some(&mut fs_buf)).is_ok()
        };
        let vol_label = wide_to_string(&label_buf);
        if !has_media && dtype == DRIVE_REMOVABLE {
            continue; // empty card reader slot
        }
        if vol_label.eq_ignore_ascii_case("Google Drive") || wide_to_string(&fs_buf).eq_ignore_ascii_case("DriveFS") {
            gdrive.push(PathBuf::from(&root));
            continue;
        }
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let sized = has_media
            && unsafe { GetDiskFreeSpaceExW(&wroot, Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() }
            && total > 0;
        let sub = if sized { format!("{} free of {}", fmt_gb(avail), fmt_gb(total)) } else { String::new() };
        let (kind, icon, color, fallback) = match dtype {
            DRIVE_REMOVABLE => (PlaceKind::Removable, '\u{E88E}', 0xFF9F0A, "USB Drive"),
            DRIVE_REMOTE => (PlaceKind::Network, '\u{E8CE}', 0x32ADE6, "Network Drive"),
            DRIVE_CDROM => (PlaceKind::Optical, '\u{E958}', 0xBF5AF2, "DVD Drive"),
            DRIVE_FIXED => (PlaceKind::Fixed, '\u{EDA2}', 0x8E8E93, "Local Disk"),
            _ => (PlaceKind::Fixed, '\u{EDA2}', 0x8E8E93, "Drive"),
        };
        let name = if vol_label.trim().is_empty() { fallback.to_string() } else { vol_label.trim().to_string() };
        out.push(Place { label: format!("{name} ({letter}:)"), sub, path: PathBuf::from(root), icon, color, kind });
    }
    (out, gdrive)
}

fn fmt_gb(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

// ---------------------------------------------------------------- cloud roots

fn scan_clouds() -> Vec<Place> {
    let mut out = Vec::new();

    // OneDrive accounts (Personal, Business1, ...).
    let od = r"Software\Microsoft\OneDrive\Accounts";
    for acct in reg_subkeys(HKEY_CURRENT_USER, od) {
        let key = format!(r"{od}\{acct}");
        let Some(folder) = reg_string(HKEY_CURRENT_USER, &key, "UserFolder") else { continue };
        let path = PathBuf::from(folder);
        let label = if acct.eq_ignore_ascii_case("Personal") {
            "OneDrive".to_string()
        } else {
            match reg_string(HKEY_CURRENT_USER, &key, "DisplayName").filter(|s| !s.trim().is_empty()) {
                Some(org) => format!("OneDrive - {}", org.trim()),
                None => folder_name(&path).unwrap_or_else(|| "OneDrive".into()),
            }
        };
        push_cloud(&mut out, label, path);
    }

    // Every Cloud Files API provider (OneDrive, Google Drive mirror, Dropbox, iCloud, Box, ...).
    let srm = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    for name in reg_subkeys(HKEY_LOCAL_MACHINE, srm) {
        let key = format!(r"{srm}\{name}");
        let provider = name.split('!').next().unwrap_or("").to_string();
        let display = reg_string(HKEY_LOCAL_MACHINE, &key, "DisplayNameResource").map(|s| resolve_indirect(&s));
        for root in reg_string_values(HKEY_LOCAL_MACHINE, &format!(r"{key}\UserSyncRoots")) {
            let path = PathBuf::from(root);
            let label = cloud_label(&provider, display.as_deref(), &path);
            push_cloud(&mut out, label, path);
        }
    }

    // Google Drive for desktop: configured mount point (drive letter or folder).
    for value in ["MountPoint", "DefaultMountPoint", "MountPointPath"] {
        if let Some(mp) = reg_string(HKEY_CURRENT_USER, r"Software\Google\DriveFS", value) {
            if let Some(p) = mount_point_path(&mp) {
                push_cloud(&mut out, "Google Drive".into(), p);
            }
        }
    }

    // Well-known folders when the provider did not register a sync root.
    let home = apps::known_folder(KnownFolder::Home);
    for (dir, label) in [
        ("OneDrive", "OneDrive"),
        ("My Drive", "Google Drive"),
        ("Google Drive", "Google Drive"),
        ("Dropbox", "Dropbox"),
        ("iCloudDrive", "iCloud Drive"),
        ("Box", "Box"),
    ] {
        let p = home.join(dir);
        if p.is_dir() {
            push_cloud(&mut out, label.into(), p);
        }
    }
    out
}

fn mount_point_path(raw: &str) -> Option<PathBuf> {
    let t = raw.trim().trim_matches('"');
    let b = t.as_bytes();
    if b.is_empty() {
        return None;
    }
    if b[0].is_ascii_alphabetic() && (b.len() == 1 || (b.len() <= 3 && b[1] == b':')) {
        return Some(PathBuf::from(format!("{}:\\", (b[0] as char).to_ascii_uppercase())));
    }
    Some(PathBuf::from(t))
}

fn cloud_label(provider: &str, display: Option<&str>, path: &Path) -> String {
    let p = provider.to_ascii_lowercase();
    if p.starts_with("onedrive") {
        return match folder_name(path) {
            Some(n) if n.to_ascii_lowercase().starts_with("onedrive") => n,
            _ => "OneDrive".into(),
        };
    }
    if p.contains("googledrive") || p.contains("drivefs") || p.starts_with("google") {
        return "Google Drive".into();
    }
    if p.starts_with("dropbox") {
        return "Dropbox".into();
    }
    if p.starts_with("icloud") {
        return "iCloud Drive".into();
    }
    if p == "box" || p.starts_with("boxdrive") || p.starts_with("box.") {
        return "Box".into();
    }
    if let Some(d) = display.map(str::trim).filter(|d| !d.is_empty() && !d.starts_with('@')) {
        return d.to_string();
    }
    if !provider.is_empty() {
        return provider.to_string();
    }
    folder_name(path).unwrap_or_else(|| "Cloud".into())
}

fn provider_rank(label: &str) -> u8 {
    let l = label.to_ascii_lowercase();
    if l.starts_with("onedrive") {
        0
    } else if l.starts_with("google") {
        1
    } else if l.starts_with("dropbox") {
        2
    } else if l.starts_with("icloud") {
        3
    } else {
        4
    }
}

fn cloud_style(label: &str) -> u32 {
    let l = label.to_ascii_lowercase();
    if l.starts_with("onedrive") {
        0x0A84FF
    } else if l.starts_with("google") {
        0x34A853
    } else if l.starts_with("dropbox") {
        0x0061FE
    } else if l.starts_with("icloud") {
        0x5AC8FA
    } else if l == "box" {
        0x0075C9
    } else {
        0x8E8E93
    }
}

/// Add a cloud root if it exists, belongs to this user and is not listed yet.
fn push_cloud(out: &mut Vec<Place>, label: String, path: PathBuf) {
    if !path.is_dir() || other_users_profile(&path) {
        return;
    }
    let key = norm(&path);
    if out.iter().any(|c| norm(&c.path) == key) {
        return;
    }
    let color = cloud_style(&label);
    out.push(Place { label, sub: String::new(), path, icon: '\u{E753}', color, kind: PlaceKind::Cloud });
}

/// A path under another account's profile folder (sync roots are registered machine-wide).
fn other_users_profile(path: &Path) -> bool {
    let home = apps::known_folder(KnownFolder::Home);
    let Some(users) = home.parent() else { return false };
    let p = norm(path);
    let u = norm(users);
    p.starts_with(&format!("{u}\\")) && !(p == norm(&home) || p.starts_with(&format!("{}\\", norm(&home))))
}

fn norm(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_ascii_lowercase()
}

fn folder_name(p: &Path) -> Option<String> {
    p.file_name().map(|n| n.to_string_lossy().into_owned())
}

fn resolve_indirect(s: &str) -> String {
    if !s.starts_with('@') {
        return s.to_string();
    }
    let mut buf = [0u16; 260];
    let src = HSTRING::from(s);
    if unsafe { SHLoadIndirectString(&src, &mut buf, None) }.is_ok() {
        wide_to_string(&buf)
    } else {
        s.to_string()
    }
}

fn wide_to_string(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

// ---------------------------------------------------------------- registry helpers

fn reg_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let sk = HSTRING::from(subkey);
    let vn = HSTRING::from(value);
    let mut buf = vec![0u16; 1024];
    let mut cb = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            root,
            &sk,
            &vn,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut cb),
        )
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let s = wide_to_string(&buf);
    (!s.is_empty()).then_some(s)
}

fn reg_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut key = HKEY::default();
    let sk = HSTRING::from(subkey);
    unsafe {
        if RegOpenKeyExW(root, &sk, 0, KEY_READ, &mut key).is_err() {
            return out;
        }
        let mut name = [0u16; 512];
        for idx in 0..256u32 {
            let mut len = name.len() as u32;
            let r = RegEnumKeyExW(key, idx, PWSTR(name.as_mut_ptr()), &mut len, None, PWSTR::null(), None, None);
            if r == ERROR_NO_MORE_ITEMS {
                break;
            }
            if r == ERROR_SUCCESS {
                out.push(String::from_utf16_lossy(&name[..len as usize]));
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// All string values of a key (the data, not the names).
fn reg_string_values(root: HKEY, subkey: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut key = HKEY::default();
    let sk = HSTRING::from(subkey);
    unsafe {
        if RegOpenKeyExW(root, &sk, 0, KEY_READ, &mut key).is_err() {
            return out;
        }
        let mut name = [0u16; 512];
        let mut data = vec![0u16; 1024];
        for idx in 0..64u32 {
            let mut nlen = name.len() as u32;
            let mut cb = (data.len() * 2) as u32;
            let mut ty = 0u32;
            let r = RegEnumValueW(
                key,
                idx,
                PWSTR(name.as_mut_ptr()),
                &mut nlen,
                None,
                Some(&mut ty),
                Some(data.as_mut_ptr() as *mut u8),
                Some(&mut cb),
            );
            if r == ERROR_NO_MORE_ITEMS {
                break;
            }
            if r != ERROR_SUCCESS || (ty != REG_SZ.0 && ty != REG_EXPAND_SZ.0) {
                continue;
            }
            let n = (cb as usize / 2).min(data.len());
            let s = wide_to_string(&data[..n]);
            if !s.is_empty() {
                out.push(s);
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

// ---------------------------------------------------------------- no "insert a disk" dialogs on this thread

type SetThreadErrorModeFn = unsafe extern "system" fn(u32, *mut u32) -> i32;

struct QuietErrors(Option<(SetThreadErrorModeFn, u32)>);

impl QuietErrors {
    fn new() -> QuietErrors {
        unsafe {
            use windows::core::s;
            use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
            let Ok(k32) = GetModuleHandleW(w!("kernel32.dll")) else { return QuietErrors(None) };
            let Some(f) = GetProcAddress(k32, s!("SetThreadErrorMode")) else { return QuietErrors(None) };
            let f: SetThreadErrorModeFn = std::mem::transmute(f);
            let mut old = 0u32;
            // SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX
            if f(0x0001 | 0x8000, &mut old) != 0 {
                QuietErrors(Some((f, old)))
            } else {
                QuietErrors(None)
            }
        }
    }
}

impl Drop for QuietErrors {
    fn drop(&mut self) {
        if let Some((f, old)) = self.0 {
            unsafe {
                f(old, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_points_normalise() {
        assert_eq!(mount_point_path("G"), Some(PathBuf::from("G:\\")));
        assert_eq!(mount_point_path("g:"), Some(PathBuf::from("G:\\")));
        assert_eq!(mount_point_path("G:\\"), Some(PathBuf::from("G:\\")));
        assert_eq!(mount_point_path(""), None);
    }

    #[test]
    fn cloud_labels() {
        assert_eq!(cloud_label("GoogleDrive", None, Path::new(r"C:\x")), "Google Drive");
        assert_eq!(cloud_label("Dropbox", None, Path::new(r"C:\x")), "Dropbox");
        assert_eq!(cloud_label("iCloudDrive", None, Path::new(r"C:\x")), "iCloud Drive");
        assert_eq!(cloud_label("OneDrive", None, Path::new(r"C:\Users\a\OneDrive - Contoso")), "OneDrive - Contoso");
        assert_eq!(cloud_label("OneDrive", None, Path::new(r"C:\Users\a\OneDrive")), "OneDrive");
    }

    /// Prints what this machine's sidebar would list: `cargo test -- --ignored --nocapture scan_this_pc`.
    #[test]
    #[ignore]
    fn scan_this_pc() {
        let (clouds, drives) = scan();
        for p in clouds.iter().chain(drives.iter()) {
            println!("{:?} | {} | {} | {}", p.kind, p.label, p.path.display(), p.sub);
        }
    }
}
