//! Making sure the user never ends up without a taskbar.
//!
//! - `kaa --restore-taskbar` shows the Windows taskbar again and exits.
//! - On start, kaa launches `kaa --guard <pid> <state>`: a tiny process that
//!   sleeps in `WaitForSingleObject` (0% CPU, ~1 MB) until the main process
//!   ends for any reason (crash, Task Manager kill, normal quit) and then
//!   restores the taskbar to the state it had before kaa started.
//! - On a clean exit the main process sets the named event
//!   `Local\kaa-guard-disarm-<pid>` first, so the guard leaves the taskbar
//!   alone (the dock's own shutdown has already put it back).
//! - The panic hook does the same and logs the panic.

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, SetEvent, WaitForMultipleObjects, WaitForSingleObject, CREATE_NO_WINDOW,
    DETACHED_PROCESS, INFINITE, PROCESS_SYNCHRONIZE,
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
    if matches!(args.get(1).map(String::as_str), Some("--restore-taskbar") | Some("--guard")) {
        // Same pixel coordinates as the main process, for the flyout size check.
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
    }
    match args.get(1).map(String::as_str) {
        Some("--restore-taskbar") => {
            restore_taskbar(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(ABS_ALWAYSONTOP));
            crate::panels::restore_win11_osd();
            true
        }
        Some("--guard") => {
            let pid: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            let state: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(ABS_ALWAYSONTOP);
            unsafe {
                if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                    match disarm_event(pid) {
                        Some(ev) => {
                            let _ = WaitForMultipleObjects(&[h, ev], false, INFINITE);
                            // Restore only if the main process died without
                            // signalling a clean exit.
                            let disarmed = WaitForSingleObject(ev, 0) == WAIT_OBJECT_0;
                            if !disarmed {
                                restore_taskbar(state);
                            }
                            // kaa made Windows' volume/brightness flyout invisible; give it back.
                            crate::panels::restore_win11_osd();
                            let _ = CloseHandle(ev);
                        }
                        None => {
                            WaitForSingleObject(h, INFINITE);
                            restore_taskbar(state);
                            crate::panels::restore_win11_osd();
                        }
                    }
                    let _ = CloseHandle(h);
                }
            }
            true
        }
        _ => false,
    }
}

/// Handle of this process's disarm event (kept open for the process lifetime).
static DISARM: AtomicIsize = AtomicIsize::new(0);

/// Create or open the manual-reset disarm event for `pid`.
fn disarm_event(pid: u32) -> Option<HANDLE> {
    let name = HSTRING::from(format!("Local\\kaa-guard-disarm-{pid}"));
    unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())).ok().filter(|h| !h.is_invalid()) }
}

/// Tell the guard this is a clean exit, so it must not touch the taskbar.
pub fn disarm_guard() {
    let h = DISARM.load(Ordering::Acquire);
    if h != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(h as *mut _));
        }
    }
}

/// Start the guard for this process.
pub fn spawn_guard(state: u32) {
    use std::os::windows::process::CommandExt;
    // Create the event before the guard starts so it can never miss it.
    if DISARM.load(Ordering::Acquire) == 0 {
        if let Some(ev) = disarm_event(std::process::id()) {
            DISARM.store(ev.0 as isize, Ordering::Release);
        }
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let r = std::process::Command::new(exe)
        .args(["--guard", &std::process::id().to_string(), &state.to_string()])
        .creation_flags((DETACHED_PROCESS | CREATE_NO_WINDOW).0)
        .spawn();
    if let Err(e) = r {
        crate::log::error(&format!("could not start taskbar guard: {e}"));
    }
}
