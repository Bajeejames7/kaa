//! Tray access while the Windows taskbar is hidden.
//!
//! Real tray icons belong to Explorer, so kaa can't host them. `peek()`
//! briefly brings the taskbar back with keyboard focus on its notification
//! area (Win+B) so tray-only apps (Rainmeter, OneDrive, Bluetooth...) stay
//! reachable. It hides again once focus leaves the taskbar and its flyouts.
//! The dock's taskbar watchdog checks `peeking()` and leaves it alone meanwhile.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static PEEKING: AtomicBool = AtomicBool::new(false);
static TIMER: AtomicUsize = AtomicUsize::new(0);
static AWAY_TICKS: AtomicUsize = AtomicUsize::new(0);

pub fn peeking() -> bool {
    PEEKING.load(Ordering::Relaxed)
}

fn taskbar() -> HWND {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).unwrap_or_default() }
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Is `h` the taskbar, the hidden-icons flyout, or a tray app's menu?
fn is_tray_related(h: HWND) -> bool {
    if h.is_invalid() {
        return false;
    }
    let root = unsafe { GetAncestor(h, GA_ROOTOWNER) };
    for w in [h, root] {
        let c = class_of(w);
        if matches!(
            c.as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "Xaml_WindowedPopupClass"
                | "#32768"
        ) {
            return true;
        }
    }
    false
}

/// Show the taskbar's tray (toggle).
pub fn peek() {
    let tb = taskbar();
    if tb.is_invalid() {
        return;
    }
    if PEEKING.swap(true, Ordering::SeqCst) {
        end_peek();
        return;
    }
    AWAY_TICKS.store(0, Ordering::Relaxed);
    unsafe {
        let _ = ShowWindow(tb, SW_SHOWNA);
        let _ = SetForegroundWindow(tb);
        // Win+B: keyboard focus to the notification area (expands an auto-hide taskbar too).
        let k = |vk: VIRTUAL_KEY, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let b = VIRTUAL_KEY(b'B' as u16);
        let inputs = [k(VK_LWIN, false), k(b, false), k(b, true), k(VK_LWIN, true)];
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        let id = SetTimer(None, 0, 400, Some(tick));
        TIMER.store(id, Ordering::Relaxed);
    }
}

fn end_peek() {
    PEEKING.store(false, Ordering::SeqCst);
    let id = TIMER.swap(0, Ordering::Relaxed);
    unsafe {
        if id != 0 {
            let _ = KillTimer(None, id);
        }
        if crate::dock::taskbar_hiding_active() {
            let _ = ShowWindow(taskbar(), SW_HIDE);
        }
    }
}

unsafe extern "system" fn tick(_h: HWND, _m: u32, _id: usize, _t: u32) {
    if !peeking() {
        return;
    }
    let fg = GetForegroundWindow();
    // Give James a moment: end after ~1.2 s with focus elsewhere.
    if is_tray_related(fg) {
        AWAY_TICKS.store(0, Ordering::Relaxed);
    } else if AWAY_TICKS.fetch_add(1, Ordering::Relaxed) >= 2 {
        end_peek();
    }
}
