//! Native macOS Tahoe 26 Liquid Glass Background / System Tray Popover.
//!
//! Triggered by clicking the `^` chevron in the top menu bar — replaces the
//! legacy Windows taskbar tray peek completely so the old taskbar NEVER pops up.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::icons::{Icon, Loader};
use crate::sys::power;
use crate::sys::tray::{self, TrayApp};
use crate::theme;

pub const POPUP_NAME: &str = "tray_popover";
const WM_TRAY_ICON: u32 = WM_APP + 0x260;
const WM_TRAY_LIST: u32 = WM_APP + 0x261;

const PANEL_W: f32 = 286.0;
const PAD: f32 = 14.0;
const POP_R: f32 = 22.0;
const ROW_H: f32 = 44.0;
const MAX_ROWS: usize = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Open(usize),
    Quit(usize),
    TaskManager,
}

struct TrayPopoverView {
    glass: Glass,
    anchor: (i32, i32),
    open_spring: Spring,
    hover: Option<Hit>,
    apps: Vec<TrayApp>,
    /// Result slot for the off-thread process/registry scan.
    incoming: Arc<Mutex<Option<Vec<TrayApp>>>>,
    loading: bool,
    /// Index of the first visible row.
    scroll: usize,
    pressed: Option<Hit>,
    loader: Option<Loader>,
    requested_icons: HashSet<String>,
    pending_raw: HashMap<String, Option<Icon>>,
    bitmaps: HashMap<String, Option<ID2D1Bitmap1>>,
    last_bounds_px: (i32, i32, i32, i32),
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (220.0 * s).round() as i32;
    let glass = Glass::create_liquid(GlassStyle::PANEL, POP_R * s, 0, 0, w_px, h_px)?;

    let view = TrayPopoverView {
        glass,
        anchor: (mon.rect.right - (300.0 * s).round() as i32, (28.0 * s).round() as i32),
        open_spring: Spring::bouncy(0.0),
        hover: None,
        apps: Vec::new(),
        incoming: Arc::new(Mutex::new(None)),
        loading: false,
        scroll: 0,
        pressed: None,
        loader: None,
        requested_icons: HashSet::new(),
        pending_raw: HashMap::new(),
        bitmaps: HashMap::new(),
        last_bounds_px: (0, 0, 0, 0),
    };

    Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
        0,
        0,
        w_px,
        h_px,
    )
}

struct Layout {
    total_h: f32,
    header: Rect,
    badge: Rect,
    rows: Vec<(Rect, Rect)>, // (row rect, quit button rect)
    empty_rect: Option<Rect>,
    footer_row: Rect,
}

impl TrayPopoverView {
    fn ensure_loader(&mut self, cx: &Ctx) {
        if self.loader.is_none() {
            self.loader = Some(Loader::new(cx.hwnd(), WM_TRAY_ICON));
        }
    }

    /// Enumerating processes + registry can take a while: do it off the UI thread.
    fn refresh(&mut self, cx: &Ctx) {
        self.ensure_loader(cx);
        if self.loading {
            return;
        }
        self.loading = true;
        let slot = self.incoming.clone();
        let target = cx.hwnd().0 as isize;
        let spawned = std::thread::Builder::new().name("kaa-tray-list".into()).spawn(move || {
            let list = tray::list_running_tray_apps();
            if let Ok(mut g) = slot.lock() {
                *g = Some(list);
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_TRAY_LIST, WPARAM(0), LPARAM(0));
            }
        });
        if spawned.is_err() {
            self.loading = false;
        }
    }

    fn request_icons(&mut self, cx: &Ctx) {
        self.ensure_loader(cx);
        let px = ((32.0 * cx.scale()).ceil() as u32).clamp(32, 96);
        if let Some(loader) = &self.loader {
            for app in &self.apps {
                if self.requested_icons.insert(app.key.clone()) {
                    loader.request(&app.key, app.icon_source.clone(), px, false);
                }
            }
        }
    }

    fn compute_layout(&self) -> Layout {
        let iw = PANEL_W - PAD * 2.0;
        let mut y = PAD;

        let header = Rect::new(PAD, y, iw - 72.0, 22.0);
        let badge = Rect::new(PANEL_W - PAD - 68.0, y + 2.0, 68.0, 19.0);
        y += 30.0;

        let mut rows = Vec::new();
        let mut empty_rect = None;

        if self.apps.is_empty() {
            empty_rect = Some(Rect::new(PAD, y + 6.0, iw, 34.0));
            y += 48.0;
        } else {
            let count = self.apps.len().min(MAX_ROWS);
            for _ in 0..count {
                let rr = Rect::new(PAD - 4.0, y, iw + 8.0, ROW_H);
                let qr = Rect::new(rr.right() - 28.0, rr.y + (ROW_H - 22.0) * 0.5, 22.0, 22.0);
                rows.push((rr, qr));
                y += ROW_H + 3.0;
            }
            y += 4.0;
        }

        let footer_row = Rect::new(PAD - 4.0, y + 6.0, iw + 8.0, 28.0);
        y += 6.0 + 28.0 + PAD - 2.0;

        Layout { total_h: y, header, badge, rows, empty_rect, footer_row }
    }

    fn sync_bounds(&mut self, cx: &mut Ctx) {
        let l = self.compute_layout();
        let (ax, ay) = self.anchor;
        let mon = monitor::at(ax, ay);
        let s = mon.scale;
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (l.total_h * s).round() as i32;
        let margin = (8.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;

        let x = (ax - w_px / 2).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (ay + gap).clamp(mon.rect.top + margin, mon.rect.bottom - h_px - margin);

        let b = (x, y, w_px, h_px);
        if b != self.last_bounds_px {
            self.last_bounds_px = b;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        }
    }

    fn first_row(&self) -> usize {
        self.scroll.min(self.apps.len().saturating_sub(MAX_ROWS))
    }

    fn scroll_by(&mut self, cx: &mut Ctx, delta: isize) {
        let max = self.apps.len().saturating_sub(MAX_ROWS) as isize;
        let next = (self.scroll as isize + delta).clamp(0, max) as usize;
        if next != self.scroll {
            self.scroll = next;
            self.hover = None;
            cx.invalidate();
        }
    }

    fn open_at(&mut self, cx: &mut Ctx, ax: i32, ay: i32) {
        self.anchor = (ax, ay);
        self.hover = None;
        self.pressed = None;
        self.scroll = 0;
        self.refresh(cx);
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.last_bounds_px = (0, 0, 0, 0);
        self.sync_bounds(cx);
        self.glass.set_opacity(1.0);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.pressed = None;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        let l = self.compute_layout();
        let first = self.first_row();
        for (k, (rr, qr)) in l.rows.iter().enumerate() {
            let i = first + k;
            if qr.contains(x, y) {
                return Some(Hit::Quit(i));
            }
            if rr.contains(x, y) {
                return Some(Hit::Open(i));
            }
        }
        if l.footer_row.contains(x, y) {
            return Some(Hit::TaskManager);
        }
        None
    }
}

impl View for TrayPopoverView {
    fn paint(&mut self, p: &mut Painter) {
        if !self.pending_raw.is_empty() {
            if self.bitmaps.len() > 32 {
                let keep: HashSet<String> = self.apps.iter().map(|a| a.key.clone()).collect();
                self.bitmaps.retain(|k, _| keep.contains(k));
                self.requested_icons.retain(|k| keep.contains(k));
            }
            let drained: Vec<(String, Option<Icon>)> = self.pending_raw.drain().collect();
            for (k, ic) in drained {
                let bmp = ic.and_then(|i| gfx::bitmap_from_bgra(p.ctx, i.width, i.height, &i.pixels).ok());
                self.bitmaps.insert(k, bmp);
            }
        }

        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -8.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), POP_R, t, 0.36);

        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let div = theme::divider().mul_alpha(t);
        let hov = theme::hover_fill().mul_alpha(t);
        let rim = theme::trough_border().mul_alpha(t);
        let idle = theme::pill_idle().mul_alpha(t);

        let l = self.compute_layout();
        let hdr = shift(l.header);
        p.text("Background Apps", hdr, Font::display_semibold(13.5), ink, Align::Left);

        // Live active count pill
        let badge = shift(l.badge);
        p.fill_rrect(badge, 9.5, idle);
        p.stroke_rrect(badge, 9.5, 0.75, rim);
        let dot_c = if self.apps.is_empty() { muted } else { theme::APPLE_GREEN.alpha(t) };
        p.fill_circle(badge.x + 10.0, badge.cy(), 3.2, dot_c);
        let badge_txt = Rect::new(badge.x + 16.0, badge.y, badge.w - 20.0, badge.h);
        p.push_clip(badge_txt);
        p.text(&format!("{} active", self.apps.len()), badge_txt, Font::display_medium(10.5), sub, Align::Left);
        p.pop_clip();

        let div0_y = hdr.bottom() + 6.0;
        p.line(PAD, div0_y, w - PAD, div0_y, 0.8, div);

        if let Some(er) = l.empty_rect {
            let msg = if self.loading { "Looking for background apps…" } else { "No background tray apps running" };
            p.text(msg, shift(er), Font::ui(12.0), dim, Align::Center);
        } else {
            let first = self.first_row();
            for (k, (rr_raw, qr_raw)) in l.rows.iter().enumerate() {
                let i = first + k;
                let Some(app) = self.apps.get(i) else { continue };
                let rr = shift(*rr_raw);
                let qr = shift(*qr_raw);
                let row_hovered = matches!(self.hover, Some(Hit::Open(idx)) | Some(Hit::Quit(idx)) if idx == i);
                let quit_hovered = self.hover == Some(Hit::Quit(i));

                if row_hovered {
                    p.fill_rrect(rr, 10.0, hov);
                    p.stroke_rrect(rr, 10.0, 0.75, rim);
                }

                // Crisp app icon
                let ir = Rect::new(rr.x + 8.0, rr.y + (rr.h - 26.0) * 0.5, 26.0, 26.0);
                if let Some(Some(bmp)) = self.bitmaps.get(&app.key) {
                    p.image(bmp, ir, t);
                } else {
                    p.fill_rrect(ir, 6.5, theme::APPLE_BLUE.alpha(0.75 * t));
                    let ch = app.name.chars().next().unwrap_or('A').to_ascii_uppercase().to_string();
                    p.text(&ch, ir, Font::display_semibold(12.5), Color::WHITE.alpha(t), Align::Center);
                }

                // Name + subtitle
                let tx = ir.right() + 10.0;
                let tw = (qr.x - tx - 6.0).max(40.0);
                let name_r = Rect::new(tx, rr.y + 5.0, tw, 18.0);
                p.push_clip(name_r);
                p.text(&app.name, name_r, Font::display_semibold(12.5), ink, Align::Left);
                p.pop_clip();
                let sub_r = Rect::new(tx, rr.y + 22.0, tw, 15.0);
                p.push_clip(sub_r);
                p.text(&app.subtitle, sub_r, Font::ui(10.5), dim, Align::Left);
                p.pop_clip();

                // Subtle Quit 'x' pill on row hover
                if row_hovered {
                    let (q_bg, q_ic) = if quit_hovered {
                        (theme::APPLE_RED.alpha(0.90 * t), Color::WHITE.alpha(0.95 * t))
                    } else {
                        (idle, sub)
                    };
                    p.fill_circle(qr.cx(), qr.cy(), 10.0, q_bg);
                    p.icon('\u{E711}', qr, 9.0, q_ic);
                }
            }

            // Scroll thumb when more apps exist than rows.
            if self.apps.len() > MAX_ROWS {
                if let (Some((top, _)), Some((bot, _))) = (l.rows.first(), l.rows.last()) {
                    let track_h = bot.bottom() - top.y;
                    let thumb_h = (track_h * MAX_ROWS as f32 / self.apps.len() as f32).max(16.0);
                    let max_first = (self.apps.len() - MAX_ROWS) as f32;
                    let ty = top.y + (track_h - thumb_h) * (first as f32 / max_first.max(1.0));
                    p.fill_rrect(shift(Rect::new(w - 5.0, ty, 3.0, thumb_h)), 1.5, muted);
                }
            }
        }

        // Bottom hairline + Task Manager
        let fr = shift(l.footer_row);
        p.line(PAD, fr.y - 5.0, w - PAD, fr.y - 5.0, 0.8, div);
        let tm_hov = self.hover == Some(Hit::TaskManager);
        if tm_hov {
            p.fill_rrect(fr, 8.0, theme::accent().alpha(0.86 * t));
        }
        let tm_r = Rect::new(fr.x + 10.0, fr.y, fr.w - 20.0, fr.h);
        p.push_clip(tm_r);
        p.text(
            "Activity Monitor (Task Manager)…",
            tm_r,
            Font::display_medium(12.0),
            if tm_hov { theme::accent_ink().alpha(t) } else { ink },
            Align::Left,
        );
        p.pop_clip();
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleTrayPopover { x, y }) => {
                if cx.is_visible() {
                    self.close(cx);
                } else {
                    self.open_at(cx, *x, *y);
                }
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(POPUP_NAME) && cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::App(AppEvent::GraphicsReset) => {
                self.bitmaps.clear();
                self.requested_icons.clear();
                if cx.is_visible() {
                    self.request_icons(cx);
                    cx.invalidate();
                }
            }
            Event::Deactivated => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::MouseMove { x, y } => {
                let h = self.hit_test(*x, *y);
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::Wheel { delta, .. } => {
                let steps = if *delta > 0.0 { -1 } else if *delta < 0.0 { 1 } else { 0 };
                self.scroll_by(cx, steps);
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                self.pressed = self.hit_test(*x, *y);
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let Some(pressed) = self.pressed.take() else { return };
                let Some(hit) = self.hit_test(*x, *y) else { return };
                if hit != pressed {
                    return;
                }
                match hit {
                    Hit::Open(idx) => {
                        if let Some(app) = self.apps.get(idx).cloned() {
                            self.close(cx);
                            tray::open_tray_app(&app);
                        }
                    }
                    Hit::Quit(idx) => {
                        if let Some(app) = self.apps.get(idx).cloned() {
                            tray::quit_tray_app(&app);
                            self.apps.remove(idx);
                            self.scroll = self.first_row();
                            self.hover = None;
                            self.last_bounds_px = (0, 0, 0, 0);
                            self.sync_bounds(cx);
                            cx.invalidate();
                        }
                    }
                    Hit::TaskManager => {
                        self.close(cx);
                        power::open("taskmgr.exe");
                    }
                }
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } => {
                if *msg == WM_TRAY_ICON {
                    if let Some(loader) = &self.loader {
                        let items = loader.drain();
                        if !items.is_empty() {
                            for loaded in items {
                                self.pending_raw.insert(loaded.key, loaded.icon);
                            }
                            cx.invalidate();
                        }
                    }
                } else if *msg == WM_TRAY_LIST {
                    self.loading = false;
                    let list = self.incoming.lock().ok().and_then(|mut g| g.take());
                    if let Some(list) = list {
                        self.apps = list;
                        self.scroll = self.first_row();
                        self.hover = None;
                        if cx.is_visible() {
                            self.request_icons(cx);
                            self.sync_bounds(cx);
                            cx.invalidate();
                        }
                    }
                } else if *msg == WM_KEYDOWN && *wparam as u16 == VK_ESCAPE.0 {
                    self.close(cx);
                } else if *msg == WM_KEYDOWN && *wparam as u16 == VK_DOWN.0 {
                    self.scroll_by(cx, 1);
                } else if *msg == WM_KEYDOWN && *wparam as u16 == VK_UP.0 {
                    self.scroll_by(cx, -1);
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
