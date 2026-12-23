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
mod weather_fx;

use std::f32::consts::PI;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible,
    IsZoomed, PostMessageW, SetTimer, SetWindowPos, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GWL_EXSTYLE, GW_HWNDNEXT, HWND_BOTTOM, HTCLIENT, HTTRANSPARENT, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER, WINDOWPOS, WINEVENT_OUTOFCONTEXT, WM_APP, WM_NCHITTEST,
    WM_WINDOWPOSCHANGING, WS_EX_TOOLWINDOW,
};

use crate::app::{self, AppEvent};
use crate::config::WidgetsConfig;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, KnownFolder};
use crate::sys::{focus, network, power};
use crate::theme;

use self::telemetry::{CpuSample, MovieNightState, RouterData, SysStats, WeatherData};

const TIMER_SYS: usize = 71;
const TIMER_NET: usize = 72;
const TIMER_WEATHER: usize = 73;
const TIMER_CLOCK: usize = 74;
const TIMER_WEATHER_RETRY: usize = 75;
const TIMER_MOVIE: usize = 76;
/// Weather animation frames (~30 fps) while the widgets are visible.
const TIMER_WX_ANIM: usize = 77;
const WX_FRAME_MS: u32 = 33;

const SYS_INTERVAL_MS: u32 = 5000;
const NET_INTERVAL_MS: u32 = 4000;
const WEATHER_INTERVAL_MS: u32 = 30 * 60 * 1000;
const WEATHER_RETRY_MS: u32 = 60 * 1000;
const MOVIE_POLL_MS: u32 = 1000;
const MOVIE_SWITCH_TIMEOUT: Duration = Duration::from_secs(10);
/// CPU ring only repaints when usage moved at least this many percentage points.
const CPU_DEADBAND: f32 = 2.0;

const WM_WIDGET_WEATHER: u32 = WM_APP + 0x610;
const WM_WIDGET_ROUTER: u32 = WM_APP + 0x611;
const WM_WIDGET_FG: u32 = WM_APP + 0x612;

/// Widget surface HWND for the WinEvent foreground hook (0 = not created yet).
static WIDGET_HWND: AtomicIsize = AtomicIsize::new(0);
/// Coalesces foreground / minimize WinEvents into one posted message.
static FG_PENDING: AtomicBool = AtomicBool::new(false);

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
    let kf = |f: KnownFolder| apps::known_folder(f).to_string_lossy().into_owned();
    vec![
        QuickShortcut { label: "Desktop".into(), glyph: '\u{E7F4}', color: 0x0A84FF, path: kf(KnownFolder::Desktop) },
        QuickShortcut { label: "Downloads".into(), glyph: '\u{E896}', color: 0x32ADE6, path: kf(KnownFolder::Downloads) },
        QuickShortcut { label: "Documents".into(), glyph: '\u{E8A5}', color: 0x30D158, path: kf(KnownFolder::Documents) },
        QuickShortcut { label: "Pictures".into(), glyph: '\u{EB9F}', color: 0xFF9F0A, path: kf(KnownFolder::Pictures) },
        QuickShortcut { label: "Music".into(), glyph: '\u{EC4F}', color: 0xFF375F, path: kf(KnownFolder::Music) },
        QuickShortcut { label: "Videos".into(), glyph: '\u{E714}', color: 0x5E5CE6, path: kf(KnownFolder::Videos) },
        QuickShortcut { label: "Home".into(), glyph: '\u{E80F}', color: 0xFFD60A, path: kf(KnownFolder::Home) },
        QuickShortcut { label: "Trash".into(), glyph: '\u{E74D}', color: 0xFF453A, path: "shell:RecycleBinFolder".into() },
    ]
}

/// Expand `%VAR%` references and a leading `~` in a user-entered shortcut path.
fn expand_user_path(raw: &str) -> String {
    let raw = raw.trim().trim_matches('"');
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    if out == "~" || out.starts_with("~\\") || out.starts_with("~/") {
        let home = apps::known_folder(KnownFolder::Home);
        let tail = out[1..].trim_start_matches(['\\', '/']);
        let full = if tail.is_empty() { home } else { home.join(tail) };
        return full.to_string_lossy().into_owned();
    }
    out
}

fn is_explorer_exe(path: &str) -> bool {
    let p = path.trim().trim_matches('"').to_ascii_lowercase();
    p == "explorer" || p == "explorer.exe" || p.ends_with("\\explorer.exe") || p.ends_with("/explorer.exe")
}

/// What clicking a Quick Access tile should do.
enum ShortcutAction {
    Finder(String),
    ToggleFinder,
    Shell(String),
}

fn resolve_shortcut(raw: &str, use_finder: bool) -> ShortcutAction {
    let expanded = expand_user_path(raw);
    let mut target = expanded.clone();
    if target.to_ascii_lowercase().ends_with(".lnk") {
        if let Some(t) = apps::resolve_lnk_target(&target) {
            if !t.trim().is_empty() {
                target = t;
            }
        }
    }
    if use_finder && !target.to_ascii_lowercase().starts_with("shell:") {
        if is_explorer_exe(&target) {
            return ShortcutAction::ToggleFinder;
        }
        if Path::new(&target).is_dir() {
            return ShortcutAction::Finder(target);
        }
    }
    // Launch the original (a .lnk keeps its arguments and working folder).
    ShortcutAction::Shell(expanded)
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
    /// A background weather fetch is running.
    weather_busy: bool,
    /// A periodic router poll is running (actions always run).
    router_busy: bool,
    /// Consecutive failed router polls; offline after 2.
    router_fails: u32,
}

/// Everything from the live network status that the Network widget shows.
/// Wi-Fi signal is bucketed so 1% jitter never causes a repaint.
#[derive(Clone, PartialEq, Eq)]
struct NetSig {
    kind: network::NetKind,
    ssid: Option<String>,
    internet: bool,
    bucket: u8,
    tier: u8,
}

fn net_sig(n: &network::Network) -> NetSig {
    let tier = match n.kind {
        network::NetKind::Wifi if n.signal >= 67 => 3,
        network::NetKind::Wifi if n.signal >= 34 => 2,
        network::NetKind::Wifi => 1,
        _ => 0,
    };
    NetSig {
        kind: n.kind,
        ssid: n.ssid.clone(),
        internet: n.internet,
        bucket: if n.kind == network::NetKind::Wifi { n.signal / 5 } else { 0 },
        tier,
    }
}

/// Window geometry last applied (x, y, w, h, scale bits); skips no-op display changes.
type Geom = (i32, i32, i32, i32, u32);

fn widget_geom() -> Geom {
    let mon = monitor::primary();
    let s = mon.scale;
    let top_px = ((28.0 + WIDGET_OFFSET_Y) * s).round() as i32;
    let x = mon.rect.left + (WIDGET_OFFSET_X * s).round() as i32;
    let y = mon.rect.top + top_px;
    let w_px = (WIDGET_WIN_W * s).round() as i32;
    let h_px = (WIDGET_WIN_H * s).round() as i32;
    (x, y, w_px, h_px, s.to_bits())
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
    pressed: Option<Hit>,
    /// Set when the Movie Night script was started; cleared when the state flips or after 10 s.
    switching_since: Option<Instant>,
    view_year: i32,
    view_month: u32,
    /// (year, month) of "today" as last seen, for calendar month rollover.
    today_ym: (i32, u32),
    /// Cached live network status (never queried from paint()).
    net: network::Network,
    net_sig: NetSig,
    focus_on: Option<bool>,
    occluded: bool,
    geom: Geom,
    weather_failed: bool,
    use_finder: bool,
    /// Windows "Show animations" is on, so the weather animates.
    wx_motion: bool,
    /// Cached layers for animation frames: everything static under the weather
    /// effects, and the weather card's text above them. Rebuilt on any change.
    wx_cache: Option<WxCache>,
    wx_cache_dirty: bool,
    /// Sky and day/night of the last full paint, for animation-only frames.
    wx_sky: weather_fx::Sky,
    wx_night: bool,
    /// Another window hides the whole weather card, so frames are skipped.
    wx_hidden: bool,
    wx_frames: u32,
}

/// Which part of the scene `paint_scene` draws.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    /// Everything (no caching: animations off).
    Full,
    /// Everything except the weather effects, icon and the weather card's text.
    Base,
    /// Only the weather card's glass edge and text.
    Top,
}

struct WxCache {
    base: windows::Win32::Graphics::Direct2D::ID2D1Bitmap1,
    top: windows::Win32::Graphics::Direct2D::ID2D1Bitmap1,
    key: (u32, u32, u64),
}

pub struct WidgetsHandle {
    pub surface: Surface,
    pub glass: Glass,
}

pub fn create(cfg: &WidgetsConfig) -> Result<WidgetsHandle> {
    let geom = widget_geom();
    let (x, y, w_px, h_px, s_bits) = geom;
    let s = f32::from_bits(s_bits);

    let layout = WidgetLayout::compute(WIDGET_WIN_W, WIDGET_WIN_H);
    let cards_px = layout.glass_cards_px(s);
    let glass = Glass::create_desktop_cards(GlassStyle::PANEL, x, y, w_px, h_px, &cards_px)?;

    let now = unsafe { GetLocalTime() };
    let mut cpu_prev = CpuSample::default();
    let _ = telemetry::sample_cpu(&mut cpu_prev);
    let sys = telemetry::query_sys_stats(&mut cpu_prev);
    let movie = telemetry::read_movie_night_state(&cfg.movie_night_state_file);

    let host_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into());
    let shortcuts = build_shortcuts(cfg);

    let mut initial_weather = WeatherData::default();
    if let (_, Some(p)) = telemetry::resolve_location(&cfg.weather_location, &cfg.weather_location_file) {
        initial_weather.place = p;
    }

    let shared = Arc::new(Mutex::new(AsyncShared {
        weather: initial_weather,
        router: RouterData::default(),
        weather_busy: false,
        router_busy: false,
        router_fails: 0,
    }));

    let has_router = !cfg.router_widget_url.trim().is_empty();
    let net = network::status();

    let view = DesktopWidgetsView {
        cfg: cfg.clone(),
        shortcuts,
        greeting_name: greeting_for(cfg),
        host_name,
        glass,
        cpu_prev,
        sys,
        movie,
        shared: shared.clone(),
        hover: None,
        pressed: None,
        switching_since: None,
        view_year: now.wYear as i32,
        view_month: now.wMonth as u32,
        today_ym: (now.wYear as i32, now.wMonth as u32),
        net_sig: net_sig(&net),
        net,
        focus_on: focus::is_on(),
        occluded: is_desktop_occluded(),
        geom,
        weather_failed: false,
        use_finder: crate::config::finder_use_for_shortcuts(),
        wx_motion: animations_enabled(),
        wx_cache: None,
        wx_cache_dirty: true,
        wx_sky: weather_fx::Sky::Partly,
        wx_night: false,
        wx_hidden: false,
        wx_frames: 0,
    };

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: false, activatable: false, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )?;
    WIDGET_HWND.store(surface.hwnd.0 as isize, Ordering::Release);

    if cfg.enabled {
        glass.show();
        surface.show(false);
        pin_widgets_to_bottom(glass.hwnd, surface.hwnd);
    }
    unsafe {
        SetTimer(surface.hwnd, TIMER_SYS, SYS_INTERVAL_MS, None);
        if has_router {
            SetTimer(surface.hwnd, TIMER_NET, NET_INTERVAL_MS, None);
        }
        SetTimer(surface.hwnd, TIMER_WEATHER, WEATHER_INTERVAL_MS, None);
        SetTimer(surface.hwnd, TIMER_CLOCK, ms_to_next_minute(), None);
        SetTimer(surface.hwnd, TIMER_WX_ANIM, WX_FRAME_MS, None);
    }
    install_foreground_hook();

    if cfg.movie_night_script.trim().is_empty() {
        focus::refresh(app::post_status);
    }
    spawn_weather_fetch(&shared, surface.hwnd, cfg.weather_location.clone(), cfg.weather_location_file.clone());
    if has_router {
        spawn_router_job(
            &shared,
            surface.hwnd,
            cfg.router_widget_url.clone(),
            cfg.router_backend_script.clone(),
            None,
            true,
        );
    }

    Ok(WidgetsHandle { surface, glass })
}

fn greeting_for(cfg: &WidgetsConfig) -> String {
    if !cfg.greeting_name.trim().is_empty() {
        cfg.greeting_name.trim().to_string()
    } else {
        power::user_name()
    }
}

/// Listen for foreground switches and minimize/restore so the widgets can
/// re-check occlusion and z-order right away instead of on the next timer.
/// Out-of-context hook: the callback runs on this (UI) thread's message loop.
fn install_foreground_hook() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    unsafe {
        let _ = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(fg_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let _ = SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(fg_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
    }
}

unsafe extern "system" fn fg_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let target = WIDGET_HWND.load(Ordering::Acquire);
    if target == 0 || FG_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    if PostMessageW(HWND(target as *mut _), WM_WIDGET_FG, WPARAM(0), LPARAM(0)).is_err() {
        FG_PENDING.store(false, Ordering::Release);
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn is_shell_background(hwnd: HWND) -> bool {
    matches!(
        class_name(hwnd).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

/// A window that could visibly sit behind the widgets and so must be above them.
fn is_relevant_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() || r.right <= r.left || r.bottom <= r.top {
            return false;
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return false;
        }
    }
    !is_shell_background(hwnd)
}

/// True when the widgets already sit at the bottom in the right order:
/// surface directly above glass, and nothing that matters below the glass.
fn widgets_pinned_ok(glass_hwnd: HWND, surface_hwnd: HWND) -> bool {
    unsafe {
        let glass_visible = IsWindowVisible(glass_hwnd).as_bool();
        let lowest = if glass_visible {
            match GetWindow(surface_hwnd, GW_HWNDNEXT) {
                Ok(next) if next == glass_hwnd => glass_hwnd,
                _ => return false,
            }
        } else {
            surface_hwnd
        };
        let mut cur = lowest;
        for _ in 0..256 {
            match GetWindow(cur, GW_HWNDNEXT) {
                Ok(next) if !next.is_invalid() => {
                    if is_relevant_window(next) {
                        return false;
                    }
                    cur = next;
                }
                _ => return true,
            }
        }
        false
    }
}

/// Strictly enforce desktop-layer Z-order:
///   all app windows  >  widgets.surface  >  widgets.glass  >  wallpaper
/// Returns at once (no SetWindowPos at all) when the order is already right,
/// so calling it on clicks, display changes and focus switches never causes
/// a visible re-composite. Moves use SWP_NOREDRAW.
fn pin_widgets_to_bottom(glass_hwnd: HWND, surface_hwnd: HWND) {
    unsafe {
        if !IsWindowVisible(surface_hwnd).as_bool() || widgets_pinned_ok(glass_hwnd, surface_hwnd) {
            return;
        }
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW;
        let _ = SetWindowPos(surface_hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
        // surface.rs normally drops the owned glass right behind the surface; only
        // move the glass ourselves if that did not happen.
        if !widgets_pinned_ok(glass_hwnd, surface_hwnd) && IsWindowVisible(glass_hwnd).as_bool() {
            let _ = SetWindowPos(glass_hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
        }
    }
}

fn spawn_weather_fetch(shared: &Arc<Mutex<AsyncShared>>, notify: HWND, weather_location: String, location_file: String) {
    match shared.lock() {
        Ok(mut g) => {
            if g.weather_busy {
                return;
            }
            g.weather_busy = true;
        }
        Err(_) => return,
    }
    let shared = shared.clone();
    let target = notify.0 as isize;
    let spawned = std::thread::Builder::new().name("kaa-weather".into()).spawn({
        let shared = shared.clone();
        move || {
            let wx = telemetry::fetch_weather(&weather_location, &location_file);
            let ok = wx.is_some();
            let changed = match shared.lock() {
                Ok(mut g) => {
                    g.weather_busy = false;
                    match wx {
                        Some(wx) => {
                            let diff = g.weather.temp != wx.temp
                                || g.weather.symbol != wx.symbol
                                || g.weather.condition != wx.condition
                                || g.weather.feels != wx.feels
                                || g.weather.humidity != wx.humidity
                                || g.weather.wind != wx.wind
                                || g.weather.place != wx.place;
                            g.weather = wx;
                            diff
                        }
                        None => false,
                    }
                }
                Err(_) => false,
            };
            // wparam: bit 0 = fetch succeeded, bit 1 = shown data changed.
            let flags = (ok as usize) | ((changed as usize) << 1);
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_WIDGET_WEATHER, WPARAM(flags), LPARAM(0));
            }
        }
    });
    if spawned.is_err() {
        if let Ok(mut g) = shared.lock() {
            g.weather_busy = false;
        }
    }
}

/// One router worker: optional POST action (reply drained so it has finished),
/// then a fresh widget fetch. Periodic polls (`post == None`) never overlap.
fn spawn_router_job(
    shared: &Arc<Mutex<AsyncShared>>,
    notify: HWND,
    router_url: String,
    router_script: String,
    post: Option<String>,
    start_if_offline: bool,
) {
    if router_url.trim().is_empty() {
        return;
    }
    let is_poll = post.is_none();
    if is_poll {
        match shared.lock() {
            Ok(mut g) => {
                if g.router_busy {
                    return;
                }
                g.router_busy = true;
            }
            Err(_) => return,
        }
    }
    let target = notify.0 as isize;
    let worker_shared = shared.clone();
    let spawned = std::thread::Builder::new().name("kaa-router".into()).spawn(move || {
        if let Some(path) = post.as_deref() {
            let _ = telemetry::router_post(&router_url, path);
        }
        let fetched = telemetry::fetch_router_widget(&router_url);
        let failed = fetched.is_none();
        let changed = match worker_shared.lock() {
            Ok(mut g) => {
                if is_poll {
                    g.router_busy = false;
                }
                match fetched {
                    Some(r) => {
                        g.router_fails = 0;
                        if g.router != r {
                            g.router = r;
                            true
                        } else {
                            false
                        }
                    }
                    None => {
                        g.router_fails = g.router_fails.saturating_add(1);
                        if g.router_fails >= 2 && g.router.online {
                            g.router.online = false;
                            true
                        } else {
                            false
                        }
                    }
                }
            }
            Err(_) => false,
        };
        if changed {
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_WIDGET_ROUTER, WPARAM(0), LPARAM(0));
            }
        }
        if failed && start_if_offline {
            telemetry::ensure_router_backend(&router_script);
        }
    });
    if spawned.is_err() && is_poll {
        if let Ok(mut g) = shared.lock() {
            g.router_busy = false;
        }
    }
}

fn ms_to_next_minute() -> u32 {
    let t = unsafe { GetLocalTime() };
    let ms = t.wMilliseconds as u32;
    (60 - (t.wSecond as u32).min(59)) * 1000 - ms.min(999) + 50
}

/// The widgets live on the primary monitor; they are hidden when the foreground
/// window is maximized or fullscreen on that monitor.
fn is_desktop_occluded() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || IsIconic(fg).as_bool() || !IsWindowVisible(fg).as_bool() {
            return false;
        }
        let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONULL);
        if mon.is_invalid() || mon != primary {
            return false;
        }
        if IsZoomed(fg).as_bool() {
            return true;
        }
        // Borderless fullscreen (games, video players) covering the whole monitor.
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        if GetMonitorInfoW(primary, &mut mi).as_bool() && GetWindowRect(fg, &mut r).is_ok() {
            let m = mi.rcMonitor;
            if r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom {
                return !is_shell_background(fg);
            }
        }
        false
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

    /// Re-check whether a maximized/fullscreen window covers the widgets. On the
    /// covered -> visible transition, refresh everything at once so the user never
    /// sees stale data jump a few seconds later. Returns the new occluded state.
    fn update_occlusion(&mut self, cx: &mut Ctx) -> bool {
        let occ = is_desktop_occluded();
        if self.occluded && !occ {
            self.occluded = false;
            self.sys = telemetry::query_sys_stats(&mut self.cpu_prev);
            self.movie = telemetry::read_movie_night_state(&self.cfg.movie_night_state_file);
            self.focus_on = focus::is_on();
            let _ = self.refresh_net();
            self.poll_router(cx.hwnd(), false);
            cx.invalidate();
        }
        self.occluded = occ;
        occ
    }

    /// Sample CPU/RAM/disk/battery/uptime; true when anything shown changed.
    fn refresh_sys(&mut self) -> bool {
        let next = telemetry::query_sys_stats(&mut self.cpu_prev);
        let gb10 = |v: f32| (v * 10.0).round() as i64;
        let changed = (next.cpu_pct - self.sys.cpu_pct).abs() >= CPU_DEADBAND
            || next.ram_pct.round() as u32 != self.sys.ram_pct.round() as u32
            || gb10(next.ram_used_gb) != gb10(self.sys.ram_used_gb)
            || gb10(next.ram_total_gb) != gb10(self.sys.ram_total_gb)
            || next.disk_pct.round() as u32 != self.sys.disk_pct.round() as u32
            || next.battery != self.sys.battery
            || next.uptime_text != self.sys.uptime_text;
        if changed {
            self.sys = next;
        }
        let movie_changed = self.poll_movie();
        changed || movie_changed
    }

    /// Re-read the Movie Night state file; true when the shown state changed.
    fn poll_movie(&mut self) -> bool {
        if self.cfg.movie_night_state_file.trim().is_empty() && self.switching_since.is_none() {
            return false;
        }
        let next = telemetry::read_movie_night_state(&self.cfg.movie_night_state_file);
        let mut changed = false;
        if let Some(since) = self.switching_since {
            if next.active != self.movie.active || since.elapsed() >= MOVIE_SWITCH_TIMEOUT {
                self.switching_since = None;
                changed = true;
            }
        }
        if next != self.movie {
            self.movie = next;
            changed = true;
        }
        changed
    }

    /// Pull the cached live network status; true when the shown signature changed.
    fn refresh_net(&mut self) -> bool {
        if !self.cfg.router_widget_url.trim().is_empty() {
            return false;
        }
        let net = network::status();
        let sig = net_sig(&net);
        if sig == self.net_sig {
            return false;
        }
        let internet_back = sig.internet && !self.net_sig.internet;
        self.net = net;
        self.net_sig = sig;
        if internet_back && self.weather_failed {
            if let Some(h) = self.hwnd_hint() {
                self.fetch_weather(h);
            }
        }
        true
    }

    fn hwnd_hint(&self) -> Option<HWND> {
        let raw = WIDGET_HWND.load(Ordering::Acquire);
        (raw != 0).then(|| HWND(raw as *mut _))
    }

    fn fetch_weather(&mut self, hwnd: HWND) {
        spawn_weather_fetch(
            &self.shared,
            hwnd,
            self.cfg.weather_location.clone(),
            self.cfg.weather_location_file.clone(),
        );
    }

    fn poll_router(&mut self, hwnd: HWND, start_if_offline: bool) {
        if self.cfg.router_widget_url.trim().is_empty() {
            return;
        }
        spawn_router_job(
            &self.shared,
            hwnd,
            self.cfg.router_widget_url.clone(),
            self.cfg.router_backend_script.clone(),
            None,
            start_if_offline,
        );
    }

    fn router_action(&mut self, hwnd: HWND, path: String) {
        spawn_router_job(
            &self.shared,
            hwnd,
            self.cfg.router_widget_url.clone(),
            self.cfg.router_backend_script.clone(),
            Some(path),
            false,
        );
    }

    fn router_mac(&self, i: usize) -> Option<String> {
        self.shared.lock().ok().and_then(|g| g.router.rows.get(i).map(|r| r.mac.clone()))
    }

    fn router_port_id(&self, i: usize) -> Option<String> {
        self.shared.lock().ok().and_then(|g| g.router.ports.get(i).map(|p| p.id.clone()))
    }

    fn on_click(&mut self, cx: &mut Ctx, hit: Hit) {
        match hit {
            Hit::CalPrev => {
                if self.view_month <= 1 {
                    self.view_month = 12;
                    self.view_year -= 1;
                } else {
                    self.view_month -= 1;
                }
                cx.invalidate();
            }
            Hit::CalNext => {
                if self.view_month >= 12 {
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
                    let use_finder = crate::config::finder_use_for_shortcuts();
                    match resolve_shortcut(&sc.path, use_finder) {
                        ShortcutAction::Finder(dir) => cx.post(AppEvent::OpenFinder(dir)),
                        ShortcutAction::ToggleFinder => cx.post(AppEvent::ToggleFinder),
                        // power::open runs ShellExecuteW on its own STA-initialized thread.
                        ShortcutAction::Shell(target) => power::open(&target),
                    }
                }
            }
            Hit::MovieToggle => {
                if self.cfg.movie_night_script.trim().is_empty() {
                    let next = !self.focus_on.or_else(focus::is_on).unwrap_or(false);
                    self.focus_on = Some(next);
                    focus::set(next, app::post_status);
                    cx.invalidate();
                } else if self.switching_since.is_none() {
                    self.switching_since = Some(Instant::now());
                    cx.set_timer(TIMER_MOVIE, MOVIE_POLL_MS);
                    cx.invalidate();
                    telemetry::toggle_movie_night(&self.cfg.movie_night_script);
                }
            }
            Hit::NetOpenWifi => {
                let mon = monitor::primary();
                let s = mon.scale;
                let bar_h = crate::config::current().bar.height;
                let bar_h = if bar_h > 0.0 { bar_h } else { 28.0 };
                cx.post(AppEvent::ToggleWifiPopover {
                    x: mon.rect.right - (205.0 * s).round() as i32,
                    y: mon.rect.top + (bar_h * s).round() as i32,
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
                let base = self.cfg.router_widget_url.trim().to_string();
                if !base.is_empty() {
                    if let Some(mac) = self.router_mac(i) {
                        power::open(&format!("{}/#{mac}", base.trim_end_matches('/')));
                    }
                }
            }
            Hit::NetCap(i) => {
                if !self.cfg.router_widget_url.trim().is_empty() {
                    if let Some(mac) = self.router_mac(i) {
                        self.router_action(cx.hwnd(), format!("/api/cycle?mac={mac}"));
                    }
                }
            }
            Hit::NetPort(i) => {
                if !self.cfg.router_widget_url.trim().is_empty() {
                    if let Some(id) = self.router_port_id(i) {
                        self.router_action(cx.hwnd(), format!("/api/portcycle?port={id}"));
                    }
                }
            }
        }
    }

    /// Reload the whole widgets section after a config change.
    fn reload_config(&mut self, cx: &mut Ctx) {
        let cfg = crate::config::current().widgets;
        let use_finder = crate::config::finder_use_for_shortcuts();
        let old_sig = format!("{:?}", self.cfg);
        let new_sig = format!("{cfg:?}");
        let finder_changed = use_finder != self.use_finder;
        self.use_finder = use_finder;
        if old_sig == new_sig {
            if finder_changed {
                cx.invalidate();
            }
            return;
        }
        let old = std::mem::replace(&mut self.cfg, cfg);
        let hwnd = cx.hwnd();

        self.shortcuts = build_shortcuts(&self.cfg);
        if old.greeting_name != self.cfg.greeting_name {
            self.greeting_name = greeting_for(&self.cfg);
        }

        // Weather location
        if old.weather_location != self.cfg.weather_location || old.weather_location_file != self.cfg.weather_location_file {
            if let Ok(mut g) = self.shared.lock() {
                let mut wx = WeatherData::default();
                if let (_, Some(p)) = telemetry::resolve_location(&self.cfg.weather_location, &self.cfg.weather_location_file) {
                    wx.place = p;
                }
                g.weather = wx;
            }
            self.fetch_weather(hwnd);
        }

        // Router monitor on/off/URL
        let had_router = !old.router_widget_url.trim().is_empty();
        let has_router = !self.cfg.router_widget_url.trim().is_empty();
        if old.router_widget_url != self.cfg.router_widget_url {
            if let Ok(mut g) = self.shared.lock() {
                g.router = RouterData::default();
                g.router_fails = 0;
            }
            if has_router {
                cx.set_timer(TIMER_NET, NET_INTERVAL_MS);
                self.poll_router(hwnd, true);
            } else if had_router {
                cx.kill_timer(TIMER_NET);
            }
            self.net = network::status();
            self.net_sig = net_sig(&self.net);
        }

        // Focus / Movie Night source
        if old.movie_night_state_file != self.cfg.movie_night_state_file
            || old.movie_night_script != self.cfg.movie_night_script
        {
            self.switching_since = None;
            self.movie = telemetry::read_movie_night_state(&self.cfg.movie_night_state_file);
            if self.cfg.movie_night_script.trim().is_empty() {
                focus::refresh(app::post_status);
            }
        }

        if self.cfg.enabled != old.enabled {
            if self.cfg.enabled {
                self.glass.show();
                cx.show(false);
                pin_widgets_to_bottom(self.glass.hwnd, hwnd);
            } else {
                self.glass.hide();
                cx.hide();
            }
        }
        if self.cfg.enabled {
            cx.invalidate();
        }
    }
}

/// True when every point is under some visible window stacked above `me`
/// (kaa's own mostly transparent overlays are ignored).
fn points_covered_above(me: HWND, pts: &[POINT]) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, GW_HWNDPREV};
    let my_pid = unsafe { windows::Win32::System::Threading::GetCurrentProcessId() };
    let mut covered = vec![false; pts.len()];
    let mut cur = me;
    for _ in 0..512 {
        let Ok(prev) = (unsafe { GetWindow(cur, GW_HWNDPREV) }) else { break };
        if prev.0.is_null() {
            break;
        }
        cur = prev;
        unsafe {
            if !IsWindowVisible(prev).as_bool() || IsIconic(prev).as_bool() {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(prev, Some(&mut pid));
            if pid == my_pid {
                continue;
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(prev, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
            if cloaked != 0 {
                continue;
            }
            let mut r = RECT::default();
            if GetWindowRect(prev, &mut r).is_err() {
                continue;
            }
            for (i, p) in pts.iter().enumerate() {
                if p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom {
                    covered[i] = true;
                }
            }
        }
        if covered.iter().all(|c| *c) {
            return true;
        }
    }
    false
}

/// Windows Settings > Accessibility > Visual effects > "Animation effects".
fn animations_enabled() -> bool {
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut on = BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut BOOL as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || on.as_bool()
}

impl DesktopWidgetsView {
    fn paint_cached(&mut self, p: &mut Painter) {
        if !self.wx_motion {
            self.wx_cache = None;
            self.paint_scene(p, Layer::Full);
            return;
        }
        let key = ((p.width * p.scale) as u32, (p.height * p.scale) as u32, crate::gfx::generation());
        if self.wx_cache_dirty || self.wx_cache.as_ref().map(|c| c.key != key).unwrap_or(true) {
            let layers = match self.wx_cache.take() {
                Some(c) if c.key == key => Some((c.base, c.top)),
                _ => crate::gfx::create_layer(p).ok().zip(crate::gfx::create_layer(p).ok()),
            };
            let Some((base, top)) = layers else {
                self.paint_scene(p, Layer::Full);
                return;
            };
            p.draw_into(&base, |p| self.paint_scene(p, Layer::Base));
            p.draw_into(&top, |p| self.paint_scene(p, Layer::Top));
            self.wx_cache = Some(WxCache { base, top, key });
            self.wx_cache_dirty = false;
        }
        let Some(cache) = self.wx_cache.as_ref() else { return };
        let l = WidgetLayout::compute(p.width, p.height);
        let t = weather_fx::now_t();
        let w_ic_r = Rect::new(l.weather.right() - 56.0, l.weather.y + 14.0, 38.0, 38.0);
        p.draw_layer(&cache.base);
        if p.push_rrect_clip(l.weather, CARD_R) {
            weather_fx::paint_background(p, l.weather, CARD_R, self.wx_sky, self.wx_night, t, (w_ic_r.cx(), w_ic_r.cy()));
            p.pop_rrect_clip();
        }
        p.draw_layer(&cache.top);
        weather_fx::paint_icon(p, w_ic_r.cx(), w_ic_r.cy(), self.wx_sky, self.wx_night, t);
    }
}

impl DesktopWidgetsView {
    fn paint_scene(&mut self, p: &mut Painter, layer: Layer) {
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
            let sky = weather_fx::classify(&wx.symbol, &wx.condition);
            self.wx_sky = sky;
            self.wx_night = night;
            let wx_t = 2.0;
            let w_ic_r = Rect::new(l.weather.right() - 56.0, l.weather.y + 14.0, 38.0, 38.0);
            if layer != Layer::Top {
                p.fill_rrect_grad(
                    l.weather,
                    CARD_R,
                    (l.weather.x, l.weather.y),
                    (l.weather.x, l.weather.bottom()),
                    &[(0.0, sky_top), (1.0, sky_bot)],
                );
            }
            if layer == Layer::Full && p.push_rrect_clip(l.weather, CARD_R) {
                weather_fx::paint_background(p, l.weather, CARD_R, sky, night, wx_t, (w_ic_r.cx(), w_ic_r.cy()));
                p.pop_rrect_clip();
            }
        }
        if layer != Layer::Base {
            let night = now.wHour >= 19 || now.wHour < 6;
            let sky = self.wx_sky;
            let wx_t = 2.0;
            let w_ic_r = Rect::new(l.weather.right() - 56.0, l.weather.y + 14.0, 38.0, 38.0);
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
            if layer == Layer::Full {
                weather_fx::paint_icon(p, w_ic_r.cx(), w_ic_r.cy(), sky, night, wx_t);
            }
            // wttr.in says "Sunny" after dark; Apple Weather says "Clear".
            let condition = if night && wx.condition.trim().eq_ignore_ascii_case("sunny") { "Clear" } else { wx.condition.as_str() };
            let cond_r = Rect::new(l.weather.x + 150.0, l.weather.y + 52.0, l.weather.w - 168.0, 18.0);
            p.push_clip(cond_r);
            p.text_shadow(condition, cond_r, Font::display_medium(12.5), Color::WHITE.alpha(0.95), Align::Right);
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

        if layer == Layer::Top {
            return;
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
                let pct_txt = if i == 3 && self.sys.battery.is_none() {
                    "AC".to_string()
                } else {
                    format!("{}%", pct.round() as u32)
                };
                p.text(
                    &pct_txt,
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
            let active = if custom_movie { self.movie.active } else { self.focus_on.unwrap_or(false) };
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
                if self.switching_since.is_some() { "Movie Night · Switching…" } else { "Movie Night" }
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
            let status_line = self.movie.status_line.trim();
            let sub_txt = if custom_movie && !status_line.is_empty() {
                status_line
            } else if custom_movie {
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
            if !dark {
                // Soft drop shadow so the white knob reads on a light track.
                p.fill_circle(knob_x, tr.cy() + 1.0, 12.9, Color::hexa(0x000000, 0.10));
                p.fill_circle(knob_x, tr.cy() + 0.5, 12.4, Color::hexa(0x000000, 0.08));
            }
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
                    p.fill_circle(sp.x + 11.0, sp.cy(), 3.5, router.dot_colors[0]);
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
                let net = &self.net;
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
                if self.use_finder { "Finder" } else { "Explorer" },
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

}

impl View for DesktopWidgetsView {
    fn paint(&mut self, p: &mut Painter) {
        self.paint_cached(p);
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        // Anything but an animation frame may change what the cached layers show.
        if !matches!(ev, Event::Timer(TIMER_WX_ANIM)) {
            self.wx_cache_dirty = true;
        }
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
                self.pressed = None;
                if self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, .. } => {
                let (w, h) = cx.size();
                self.pressed = self.hit_test(w, h, *x, *y);
                // Keep widgets pinned behind all normal app windows even when clicked
                // (no-op when the order is already right).
                pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, h) = cx.size();
                let pressed = self.pressed.take();
                let Some(hit) = self.hit_test(w, h, *x, *y) else { return };
                if pressed != Some(hit) {
                    return;
                }
                self.on_click(cx, hit);
            }
            Event::MouseUp { x, y, button: Button::Right } => {
                let (w, h) = cx.size();
                let pressed = self.pressed.take();
                let base = self.cfg.router_widget_url.trim().to_string();
                if base.is_empty() {
                    return;
                }
                let Some(hit) = self.hit_test(w, h, *x, *y) else { return };
                if pressed != Some(hit) {
                    return;
                }
                match hit {
                    Hit::NetCap(i) => {
                        if let Some(mac) = self.router_mac(i) {
                            self.router_action(cx.hwnd(), format!("/api/cap?mac={mac}&level=none"));
                        }
                    }
                    Hit::NetPort(i) => {
                        if let Some(id) = self.router_port_id(i) {
                            self.router_action(cx.hwnd(), format!("/api/portcap?port={id}&level=none"));
                        }
                    }
                    _ => {}
                }
            }
            Event::Timer(TIMER_SYS) => {
                self.wx_motion = animations_enabled();
                if self.update_occlusion(cx) {
                    return;
                }
                if self.refresh_sys() {
                    cx.invalidate();
                }
                if self.cfg.router_widget_url.trim().is_empty() && self.refresh_net() {
                    cx.invalidate();
                }
            }
            Event::Timer(TIMER_MOVIE) => {
                if self.poll_movie() {
                    cx.invalidate();
                }
                if self.switching_since.is_none() {
                    cx.kill_timer(TIMER_MOVIE);
                }
            }
            Event::Timer(TIMER_NET) => {
                if !self.occluded {
                    self.poll_router(cx.hwnd(), false);
                }
            }
            Event::Timer(TIMER_WX_ANIM) => {
                if !self.wx_motion || self.occluded || !cx.is_visible() {
                    return;
                }
                // Twice a second, see whether other windows hide the whole card.
                self.wx_frames = self.wx_frames.wrapping_add(1);
                if self.wx_frames % 15 == 1 {
                    let (w, h) = cx.size();
                    let card = WidgetLayout::compute(w, h).weather;
                    let s = cx.scale();
                    let (ox, oy) = cx.screen_origin();
                    let pts: Vec<POINT> = [(0.5, 0.5), (0.08, 0.12), (0.92, 0.12), (0.08, 0.88), (0.92, 0.88), (0.85, 0.2)]
                        .iter()
                        .map(|&(fx, fy)| POINT {
                            x: ox + ((card.x + card.w * fx) * s) as i32,
                            y: oy + ((card.y + card.h * fy) * s) as i32,
                        })
                        .collect();
                    self.wx_hidden = points_covered_above(cx.hwnd(), &pts);
                }
                if !self.wx_hidden {
                    cx.invalidate();
                }
            }
            Event::Timer(TIMER_WEATHER) => {
                self.fetch_weather(cx.hwnd());
            }
            Event::Timer(TIMER_WEATHER_RETRY) => {
                cx.kill_timer(TIMER_WEATHER_RETRY);
                self.fetch_weather(cx.hwnd());
            }
            Event::Timer(TIMER_CLOCK) => {
                cx.set_timer(TIMER_CLOCK, ms_to_next_minute());
                let now = unsafe { GetLocalTime() };
                let today = (now.wYear as i32, now.wMonth as u32);
                if today != self.today_ym {
                    // Month rolled over: follow it if the calendar was showing "this month".
                    if (self.view_year, self.view_month) == self.today_ym {
                        self.view_year = today.0;
                        self.view_month = today.1;
                    }
                    self.today_ym = today;
                }
                // The clock keeps ticking while covered so it is never stale when uncovered;
                // a once-a-minute repaint is negligible.
                if self.cfg.enabled {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::StatusChanged) => {
                // No z-order work here: StatusChanged fires on focus switches and
                // network/battery changes, and re-pinning caused visible blinking.
                let occluded = self.update_occlusion(cx);
                let mut changed = false;
                let bat = crate::sys::battery::battery();
                if bat != self.sys.battery {
                    self.sys.battery = bat;
                    changed = true;
                }
                if self.poll_movie() {
                    changed = true;
                }
                let focus_on = focus::is_on();
                if focus_on != self.focus_on {
                    self.focus_on = focus_on;
                    changed = true;
                }
                if self.refresh_net() {
                    changed = true;
                }
                let use_finder = crate::config::finder_use_for_shortcuts();
                if use_finder != self.use_finder {
                    self.use_finder = use_finder;
                    changed = true;
                }
                if changed && !occluded {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::Resumed) => {
                pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
                cx.set_timer(TIMER_CLOCK, ms_to_next_minute());
                if self.cfg.movie_night_script.trim().is_empty() {
                    focus::refresh(app::post_status);
                }
                self.occluded = is_desktop_occluded();
                self.sys = telemetry::query_sys_stats(&mut self.cpu_prev);
                self.movie = telemetry::read_movie_night_state(&self.cfg.movie_night_state_file);
                let _ = self.refresh_net();
                self.fetch_weather(cx.hwnd());
                self.poll_router(cx.hwnd(), false);
                cx.invalidate();
            }
            Event::App(AppEvent::ConfigChanged) => self.reload_config(cx),
            Event::App(AppEvent::ThemeChanged) => {
                if self.cfg.enabled {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                let geom = widget_geom();
                if geom != self.geom {
                    self.geom = geom;
                    let (x, y, w_px, h_px, s_bits) = geom;
                    let s = f32::from_bits(s_bits);
                    let layout = WidgetLayout::compute(WIDGET_WIN_W, WIDGET_WIN_H);
                    let cards_px = layout.glass_cards_px(s);
                    self.glass.update_desktop_cards(GlassStyle::PANEL, x, y, w_px, h_px, &cards_px);
                    cx.set_bounds_px(x, y, w_px, h_px);
                    cx.invalidate();
                }
                pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
            }
            Event::Raw { msg, wparam, lparam } => {
                let m = *msg;
                if m == WM_WINDOWPOSCHANGING && *lparam != 0 {
                    unsafe {
                        let wp = &mut *(*lparam as *mut WINDOWPOS);
                        // Whenever Windows attempts to change our Z-order (e.g. show, activate, click),
                        // keep us at the bottom behind every application window. If we are already
                        // there, drop the z-order change entirely so nothing re-composites.
                        if wp.flags.0 & SWP_NOZORDER.0 == 0 {
                            if wp.hwndInsertAfter != HWND_BOTTOM && widgets_pinned_ok(self.glass.hwnd, cx.hwnd()) {
                                wp.flags = wp.flags | SWP_NOZORDER;
                            } else {
                                wp.hwndInsertAfter = HWND_BOTTOM;
                            }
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
                } else if m == WM_WIDGET_WEATHER {
                    let ok = *wparam & 1 != 0;
                    let changed = *wparam & 2 != 0;
                    self.weather_failed = !ok;
                    if ok {
                        cx.kill_timer(TIMER_WEATHER_RETRY);
                    } else {
                        cx.set_timer(TIMER_WEATHER_RETRY, WEATHER_RETRY_MS);
                    }
                    if changed {
                        cx.invalidate();
                    }
                } else if m == WM_WIDGET_ROUTER {
                    cx.invalidate();
                } else if m == WM_WIDGET_FG {
                    FG_PENDING.store(false, Ordering::Release);
                    if self.cfg.enabled {
                        pin_widgets_to_bottom(self.glass.hwnd, cx.hwnd());
                        let _ = self.update_occlusion(cx);
                    }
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
