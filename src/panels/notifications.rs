//! macOS Tahoe 26 Liquid Glass Notification Center & Calendar Drawer.
//!
//! - Slides in from the right edge below the menu bar when clicking the Clock
//! - True 20 DIP GPU Liquid Glass panel (`GlassStyle::PANEL`)
//! - Interactive macOS monthly Calendar card (Today glowing in Apple Red `#FF453A`,
//!   `<` / `>` month navigation, click header to snap back to today)
//! - Live Windows Notifications via WinRT `UserNotificationListener` with Clear All,
//!   individual dismiss, and graceful one-click fallback to Windows Notifications (`Win+N`)
//!   when Windows restricts toast history for unpackaged apps.

use std::sync::{Arc, Mutex};

use windows::core::Result;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_ESCAPE,
    VK_LWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::theme;

pub const POPUP_NAME: &str = "notifications";

const PANEL_W: f32 = 348.0;
const PAD: f32 = 14.0;
const GAP: f32 = 10.0;
const CARD_R: f32 = theme::CARD_RADIUS;

const WM_NOTIF_LOADED: u32 = WM_APP + 0x430;

#[derive(Clone)]
struct NotifItem {
    id: u32,
    app: String,
    title: String,
    body: String,
}

#[derive(Default)]
struct NotifState {
    items: Vec<NotifItem>,
    access_denied: bool,
    loading: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    PrevMonth,
    NextMonth,
    TodayReset,
    ClearAll,
    OpenWinNotif,
    Dismiss(usize),
}

struct NotificationView {
    glass: Glass,
    open_spring: Spring,
    hover: Option<Hit>,

    view_year: i32,
    view_month: u32, // 1..=12
    today_year: i32,
    today_month: u32,
    today_day: u32,
    today_weekday: u16,

    state: Arc<Mutex<NotifState>>,
    last_bounds_px: (i32, i32, i32, i32),
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (470.0 * s).round() as i32;
    let rad_px = theme::PANEL_RADIUS * s;

    let glass = Glass::create_liquid(GlassStyle::PANEL, rad_px, 0, 0, w_px, h_px)?;
    let now = unsafe { GetLocalTime() };

    let view = NotificationView {
        glass,
        open_spring: Spring::bouncy(0.0),
        hover: None,
        view_year: now.wYear as i32,
        view_month: now.wMonth as u32,
        today_year: now.wYear as i32,
        today_month: now.wMonth as u32,
        today_day: now.wDay as u32,
        today_weekday: now.wDayOfWeek,
        state: Arc::new(Mutex::new(NotifState::default())),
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
    cal_card: Rect,
    prev_btn: Rect,
    next_btn: Rect,
    month_hdr: Rect,
    notif_hdr: Rect,
    clear_btn: Option<Rect>,
    open_win_btn: Rect,
    notif_cards: Vec<(Rect, Rect)>, // (card, dismiss_btn)
    hits: Vec<(Hit, Rect)>,
}

impl NotificationView {
    fn refresh_today(&mut self) {
        let now = unsafe { GetLocalTime() };
        self.today_year = now.wYear as i32;
        self.today_month = now.wMonth as u32;
        self.today_day = now.wDay as u32;
        self.today_weekday = now.wDayOfWeek;
    }

    fn fetch_notifications(&self, hwnd: HWND) {
        let st = self.state.clone();
        if let Ok(mut g) = st.lock() {
            g.loading = true;
        }
        let target = hwnd.0 as isize;
        std::thread::spawn(move || {
            let (items, denied) = query_windows_notifications();
            if let Ok(mut g) = st.lock() {
                g.items = items;
                g.access_denied = denied;
                g.loading = false;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_NOTIF_LOADED, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn compute_layout(&self) -> Layout {
        let inner_w = PANEL_W - PAD * 2.0;
        let mut y = PAD;
        let mut hits = Vec::new();

        // 1. Date Headline (44 DIP)
        y += 46.0;

        // 2. macOS Monthly Calendar Glass Card
        let rows = calendar_rows(self.view_year, self.view_month);
        let cal_h = 34.0 + 20.0 + rows as f32 * 28.0 + 10.0;
        let cal_card = Rect::new(PAD, y, inner_w, cal_h);
        let prev_btn = Rect::new(cal_card.right() - 56.0, cal_card.y + 7.0, 24.0, 24.0);
        let next_btn = Rect::new(cal_card.right() - 28.0, cal_card.y + 7.0, 24.0, 24.0);
        let month_hdr = Rect::new(cal_card.x + 12.0, cal_card.y + 6.0, cal_card.w - 76.0, 26.0);
        hits.push((Hit::PrevMonth, prev_btn));
        hits.push((Hit::NextMonth, next_btn));
        hits.push((Hit::TodayReset, month_hdr));
        y += cal_h + GAP + 2.0;

        // 3. Notifications section header
        let notif_hdr = Rect::new(PAD, y, inner_w, 24.0);
        let count = self.state.lock().map(|g| g.items.len()).unwrap_or(0);
        let clear_btn = if count > 0 {
            let r = Rect::new(notif_hdr.right() - 62.0, notif_hdr.y + 1.0, 62.0, 22.0);
            hits.push((Hit::ClearAll, r));
            Some(r)
        } else {
            None
        };
        y += 28.0;

        // 4. Notification cards (or sleek empty state card)
        let mut notif_cards = Vec::new();
        if count > 0 {
            let show_n = count.min(4);
            for i in 0..show_n {
                let cr = Rect::new(PAD, y, inner_w, 62.0);
                let dis = Rect::new(cr.right() - 26.0, cr.y + 8.0, 20.0, 20.0);
                hits.push((Hit::Dismiss(i), dis));
                notif_cards.push((cr, dis));
                y += 62.0 + 8.0;
            }
        } else {
            y += 74.0 + 8.0;
        }

        // 5. Sleek footer pill to open native Windows Notifications drawer if desired
        let open_win_btn = Rect::new(PAD, y, inner_w, 32.0);
        hits.push((Hit::OpenWinNotif, open_win_btn));
        y += 32.0 + PAD;

        Layout {
            total_h: y,
            cal_card,
            prev_btn,
            next_btn,
            month_hdr,
            notif_hdr,
            clear_btn,
            open_win_btn,
            notif_cards,
            hits,
        }
    }

    fn sync_bounds(&mut self, cx: &mut Ctx) {
        let l = self.compute_layout();
        let mon = monitor::primary();
        let s = mon.scale;
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (l.total_h * s).round() as i32;
        let margin = (10.0 * s).round() as i32;
        let top_bar = (36.0 * s).round() as i32;

        let x = mon.rect.right - w_px - margin;
        let y = (mon.rect.top + top_bar).clamp(mon.rect.top + margin, mon.rect.bottom - h_px - margin);

        let b = (x, y, w_px, h_px);
        if b != self.last_bounds_px {
            self.last_bounds_px = b;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        }
    }

    fn open(&mut self, cx: &mut Ctx) {
        self.refresh_today();
        self.view_year = self.today_year;
        self.view_month = self.today_month;
        self.hover = None;
        self.fetch_notifications(cx.hwnd());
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
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        let l = self.compute_layout();
        for (h, r) in &l.hits {
            if r.contains(x, y) {
                return Some(*h);
            }
        }
        None
    }
}

impl View for NotificationView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dx = (1.0 - t) * 16.0;
        let shift = |r: Rect| Rect::new(r.x + dx, r.y, r.w, r.h);

        // Main Crystal iOS 26 Liquid Glass panel shell
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), theme::PANEL_RADIUS, t, 0.34);

        let l = self.compute_layout();

        // 1. macOS Date Headline
        const FULL_DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        const FULL_MONTHS: [&str; 12] = [
            "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
            "November", "December",
        ];
        let day_name = FULL_DAYS[(self.today_weekday as usize) % 7];
        let month_name = FULL_MONTHS[((self.today_month as usize).max(1) - 1) % 12];
        p.text(
            day_name,
            shift(Rect::new(PAD + 2.0, PAD, w - PAD * 2.0, 16.0)),
            Font::display_semibold(12.0),
            theme::APPLE_RED.lerp(Color::WHITE, 0.15).alpha(t),
            Align::Left,
        );
        p.text(
            &format!("{month_name} {}", self.today_day),
            shift(Rect::new(PAD + 2.0, PAD + 16.0, w - PAD * 2.0, 26.0)),
            Font::display_semibold(21.0),
            Color::WHITE.alpha(t),
            Align::Left,
        );

        // 2. macOS Monthly Calendar Glass Card
        {
            let card = shift(l.cal_card);
            p.draw_glass_card(card, CARD_R, t, None);

            let view_m_name = FULL_MONTHS[((self.view_month as usize).max(1) - 1) % 12];
            p.text(
                &format!("{view_m_name} {}", self.view_year),
                shift(l.month_hdr),
                Font::display_semibold(13.0),
                Color::WHITE.alpha(0.95 * t),
                Align::Left,
            );

            for (btn, glyph, hit) in [
                (shift(l.prev_btn), '\u{E76B}', Hit::PrevMonth),
                (shift(l.next_btn), '\u{E76C}', Hit::NextMonth),
            ] {
                if self.hover == Some(hit) {
                    p.fill_circle(btn.cx(), btn.cy(), 11.0, Color::WHITE.alpha(0.16 * t));
                }
                p.icon(glyph, btn, 10.5, theme::SUBTEXT1.alpha(t));
            }

            // Weekday header row
            const LETTERS: [&str; 7] = ["S", "M", "T", "W", "T", "F", "S"];
            let grid_x = card.x + 10.0;
            let cell_w = (card.w - 20.0) / 7.0;
            let wk_y = card.y + 34.0;
            for (i, ch) in LETTERS.iter().enumerate() {
                let c = if i == 0 || i == 6 { theme::OVERLAY0.alpha(t) } else { theme::SUBTEXT0.alpha(t) };
                p.text(ch, Rect::new(grid_x + i as f32 * cell_w, wk_y, cell_w, 18.0), Font::display_semibold(10.5), c, Align::Center);
            }

            // Calendar day cells
            let first_wd = weekday_of(self.view_year, self.view_month, 1);
            let days = days_in_month(self.view_year, self.view_month);
            let mut row = 0usize;
            let mut col = first_wd;
            let start_y = wk_y + 20.0;

            for d in 1..=days {
                let cell = Rect::new(grid_x + col as f32 * cell_w, start_y + row as f32 * 28.0, cell_w, 26.0);
                let is_today = self.view_year == self.today_year
                    && self.view_month == self.today_month
                    && d == self.today_day;

                if is_today {
                    p.fill_circle(cell.cx(), cell.cy(), 11.5, theme::APPLE_RED.alpha(t));
                    p.text(&d.to_string(), cell, Font::display_semibold(12.0), Color::WHITE.alpha(t), Align::Center);
                } else {
                    let fg = if col == 0 || col == 6 {
                        theme::SUBTEXT0.alpha(t)
                    } else {
                        Color::WHITE.alpha(0.92 * t)
                    };
                    p.text(&d.to_string(), cell, Font::display_medium(12.0), fg, Align::Center);
                }
                col += 1;
                if col == 7 {
                    col = 0;
                    row += 1;
                }
            }
        }

        // 3. Notifications header
        {
            let hr = shift(l.notif_hdr);
            p.text("Notifications", hr, Font::display_semibold(13.0), theme::SUBTEXT1.alpha(t), Align::Left);
            if let Some(cb) = l.clear_btn {
                let cb = shift(cb);
                let bg = if self.hover == Some(Hit::ClearAll) {
                    Color::WHITE.alpha(0.22 * t)
                } else {
                    Color::WHITE.alpha(0.12 * t)
                };
                p.fill_rrect(cb, 11.0, bg);
                p.text("Clear All", cb, Font::display_medium(10.5), Color::WHITE.alpha(0.92 * t), Align::Center);
            }
        }

        // 4. Notification cards or empty state
        let (items, denied, loading) = self
            .state
            .lock()
            .map(|g| (g.items.clone(), g.access_denied, g.loading))
            .unwrap_or_default();

        if items.is_empty() {
            let empty_r = shift(Rect::new(PAD, l.notif_hdr.bottom() + 4.0, PANEL_W - PAD * 2.0, 74.0));
            p.draw_glass_card(empty_r, CARD_R, t, None);
            p.icon('\u{EA8F}', Rect::new(empty_r.x, empty_r.y + 10.0, empty_r.w, 22.0), 17.0, theme::SUBTEXT0.alpha(t));
            let headline = if loading {
                "Checking Notifications…"
            } else {
                "No New Notifications"
            };
            p.text(headline, Rect::new(empty_r.x, empty_r.y + 34.0, empty_r.w, 18.0), Font::display_semibold(12.5), Color::WHITE.alpha(0.88 * t), Align::Center);
            let sub = if denied {
                "Windows toast history requires Notification Access"
            } else {
                "You're all caught up"
            };
            p.text(sub, Rect::new(empty_r.x, empty_r.y + 51.0, empty_r.w, 15.0), Font::ui(10.5), theme::OVERLAY1.alpha(t), Align::Center);
        } else {
            for (i, ((cr, dis), item)) in l.notif_cards.iter().zip(items.iter()).enumerate() {
                let card = shift(*cr);
                let dis = shift(*dis);
                p.draw_glass_card(card, CARD_R, t, None);

                let app_r = Rect::new(card.x + 12.0, card.y + 7.0, card.w - 44.0, 14.0);
                p.push_clip(app_r);
                p.text(&item.app, app_r, Font::display_semibold(10.5), theme::APPLE_BLUE.lerp(Color::WHITE, 0.25).alpha(t), Align::Left);
                p.pop_clip();

                let title_r = Rect::new(card.x + 12.0, card.y + 22.0, card.w - 24.0, 17.0);
                p.push_clip(title_r);
                p.text(&item.title, title_r, Font::display_semibold(12.5), Color::WHITE.alpha(t), Align::Left);
                p.pop_clip();

                let body_r = Rect::new(card.x + 12.0, card.y + 39.0, card.w - 24.0, 16.0);
                p.push_clip(body_r);
                p.text(&item.body, body_r, Font::ui(11.0), theme::SUBTEXT0.alpha(t), Align::Left);
                p.pop_clip();

                if self.hover == Some(Hit::Dismiss(i)) {
                    p.fill_circle(dis.cx(), dis.cy(), 9.0, Color::WHITE.alpha(0.18 * t));
                }
                p.icon('\u{E711}', dis, 9.5, theme::OVERLAY1.alpha(t));
            }
        }

        // 5. Open Windows Notifications pill button
        {
            let btn = shift(l.open_win_btn);
            let hovered = self.hover == Some(Hit::OpenWinNotif);
            p.draw_glass_card(btn, 10.0, t, None);
            if hovered {
                p.fill_rrect(btn, 10.0, Color::WHITE.alpha(0.10 * t));
            }
            p.text("Open Windows Notifications", btn, Font::display_medium(12.0), Color::WHITE.alpha(0.90 * t), Align::Center);
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleNotifications) => {
                if cx.is_visible() {
                    self.close(cx);
                } else {
                    self.open(cx);
                }
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(POPUP_NAME) && cx.is_visible() {
                    self.close(cx);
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
            Event::MouseUp { x, y, button: Button::Left } => {
                let Some(hit) = self.hit_test(*x, *y) else { return };
                match hit {
                    Hit::PrevMonth => {
                        if self.view_month == 1 {
                            self.view_month = 12;
                            self.view_year -= 1;
                        } else {
                            self.view_month -= 1;
                        }
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::NextMonth => {
                        if self.view_month == 12 {
                            self.view_month = 1;
                            self.view_year += 1;
                        } else {
                            self.view_month += 1;
                        }
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::TodayReset => {
                        self.view_year = self.today_year;
                        self.view_month = self.today_month;
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::ClearAll => {
                        if let Ok(mut g) = self.state.lock() {
                            g.items.clear();
                        }
                        std::thread::spawn(|| {
                            if let Ok(listener) = UserNotificationListener::Current() {
                                let _ = listener.ClearNotifications();
                            }
                        });
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::Dismiss(i) => {
                        let id = self.state.lock().ok().and_then(|mut g| {
                            if i < g.items.len() { Some(g.items.remove(i).id) } else { None }
                        });
                        if let Some(id) = id {
                            std::thread::spawn(move || {
                                if let Ok(listener) = UserNotificationListener::Current() {
                                    let _ = listener.RemoveNotification(id);
                                }
                            });
                        }
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::OpenWinNotif => {
                        self.close(cx);
                        send_win_n();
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
                if *msg == WM_KEYDOWN && *wparam as u16 == VK_ESCAPE.0 {
                    self.close(cx);
                } else if *msg == WM_NOTIF_LOADED && cx.is_visible() {
                    self.sync_bounds(cx);
                    cx.invalidate();
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- WinRT Notification Listener

fn query_windows_notifications() -> (Vec<NotifItem>, bool) {
    let Ok(listener) = UserNotificationListener::Current() else {
        return (Vec::new(), true);
    };
    let access = listener
        .RequestAccessAsync()
        .ok()
        .and_then(|op| op.get().ok())
        .unwrap_or(UserNotificationListenerAccessStatus::Denied);
    if access != UserNotificationListenerAccessStatus::Allowed {
        return (Vec::new(), true);
    }
    let Ok(op) = listener.GetNotificationsAsync(NotificationKinds::Toast) else {
        return (Vec::new(), false);
    };
    let Ok(list) = op.get() else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    let count = list.Size().unwrap_or(0);
    for i in 0..count {
        let Ok(n) = list.GetAt(i) else { continue };
        let id = n.Id().unwrap_or(0);
        let app = "Notification".to_string();

        let mut lines = Vec::new();
        if let Ok(notif) = n.Notification() {
            if let Ok(vis) = notif.Visual() {
                if let Ok(template) = KnownNotificationBindings::ToastGeneric() {
                    if let Ok(binding) = vis.GetBinding(&template) {
                        if let Ok(texts) = binding.GetTextElements() {
                            for ti in 0..texts.Size().unwrap_or(0) {
                                if let Ok(el) = texts.GetAt(ti) {
                                    if let Ok(t) = el.Text() {
                                        let s = t.to_string();
                                        if !s.trim().is_empty() {
                                            lines.push(s);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let title = lines.first().cloned().unwrap_or_else(|| "Notification".into());
        let body = if lines.len() > 1 { lines[1..].join(" ") } else { String::new() };
        out.push(NotifItem { id, app, title, body });
    }
    out.reverse();
    (out, false)
}

fn send_win_n() {
    let k = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [k(VK_LWIN, false), k(VIRTUAL_KEY(b'N' as u16), false), k(VIRTUAL_KEY(b'N' as u16), true), k(VK_LWIN, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

// ---------------------------------------------------------------- Calendar math

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap(y) { 29 } else { 28 },
        _ => 30,
    }
}

/// 0 = Sunday .. 6 = Saturday (Sakamoto's algorithm).
fn weekday_of(y: i32, m: u32, d: u32) -> usize {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let idx = (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d as i32).rem_euclid(7);
    idx as usize
}

fn calendar_rows(y: i32, m: u32) -> usize {
    let total = weekday_of(y, m, 1) + days_in_month(y, m) as usize;
    (total + 6) / 7
}
