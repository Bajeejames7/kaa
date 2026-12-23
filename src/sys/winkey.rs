//! Intercept standalone `Win` key taps to open macOS Spotlight instead of the
//! Windows Start Menu, while preserving EVERY `Win+<key>` shortcut (`Win+D`,
//! `Win+E`, `Win+L`, `Win+Shift+S`, `Win+Tab`, `Win+Arrows`, etc.).

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LWIN, VK_RWIN,
    GetAsyncKeyState, VK_CONTROL, VK_DOWN, VK_MENU, VK_SHIFT, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP, GetForegroundWindow, GetWindowLongW, GetWindowPlacement,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, GWL_EXSTYLE, GWL_STYLE,
    SW_SHOWNORMAL, WINDOWPLACEMENT, WS_EX_TOOLWINDOW, WS_MINIMIZEBOX,
};

use crate::app::{self, AppEvent};

static HOOK: AtomicIsize = AtomicIsize::new(0);
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static COMBO_USED: AtomicBool = AtomicBool::new(false);
/// The mute key is down (ignore its auto-repeat).
static MUTE_HELD: AtomicBool = AtomicBool::new(false);
/// Set while a `Win+Down` we turned into a Genie minimize is still held, so key
/// auto-repeat does not go on to minimize the next window underneath.
static GENIE_DOWN_HELD: AtomicBool = AtomicBool::new(false);
static FINDER_E_HELD: AtomicBool = AtomicBool::new(false);
static SETTINGS_I_HELD: AtomicBool = AtomicBool::new(false);

fn key_down_now(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

fn modifier_held() -> bool {
    key_down_now(VK_SHIFT.0) || key_down_now(VK_CONTROL.0) || key_down_now(VK_MENU.0)
}

/// `WIN_DOWN`, verified against the physical key state. The Win key-up is never
/// seen after Win+L (secure desktop) or UAC prompts, which left WIN_DOWN stuck
/// and turned plain E/I/Down presses into Win shortcuts.
fn win_held() -> bool {
    if !WIN_DOWN.load(Ordering::Relaxed) {
        return false;
    }
    if key_down_now(VK_LWIN.0) || key_down_now(VK_RWIN.0) {
        return true;
    }
    WIN_DOWN.store(false, Ordering::Relaxed);
    COMBO_USED.store(false, Ordering::Relaxed);
    false
}

/// The foreground window if `Win+Down` would minimize it (normal, unsnapped,
/// minimizable app window). Maximized windows restore and snapped windows
/// re-snap on `Win+Down`, so those are left to Windows.
unsafe fn win_down_minimize_target() -> Option<HWND> {
    if modifier_held() {
        return None;
    }
    let fg = GetForegroundWindow();
    if fg.is_invalid() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() || IsZoomed(fg).as_bool() {
        return None;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, Some(&mut pid));
    if pid == std::process::id() {
        return None;
    }
    let style = GetWindowLongW(fg, GWL_STYLE) as u32;
    let ex = GetWindowLongW(fg, GWL_EXSTYLE) as u32;
    if style & WS_MINIMIZEBOX.0 == 0 || ex & WS_EX_TOOLWINDOW.0 != 0 {
        return None;
    }
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let mut r = RECT::default();
    if GetWindowPlacement(fg, &mut wp).is_err() || GetWindowRect(fg, &mut r).is_err() {
        return None;
    }
    if wp.showCmd != SW_SHOWNORMAL.0 as u32 {
        return None;
    }
    // A snapped window keeps its pre-snap size in rcNormalPosition; compare sizes
    // only, since rcNormalPosition is in work-area coordinates.
    let n = wp.rcNormalPosition;
    let same = |a: i32, b: i32| (a - b).abs() <= 2;
    if !same(r.right - r.left, n.right - n.left) || !same(r.bottom - r.top, n.bottom - n.top) {
        return None;
    }
    Some(fg)
}

pub fn install() {
    if HOOK.load(Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        if let Ok(h) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) {
            if !h.is_invalid() {
                HOOK.store(h.0 as isize, Ordering::SeqCst);
            }
        }
    }
}

pub fn uninstall() {
    let raw = HOOK.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(raw as *mut _));
        }
    }
}

/// Inject an unassigned virtual key (0xE8) while Win is held so Windows Explorer
/// sees a chord instead of a standalone Win tap and suppresses the Start Menu.
unsafe fn suppress_start_menu() {
    let dummy = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0xE8),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [dummy(false), dummy(true)];
    SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && lp.0 != 0 {
        let kb = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let vk = kb.vkCode as u16;
        let msg = wp.0 as u32;
        let is_vol_key = vk == VK_VOLUME_UP.0 || vk == VK_VOLUME_DOWN.0 || vk == VK_VOLUME_MUTE.0;
        if is_vol_key && crate::panels::osd_ready() {
            // kaa applies the key itself and shows only its own HUD. Letting Windows
            // see it would flash Windows' flyout before kaa could hide it.
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            if down {
                crate::panels::note_volume_key();
                let k = if vk == VK_VOLUME_UP.0 {
                    Some(0)
                } else if vk == VK_VOLUME_DOWN.0 {
                    Some(1)
                } else if !MUTE_HELD.swap(true, Ordering::Relaxed) {
                    Some(2) // mute toggles once per press, not on auto-repeat
                } else {
                    None
                };
                if let Some(k) = k {
                    app::post(AppEvent::VolumeKey(k));
                }
            } else if vk == VK_VOLUME_MUTE.0 {
                MUTE_HELD.store(false, Ordering::Relaxed);
            }
            return LRESULT(1);
        }
        // Ignore our own injected dummy keystrokes for Win-key detection.
        if (kb.flags.0 & LLKHF_INJECTED.0) == 0 {
            let is_win = vk == VK_LWIN.0 || vk == VK_RWIN.0;

            if is_win {
                if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                    // The async state still shows the key before this event, so a
                    // stuck WIN_DOWN with the key physically up is a fresh press.
                    let fresh = !key_down_now(vk);
                    if !WIN_DOWN.swap(true, Ordering::Relaxed) || fresh {
                        COMBO_USED.store(false, Ordering::Relaxed);
                    }
                } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                    let was_down = WIN_DOWN.swap(false, Ordering::Relaxed);
                    let had_combo = COMBO_USED.swap(false, Ordering::Relaxed);
                    if was_down && !had_combo {
                        suppress_start_menu();
                        app::post(AppEvent::ToggleSpotlight);
                    }
                }
            } else if vk == (b'E' as u16) && (msg == WM_KEYUP || msg == WM_SYSKEYUP) {
                if FINDER_E_HELD.swap(false, Ordering::Relaxed) {
                    return LRESULT(1);
                }
            } else if vk == (b'E' as u16)
                && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN)
                && win_held()
                && (FINDER_E_HELD.load(Ordering::Relaxed) || !modifier_held())
                && crate::config::finder_use_for_shortcuts()
            {
                COMBO_USED.store(true, Ordering::Relaxed);
                suppress_start_menu();
                if !FINDER_E_HELD.swap(true, Ordering::Relaxed) {
                    app::post(AppEvent::ToggleFinder);
                }
                return LRESULT(1);
            } else if vk == (b'I' as u16) && (msg == WM_KEYUP || msg == WM_SYSKEYUP) {
                if SETTINGS_I_HELD.swap(false, Ordering::Relaxed) {
                    return LRESULT(1);
                }
            } else if vk == (b'I' as u16)
                && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN)
                && win_held()
                && (SETTINGS_I_HELD.load(Ordering::Relaxed) || !modifier_held())
                && crate::config::settings_use_for_shortcuts()
            {
                COMBO_USED.store(true, Ordering::Relaxed);
                suppress_start_menu();
                if !SETTINGS_I_HELD.swap(true, Ordering::Relaxed) {
                    app::post(AppEvent::ToggleSettings);
                }
                return LRESULT(1);
            } else if vk == VK_DOWN.0 && (msg == WM_KEYUP || msg == WM_SYSKEYUP) {
                if GENIE_DOWN_HELD.swap(false, Ordering::Relaxed) {
                    return LRESULT(1);
                }
            } else if vk == VK_DOWN.0
                && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN)
                && win_held()
                && (GENIE_DOWN_HELD.load(Ordering::Relaxed) || win_down_minimize_target().is_some())
            {
                // Win+Down on a normal window: play the dock's Genie instead of Windows' minimize.
                // Explorer never sees the swallowed Down, so give it a chord or Start opens on Win up.
                COMBO_USED.store(true, Ordering::Relaxed);
                suppress_start_menu();
                if !GENIE_DOWN_HELD.swap(true, Ordering::Relaxed) {
                    if let Some(fg) = win_down_minimize_target() {
                        crate::dock::genie_minimize(fg);
                    }
                }
                return LRESULT(1);
            } else if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && win_held() {
                // Another key was pressed while Win is held (e.g. Win+D, Win+L, Win+Shift+S):
                // let Windows handle the shortcut normally.
                COMBO_USED.store(true, Ordering::Relaxed);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}
