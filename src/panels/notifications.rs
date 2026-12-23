//! macOS Tahoe 26 Liquid Glass Notification Center & Calendar Drawer.
//!
//! - Slides in from the right edge below the menu bar when clicking the Clock
//! - True 20 DIP GPU Liquid Glass panel (`GlassStyle::PANEL`)
//! - Interactive macOS monthly Calendar card (Today glowing in Apple Red `#FF453A`,
//!   `<` / `>` month navigation, click header to snap back to today)
//! - Native live Windows 11 notifications read directly from Windows' own
//!   `%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db` (+ WAL) via
//!   built-in `winsqlite3.dll` (zero MSIX packaging requirement, zero Windows fallback UI!),
//!   with human-readable app names, relative timestamps, Clear All, and individual dismiss.

use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use windows::core::{s, w, Result};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, LaunchTarget};
use crate::sys::power;
use crate::theme;

pub const POPUP_NAME: &str = "notifications";

const PANEL_W: f32 = 348.0;
const PAD: f32 = 14.0;
const GAP: f32 = 10.0;
const CARD_R: f32 = theme::CARD_RADIUS;
/// Notification cards visible at once; the rest scroll.
const MAX_VISIBLE: usize = 5;

const WM_NOTIF_LOADED: u32 = WM_APP + 0x430;

#[derive(Clone, Debug)]
pub(crate) struct NotifItem {
    pub id: i64,
    pub primary_id: String,
    pub tag: String,
    pub group: String,
    pub launch: Option<String>,
    pub activation_type: Option<String>,
    pub app: String,
    pub time_ago: String,
    pub title: String,
    pub body: String,
}

#[derive(Default)]
struct NotifState {
    items: Vec<NotifItem>,
    loading: bool,
}

// ---------------------------------------------------------------- Shared dismissed set
// Shared by the Notification Center and the top-right banners so a toast
// dismissed in one place never reappears in the other.

// The set is also kept in %APPDATA%\kaa\dismissed-notifications.txt, so a
// toast cleared in kaa stays cleared after kaa restarts even when Windows
// refuses to delete it from its own history.
const DISMISSED_KEEP: usize = 400;

fn dismissed_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("kaa").join("dismissed-notifications.txt"))
}

fn dismissed_set() -> &'static Mutex<HashSet<i64>> {
    static SET: OnceLock<Mutex<HashSet<i64>>> = OnceLock::new();
    SET.get_or_init(|| {
        let set = dismissed_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| t.lines().filter_map(|l| l.trim().parse::<i64>().ok()).collect())
            .unwrap_or_default();
        Mutex::new(set)
    })
}

fn save_dismissed(set: &HashSet<i64>) {
    let Some(path) = dismissed_path() else { return };
    // Database ids only grow, so the newest ids are the ones worth keeping.
    let mut ids: Vec<i64> = set.iter().copied().collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.truncate(DISMISSED_KEEP);
    let text: String = ids.iter().map(|i| format!("{i}\n")).collect();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub(crate) fn mark_dismissed(id: i64) {
    mark_dismissed_many(&[id]);
}

pub(crate) fn mark_dismissed_many(ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    if let Ok(mut g) = dismissed_set().lock() {
        g.extend(ids.iter().copied());
        save_dismissed(&g);
    }
}

/// Ask Windows to drop these toasts from its own notification history too, so
/// they leave Windows' centre and the database kaa reads. Toasts with a tag are
/// removed one by one; for Clear All, untagged toasts clear their app's history.
/// Runs on its own thread; failures only leave kaa's own dismissed set in charge.
pub(crate) fn remove_from_windows(items: Vec<(String, String, String)>, clear_untagged_apps: bool) {
    if items.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new().name("kaa-notif-clear".into()).spawn(move || {
        use windows::core::HSTRING;
        use windows::UI::Notifications::ToastNotificationManager;
        let Ok(history) = ToastNotificationManager::History() else { return };
        let mut cleared_apps: HashSet<String> = HashSet::new();
        for (app_id, tag, group) in items {
            if app_id.is_empty() {
                continue;
            }
            let app = HSTRING::from(app_id.as_str());
            let res = if !tag.is_empty() {
                history.RemoveGroupedTagWithId(&HSTRING::from(tag.as_str()), &HSTRING::from(group.as_str()), &app)
            } else if clear_untagged_apps && cleared_apps.insert(app_id.clone()) {
                history.ClearWithId(&app)
            } else {
                Ok(())
            };
            if let Err(e) = res {
                eprintln!("kaa: notification remove failed for {app_id}: {e}");
            }
        }
    });
}

pub(crate) fn is_dismissed(id: i64) -> bool {
    dismissed_set().lock().map(|g| g.contains(&id)).unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    PrevMonth,
    NextMonth,
    TodayReset,
    ClearAll,
    Dismiss(usize),
    OpenCard(usize),
}

struct NotificationView {
    glass: Glass,
    open_spring: Spring,
    hover: Option<Hit>,
    /// Hit under the cursor at MouseDown; MouseUp only acts on the same hit.
    pressed: Option<Hit>,
    /// Index of the first notification card shown.
    scroll: usize,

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
    let h_px = (430.0 * s).round() as i32;
    let rad_px = theme::PANEL_RADIUS * s;

    let glass = Glass::create_liquid(GlassStyle::PANEL, rad_px, 0, 0, w_px, h_px)?;
    let now = unsafe { GetLocalTime() };

    let view = NotificationView {
        glass,
        open_spring: Spring::bouncy(0.0),
        hover: None,
        pressed: None,
        scroll: 0,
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
            let raw = query_wpndatabase_notifications();
            let items: Vec<NotifItem> = raw.into_iter().filter(|n| !is_dismissed(n.id)).collect();
            if let Ok(mut g) = st.lock() {
                g.items = items;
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

        // 1. Date Headline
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

        // 4. Live Notification cards or sleek empty state
        let mut notif_cards = Vec::new();
        if count > 0 {
            let first = self.scroll.min(count.saturating_sub(MAX_VISIBLE));
            let show_n = count.min(MAX_VISIBLE);
            for i in first..first + show_n {
                let cr = Rect::new(PAD, y, inner_w, 64.0);
                let dis = Rect::new(cr.right() - 26.0, cr.y + 8.0, 20.0, 20.0);
                // Dismiss checked before OpenCard so clicking `x` only dismisses.
                hits.push((Hit::Dismiss(i), dis));
                hits.push((Hit::OpenCard(i), cr));
                notif_cards.push((cr, dis));
                y += 64.0 + 8.0;
            }
            y += PAD - 4.0;
        } else {
            y += 74.0 + PAD;
        }

        Layout {
            total_h: y,
            cal_card,
            prev_btn,
            next_btn,
            month_hdr,
            notif_hdr,
            clear_btn,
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

    fn item_count(&self) -> usize {
        self.state.lock().map(|g| g.items.len()).unwrap_or(0)
    }

    fn clamp_scroll(&mut self) {
        let max = self.item_count().saturating_sub(MAX_VISIBLE);
        self.scroll = self.scroll.min(max);
    }

    fn scroll_by(&mut self, cx: &mut Ctx, delta: isize) {
        let max = self.item_count().saturating_sub(MAX_VISIBLE) as isize;
        let next = (self.scroll as isize + delta).clamp(0, max) as usize;
        if next != self.scroll {
            self.scroll = next;
            self.hover = None;
            cx.invalidate();
        }
    }

    fn open(&mut self, cx: &mut Ctx) {
        self.refresh_today();
        self.view_year = self.today_year;
        self.view_month = self.today_month;
        self.hover = None;
        self.pressed = None;
        self.scroll = 0;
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
        self.pressed = None;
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

        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let idle = theme::pill_idle().mul_alpha(t);
        let hov = theme::hover_fill().mul_alpha(t);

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
            theme::APPLE_RED.alpha(t),
            Align::Left,
        );
        p.text(
            &format!("{month_name} {}", self.today_day),
            shift(Rect::new(PAD + 2.0, PAD + 16.0, w - PAD * 2.0, 26.0)),
            Font::display_semibold(21.0),
            ink,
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
                ink,
                Align::Left,
            );

            for (btn, glyph, hit) in [
                (shift(l.prev_btn), '\u{E76B}', Hit::PrevMonth),
                (shift(l.next_btn), '\u{E76C}', Hit::NextMonth),
            ] {
                if self.hover == Some(hit) {
                    p.fill_circle(btn.cx(), btn.cy(), 11.0, hov);
                }
                p.icon(glyph, btn, 10.5, sub);
            }

            // Weekday header row
            const LETTERS: [&str; 7] = ["S", "M", "T", "W", "T", "F", "S"];
            let grid_x = card.x + 10.0;
            let cell_w = (card.w - 20.0) / 7.0;
            let wk_y = card.y + 34.0;
            for (i, ch) in LETTERS.iter().enumerate() {
                let c = if i == 0 || i == 6 { muted } else { dim };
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
                    let fg = if col == 0 || col == 6 { dim } else { ink };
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
            p.text("Notifications", hr, Font::display_semibold(13.0), sub, Align::Left);
            if let Some(cb) = l.clear_btn {
                let cb = shift(cb);
                p.fill_rrect(cb, 11.0, if self.hover == Some(Hit::ClearAll) { hov } else { idle });
                p.text("Clear All", cb, Font::display_medium(10.5), ink, Align::Center);
            }
        }

        // 4. Live Notification cards or sleek empty state
        let (items, loading) = self
            .state
            .lock()
            .map(|g| (g.items.clone(), g.loading))
            .unwrap_or_default();

        if items.is_empty() {
            let empty_r = shift(Rect::new(PAD, l.notif_hdr.bottom() + 4.0, PANEL_W - PAD * 2.0, 74.0));
            p.draw_glass_card(empty_r, CARD_R, t, None);
            p.icon('\u{EA8F}', Rect::new(empty_r.x, empty_r.y + 10.0, empty_r.w, 22.0), 17.0, dim);
            let headline = if loading { "Checking Notifications…" } else { "No New Notifications" };
            p.text(
                headline,
                Rect::new(empty_r.x, empty_r.y + 34.0, empty_r.w, 18.0),
                Font::display_semibold(12.5),
                ink,
                Align::Center,
            );
            p.text(
                "You're all caught up",
                Rect::new(empty_r.x, empty_r.y + 51.0, empty_r.w, 15.0),
                Font::ui(10.5),
                dim,
                Align::Center,
            );
        } else {
            let first = self.scroll.min(items.len().saturating_sub(MAX_VISIBLE));
            let app_ink = if theme::is_dark() {
                theme::APPLE_BLUE.lerp(Color::WHITE, 0.25)
            } else {
                theme::APPLE_BLUE.lerp(Color::BLACK, 0.30)
            };
            for (k, ((cr, dis), item)) in l.notif_cards.iter().zip(items.iter().skip(first)).enumerate() {
                let i = first + k;
                let card = shift(*cr);
                let dis = shift(*dis);
                let card_hover = self.hover == Some(Hit::OpenCard(i)) || self.hover == Some(Hit::Dismiss(i));
                p.draw_glass_card(card, CARD_R, t, None);
                if card_hover {
                    p.fill_rrect(card, CARD_R, hov);
                    p.stroke_rrect(card, CARD_R, 0.85, theme::trough_border().mul_alpha(t));
                }

                let app_r = Rect::new(card.x + 12.0, card.y + 7.0, card.w - 92.0, 14.0);
                p.push_clip(app_r);
                p.text(
                    &item.app,
                    app_r,
                    Font::display_semibold(10.5),
                    app_ink.alpha(t),
                    Align::Left,
                );
                p.pop_clip();

                let time_r = Rect::new(card.right() - 82.0, card.y + 7.0, 54.0, 14.0);
                p.text(&item.time_ago, time_r, Font::ui(9.8), dim, Align::Right);

                let title_r = Rect::new(card.x + 12.0, card.y + 23.0, card.w - 26.0, 17.0);
                p.push_clip(title_r);
                p.text(&item.title, title_r, Font::display_semibold(12.5), ink, Align::Left);
                p.pop_clip();

                let body_r = Rect::new(card.x + 12.0, card.y + 41.0, card.w - 26.0, 16.0);
                p.push_clip(body_r);
                p.text(&item.body, body_r, Font::ui(11.0), sub, Align::Left);
                p.pop_clip();

                if self.hover == Some(Hit::Dismiss(i)) {
                    p.fill_circle(dis.cx(), dis.cy(), 9.0, hov);
                }
                p.icon('\u{E711}', dis, 9.5, dim);
            }

            // Scroll hint: a slim thumb on the right edge when more cards exist.
            if items.len() > MAX_VISIBLE {
                if let (Some((top, _)), Some((bot, _))) = (l.notif_cards.first(), l.notif_cards.last()) {
                    let track_y = top.y;
                    let track_h = bot.bottom() - top.y;
                    let n = items.len() as f32;
                    let thumb_h = (track_h * MAX_VISIBLE as f32 / n).max(18.0);
                    let max_first = (items.len() - MAX_VISIBLE) as f32;
                    let ty = track_y + (track_h - thumb_h) * (first as f32 / max_first.max(1.0));
                    let tr = shift(Rect::new(w - PAD * 0.5 - 1.5, ty, 3.0, thumb_h));
                    p.fill_rrect(tr, 1.5, muted);
                }
            }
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
                        let drained: Vec<NotifItem> =
                            self.state.lock().map(|mut g| g.items.drain(..).collect()).unwrap_or_default();
                        let ids: Vec<i64> = drained.iter().map(|n| n.id).collect();
                        mark_dismissed_many(&ids);
                        remove_from_windows(
                            drained.into_iter().map(|n| (n.primary_id, n.tag, n.group)).collect(),
                            true,
                        );
                        self.scroll = 0;
                        self.hover = None;
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::Dismiss(i) => {
                        let removed = self
                            .state
                            .lock()
                            .ok()
                            .and_then(|mut g| (i < g.items.len()).then(|| g.items.remove(i)));
                        if let Some(item) = removed {
                            mark_dismissed(item.id);
                            remove_from_windows(vec![(item.primary_id, item.tag, item.group)], false);
                        }
                        self.clamp_scroll();
                        self.hover = None;
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::OpenCard(i) => {
                        let clicked = self
                            .state
                            .lock()
                            .ok()
                            .and_then(|mut g| (i < g.items.len()).then(|| g.items.remove(i)));
                        if let Some(item) = clicked {
                            mark_dismissed(item.id);
                            remove_from_windows(vec![(item.primary_id.clone(), item.tag.clone(), item.group.clone())], false);
                            self.close(cx);
                            open_notification(&item);
                        }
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
                } else if *msg == WM_KEYDOWN && *wparam as u16 == VK_DOWN.0 {
                    self.scroll_by(cx, 1);
                } else if *msg == WM_KEYDOWN && *wparam as u16 == VK_UP.0 {
                    self.scroll_by(cx, -1);
                } else if *msg == WM_NOTIF_LOADED && cx.is_visible() {
                    self.clamp_scroll();
                    self.sync_bounds(cx);
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.last_bounds_px = (0, 0, 0, 0);
                    self.sync_bounds(cx);
                    cx.invalidate();
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- Native Windows wpndatabase.db reader (winsqlite3.dll)

type SqliteOpenV2 = unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type SqlitePrepareV2 =
    unsafe extern "system" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type SqliteStep = unsafe extern "system" fn(*mut c_void) -> c_int;
type SqliteColumnInt64 = unsafe extern "system" fn(*mut c_void, c_int) -> i64;
type SqliteColumnText = unsafe extern "system" fn(*mut c_void, c_int) -> *const u8;
type SqliteFinalize = unsafe extern "system" fn(*mut c_void) -> c_int;
type SqliteClose = unsafe extern "system" fn(*mut c_void) -> c_int;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
/// Open our temporary snapshot copy read-write so SQLite can map `-shm` and read live `-wal` frames!
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;

/// winsqlite3.dll entry points, resolved once for the life of the process
/// (the module stays loaded; no LoadLibrary per query).
struct SqliteApi {
    open_v2: SqliteOpenV2,
    prepare_v2: SqlitePrepareV2,
    step: SqliteStep,
    col_i64: SqliteColumnInt64,
    col_txt: SqliteColumnText,
    finalize: SqliteFinalize,
    close: SqliteClose,
}

fn sqlite_api() -> Option<&'static SqliteApi> {
    static API: OnceLock<Option<SqliteApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let dll = LoadLibraryW(w!("winsqlite3.dll")).ok()?;
        Some(SqliteApi {
            open_v2: std::mem::transmute(GetProcAddress(dll, s!("sqlite3_open_v2"))?),
            prepare_v2: std::mem::transmute(GetProcAddress(dll, s!("sqlite3_prepare_v2"))?),
            step: std::mem::transmute(GetProcAddress(dll, s!("sqlite3_step"))?),
            col_i64: std::mem::transmute(GetProcAddress(dll, s!("sqlite3_column_int64"))?),
            col_txt: std::mem::transmute(GetProcAddress(dll, s!("sqlite3_column_text"))?),
            finalize: std::mem::transmute(GetProcAddress(dll, s!("sqlite3_finalize"))?),
            close: std::mem::transmute(GetProcAddress(dll, s!("sqlite3_close"))?),
        })
    })
    .as_ref()
}

/// Serialises the snapshot copy + query: the Notification Center loader and the
/// banner watcher share one temp directory.
fn snapshot_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn wpn_dir() -> Option<PathBuf> {
    let local_app = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local_app).join("Microsoft").join("Windows").join("Notifications"))
}

/// Cheap change signature of the live database (+ WAL): modified time and length.
/// Callers compare it before paying for a full snapshot copy.
pub(crate) fn wpn_signature() -> Option<[(Option<SystemTime>, u64); 2]> {
    let dir = wpn_dir()?;
    let probe = |name: &str| -> (Option<SystemTime>, u64) {
        match std::fs::metadata(dir.join(name)) {
            Ok(m) => (m.modified().ok(), m.len()),
            Err(_) => (None, 0),
        }
    };
    let db = probe("wpndatabase.db");
    if db.0.is_none() && db.1 == 0 {
        return None;
    }
    Some([db, probe("wpndatabase.db-wal")])
}

pub(crate) fn query_wpndatabase_notifications() -> Vec<NotifItem> {
    try_query_wpndatabase().unwrap_or_default()
}

/// `None` when the database could not be copied, opened or queried (as opposed
/// to `Some(empty)` when it really holds no toasts).
pub(crate) fn try_query_wpndatabase() -> Option<Vec<NotifItem>> {
    let src_dir = wpn_dir()?;
    let src_db = src_dir.join("wpndatabase.db");
    if !src_db.exists() {
        return None;
    }
    let api = sqlite_api()?;
    let _guard = snapshot_lock().lock().unwrap_or_else(|e| e.into_inner());

    // Copy wpndatabase.db (+ WAL/SHM) to a tiny temp snapshot so we never contend with WpnUserService!
    let tmp_dir = std::env::temp_dir().join("kaa_wpn_snap");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let dst_db = tmp_dir.join("wpndatabase.db");
    if std::fs::copy(&src_db, &dst_db).is_err() {
        return None;
    }
    for ext in ["-wal", "-shm"] {
        let s = src_dir.join(format!("wpndatabase.db{ext}"));
        let d = tmp_dir.join(format!("wpndatabase.db{ext}"));
        if s.exists() {
            let _ = std::fs::copy(&s, &d);
        } else {
            let _ = std::fs::remove_file(&d);
        }
    }

    let mut out = Vec::new();
    unsafe {
        let path_c = CString::new(dst_db.to_string_lossy().as_bytes()).ok()?;
        let mut db: *mut c_void = std::ptr::null_mut();
        if (api.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READWRITE, std::ptr::null()) != SQLITE_OK
            || db.is_null()
        {
            if !db.is_null() {
                let _ = (api.close)(db);
            }
            return None;
        }

        let now_ft = current_filetime();
        // Expired toasts (ExpiryTime in the past) are gone from Windows' own centre too.
        let Ok(sql) = CString::new(format!(
            "SELECT n.Id, COALESCE(h.PrimaryId, ''), COALESCE(n.ArrivalTime, 0), COALESCE(CAST(n.Payload AS TEXT), ''), COALESCE(n.Tag, ''), COALESCE(n.\"Group\", '') \
             FROM Notification n \
             LEFT JOIN NotificationHandler h ON n.HandlerId = h.RecordId \
             WHERE LOWER(n.Type) = 'toast' \
               AND (n.ExpiryTime IS NULL OR n.ExpiryTime <= 0 OR n.ExpiryTime > {now_ft}) \
             ORDER BY n.ArrivalTime DESC \
             LIMIT 40"
        )) else {
            let _ = (api.close)(db);
            return None;
        };

        let mut stmt: *mut c_void = std::ptr::null_mut();
        let ok = (api.prepare_v2)(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) == SQLITE_OK && !stmt.is_null();
        if ok {
            while (api.step)(stmt) == SQLITE_ROW {
                let id = (api.col_i64)(stmt, 0);
                let primary_id = c_text_to_string((api.col_txt)(stmt, 1));
                let arrival_ft = (api.col_i64)(stmt, 2);
                let payload = c_text_to_string((api.col_txt)(stmt, 3));
                let tag = c_text_to_string((api.col_txt)(stmt, 4));
                let group = c_text_to_string((api.col_txt)(stmt, 5));

                let lines = extract_toast_texts(&payload);
                if lines.is_empty() {
                    continue;
                }
                let app = prettify_app_id(&primary_id);
                let title = lines[0].clone();
                let body = if lines.len() > 1 { lines[1..].join(" ") } else { String::new() };
                let time_ago = format_filetime_ago(arrival_ft, now_ft);
                let launch = extract_toast_attr(&payload, "launch");
                let activation_type = extract_toast_attr(&payload, "activationType");
                out.push(NotifItem { id, primary_id, tag, group, launch, activation_type, app, time_ago, title, body });
            }
        }
        if !stmt.is_null() {
            let _ = (api.finalize)(stmt);
        }
        let _ = (api.close)(db);
        if !ok {
            return None;
        }
    }
    Some(out)
}

unsafe fn c_text_to_string(ptr: *const u8) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        CStr::from_ptr(ptr as *const c_char).to_string_lossy().into_owned()
    }
}

fn current_filetime() -> i64 {
    let ft: FILETIME = unsafe { GetSystemTimeAsFileTime() };
    (((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)) as i64
}

fn format_filetime_ago(arrival: i64, now: i64) -> String {
    if arrival <= 0 || now <= arrival {
        return "now".into();
    }
    let secs = (now - arrival) / 10_000_000;
    if secs < 60 {
        "now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// Extract `<text ...>...</text>` text elements from Windows Toast XML payloads.
fn extract_toast_texts(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<text") {
        let after_tag = &rest[start + 5..];
        let Some(gt) = after_tag.find('>') else { break };
        if after_tag[..gt].ends_with('/') {
            rest = &after_tag[gt + 1..];
            continue;
        }
        let content_start = &after_tag[gt + 1..];
        let Some(end) = content_start.find("</text>") else { break };
        let decoded = unescape_xml(content_start[..end].trim());
        if !decoded.is_empty() {
            out.push(decoded);
        }
        rest = &content_start[end + 7..];
    }
    out
}

/// Decode XML entities in one pass (named + numeric `&#NN;` / `&#xHH;`), so
/// `&amp;lt;` stays `&lt;` instead of being decoded twice.
fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let semi = tail[1..].find(';').map(|i| i + 1).filter(|&i| i <= 12);
        let decoded = semi.and_then(|end| {
            let name = &tail[1..end];
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => {
                    if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = name.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            ch.map(|c| (c, end))
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Extract an XML attribute (e.g. `launch="..."`, `activationType="..."`) from `<toast ...>`.
fn extract_toast_attr(xml: &str, attr: &str) -> Option<String> {
    let toast_start = xml.find("<toast")?;
    let rest = &xml[toast_start..];
    let tag_end = rest.find('>')?;
    let tag = &rest[..tag_end];
    let needle = format!("{attr}=\"");
    let pos = tag.find(&needle)?;
    let val_start = &tag[pos + needle.len()..];
    let end = val_start.find('"')?;
    let val = unescape_xml(val_start[..end].trim());
    if val.is_empty() { None } else { Some(val) }
}

/// Open the exact app, URI, or Windows page associated with a clicked notification.
/// Runs the slow part (COM activation) on a worker so the UI never waits.
pub(crate) fn open_notification(item: &NotifItem) {
    // 1. Protocol URI in `<toast launch="...">` (e.g. `windowsdefender://threat`, `ms-settings:...`, `https://...`).
    if let Some(ref launch) = item.launch {
        let is_proto = item
            .activation_type
            .as_deref()
            .map(|t| t.eq_ignore_ascii_case("protocol"))
            .unwrap_or(false)
            || launch.contains("://")
            || launch.starts_with("ms-")
            || launch.starts_with("windowsdefender:")
            || launch.starts_with("mailto:");
        if is_proto {
            power::open(launch);
            return;
        }
    }

    let owned = item.clone();
    let spawned = std::thread::Builder::new().name("kaa-notif-open".into()).spawn(move || {
        // 2. Hand the toast's own arguments back to the app, exactly like Windows'
        // Notification Centre: WhatsApp opens that chat, Outlook that mail, and so on.
        let launch = owned.launch.clone().unwrap_or_default();
        if crate::sys::toast_activate::activate(&owned.primary_id, &launch) {
            return;
        }
        open_notification_fallback(&owned);
    });
    if spawned.is_err() {
        open_notification_fallback(item);
    }
}

/// Apps without an activator: focus their window, map Windows system toasts to the
/// right Settings page, or just launch the app.
fn open_notification_fallback(item: &NotifItem) {
    let pid_raw = item.primary_id.trim();
    let expanded = expand_known_folder(pid_raw);
    let lower = expanded.to_ascii_lowercase();

    // 2. If the app already has an open/minimized window, focus & restore it immediately!
    let running = apps::enumerate_apps();
    for grp in &running {
        let aumid_hit = grp
            .aumid
            .as_deref()
            .map(|a| a.eq_ignore_ascii_case(pid_raw))
            .unwrap_or(false);
        let exe_hit = grp
            .exe_path
            .as_deref()
            .map(|p| p.eq_ignore_ascii_case(&expanded))
            .unwrap_or(false);
        let name_hit = !item.app.is_empty()
            && item.app != "System"
            && grp.display_name.eq_ignore_ascii_case(&item.app);
        let defender_hit = (lower.contains("defender") || lower.contains("security"))
            && grp
                .aumid
                .as_deref()
                .map(|a| a.to_ascii_lowercase().contains("sechealthui"))
                .unwrap_or(false);
        if (aumid_hit || exe_hit || defender_hit || name_hit) && !grp.windows.is_empty() {
            apps::activate_window(grp.windows[0].hwnd);
            return;
        }
    }

    // 3. Known Windows system toast handlers. Generic words like "power" or
    // "network" only count for Windows' own system AUMIDs (not PowerShell etc.).
    let is_system = lower.starts_with("windows.systemtoast")
        || lower.starts_with("microsoft.windows.")
        || lower.starts_with("windows.")
        || lower.contains("systemsettings");
    if lower.contains("defender") || lower.contains("securitycenter") || lower.contains("sechealth") {
        power::open("windowsdefender:");
        return;
    }
    if lower.contains("windowsupdate") {
        power::open("ms-settings:windowsupdate");
        return;
    }
    if is_system && (lower.contains("bth") || lower.contains("bluetooth")) {
        power::open("ms-settings:bluetooth");
        return;
    }
    if is_system && (lower.contains("wifi") || lower.contains("network")) {
        power::open("ms-settings:network-wifi");
        return;
    }
    if is_system && (lower.contains("battery") || lower.contains("power")) {
        power::open("ms-settings:powersleep");
        return;
    }
    if lower.contains("explorer") {
        if crate::config::finder_use_for_shortcuts() {
            crate::app::post(AppEvent::ToggleFinder);
        } else {
            power::open("explorer.exe");
        }
        return;
    }

    // 4. UWP / MSIX AUMID or Desktop AppUserModelID or executable path.
    if pid_raw.contains('!') {
        apps::launch(&LaunchTarget::AppsFolder(pid_raw.to_string()));
    } else if std::path::Path::new(&expanded).exists() {
        apps::launch(&LaunchTarget::Exe(expanded));
    } else if !pid_raw.is_empty() {
        apps::launch(&LaunchTarget::AppsFolder(pid_raw.to_string()));
    }
}

fn expand_known_folder(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('{') {
        if let Some(end) = rest.find('}') {
            let guid = rest[..end].to_ascii_uppercase();
            let tail = &rest[end + 1..];
            let base = match guid.as_str() {
                "6D809377-6AF0-444B-8957-A3773F02200E" | "905E63B6-C1BF-494E-B29C-65B732D3D21A" => {
                    std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into())
                }
                "7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E" => {
                    std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into())
                }
                "1AC14E77-02E7-4E5D-B744-2EB1AE5198B7" => {
                    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
                    format!(r"{win}\System32")
                }
                "D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27" => {
                    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
                    format!(r"{win}\SysWOW64")
                }
                "F38BF404-1D43-42F2-9305-67DE0B28FC23" => {
                    std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
                }
                "F1B32785-6FBA-4FCF-9D55-7B8E7F157091" => std::env::var("LOCALAPPDATA").unwrap_or_default(),
                "3EB685DB-65F9-4CF6-A03A-E3EF65729F3D" => std::env::var("APPDATA").unwrap_or_default(),
                "5E6C858F-0E22-4760-9AFE-EA3317B67173" => std::env::var("USERPROFILE").unwrap_or_default(),
                _ => String::new(),
            };
            if !base.is_empty() {
                return format!("{base}{tail}");
            }
        }
    }
    s.to_string()
}

fn prettify_app_id(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("whatsapp") {
        return "WhatsApp".into();
    }
    if lower.contains("msedge") || lower.contains("microsoftedge") {
        return "Microsoft Edge".into();
    }
    if lower.contains("chrome") {
        return "Google Chrome".into();
    }
    if lower.contains("snapchat") {
        return "Snapchat".into();
    }
    if lower.contains("applemusic") {
        return "Apple Music".into();
    }
    if lower.contains("security") {
        return "Windows Security".into();
    }
    if lower.contains("outlook") || lower.contains("mail") {
        return "Mail".into();
    }
    if lower.contains("powershell") {
        return "PowerShell".into();
    }
    if lower.contains("windowsterminal") {
        return "Terminal".into();
    }
    if lower.contains("explorer") {
        return "Finder".into();
    }
    if lower.contains("telegram") {
        return "Telegram".into();
    }
    if lower.contains("discord") {
        return "Discord".into();
    }
    if lower.contains("spotify") {
        return "Spotify".into();
    }
    if lower.contains("windowsstore") {
        return "App Store".into();
    }
    // Strip .exe / !App / publisher hash BEFORE extracting the clean app leaf name.
    let base = raw.split('!').next().unwrap_or(raw);
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base);
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base);
    let base = base.split('_').next().unwrap_or(base);
    let leaf = base.rsplit('.').next().unwrap_or(base);
    if leaf.is_empty() { "System".into() } else { leaf.to_string() }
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
