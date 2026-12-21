//! macOS traffic lights drawn over the focused window's own `_ □ ✕` caption buttons.
//!
//! Windows never lets one process restyle another's caption buttons without code
//! injection, so this is a single no-activate overlay that sits just above the
//! foreground window, covers its native button strip with the title bar's own
//! colour, and draws red / yellow / green orbs that close, Genie-minimize and zoom it.
//!
//! - Button strip from `DWMWA_CAPTION_BUTTON_BOUNDS`; apps that draw their own
//!   caption and report nothing (UWP frames) get a 138 x 32 DIP fallback.
//! - Follows the window with an out-of-context `EVENT_OBJECT_LOCATIONCHANGE` hook
//!   scoped to that window's process; moves with it during a drag (`MOVESIZESTART..END` only
//!   defer colour sampling to the drop), hides on minimize, in fullscreen and while a kaa popup has focus.
//! - Idle cost is zero: no timers run while nothing moves.

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CAPTION_BUTTON_BOUNDS, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC, CLR_INVALID};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsZoomed, IsWindowVisible, PostMessageW,
    SetWindowPos, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GWL_EXSTYLE,
    GWL_STYLE, HWND_TOPMOST, OBJID_WINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WS_CAPTION, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
};

use crate::app::AppEvent;
use crate::gfx::{Color, Painter, Rect};
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps;

const WM_WL_MOVED: u32 = WM_APP + 0x3A0;
const WM_WL_DRAG: u32 = WM_APP + 0x3A1;
const WM_WL_ZORDER: u32 = WM_APP + 0x3A2;
const TIMER_RESAMPLE: usize = 81;

const DOT_R: f32 = 6.0;
const DOT_GAP: f32 = 20.0;
const FALLBACK_W: f32 = 138.0;
const FALLBACK_H: f32 = 32.0;

static OVERLAY: AtomicIsize = AtomicIsize::new(0);
static TARGET: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Light {
    Close,
    Minimize,
    Zoom,
}

struct WindowLightsView {
    target: Option<HWND>,
    loc_hook: Option<HWINEVENTHOOK>,
    dragging: bool,
    shown: bool,
    bg: Color,
    can_min: bool,
    can_zoom: bool,
    /// Maximized windows have square corners and no border to leave visible.
    zoomed: bool,
    hover: bool,
    /// Second, later caption sample still pending (DWM's maximize/restore animation
    /// lags the real window rect by ~250 ms).
    resample_again: bool,
    pressed: Option<Light>,
    last_bounds: (i32, i32, i32, i32),
}

pub fn create() -> Result<Surface> {
    let view = WindowLightsView {
        target: None,
        loc_hook: None,
        dragging: false,
        shown: false,
        bg: Color::hex(0x202020),
        can_min: true,
        can_zoom: true,
        zoomed: false,
        hover: false,
        resample_again: false,
        pressed: None,
        last_bounds: (0, 0, 0, 0),
    };
    let surface =
        Surface::create(Box::new(view), SurfaceOpts { topmost: true, activatable: false, owner: None }, 0, 0, 1, 1)?;
    OVERLAY.store(surface.hwnd.0 as isize, Ordering::Release);
    unsafe {
        // Drag start/end for every window (cheap, rare events).
        SetWinEventHook(
            EVENT_SYSTEM_MOVESIZESTART,
            EVENT_SYSTEM_MOVESIZEEND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let _ = PostMessageW(surface.hwnd, WM_WL_MOVED, WPARAM(0), LPARAM(0));
    }
    Ok(surface)
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let target = TARGET.load(Ordering::Acquire);
    let overlay = OVERLAY.load(Ordering::Acquire);
    if overlay == 0 || target == 0 || hwnd.0 as isize != target {
        return;
    }
    let overlay = HWND(overlay as *mut _);
    match event {
        EVENT_OBJECT_LOCATIONCHANGE if id_object == OBJID_WINDOW.0 && id_child == 0 => {
            let _ = PostMessageW(overlay, WM_WL_MOVED, WPARAM(0), LPARAM(0));
        }
        EVENT_SYSTEM_MOVESIZESTART => {
            let _ = PostMessageW(overlay, WM_WL_DRAG, WPARAM(1), LPARAM(0));
        }
        EVENT_SYSTEM_MOVESIZEEND => {
            let _ = PostMessageW(overlay, WM_WL_DRAG, WPARAM(0), LPARAM(0));
        }
        _ => {}
    }
}

/// Screen-pixel rect of `hwnd`'s caption button strip, or `None` if it has no usable caption.
unsafe fn button_strip(hwnd: HWND, scale: f32) -> Option<RECT> {
    let mut wr = RECT::default();
    GetWindowRect(hwnd, &mut wr).ok()?;
    let mut fr = RECT::default();
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut fr as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_err()
    {
        fr = wr;
    }
    let mut b = RECT::default();
    let ok = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_BUTTON_BOUNDS,
        &mut b as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok();
    let r = if ok && b.right - b.left > 20 && b.bottom - b.top > 10 {
        // Bounds are relative to the window rect.
        RECT { left: wr.left + b.left, top: wr.top + b.top, right: wr.left + b.right, bottom: wr.top + b.bottom }
    } else {
        RECT {
            left: fr.right - (FALLBACK_W * scale).round() as i32,
            top: fr.top,
            right: fr.right,
            bottom: fr.top + (FALLBACK_H * scale).round() as i32,
        }
    };
    // Never paint outside the visible frame (the DWM rect includes invisible resize borders).
    let r = RECT { left: r.left.max(fr.left), top: r.top.max(fr.top), right: r.right.min(fr.right), bottom: r.bottom };
    (r.right - r.left > 20 && r.bottom - r.top > 10).then_some(r)
}

/// The title bar colour just left of the button strip, so the cover blends in.
unsafe fn sample_caption(r: &RECT) -> Option<Color> {
    let dc = GetDC(None);
    if dc.is_invalid() {
        return None;
    }
    let y = (r.top + r.bottom) / 2;
    let c = GetPixel(dc, r.left - 4, y);
    ReleaseDC(None, dc);
    if c.0 == CLR_INVALID {
        return None;
    }
    let (rr, gg, bb) = (c.0 & 0xFF, (c.0 >> 8) & 0xFF, (c.0 >> 16) & 0xFF);
    Some(Color::hex((rr << 16) | (gg << 8) | bb))
}

unsafe fn eligible(hwnd: HWND) -> bool {
    if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return false;
    }
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    style & WS_CAPTION.0 == WS_CAPTION.0 && style & WS_SYSMENU.0 != 0 && ex & WS_EX_TOOLWINDOW.0 == 0
}

impl WindowLightsView {
    fn retarget(&mut self, next: Option<HWND>) {
        if next == self.target {
            return;
        }
        if let Some(h) = self.loc_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        self.target = next;
        self.dragging = false;
        TARGET.store(next.map_or(0, |h| h.0 as isize), Ordering::Release);
        if let Some(h) = next {
            unsafe {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let hook = SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(win_event_proc),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                if !hook.is_invalid() {
                    self.loc_hook = Some(hook);
                }
                let style = GetWindowLongW(h, GWL_STYLE) as u32;
                self.can_min = style & WS_MINIMIZEBOX.0 != 0;
                self.can_zoom = style & WS_MAXIMIZEBOX.0 != 0;
            }
        }
    }

    fn hide(&mut self, cx: &mut Ctx) {
        if self.shown {
            self.shown = false;
            self.hover = false;
            self.pressed = None;
            cx.hide();
        }
    }

    /// Re-read the target's caption strip and move / show / hide the overlay.
    fn sync(&mut self, cx: &mut Ctx) {
        let Some(t) = self.target else { return self.hide(cx) };
        if !unsafe { eligible(t) } || apps::is_foreground_fullscreen() {
            return self.hide(cx);
        }
        let Some(r) = (unsafe { button_strip(t, cx.scale()) }) else { return self.hide(cx) };
        let bounds = (r.left, r.top, r.right - r.left, r.bottom - r.top);
        let zoomed = unsafe { IsZoomed(t).as_bool() };
        if zoomed != self.zoomed {
            self.zoomed = zoomed;
            cx.invalidate();
        }
        if bounds == self.last_bounds && self.shown {
            return;
        }
        let resized = (bounds.2, bounds.3) != (self.last_bounds.2, self.last_bounds.3);
        self.last_bounds = bounds;
        cx.set_bounds_px(bounds.0, bounds.1, bounds.2, bounds.3);
        if self.dragging && self.shown {
            // Mid-drag: only move. The composed content and z-order stay valid, and the
            // caption colour is re-read once the drag ends.
            return;
        }
        if let Some(c) = unsafe { sample_caption(&r) } {
            self.bg = c;
        }
        if !self.shown {
            self.shown = true;
            cx.show(false);
        }
        if resized || !self.dragging {
            cx.invalidate();
        }
        // The app may repaint its caption a moment after moving: sample once more.
        self.resample_again = true;
        cx.set_timer(TIMER_RESAMPLE, 140);
        unsafe {
            let _ = PostMessageW(cx.hwnd(), WM_WL_ZORDER, WPARAM(0), LPARAM(0));
        }
    }

    fn centers(w: f32, h: f32) -> [(Light, f32, f32); 3] {
        let mid = w / 2.0;
        let cy = h / 2.0;
        [(Light::Close, mid - DOT_GAP, cy), (Light::Minimize, mid, cy), (Light::Zoom, mid + DOT_GAP, cy)]
    }

    fn hit(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Light> {
        Self::centers(w, h)
            .into_iter()
            .find(|&(_, cx, cy)| (x - cx).hypot(y - cy) <= DOT_R + 4.0)
            .map(|(l, _, _)| l)
            .filter(|l| match l {
                Light::Minimize => self.can_min,
                Light::Zoom => self.can_zoom,
                Light::Close => true,
            })
    }

    fn trigger(&mut self, light: Light) {
        let Some(t) = self.target else { return };
        match light {
            Light::Close => apps::close_window(t),
            Light::Minimize => crate::dock::genie_minimize(t),
            Light::Zoom => apps::toggle_maximize(t),
        }
    }
}

impl View for WindowLightsView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        // Opaque cover in the title bar's own colour hides the native buttons. A normal
        // Windows 11 window keeps its 1 px DWM border and 8 DIP rounded corner visible.
        if self.zoomed {
            p.fill_rect(Rect::new(0.0, 0.0, w, h), self.bg);
        } else {
            let (inset, r) = (1.0, 7.0);
            p.fill_rect(Rect::new(0.0, inset, w - inset - r, h - inset), self.bg);
            // Rounded rect taller than the surface: only its top corners show, and the
            // left one is hidden under the plain fill.
            p.fill_rrect(Rect::new(w - inset - 2.0 * r, inset, 2.0 * r, h + 2.0 * r), r, self.bg);
            p.fill_rect(Rect::new(w - inset - 2.0 * r, inset + r, 2.0 * r, h), self.bg);
        }
        let specs = [
            (Light::Close, Color::hex(0xFF5F57), Color::hex(0xE0443E), Color::hex(0x4D0000), true),
            (Light::Minimize, Color::hex(0xFEBC2E), Color::hex(0xD89E24), Color::hex(0x694200), self.can_min),
            (Light::Zoom, Color::hex(0x28C840), Color::hex(0x1AAB29), Color::hex(0x004D0F), self.can_zoom),
        ];
        for ((light, cx, cy), (_, fill, rim, ink, enabled)) in Self::centers(w, h).into_iter().zip(specs) {
            if !enabled {
                p.fill_circle(cx, cy, DOT_R, Color::hexa(0x808080, 0.35));
                continue;
            }
            let c = if self.pressed == Some(light) { fill.lerp(Color::BLACK, 0.22) } else { fill };
            p.fill_circle(cx, cy, DOT_R, c);
            p.stroke_circle(cx, cy, DOT_R - 0.35, 0.75, rim.alpha(0.85));
            if self.hover {
                let ink = ink.alpha(0.88);
                match light {
                    Light::Close => {
                        let d = 2.6;
                        p.line(cx - d, cy - d, cx + d, cy + d, 1.35, ink);
                        p.line(cx + d, cy - d, cx - d, cy + d, 1.35, ink);
                    }
                    Light::Minimize => p.line(cx - 3.2, cy, cx + 3.2, cy, 1.45, ink),
                    Light::Zoom => {
                        p.line(cx - 3.0, cy, cx + 3.0, cy, 1.35, ink);
                        p.line(cx, cy - 3.0, cx, cy + 3.0, 1.35, ink);
                    }
                }
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Raw { msg, wparam, .. } if *msg == WM_WL_MOVED => {
                if self.target.is_none() {
                    self.retarget(apps::foreground_app_hwnd());
                }
                self.sync(cx);
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_WL_DRAG => {
                self.dragging = *wparam == 1;
                if !self.dragging {
                    // Drop: force a full refresh (colour, z-order) at the final spot.
                    self.last_bounds = (0, 0, 0, 0);
                }
                self.sync(cx);
            }
            Event::Raw { msg, .. } if *msg == WM_WL_ZORDER => {
                // Windows refuses to raise a background process's normal window above the
                // foreground one, so the overlay lives in the topmost band. It only ever tracks
                // the foreground window, so nothing else can sit between them.
                if self.shown {
                    unsafe {
                        let _ = SetWindowPos(cx.hwnd(), HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    }
                }
            }
            Event::Timer(TIMER_RESAMPLE) => {
                cx.kill_timer(TIMER_RESAMPLE);
                if std::mem::take(&mut self.resample_again) {
                    cx.set_timer(TIMER_RESAMPLE, 380);
                }
                if self.shown {
                    let (x, y, w, h) = self.last_bounds;
                    let r = RECT { left: x, top: y, right: x + w, bottom: y + h };
                    if let Some(c) = unsafe { sample_caption(&r) } {
                        if c != self.bg {
                            self.bg = c;
                            cx.invalidate();
                        }
                    }
                }
            }
            Event::App(AppEvent::StatusChanged) | Event::App(AppEvent::DisplayChanged) | Event::App(AppEvent::Resumed) => {
                let next = match apps::foreground_app_hwnd() {
                    Some(h) if unsafe { eligible(h) } => Some(h),
                    // Clicking a kaa surface (no-activate) leaves the target focused; a kaa popup
                    // taking focus hides the lights.
                    _ => None,
                };
                self.retarget(next);
                self.sync(cx);
            }
            Event::MouseMove { .. } => {
                if !self.hover {
                    self.hover = true;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover || self.pressed.is_some() {
                    self.hover = false;
                    self.pressed = None;
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                let (w, h) = cx.size();
                self.pressed = self.hit(w, h, *x, *y);
                cx.invalidate();
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, h) = cx.size();
                let hit = self.hit(w, h, *x, *y);
                if let (Some(l), Some(p)) = (hit, self.pressed.take()) {
                    if l == p {
                        self.trigger(l);
                    }
                }
                cx.invalidate();
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
