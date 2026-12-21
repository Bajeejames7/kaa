//! Do Not Disturb.
//!
//! Uses the shell's undocumented `IQuietHoursSettings` (the Focus Assist /
//! Do Not Disturb COM server in Windows 10/11): selecting the
//! "PriorityOnly" profile is exactly what Settings > Notifications > Do not
//! disturb does on Windows 11 (verified on 24H2). If that server is missing,
//! falls back to the global "Notifications" switch in the registry
//! (NOC_GLOBAL_SETTING_TOASTS_ENABLED), which mutes banners but only takes
//! full effect after Explorer re-reads it.

use std::sync::atomic::{AtomicU8, Ordering};

use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
use windows_core::{interface, w, IUnknown, IUnknown_Vtbl};

#[interface("6bff4732-81ec-4ffb-ae67-b6c1bc29631f")]
unsafe trait IQuietHoursSettings: IUnknown {
    fn get_UserSelectedProfile(&self, id: *mut PWSTR) -> HRESULT;
    fn put_UserSelectedProfile(&self, id: PCWSTR) -> HRESULT;
}

const CLSID_QUIET_HOURS: GUID = GUID::from_u128(0xf53321fa_34f8_4b7f_b9a3_361877cb94cf);
const UNRESTRICTED: &str = "Microsoft.QuietHoursProfile.Unrestricted";
const PRIORITY_ONLY: &str = "Microsoft.QuietHoursProfile.PriorityOnly";

/// 0 = unknown, 1 = off, 2 = on.
static STATE: AtomicU8 = AtomicU8::new(0);

fn settings() -> Option<IQuietHoursSettings> {
    unsafe { CoCreateInstance(&CLSID_QUIET_HOURS, None, CLSCTX_ALL).ok() }
}

fn read_now() -> Option<bool> {
    let s = settings()?;
    unsafe {
        let mut p = PWSTR::null();
        s.get_UserSelectedProfile(&mut p).ok().ok()?;
        if p.is_null() {
            return None;
        }
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Some(id != UNRESTRICTED)
    }
}

/// Cached DND state; None until the first `refresh` finishes.
pub fn is_on() -> Option<bool> {
    match STATE.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Read the state in the background, then call `done` (on that thread).
pub fn refresh(done: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if let Some(on) = read_now() {
            STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
        }
        done();
    });
}

/// Turn DND on/off in the background, then call `done`.
pub fn set(on: bool, done: impl FnOnce() + Send + 'static) {
    STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let id: Vec<u16> = (if on { PRIORITY_ONLY } else { UNRESTRICTED }).encode_utf16().chain(Some(0)).collect();
        let ok = settings()
            .map(|s| unsafe { s.put_UserSelectedProfile(PCWSTR(id.as_ptr())).is_ok() })
            .unwrap_or(false);
        if !ok {
            let v: u32 = if on { 0 } else { 1 };
            unsafe {
                let _ = RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Notifications\\Settings"),
                    w!("NOC_GLOBAL_SETTING_TOASTS_ENABLED"),
                    REG_DWORD.0,
                    Some(&v as *const u32 as *const _),
                    4,
                );
            }
        }
        if let Some(now) = read_now() {
            STATE.store(if now { 2 } else { 1 }, Ordering::Relaxed);
        }
        done();
    });
}
