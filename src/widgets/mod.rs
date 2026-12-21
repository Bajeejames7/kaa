//! Native Rust iOS 26 / macOS Tahoe 26 Crystal Liquid Glass Desktop Widgets.
//!
//! Replaces Rainmeter completely using ONE shared GPU Composition HostBackdrop
//! glass layer + ONE Direct2D desktop-pinned (`HWND_BOTTOM`) surface:
//! - Left column: Greeting pill, Hero Lock-Screen Clock, Weather card, Monthly Calendar
//! - Center-right column: Live MikroTik Network / Router monitor + Movie Night toggle
//! - Right column: System Activity Rings (CPU / RAM / Disk / Battery) + Quick Access folders
//!
//! Skips telemetry polling & repaints whenever a maximised window covers the desktop
//! (~0.0% idle CPU while working in apps!).

mod telemetry;

use std::sync::{Arc, Mutex};

use windows::core::{w, HSTRING, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsZoomed, PostMessageW, SetTimer, SetWindowPos, HWND_BOTTOM, HTCLIENT, HTTRANSPARENT,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNORMAL, WINDOWPOS, WM_APP, WM_NCHITTEST, WM_WINDOWPOSCHANGING,
};

use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::power;
use crate::theme;

use self::telemetry::{CpuSample, MovieNightState, RouterData, SysStats, WeatherData};

const TIMER_SYS: usize = 71;
const TIMER_NET: usize = 72;
const TIMER_WEATHER: usize = 73;
const TIMER_CLOCK: usize = 74;

const WM_WIDGET_WEATHER: u32 = WM_APP + 0x610;
const WM_WIDGET_ROUTER: u32 = WM_APP + 0x611;

const CARD_R: f32 = 22.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    CalPrev,
    CalNext,
    CalToday,
    QuickFolder(usize),
    MovieToggle,
    NetRow(usize),
    NetCap(usize),
    NetPort(usize),
    NetOpenPanel,
}

const QUICK_FOLDERS: [(&str, char, u32, &str); 8] = [
    ("Desktop", '\u{E7F4}', 0xB4BEFE, r"C:\Users\James\OneDrive\Desktop"),
    ("Downloads", '\u{E896}', 0x64D2FF, r"C:\Users\James\Downloads"),
    ("Android test apps", '\u{E8EA}', 0x30D158, r"C:\Users\James\OneDrive\Desktop\Android test apps"),
    ("APKs", '\u{E7B8}', 0x30D158, r"C:\Users\James\OneDrive\Desktop\APKs"),
    ("Interschool app images", '\u{EB9F}', 0xFF9F0A, r"C:\Users\James\OneDrive\Desktop\interschool_app_images"),
    ("Router config", '\u{E701}', 0x0A84FF, r"C:\Users\James\OneDrive\Desktop\router_config"),
    ("TP-Link recovery", '\u{E90F}', 0xFFD60A, r"C:\Users\James\OneDrive\Desktop\tplink_recovery"),
    ("Recycle Bin", '\u{E74D}', 0xFF453A, "shell:RecycleBinFolder"),
];

struct AsyncShared {
    weather: WeatherData,
    router: RouterData,
}

struct WidgetLayout {
    greeting: Rect,
    clock: Rect,
    date: Rect,
    weather: Rect,
    calendar: Rect,
    cal_prev: Rect,
    cal_next: Rect,
    cal_hdr: Rect,
    network: Rect,
    movie: Rect,
    movie_btn: Rect,
    system: Rect,
    quick: Rect,
    quick_rows: [Rect; 8],
    net_rows: Vec<(Rect, Rect)>, // (row_hit, pill_hit)
    net_ports: Vec<Rect>,
    net_panel_btn: Rect,
}

impl WidgetLayout {
    fn compute(w: f32, h: f32) -> WidgetLayout {
        let left_x = 56.0;
        let left_w = 340.0;
        let right_w = 356.0;
        let right_x = (w - right_w - 44.0).max(left_x + left_w + 40.0);
        let mid_w = 368.0;
        let mid_x = (right_x - mid_w - 20.0).max(left_x + left_w + 20.0);

        let top_y = 26.0;
        let greeting = Rect::new(left_x, top_y, 198.0, 32.0);
        let clock = Rect::new(left_x - 4.0, top_y + 44.0, left_w, 86.0);
        let date = Rect::new(left_x + 2.0, top_y + 134.0, left_w, 26.0);

        let weather = Rect::new(left_x, top_y + 178.0, left_w, 168.0);
        let calendar = Rect::new(left_x, weather.bottom() + 18.0, left_w, 262.0);
        let cal_prev = Rect::new(calendar.right() - 62.0, calendar.y + 12.0, 24.0, 24.0);
        let cal_next = Rect::new(calendar.right() - 34.0, calendar.y + 12.0, 24.0, 24.0);
        let cal_hdr = Rect::new(calendar.x + 18.0, calendar.y + 12.0, 180.0, 24.0);

        let net_h = (h - top_y - 252.0).clamp(390.0, 456.0);
        let network = Rect::new(mid_x, top_y, mid_w, net_h);
        let movie = Rect::new(mid_x, network.bottom() + 18.0, mid_w, 152.0);
        let movie_btn = Rect::new(movie.right() - 122.0, movie.bottom() - 48.0, 102.0, 32.0);

        let system = Rect::new(right_x, top_y, right_w, 224.0);
        let quick = Rect::new(right_x, system.bottom() + 18.0, right_w, 384.0);

        let mut quick_rows = [Rect::default(); 8];
        for i in 0..8 {
            quick_rows[i] = Rect::new(quick.x + 12.0, quick.y + 52.0 + i as f32 * 39.0, quick.w - 24.0, 35.0);
        }

        let mut net_rows = Vec::new();
        for i in 0..6 {
            let ry = network.y + 54.0 + i as f32 * 44.0;
            let row = Rect::new(network.x + 12.0, ry, network.w - 24.0, 40.0);
            let pill = Rect::new(row.right() - 82.0, row.y + 8.0, 76.0, 24.0);
            net_rows.push((row, pill));
        }

        let port_y = network.bottom() - 68.0;
        let pw = (network.w - 44.0) / 2.0;
        let net_ports = vec![
            Rect::new(network.x + 16.0, port_y, pw, 26.0),
            Rect::new(network.x + 28.0 + pw, port_y, pw, 26.0),
        ];
        let net_panel_btn = Rect::new(network.right() - 110.0, network.bottom() - 32.0, 94.0, 22.0);

        WidgetLayout {
            greeting,
            clock,
            date,
            weather,
            calendar,
            cal_prev,
            cal_next,
            cal_hdr,
            network,
            movie,
            movie_btn,
            system,
            quick,
            quick_rows,
            net_rows,
            net_ports,
            net_panel_btn,
        }
    }

    fn glass_cards_px(&self, scale: f32) -> Vec<(f32, f32, f32, f32, f32)> {
        let cards = [
            (self.greeting, 16.0),
            (self.weather, CARD_R),
            (self.calendar, CARD_R),
            (self.network, CARD_R),
            (self.movie, CARD_R),
            (self.system, CARD_R),
            (self.quick, CARD_R),
        ];
        cards
            .into_iter()
            .map(|(r, rad)| (r.x * scale, r.y * scale, r.w * scale, r.h * scale, rad * scale))
            .collect()
    }
}

struct DesktopWidgetsView {
    glass: Glass,
    cpu_prev: CpuSample,
    sys: SysStats,
    movie: MovieNightState,
    shared: Arc<Mutex<AsyncShared>>,
    hover: Option<Hit>,
    switching_movie: bool,
    view_year: i32,
    view_month: u32,
}

pub struct WidgetsHandle {
    pub surface: Surface,
    pub glass: Glass,
}

pub fn create() -> Result<WidgetsHandle> {
    let mon = monitor::primary();
    let s = mon.scale;
    let top_px = (28.0 * s).round() as i32;
    let x = mon.rect.left;
    let y = mon.rect.top + top_px;
    let w_px = mon.width();
    let h_px = (mon.height() - top_px).max(1);

    let layout = WidgetLayout::compute(w_px as f32 / s, h_px as f32 / s);
    let cards_px = layout.glass_cards_px(s);
    let glass = Glass::create_desktop_cards(GlassStyle::PANEL, x, y, w_px, h_px, &cards_px)?;

    let now = unsafe { GetLocalTime() };
    let mut cpu_prev = CpuSample::default();
    let _ = telemetry::sample_cpu(&mut cpu_prev);
    let sys = telemetry::query_sys_stats(&mut cpu_prev);
    let movie = telemetry::read_movie_night_state();

    let shared = Arc::new(Mutex::new(AsyncShared {
        weather: WeatherData::default(),
        router: RouterData::default(),
    }));

    let view = DesktopWidgetsView {
        glass,
        cpu_prev,
        sys,
        movie,
        shared: shared.clone(),
        hover: None,
        switching_movie: false,
        view_year: now.wYear as i32,
        view_month: now.wMonth as u32,
    };

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: false, activatable: false, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )?;

    // Pin both Glass and Surface firmly at HWND_BOTTOM (desktop layer, behind all app windows).
    unsafe {
        let _ = SetWindowPos(glass.hwnd, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = SetWindowPos(surface.hwnd, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    glass.show();
    surface.show(false);
    unsafe {
        let _ = SetWindowPos(glass.hwnd, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        SetTimer(surface.hwnd, TIMER_SYS, 3000, None);
        SetTimer(surface.hwnd, TIMER_NET, 4000, None);
        SetTimer(surface.hwnd, TIMER_WEATHER, 30 * 60 * 1000, None);
        SetTimer(surface.hwnd, TIMER_CLOCK, ms_to_next_minute(), None);
    }

    // Initial background fetch of weather + router-widget
    spawn_weather_fetch(shared.clone(), surface.hwnd);
    spawn_router_fetch(shared, surface.hwnd, true);

    Ok(WidgetsHandle { surface, glass })
}

fn spawn_weather_fetch(shared: Arc<Mutex<AsyncShared>>, notify: HWND) {
    let target = notify.0 as isize;
    let _ = std::thread::Builder::new().name("kaa-weather".into()).spawn(move || {
        if let Some(wx) = telemetry::fetch_weather() {
            if let Ok(mut g) = shared.lock() {
                g.weather = wx;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_WIDGET_WEATHER, WPARAM(0), LPARAM(0));
            }
        }
    });
}

fn spawn_router_fetch(shared: Arc<Mutex<AsyncShared>>, notify: HWND, start_if_offline: bool) {
    let target = notify.0 as isize;
    let _ = std::thread::spawn(move || {
        if let Some(r) = telemetry::fetch_router_widget() {
            let changed = if let Ok(mut g) = shared.lock() {
                if g.router != r {
                    g.router = r;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                unsafe {
                    let _ = PostMessageW(HWND(target as *mut _), WM_WIDGET_ROUTER, WPARAM(0), LPARAM(0));
                }
            }
        } else if start_if_offline {
            telemetry::ensure_router_backend();
        }
    });
}

fn ms_to_next_minute() -> u32 {
    let t = unsafe { GetLocalTime() };
    let ms = t.wMilliseconds as u32;
    (60 - (t.wSecond as u32).min(59)) * 1000 - ms.min(999) + 50
}

/// Skip background polling/painting when a maximised app completely covers the desktop!
fn is_desktop_occluded() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        !fg.is_invalid() && IsZoomed(fg).as_bool()
    }
}

impl DesktopWidgetsView {
    fn hit_test(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Hit> {
        let l = WidgetLayout::compute(w, h);
        if l.cal_prev.contains(x, y) {
            return Some(Hit::CalPrev);
        }
        if l.cal_next.contains(x, y) {
            return Some(Hit::CalNext);
        }
        if l.cal_hdr.contains(x, y) {
            return Some(Hit::CalToday);
        }
        for (i, r) in l.quick_rows.iter().enumerate() {
            if r.contains(x, y) {
                return Some(Hit::QuickFolder(i));
            }
        }
        if l.movie_btn.contains(x, y) {
            return Some(Hit::MovieToggle);
        }
        if l.net_panel_btn.contains(x, y) {
            return Some(Hit::NetOpenPanel);
        }
        let (row_count, port_count) = self
            .shared
            .lock()
            .map(|g| (g.router.rows.len(), g.router.ports.len()))
            .unwrap_or((0, 0));
        for (i, (row, pill)) in l.net_rows.iter().enumerate().take(row_count) {
            if pill.contains(x, y) {
                return Some(Hit::NetCap(i));
            }
            if row.contains(x, y) {
                return Some(Hit::NetRow(i));
            }
        }
        for (i, pr) in l.net_ports.iter().enumerate().take(port_count) {
            if pr.contains(x, y) {
                return Some(Hit::NetPort(i));
            }
        }
        None
    }
}

fn weather_glyph(sym: &str) -> (char, Color) {
    match sym {
        "o" => ('\u{E706}', theme::APPLE_YELLOW),
        "m" => ('\u{E753}', theme::APPLE_ORANGE),
        "/" | "//" | "///" => ('\u{E9C0}', theme::APPLE_BLUE),
        "!" => ('\u{E945}', theme::APPLE_YELLOW),
        _ => ('\u{E753}', Color::hex(0xB4BEFE)),
    }
}

impl View for DesktopWidgetsView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let l = WidgetLayout::compute(w, h);
        let now = unsafe { GetLocalTime() };

        // 1. Greeting Liquid Glass Pill
        {
            p.draw_liquid_glass(l.greeting, 16.0, 1.0, 0.34);
            let (icon, greet) = match now.wHour {
                5..=11 => ('\u{E706}', "Good morning, Bajee"),
                12..=16 => ('\u{E706}', "Good afternoon, Bajee"),
                17..=20 => ('\u{E708}', "Good evening, Bajee"),
                _ => ('\u{E708}', "Good night, Bajee"),
            };
            p.icon(icon, Rect::new(l.greeting.x + 10.0, l.greeting.y, 20.0, l.greeting.h), 13.0, Color::hex(0xCBA6F7));
            p.text(
                greet,
                Rect::new(l.greeting.x + 34.0, l.greeting.y, l.greeting.w - 42.0, l.greeting.h),
                Font::display_semibold(13.0),
                Color::WHITE.alpha(0.95),
                Align::Left,
            );
        }

        // 2. Hero macOS Lock-Screen Clock & Date
        {
            const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
            const MONTHS: [&str; 12] = [
                "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
                "November", "December",
            ];
            let time_str = format!("{:02}:{:02}", now.wHour, now.wMinute);
            let clock_font = Font { family: Font::DISPLAY, size: 78.0, weight: 200 };
            p.text_shadow(&time_str, l.clock, clock_font, Color::WHITE.alpha(0.96), Align::Left);

            let date_str = format!(
                "{}, {} {}",
                DAYS[(now.wDayOfWeek as usize) % 7],
                now.wDay,
                MONTHS[((now.wMonth as usize).max(1) - 1) % 12]
            );
            p.text_shadow(&date_str, l.date, Font::display_medium(18.0), Color::WHITE.alpha(0.92), Align::Left);
        }

        let (wx, router) = self
            .shared
            .lock()
            .map(|g| (g.weather.clone(), g.router.clone()))
            .unwrap_or_default();

        // 3. Weather Crystal Liquid Glass Card
        {
            p.draw_liquid_glass(l.weather, CARD_R, 1.0, 0.34);
            let (wg, wc) = weather_glyph(&wx.symbol);
            p.icon(wg, Rect::new(l.weather.x + 22.0, l.weather.y + 18.0, 56.0, 56.0), 38.0, wc);
            let temp_font = Font { family: Font::DISPLAY, size: 44.0, weight: 300 };
            p.text(&wx.temp, Rect::new(l.weather.x + 92.0, l.weather.y + 12.0, 140.0, 52.0), temp_font, Color::WHITE, Align::Left);
            let cond_r = Rect::new(l.weather.x + 94.0, l.weather.y + 68.0, l.weather.w - 110.0, 20.0);
            p.push_clip(cond_r);
            p.text(&wx.condition, cond_r, Font::display_semibold(13.5), Color::WHITE.alpha(0.92), Align::Left);
            p.pop_clip();
            let loc_r = Rect::new(l.weather.x + 94.0, l.weather.y + 90.0, l.weather.w - 110.0, 18.0);
            p.push_clip(loc_r);
            p.text(&wx.place, loc_r, Font::ui(11.5), theme::SUBTEXT0, Align::Left);
            p.pop_clip();

            let div_y = l.weather.y + 124.0;
            p.line(l.weather.x + 20.0, div_y, l.weather.right() - 20.0, div_y, 0.8, Color::WHITE.alpha(0.16));
            let detail = format!("Feels {}   ·   Humidity {}   ·   Wind {}", wx.feels, wx.humidity, wx.wind);
            p.text(
                &detail,
                Rect::new(l.weather.x + 18.0, div_y + 10.0, l.weather.w - 36.0, 20.0),
                Font::ui(11.5),
                theme::SUBTEXT1,
                Align::Left,
            );
        }

        // 4. Monthly Calendar Liquid Glass Card
        {
            p.draw_liquid_glass(l.calendar, CARD_R, 1.0, 0.34);
            const MONTHS: [&str; 12] = [
                "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
                "November", "December",
            ];
            let hdr = format!("{} {}", MONTHS[((self.view_month as usize).max(1) - 1) % 12], self.view_year);
            p.text(&hdr, l.cal_hdr, Font::display_semibold(14.0), Color::hex(0xCBA6F7), Align::Left);
            for (btn, glyph, hit) in [(l.cal_prev, '\u{E76B}', Hit::CalPrev), (l.cal_next, '\u{E76C}', Hit::CalNext)] {
                if self.hover == Some(hit) {
                    p.fill_circle(btn.cx(), btn.cy(), 11.0, Color::WHITE.alpha(0.16));
                }
                p.icon(glyph, btn, 10.5, theme::SUBTEXT1);
            }

            const WK: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];
            let gx = l.calendar.x + 14.0;
            let cw = (l.calendar.w - 28.0) / 7.0;
            let wy = l.calendar.y + 44.0;
            for (i, wname) in WK.iter().enumerate() {
                p.text(wname, Rect::new(gx + i as f32 * cw, wy, cw, 18.0), Font::display_semibold(10.5), theme::OVERLAY1, Align::Center);
            }
            let first_mon = (weekday_of(self.view_year, self.view_month, 1) + 6) % 7;
            let days = days_in_month(self.view_year, self.view_month);
            let mut row = 0usize;
            let mut col = first_mon;
            let sy = wy + 22.0;
            for d in 1..=days {
                let cell = Rect::new(gx + col as f32 * cw, sy + row as f32 * 27.0, cw, 25.0);
                let is_today = self.view_year == now.wYear as i32
                    && self.view_month == now.wMonth as u32
                    && d == now.wDay as u32;
                if is_today {
                    p.fill_circle(cell.cx(), cell.cy(), 11.5, Color::hex(0xCBA6F7));
                    p.text(&d.to_string(), cell, Font::display_semibold(12.0), theme::CRUST, Align::Center);
                } else {
                    p.text(&d.to_string(), cell, Font::display_medium(12.0), Color::WHITE.alpha(0.90), Align::Center);
                }
                col += 1;
                if col == 7 {
                    col = 0;
                    row += 1;
                }
            }
        }

        // 5. MikroTik Network Liquid Glass Card
        {
            p.draw_liquid_glass(l.network, CARD_R, 1.0, 0.34);
            p.text(
                "Network",
                Rect::new(l.network.x + 20.0, l.network.y + 14.0, 90.0, 22.0),
                Font::display_semibold(14.5),
                Color::hex(0xCBA6F7),
                Align::Left,
            );
            if router.online {
                // Status pills in top header (Ibrae · Net 17ms · Router 1ms)
                let mut lx = l.network.x + 106.0;
                for i in 0..3 {
                    if router.labels[i].is_empty() {
                        continue;
                    }
                    p.fill_circle(lx, l.network.y + 25.0, 3.2, router.dot_colors[i]);
                    let lr = Rect::new(lx + 7.0, l.network.y + 15.0, 76.0, 20.0);
                    p.push_clip(lr);
                    p.text(&router.labels[i], lr, Font::ui(10.5), theme::SUBTEXT1, Align::Left);
                    p.pop_clip();
                    lx += 82.0;
                }

                // Live device rows (up to 6)
                for (i, ((row_r, pill_r), dev)) in l.net_rows.iter().zip(router.rows.iter()).enumerate() {
                    if self.hover == Some(Hit::NetRow(i)) {
                        p.fill_rrect(*row_r, 10.0, Color::WHITE.alpha(0.10));
                    }
                    let name_r = Rect::new(row_r.x + 10.0, row_r.y + 3.0, 172.0, 18.0);
                    p.push_clip(name_r);
                    p.text(&dev.name, name_r, Font::display_semibold(12.0), Color::WHITE.alpha(0.95), Align::Left);
                    p.pop_clip();

                    let act_r = Rect::new(row_r.x + 10.0, row_r.y + 21.0, 172.0, 15.0);
                    p.push_clip(act_r);
                    p.text(&dev.activity, act_r, Font::ui(10.0), theme::SUBTEXT0, Align::Left);
                    p.pop_clip();

                    if !dev.down.is_empty() {
                        p.text(&dev.down, Rect::new(pill_r.x - 66.0, row_r.y + 4.0, 58.0, 16.0), Font::display_semibold(10.5), theme::APPLE_TEAL, Align::Right);
                    }
                    if !dev.up.is_empty() {
                        p.text(&dev.up, Rect::new(pill_r.x - 66.0, row_r.y + 20.0, 58.0, 15.0), Font::ui(9.5), theme::OVERLAY1, Align::Right);
                    }

                    let cap_hov = self.hover == Some(Hit::NetCap(i));
                    p.fill_rrect(*pill_r, 12.0, dev.color.alpha(if cap_hov { 0.34 } else { 0.18 }));
                    p.stroke_rrect(*pill_r, 12.0, 0.9, dev.color.alpha(0.65));
                    p.text(&dev.cap, *pill_r, Font::display_semibold(10.5), dev.color.lerp(Color::WHITE, 0.2), Align::Center);
                }

                // Bottom divider + cable / speed test / data saver buttons
                let cdiv_y = l.network.bottom() - 122.0;
                p.line(l.network.x + 20.0, cdiv_y, l.network.right() - 20.0, cdiv_y, 0.8, Color::WHITE.alpha(0.14));
                let ctitle_r = Rect::new(l.network.x + 20.0, cdiv_y + 6.0, l.network.w - 40.0, 16.0);
                p.push_clip(ctitle_r);
                p.text(&router.cable_title, ctitle_r, Font::ui(10.5), theme::OVERLAY1, Align::Left);
                p.pop_clip();

                for (i, (pr, port)) in l.net_ports.iter().zip(router.ports.iter()).enumerate() {
                    p.text(&port.name, Rect::new(pr.x, pr.y - 30.0, pr.w, 15.0), Font::display_semibold(11.0), Color::WHITE.alpha(0.92), Align::Left);
                    let st_r = Rect::new(pr.x, pr.y - 16.0, pr.w, 14.0);
                    p.push_clip(st_r);
                    p.text(&port.status, st_r, Font::ui(9.5), theme::SUBTEXT0, Align::Left);
                    p.pop_clip();

                    let hov = self.hover == Some(Hit::NetPort(i));
                    p.fill_rrect(*pr, 13.0, port.color.alpha(if hov { 0.34 } else { 0.18 }));
                    p.stroke_rrect(*pr, 13.0, 0.9, port.color.alpha(0.62));
                    p.text(&port.cap, *pr, Font::display_semibold(10.5), port.color.lerp(Color::WHITE, 0.2), Align::Center);
                }

                let foot = format!("↓ {}   ↑ {}   ·   {}", router.tot_down, router.tot_up, router.status);
                let fr = Rect::new(l.network.x + 20.0, l.network.bottom() - 32.0, l.network.w - 134.0, 22.0);
                p.push_clip(fr);
                p.text(&foot, fr, Font::ui(10.5), theme::SUBTEXT0, Align::Left);
                p.pop_clip();
            } else {
                p.text(
                    "Connecting to router monitor…",
                    l.network,
                    Font::ui(12.5),
                    theme::SUBTEXT0,
                    Align::Center,
                );
            }

            let op_c = if self.hover == Some(Hit::NetOpenPanel) { Color::WHITE } else { Color::hex(0xCBA6F7) };
            p.text("Open panel ↗", l.net_panel_btn, Font::display_semibold(11.0), op_c, Align::Right);
        }

        // 6. Movie Night Liquid Glass Card
        {
            let accent = if self.movie.active { theme::APPLE_GREEN } else { Color::hex(0xCBA6F7) };
            p.draw_liquid_glass(l.movie, CARD_R, 1.0, 0.34);
            p.icon('\u{E714}', Rect::new(l.movie.x + 18.0, l.movie.y + 14.0, 22.0, 22.0), 15.0, accent);
            p.text(
                "Movie Night",
                Rect::new(l.movie.x + 44.0, l.movie.y + 14.0, 160.0, 22.0),
                Font::display_semibold(14.5),
                accent,
                Align::Left,
            );
            let badge = Rect::new(l.movie.right() - 72.0, l.movie.y + 14.0, 52.0, 22.0);
            p.fill_rrect(badge, 11.0, accent.alpha(0.20));
            p.stroke_rrect(badge, 11.0, 0.9, accent.alpha(0.65));
            p.text(if self.movie.active { "ON" } else { "OFF" }, badge, Font::display_semibold(10.0), accent, Align::Center);

            let sr = Rect::new(l.movie.x + 20.0, l.movie.y + 46.0, l.movie.w - 40.0, 20.0);
            p.push_clip(sr);
            p.text(&self.movie.status_line, sr, Font::ui(11.5), Color::WHITE.alpha(0.90), Align::Left);
            p.pop_clip();

            p.line(l.movie.x + 20.0, l.movie.y + 78.0, l.movie.right() - 20.0, l.movie.y + 78.0, 0.8, Color::WHITE.alpha(0.14));

            let (h1, h2) = split_two_lines(&self.movie.sub_hint, 32);
            let h1_r = Rect::new(l.movie.x + 20.0, l.movie.y + 92.0, l.movie.w - 150.0, 16.0);
            p.push_clip(h1_r);
            p.text(h1, h1_r, Font::ui(10.5), theme::SUBTEXT0, Align::Left);
            p.pop_clip();
            if !h2.is_empty() {
                let h2_r = Rect::new(l.movie.x + 20.0, l.movie.y + 110.0, l.movie.w - 150.0, 16.0);
                p.push_clip(h2_r);
                p.text(h2, h2_r, Font::ui(10.5), theme::SUBTEXT0, Align::Left);
                p.pop_clip();
            }

            let hov = self.hover == Some(Hit::MovieToggle);
            p.fill_rrect(l.movie_btn, 16.0, accent.alpha(if hov { 0.36 } else { 0.22 }));
            p.stroke_rrect(l.movie_btn, 16.0, 1.1, accent.alpha(0.75));
            let btn_lbl = if self.switching_movie {
                "Switching…"
            } else if self.movie.active {
                "Turn OFF"
            } else {
                "Turn ON"
            };
            p.text(btn_lbl, l.movie_btn, Font::display_semibold(11.5), Color::WHITE, Align::Center);
        }

        // 7. System Activity Rings Liquid Glass Card
        {
            p.draw_liquid_glass(l.system, CARD_R, 1.0, 0.34);
            p.text(
                "System",
                Rect::new(l.system.x + 20.0, l.system.y + 14.0, 100.0, 22.0),
                Font::display_semibold(14.5),
                Color::hex(0xCBA6F7),
                Align::Left,
            );
            p.text(
                &self.sys.uptime_text,
                Rect::new(l.system.right() - 150.0, l.system.y + 16.0, 130.0, 18.0),
                Font::ui(11.0),
                theme::OVERLAY1,
                Align::Right,
            );

            let bat_pct = self.sys.battery.map(|b| b.percent as f32).unwrap_or(100.0);
            let bat_color = match self.sys.battery {
                Some(b) if b.charging || b.on_ac => theme::APPLE_GREEN,
                Some(b) if b.percent <= 20 => theme::APPLE_RED,
                Some(b) if b.percent <= 35 => theme::APPLE_YELLOW,
                _ => theme::APPLE_GREEN,
            };
            let bat_lbl = match self.sys.battery {
                Some(b) if b.charging => "Charging",
                Some(b) if b.on_ac => "Plugged in",
                _ => "Battery",
            };

            let rings: [(&str, f32, Color); 4] = [
                ("CPU", self.sys.cpu_pct, theme::APPLE_BLUE),
                ("RAM", self.sys.ram_pct, Color::hex(0xCBA6F7)),
                ("Disk", self.sys.disk_pct, theme::APPLE_ORANGE),
                (bat_lbl, bat_pct, bat_color),
            ];
            let slot_w = (l.system.w - 32.0) / 4.0;
            let r_cy = l.system.y + 92.0;
            for (i, (label, pct, color)) in rings.iter().enumerate() {
                let cx = l.system.x + 16.0 + slot_w * (i as f32 + 0.5);
                p.draw_ring(cx, r_cy, 29.0, 5.5, *pct / 100.0, Color::WHITE.alpha(0.14), *color);
                p.text(
                    &format!("{}%", pct.round() as u32),
                    Rect::new(cx - 26.0, r_cy - 10.0, 52.0, 20.0),
                    Font::display_semibold(12.5),
                    Color::WHITE,
                    Align::Center,
                );
                p.text(
                    label,
                    Rect::new(cx - 38.0, r_cy + 38.0, 76.0, 16.0),
                    Font::display_medium(10.5),
                    *color,
                    Align::Center,
                );
            }

            let div_y = l.system.bottom() - 42.0;
            p.line(l.system.x + 20.0, div_y, l.system.right() - 20.0, div_y, 0.8, Color::WHITE.alpha(0.14));
            let net_txt = if router.online {
                format!("↓ {}   ↑ {}", router.tot_down, router.tot_up)
            } else {
                "Local telemetry".into()
            };
            p.text(&net_txt, Rect::new(l.system.x + 20.0, div_y + 10.0, 160.0, 20.0), Font::ui(11.5), theme::SUBTEXT1, Align::Left);
            let ram_txt = format!("{:.1} GB / {:.1} GB", self.sys.ram_used_gb, self.sys.ram_total_gb);
            p.text(&ram_txt, Rect::new(l.system.right() - 160.0, div_y + 10.0, 140.0, 20.0), Font::ui(11.5), theme::SUBTEXT1, Align::Right);
        }

        // 8. Quick Access Liquid Glass Card
        {
            p.draw_liquid_glass(l.quick, CARD_R, 1.0, 0.34);
            p.text(
                "Quick access",
                Rect::new(l.quick.x + 20.0, l.quick.y + 16.0, 180.0, 22.0),
                Font::display_semibold(14.5),
                Color::hex(0xCBA6F7),
                Align::Left,
            );
            for (i, ((label, glyph, hex, _), rr)) in QUICK_FOLDERS.iter().zip(l.quick_rows.iter()).enumerate() {
                if self.hover == Some(Hit::QuickFolder(i)) {
                    p.fill_rrect(*rr, 10.0, Color::WHITE.alpha(0.14));
                }
                p.icon(*glyph, Rect::new(rr.x + 8.0, rr.y, 24.0, rr.h), 14.5, Color::hex(*hex));
                p.text(
                    label,
                    Rect::new(rr.x + 38.0, rr.y, rr.w - 60.0, rr.h),
                    Font::display_medium(12.5),
                    Color::WHITE.alpha(0.94),
                    Align::Left,
                );
                p.icon('\u{E76C}', Rect::new(rr.right() - 24.0, rr.y, 18.0, rr.h), 10.0, theme::OVERLAY0);
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                let (w, h) = cx.size();
                let hit = self.hit_test(w, h, *x, *y);
                if hit != self.hover {
                    self.hover = hit;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, h) = cx.size();
                let Some(hit) = self.hit_test(w, h, *x, *y) else { return };
                match hit {
                    Hit::CalPrev => {
                        if self.view_month == 1 {
                            self.view_month = 12;
                            self.view_year -= 1;
                        } else {
                            self.view_month -= 1;
                        }
                        cx.invalidate();
                    }
                    Hit::CalNext => {
                        if self.view_month == 12 {
                            self.view_month = 1;
                            self.view_year += 1;
                        } else {
                            self.view_month += 1;
                        }
                        cx.invalidate();
                    }
                    Hit::CalToday => {
                        let now = unsafe { GetLocalTime() };
                        self.view_year = now.wYear as i32;
                        self.view_month = now.wMonth as u32;
                        cx.invalidate();
                    }
                    Hit::QuickFolder(i) => {
                        let target = QUICK_FOLDERS[i].3.to_string();
                        let _ = std::thread::spawn(move || unsafe {
                            let p = HSTRING::from(target);
                            let _ = ShellExecuteW(None, w!("open"), &p, None, None, SW_SHOWNORMAL);
                        });
                    }
                    Hit::MovieToggle => {
                        self.switching_movie = true;
                        cx.invalidate();
                        telemetry::toggle_movie_night();
                    }
                    Hit::NetOpenPanel => power::open("http://127.0.0.1:8790/"),
                    Hit::NetRow(i) => {
                        if let Some(mac) = self.shared.lock().ok().and_then(|g| g.router.rows.get(i).map(|r| r.mac.clone())) {
                            power::open(&format!("http://127.0.0.1:8790/#{mac}"));
                        }
                    }
                    Hit::NetCap(i) => {
                        if let Some(mac) = self.shared.lock().ok().and_then(|g| g.router.rows.get(i).map(|r| r.mac.clone())) {
                            telemetry::router_post(&format!("/api/cycle?mac={mac}"));
                            spawn_router_fetch(self.shared.clone(), cx.hwnd(), false);
                        }
                    }
                    Hit::NetPort(i) => {
                        if let Some(id) = self.shared.lock().ok().and_then(|g| g.router.ports.get(i).map(|p| p.id.clone())) {
                            telemetry::router_post(&format!("/api/portcycle?port={id}"));
                            spawn_router_fetch(self.shared.clone(), cx.hwnd(), false);
                        }
                    }
                }
            }
            Event::MouseUp { x, y, button: Button::Right } => {
                let (w, h) = cx.size();
                if let Some(hit) = self.hit_test(w, h, *x, *y) {
                    match hit {
                        Hit::NetCap(i) => {
                            if let Some(mac) = self.shared.lock().ok().and_then(|g| g.router.rows.get(i).map(|r| r.mac.clone())) {
                                telemetry::router_post(&format!("/api/cap?mac={mac}&level=none"));
                                spawn_router_fetch(self.shared.clone(), cx.hwnd(), false);
                            }
                        }
                        Hit::NetPort(i) => {
                            if let Some(id) = self.shared.lock().ok().and_then(|g| g.router.ports.get(i).map(|p| p.id.clone())) {
                                telemetry::router_post(&format!("/api/portcap?port={id}&level=none"));
                                spawn_router_fetch(self.shared.clone(), cx.hwnd(), false);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Timer(TIMER_SYS) => {
                if !is_desktop_occluded() {
                    let next_sys = telemetry::query_sys_stats(&mut self.cpu_prev);
                    let next_movie = telemetry::read_movie_night_state();
                    let changed = self.switching_movie
                        || next_sys.cpu_pct.round() as u32 != self.sys.cpu_pct.round() as u32
                        || next_sys.ram_pct.round() as u32 != self.sys.ram_pct.round() as u32
                        || next_sys.disk_pct.round() as u32 != self.sys.disk_pct.round() as u32
                        || next_sys.battery != self.sys.battery
                        || next_sys.uptime_text != self.sys.uptime_text
                        || next_movie != self.movie;
                    self.sys = next_sys;
                    self.movie = next_movie;
                    self.switching_movie = false;
                    if changed {
                        cx.invalidate();
                    }
                }
            }
            Event::Timer(TIMER_NET) => {
                if !is_desktop_occluded() {
                    spawn_router_fetch(self.shared.clone(), cx.hwnd(), false);
                }
            }
            Event::Timer(TIMER_WEATHER) => {
                spawn_weather_fetch(self.shared.clone(), cx.hwnd());
            }
            Event::Timer(TIMER_CLOCK) => {
                cx.set_timer(TIMER_CLOCK, ms_to_next_minute());
                if !is_desktop_occluded() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::StatusChanged) => {
                if !is_desktop_occluded() {
                    let bat = crate::sys::battery::battery();
                    let next_movie = telemetry::read_movie_night_state();
                    if bat != self.sys.battery || next_movie != self.movie {
                        self.sys.battery = bat;
                        self.movie = next_movie;
                        cx.invalidate();
                    }
                }
            }
            Event::App(AppEvent::Resumed) => {
                cx.set_timer(TIMER_CLOCK, ms_to_next_minute());
                if !is_desktop_occluded() {
                    self.sys = telemetry::query_sys_stats(&mut self.cpu_prev);
                    self.movie = telemetry::read_movie_night_state();
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                let mon = monitor::primary();
                let s = mon.scale;
                let top_px = (28.0 * s).round() as i32;
                let x = mon.rect.left;
                let y = mon.rect.top + top_px;
                let w_px = mon.width();
                let h_px = (mon.height() - top_px).max(1);
                let layout = WidgetLayout::compute(w_px as f32 / s, h_px as f32 / s);
                let cards_px = layout.glass_cards_px(s);
                self.glass.update_desktop_cards(GlassStyle::PANEL, x, y, w_px, h_px, &cards_px);
                cx.set_bounds_px(x, y, w_px, h_px);
                cx.invalidate();
            }
            Event::Raw { msg, lparam, .. } => {
                let m = *msg;
                if m == WM_WINDOWPOSCHANGING && *lparam != 0 {
                    // Always stay pinned to the desktop layer (HWND_BOTTOM), behind all normal windows!
                    unsafe {
                        let wp = &mut *(*lparam as *mut WINDOWPOS);
                        wp.hwndInsertAfter = HWND_BOTTOM;
                    }
                } else if m == WM_NCHITTEST {
                    let sx = (*lparam & 0xffff) as u16 as i16 as i32;
                    let sy = ((*lparam >> 16) & 0xffff) as u16 as i16 as i32;
                    let (ox, oy) = cx.screen_origin();
                    let s = cx.scale();
                    let (w, h) = cx.size();
                    let lx = (sx - ox) as f32 / s;
                    let ly = (sy - oy) as f32 / s;
                    let hit = if self.hit_test(w, h, lx, ly).is_some() {
                        HTCLIENT as isize
                    } else {
                        HTTRANSPARENT as isize
                    };
                    cx.result(LRESULT(hit));
                } else if m == WM_WIDGET_WEATHER || m == WM_WIDGET_ROUTER {
                    cx.invalidate();
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}

fn split_two_lines(s: &str, max_chars: usize) -> (&str, &str) {
    let mut split_at = None;
    for (count, (idx, ch)) in s.char_indices().enumerate() {
        if count > max_chars {
            break;
        }
        if ch == ' ' {
            split_at = Some(idx);
        }
    }
    if s.chars().count() <= max_chars {
        return (s, "");
    }
    if let Some(pos) = split_at {
        (s[..pos].trim(), s[pos..].trim())
    } else {
        (s, "")
    }
}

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

fn weekday_of(y: i32, m: u32, d: u32) -> usize {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    ((y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d as i32).rem_euclid(7)) as usize
}
