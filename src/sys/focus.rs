//! Do Not Disturb.
//!
//! Uses the shell's undocumented `IQuietHoursSettings` (the Focus Assist /
//! Do Not Disturb COM server in Windows 10/11): selecting the
//! "PriorityOnly" profile is exactly what Settings > Notifications > Do not
//! disturb does on Windows 11 (verified on 24H2). If that server is missing,
//! falls back to the global "Notifications" switch in the registry
//! (NOC_GLOBAL_SETTING_TOASTS_ENABLED), which mutes banners but only takes
//! full effect after Explorer re-reads it.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD};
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
/// Tick (ms since boot) of the last successful read.
static READ_AT: AtomicU64 = AtomicU64::new(0);
/// `is_on_fresh` trusts a read younger than this.
const FRESH_MS: u64 = 3000;

fn notif_key() -> PCWSTR {
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Notifications\\Settings")
}

fn notif_value() -> PCWSTR {
    w!("NOC_GLOBAL_SETTING_TOASTS_ENABLED")
}

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// Balances a successful `CoInitializeEx` on this thread.
struct ComScope(bool);

impl ComScope {
    fn enter(mode: COINIT) -> Self {
        // S_FALSE (already initialised) also needs a matching CoUninitialize;
        // RPC_E_CHANGED_MODE does not.
        ComScope(unsafe { CoInitializeEx(None, mode) }.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn store(on: bool) {
    STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    READ_AT.store(now_ms(), Ordering::Relaxed);
}

/// Registry fallback: the global notifications switch (0 = banners muted).
fn read_registry() -> Option<bool> {
    let mut v = 0u32;
    let mut n = 4u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            notif_key(),
            notif_value(),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut n),
        )
    };
    (rc.0 == 0).then_some(v == 0)
}

fn settings() -> Option<IQuietHoursSettings> {
    unsafe { CoCreateInstance(&CLSID_QUIET_HOURS, None, CLSCTX_ALL).ok() }
}

fn read_now() -> Option<bool> {
    read_quiet_hours().or_else(read_registry)
}

fn read_quiet_hours() -> Option<bool> {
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
        {
            let _com = ComScope::enter(COINIT_MULTITHREADED);
            if let Some(on) = read_now() {
                store(on);
            }
        }
        done();
    });
}

/// DND state for a decision that must be right now (e.g. before showing a
/// banner): re-reads synchronously unless the cache is only a few seconds old.
/// Unknown counts as off.
pub fn is_on_fresh() -> bool {
    let age = now_ms().saturating_sub(READ_AT.load(Ordering::Relaxed));
    if STATE.load(Ordering::Relaxed) != 0 && age < FRESH_MS {
        return is_on() == Some(true);
    }
    let _com = ComScope::enter(COINIT_APARTMENTTHREADED);
    if let Some(on) = read_now() {
        store(on);
    }
    is_on() == Some(true)
}

/// Turn DND on/off in the background, then call `done`.
pub fn set(on: bool, done: impl FnOnce() + Send + 'static) {
    STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    std::thread::spawn(move || {
        let com = ComScope::enter(COINIT_MULTITHREADED);
        let id: Vec<u16> = (if on { PRIORITY_ONLY } else { UNRESTRICTED }).encode_utf16().chain(Some(0)).collect();
        let ok = settings()
            .map(|s| unsafe { s.put_UserSelectedProfile(PCWSTR(id.as_ptr())).is_ok() })
            .unwrap_or(false);
        if !ok {
            let v: u32 = if on { 0 } else { 1 };
            unsafe {
                let _ = RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    notif_key(),
                    notif_value(),
                    REG_DWORD.0,
                    Some(&v as *const u32 as *const _),
                    4,
                );
            }
        }
        if let Some(now) = read_now() {
            store(now);
        }
        drop(com);
        done();
        crate::app::post_status();
    });
}
