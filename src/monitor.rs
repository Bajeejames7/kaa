//! Monitor geometry (physical pixels) and DPI.

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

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
        let _ = GetMonitorInfoW(h, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Monitor { rect: mi.rcMonitor, work: mi.rcWork, scale: dx as f32 / 96.0 }
    }
}

pub fn primary() -> Monitor {
    from_point(POINT { x: 0, y: 0 }, true)
}

pub fn at(x: i32, y: i32) -> Monitor {
    from_point(POINT { x, y }, false)
}
