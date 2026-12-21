//! Reserve a strip at the top of the screen so maximised windows sit below
//! the bar (the same mechanism the Windows taskbar uses).

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub const WM_APPBAR_CALLBACK: u32 = WM_APP + 0x200;

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() }
}

/// Returns the rect actually granted (physical px).
pub fn register_top(hwnd: HWND, monitor: RECT, height: i32) -> RECT {
    unsafe {
        let mut abd = data(hwnd);
        abd.uCallbackMessage = WM_APPBAR_CALLBACK;
        SHAppBarMessage(ABM_NEW, &mut abd);
        abd.uEdge = ABE_TOP;
        abd.rc = RECT { left: monitor.left, top: monitor.top, right: monitor.right, bottom: monitor.top + height };
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        abd.rc.bottom = abd.rc.top + height;
        SHAppBarMessage(ABM_SETPOS, &mut abd);
        abd.rc
    }
}

pub fn unregister(hwnd: HWND) {
    unsafe {
        let mut abd = data(hwnd);
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    }
}
