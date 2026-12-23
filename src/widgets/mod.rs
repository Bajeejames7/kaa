//! Authentic macOS Tahoe 26 / iOS 26 Crystal Liquid Glass Desktop Widgets.
//!
//! Uses Apple's standard desktop widget grid sizes (Small 164x164, Medium 344x152,
//! Large 356x396) pinned cleanly along the left and right edges of the screen so
//! the wallpaper stays wide open in the center. Powered by ONE shared GPU
//! Composition HostBackdrop glass layer + ONE Direct2D `HWND_BOTTOM` surface:
//!
//! Left stack:
//! - Apple Weather (Medium 344x152): live wttr.in temperature, sky glow, conditions
//! - Apple Analog Clock (Small 164x164) + Apple Calendar (Small 164x164)
//! - Apple Batteries & System Rings (Medium 344x152): CPU, RAM, Disk, Battery
//! - Apple Focus (Compact 344x86): iOS sliding toggle (Windows Do Not Disturb or custom script)
//!
//! Right stack:
//! - Apple Network Monitor (Large 356x396): live Windows Wi-Fi/Ethernet status or optional local router monitor
//! - Apple Shortcuts / Quick Access (Medium 356x190): 2x4 glass tiles for user folders

mod telemetry;

use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows::core::{w, HSTRING, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsZoomed, PostMessageW, SetTimer, SetWindowPos, HWND_BOTTOM, HTCLIENT, HTTRANSPARENT,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNORMAL, WINDOWPOS, WM_APP, WM_NCHITTEST,
    WM_WINDOWPOSCHANGING,
};

use crate::app::{self, AppEvent};
use crate::config::WidgetsConfig;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{focus, network, power};
use crate::theme;

use self::telemetry::{CpuSample, MovieNightState, RouterData, SysStats, WeatherData};

const TIMER_SYS: usize = 71;
const TIMER_NET: usize = 72;
const TIMER_WEATHER: usize = 73;
const TIMER_CLOCK: usize = 74;

const WM_WIDGET_WEATHER: u32 = WM_APP + 0x610;
const WM_WIDGET_ROUTER: u32 = WM_APP + 0x611;

/// Authentic Apple macOS desktop widget corner radius (24 DIP squircle look).
const CARD_R: f32 = 24.0;
const GAP: f32 = 16.0;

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
    NetOpenWifi,
}

#[derive(Clone)]
struct QuickShortcut {
    label: String,
    glyph: char,
    color: u32,
    path: String,
}

fn default_shortcuts() -> Vec<QuickShortcut> {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Users"));
    let pick = |rel_onedrive: &str, rel_std: &str| -> String {
        let od = home.join("OneDrive").join(rel_onedrive);
        if od.exists() {
            od.to_string_lossy().into_owned()
        } else {
            home.join(rel_std).to_string_lossy().into_owned()
        }
    };
    vec![
        QuickShortcut { label: "Desktop".into(), glyph: '\u{E7F4}', color: 0x0A84FF, path: pick("Desktop", "Desktop") },
        QuickShortcut { label: "Downloads".into(), glyph: '\u{E896}', color: 0x32ADE6, path: home.join("Downloads").to_string_lossy().into_owned() },
        QuickShortcut { label: "Documents".into(), glyph: '\u{E8A5}', color: 0x30D158, path: pick("Documents", "Documents") },
        QuickShortcut { label: "Pictures".into(), glyph: '\u{EB9F}', color: 0xFF9F0A, path: pick("Pictures", "Pictures") },
        QuickShortcut { label: "Music".into(), glyph: '\u{EC4F}', color: 0xFF375F, path: home.join("Music").to_string_lossy().into_owned() },
        QuickShortcut { label: "Videos".into(), glyph: '\u{E714}', color: 0x5E5CE6, path: home.join("Videos").to_string_lossy().into_owned() },
        QuickShortcut { label: "Home".into(), glyph: '\u{E80F}', color: 0xFFD60A, path: home.to_string_lossy().into_owned() },
        QuickShortcut { label: "Trash".into(), glyph: '\u{E74D}', color: 0xFF453A, path: "shell:RecycleBinFolder".into() },
    ]
}

fn build_shortcuts(cfg: &WidgetsConfig) -> Vec<QuickShortcut> {
    if cfg.shortcuts.is_empty() {
        return default_shortcuts();
    }
    const PALETTE: [u32; 8] = [0x0A84FF, 0x32ADE6, 0x30D158, 0x34C759, 0xFF9F0A, 0x5E5CE6, 0xFFD60A, 0xFF453A];
    cfg.shortcuts
        .iter()
        .take(8)
        .enumerate()
        .map(|(i, s)| {
            let color = s
                .color
                .as_deref()
                .and_then(|hex| u32::from_str_radix(hex.trim().trim_start_matches('#'), 16).ok())
                .unwrap_or(PALETTE[i % PALETTE.len()]);
            let glyph = s
                .icon
                .as_deref()
                .and_then(|hex| u32::from_str_radix(hex.trim().trim_start_matches("0x"), 16).ok())
                .and_then(char::from_u32)
                .unwrap_or_else(|| if s.path.eq_ignore_ascii_case("shell:RecycleBinFolder") { '\u{E74D}' } else { '\u{E8B7}' });
            QuickShortcut {
                label: s.label.clone(),
                glyph,
                color,
                path: s.path.clone(),
            }
        })
        .collect()
}

struct AsyncShared {
    weather: WeatherData,
    router: RouterData,
}

struct WidgetLayout {
    weather: Rect,
    clock: Rect,
    calendar: Rect,
    cal_prev: Rect,
    cal_next: Rect,
    cal_hdr: Rect,
    system: Rect,
    movie: Rect,
    movie_toggle: Rect,
    network: Rect,
    quick: Rect,
    quick_tiles: [Rect; 8],
    net_rows: Vec<(Rect, Rect)>, // (row_hit, pill_hit)
    net_ports: Vec<Rect>,
    net_panel_btn: Rect,
    net_wifi_btn: Rect,
}

/// Tight bounding box covering the two left Apple widget columns (saves ~12.5 MB VRAM/RAM
/// vs a full-screen 1920x1052 swapchain and makes repaints 4.4x faster!).
const WIDGET_OFFSET_X: f32 = 20.0;
const WIDGET_OFFSET_Y: f32 = 16.0;
const WIDGET_WIN_W: f32 = 736.0;
const WIDGET_WIN_H: f32 = 624.0;

impl WidgetLayout {
    fn compute(_w: f32, _h: f32) -> WidgetLayout {
        let top_y = 8.0;
        let left_x = 8.0;
        let left_w = 344.0;
        let sq = (left_w - GAP) / 2.0; // 164 DIP Apple Small Square widget

        // Left Apple widget stack (total height: 152 + 16 + 164 + 16 + 152 + 16 + 86 = 602 DIP)
        let weather = Rect::new(left_x, top_y, left_w, 152.0);
        let clock = Rect::new(left_x, weather.bottom() + GAP, sq, sq);
        let calendar = Rect::new(clock.right() + GAP, weather.bottom() + GAP, sq, sq);
        let cal_prev = Rect::new(calendar.right() - 42.0, calendar.y + 10.0, 18.0, 18.0);
        let cal_next = Rect::new(calendar.right() - 22.0, calendar.y + 10.0, 18.0, 18.0);
        let cal_hdr = Rect::new(calendar.x + 12.0, calendar.y + 10.0, 106.0, 20.0);

        let system = Rect::new(left_x, clock.bottom() + GAP, left_w, 152.0);
        let movie = Rect::new(left_x, system.bottom() + GAP, left_w, 86.0);
        let movie_toggle = Rect::new(movie.right() - 68.0, movie.cy() - 15.0, 50.0, 30.0);

        // Second Apple widget column right beside Column 1 (leaves the entire right side
        // of the desktop 100% open for Control Centre, Notification Center, Wi-Fi & Battery popovers!)
        let col2_w = 356.0;
        let col2_x = left_x + left_w + GAP;
        let network = Rect::new(col2_x, top_y, col2_w, 396.0);
        let quick = Rect::new(col2_x, network.bottom() + GAP, col2_w, 190.0);

        // 2x4 Apple Shortcuts-style glass tiles inside Quick Access
        let mut quick_tiles = [Rect::default(); 8];
        let tx0 = quick.x + 14.0;
        let ty0 = quick.y + 42.0;
        let tgap_x = 8.0;
        let tgap_y = 7.0;
        let tw = (quick.w - 28.0 - tgap_x) / 2.0;
        let th = (quick.h - 54.0 - tgap_y * 3.0) / 4.0;
        for i in 0..8 {
            let col = (i % 2) as f32;
            let row = (i / 2) as f32;
            quick_tiles[i] = Rect::new(tx0 + col * (tw + tgap_x), ty0 + row * (th + tgap_y), tw, th);
        }

        // Up to 5 crisp iOS grouped device rows inside Network widget
        let mut net_rows = Vec::new();
        for i in 0..5 {
            let ry = network.y + 52.0 + i as f32 * 43.0;
            let row = Rect::new(network.x + 12.0, ry, network.w - 24.0, 39.0);
            let pill = Rect::new(row.right() - 78.0, row.y + 8.0, 72.0, 23.0);
            net_rows.push((row, pill));
        }

        let port_y = network.bottom() - 66.0;
        let pw = (network.w - 40.0) / 2.0;
        let net_ports = vec![
            Rect::new(network.x + 16.0, port_y, pw, 26.0),
            Rect::new(network.x + 24.0 + pw, port_y, pw, 26.0),
        ];
        let net_panel_btn = Rect::new(network.right() - 106.0, network.bottom() - 31.0, 90.0, 20.0);
        let net_wifi_btn = Rect::new(network.x + 16.0, network.bottom() - 62.0, network.w - 32.0, 34.0);

        WidgetLayout {
            weather,
            clock,
            calendar,
            cal_prev,
            cal_next,
            cal_hdr,
            system,
            movie,
            movie_toggle,
            network,
            quick,
            quick_tiles,
            net_rows,
            net_ports,
            net_panel_btn,
            net_wifi_btn,
        }
    }

    fn glass_cards_px(&self, scale: f32) -> Vec<(f32, f32, f32, f32, f32)> {
        let cards = [
            self.weather,
            self.clock,
            self.calendar,
            self.system,
            self.movie,
            self.network,
            self.quick,
        ];
        cards
            .into_iter()
            .map(|r| (r.x * scale, r.y * scale, r.w * scale, r.h * scale, CARD_R * scale))
            .collect()
    }
}

struct DesktopWidgetsView {
    cfg: WidgetsConfig,
    shortcuts: Vec<QuickShortcut>,
    greeting_name: String,
    host_name: String,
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

pub fn create(cfg: &WidgetsConfig) -> Result<WidgetsHandle> {
    let mon = monitor::primary();
    let s = mon.scale;
    let top_px = ((28.0 + WIDGET_OFFSET_Y) * s).round() as i32;
    let x = mon.rect.left + (WIDGET_OFFSET_X * s).round() as i32;
    let y = mon.rect.top + top_px;
    let w_px = (WIDGET_WIN_W * s).round() as i32;
    let h_px = (WIDGET_WIN_H * s).round() as i32;

    let layout = WidgetLayout::compute(WIDGET_WIN_W, WIDGET_WIN_H);
    let cards_px = layout.glass_cards_px(s);
    let glass = Glass::create_desktop_cards(GlassStyle::PANEL, x, y, w_px, h_px, &cards_px)?;

    let now = unsafe { GetLocalTime() };
    let mut cpu_prev = CpuSample::default();
    let _ = telemetry::sample_cpu(&mut cpu_prev);
    let sys = telemetry::query_sys_stats(&mut cpu_prev);
    let movie = telemetry::read_movie_night_state(&cfg.movie_night_state_file);

    let greeting_name = if !cfg.greeting_name.trim().is_empty() {
        cfg.greeting_name.trim().to_string()
    } else {
        power::user_name()
    };
    let host_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into());
    let shortcuts = build_shortcuts(cfg);

    let mut initial_weather = WeatherData::default();
    if let (_, Some(p)) = telemetry::resolve_location(&cfg.weather_location, &cfg.weather_location_file) {
        initial_weather.place = p;
    }

    let shared = Arc::new(Mutex::new(AsyncShared {
        weather: initial_weather,
        router: RouterData::default(),
    }));

    let has_router = !cfg.router_widget_url.trim().is_empty();
    let router_url = cfg.router_widget_url.clone();
    let router_script = cfg.router_backend_script.clone();
    let weather_loc = cfg.weather_location.clone();
    let weather_file = cfg.weather_location_file.clone();

    let view = DesktopWidgetsView {
        cfg: cfg.clone(),
        shortcuts,
        greeting_name,
        host_name,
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

    if cfg.enabled {
        glass.show();
        surface.show(false);
        pin_widgets_to_bottom(glass.hwnd, surface.hwnd);
    }
    unsafe {
        SetTimer(surface.hwnd, TIMER_SYS, 3000, None);
        if has_router {
            SetTimer(surface.hwnd, TIMER_NET, 4000, None);
        }
        SetTimer(surface.hwnd, TIMER_WEATHER, 30 * 60 * 1000, None);
        SetTimer(surface.hwnd, TIMER_CLOCK, ms_to_next_minute(), None);
    }

    if cfg.movie_night_script.trim().is_empty() {
        focus::refresh(|| app::post(AppEvent::StatusChanged));
    }
    spawn_weather_fetch(shared.clone(), surface.hwnd, weather_loc, weather_file);
    if has_router {
        spawn_router_fetch(shared, surface.hwnd, router_url, router_script, true);
    }

    Ok(WidgetsHandle { surface, glass })
}

/// Strictly enforce desktop-layer Z-order:
///   all app windows  >  widgets.surface  >  widgets.glass  >  wallpaper
/// Called on startup, display changes, app focus changes, and widget clicks so
/// no normal application window can ever get trapped behind the widgets.
fn pin_widgets_to_bottom(glass_hwnd: HWND, surface_hwnd: HWND) {
    unsafe {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = SetWindowPos(surface_hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
        let _ = SetWindowPos(glass_hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
    }
}

fn spawn_weather_fetch(
    shared: Arc<Mutex<AsyncShared>>,
    notify: HWND,
    weather_location: String,
    location_file: String,
) {
    let target = notify.0 as isize;
    let _ = std::thread::Builder::new().name("kaa-weather".into()).spawn(move || {
        if let Some(wx) = telemetry::fetch_weather(&weather_location, &location_file) {
            if let Ok(mut g) = shared.lock() {
                g.weather = wx;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_WIDGET_WEATHER, WPARAM(0), LPARAM(0));
            }
        }
    });
}

fn spawn_router_fetch(
    shared: Arc<Mutex<AsyncShared>>,
    notify: HWND,
    router_url: String,
    router_script: String,
    start_if_offline: bool,
) {
    if router_url.trim().is_empty() {
        return;
    }
    let target = notify.0 as isize;
    let _ = std::thread::spawn(move || {
        if let Some(r) = telemetry::fetch_router_widget(&router_url) {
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
            telemetry::ensure_router_backend(&router_script);
        }
    });
}

fn ms_to_next_minute() -> u32 {
    let t = unsafe { GetLocalTime() };
    let ms = t.wMilliseconds as u32;
    (60 - (t.wSecond as u32).min(59)) * 1000 - ms.min(999) + 50
}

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
        for (i, r) in l.quick_tiles.iter().enumerate().take(self.shortcuts.len()) {
            if r.contains(x, y) {
                return Some(Hit::QuickFolder(i));
            }
        }
        if l.movie_toggle.contains(x, y) || l.movie.contains(x, y) {
            return Some(Hit::MovieToggle);
        }
        if self.cfg.router_widget_url.trim().is_empty() {
            if l.net_wifi_btn.contains(x, y) {
                return Some(Hit::NetOpenWifi);
            }
            if l.net_panel_btn.contains(x, y) {
                return Some(Hit::NetOpenPanel);
            }
            return None;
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

fn weather_glyph(sym: &str, hour: u16) -> (char, Color) {
    let night = hour >= 19 || hour < 6;
    match sym {
        "o" if night => ('\u{E708}', Color::hex(0xFFD60A)),
        "o" => ('\u{E706}', Color::hex(0xFFD60A)),
        "m" if night => ('\u{E708}', Color::hex(0xC8D8FF)),
        "m" => ('\u{E753}', Color::hex(0xFFD60A)),
        "/" | "//" | "///" => ('\u{E9C0}', Color::hex(0x64D2FF)),
        "!" => ('\u{E945}', Color::hex(0xFFD60A)),
        _ => ('\u{E753}', Color::hex(0xA8C8FF)),
    }
}

impl View for DesktopWidgetsView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let l = WidgetLayout::compute(w, h);
        let now = unsafe { GetLocalTime() };

        let (wx, router) = self
            .shared
            .lock()
            .map(|g| (g.weather.clone(), g.router.clone()))
            .unwrap_or_default();

        let dark = theme::is_dark();
        let ink = theme::text();
        let sub = theme::subtext();
        let dim = theme::subtext_dim();
        let muted = theme::muted();
        let div_c = theme::divider();
        let idle = theme::pill_idle();
        let hov_fill = theme::hover_fill();

        // -------------------------------------------------------- 1. Authentic Apple Weather Widget (Medium 344x152)
        {
            // Vivid Apple atmospheric sky wash under the Liquid Glass lens
            let night = now.wHour >= 19 || now.wHour < 6;
            let (sky_top, sky_bot) = if dark {
                if night {
                    (Color::hexa(0x102866, 0.44), Color::hexa(0x344692, 0.30))
                } else {
                    (Color::hexa(0x0E72EC, 0.42), Color::hexa(0x4CC4FF, 0.28))
                }
            } else if night {
                (Color::hexa(0x162C6E, 0.84), Color::hexa(0x3D529E, 0.78))
            } else {
                (Color::hexa(0x1278F2, 0.82), Color::hexa(0x4ABCF8, 0.76))
            };
            p.fill_rrect_grad(
                l.weather,
                CARD_R,
                (l.weather.x, l.weather.y),
                (l.weather.x, l.weather.bottom()),
                &[(0.0, sky_top), (1.0, sky_bot)],
            );
            if dark {
                p.draw_liquid_glass(l.weather, CARD_R, 1.0, 0.16);
            } else {
                p.stroke_rrect(l.weather, CARD_R, 1.0, Color::WHITE.alpha(0.55));
                p.stroke_rrect(l.weather.inset(0.8), CARD_R - 0.8, 0.8, Color::hexa(0x162036, 0.14));
            }

            let city = wx.place.split(',').next().unwrap_or("Local").trim();
            p.text_shadow(
                city,
                Rect::new(l.weather.x + 18.0, l.weather.y + 14.0, 150.0, 20.0),
                Font::display_semibold(15.0),
                Color::WHITE,
                Align::Left,
            );
            // Tiny Apple location arrow next to city
            let (cw, _) = crate::gfx::measure(city, Font::display_semibold(15.0));
            p.icon(
                '\u{E81D}',
                Rect::new(l.weather.x + 22.0 + cw, l.weather.y + 15.0, 16.0, 18.0),
                10.5,
                Color::WHITE.alpha(0.92),
            );

            // Signature huge ultra-light Apple Weather temperature
            let temp_font = Font { family: Font::DISPLAY, size: 50.0, weight: 200 };
            p.text_shadow(
                &wx.temp,
                Rect::new(l.weather.x + 16.0, l.weather.y + 36.0, 130.0, 56.0),
                temp_font,
                Color::WHITE,
                Align::Left,
            );

            // Right side: glowing weather icon + condition + feels like
            let (wg, wc) = weather_glyph(&wx.symbol, now.wHour);
            let w_ic_r = Rect::new(l.weather.right() - 56.0, l.weather.y + 14.0, 38.0, 38.0);
            p.fill_circle(w_ic_r.cx(), w_ic_r.cy(), 17.0, wc.alpha(0.22));
            p.icon(wg, w_ic_r, 28.0, wc);
            let cond_r = Rect::new(l.weather.x + 150.0, l.weather.y + 52.0, l.weather.w - 168.0, 18.0);
            p.push_clip(cond_r);
            p.text_shadow(&wx.condition, cond_r, Font::display_medium(12.5), Color::WHITE.alpha(0.95), Align::Right);
            p.pop_clip();
            p.text(
                &format!("Feels {}", wx.feels),
                Rect::new(l.weather.x + 150.0, l.weather.y + 72.0, l.weather.w - 168.0, 16.0),
                Font::ui(11.5),
                Color::WHITE.alpha(0.76),
                Align::Right,
            );

            // Bottom macOS Weather stat strip (Humidity + Wind + Greeting)
            let div_y = l.weather.bottom() - 40.0;
            p.line(l.weather.x + 18.0, div_y, l.weather.right() - 18.0, div_y, 0.75, Color::WHITE.alpha(0.16));
            let period = match now.wHour {
                5..=11 => "Morning",
                12..=16 => "Afternoon",
                17..=20 => "Evening",
                _ => "Good night",
            };
            let greet = format!("{period}, {}", self.greeting_name);
            let greet_r = Rect::new(l.weather.x + 18.0, div_y + 10.0, 128.0, 18.0);
            p.push_clip(greet_r);
            p.text(
                &greet,
                greet_r,
                Font::display_medium(11.0),
                Color::WHITE.alpha(0.84),
                Align::Left,
            );
            p.pop_clip();
            p.text(
                &format!("Humidity {}  ·  {}", wx.humidity, wx.wind),
                Rect::new(l.weather.x + 136.0, div_y + 10.0, l.weather.w - 154.0, 18.0),
                Font::ui(11.0),
                Color::WHITE.alpha(0.82),
                Align::Right,
            );
        }

        // -------------------------------------------------------- 2. Authentic macOS Analog Clock Widget (Small 164x164)
        {
            p.draw_liquid_glass(l.clock, CARD_R, 1.0, 0.30);

            let cx = l.clock.cx();
            let cy = l.clock.cy();
            let dial_r = 65.0;

            let dial_bg = if dark { Color::hexa(0x0E121C, 0.42) } else { Color::WHITE.alpha(0.76) };
            let dial_rim = if dark { Color::WHITE.alpha(0.22) } else { Color::hexa(0x162036, 0.14) };
            p.fill_circle(cx, cy, dial_r, dial_bg);
            p.stroke_circle(cx, cy, dial_r, 1.0, dial_rim);

            for i in 0..12 {
                let ang = (i as f32 / 12.0) * 2.0 * PI - PI * 0.5;
                let major = i % 3 == 0;
                let inner = if major { dial_r - 9.0 } else { dial_r - 6.0 };
                let outer = dial_r - 2.5;
                let col = if major { ink.alpha(0.92) } else { muted };
                let w_tick = if major { 1.8 } else { 1.1 };
                p.line(
                    cx + inner * ang.cos(),
                    cy + inner * ang.sin(),
                    cx + outer * ang.cos(),
                    cy + outer * ang.sin(),
                    w_tick,
                    col,
                );
            }

            let num_r = dial_r - 19.0;
            for (lbl, idx) in [("12", 0), ("3", 3), ("6", 6), ("9", 9)] {
                let ang = (idx as f32 / 12.0) * 2.0 * PI - PI * 0.5;
                let nx = cx + num_r * ang.cos();
                let ny = cy + num_r * ang.sin();
                p.text(
                    lbl,
                    Rect::new(nx - 14.0, ny - 9.0, 28.0, 18.0),
                    Font::display_semibold(12.0),
                    ink.alpha(0.92),
                    Align::Center,
                );
            }

            let clock_tag = if !self.cfg.clock_label.trim().is_empty() {
                self.cfg.clock_label.trim().to_ascii_uppercase()
            } else {
                let c = wx.place.split(',').next().unwrap_or("LOC").trim();
                let abbrev: String = c.chars().filter(|ch| ch.is_ascii_alphabetic()).take(3).collect();
                if abbrev.is_empty() { "LOC".into() } else { abbrev.to_ascii_uppercase() }
            };
            p.text(
                &format!("{clock_tag} {:02}:{:02}", now.wHour, now.wMinute),
                Rect::new(cx - 38.0, cy + 16.0, 76.0, 14.0),
                Font::display_semibold(9.5),
                dim,
                Align::Center,
            );

            let min_f = now.wMinute as f32;
            let hr_f = (now.wHour % 12) as f32 + min_f / 60.0;
            let hr_ang = (hr_f / 12.0) * 2.0 * PI - PI * 0.5;
            let min_ang = (min_f / 60.0) * 2.0 * PI - PI * 0.5;

            p.line(cx, cy, cx + 34.0 * hr_ang.cos(), cy + 34.0 * hr_ang.sin(), 3.6, ink);
            p.line(cx, cy, cx + 50.0 * min_ang.cos(), cy + 50.0 * min_ang.sin(), 2.3, ink.alpha(0.92));

            p.fill_circle(cx, cy, 7.2, theme::APPLE_ORANGE.alpha(0.32));
            p.fill_circle(cx, cy, 4.4, theme::APPLE_ORANGE);
            p.fill_circle(cx, cy, 1.8, if dark { Color::hexa(0x0E121C, 0.95) } else { Color::WHITE });
        }

        // -------------------------------------------------------- 3. Authentic macOS Calendar Widget (Small 164x164)
        {
            p.draw_liquid_glass(l.calendar, CARD_R, 1.0, 0.30);

            const MONTHS_SHORT: [&str; 12] = [
                "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
            ];
            let m_idx = ((self.view_month as usize).max(1) - 1) % 12;
            let hdr = format!("{} {}", MONTHS_SHORT[m_idx], self.view_year);
            p.text(&hdr, l.cal_hdr, Font::display_semibold(11.5), theme::APPLE_RED, Align::Left);

            for (btn, glyph, hit) in [(l.cal_prev, '\u{E76B}', Hit::CalPrev), (l.cal_next, '\u{E76C}', Hit::CalNext)] {
                if self.hover == Some(hit) {
                    p.fill_circle(btn.cx(), btn.cy(), 8.5, hov_fill);
                }
                p.icon(glyph, btn, 8.5, dim);
            }

            const WK: [&str; 7] = ["M", "T", "W", "T", "F", "S", "S"];
            let gx = l.calendar.x + 10.0;
            let cw = (l.calendar.w - 20.0) / 7.0;
            let wy = l.calendar.y + 33.0;
            for (i, wn) in WK.iter().enumerate() {
                let col = if i >= 5 { muted } else { dim };
                p.text(wn, Rect::new(gx + i as f32 * cw, wy, cw, 14.0), Font::display_semibold(9.0), col, Align::Center);
            }

            let first_mon = (weekday_of(self.view_year, self.view_month, 1) + 6) % 7;
            let days = days_in_month(self.view_year, self.view_month);
            let mut row = 0usize;
            let mut col = first_mon;
            let sy = wy + 16.0;
            let rh = 18.0;
            for d in 1..=days {
                let cell = Rect::new(gx + col as f32 * cw, sy + row as f32 * rh, cw, rh);
                let is_today = self.view_year == now.wYear as i32
                    && self.view_month == now.wMonth as u32
                    && d == now.wDay as u32;
                if is_today {
                    p.fill_circle(cell.cx(), cell.cy(), 10.5, theme::APPLE_RED.alpha(0.30));
                    p.fill_circle(cell.cx(), cell.cy(), 8.2, theme::APPLE_RED);
                    p.text(&d.to_string(), cell, Font::display_semibold(9.5), Color::WHITE, Align::Center);
                } else {
                    let c = if col >= 5 { dim } else { ink.alpha(0.92) };
                    p.text(&d.to_string(), cell, Font::display_medium(9.5), c, Align::Center);
                }
                col += 1;
                if col == 7 {
                    col = 0;
                    row += 1;
                }
            }
        }

        // -------------------------------------------------------- 4. Authentic Apple Batteries & System Rings (Medium 344x152)
        {
            p.draw_liquid_glass(l.system, CARD_R, 1.0, 0.30);

            let bat_pct = self.sys.battery.map(|b| b.percent as f32).unwrap_or(100.0);
            let bat_color = match self.sys.battery {
                Some(b) if b.charging || b.on_ac => theme::APPLE_GREEN,
                Some(b) if b.percent <= 20 => theme::APPLE_RED,
                Some(b) if b.percent <= 35 => theme::APPLE_YELLOW,
                _ => theme::APPLE_GREEN,
            };
            let bat_glyph = match self.sys.battery {
                Some(b) if b.charging || b.on_ac => '\u{E945}',
                _ => '\u{E83F}',
            };

            let rings: [(&str, char, f32, Color); 4] = [
                ("CPU", '\u{E950}', self.sys.cpu_pct, theme::APPLE_BLUE),
                ("RAM", '\u{E964}', self.sys.ram_pct, theme::APPLE_PURPLE),
                ("Disk", '\u{EDA2}', self.sys.disk_pct, theme::APPLE_ORANGE),
                ("Power", bat_glyph, bat_pct, bat_color),
            ];
            let slot_w = (l.system.w - 28.0) / 4.0;
            let r_cy = l.system.y + 52.0;
            let ring_track = if dark { Color::WHITE.alpha(0.16) } else { Color::hexa(0x162036, 0.14) };
            for (i, (label, glyph, pct, color)) in rings.iter().enumerate() {
                let cx = l.system.x + 14.0 + slot_w * (i as f32 + 0.5);
                p.draw_ring(cx, r_cy, 27.0, 9.5, *pct / 100.0, Color::TRANSPARENT, color.alpha(if dark { 0.24 } else { 0.16 }));
                p.draw_ring(cx, r_cy, 27.0, 5.4, *pct / 100.0, ring_track, *color);
                p.icon(*glyph, Rect::new(cx - 14.0, r_cy - 14.0, 28.0, 28.0), 15.0, ink);
                p.text(
                    &format!("{}%", pct.round() as u32),
                    Rect::new(cx - 28.0, r_cy + 33.0, 56.0, 16.0),
                    Font::display_semibold(12.0),
                    ink,
                    Align::Center,
                );
                p.text(
                    label,
                    Rect::new(cx - 28.0, r_cy + 49.0, 56.0, 14.0),
                    Font::ui(10.0),
                    dim,
                    Align::Center,
                );
            }

            let div_y = l.system.bottom() - 32.0;
            p.line(l.system.x + 18.0, div_y, l.system.right() - 18.0, div_y, 0.75, div_c);
            p.text(
                &self.sys.uptime_text,
                Rect::new(l.system.x + 18.0, div_y + 7.0, 140.0, 18.0),
                Font::ui(11.0),
                dim,
                Align::Left,
            );
            p.text(
                &format!("{:.1} / {:.1} GB RAM", self.sys.ram_used_gb, self.sys.ram_total_gb),
                Rect::new(l.system.right() - 160.0, div_y + 7.0, 142.0, 18.0),
                Font::ui(11.0),
                dim,
                Align::Right,
            );
        }

        // -------------------------------------------------------- 5. Authentic Apple Focus / Custom Toggle Widget (344x86)
        {
            let custom_movie = !self.cfg.movie_night_script.trim().is_empty();
            let active = if custom_movie { self.movie.active } else { focus::is_on().unwrap_or(false) };
            let accent = if active {
                if custom_movie { theme::APPLE_GREEN } else { Color::hex(0xBF5AF2) }
            } else {
                Color::hex(0xBF5AF2)
            };
            p.draw_liquid_glass(l.movie, CARD_R, 1.0, 0.30);

            let badge_cx = l.movie.x + 38.0;
            let badge_cy = l.movie.cy();
            p.fill_circle(badge_cx, badge_cy, 22.0, accent.alpha(if active { 0.34 } else { 0.22 }));
            p.stroke_circle(badge_cx, badge_cy, 22.0, 1.0, accent.alpha(0.65));
            let glyph = if custom_movie { '\u{E714}' } else { '\u{E708}' };
            p.icon(glyph, Rect::new(badge_cx - 14.0, badge_cy - 14.0, 28.0, 28.0), 17.0, if dark { Color::WHITE } else { accent.lerp(Color::BLACK, 0.2) });

            let title = if custom_movie {
                if self.switching_movie { "Movie Night · Switching…" } else { "Movie Night" }
            } else {
                "Do Not Disturb"
            };
            p.text(
                title,
                Rect::new(l.movie.x + 70.0, l.movie.y + 20.0, 195.0, 20.0),
                Font::display_semibold(14.0),
                ink,
                Align::Left,
            );
            let sub_txt = if custom_movie {
                if active {
                    "Battery max · Wi-Fi & BT paused"
                } else {
                    "Offline max-battery video mode"
                }
            } else if active {
                "Focus active · Banners silenced"
            } else {
                "Silence notifications on Windows"
            };
            let sub_r = Rect::new(l.movie.x + 70.0, l.movie.y + 42.0, 196.0, 18.0);
            p.push_clip(sub_r);
            p.text(sub_txt, sub_r, Font::ui(11.0), dim, Align::Left);
            p.pop_clip();

            let tr = l.movie_toggle;
            let track_c = if active {
                if custom_movie { theme::APPLE_GREEN } else { Color::hex(0xBF5AF2) }
            } else if self.hover == Some(Hit::MovieToggle) {
                hov_fill
            } else {
                idle
            };
            p.fill_rrect(tr, tr.h / 2.0, track_c);
            p.stroke_rrect(tr, tr.h / 2.0, 0.85, div_c);
            let knob_x = if active { tr.right() - 15.0 } else { tr.x + 15.0 };
            p.fill_circle(knob_x, tr.cy(), 12.0, Color::WHITE);
        }

        // -------------------------------------------------------- 6. Authentic Apple Network Widget (Large 356x396)
        {
            p.draw_liquid_glass(l.network, CARD_R, 1.0, 0.30);

            p.icon('\u{E701}', Rect::new(l.network.x + 16.0, l.network.y + 15.0, 20.0, 20.0), 14.0, theme::accent());
            p.text(
                "Network",
                Rect::new(l.network.x + 40.0, l.network.y + 14.0, 86.0, 22.0),
                Font::display_semibold(15.0),
                ink,
                Align::Left,
            );

            if !self.cfg.router_widget_url.trim().is_empty() {
                if router.online {
                    let status_pill_txt = if !router.labels[0].is_empty() && !router.labels[1].is_empty() {
                        format!("{} · {}", router.labels[0], router.labels[1].replace("Net ", ""))
                    } else {
                        router.labels[0].clone()
                    };
                    let sp = Rect::new(l.network.right() - 154.0, l.network.y + 14.0, 138.0, 22.0);
                    p.fill_rrect(sp, 11.0, idle);
                    p.stroke_rrect(sp, 11.0, 0.75, div_c);
                    p.fill_circle(sp.x + 11.0, sp.cy(), 3.5, theme::APPLE_GREEN);
                    let st_r = Rect::new(sp.x + 20.0, sp.y, sp.w - 26.0, sp.h);
                    p.push_clip(st_r);
                    p.text(&status_pill_txt, st_r, Font::display_medium(10.5), sub, Align::Left);
                    p.pop_clip();

                    for (i, ((row_r, pill_r), dev)) in l.net_rows.iter().zip(router.rows.iter()).enumerate() {
                        let row_hov = self.hover == Some(Hit::NetRow(i));
                        let row_bg = if row_hov { hov_fill } else if dark { Color::WHITE.alpha(0.06) } else { Color::hexa(0x162036, 0.05) };
                        p.fill_rrect(*row_r, 12.0, row_bg);
                        let name_r = Rect::new(row_r.x + 11.0, row_r.y + 4.0, 168.0, 17.0);
                        p.push_clip(name_r);
                        p.text(&dev.name, name_r, Font::display_semibold(12.0), ink, Align::Left);
                        p.pop_clip();

                        let act_r = Rect::new(row_r.x + 11.0, row_r.y + 21.0, 168.0, 14.0);
                        p.push_clip(act_r);
                        p.text(&dev.activity, act_r, Font::ui(9.8), dim, Align::Left);
                        p.pop_clip();

                        if !dev.down.is_empty() {
                            let dl_c = if dark { Color::hex(0x64D2FF) } else { Color::hex(0x0066CC) };
                            p.text(&dev.down, Rect::new(pill_r.x - 62.0, row_r.y + 4.0, 54.0, 15.0), Font::display_semibold(10.5), dl_c, Align::Right);
                        }
                        if !dev.up.is_empty() {
                            p.text(&dev.up, Rect::new(pill_r.x - 62.0, row_r.y + 20.0, 54.0, 14.0), Font::ui(9.5), muted, Align::Right);
                        }

                        let cap_hov = self.hover == Some(Hit::NetCap(i));
                        p.fill_rrect(*pill_r, 11.5, dev.color.alpha(if cap_hov { 0.36 } else { 0.22 }));
                        p.stroke_rrect(*pill_r, 11.5, 0.85, dev.color.alpha(0.62));
                        p.text(&dev.cap, *pill_r, Font::display_semibold(10.5), ink, Align::Center);
                    }

                    let cdiv_y = l.network.bottom() - 118.0;
                    p.line(l.network.x + 18.0, cdiv_y, l.network.right() - 18.0, cdiv_y, 0.75, div_c);
                    let ctitle_r = Rect::new(l.network.x + 18.0, cdiv_y + 6.0, l.network.w - 36.0, 15.0);
                    p.push_clip(ctitle_r);
                    p.text(&router.cable_title, ctitle_r, Font::ui(10.0), muted, Align::Left);
                    p.pop_clip();

                    for (i, (pr, port)) in l.net_ports.iter().zip(router.ports.iter()).enumerate() {
                        p.text(&port.name, Rect::new(pr.x, pr.y - 29.0, pr.w, 15.0), Font::display_semibold(11.0), ink, Align::Left);
                        let st_r = Rect::new(pr.x, pr.y - 15.0, pr.w, 13.0);
                        p.push_clip(st_r);
                        p.text(&port.status, st_r, Font::ui(9.5), dim, Align::Left);
                        p.pop_clip();

                        let hov = self.hover == Some(Hit::NetPort(i));
                        p.fill_rrect(*pr, 13.0, port.color.alpha(if hov { 0.36 } else { 0.22 }));
                        p.stroke_rrect(*pr, 13.0, 0.85, port.color.alpha(0.62));
                        p.text(&port.cap, *pr, Font::display_semibold(10.5), ink, Align::Center);
                    }

                    let foot = format!("↓ {}  ↑ {}  ·  {}", router.tot_down, router.tot_up, router.status);
                    let fr = Rect::new(l.network.x + 18.0, l.network.bottom() - 31.0, l.network.w - 130.0, 20.0);
                    p.push_clip(fr);
                    p.text(&foot, fr, Font::ui(10.5), dim, Align::Left);
                    p.pop_clip();
                } else {
                    p.text("Connecting to router monitor…", l.network, Font::ui(12.5), dim, Align::Center);
                }

                let op_c = if self.hover == Some(Hit::NetOpenPanel) { ink } else { theme::accent() };
                p.text("Open panel ↗", l.net_panel_btn, Font::display_semibold(11.0), op_c, Align::Right);
            } else {
                let net = network::status();
                let (dot_c, pill_txt) = match net.kind {
                    network::NetKind::Disconnected => (theme::APPLE_RED, "Offline"),
                    _ if net.internet => (theme::APPLE_GREEN, "Online"),
                    _ => (theme::APPLE_YELLOW, "No Internet"),
                };
                let sp = Rect::new(l.network.right() - 104.0, l.network.y + 14.0, 88.0, 22.0);
                p.fill_rrect(sp, 11.0, idle);
                p.stroke_rrect(sp, 11.0, 0.75, div_c);
                p.fill_circle(sp.x + 11.0, sp.cy(), 3.5, dot_c);
                p.text(pill_txt, Rect::new(sp.x + 20.0, sp.y, sp.w - 24.0, sp.h), Font::display_medium(10.5), sub, Align::Left);

                let hero = Rect::new(l.network.x + 16.0, l.network.y + 52.0, l.network.w - 32.0, 88.0);
                p.fill_rrect(hero, 16.0, if dark { Color::WHITE.alpha(0.08) } else { Color::hexa(0x162036, 0.05) });
                p.stroke_rrect(hero, 16.0, 0.8, div_c);

                let badge_cx = hero.x + 36.0;
                let badge_cy = hero.cy();
                let badge_col = if net.kind == network::NetKind::Disconnected { muted } else { theme::accent() };
                p.fill_circle(badge_cx, badge_cy, 22.0, badge_col.alpha(0.24));
                p.stroke_circle(badge_cx, badge_cy, 22.0, 1.0, badge_col.alpha(0.60));
                match net.kind {
                    network::NetKind::Ethernet => {
                        p.icon('\u{E839}', Rect::new(badge_cx - 14.0, badge_cy - 14.0, 28.0, 28.0), 18.0, ink);
                    }
                    network::NetKind::Wifi => {
                        p.draw_macos_wifi(badge_cx, badge_cy, net.signal, true, net.internet, 1.0);
                    }
                    network::NetKind::Disconnected => {
                        p.draw_macos_wifi(badge_cx, badge_cy, 0, false, false, 1.0);
                    }
                }

                let net_title = match net.kind {
                    network::NetKind::Wifi => net.ssid.clone().unwrap_or_else(|| "Wi-Fi".into()),
                    network::NetKind::Ethernet => "Ethernet".into(),
                    network::NetKind::Disconnected => "Not Connected".into(),
                };
                let nt_r = Rect::new(hero.x + 70.0, hero.y + 18.0, hero.w - 84.0, 22.0);
                p.push_clip(nt_r);
                p.text(&net_title, nt_r, Font::display_semibold(15.0), ink, Align::Left);
                p.pop_clip();

                let net_sub = match net.kind {
                    network::NetKind::Wifi => format!("Wi-Fi · Signal {}%", net.signal),
                    network::NetKind::Ethernet => "Wired LAN connection".into(),
                    network::NetKind::Disconnected => "Connect to Wi-Fi or Ethernet".into(),
                };
                p.text(&net_sub, Rect::new(hero.x + 70.0, hero.y + 42.0, hero.w - 84.0, 16.0), Font::ui(11.5), dim, Align::Left);

                let bar_bg = Rect::new(hero.x + 70.0, hero.y + 64.0, hero.w - 88.0, 6.0);
                p.fill_rrect(bar_bg, 3.0, idle);
                let pct = match net.kind {
                    network::NetKind::Wifi => (net.signal as f32 / 100.0).clamp(0.0, 1.0),
                    network::NetKind::Ethernet => 1.0,
                    network::NetKind::Disconnected => 0.0,
                };
                if pct > 0.0 {
                    p.fill_rrect(Rect::new(bar_bg.x, bar_bg.y, (bar_bg.w * pct).max(6.0), bar_bg.h), 3.0, dot_c);
                }

                let bat_str = match self.sys.battery {
                    Some(b) if b.charging => format!("{}% · Charging", b.percent),
                    Some(b) if b.on_ac => format!("{}% · Plugged in", b.percent),
                    Some(b) => format!("{}% · On Battery", b.percent),
                    None => "AC Power".into(),
                };
                let rows = [
                    ("Device", self.host_name.as_str()),
                    ("Memory", &format!("{:.1} / {:.1} GB used", self.sys.ram_used_gb, self.sys.ram_total_gb)),
                    ("Power", bat_str.as_str()),
                    ("Uptime", self.sys.uptime_text.as_str()),
                ];
                for (i, (k, v)) in rows.iter().enumerate() {
                    let rr = Rect::new(l.network.x + 16.0, l.network.y + 154.0 + i as f32 * 40.0, l.network.w - 32.0, 34.0);
                    p.fill_rrect(rr, 10.0, if dark { Color::WHITE.alpha(0.06) } else { Color::hexa(0x162036, 0.05) });
                    p.text(k, Rect::new(rr.x + 12.0, rr.y, 90.0, rr.h), Font::display_medium(11.5), dim, Align::Left);
                    let vr = Rect::new(rr.x + 104.0, rr.y, rr.w - 116.0, rr.h);
                    p.push_clip(vr);
                    p.text(v, vr, Font::display_semibold(11.5), ink, Align::Right);
                    p.pop_clip();
                }

                let wb = l.net_wifi_btn;
                let whov = self.hover == Some(Hit::NetOpenWifi);
                p.fill_rrect(wb, 11.0, theme::accent().alpha(if whov { 0.34 } else { 0.20 }));
                p.stroke_rrect(wb, 11.0, 0.85, theme::accent().alpha(0.60));
                p.text("Choose Wi-Fi Network", wb, Font::display_semibold(12.0), ink, Align::Center);

                let op_c = if self.hover == Some(Hit::NetOpenPanel) { ink } else { theme::accent() };
                p.text("Settings ↗", l.net_panel_btn, Font::display_semibold(11.0), op_c, Align::Right);
            }
        }

        // -------------------------------------------------------- 7. Authentic Apple Shortcuts / Quick Access 2x4 Grid (356x190)
        {
            p.draw_liquid_glass(l.quick, CARD_R, 1.0, 0.30);
            p.text(
                "Shortcuts",
                Rect::new(l.quick.x + 18.0, l.quick.y + 13.0, 160.0, 20.0),
                Font::display_semibold(14.0),
                ink,
                Align::Left,
            );
            p.text(
                "Explorer",
                Rect::new(l.quick.right() - 80.0, l.quick.y + 14.0, 62.0, 18.0),
                Font::ui(11.0),
                muted,
                Align::Right,
            );

            for (i, (item, tile)) in self.shortcuts.iter().zip(l.quick_tiles.iter()).enumerate() {
                let col = Color::hex(item.color);
                let hov = self.hover == Some(Hit::QuickFolder(i));
                p.fill_rrect(*tile, 11.0, col.alpha(if hov { 0.24 } else { 0.12 }));
                p.stroke_rrect(*tile, 11.0, 0.85, col.lerp(Color::WHITE, 0.35).alpha(if hov { 0.62 } else { 0.32 }));

                let badge = Rect::new(tile.x + 5.0, tile.cy() - 10.5, 21.0, 21.0);
                p.fill_rrect_grad(
                    badge,
                    6.5,
                    (badge.x, badge.y),
                    (badge.x, badge.bottom()),
                    &[(0.0, col.lerp(Color::WHITE, 0.22)), (1.0, col)],
                );
                p.icon(item.glyph, badge, 11.5, Color::WHITE);

                let lbl_r = Rect::new(badge.right() + 8.0, tile.y, tile.w - 38.0, tile.h);
                p.push_clip(lbl_r);
                p.text(&item.label, lbl_r, Font::display_medium(11.5), ink, Align::Left);
                p.pop_clip();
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
            Event::MouseDown { .. } => {
                // Keep widgets pinned behind all normal app windows even when clicked.
                pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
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
                        if let Some(sc) = self.shortcuts.get(i) {
                            let target = sc.path.clone();
                            let is_dir = !target.starts_with("shell:") && std::path::Path::new(&target).is_dir();
                            if is_dir && crate::config::current().finder.use_for_shortcuts {
                                cx.post(AppEvent::OpenFinder(target));
                            } else {
                                let _ = std::thread::spawn(move || unsafe {
                                    let p = HSTRING::from(target);
                                    let _ = ShellExecuteW(None, w!("open"), &p, None, None, SW_SHOWNORMAL);
                                });
                            }
                        }
                    }
                    Hit::MovieToggle => {
                        if self.cfg.movie_night_script.trim().is_empty() {
                            let next = !focus::is_on().unwrap_or(false);
                            focus::set(next, || app::post(AppEvent::StatusChanged));
                            cx.invalidate();
                        } else {
                            self.switching_movie = true;
                            cx.invalidate();
                            telemetry::toggle_movie_night(&self.cfg.movie_night_script);
                        }
                    }
                    Hit::NetOpenWifi => {
                        let mon = monitor::primary();
                        let s = mon.scale;
                        cx.post(AppEvent::ToggleWifiPopover {
                            x: mon.rect.right - (205.0 * s).round() as i32,
                            y: (28.0 * s).round() as i32,
                        });
                    }
                    Hit::NetOpenPanel => {
                        let base = self.cfg.router_widget_url.trim();
                        if base.is_empty() {
                            power::open("ms-settings:network");
                        } else {
                            power::open(&format!("{}/", base.trim_end_matches('/')));
                        }
                    }
                    Hit::NetRow(i) => {
                        let base = self.cfg.router_widget_url.trim();
                        if !base.is_empty() {
                            if let Some(mac) = self.shared.lock().ok().and_then(|g| g.router.rows.get(i).map(|r| r.mac.clone())) {
                                power::open(&format!("{}/#{mac}", base.trim_end_matches('/')));
                            }
                        }
                    }
                    Hit::NetCap(i) => {
                        let base = self.cfg.router_widget_url.trim();
                        if !base.is_empty() {
                            if let Some(mac) = self.shared.lock().ok().and_then(|g| g.router.rows.get(i).map(|r| r.mac.clone())) {
                                telemetry::router_post(base, &format!("/api/cycle?mac={mac}"));
                                spawn_router_fetch(
                                    self.shared.clone(),
                                    cx.hwnd(),
                                    self.cfg.router_widget_url.clone(),
                                    self.cfg.router_backend_script.clone(),
                                    false,
                                );
                            }
                        }
                    }
                    Hit::NetPort(i) => {
                        let base = self.cfg.router_widget_url.trim();
                        if !base.is_empty() {
                            if let Some(id) = self.shared.lock().ok().and_then(|g| g.router.ports.get(i).map(|p| p.id.clone())) {
                                telemetry::router_post(base, &format!("/api/portcycle?port={id}"));
                                spawn_router_fetch(
                                    self.shared.clone(),
                                    cx.hwnd(),
                                    self.cfg.router_widget_url.clone(),
                                    self.cfg.router_backend_script.clone(),
                                    false,
                                );
                            }
                        }
                    }
                }
            }
            Event::MouseUp { x, y, button: Button::Right } => {
                let base = self.cfg.router_widget_url.trim();
                if base.is_empty() {
                    return;
                }
                let (w, h) = cx.size();
                if let Some(hit) = self.hit_test(w, h, *x, *y) {
                    match hit {
                        Hit::NetCap(i) => {
                            if let Some(mac) = self.shared.lock().ok().and_then(|g| g.router.rows.get(i).map(|r| r.mac.clone())) {
                                telemetry::router_post(base, &format!("/api/cap?mac={mac}&level=none"));
                                spawn_router_fetch(
                                    self.shared.clone(),
                                    cx.hwnd(),
                                    self.cfg.router_widget_url.clone(),
                                    self.cfg.router_backend_script.clone(),
                                    false,
                                );
                            }
                        }
                        Hit::NetPort(i) => {
                            if let Some(id) = self.shared.lock().ok().and_then(|g| g.router.ports.get(i).map(|p| p.id.clone())) {
                                telemetry::router_post(base, &format!("/api/portcap?port={id}&level=none"));
                                spawn_router_fetch(
                                    self.shared.clone(),
                                    cx.hwnd(),
                                    self.cfg.router_widget_url.clone(),
                                    self.cfg.router_backend_script.clone(),
                                    false,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Timer(TIMER_SYS) => {
                if !is_desktop_occluded() {
                    let next_sys = telemetry::query_sys_stats(&mut self.cpu_prev);
                    let next_movie = telemetry::read_movie_night_state(&self.cfg.movie_night_state_file);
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
                    spawn_router_fetch(
                        self.shared.clone(),
                        cx.hwnd(),
                        self.cfg.router_widget_url.clone(),
                        self.cfg.router_backend_script.clone(),
                        false,
                    );
                }
            }
            Event::Timer(TIMER_WEATHER) => {
                spawn_weather_fetch(
                    self.shared.clone(),
                    cx.hwnd(),
                    self.cfg.weather_location.clone(),
                    self.cfg.weather_location_file.clone(),
                );
            }
            Event::Timer(TIMER_CLOCK) => {
                cx.set_timer(TIMER_CLOCK, ms_to_next_minute());
                if !is_desktop_occluded() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::StatusChanged) => {
                pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
                if !is_desktop_occluded() {
                    self.sys.battery = crate::sys::battery::battery();
                    self.movie = telemetry::read_movie_night_state(&self.cfg.movie_night_state_file);
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::Resumed) => {
                pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
                cx.set_timer(TIMER_CLOCK, ms_to_next_minute());
                if !is_desktop_occluded() {
                    self.sys = telemetry::query_sys_stats(&mut self.cpu_prev);
                    self.movie = telemetry::read_movie_night_state(&self.cfg.movie_night_state_file);
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::ConfigChanged) => {
                let want = crate::config::current().widgets.enabled;
                if want != self.cfg.enabled {
                    self.cfg.enabled = want;
                    if want {
                        self.glass.show();
                        cx.show(false);
                        pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
                        cx.invalidate();
                    } else {
                        self.glass.hide();
                        cx.hide();
                    }
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if self.cfg.enabled {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                let mon = monitor::primary();
                let s = mon.scale;
                let top_px = ((28.0 + WIDGET_OFFSET_Y) * s).round() as i32;
                let x = mon.rect.left + (WIDGET_OFFSET_X * s).round() as i32;
                let y = mon.rect.top + top_px;
                let w_px = (WIDGET_WIN_W * s).round() as i32;
                let h_px = (WIDGET_WIN_H * s).round() as i32;
                let layout = WidgetLayout::compute(WIDGET_WIN_W, WIDGET_WIN_H);
                let cards_px = layout.glass_cards_px(s);
                self.glass.update_desktop_cards(GlassStyle::PANEL, x, y, w_px, h_px, &cards_px);
                cx.set_bounds_px(x, y, w_px, h_px);
                pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
                cx.invalidate();
            }
            Event::Raw { msg, lparam, .. } => {
                let m = *msg;
                if m == WM_WINDOWPOSCHANGING && *lparam != 0 {
                    unsafe {
                        let wp = &mut *(*lparam as *mut WINDOWPOS);
                        // Whenever Windows attempts to change our Z-order (e.g. show, activate, click),
                        // force us right back to HWND_BOTTOM behind every application window!
                        if wp.flags.0 & SWP_NOZORDER.0 == 0 {
                            wp.hwndInsertAfter = HWND_BOTTOM;
                        }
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
