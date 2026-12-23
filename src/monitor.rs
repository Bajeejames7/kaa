//! Monitor geometry (physical pixels) and DPI.

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    /// Full monitor rect.
    pub rect: RECT,
    /// Work area (excludes taskbar and app bars, including ours).
    pub work: RECT,
    pub scale: f32,
}

impl Monitor {
    pub fn width(&self) -> i32 {
        self.rect.right - self.rect.left
    }
    pub fn height(&self) -> i32 {
        self.rect.bottom - self.rect.top
    }
}

fn from_point(p: POINT, primary: bool) -> Monitor {
    unsafe {
        let h = MonitorFromPoint(p, if primary { MONITOR_DEFAULTTOPRIMARY } else { MONITOR_DEFAULTTONEAREST });
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(h, &mut mi).as_bool() || mi.rcMonitor.right <= mi.rcMonitor.left {
            // Monitor vanished mid-call (display switch): fall back to the
            // primary screen metrics so callers never lay out into a 0x0 rect.
            let w = GetSystemMetrics(SM_CXSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYSCREEN).max(1);
            let r = RECT { left: 0, top: 0, right: w, bottom: h };
            mi.rcMonitor = r;
            mi.rcWork = r;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = if dx == 0 { 1.0 } else { dx as f32 / 96.0 };
        Monitor { rect: mi.rcMonitor, work: mi.rcWork, scale }
    }
}

pub fn primary() -> Monitor {
    from_point(POINT { x: 0, y: 0 }, true)
}

pub fn at(x: i32, y: i32) -> Monitor {
    from_point(POINT { x, y }, false)
}
