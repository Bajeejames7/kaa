//! Native macOS Tahoe 26 Crystal Liquid Glass Volume & Brightness OSD HUD.
//!
//! Appears at the top right under the menu bar (macOS Big Sur and later) whenever hardware Volume (`Fn`) or Brightness
//! keys are pressed, and suppresses Windows 11 24H2's bottom-center
//! `XamlExplorerHostIslandWindow` hardware flyout while `kaa` is running
//! (100% reversible on exit; never touches Alt+Tab or Task View).

use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::time::Instant;

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClassNameW, GetWindowLongPtrW, GetWindowRect, InternalGetWindowText, IsWindowVisible,
    IsWindow, PostMessageW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, ShowWindowAsync,
    EVENT_OBJECT_SHOW, GWL_EXSTYLE, LWA_ALPHA, SW_HIDE, WS_EX_LAYERED,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WS_EX_TRANSPARENT,
};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{audio, brightness};
use crate::theme;

const HUD_W: f32 = 252.0;
const HUD_H: f32 = 58.0;
const HUD_R: f32 = 24.0;
const SHOW_DURATION_SECS: f32 = 1.45;

const TIMER_SETTLE: usize = 91;
const TIMER_HIDE: usize = 92;
const TIMER_WATCH_OSD: usize = 93;
const WM_WIN_OSD_CAUGHT: u32 = WM_APP + 0x670;

static OSD_HWND: AtomicIsize = AtomicIsize::new(0);

/// Tick (ms since boot) of the last hardware volume key seen by the keyboard
/// hook. Brightness Fn keys never reach the hook, so a Windows flyout with no
/// recent volume key is a brightness flyout.
static LAST_VOLUME_KEY: AtomicU64 = AtomicU64::new(0);
const VOLUME_KEY_WINDOW_MS: u64 = 250;
/// How many times to re-read WMI brightness after a brightness flyout (WMI lags).
const BRIGHTNESS_POLLS: u8 = 6;

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

pub fn note_volume_key() {
    LAST_VOLUME_KEY.store(now_ms(), Ordering::Relaxed);
}

/// The HUD exists, so kaa can take volume keys over from Windows.
pub fn osd_ready() -> bool {
    OSD_HWND.load(Ordering::Acquire) != 0
}

/// Windows moves the volume one step (2%) per key press, and any volume key unmutes.
fn apply_volume_key(k: u8) {
    let muted = audio::muted();
    if k == 2 {
        audio::set_muted(!muted);
        return;
    }
    if muted {
        audio::set_muted(false);
    }
    if let Some(v) = audio::volume() {
        let step = if k == 0 { 1.0 } else { -1.0 };
        let next = ((v * 50.0).round() + step).clamp(0.0, 50.0) / 50.0;
        audio::set_volume(next);
    }
}

/// Tick of the last `ShowOsdVolume` handled (any source, including the
/// endpoint volume callback for keys the hook never saw).
static LAST_VOLUME_EVENT: AtomicU64 = AtomicU64::new(0);

fn volume_key_recent() -> bool {
    let now = now_ms();
    now.saturating_sub(LAST_VOLUME_KEY.load(Ordering::Relaxed)) < VOLUME_KEY_WINDOW_MS
        || now.saturating_sub(LAST_VOLUME_EVENT.load(Ordering::Relaxed)) < VOLUME_KEY_WINDOW_MS
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OsdKind {
    Volume,
    Brightness,
}

struct OsdHudView {
    glass: Glass,
    kind: OsdKind,
    level: f32,
    muted: bool,
    last_vol: f32,
    last_muted: bool,
    last_bri: Option<f32>,
    /// Remaining WMI brightness re-reads after a brightness flyout (0 = none).
    brightness_polls: u8,
    spring: Spring,
    shown_at: Instant,
    dismissing: bool,
    /// Fallback (no audio watcher): a volume read is already scheduled, so key
    /// auto-repeat must not keep pushing it back.
    vol_settle_pending: bool,
    hook: Option<HWINEVENTHOOK>,
}

impl Drop for OsdHudView {
    fn drop(&mut self) {
        if let Some(h) = self.hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        OSD_HWND.store(0, Ordering::Release);
        restore_win11_osd();
    }
}

/// Top right, just under the menu bar, like macOS since Big Sur.
fn hud_origin(mon: &monitor::Monitor, w_px: i32) -> (i32, i32) {
    let s = mon.scale;
    let margin = (10.0 * s).round() as i32;
    (mon.work.right - w_px - margin, mon.work.top + (8.0 * s).round() as i32)
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (HUD_W * s).round() as i32;
    let h_px = (HUD_H * s).round() as i32;
    let (x, y) = hud_origin(&mon, w_px);

    let glass = Glass::create_liquid(GlassStyle::PANEL, HUD_R * s, x, y, w_px, h_px)?;

    let hook = unsafe {
        let h = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(suppress_win_osd_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if h.is_invalid() { None } else { Some(h) }
    };

    let init_vol = audio::volume().unwrap_or(0.5);
    let init_muted = audio::muted();
    let init_bri = brightness::brightness();

    let view = OsdHudView {
        glass,
        kind: OsdKind::Volume,
        level: init_vol,
        muted: init_muted,
        last_vol: init_vol,
        last_muted: init_muted,
        last_bri: init_bri,
        brightness_polls: 0,
        spring: Spring::bouncy(0.0),
        shown_at: Instant::now(),
        dismissing: false,
        vol_settle_pending: false,
        hook,
    };

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: false, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )?;

    // Click-through overlay so the HUD never steals focus or blocks mouse clicks.
    unsafe {
        let ex = GetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE) as u32 | WS_EX_TRANSPARENT.0;
        SetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE, ex as isize);
        // Ultra-cheap 90ms FindWindowExW check catches ThinkPad hardware Fn Brightness & Volume
        // flyouts in the immersive Z-band immediately before they linger over the Dock.
        SetTimer(surface.hwnd, TIMER_WATCH_OSD, 90, None);
    }
    OSD_HWND.store(surface.hwnd.0 as isize, Ordering::Release);
    ghost_win11_osd();
    Ok(surface)
}

/// Windows' flyout window we made fully transparent (0 = none yet).
static GHOSTED: AtomicIsize = AtomicIsize::new(0);

/// Untitled `XamlExplorerHostIslandWindow` with the hardware flyout's pill size and
/// bottom-centre place, shown or not (Windows keeps its last position while hidden).
/// Other small shell flyouts (Snap Layouts etc.) sit elsewhere and never match.
unsafe fn is_flyout_sized(hwnd: HWND) -> bool {
    let mut title = [0u16; 16];
    if InternalGetWindowText(hwnd, &mut title) > 0 {
        return false;
    }
    let mon = monitor::primary();
    let s = mon.scale;
    let mut r = RECT::default();
    if GetWindowRect(hwnd, &mut r).is_err() {
        return false;
    }
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let cx = (r.left + r.right) / 2;
    let mon_cx = (mon.rect.left + mon.rect.right) / 2;
    w >= (120.0 * s) as i32
        && w <= (360.0 * s) as i32
        && h >= (32.0 * s) as i32
        && h <= (110.0 * s) as i32
        && (cx - mon_cx).abs() <= (100.0 * s) as i32
        && r.bottom >= mon.rect.bottom - (130.0 * s) as i32
}

fn flyout_windows() -> Vec<HWND> {
    let mut out = Vec::new();
    unsafe {
        let mut after = HWND::default();
        while let Ok(h) = FindWindowExW(None, after, w!("XamlExplorerHostIslandWindow"), None) {
            if h.is_invalid() {
                break;
            }
            if is_flyout_sized(h) {
                out.push(h);
            }
            after = h;
        }
    }
    out
}

/// Make Windows' volume/brightness flyout permanently see-through while kaa runs
/// (layered, alpha 0). Windows still "shows" it, so kaa still learns about brightness
/// keys, but nothing ever flashes on screen. Cheap when already done; re-applies if
/// Explorer restarted and made a new window. Undone by `restore_win11_osd`.
fn ghost_win11_osd() {
    let g = GHOSTED.load(Ordering::Acquire);
    unsafe {
        if g != 0 {
            let h = HWND(g as *mut _);
            if IsWindow(h).as_bool() && GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0 {
                return;
            }
        }
        for h in flyout_windows() {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(h, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as isize);
            if SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA).is_ok() {
                GHOSTED.store(h.0 as isize, Ordering::Release);
            }
        }
    }
}

/// Give Windows its flyout back (clean exit, panic, or the guard after a crash).
pub fn restore_win11_osd() {
    unsafe {
        for h in flyout_windows() {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            if ex & WS_EX_LAYERED.0 != 0 {
                SetWindowLongPtrW(h, GWL_EXSTYLE, (ex & !WS_EX_LAYERED.0) as isize);
            }
        }
    }
    GHOSTED.store(0, Ordering::Release);
}

/// Returns `true` if `hwnd` is Windows 11's small bottom-center Volume/Brightness
/// hardware flyout (`XamlExplorerHostIslandWindow` with empty title and pill size).
/// Never matches Alt+Tab (`Task Switching`) or full-screen Task View.
unsafe fn is_win11_hardware_osd(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() {
        return false;
    }
    is_flyout_sized(hwnd)
}

/// Find and hide any visible Windows 11 bottom-center hardware Volume/Brightness flyout.
fn hide_win11_hardware_osd() -> bool {
    let mut caught = false;
    unsafe {
        let mut after = HWND::default();
        loop {
            let Ok(h) = FindWindowExW(None, after, w!("XamlExplorerHostIslandWindow"), None) else {
                break;
            };
            if h.is_invalid() {
                break;
            }
            if is_win11_hardware_osd(h) {
                let _ = ShowWindowAsync(h, SW_HIDE);
                caught = true;
            }
            after = h;
        }
    }
    caught
}

unsafe extern "system" fn suppress_win_osd_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    let mut cls = [0u16; 36];
    let n = GetClassNameW(hwnd, &mut cls);
    if n != 28 {
        return;
    }
    let name = String::from_utf16_lossy(&cls[..n as usize]);
    if name == "XamlExplorerHostIslandWindow" && is_win11_hardware_osd(hwnd) {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
        let target = OSD_HWND.load(Ordering::Acquire);
        if target != 0 {
            let _ = PostMessageW(HWND(target as *mut _), WM_WIN_OSD_CAUGHT, WPARAM(0), LPARAM(0));
        }
    }
}

impl OsdHudView {
    fn sync_bounds(&mut self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let s = mon.scale;
        let w_px = (HUD_W * s).round() as i32;
        let h_px = (HUD_H * s).round() as i32;
        let (x, y) = hud_origin(&mon, w_px);
            self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
    }

    fn present(&mut self, cx: &mut Ctx, kind: OsdKind, level: f32, muted: bool) {
        self.kind = kind;
        self.level = level.clamp(0.0, 1.0);
        self.muted = muted;
        self.dismissing = false;
        self.shown_at = Instant::now();

        self.sync_bounds(cx);
        if !cx.is_visible() {
            self.spring.snap(0.0);
            self.glass.set_opacity(0.0);
            self.glass.show();
            cx.show(false);
        }
        self.glass.raise_topmost(cx.hwnd());
        self.spring.set(1.0);
        cx.set_timer(TIMER_HIDE, 150);
        cx.animate();
        cx.invalidate();
    }

    fn read_and_show_volume(&mut self, cx: &mut Ctx) {
        audio::refresh();
        let v = audio::volume().unwrap_or(self.last_vol);
        let m = audio::muted();
        self.last_vol = v;
        self.last_muted = m;
        self.present(cx, OsdKind::Volume, v, m);
    }

    fn read_and_show_brightness(&mut self, cx: &mut Ctx) {
        if let Some(b) = brightness::brightness() {
            if self.last_bri.map(|l| (l - b).abs() > 0.004).unwrap_or(true) {
                crate::app::post_status();
            }
            self.last_bri = Some(b);
            self.present(cx, OsdKind::Brightness, b, false);
        }
    }

    fn handle_win_osd_caught(&mut self, cx: &mut Ctx) {
        if volume_key_recent() {
            // Volume key: ShowOsdVolume already handles it.
            return;
        }
        // Brightness Fn key (never reaches the keyboard hook). Show the Brightness
        // HUD right away, then keep re-reading WMI until the new level lands.
        self.brightness_polls = BRIGHTNESS_POLLS;
        brightness::refresh();
        if let Some(b) = self.last_bri.or_else(brightness::brightness) {
            self.present(cx, OsdKind::Brightness, b, false);
        }
        cx.set_timer(TIMER_SETTLE, 90);
    }
}

impl View for OsdHudView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.spring.value.clamp(0.0, 1.0);
        if t <= 0.01 {
            return;
        }
        // Drops in from under the menu bar.
        let dy = -(1.0 - t) * 10.0;
        let card = Rect::new(0.0, dy, w, h);

        p.draw_liquid_glass(card, HUD_R, t, 0.36);

        let ink = theme::text();
        let sub = theme::subtext().mul_alpha(t);
        let (glyph, icon_color, title) = match self.kind {
            OsdKind::Volume => {
                if self.muted || self.level <= 0.005 {
                    ('\u{E74F}', theme::APPLE_RED, "Muted")
                } else if self.level < 0.34 {
                    ('\u{E993}', ink, "Volume")
                } else if self.level < 0.67 {
                    ('\u{E994}', ink, "Volume")
                } else {
                    ('\u{E767}', ink, "Volume")
                }
            }
            OsdKind::Brightness => ('\u{E706}', Color::hex(0xFF9F0A), "Brightness"),
        };

        // Left luminous icon badge
        let badge = Rect::new(12.0, card.cy() - 17.0, 34.0, 34.0);
        p.fill_circle(badge.cx(), badge.cy(), 17.0, theme::pill_idle().mul_alpha(t));
        p.stroke_circle(badge.cx(), badge.cy(), 16.6, 0.8, theme::divider().mul_alpha(t));
        p.icon(glyph, badge, 16.5, icon_color.alpha(t));

        // Top row: label + percentage
        let bx = badge.right() + 12.0;
        let bw = w - bx - 16.0;
        p.text(
            title,
            Rect::new(bx, card.y + 10.0, bw - 38.0, 16.0),
            Font::display_semibold(12.0),
            ink.mul_alpha(t),
            Align::Left,
        );
        let pct = if self.kind == OsdKind::Volume && self.muted {
            0
        } else {
            (self.level * 100.0).round() as u32
        };
        p.text(
            &format!("{pct}%"),
            Rect::new(bx + bw - 42.0, card.y + 10.0, 42.0, 16.0),
            Font::display_medium(11.5),
            sub,
            Align::Right,
        );

        // Iconic macOS 16-pip Liquid Glass level track
        let bar_y = card.y + 33.0;
        let bar_h = 8.0;
        let pips = 16usize;
        let gap = 2.5;
        let pip_w = (bw - gap * (pips as f32 - 1.0)) / pips as f32;
        let eff = if self.kind == OsdKind::Volume && self.muted { 0.0 } else { self.level };
        let filled = eff * pips as f32;
        let fill_color = match self.kind {
            OsdKind::Volume => if theme::is_dark() { Color::WHITE } else { theme::accent() },
            OsdKind::Brightness => if theme::is_dark() { Color::hex(0xFFE066) } else { Color::hex(0xFF9F0A) },
        };

        for i in 0..pips {
            let px = bx + i as f32 * (pip_w + gap);
            let pr = Rect::new(px, bar_y, pip_w, bar_h);
            p.fill_rrect(pr, 3.0, theme::trough_fill().mul_alpha(t));
            let frac = (filled - i as f32).clamp(0.0, 1.0);
            if frac > 0.05 {
                let fw = (pip_w * frac).max(2.5);
                p.fill_rrect(Rect::new(px, bar_y, fw, bar_h), 3.0, fill_color.alpha(0.95 * t));
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ShowOsdVolume) => {
                let _ = hide_win11_hardware_osd();
                self.brightness_polls = 0;
                LAST_VOLUME_EVENT.store(now_ms(), Ordering::Relaxed);
                if audio::is_watching() {
                    // Sent by the endpoint callback after Windows applied the change.
                    self.read_and_show_volume(cx);
                } else if !self.vol_settle_pending {
                    // Sent by the key hook before Windows applies the key: read a
                    // little later, without letting auto-repeat reset the timer.
                    self.vol_settle_pending = true;
                    cx.set_timer(TIMER_SETTLE, 45);
                }
            }
            Event::App(AppEvent::VolumeKey(k)) => {
                self.brightness_polls = 0;
                apply_volume_key(*k);
                LAST_VOLUME_EVENT.store(now_ms(), Ordering::Relaxed);
                self.read_and_show_volume(cx);
                crate::app::post_status();
            }
            Event::App(AppEvent::ShowOsdBrightness) => {
                let _ = hide_win11_hardware_osd();
                self.read_and_show_brightness(cx);
            }
            Event::Raw { msg, .. } if *msg == WM_WIN_OSD_CAUGHT => {
                self.handle_win_osd_caught(cx);
            }
            Event::Timer(TIMER_WATCH_OSD) => {
                ghost_win11_osd();
                if hide_win11_hardware_osd() {
                    self.handle_win_osd_caught(cx);
                }
            }
            Event::Timer(TIMER_SETTLE) => {
                cx.kill_timer(TIMER_SETTLE);
                self.vol_settle_pending = false;
                let _ = hide_win11_hardware_osd();
                if self.brightness_polls > 0 {
                    self.brightness_polls -= 1;
                    if self.brightness_polls > 0 {
                        brightness::refresh();
                        cx.set_timer(TIMER_SETTLE, 90);
                    }
                    if brightness::brightness() != self.last_bri || self.kind != OsdKind::Brightness {
                        self.read_and_show_brightness(cx);
                    }
                    return;
                }
                self.read_and_show_volume(cx);
            }
            Event::Timer(TIMER_HIDE) => {
                if !self.dismissing && self.shown_at.elapsed().as_secs_f32() >= SHOW_DURATION_SECS {
                    self.dismissing = true;
                    self.spring.set(0.0);
                    cx.animate();
                    cx.invalidate();
                }
            }
            Event::Tick { dt } => {
                self.spring.step(*dt);
                let v = self.spring.value.clamp(0.0, 1.0);
                self.glass.set_opacity(v);
                if self.dismissing && v < 0.03 {
                    self.dismissing = false;
                    cx.kill_timer(TIMER_HIDE);
                    self.glass.hide();
                    cx.hide();
                    cx.stop_animating();
                    return;
                }
                cx.invalidate();
                if self.spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.sync_bounds(cx);
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
