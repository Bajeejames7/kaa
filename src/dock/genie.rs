//! 60 fps GPU macOS Genie Minimize & Restore effect.
//!
//! Captures a fast screen-DC snapshot of the window before minimising (works on
//! Edge, Terminal, Word, UWP, Electron — zero stall), hides the real window, and
//! renders a 36-slice curved Bezier/cosine genie funnel sliding smoothly into
//! (or emerging back out of) the target dock icon.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
    SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE,
    SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, PostMessageW, SendMessageW, SetWindowLongPtrW, GWL_EXSTYLE,
    WM_APP,
    WS_EX_TRANSPARENT,
};

use crate::app::AppEvent;
use crate::gfx::{self, Painter, Rect};
use crate::monitor;
use crate::surface::{Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps;

const WM_GENIE_START: u32 = WM_APP + 0x520;
/// macOS genie runs ~0.5 s; slightly quicker feels right on a laptop.
const DURATION_SECS: f32 = 0.42;
/// Brief overlap after reverse Genie reaches 100% so the real window is already
/// painted underneath when our topmost snapshot disappears (zero double-pop!).
const HANDOFF_SECS: f32 = 0.09;
/// Slice count adapts to the on-screen height (one strip per ~2.5 DIP) so
/// the funnel edges read as smooth curves, not stair steps.
const MIN_SLICES: usize = 24;
const MAX_SLICES: usize = 220;
/// Cap cached minimized-window snapshots at 4 (each downscaled <= 720px wide = ~0.8 MB).
const MAX_CACHED_SNAPS: usize = 4;
const MAX_SNAP_W: u32 = 720;

fn set_dwm_transitions_disabled(hwnd: HWND, disabled: bool) {
    let val = BOOL(if disabled { 1 } else { 0 });
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &val as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

/// Settle an animation that is being replaced before it finished: re-enable DWM
/// transitions and, for a restore that had not handed off yet, show the real window.
/// Nothing to do when the replacement animates the same window: it owns that state now.
fn finish_abandoned(anim: ActiveGenie, replacement: HWND) {
    if anim.hwnd == replacement {
        return;
    }
    if anim.finish_activate && !anim.activated {
        apps::activate_window(anim.hwnd);
    }
    set_dwm_transitions_disabled(anim.hwnd, false);
}

#[derive(Clone)]
struct Snapshot {
    win_rect_dip: Rect,
    w: u32,
    h: u32,
    pixels: Vec<u8>,
}

struct ActiveGenie {
    hwnd: HWND,
    snap: Snapshot,
    dock_x_dip: f32,
    dock_y_dip: f32,
    reverse: bool,
    elapsed: f32,
    bmp: Option<ID2D1Bitmap1>,
    finish_activate: bool,
    activated: bool,
}

#[derive(Default)]
struct GenieShared {
    pending: Option<ActiveGenie>,
    /// Cached snapshots of minimised windows so clicking them plays the reverse Genie!
    cache: HashMap<isize, Snapshot>,
    /// Pre-captured snapshot taken on mouse-down over a window's native `_` minimize button.
    precap: Option<(HWND, Instant, Snapshot)>,
    /// Tracks windows minimised via `minimize()` (yellow dot / dock icon) so the resulting
    /// `EVENT_SYSTEM_MINIMIZESTART` does not trigger a duplicate Genie animation.
    recent_manual: Option<(HWND, Instant)>,
}

pub struct GenieAnimator {
    surface: Surface,
    shared: Rc<RefCell<GenieShared>>,
}

impl GenieAnimator {
    pub fn create() -> Result<GenieAnimator> {
        let mon = monitor::primary();
        let shared = Rc::new(RefCell::new(GenieShared::default()));
        let view = GenieView { shared: shared.clone(), active: None };
        // Start at 1x1 while idle so we don't hold a 1920x1080 GPU swapchain in RAM!
        // Expands to monitor size only during the 340 ms Genie animation, then shrinks back to 1x1.
        let surface = Surface::create(
            Box::new(view),
            SurfaceOpts { topmost: true, activatable: false, owner: None },
            mon.rect.left,
            mon.rect.top,
            1,
            1,
        )?;
        // Make the animation overlay 100% click-through at all times.
        unsafe {
            let ex = GetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE) as u32 | WS_EX_TRANSPARENT.0;
            SetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE, ex as isize);
        }
        Ok(GenieAnimator { surface, shared })
    }

    /// Capture the window, immediately minimise it, and play the curved Genie funnel into `(dock_x_px, dock_y_px)`.
    pub fn minimize(&self, hwnd: HWND, dock_x_px: i32, dock_y_px: i32) {
        let mon = monitor::primary();
        let s = mon.scale;
        let snap = capture_window_screen(hwnd, &mon);
        if snap.is_some() {
            set_dwm_transitions_disabled(hwnd, true);
        }
        {
            let mut sh = self.shared.borrow_mut();
            sh.recent_manual = Some((hwnd, Instant::now()));
            if let Some((old_h, _, _)) = sh.precap.take() {
                if old_h != hwnd {
                    set_dwm_transitions_disabled(old_h, false);
                }
            }
        }
        let Some(snap) = snap else {
            apps::minimize_window(hwnd);
            return;
        };
        self.start_minimize_with_snap(hwnd, snap, dock_x_px, dock_y_px, &mon, s);
        // Put frame 0 (the full-size snapshot) on screen synchronously before the real
        // window disappears, so there is no blank gap between the window and the funnel.
        self.start_now();
        apps::minimize_window(hwnd);
    }

    /// Deliver the pending animation to the overlay synchronously and render its first frame.
    fn start_now(&self) {
        unsafe {
            let _ = SendMessageW(self.surface.hwnd, WM_GENIE_START, WPARAM(0), LPARAM(0));
            let _ = SendMessageW(self.surface.hwnd, WM_APP + 7, WPARAM(0), LPARAM(0));
        }
    }

    /// Pre-capture a window when the user presses down on its native `_` minimize button,
    /// suppressing DWM's native shrink animation so `on_external_minimize` can play a seamless Genie.
    pub fn precapture(&self, hwnd: HWND) {
        let mon = monitor::primary();
        let snap = capture_window_screen(hwnd, &mon);
        let mut sh = self.shared.borrow_mut();
        if let Some((old_h, _, _)) = sh.precap.take() {
            if old_h != hwnd {
                set_dwm_transitions_disabled(old_h, false);
            }
        }
        if let Some(snap) = snap {
            set_dwm_transitions_disabled(hwnd, true);
            sh.precap = Some((hwnd, Instant::now(), snap));
        }
    }

    /// Restore DWM transitions if a pre-captured click did not end up minimizing the window.
    pub fn expire_precapture(&self) {
        let mut sh = self.shared.borrow_mut();
        if let Some((_, ts, _)) = &sh.precap {
            if ts.elapsed() >= Duration::from_millis(750) {
                if let Some((old_h, _, _)) = sh.precap.take() {
                    set_dwm_transitions_disabled(old_h, false);
                }
            }
        }
    }

    /// Called when Windows notifies `EVENT_SYSTEM_MINIMIZESTART` for a window minimized
    /// via its native `_` button (or keyboard shortcut).
    pub fn on_external_minimize(&self, hwnd: HWND, dock_x_px: i32, dock_y_px: i32) {
        let mon = monitor::primary();
        let s = mon.scale;
        let precap_snap = {
            let mut sh = self.shared.borrow_mut();
            if let Some((mh, ts)) = sh.recent_manual {
                if mh == hwnd && ts.elapsed() < Duration::from_millis(700) {
                    return;
                }
            }
            match sh.precap.take() {
                Some((ph, ts, snap)) if ph == hwnd && ts.elapsed() < Duration::from_millis(1600) => Some(snap),
                Some((ph, _, _)) => {
                    set_dwm_transitions_disabled(ph, false);
                    None
                }
                None => None,
            }
        };
        let Some(snap) = precap_snap.or_else(|| capture_window_screen(hwnd, &mon)) else {
            return;
        };
        self.start_minimize_with_snap(hwnd, snap, dock_x_px, dock_y_px, &mon, s);
        self.start_now();
    }

    fn start_minimize_with_snap(
        &self,
        hwnd: HWND,
        snap: Snapshot,
        dock_x_px: i32,
        dock_y_px: i32,
        mon: &monitor::Monitor,
        s: f32,
    ) {
        {
            let mut sh = self.shared.borrow_mut();
            // Prune snapshots of windows that were already closed or restored to keep RAM tiny.
            sh.cache.retain(|&raw_h, _| unsafe {
                let h = HWND(raw_h as *mut _);
                IsWindow(h).as_bool() && IsIconic(h).as_bool()
            });
            if sh.cache.len() >= MAX_CACHED_SNAPS {
                if let Some(&old_k) = sh.cache.keys().next() {
                    sh.cache.remove(&old_k);
                }
            }
            sh.cache.insert(hwnd.0 as isize, snap.clone());
            let prev = sh.pending.replace(ActiveGenie {
                hwnd,
                snap,
                dock_x_dip: (dock_x_px - mon.rect.left) as f32 / s,
                dock_y_dip: (dock_y_px - mon.rect.top) as f32 / s,
                reverse: false,
                elapsed: 0.0,
                bmp: None,
                finish_activate: false,
                activated: false,
            });
            drop(sh);
            if let Some(old) = prev {
                finish_abandoned(old, hwnd);
            }
        }
        unsafe {
            let _ = PostMessageW(self.surface.hwnd, WM_GENIE_START, WPARAM(0), LPARAM(0));
        }
    }

    /// Play reverse Genie emerging out of `(dock_x_px, dock_y_px)` if a snapshot is cached, then activate the window.
    /// Falls back cleanly to direct `apps::activate_window` if no snapshot is cached.
    pub fn restore(&self, hwnd: HWND, dock_x_px: i32, dock_y_px: i32) {
        let snap = self.shared.borrow_mut().cache.remove(&(hwnd.0 as isize));
        let is_min = unsafe { IsWindow(hwnd).as_bool() && IsIconic(hwnd).as_bool() };
        let Some(snap) = snap.filter(|_| is_min) else {
            apps::activate_window(hwnd);
            return;
        };

        let mon = monitor::primary();
        let s = mon.scale;
        let prev = self.shared.borrow_mut().pending.replace(ActiveGenie {
            hwnd,
            snap,
            dock_x_dip: (dock_x_px - mon.rect.left) as f32 / s,
            dock_y_dip: (dock_y_px - mon.rect.top) as f32 / s,
            reverse: true,
            elapsed: 0.0,
            bmp: None,
            finish_activate: true,
            activated: false,
        });
        if let Some(old) = prev {
            finish_abandoned(old, hwnd);
        }
        unsafe {
            let _ = PostMessageW(self.surface.hwnd, WM_GENIE_START, WPARAM(0), LPARAM(0));
        }
    }
}

struct GenieView {
    shared: Rc<RefCell<GenieShared>>,
    active: Option<ActiveGenie>,
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl View for GenieView {
    fn paint(&mut self, p: &mut Painter) {
        let Some(anim) = &mut self.active else { return };
        if anim.bmp.is_none() {
            anim.bmp = gfx::bitmap_from_bgra(p.ctx, anim.snap.w, anim.snap.h, &anim.snap.pixels).ok();
        }
        let Some(bmp) = &anim.bmp else { return };

        let raw_p = (anim.elapsed / DURATION_SECS).clamp(0.0, 1.0);
        // For minimise: 0 -> 1; for restore: 1 -> 0!
        let prog = if anim.reverse { 1.0 - raw_p } else { raw_p };

        let wr = anim.snap.win_rect_dip;
        let dx = anim.dock_x_dip;
        let dy = anim.dock_y_dip;

        // Phase 1: bottom edge slides into dock quickly; Phase 2: top edge follows down the curved funnel!
        let bot_t = smoothstep(prog / 0.62);
        let top_t = smoothstep((prog - 0.22) / 0.78);
        let funnel_strength = smoothstep(prog / 0.45);

        let cur_top = wr.y + (dy - wr.y) * top_t;
        let cur_bot = wr.bottom() + (dy - wr.bottom()) * bot_t;
        let cur_h = (cur_bot - cur_top).max(1.0);

        // Fade only in the last 6% right as the tip enters the dock icon.
        let alpha = if prog > 0.94 { (1.0 - (prog - 0.94) / 0.06).clamp(0.0, 1.0) } else { 1.0 };

        let src_w = anim.snap.w as f32;
        let src_h = anim.snap.h as f32;
        let slices = ((cur_h / 2.5).ceil() as usize).clamp(MIN_SLICES, MAX_SLICES);
        let slice_src_h = src_h / slices as f32;
        let total_drop = (dy - wr.y).max(1.0);
        let neck_half = 12.0 * (1.0 - prog * 0.65);

        for i in 0..slices {
            let f0 = i as f32 / slices as f32;
            let f1 = (i + 1) as f32 / slices as f32;
            let y0 = cur_top + cur_h * f0;
            let y1 = cur_top + cur_h * f1;
            if y1 <= y0 {
                continue;
            }

            // Iconic macOS S-curve funnel: pinch left & right edges smoothly toward the dock icon!
            let y_mid = (y0 + y1) * 0.5;
            let drop_frac = ((y_mid - wr.y) / total_drop).clamp(0.0, 1.0);
            let curve = smoothstep(drop_frac) * funnel_strength;

            let left = wr.x + ((dx - neck_half) - wr.x) * curve;
            let right = wr.right() + ((dx + neck_half) - wr.right()) * curve;
            let sw = (right - left).max(1.0);

            // Tiny 0.5 DIP vertical overlap avoids subpixel hairline seams between slices.
            let dst = Rect::new(left, y0, sw, (y1 - y0) + 0.6);
            let src = Rect::new(0.0, f0 * src_h, src_w, slice_src_h);
            p.image_src(bmp, dst, src, alpha);
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Raw { msg, .. } if *msg == WM_GENIE_START => {
                let next = self.shared.borrow_mut().pending.take();
                if let Some(next) = next {
                    let mon = monitor::primary();
                    cx.set_bounds_px(mon.rect.left, mon.rect.top, mon.width(), mon.height());
                    let new_hwnd = next.hwnd;
                    if let Some(old) = self.active.replace(next) {
                        finish_abandoned(old, new_hwnd);
                    }
                    cx.show(false);
                    cx.animate();
                    cx.invalidate();
                }
            }
            Event::Tick { dt } => {
                let mut restore_dwm_hwnd: Option<HWND> = None;
                let mut finished = false;
                if let Some(anim) = &mut self.active {
                    anim.elapsed += *dt;
                    // On reverse Genie restore: silently restore the real window BEHIND our
                    // topmost Genie overlay right as the funnel lands (with DWM transitions off),
                    // then hold 90ms at 100% size before hiding the overlay -> ONE seamless pop!
                    if anim.finish_activate && !anim.activated && anim.elapsed >= DURATION_SECS - 0.06 {
                        anim.activated = true;
                        set_dwm_transitions_disabled(anim.hwnd, true);
                        apps::activate_window(anim.hwnd);
                    }
                    let total_dur = if anim.finish_activate { DURATION_SECS + HANDOFF_SECS } else { DURATION_SECS };
                    if anim.elapsed >= total_dur {
                        finished = true;
                        restore_dwm_hwnd = Some(anim.hwnd);
                    }
                }
                if finished {
                    self.active = None;
                    cx.hide();
                    let mon = monitor::primary();
                    cx.set_bounds_px(mon.rect.left, mon.rect.top, 1, 1);
                    cx.stop_animating();
                    if let Some(h) = restore_dwm_hwnd {
                        set_dwm_transitions_disabled(h, false);
                    }
                } else {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::GraphicsReset) => {
                if let Some(a) = &mut self.active {
                    a.bmp = None;
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                // Cached snapshots hold DIP rects for the old layout: drop them.
                self.shared.borrow_mut().cache.clear();
                if self.active.is_some() {
                    let mon = monitor::primary();
                    cx.set_bounds_px(mon.rect.left, mon.rect.top, mon.width(), mon.height());
                }
            }
            _ => {}
        }
    }
}

/// Fast screen-DC BitBlt capture of the window's visible DWM bounds (downscaled to
/// max 960px wide so GPU upload is <2ms and uses minimal RAM).
fn capture_window_screen(hwnd: HWND, mon: &monitor::Monitor) -> Option<Snapshot> {
    unsafe {
        if !IsWindow(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            GetWindowRect(hwnd, &mut r).ok()?;
        }
        // Clamp to primary monitor.
        let left = r.left.max(mon.rect.left);
        let top = r.top.max(mon.rect.top);
        let right = r.right.min(mon.rect.right);
        let bottom = r.bottom.min(mon.rect.bottom);
        if right <= left || bottom <= top {
            return None;
        }
        let src_w = (right - left) as u32;
        let src_h = (bottom - top) as u32;
        if src_w < 40 || src_h < 40 {
            return None;
        }
        // Downscale wide captures to <= 720px wide (up to 10x less RAM & GPU upload time!).
        let (w, h) = if src_w > MAX_SNAP_W {
            let dh = ((src_h as u64 * MAX_SNAP_W as u64) / src_w as u64).max(40) as u32;
            (MAX_SNAP_W, dh)
        } else {
            (src_w, src_h)
        };

        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }
        let hbm = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
        if hbm.is_invalid() {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, hbm);
        let ok = if w == src_w && h == src_h {
            BitBlt(mem_dc, 0, 0, w as i32, h as i32, screen_dc, left, top, SRCCOPY).is_ok()
        } else {
            SetStretchBltMode(mem_dc, HALFTONE);
            StretchBlt(
                mem_dc,
                0,
                0,
                w as i32,
                h as i32,
                screen_dc,
                left,
                top,
                src_w as i32,
                src_h as i32,
                SRCCOPY,
            )
            .as_bool()
        };
        let _ = SelectObject(mem_dc, old);
        let _ = ReleaseDC(None, screen_dc);

        if !ok {
            let _ = DeleteObject(hbm);
            let _ = DeleteDC(mem_dc);
            return None;
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(mem_dc, hbm, 0, h, Some(px.as_mut_ptr() as *mut _), &mut bmi, DIB_RGB_COLORS);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(mem_dc);
        if lines == 0 {
            return None;
        }
        // Screen DC pixels are opaque BGRX; set alpha = 255 for premultiplied Direct2D bitmap.
        for chunk in px.chunks_exact_mut(4) {
            chunk[3] = 255;
        }

        let s = mon.scale;
        Some(Snapshot {
            win_rect_dip: Rect::new(
                (left - mon.rect.left) as f32 / s,
                (top - mon.rect.top) as f32 / s,
                src_w as f32 / s,
                src_h as f32 / s,
            ),
            w,
            h,
            pixels: px,
        })
    }
}
