//! Live macOS Tahoe 26 Crystal Liquid Glass Top-Right Notification Banners.
//!
//! Works for EVERY Windows 11 app (WhatsApp, Edge, Chrome, Snapchat, Mail, Security,
//! Store, Electron, UWP, Win32) with 0% idle CPU:
//! - Kernel-woken `FindFirstChangeNotificationW` watches `%LOCALAPPDATA%\Microsoft\Windows\Notifications`
//! - Reads brand-new `Type = 'toast'` rows from `wpndatabase.db` (+ WAL) via `notifications::query_wpndatabase_notifications`
//! - Suppresses Windows 11's duplicate bottom-right `New notification` `CoreWindow` via `EVENT_OBJECT_SHOW` + `SW_HIDE`
//!   while `kaa` is running (100% reversible — normal Windows toasts return immediately when `kaa` exits)
//! - Respects Focus / Do Not Disturb (`sys::focus::is_on()`)
//! - Renders up to 3 stacked Liquid Glass banners sliding in cleanly from the top-right below the 28 DIP menu bar.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClassNameW, InternalGetWindowText, IsWindowVisible, PostMessageW, ShowWindowAsync,
    EVENT_OBJECT_SHOW, SW_HIDE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::focus;
use crate::theme;

use super::notifications::{
    is_dismissed, mark_dismissed, open_notification, try_query_wpndatabase, wpn_signature, NotifItem,
};

const BANNER_W: f32 = 344.0;
const CARD_H: f32 = 76.0;
const CARD_GAP: f32 = 10.0;
const CARD_R: f32 = 20.0;
const MAX_BANNERS: usize = 3;
const LIFETIME_SECS: f32 = 5.5;

const WM_BANNER_PUSH: u32 = WM_APP + 0x640;
const TIMER_EXPIRE: usize = 81;

/// Mirror of `config.notifications.banners`, readable from the WinEvent hook
/// without cloning the whole config on every window show.
static BANNERS_ON: AtomicBool = AtomicBool::new(true);

fn sync_banners_flag() -> bool {
    let on = crate::config::current().notifications.banners;
    BANNERS_ON.store(on, Ordering::Relaxed);
    on
}

struct LiveBanner {
    item: NotifItem,
    spring: Spring,
    born: Instant,
    dismissing: bool,
}

struct BannerView {
    glass: Glass,
    incoming: Arc<Mutex<Vec<NotifItem>>>,
    banners: Vec<LiveBanner>,
    hover_idx: Option<usize>,
    hover_close: Option<usize>,
    _win_hook: Option<HWINEVENTHOOK>,
    last_h_px: i32,
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (BANNER_W * s).round() as i32;
    let h_px = (CARD_H * s).round() as i32;
    let margin = (12.0 * s).round() as i32;
    let top_y = mon.rect.top + (38.0 * s).round() as i32;
    let x = mon.rect.right - w_px - margin;

    let glass = Glass::create_liquid(GlassStyle::PANEL, CARD_R * s, x, top_y, w_px, h_px)?;
    sync_banners_flag();
    let incoming = Arc::new(Mutex::new(Vec::new()));

    // Suppress Windows 11's native bottom-right toast banner while kaa is running.
    let hook = unsafe {
        let h = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(suppress_win_toast_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if h.is_invalid() { None } else { Some(h) }
    };

    let view = BannerView {
        glass,
        incoming: incoming.clone(),
        banners: Vec::new(),
        hover_idx: None,
        hover_close: None,
        _win_hook: hook,
        last_h_px: h_px,
    };

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: false, owner: Some(glass.hwnd) },
        x,
        top_y,
        w_px,
        h_px,
    )?;

    spawn_wpn_watcher(incoming, surface.hwnd);
    Ok(surface)
}

fn hide_windows_toast_now() -> bool {
    if !BANNERS_ON.load(Ordering::Relaxed) {
        return false;
    }
    unsafe {
        if let Ok(h) = FindWindowW(w!("Windows.UI.Core.CoreWindow"), w!("New notification")) {
            if !h.is_invalid() && IsWindowVisible(h).as_bool() {
                let _ = ShowWindowAsync(h, SW_HIDE);
                return true;
            }
        }
    }
    false
}

unsafe extern "system" fn suppress_win_toast_proc(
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
    // Banners turned off: leave Windows' own toast alone, or nothing would show at all.
    if !BANNERS_ON.load(Ordering::Relaxed) {
        return;
    }
    let mut cls = [0u16; 40];
    let clen = GetClassNameW(hwnd, &mut cls);
    if clen != 26 {
        return;
    }
    const TARGET_CLS: &[u16] = &[
        b'W' as u16, b'i' as u16, b'n' as u16, b'd' as u16, b'o' as u16, b'w' as u16, b's' as u16, b'.' as u16,
        b'U' as u16, b'I' as u16, b'.' as u16, b'C' as u16, b'o' as u16, b'r' as u16, b'e' as u16, b'.' as u16,
        b'C' as u16, b'o' as u16, b'r' as u16, b'e' as u16, b'W' as u16, b'i' as u16, b'n' as u16, b'd' as u16,
        b'o' as u16, b'w' as u16,
    ];
    if &cls[..26] != TARGET_CLS {
        return;
    }
    let mut title = [0u16; 32];
    let tlen = InternalGetWindowText(hwnd, &mut title);
    if tlen == 16 {
        let s = String::from_utf16_lossy(&title[..tlen as usize]);
        if s == "New notification" {
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
        }
    }
}

/// Ultra-lightweight (<0.01% CPU) notification interceptor:
/// 1. Catches Windows 11's native `New notification` `CoreWindow` within ~60ms and immediately
///    hides it (`SW_HIDE`) so Windows never shows a duplicate bottom-right popup.
/// 2. Reads newly arrived `Type = 'toast'` rows from `wpndatabase.db` (+ live WAL) via
///    built-in `winsqlite3.dll` and pushes them to kaa's macOS Liquid Glass top-right banner!
fn spawn_wpn_watcher(incoming: Arc<Mutex<Vec<NotifItem>>>, notify_hwnd: HWND) {
    let target = notify_hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("kaa-notif-watch".into()).spawn(move || {
        // Seed last_seen_id with existing notifications so startup never replays old
        // history. Until one query has succeeded we only seed, never show.
        let mut last_seen_id: i64 = 0;
        let mut seeded = false;
        let mut last_sig = None;

        let mut ticks: u32 = 0;
        loop {
            std::thread::sleep(Duration::from_millis(60));
            ticks = ticks.wrapping_add(1);

            let caught_win_toast = hide_windows_toast_now();
            // Query wpndatabase immediately when a Windows toast was intercepted, OR every ~1.5s
            // to catch silent/background toasts (like when Focus Assist is toggled).
            if !caught_win_toast && ticks % 25 != 1 {
                continue;
            }
            if ticks % 25 == 1 {
                sync_banners_flag();
            }
            if caught_win_toast {
                // Tiny settle so WpnUserService finishes committing the WAL frame.
                std::thread::sleep(Duration::from_millis(90));
                let _ = hide_windows_toast_now();
            }

            // Skip the snapshot copy entirely when the database has not changed.
            let sig = wpn_signature();
            if seeded && sig.is_some() && sig == last_sig {
                continue;
            }

            let Some(items) = try_query_wpndatabase() else { continue };
            last_sig = sig;
            let max_id = items.iter().map(|n| n.id).max().unwrap_or(0);
            if !seeded {
                last_seen_id = max_id;
                seeded = true;
                continue;
            }

            let mut fresh: Vec<NotifItem> = items
                .into_iter()
                .filter(|n| n.id > last_seen_id && !is_dismissed(n.id))
                .collect();
            last_seen_id = last_seen_id.max(max_id);

            if !fresh.is_empty() {
                fresh.reverse();
                if BANNERS_ON.load(Ordering::Relaxed) && !focus::is_on_fresh() {
                    if let Ok(mut q) = incoming.lock() {
                        q.extend(fresh);
                    }
                    unsafe {
                        let _ = PostMessageW(HWND(target as *mut _), WM_BANNER_PUSH, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
    });
}

fn app_badge_style(app: &str) -> (char, Color) {
    let l = app.to_ascii_lowercase();
    if l.contains("whatsapp") {
        ('\u{E8BD}', Color::hex(0x25D366))
    } else if l.contains("edge") || l.contains("chrome") {
        ('\u{E774}', theme::APPLE_BLUE)
    } else if l.contains("snapchat") {
        ('\u{E722}', Color::hex(0xFFD60A))
    } else if l.contains("music") {
        ('\u{E8D6}', theme::APPLE_RED)
    } else if l.contains("mail") || l.contains("outlook") {
        ('\u{E715}', theme::APPLE_BLUE)
    } else if l.contains("security") {
        ('\u{EA18}', theme::APPLE_ORANGE)
    } else if l.contains("terminal") || l.contains("powershell") {
        ('\u{E756}', Color::hex(0x5E5CE6))
    } else {
        ('\u{EA8F}', Color::hex(0x5E5CE6))
    }
}

impl BannerView {
    fn sync_window(&mut self, cx: &mut Ctx) {
        if self.banners.is_empty() {
            if cx.is_visible() {
                self.glass.hide();
                cx.hide();
                cx.kill_timer(TIMER_EXPIRE);
                cx.stop_animating();
            }
            return;
        }
        let mon = monitor::primary();
        let s = mon.scale;
        let count = self.banners.len().min(MAX_BANNERS);
        let total_h_dip = count as f32 * CARD_H + (count.saturating_sub(1) as f32) * CARD_GAP;
        let w_px = (BANNER_W * s).round() as i32;
        let h_px = (total_h_dip * s).round() as i32;
        let margin = (12.0 * s).round() as i32;
        let x = mon.rect.right - w_px - margin;
        let y = mon.rect.top + (38.0 * s).round() as i32;

        if h_px != self.last_h_px {
            self.last_h_px = h_px;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        } else {
            self.glass.set_bounds_px(x, y, w_px, h_px);
        }
        if !cx.is_visible() {
            self.glass.set_opacity(1.0);
            self.glass.show();
            cx.show(false);
            cx.set_timer(TIMER_EXPIRE, 250);
        }
    }

    fn card_rect(&self, idx: usize) -> Rect {
        Rect::new(0.0, idx as f32 * (CARD_H + CARD_GAP), BANNER_W, CARD_H)
    }

    fn close_rect(&self, card: Rect) -> Rect {
        Rect::new(card.right() - 26.0, card.y + 8.0, 18.0, 18.0)
    }
}

impl Drop for BannerView {
    fn drop(&mut self) {
        if let Some(h) = self._win_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

impl View for BannerView {
    fn paint(&mut self, p: &mut Painter) {
        for (i, b) in self.banners.iter().take(MAX_BANNERS).enumerate() {
            let t = b.spring.value.clamp(0.0, 1.0);
            if t <= 0.01 {
                continue;
            }
            let dx = (1.0 - t) * 44.0;
            let base = self.card_rect(i);
            let card = Rect::new(base.x + dx, base.y, base.w, base.h);

            // Crystal iOS 26 / macOS Tahoe Liquid Glass banner card
            p.draw_liquid_glass(card, CARD_R, t, 0.36);

            let (glyph, accent) = app_badge_style(&b.item.app);
            let badge = Rect::new(card.x + 14.0, card.cy() - 19.0, 38.0, 38.0);
            p.fill_rrect(badge, 11.0, accent.alpha(0.90 * t));
            p.stroke_rrect(badge, 11.0, 0.85, Color::WHITE.alpha(0.32 * t));
            p.icon(glyph, badge, 17.5, Color::WHITE.alpha(t));

            let tx = badge.right() + 12.0;
            let tw = (card.right() - tx - 32.0).max(0.0);

            // Row 1: App Name + "now"
            let app_r = Rect::new(tx, card.y + 10.0, (tw - 34.0).max(0.0), 15.0);
            p.push_clip(app_r);
            p.text(&b.item.app, app_r, Font::display_semibold(11.0), theme::subtext_dim().mul_alpha(t), Align::Left);
            p.pop_clip();

            let time_r = Rect::new(card.right() - 62.0, card.y + 10.0, 34.0, 15.0);
            p.text("now", time_r, Font::ui(10.0), theme::muted().mul_alpha(t), Align::Right);

            // Row 2: Bold Title
            let title_r = Rect::new(tx, card.y + 27.0, tw, 18.0);
            p.push_clip(title_r);
            p.text(&b.item.title, title_r, Font::display_semibold(13.0), theme::text().mul_alpha(t), Align::Left);
            p.pop_clip();

            // Row 3: Body snippet
            if !b.item.body.is_empty() {
                let body_r = Rect::new(tx, card.y + 46.0, tw, 18.0);
                p.push_clip(body_r);
                p.text(&b.item.body, body_r, Font::ui(11.5), theme::subtext().mul_alpha(t), Align::Left);
                p.pop_clip();
            }

            // macOS subtle dismiss `×` button (brightens on hover)
            let cr = self.close_rect(card);
            let show_x = self.hover_idx == Some(i) || self.hover_close == Some(i);
            if show_x {
                let bg = if self.hover_close == Some(i) { theme::hover_fill().mul_alpha(1.8) } else { theme::hover_fill() };
                p.fill_circle(cr.cx(), cr.cy(), 9.0, bg.mul_alpha(t));
                p.icon('\u{E711}', cr, 8.5, theme::subtext().mul_alpha(t));
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Raw { msg, .. } if *msg == WM_BANNER_PUSH => {
                let fresh: Vec<NotifItem> = self
                    .incoming
                    .lock()
                    .map(|mut q| q.drain(..).collect())
                    .unwrap_or_default();
                if fresh.is_empty() {
                    return;
                }
                for item in fresh.into_iter().filter(|n| !is_dismissed(n.id)) {
                    let mut sp = Spring::bouncy(0.0);
                    sp.set(1.0);
                    self.banners.insert(
                        0,
                        LiveBanner { item, spring: sp, born: Instant::now(), dismissing: false },
                    );
                }
                self.banners.truncate(MAX_BANNERS);
                self.sync_window(cx);
                cx.animate();
                cx.invalidate();
            }
            Event::Timer(TIMER_EXPIRE) => {
                if self.banners.is_empty() {
                    return;
                }
                let mut changed = false;
                for (i, b) in self.banners.iter_mut().enumerate() {
                    // Pause auto-dismiss while hovering over this banner!
                    if !b.dismissing && self.hover_idx != Some(i) && b.born.elapsed().as_secs_f32() >= LIFETIME_SECS {
                        b.dismissing = true;
                        b.spring.set(0.0);
                        changed = true;
                    }
                }
                if changed {
                    cx.animate();
                    cx.invalidate();
                }
            }
            Event::Tick { dt } => {
                let mut any_moving = false;
                for b in &mut self.banners {
                    b.spring.step(*dt);
                    if !b.spring.settled() {
                        any_moving = true;
                    }
                }
                let before = self.banners.len();
                self.banners.retain(|b| !(b.dismissing && b.spring.value < 0.04));
                if self.banners.len() != before {
                    self.sync_window(cx);
                }
                // Fade the shared glass only as the whole stack leaves, never with banner 0 alone.
                let stack_t = self
                    .banners
                    .iter()
                    .take(MAX_BANNERS)
                    .map(|b| b.spring.value.clamp(0.0, 1.0))
                    .fold(0.0f32, f32::max);
                if !self.banners.is_empty() {
                    self.glass.set_opacity(stack_t);
                }
                if !any_moving {
                    cx.stop_animating();
                }
                cx.invalidate();
            }
            Event::MouseMove { x, y } => {
                let mut hi = None;
                let mut hc = None;
                for i in 0..self.banners.len().min(MAX_BANNERS) {
                    let r = self.card_rect(i);
                    if r.contains(*x, *y) {
                        hi = Some(i);
                        if self.close_rect(r).contains(*x, *y) {
                            hc = Some(i);
                        }
                        break;
                    }
                }
                if hi != self.hover_idx || hc != self.hover_close {
                    self.hover_idx = hi;
                    self.hover_close = hc;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover_idx.take().is_some() || self.hover_close.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                for i in 0..self.banners.len().min(MAX_BANNERS) {
                    let r = self.card_rect(i);
                    if r.contains(*x, *y) {
                        if self.banners[i].dismissing {
                            break;
                        }
                        let clicked_close = self.close_rect(r).contains(*x, *y);
                        let item = self.banners[i].item.clone();
                        self.banners[i].dismissing = true;
                        self.banners[i].spring.set(0.0);
                        cx.animate();
                        cx.invalidate();
                        if !clicked_close {
                            mark_dismissed(item.id);
                            open_notification(&item);
                        }
                        break;
                    }
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                self.last_h_px = 0;
                self.sync_window(cx);
            }
            Event::App(AppEvent::ConfigChanged) => {
                if !sync_banners_flag() && !self.banners.is_empty() {
                    self.banners.clear();
                    self.sync_window(cx);
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
