//! Sleep, restart, shut down, lock, log out, plus small shell helpers
//! (open a URI/program, user name).

use std::sync::OnceLock;

use windows::core::{s, w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_LOGOFF, EWX_REBOOT, EWX_SHUTDOWN, EXIT_WINDOWS_FLAGS, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_OTHER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::WindowsProgramming::GetUserNameW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

fn enable_shutdown_privilege() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut luid = LUID::default();
        let ok = LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid).is_ok() && {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).is_ok()
        };
        let _ = CloseHandle(token);
        ok
    }
}

fn exit_windows(flags: EXIT_WINDOWS_FLAGS) {
    enable_shutdown_privilege();
    unsafe {
        let _ = ExitWindowsEx(flags, SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED);
    }
}

type SetSuspendState = unsafe extern "system" fn(u8, u8, u8) -> u8;

/// `powrprof!SetSuspendState`, resolved once (the module stays loaded).
fn set_suspend_state() -> Option<SetSuspendState> {
    static F: OnceLock<Option<SetSuspendState>> = OnceLock::new();
    *F.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("powrprof.dll")).ok()?;
        GetProcAddress(lib, s!("SetSuspendState")).map(|f| std::mem::transmute::<_, SetSuspendState>(f))
    })
}

pub fn sleep() {
    // SetSuspendState needs SeShutdownPrivilege enabled in the token.
    enable_shutdown_privilege();
    if let Some(f) = set_suspend_state() {
        // hibernate = false, force = false, wake events enabled.
        unsafe {
            f(0, 0, 0);
        }
    }
}

pub fn restart() {
    exit_windows(EWX_REBOOT);
}

pub fn shut_down() {
    exit_windows(EWX_SHUTDOWN);
}

pub fn lock() {
    unsafe {
        let _ = LockWorkStation();
    }
}

pub fn sign_out() {
    unsafe {
        let _ = ExitWindowsEx(EWX_LOGOFF, SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED);
    }
}

/// Windows account name (GetUserNameW), e.g. "Alex".
pub fn user_name() -> String {
    let mut buf = [0u16; 257];
    let mut n = buf.len() as u32;
    unsafe {
        if GetUserNameW(PWSTR(buf.as_mut_ptr()), &mut n).is_ok() && n > 0 {
            return String::from_utf16_lossy(&buf[..(n as usize - 1)]);
        }
    }
    std::env::var("USERNAME").unwrap_or_else(|_| "User".into())
}

/// Open a URI (ms-settings:..., https://...) or program, off the UI thread
/// (ShellExecute can stall for a moment while the target starts).
pub fn open(target: &str) {
    let target = target.to_string();
    std::thread::spawn(move || unsafe {
        let com = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE,
        );
        let h = HSTRING::from(target);
        ShellExecuteW(None, w!("open"), &h, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        if com.is_ok() {
            windows::Win32::System::Com::CoUninitialize();
        }
    });
}
