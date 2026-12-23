//! macOS traffic lights drawn over every open window's own `_ □ ✕` caption buttons.
//!
//! Windows never lets one process restyle another's caption buttons without code
//! injection, so each eligible window gets a small no-activate overlay stacked
//! directly above it (inserted right after the window that precedes it in z-order),
//! covering the native button strip with the title bar's own colour and drawing
//! red / yellow / green orbs that close, Genie-minimize and zoom it. Inactive windows
//! show grey orbs that light up on hover, like macOS.
//!
//! - Button strip from `DWMWA_CAPTION_BUTTON_BOUNDS`; apps that draw their own caption
//!   and report nothing (UWP frames) get a 138 x 32 DIP fallback.
//! - A hidden controller window owns a pool of overlays. Global hooks (foreground,
//!   show/hide/destroy, minimize, cloak, move/size) trigger a coalesced rescan; per-process
//!   `EVENT_OBJECT_LOCATIONCHANGE` hooks move overlays with their windows, including mid-drag.
//! - Idle cost is zero: nothing runs while no window changes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::Result;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_CAPTION_BUTTON_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC, CLR_INVALID};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetCursorPos, HTCAPTION, WM_NCLBUTTONDOWN, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible, IsZoomed, PostMessageW, SetWindowLongPtrW, SetWindowPos, WindowFromPoint, EVENT_OBJECT_CLOAKED,
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER, EVENT_OBJECT_UNCLOAKED,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GA_ROOT,
    GWL_EXSTYLE, GWL_STYLE, GW_HWNDPREV, GWLP_HWNDPARENT, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, OBJID_WINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WS_CAPTION,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_SYSMENU,
};

use crate::app::AppEvent;
use crate::gfx::{Color, Painter, Rect};
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{apps, foreground};

const WM_WL_MOVED: u32 = WM_APP + 0x3A0;
const WM_WL_DRAG: u32 = WM_APP + 0x3A1;
const WM_WL_RESCAN: u32 = WM_APP + 0x3A2;
const TIMER_RESAMPLE: usize = 81;
const TIMER_ANIM: usize = 82;
/// DWM's maximize / restore animation: the window rect is final at once, but the
/// picture keeps morphing this long, so the overlay waits it out hidden.
const ANIM_MS: u32 = 260;

const MAX_SLOTS: usize = 12;
const DOT_R: f32 = 6.0;
const DOT_GAP: f32 = 20.0;
const FALLBACK_W: f32 = 138.0;
const FALLBACK_H: f32 = 32.0;

static CONTROLLER: AtomicIsize = AtomicIsize::new(0);
static RESCAN_PENDING: AtomicBool = AtomicBool::new(false);
/// Window being zoomed by its green light with DWM animation off: no need to hide.
static INSTANT_ZOOM: AtomicIsize = AtomicIsize::new(0);
/// Foreground window that is fullscreen and therefore has no overlay. Its process keeps
/// its location hook so leaving fullscreen triggers a rescan and the lights come back.
static FULLSCREEN: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// (window, its overlay) pairs as raw HWNDs, read by the hook callback.
    static TRACKED: RefCell<Vec<(isize, isize)>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Light {
    Close,
    Minimize,
    Zoom,
}

/// State one overlay shares with the controller.
struct Shared {
    target: HWND,
    bg: Color,
    active: bool,
    zoomed: bool,
    can_min: bool,
    can_zoom: bool,
}

struct LightView {
    st: Rc<RefCell<Shared>>,
    hover: bool,
    pressed: Option<Light>,
}

struct Slot {
    surface: Surface,
    st: Rc<RefCell<Shared>>,
    shown: bool,
    bounds: (i32, i32, i32, i32),
    /// Hidden while DWM animates a maximize / restore.
    animating: bool,
}

struct Controller {
    enabled: bool,
    slots: Vec<Slot>,
    pid_hooks: HashMap<u32, HWINEVENTHOOK>,
    dragging: Option<HWND>,
    resample_again: bool,
}

pub fn create(enabled: bool) -> Result<Surface> {
    let ctl = Controller { enabled, slots: Vec::new(), pid_hooks: HashMap::new(), dragging: None, resample_again: false };
    // Hidden 1x1 message sink; never shown.
    let surface =
        Surface::create(Box::new(ctl), SurfaceOpts { topmost: false, activatable: false, owner: None }, 0, 0, 1, 1)?;
    CONTROLLER.store(surface.hwnd.0 as isize, Ordering::Release);
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    unsafe {
        for (lo, hi) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            // Apps raise themselves on click (WhatsApp, WinUI) without any focus change.
            (EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER),
        ] {
            SetWinEventHook(lo, hi, None, Some(win_event_proc), 0, 0, flags);
        }
        if enabled {
            let _ = PostMessageW(surface.hwnd, WM_WL_RESCAN, WPARAM(0), LPARAM(0));
        }
    }
    Ok(surface)
}

fn post_controller(msg: u32, wparam: usize) {
    let c = CONTROLLER.load(Ordering::Acquire);
    if c != 0 {
        unsafe {
            let _ = PostMessageW(HWND(c as *mut _), msg, WPARAM(wparam), LPARAM(0));
        }
    }
}

fn request_rescan() {
    if !RESCAN_PENDING.swap(true, Ordering::AcqRel) {
        post_controller(WM_WL_RESCAN, 0);
    }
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
    if hwnd.is_invalid() {
        return;
    }
    // Out-of-context hooks run on our own thread, so restack right here: a posted
    // message would let the app's native buttons flash for a frame.
    if event == EVENT_OBJECT_REORDER || event == EVENT_SYSTEM_FOREGROUND {
        if let Some(overlay) = overlay_of(hwnd) {
            place_above(overlay, hwnd);
        }
        if event == EVENT_OBJECT_REORDER {
            return;
        }
    }
    if id_object != OBJID_WINDOW.0 || id_child != 0 {
        return;
    }
    match event {
        EVENT_OBJECT_LOCATIONCHANGE => {
            if overlay_of(hwnd).is_some() || FULLSCREEN.load(Ordering::Acquire) == hwnd.0 as isize {
                post_controller(WM_WL_MOVED, hwnd.0 as usize);
            }
        }
        EVENT_SYSTEM_MOVESIZESTART => post_controller(WM_WL_DRAG, hwnd.0 as usize),
        EVENT_SYSTEM_MOVESIZEEND => post_controller(WM_WL_DRAG, 0),
        _ => {
            if GetAncestor(hwnd, GA_ROOT) == hwnd {
                request_rescan();
            }
        }
    }
}

fn overlay_of(target: HWND) -> Option<HWND> {
    let raw = target.0 as isize;
    TRACKED.with(|t| t.borrow().iter().find(|(w, _)| *w == raw).map(|&(_, o)| HWND(o as *mut _)))
}

/// Screen-pixel rect of `hwnd`'s caption button strip, or `None` if it has no usable caption.
unsafe fn button_strip(hwnd: HWND) -> Option<RECT> {
    let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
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
    // Never paint outside the visible frame (the window rect includes invisible resize borders).
    let r = RECT { left: r.left.max(fr.left), top: r.top.max(fr.top), right: r.right.min(fr.right), bottom: r.bottom };
    (r.right - r.left > 20 && r.bottom - r.top > 10).then_some(r)
}

/// The title bar colour just left of the button strip, so the cover blends in.
unsafe fn sample_caption(target: HWND, r: (i32, i32, i32, i32)) -> Option<Color> {
    // Another window (or one of the app's own popups) covering that spot would give a
    // foreign colour: keep the last good one instead.
    let pt = POINT { x: r.0 - 4, y: r.1 + r.3 / 2 };
    if GetAncestor(WindowFromPoint(pt), GA_ROOT) != target {
        return None;
    }
    let dc = GetDC(None);
    if dc.is_invalid() {
        return None;
    }
    let c = GetPixel(dc, pt.x, pt.y);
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
    if style & WS_CAPTION.0 != WS_CAPTION.0 || style & WS_SYSMENU.0 == 0 || ex & WS_EX_TOOLWINDOW.0 != 0 {
        return false;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    // Windows on other virtual desktops and parked UWP frames are cloaked.
    let mut cloaked: u32 = 0;
    let _ = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        std::mem::size_of::<u32>() as u32,
    );
    cloaked == 0
}

unsafe extern "system" fn collect_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    let out = &mut *(lp.0 as *mut Vec<HWND>);
    if eligible(hwnd) {
        out.push(hwnd);
    }
    BOOL::from(out.len() < MAX_SLOTS)
}

unsafe fn is_topmost(hwnd: HWND) -> bool {
    GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0
}

/// Fallback for the rare raise that slips past ownership: stack `overlay` directly above
/// `target`, right after whatever precedes it. The overlay only joins the topmost band when
/// its target is topmost; for a normal window that is the top of the normal band, the
/// overlay is demoted and put at the top of the normal band instead of after a topmost
/// window (which would make it float over every other app).
unsafe fn place_above(overlay: HWND, target: HWND) {
    let prev = GetWindow(target, GW_HWNDPREV).unwrap_or_default();
    let target_top = is_topmost(target);
    let overlay_top = is_topmost(overlay);
    if prev == overlay && target_top == overlay_top {
        return;
    }
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    if target_top {
        let after = if prev.is_invalid() || prev == overlay { HWND_TOPMOST } else { prev };
        let _ = SetWindowPos(overlay, after, 0, 0, 0, 0, flags);
        return;
    }
    if overlay_top {
        let _ = SetWindowPos(overlay, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
    }
    let after = if prev.is_invalid() || prev == overlay || is_topmost(prev) { HWND_TOP } else { prev };
    let _ = SetWindowPos(overlay, after, 0, 0, 0, 0, flags);
}

/// What the foreground means for which overlay is lit:
/// `Some(Some(w))` app window `w`, `Some(None)` grey everything (desktop, kaa Finder /
/// Settings), `None` keep the current state (kaa popups, the taskbar).
unsafe fn lit_target(fg: HWND) -> Option<Option<HWND>> {
    if fg.is_invalid() {
        return Some(None);
    }
    if apps::foreground_app_hwnd().is_some() {
        return Some(Some(fg));
    }
    if foreground::kaa_app_name(fg).is_some() {
        return Some(None);
    }
    let mut buf = [0u16; 64];
    let n = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(fg, &mut buf);
    let class = if n > 0 { String::from_utf16_lossy(&buf[..n as usize]) } else { String::new() };
    if class == "Progman" || class == "WorkerW" {
        return Some(None);
    }
    None
}

impl Controller {
    fn slot_of(&self, target: HWND) -> Option<usize> {
        self.slots.iter().position(|s| s.shown && s.st.borrow().target == target)
    }

    fn free_slot(&mut self) -> Option<usize> {
        if let Some(i) = self.slots.iter().position(|s| !s.shown && s.st.borrow().target.is_invalid()) {
            return Some(i);
        }
        if self.slots.len() >= MAX_SLOTS {
            return None;
        }
        let st = Rc::new(RefCell::new(Shared {
            target: HWND::default(),
            bg: Color::hex(0x202020),
            active: false,
            zoomed: false,
            can_min: true,
            can_zoom: true,
        }));
        let view = LightView { st: st.clone(), hover: false, pressed: None };
        let surface = Surface::create(
            Box::new(view),
            SurfaceOpts { topmost: false, activatable: false, owner: None },
            0,
            0,
            1,
            1,
        )
        .ok()?;
        self.slots.push(Slot { surface, st, shown: false, bounds: (0, 0, 0, 0), animating: false });
        Some(self.slots.len() - 1)
    }

    fn release(&mut self, i: usize) {
        let s = &mut self.slots[i];
        if s.shown {
            s.surface.hide();
        }
        unsafe { SetWindowLongPtrW(s.surface.hwnd, GWLP_HWNDPARENT, 0) };
        s.shown = false;
        s.animating = false;
        s.bounds = (0, 0, 0, 0);
        let target = std::mem::take(&mut s.st.borrow_mut().target);
        let raw = target.0 as isize;
        TRACKED.with(|t| t.borrow_mut().retain(|(w, _)| *w != raw));
        if self.dragging == Some(target) {
            self.dragging = None;
        }
    }

    /// Re-read every eligible window and assign, move and stack overlays for them.
    fn rescan(&mut self, cx: &mut Ctx) {
        RESCAN_PENDING.store(false, Ordering::Release);
        if !self.enabled {
            for i in 0..self.slots.len() {
                if self.slots[i].shown {
                    self.release(i);
                }
            }
            self.sync_pid_hooks(&[]);
            FULLSCREEN.store(0, Ordering::Release);
            return;
        }
        let mut wins: Vec<HWND> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(collect_proc), LPARAM(&mut wins as *mut Vec<HWND> as isize));
        }
        let fg = unsafe { GetForegroundWindow() };
        let mut hook_wins = wins.clone();
        if apps::is_foreground_fullscreen() {
            wins.retain(|&w| w != fg);
            FULLSCREEN.store(fg.0 as isize, Ordering::Release);
            if !hook_wins.contains(&fg) {
                hook_wins.push(fg);
            }
        } else {
            FULLSCREEN.store(0, Ordering::Release);
        }

        // Drop overlays whose window went away.
        for i in 0..self.slots.len() {
            let t = self.slots[i].st.borrow().target;
            if !t.is_invalid() && !wins.contains(&t) {
                self.release(i);
            }
        }
        // Give new windows an overlay.
        for &w in &wins {
            if self.slot_of(w).is_none() {
                let Some(i) = self.free_slot() else { break };
                let style = unsafe { GetWindowLongW(w, GWL_STYLE) } as u32;
                let mut st = self.slots[i].st.borrow_mut();
                st.target = w;
                st.can_min = style & WS_MINIMIZEBOX.0 != 0;
                st.can_zoom = style & WS_MAXIMIZEBOX.0 != 0;
                drop(st);
                self.slots[i].shown = true;
                // Owned by the window it decorates: Windows itself then keeps the overlay
                // directly above it through every raise (click, Alt+Tab, dock, taskbar),
                // in the same z-order operation, so the native buttons never peek out.
                // If the window dies first, Windows just drops the link (kaa's overlay lives).
                unsafe { SetWindowLongPtrW(self.slots[i].surface.hwnd, GWLP_HWNDPARENT, w.0 as isize) };
            }
        }
        let pairs: Vec<(isize, isize)> = self
            .slots
            .iter()
            .filter(|s| s.shown)
            .map(|s| (s.st.borrow().target.0 as isize, s.surface.hwnd.0 as isize))
            .collect();
        TRACKED.with(|t| *t.borrow_mut() = pairs);
        self.sync_pid_hooks(&hook_wins);

        // Clicking a kaa surface leaves the app focused; a kaa popup taking focus keeps
        // whichever app window was active before lit. The desktop and kaa's Finder /
        // Settings windows grey every overlay.
        let lit = unsafe { lit_target(fg) };
        for i in 0..self.slots.len() {
            if !self.slots[i].shown {
                continue;
            }
            let t = self.slots[i].st.borrow().target;
            if let Some(a) = lit {
                let is_active = a == Some(t);
                let mut st = self.slots[i].st.borrow_mut();
                if st.active != is_active {
                    st.active = is_active;
                    drop(st);
                    self.slots[i].surface.redraw();
                }
            }
            if self.position(i, true) {
                cx.set_timer(TIMER_ANIM, ANIM_MS);
            }
        }
        self.schedule_resample(cx);
    }

    fn sync_pid_hooks(&mut self, wins: &[HWND]) {
        let mut pids: Vec<u32> = wins
            .iter()
            .map(|&w| {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
                pid
            })
            .collect();
        pids.sort_unstable();
        pids.dedup();
        self.pid_hooks.retain(|pid, hook| {
            let keep = pids.binary_search(pid).is_ok();
            if !keep {
                unsafe {
                    let _ = UnhookWinEvent(*hook);
                }
            }
            keep
        });
        for pid in pids {
            if self.pid_hooks.contains_key(&pid) {
                continue;
            }
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(win_event_proc),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            };
            if !hook.is_invalid() {
                self.pid_hooks.insert(pid, hook);
            }
        }
    }

    /// Move slot `i` onto its window's button strip; `restack` also fixes its z-order.
    /// Returns `true` when the window just maximized or restored (overlay now hidden).
    fn position(&mut self, i: usize, restack: bool) -> bool {
        let t = self.slots[i].st.borrow().target;
        let Some(r) = (unsafe { button_strip(t) }) else {
            self.release(i);
            return false;
        };
        let bounds = (r.left, r.top, r.right - r.left, r.bottom - r.top);
        let zoomed = unsafe { IsZoomed(t).as_bool() };
        let dragging = self.dragging == Some(t);
        let slot = &mut self.slots[i];
        let mut repaint = false;
        let mut anim = false;
        if slot.st.borrow().zoomed != zoomed {
            slot.st.borrow_mut().zoomed = zoomed;
            repaint = true;
            // A fresh overlay has no old spot; otherwise the window is morphing.
            anim = slot.bounds != (0, 0, 0, 0) && INSTANT_ZOOM.load(Ordering::Acquire) != t.0 as isize;
        }
        if anim {
            slot.animating = true;
            if unsafe { IsWindowVisible(slot.surface.hwnd).as_bool() } {
                slot.surface.hide();
            }
        }
        if bounds != slot.bounds {
            let resized = (bounds.2, bounds.3) != (slot.bounds.2, slot.bounds.3);
            slot.bounds = bounds;
            slot.surface.set_bounds_px(bounds.0, bounds.1, bounds.2, bounds.3);
            repaint |= resized;
            // Mid-animation pixels belong to the morphing picture, not the caption.
            if !dragging && !slot.animating {
                if let Some(c) = unsafe { sample_caption(t, bounds) } {
                    slot.st.borrow_mut().bg = c;
                    repaint = true;
                }
            }
        }
        unsafe {
            if !slot.animating && !IsWindowVisible(slot.surface.hwnd).as_bool() {
                slot.surface.show(false);
                repaint = true;
            }
            if restack {
                place_above(slot.surface.hwnd, t);
            }
        }
        if repaint {
            slot.surface.redraw();
        }
        anim
    }

    fn schedule_resample(&mut self, cx: &mut Ctx) {
        // Apps repaint captions a moment after moving, and DWM fades active/inactive
        // colours and animates maximize for ~250 ms: sample twice.
        self.resample_again = true;
        cx.set_timer(TIMER_RESAMPLE, 140);
    }

    fn resample(&mut self) {
        for slot in self.slots.iter().filter(|s| s.shown) {
            let t = slot.st.borrow().target;
            if self.dragging == Some(t) || slot.animating {
                continue;
            }
            if let Some(c) = unsafe { sample_caption(t, slot.bounds) } {
                if slot.st.borrow().bg != c {
                    slot.st.borrow_mut().bg = c;
                    slot.surface.redraw();
                }
            }
        }
    }
}

impl View for Controller {
    fn paint(&mut self, _p: &mut Painter) {}

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Raw { msg, wparam, .. } if *msg == WM_WL_MOVED => {
                let t = HWND(*wparam as *mut _);
                if FULLSCREEN.load(Ordering::Acquire) == t.0 as isize {
                    // The fullscreen window moved or resized: it may have left fullscreen.
                    if !apps::is_foreground_fullscreen() {
                        request_rescan();
                    }
                    return;
                }
                if t == unsafe { GetForegroundWindow() } && self.slot_of(t).is_some() && apps::is_foreground_fullscreen() {
                    // A decorated window just went fullscreen: drop its overlay.
                    request_rescan();
                    return;
                }
                if let Some(i) = self.slot_of(t) {
                    if unsafe { eligible(t) } {
                        let dragging = self.dragging == Some(t);
                        if self.position(i, false) {
                            cx.set_timer(TIMER_ANIM, ANIM_MS);
                        }
                        if !dragging {
                            self.schedule_resample(cx);
                        }
                    } else {
                        request_rescan();
                    }
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_WL_DRAG => {
                if *wparam != 0 {
                    self.dragging = Some(HWND(*wparam as *mut _));
                } else if let Some(t) = self.dragging.take() {
                    // Drop: refresh colour and stacking at the final spot.
                    if let Some(i) = self.slot_of(t) {
                        self.slots[i].bounds = (0, 0, 0, 0);
                    }
                    self.rescan(cx);
                }
            }
            Event::Raw { msg, .. } if *msg == WM_WL_RESCAN => self.rescan(cx),
            Event::Timer(TIMER_ANIM) => {
                cx.kill_timer(TIMER_ANIM);
                for s in &mut self.slots {
                    if std::mem::take(&mut s.animating) {
                        s.bounds = (0, 0, 0, 0); // forces a fresh colour sample
                    }
                }
                self.rescan(cx);
            }
            Event::Timer(TIMER_RESAMPLE) => {
                cx.kill_timer(TIMER_RESAMPLE);
                if std::mem::take(&mut self.resample_again) {
                    cx.set_timer(TIMER_RESAMPLE, 380);
                }
                self.resample();
            }
            Event::App(AppEvent::ConfigChanged) => {
                let want = crate::config::current().bar.window_lights;
                if want != self.enabled {
                    self.enabled = want;
                    self.rescan(cx);
                }
            }
            Event::App(AppEvent::StatusChanged) | Event::App(AppEvent::DisplayChanged) | Event::App(AppEvent::Resumed) => {
                self.rescan(cx);
            }
            _ => {}
        }
    }
}

impl LightView {
    fn centers(w: f32, h: f32) -> [(Light, f32, f32); 3] {
        let mid = w / 2.0;
        let cy = h / 2.0;
        [(Light::Close, mid - DOT_GAP, cy), (Light::Minimize, mid, cy), (Light::Zoom, mid + DOT_GAP, cy)]
    }

    fn hit(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Light> {
        let st = self.st.borrow();
        Self::centers(w, h)
            .into_iter()
            .find(|&(_, cx, cy)| (x - cx).hypot(y - cy) <= DOT_R + 4.0)
            .map(|(l, _, _)| l)
            .filter(|l| match l {
                Light::Minimize => st.can_min,
                Light::Zoom => st.can_zoom,
                Light::Close => true,
            })
    }

    fn caption_click(&self) {
        let t = self.st.borrow().target;
        if t.is_invalid() {
            return;
        }
        apps::activate_window(t);
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() {
                let _ = ReleaseCapture();
                let xy = ((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32);
                let _ = PostMessageW(t, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(xy as isize));
            }
        }
    }

    fn trigger(&self, light: Light) {
        let t = self.st.borrow().target;
        if t.is_invalid() {
            return;
        }
        match light {
            Light::Close => apps::close_window(t),
            Light::Minimize => crate::dock::genie_minimize(t),
            Light::Zoom => zoom_instant(t),
        }
    }
}

/// Maximize / restore with DWM's morph animation switched off for that one change,
/// so the overlay can follow the window at once instead of hiding for the animation.
fn zoom_instant(t: HWND) {
    let raw = t.0 as isize;
    INSTANT_ZOOM.store(raw, Ordering::Release);
    set_transitions(t, false);
    apps::toggle_maximize(t);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        set_transitions(HWND(raw as *mut _), true);
        let _ = INSTANT_ZOOM.compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Acquire);
    });
}

fn set_transitions(t: HWND, on: bool) {
    let off = BOOL::from(!on);
    unsafe {
        let _ = DwmSetWindowAttribute(
            t,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &off as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

impl View for LightView {
    fn paint(&mut self, p: &mut Painter) {
        let st = self.st.borrow();
        let (w, h) = (p.width, p.height);
        // Opaque cover in the title bar's own colour hides the native buttons. A normal
        // Windows 11 window keeps its 1 px DWM border and 8 DIP rounded corner visible.
        if st.zoomed {
            p.fill_rect(Rect::new(0.0, 0.0, w, h), st.bg);
        } else {
            let (inset, r) = (1.0, 7.0);
            p.fill_rect(Rect::new(0.0, inset, w - inset - r, h - inset), st.bg);
            // Rounded rect taller than the surface: only its top corners show, and the
            // left one is hidden under the plain fill.
            p.fill_rrect(Rect::new(w - inset - 2.0 * r, inset, 2.0 * r, h + 2.0 * r), r, st.bg);
            p.fill_rect(Rect::new(w - inset - 2.0 * r, inset + r, 2.0 * r, h), st.bg);
        }
        let luma = 0.299 * st.bg.r + 0.587 * st.bg.g + 0.114 * st.bg.b;
        let grey = if luma > 0.5 { st.bg.lerp(Color::BLACK, 0.17) } else { st.bg.lerp(Color::WHITE, 0.24) };
        let lit = st.active || self.hover;
        let specs = [
            (Light::Close, Color::hex(0xFF5F57), Color::hex(0xE0443E), Color::hex(0x4D0000), true),
            (Light::Minimize, Color::hex(0xFEBC2E), Color::hex(0xD89E24), Color::hex(0x694200), st.can_min),
            (Light::Zoom, Color::hex(0x28C840), Color::hex(0x1AAB29), Color::hex(0x004D0F), st.can_zoom),
        ];
        for ((light, cx, cy), (_, fill, rim, ink, enabled)) in Self::centers(w, h).into_iter().zip(specs) {
            if !enabled || !lit {
                // macOS inactive / disabled: flat grey orb.
                p.fill_circle(cx, cy, DOT_R, if enabled { grey } else { grey.alpha(0.55) });
                p.stroke_circle(cx, cy, DOT_R - 0.35, 0.75, grey.lerp(Color::BLACK, 0.12).alpha(0.6));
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
                if self.pressed.is_none() {
                    // The cover sits on the target's title bar, so a click beside the dots
                    // must act like one on the title bar: bring the window forward and let
                    // a drag move it. Without this, a window behind another app can't be
                    // switched to by clicking that part of its header.
                    self.caption_click();
                }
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
