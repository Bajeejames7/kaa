//! `Glass`: an empty window whose whole area is DWM acrylic blur, used as a
//! backdrop behind a Surface (pass `glass.hwnd` as the surface's owner so
//! the surface always stays above it). Costs nothing per frame: DWM does it.

use windows::core::{s, w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::Color;

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    gradient: u32,
    animation: u32,
}

#[repr(C)]
struct CompositionData {
    attrib: u32,
    data: *mut core::ffi::c_void,
    size: usize,
}

type SetWca = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;

const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
const WCA_ACCENT_POLICY: u32 = 19;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glass {
    pub hwnd: HWND,
    radius: i32,
}

const CLASS: PCWSTR = w!("kaa_glass");

impl Glass {
    /// `tint` is laid over the blur (its alpha sets how strong). `radius` in
    /// physical px; 0 = square corners.
    pub fn create(tint: Color, radius: i32, x: i32, y: i32, w: i32, h: i32) -> Result<Glass> {
        unsafe {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(glass_proc),
                    hInstance: GetModuleHandleW(None).unwrap().into(),
                    lpszClassName: CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                CLASS,
                w!("kaa glass"),
                WS_POPUP,
                x,
                y,
                w.max(1),
                h.max(1),
                None,
                None,
                GetModuleHandleW(None)?,
                None,
            )?;
            let g = Glass { hwnd, radius };
            g.set_tint(tint);
            // Never draw the native rounded border/shadow; we clip with a region.
            let pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                std::mem::size_of_val(&pref) as u32,
            );
            g.apply_region(w, h);
            Ok(g)
        }
    }

    pub fn set_tint(&self, tint: Color) {
        unsafe {
            let Ok(user32) = LoadLibraryW(w!("user32.dll")) else { return };
            let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return };
            let f: SetWca = std::mem::transmute(f);
            let mut policy = AccentPolicy {
                state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
                flags: 2,
                gradient: tint.abgr(),
                animation: 0,
            };
            let mut data = CompositionData {
                attrib: WCA_ACCENT_POLICY,
                data: &mut policy as *mut _ as *mut _,
                size: std::mem::size_of::<AccentPolicy>(),
            };
            f(self.hwnd, &mut data);
        }
    }

    fn apply_region(&self, w: i32, h: i32) {
        if self.radius <= 0 {
            return;
        }
        unsafe {
            let d = self.radius * 2;
            let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
            SetWindowRgn(self.hwnd, rgn, true);
        }
    }

    pub fn set_bounds_px(&self, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.apply_region(w, h);
    }

    pub fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

unsafe extern "system" fn glass_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
