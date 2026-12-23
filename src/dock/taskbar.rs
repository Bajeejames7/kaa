//! Hide/restore the Windows taskbar cleanly while kaa runs.
//!
//! Windows 11 Explorer aggressively re-shows `Shell_TrayWnd` on bottom-edge
//! mouse hover, Win-key presses, or shell refreshes. We combine:
//! 1. `ABS_AUTOHIDE` so Explorer releases the bottom 48 px work area (letting
//!    maximised windows use the full monitor height with no wasted side space).
//! 2. `ShowWindow(SW_HIDE)` on `Shell_TrayWnd` and `Shell_SecondaryTrayWnd`.
//! 3. A lightweight `SetWinEventHook(EVENT_OBJECT_SHOW)` + periodic watchdog
//!    that immediately re-hides the taskbar if Explorer tries to pop it back up.
//! On exit, the hook is removed first and the taskbar & previous state are restored.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABM_GETSTATE, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

static HIDING_ACTIVE: AtomicBool = AtomicBool::new(false);
static SHOW_HOOK: AtomicIsize = AtomicIsize::new(0);

pub fn taskbar_created_msg() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() }
}

/// Switch the primary taskbar to auto-hide only when it is not already set, so the
/// watchdog does not make Explorer re-layout the work area on every tick.
unsafe fn ensure_autohide(primary: HWND) {
    let mut abd = appbar_data(primary);
    let state = SHAppBarMessage(ABM_GETSTATE, &mut abd);
    if state & (ABS_AUTOHIDE as usize) != 0 {
        return;
    }
    let mut abd = appbar_data(primary);
    abd.lParam = LPARAM(ABS_AUTOHIDE as isize);
    SHAppBarMessage(ABM_SETSTATE, &mut abd);
}

/// Manages hiding the Windows taskbar while kaa is running and restoring it on exit.
pub struct TaskbarHider {
    enabled: AtomicBool,
    prev_state: usize,
}

impl TaskbarHider {
    pub fn new(hide: bool) -> TaskbarHider {
        let prev_state = unsafe {
            let mut abd = appbar_data(find_primary_taskbar());
            SHAppBarMessage(ABM_GETSTATE, &mut abd)
        };
        let h = TaskbarHider { enabled: AtomicBool::new(hide), prev_state };
        if hide {
            HIDING_ACTIVE.store(true, Ordering::SeqCst);
            install_show_hook();
            h.hide();
        }
        h
    }

    pub fn set_enabled(&self, hide: bool) {
        let was = self.enabled.swap(hide, Ordering::SeqCst);
        if was == hide {
            return;
        }
        if hide {
            HIDING_ACTIVE.store(true, Ordering::SeqCst);
            install_show_hook();
            self.hide();
        } else {
            self.restore_inner();
        }
    }

    pub fn hide(&self) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        HIDING_ACTIVE.store(true, Ordering::SeqCst);
        unsafe {
            let primary = find_primary_taskbar();
            if !primary.is_invalid() {
                ensure_autohide(primary);
                hide_hwnd(primary);
            }
            for sec in find_secondary_taskbars() {
                hide_hwnd(sec);
            }
        }
    }

    /// Lightweight watchdog tick: only touches Win32 if Explorer un-hid a taskbar
    /// or dropped our bottom workarea/top AppBar reservation.
    pub fn enforce_hidden(&self) {
        // The top bar reservation is independent of taskbar hiding: keep it alive either way.
        crate::appbar::ensure_top_reserved();
        if !self.enabled.load(Ordering::Relaxed) || !HIDING_ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        unsafe {
            let primary = find_primary_taskbar();
            let mon = crate::monitor::primary();
            let lost_bottom = mon.work.bottom < mon.rect.bottom - 4;
            if !primary.is_invalid() && (IsWindowVisible(primary).as_bool() || lost_bottom) {
                if lost_bottom {
                    ensure_autohide(primary);
                }
                if IsWindowVisible(primary).as_bool() {
                    hide_hwnd(primary);
                }
            }
            for sec in find_secondary_taskbars() {
                if IsWindowVisible(sec).as_bool() {
                    hide_hwnd(sec);
                }
            }
        }
    }

    pub fn restore(&self) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        self.restore_inner();
    }

    fn restore_inner(&self) {
        HIDING_ACTIVE.store(false, Ordering::SeqCst);
        uninstall_show_hook();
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
                let cur = SHAppBarMessage(ABM_GETSTATE, &mut abd) as isize;
                if (cur & ABS_AUTOHIDE as isize) != (state & ABS_AUTOHIDE as isize) {
                    let mut abd = appbar_data(primary);
                    abd.lParam = LPARAM(state);
                    SHAppBarMessage(ABM_SETSTATE, &mut abd);
                }
                let _ = ShowWindow(primary, SW_SHOW);
            }
            for sec in find_secondary_taskbars() {
                let _ = ShowWindow(sec, SW_SHOW);
            }
        }
    }
}

unsafe fn hide_hwnd(hwnd: HWND) {
    let _ = ShowWindow(hwnd, SW_HIDE);
    let _ = SetWindowPos(
        hwnd,
        None,
        0,
        0,
        0,
        0,
        SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

fn install_show_hook() {
    if SHOW_HOOK.load(Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        let hook = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(taskbar_show_hook),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if !hook.is_invalid() {
            SHOW_HOOK.store(hook.0 as isize, Ordering::SeqCst);
        }
    }
}

fn uninstall_show_hook() {
    let raw = SHOW_HOOK.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = UnhookWinEvent(HWINEVENTHOOK(raw as *mut _));
        }
    }
}

unsafe extern "system" fn taskbar_show_hook(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if !HIDING_ACTIVE.load(Ordering::Relaxed) || hwnd.is_invalid() || id_object != OBJID_WINDOW.0 || id_child != 0 {
        return;
    }
    let mut buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut buf);
    if n <= 0 {
        return;
    }
    let cls = String::from_utf16_lossy(&buf[..n as usize]);
    if cls == "Shell_TrayWnd" || cls == "Shell_SecondaryTrayWnd" {
        hide_hwnd(hwnd);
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
    if n > 0 {
        let cls = String::from_utf16_lossy(&buf[..n as usize]);
        if cls == "Shell_SecondaryTrayWnd" {
            out.push(hwnd);
        }
    }
    TRUE
}
