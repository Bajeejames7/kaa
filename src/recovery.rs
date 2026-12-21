//! Making sure the user never ends up without a taskbar.
//!
//! - `kaa --restore-taskbar` shows the Windows taskbar again and exits.
//! - On start, kaa launches `kaa --guard <pid> <state>`: a tiny process that
//!   sleeps in `WaitForSingleObject` (0% CPU, ~1 MB) until the main process
//!   ends for any reason (crash, Task Manager kill, normal quit) and then
//!   restores the taskbar to the state it had before kaa started.
//! - The panic hook does the same and logs the panic.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, DETACHED_PROCESS, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETSTATE, ABM_SETSTATE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetClassNameW, IsWindowVisible, ShowWindow, SW_SHOWNA,
};

const ABS_ALWAYSONTOP: u32 = 0x2;

fn taskbar() -> Option<HWND> {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok().filter(|h| !h.is_invalid()) }
}

/// The taskbar's auto-hide state before kaa changes anything.
pub fn taskbar_state() -> u32 {
    let Some(tb) = taskbar() else { return ABS_ALWAYSONTOP };
    unsafe {
        // Hidden already = a previous kaa didn't exit cleanly and its auto-hide
        // change is still in place; don't mistake that for the user's original setting.
        if !IsWindowVisible(tb).as_bool() {
            return ABS_ALWAYSONTOP;
        }
        let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: tb, ..Default::default() };
        SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32
    }
}

unsafe extern "system" fn show_secondary(hwnd: HWND, _lp: LPARAM) -> BOOL {
    let mut buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut buf);
    if n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == "Shell_SecondaryTrayWnd" {
        let _ = ShowWindow(hwnd, SW_SHOWNA);
    }
    BOOL(1)
}

/// Show every taskbar again and put auto-hide back to `state`.
pub fn restore_taskbar(state: u32) {
    let Some(tb) = taskbar() else { return };
    unsafe {
        let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: tb, ..Default::default() };
        abd.lParam = LPARAM(state as isize);
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
        let _ = ShowWindow(tb, SW_SHOWNA);
        let _ = EnumWindows(Some(show_secondary), LPARAM(0));
    }
}

/// Handle `--restore-taskbar` and `--guard`. Returns true if this process was
/// one of those helper modes and should exit now.
pub fn handle_cli() -> bool {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--restore-taskbar") => {
            restore_taskbar(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(ABS_ALWAYSONTOP));
            true
        }
        Some("--guard") => {
            let pid: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            let state: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(ABS_ALWAYSONTOP);
            unsafe {
                if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                    WaitForSingleObject(h, INFINITE);
                    let _ = CloseHandle(h);
                    restore_taskbar(state);
                }
            }
            true
        }
        _ => false,
    }
}

/// Start the guard for this process.
pub fn spawn_guard(state: u32) {
    use std::os::windows::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let r = std::process::Command::new(exe)
        .args(["--guard", &std::process::id().to_string(), &state.to_string()])
        .creation_flags((DETACHED_PROCESS | CREATE_NO_WINDOW).0)
        .spawn();
    if let Err(e) = r {
        crate::log::error(&format!("could not start taskbar guard: {e}"));
    }
}
