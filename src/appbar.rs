//! Reserve a top strip so maximised and normal windows NEVER slide under the
//! top menu bar (keeping every window's minimize/maximize/close controls visible).
//!
//! Uses a dedicated hidden top-edge AppBar anchor window that handles
//! `ABN_POSCHANGED` and `TaskbarCreated` automatically, plus `ensure_top_reserved()`
//! as a lightweight watchdog so Explorer/taskbar state changes can never drop
//! the top reservation.

use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicU32, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::monitor;

pub const WM_APPBAR_CALLBACK: u32 = WM_APP + 0x200;

static ANCHOR_HWND: AtomicIsize = AtomicIsize::new(0);
static RESERVED_H: AtomicI32 = AtomicI32::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() }
}

fn ensure_anchor_window() -> HWND {
    let existing = ANCHOR_HWND.load(Ordering::Acquire);
    if existing != 0 {
        let h = HWND(existing as *mut _);
        if unsafe { IsWindow(h).as_bool() } {
            return h;
        }
    }
    unsafe {
        TASKBAR_CREATED_MSG.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(appbar_proc),
                hInstance: GetModuleHandleW(None).unwrap().into(),
                lpszClassName: w!("kaa_appbar_anchor"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let mon = monitor::primary();
        let h = RESERVED_H.load(Ordering::Relaxed).max(28);
        if let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("kaa_appbar_anchor"),
            w!("kaa appbar"),
            WS_POPUP,
            mon.rect.left,
            mon.rect.top,
            mon.width().max(1),
            h,
            None,
            None,
            GetModuleHandleW(None).unwrap(),
            None,
        ) {
            ANCHOR_HWND.store(hwnd.0 as isize, Ordering::Release);
            return hwnd;
        }
    }
    HWND::default()
}

fn apply_top_pos(hwnd: HWND, mon: RECT, height: i32) -> RECT {
    unsafe {
        let mut abd = data(hwnd);
        abd.uEdge = ABE_TOP;
        abd.rc = RECT { left: mon.left, top: mon.top, right: mon.right, bottom: mon.top + height };
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        abd.rc.top = mon.top;
        abd.rc.bottom = mon.top + height;
        SHAppBarMessage(ABM_SETPOS, &mut abd);
        let _ = SetWindowPos(
            hwnd,
            None,
            abd.rc.left,
            abd.rc.top,
            (abd.rc.right - abd.rc.left).max(1),
            (abd.rc.bottom - abd.rc.top).max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        abd.rc
    }
}

/// Register the top appbar strip and return the rect granted (physical px).
pub fn register_top(_bar_hwnd: HWND, monitor: RECT, height: i32) -> RECT {
    RESERVED_H.store(height, Ordering::Release);
    let anchor = ensure_anchor_window();
    if anchor.is_invalid() {
        return RECT { left: monitor.left, top: monitor.top, right: monitor.right, bottom: monitor.top + height };
    }
    unsafe {
        let mut abd = data(anchor);
        abd.uCallbackMessage = WM_APPBAR_CALLBACK;
        SHAppBarMessage(ABM_NEW, &mut abd);
    }
    let rc = apply_top_pos(anchor, monitor, height);
    rescue_trapped_windows(monitor.top + height);
    rc
}

/// Lightweight watchdog: if Explorer/taskbar state changes ever reset `work.top`
/// back to 0, re-assert the top AppBar immediately and rescue any window whose
/// title bar / window controls slipped under the top bar.
pub fn ensure_top_reserved() {
    let h = RESERVED_H.load(Ordering::Acquire);
    if h <= 0 {
        return;
    }
    let mon = monitor::primary();
    if mon.work.top < mon.rect.top + h {
        let anchor = ensure_anchor_window();
        if !anchor.is_invalid() {
            unsafe {
                let mut abd = data(anchor);
                abd.uCallbackMessage = WM_APPBAR_CALLBACK;
                SHAppBarMessage(ABM_NEW, &mut abd);
            }
            apply_top_pos(anchor, mon.rect, h);
            rescue_trapped_windows(mon.rect.top + h);
        }
    }
}

pub fn unregister(_bar_hwnd: HWND) {
    RESERVED_H.store(0, Ordering::Release);
    let raw = ANCHOR_HWND.swap(0, Ordering::AcqRel);
    if raw != 0 {
        unsafe {
            let anchor = HWND(raw as *mut _);
            let mut abd = data(anchor);
            SHAppBarMessage(ABM_REMOVE, &mut abd);
            let _ = DestroyWindow(anchor);
        }
    }
}

/// Push any visible non-fullscreen user window on the primary monitor whose top edge
/// is trapped under the top menu bar down below `min_top` so its minimize/maximize/close
/// controls are always visible and clickable.
pub fn rescue_trapped_windows(min_top: i32) {
    struct Ctx {
        own_pid: u32,
        mon: RECT,
        work: RECT,
        min_top: i32,
    }
    let primary = monitor::primary();
    let mon = primary.rect;
    // Explorer may not have applied the new reservation yet: never let the bottom sit
    // above `min_top`, and fall back to the monitor bottom if the work area looks wrong.
    let mut work = primary.work;
    if work.bottom <= min_top || work.bottom > mon.bottom {
        work.bottom = mon.bottom;
    }
    let mut ctx = Ctx { own_pid: unsafe { GetCurrentProcessId() }, mon, work, min_top };

    unsafe extern "system" fn proc_win(hwnd: HWND, lp: LPARAM) -> windows::Win32::Foundation::BOOL {
        let ctx = &*(lp.0 as *const Ctx);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true.into();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.own_pid {
            return true.into();
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        if ex.contains(WS_EX_TOOLWINDOW) && !ex.contains(WS_EX_APPWINDOW) {
            return true.into();
        }
        let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
        // Only rescue real captioned / resizable app windows (never borderless fullscreen games/videos).
        if !style.contains(WS_CAPTION) && !style.contains(WS_THICKFRAME) {
            return true.into();
        }
        // Windows on other virtual desktops and parked UWP frames are cloaked.
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return true.into();
        }

        let mut vis_r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut vis_r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            if GetWindowRect(hwnd, &mut vis_r).is_err() {
                return true.into();
            }
        }
        // Only windows on the primary monitor (the one with the bar): centre inside it.
        let cx = vis_r.left + (vis_r.right - vis_r.left) / 2;
        let cy = vis_r.top + (vis_r.bottom - vis_r.top) / 2;
        if cx < ctx.mon.left || cx >= ctx.mon.right || cy < ctx.mon.top || cy >= ctx.mon.bottom {
            return true.into();
        }
        // Skip fullscreen windows covering the entire monitor: borderless ones, and ones
        // that dropped their caption (browser F11, video players). A captioned maximised
        // window covering the monitor is the trapped case and is still rescued.
        if vis_r.left <= ctx.mon.left
            && vis_r.top <= ctx.mon.top
            && vis_r.right >= ctx.mon.right
            && vis_r.bottom >= ctx.mon.bottom
            && (!IsZoomed(hwnd).as_bool() || !style.contains(WS_CAPTION))
        {
            return true.into();
        }

        if vis_r.top < ctx.min_top && vis_r.top >= ctx.mon.top - 16 {
            if IsZoomed(hwnd).as_bool() {
                // Re-apply maximised bounds inside the updated workarea without flashing.
                let mut raw_r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut raw_r);
                let border_top = vis_r.top - raw_r.top;
                let border_left = vis_r.left - raw_r.left;
                let new_w = (ctx.mon.right - ctx.mon.left) + border_left * 2;
                let new_h = (ctx.work.bottom - ctx.min_top) + border_top * 2;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    ctx.mon.left - border_left,
                    ctx.min_top - border_top,
                    new_w,
                    new_h,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                );
            } else {
                let mut raw_r = RECT::default();
                if GetWindowRect(hwnd, &mut raw_r).is_ok() {
                    let delta = ctx.min_top - vis_r.top;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        raw_r.left,
                        raw_r.top + delta,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                    );
                }
            }
        }
        true.into()
    }

    unsafe {
        let _ = EnumWindows(Some(proc_win), LPARAM(&mut ctx as *mut Ctx as isize));
    }
}

unsafe extern "system" fn appbar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if msg == WM_APPBAR_CALLBACK {
        if wp.0 as u32 == ABN_POSCHANGED {
            let h = RESERVED_H.load(Ordering::Acquire);
            if h > 0 {
                let mon = monitor::primary();
                apply_top_pos(hwnd, mon.rect, h);
            }
        }
        return LRESULT(0);
    }
    if tb_msg != 0 && msg == tb_msg {
        let h = RESERVED_H.load(Ordering::Acquire);
        if h > 0 {
            let mon = monitor::primary();
            let mut abd = data(hwnd);
            abd.uCallbackMessage = WM_APPBAR_CALLBACK;
            SHAppBarMessage(ABM_NEW, &mut abd);
            apply_top_pos(hwnd, mon.rect, h);
            rescue_trapped_windows(mon.rect.top + h);
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
