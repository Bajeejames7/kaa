//! Display-synced animation clock.
//!
//! `SetTimer(16)` on Windows fires on the 15.6 ms system tick, so it really
//! delivers ~31 ms frames (≈32 fps) with jitter. macOS drives animation from
//! the display refresh (CVDisplayLink); this does the same: one background
//! thread blocks in `DwmFlush()` until the compositor presents a frame, then
//! posts `WM_KAA_FRAME` to every animating window. When nothing animates the
//! thread sleeps on a condvar, so idle CPU stays at 0%.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, PostMessageW, WM_APP};

/// Posted once per display frame to each animating window.
pub const WM_KAA_FRAME: u32 = WM_APP + 0x103;

struct State {
    /// hwnd -> a frame has been posted and not yet handled (prevents queue pile-up
    /// when a window renders slower than the display).
    windows: HashMap<isize, bool>,
}

fn shared() -> &'static (Mutex<State>, Condvar) {
    static S: OnceLock<(Mutex<State>, Condvar)> = OnceLock::new();
    S.get_or_init(|| {
        std::thread::Builder::new()
            .name("kaa-vsync".into())
            .spawn(run)
            .expect("spawn vsync thread");
        (Mutex::new(State { windows: HashMap::new() }), Condvar::new())
    })
}

/// Start delivering frames to `hwnd`.
pub fn start(hwnd: HWND) {
    let (m, cv) = shared();
    m.lock().unwrap_or_else(|e| e.into_inner()).windows.entry(hwnd.0 as isize).or_insert(false);
    cv.notify_one();
}

/// Stop delivering frames to `hwnd` (also call on destroy).
pub fn stop(hwnd: HWND) {
    let (m, _) = shared();
    m.lock().unwrap_or_else(|e| e.into_inner()).windows.remove(&(hwnd.0 as isize));
}

/// The window consumed its frame; it may receive the next one.
pub fn frame_done(hwnd: HWND) {
    let (m, _) = shared();
    if let Some(p) = m.lock().unwrap_or_else(|e| e.into_inner()).windows.get_mut(&(hwnd.0 as isize)) {
        *p = false;
    }
}

fn run() {
    let (m, cv) = shared();
    loop {
        {
            let mut st = m.lock().unwrap_or_else(|e| e.into_inner());
            while st.windows.is_empty() {
                st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        }
        // Block until the compositor's next present. Falls back to a plain
        // sleep if DWM refuses (e.g. during a session switch).
        // DwmFlush returns at once when composition is paused (locked
        // session, display off); never spin in that case.
        let t0 = std::time::Instant::now();
        if unsafe { DwmFlush() }.is_err() || t0.elapsed() < Duration::from_millis(2) {
            std::thread::sleep(Duration::from_millis(16));
        }
        let mut st = m.lock().unwrap_or_else(|e| e.into_inner());
        st.windows.retain(|&h, pending| {
            let hwnd = HWND(h as *mut _);
            if !unsafe { IsWindow(hwnd) }.as_bool() {
                return false;
            }
            if !*pending {
                *pending = unsafe { PostMessageW(hwnd, WM_KAA_FRAME, WPARAM(0), LPARAM(0)) }.is_ok();
            }
            true
        });
    }
}
