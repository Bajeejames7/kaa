//! Hide/restore the Windows taskbar and reserve a bottom appbar strip.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_SETSTATE,
    ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_DOCK_APPBAR_CALLBACK: u32 = WM_APP + 0x220;

pub fn taskbar_created_msg() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() }
}

/// Reserve a bottom strip so maximised windows sit above the dock.
pub fn register_bottom_appbar(hwnd: HWND, monitor: RECT, height: i32) -> RECT {
    unsafe {
        let mut abd = appbar_data(hwnd);
        abd.uCallbackMessage = WM_DOCK_APPBAR_CALLBACK;
        SHAppBarMessage(ABM_NEW, &mut abd);
        abd.uEdge = ABE_BOTTOM;
        abd.rc = RECT { left: monitor.left, top: monitor.bottom - height, right: monitor.right, bottom: monitor.bottom };
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        abd.rc.top = abd.rc.bottom - height;
        SHAppBarMessage(ABM_SETPOS, &mut abd);
        abd.rc
    }
}

pub fn unregister_appbar(hwnd: HWND) {
    unsafe {
        let mut abd = appbar_data(hwnd);
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    }
}

/// Manages hiding the Windows taskbar while kaa is running and restoring it on exit.
pub struct TaskbarHider {
    enabled: bool,
    prev_state: usize,
}

impl TaskbarHider {
    pub fn new(hide: bool) -> TaskbarHider {
        let prev_state = if hide {
            unsafe {
                let mut abd = appbar_data(find_primary_taskbar());
                SHAppBarMessage(ABM_GETSTATE, &mut abd)
            }
        } else {
            ABS_ALWAYSONTOP as usize
        };
        let h = TaskbarHider { enabled: hide, prev_state };
        if hide {
            h.hide();
        }
        h
    }

    pub fn hide(&self) {
        if !self.enabled {
            return;
        }
        unsafe {
            let primary = find_primary_taskbar();
            if !primary.is_invalid() {
                let mut abd = appbar_data(primary);
                abd.lParam = LPARAM(ABS_AUTOHIDE as isize);
                SHAppBarMessage(ABM_SETSTATE, &mut abd);
                let _ = ShowWindow(primary, SW_HIDE);
            }
            for sec in find_secondary_taskbars() {
                let _ = ShowWindow(sec, SW_HIDE);
            }
        }
    }

    pub fn restore(&self) {
        if !self.enabled {
            return;
        }
        unsafe {
            let primary = find_primary_taskbar();
            if !primary.is_invalid() {
                let mut abd = appbar_data(primary);
                // Restore original state, or ABS_ALWAYSONTOP (2) if original wasn't autohide.
                let state = if self.prev_state & (ABS_AUTOHIDE as usize) != 0 {
                    ABS_AUTOHIDE as isize
                } else {
                    ABS_ALWAYSONTOP as isize
                };
                abd.lParam = LPARAM(state);
                SHAppBarMessage(ABM_SETSTATE, &mut abd);
                let _ = ShowWindow(primary, SW_SHOW);
            }
            for sec in find_secondary_taskbars() {
                let _ = ShowWindow(sec, SW_SHOW);
            }
        }
    }
}

fn find_primary_taskbar() -> HWND {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).unwrap_or_default() }
}

fn find_secondary_taskbars() -> Vec<HWND> {
    let mut out: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_sec_proc), LPARAM(&mut out as *mut Vec<HWND> as isize));
    }
    out
}

unsafe extern "system" fn enum_sec_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    let out = &mut *(lp.0 as *mut Vec<HWND>);
    let mut buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut buf);
    if n > 0 && &buf[..n as usize] == "Shell_SecondaryTrayWnd".encode_utf16().collect::<Vec<u16>>().as_slice() {
        out.push(hwnd);
    }
    TRUE
}
