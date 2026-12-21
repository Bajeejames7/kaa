//! Intercept standalone `Win` key taps to open macOS Spotlight instead of the
//! Windows Start Menu, while preserving EVERY `Win+<key>` shortcut (`Win+D`,
//! `Win+E`, `Win+L`, `Win+Shift+S`, `Win+Tab`, `Win+Arrows`, etc.).

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LWIN, VK_RWIN,
    VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::app::{self, AppEvent};

static HOOK: AtomicIsize = AtomicIsize::new(0);
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static COMBO_USED: AtomicBool = AtomicBool::new(false);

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
        if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN)
            && (vk == VK_VOLUME_UP.0 || vk == VK_VOLUME_DOWN.0 || vk == VK_VOLUME_MUTE.0)
        {
            app::post(AppEvent::ShowOsdVolume);
        }
        // Ignore our own injected dummy keystrokes for Win-key detection.
        if (kb.flags.0 & LLKHF_INJECTED.0) == 0 {
            let is_win = vk == VK_LWIN.0 || vk == VK_RWIN.0;

            if is_win {
                if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                    if !WIN_DOWN.swap(true, Ordering::Relaxed) {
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
            } else if WIN_DOWN.load(Ordering::Relaxed) && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
                // Another key was pressed while Win is held (e.g. Win+D, Win+L, Win+Shift+S):
                // let Windows handle the shortcut normally.
                COMBO_USED.store(true, Ordering::Relaxed);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}
