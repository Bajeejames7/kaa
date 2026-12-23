//! Native macOS Tahoe 26 Crystal Liquid Glass **System Settings** window.
//!
//! Two-pane Apple System Settings with:
//! - Authentic macOS sidebar: Search box, User Profile card, and 9 colourful squircle sections
//! - Real WIC-decoded wallpaper thumbnails (loaded lazily on Wallpaper tab, freed on close = 0 KB idle RAM!)
//! - Live `kaa` RAM monitor + one-click Memory Trim + macOS Storage bar
//! - Instant live hot-reload to `%APPDATA%\kaa\config.toml` + Windows 11 system APIs:
//!   * Appearance (Auto / Light / Dark visual preview cards, 8 Apple Accent Colours, Clear / Tinted / Opaque)
//!   * Desktop & Dock (Dock Size, Magnification, Auto-Hide, Taskbar, Widgets, Traffic Lights, kaa Finder options)
//!   * Menu Bar & Island (Dynamic Island pill, Clear/Frosted bar, Blur, 24h, Seconds, Battery %)
//!   * Displays (Live Brightness slider, Night Shift toggle, Display info & Cast)
//!   * Sound (Live Volume slider, Mute, Output Device picker)
//!   * Network & Bluetooth (Wi-Fi, Bluetooth, Airplane Mode, Hotspot links)
//!   * Focus & Alerts (Do Not Disturb, Liquid Glass Banners)
//!   * Wallpaper (Live clickable thumbnail gallery of `%APPDATA%\kaa\wallpapers`)
//!   * General (Storage bar, live RAM + Trim Now, Launch at Login, Energy Saver, About PC, Trackpad/Keyboard/Update links)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::core::{HSTRING, Result};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_CHAR, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::{self, AppEvent};
use crate::config::{self, AccentColor, AutoHideMode, Config, GlassAppearance, ThemeMode};
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::appearance::{self, WallpaperEntry};
use crate::sys::audio::{self, AudioDevice};
use crate::sys::battery::{self, Battery};
use crate::sys::brightness;
use crate::sys::focus;
use crate::sys::network::{self, NetKind, Network};
use crate::sys::power;
use crate::sys::radios::{self, RadioKind};
use crate::theme;

use super::control_center::{draw_apple_pill_slider, read_energy_saver, toggle_dark_light_mode, toggle_energy_saver};

pub const POPUP_NAME: &str = "settings";

const WIN_W: f32 = 764.0;
const WIN_H: f32 = 584.0;
const WIN_R: f32 = 26.0;
const SIDEBAR_W: f32 = 212.0;
const WM_SETTINGS_THUMBS: u32 = WM_APP + 0x520;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Section {
    Appearance = 0,
    Dock = 1,
    MenuBar = 2,
    Displays = 3,
    Sound = 4,
    Network = 5,
    Focus = 6,
    Wallpaper = 7,
    General = 8,
}

impl Section {
    const ALL: [Section; 9] = [
        Section::Appearance,
        Section::Dock,
        Section::MenuBar,
        Section::Displays,
        Section::Sound,
        Section::Network,
        Section::Focus,
        Section::Wallpaper,
        Section::General,
    ];

    fn from_u8(v: u8) -> Section {
        Self::ALL.get(v as usize).copied().unwrap_or(Section::Appearance)
    }

    fn label(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Dock => "Desktop & Dock",
            Section::MenuBar => "Menu Bar & Island",
            Section::Displays => "Displays",
            Section::Sound => "Sound",
            Section::Network => "Network & Bluetooth",
            Section::Focus => "Focus & Alerts",
            Section::Wallpaper => "Wallpaper",
            Section::General => "General",
        }
    }

    fn keywords(self) -> &'static str {
        match self {
            Section::Appearance => "appearance dark light mode theme accent color colour liquid glass clear tinted opaque transparency",
            Section::Dock => "desktop dock size magnification autohide taskbar widgets traffic lights finder hidden files explorer",
            Section::MenuBar => "menu bar dynamic island music pill clear blur clock 24h seconds battery percentage",
            Section::Displays => "display screen brightness night shift light resolution scale cast monitor",
            Section::Sound => "sound audio volume mute speakers headphones output device",
            Section::Network => "network wifi wi-fi bluetooth airplane hotspot internet",
            Section::Focus => "focus do not disturb dnd notifications banners alerts",
            Section::Wallpaper => "wallpaper background picture photo desktop",
            Section::General => "general storage disk ram memory trim startup login battery energy about help config trackpad keyboard mouse update",
        }
    }

    fn icon(self) -> char {
        match self {
            Section::Appearance => '\u{E790}',
            Section::Dock => '\u{E737}',
            Section::MenuBar => '\u{E700}',
            Section::Displays => '\u{E7F4}',
            Section::Sound => '\u{E767}',
            Section::Network => '\u{E701}',
            Section::Focus => '\u{E708}',
            Section::Wallpaper => '\u{EB9F}',
            Section::General => '\u{E713}',
        }
    }

    fn badge_color(self) -> u32 {
        match self {
            Section::Appearance => 0x1490FF,
            Section::Dock => 0x5E5CE6,
            Section::MenuBar => 0x32ADE6,
            Section::Displays => 0x0A84FF,
            Section::Sound => 0xFF375F,
            Section::Network => 0x30D158,
            Section::Focus => 0xBF5AF2,
            Section::Wallpaper => 0xFF9F0A,
            Section::General => 0x8E8E93,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragSlider {
    DockSize,
    DockMag,
    Brightness,
    Volume,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Hit {
    CloseDot,
    SearchBox,
    Nav(Section),
    // Appearance
    ThemeCard(ThemeMode),
    AccentDot(AccentColor),
    GlassStyleSeg(GlassAppearance),
    // Dock & Finder
    DockSizeSlider,
    DockMagSlider,
    AutoHideSeg(AutoHideMode),
    ToggleHideTaskbar,
    ToggleWidgets,
    ToggleBarLights,
    ToggleWindowLights,
    ToggleKaaFinder,
    ToggleFinderHidden,
    // Menu Bar
    ToggleIsland,
    ToggleBarClear,
    ToggleBarBlur,
    ToggleClock24,
    ToggleSeconds,
    ToggleBattPct,
    // Displays
    BrightnessSlider,
    ToggleNightShift,
    OpenWinDisplay,
    OpenWinCast,
    // Sound
    VolumeSlider,
    ToggleMute,
    AudioDev(usize),
    OpenWinSound,
    // Network
    ToggleWifi,
    ToggleBluetooth,
    ToggleAirplane,
    OpenHotspotSettings,
    OpenBluetoothSettings,
    // Focus
    ToggleDnd,
    ToggleBanners,
    OpenNotifCenter,
    OpenWinNotif,
    // Wallpaper
    WallpaperCard(usize),
    OpenWallpapersDir,
    OpenWinPersonalize,
    // General
    ToggleLaunchLogin,
    ToggleEnergySaver,
    TrimMemoryNow,
    OpenAboutPc,
    OpenFinderBtn,
    OpenWinTrackpad,
    OpenWinUpdate,
    OpenConfigToml,
    OpenWinSettings,
}

struct SettingsView {
    glass: Glass,
    open_spring: Spring,
    section: Section,
    hover: Option<Hit>,
    dragging: Option<DragSlider>,

    search: String,
    search_focused: bool,
    user_name: String,
    host_name: String,

    cfg: Config,
    win_dark: bool,
    night_shift: bool,
    brightness: Option<f32>,
    brightness_unsupported: bool,
    volume: Option<f32>,
    muted: bool,
    audio_devices: Vec<AudioDevice>,
    wifi_on: Option<bool>,
    bt_on: Option<bool>,
    airplane: Option<bool>,
    net: Network,
    dnd: Option<bool>,
    energy_saver: bool,
    battery: Option<Battery>,
    launch_login: bool,
    disk_used_gb: f32,
    disk_total_gb: f32,
    ram_ws_mb: f32,
    ram_priv_mb: f32,

    wallpapers: Vec<WallpaperEntry>,
    active_wallpaper: Option<PathBuf>,
    /// Tiny 144×84 wallpaper thumbnails loaded lazily on Wallpaper tab and freed on close!
    wp_thumbs_raw: Arc<Mutex<HashMap<usize, (u32, u32, Vec<u8>)>>>,
    wp_thumbs_bmp: HashMap<usize, ID2D1Bitmap1>,
    wp_thumbs_loaded: bool,
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (WIN_W * s).round() as i32;
    let h_px = (WIN_H * s).round() as i32;
    let x = mon.rect.left + (mon.width() - w_px) / 2;
    let y = mon.rect.top + (mon.height() - h_px) / 2;

    let glass = Glass::create_liquid(GlassStyle::PANEL, WIN_R * s, x, y, w_px, h_px)?;
    let view = SettingsView {
        glass,
        open_spring: Spring::bouncy(0.0),
        section: Section::Appearance,
        hover: None,
        dragging: None,
        search: String::new(),
        search_focused: false,
        user_name: power::user_name(),
        host_name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
        cfg: config::current(),
        win_dark: appearance::is_windows_dark(),
        night_shift: appearance::is_night_shift_on(),
        brightness: brightness::brightness(),
        brightness_unsupported: brightness::unsupported(),
        volume: audio::volume(),
        muted: audio::muted(),
        audio_devices: Vec::new(),
        wifi_on: radios::is_on(RadioKind::Wifi),
        bt_on: radios::is_on(RadioKind::Bluetooth),
        airplane: radios::airplane(),
        net: network::status(),
        dnd: focus::is_on(),
        energy_saver: read_energy_saver(),
        battery: battery::battery(),
        launch_login: appearance::is_launch_at_login(),
        disk_used_gb: 0.0,
        disk_total_gb: 0.0,
        ram_ws_mb: 0.0,
        ram_priv_mb: 0.0,
        wallpapers: Vec::new(),
        active_wallpaper: None,
        wp_thumbs_raw: Arc::new(Mutex::new(HashMap::new())),
        wp_thumbs_bmp: HashMap::new(),
        wp_thumbs_loaded: false,
    };

    Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )
}

fn query_disk_usage_gb() -> (f32, f32) {
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(windows::core::w!("C:\\"), Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() }
        && total > 0
    {
        let gb = (1024.0 * 1024.0 * 1024.0) as f64;
        let tot = (total as f64 / gb) as f32;
        let used = ((total.saturating_sub(free)) as f64 / gb) as f32;
        (used, tot)
    } else {
        (0.0, 0.0)
    }
}

/// Decode a tiny 144×84 premultiplied BGRA wallpaper preview using Windows WIC (~48 KB each!).
fn decode_wallpaper_thumb(path: &Path, tw: u32, th: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let wide = HSTRING::from(path.as_os_str());
        let decoder = factory
            .CreateDecoderFromFilename(&wide, None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let stride = tw * 4;
        let mut buf = vec![0u8; (stride * th) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut buf).ok()?;
        Some((tw, th, buf))
    }
}

impl SettingsView {
    fn filtered_sections(&self) -> Vec<Section> {
        let q = self.search.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Section::ALL.to_vec();
        }
        Section::ALL
            .iter()
            .copied()
            .filter(|s| s.label().to_ascii_lowercase().contains(&q) || s.keywords().contains(&q))
            .collect()
    }

    fn ensure_wallpaper_thumbs(&mut self, hwnd: HWND) {
        if self.wp_thumbs_loaded || self.wallpapers.is_empty() {
            return;
        }
        self.wp_thumbs_loaded = true;
        let paths: Vec<(usize, PathBuf)> = self
            .wallpapers
            .iter()
            .take(9)
            .enumerate()
            .map(|(i, wp)| (i, wp.path.clone()))
            .collect();
        let slot = self.wp_thumbs_raw.clone();
        let target = hwnd.0 as isize;
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            for (i, p) in paths {
                if let Some(raw) = decode_wallpaper_thumb(&p, 144, 84) {
                    if let Ok(mut g) = slot.lock() {
                        g.insert(i, raw);
                    }
                }
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_SETTINGS_THUMBS, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn refresh_live(&mut self, hwnd: HWND) {
        self.cfg = config::current();
        self.win_dark = appearance::is_windows_dark();
        self.night_shift = appearance::is_night_shift_on();
        self.brightness = brightness::brightness();
        self.brightness_unsupported = brightness::unsupported();
        audio::refresh();
        self.volume = audio::volume();
        self.muted = audio::muted();
        self.audio_devices = audio::devices();
        self.wifi_on = radios::is_on(RadioKind::Wifi);
        self.bt_on = radios::is_on(RadioKind::Bluetooth);
        self.airplane = radios::airplane();
        self.net = network::status();
        self.dnd = focus::is_on();
        self.energy_saver = read_energy_saver();
        self.battery = battery::battery();
        self.launch_login = appearance::is_launch_at_login();
        let (used, tot) = query_disk_usage_gb();
        self.disk_used_gb = used;
        self.disk_total_gb = tot;
        let (ws, priv_mb) = gfx::process_memory_mb();
        self.ram_ws_mb = ws;
        self.ram_priv_mb = priv_mb;

        if self.section == Section::Wallpaper {
            if self.wallpapers.is_empty() {
                self.wallpapers = appearance::list_wallpapers();
            }
            self.active_wallpaper = appearance::current_wallpaper();
            self.ensure_wallpaper_thumbs(hwnd);
        }
    }

    fn open(&mut self, cx: &mut Ctx, section: Option<Section>) {
        if let Some(sec) = section {
            self.section = sec;
        }
        self.hover = None;
        self.dragging = None;
        self.search.clear();
        self.search_focused = false;
        self.refresh_live(cx.hwnd());

        let mon = monitor::primary();
        let s = mon.scale;
        let w_px = (WIN_W * s).round() as i32;
        let h_px = (WIN_H * s).round() as i32;
        let x = mon.rect.left + (mon.width() - w_px) / 2;
        let y = mon.rect.top + (mon.height() - h_px) / 2;

        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
        self.glass.set_opacity(1.0);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.dragging = None;
        self.search_focused = false;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
        // Release decoded wallpaper thumbnails immediately on close (0 KB idle RAM!).
        self.wp_thumbs_bmp.clear();
        if let Ok(mut g) = self.wp_thumbs_raw.lock() {
            g.clear();
        }
        self.wp_thumbs_loaded = false;
    }

    fn close_dot_rect(&self) -> Rect {
        Rect::new(14.0, 14.0, 16.0, 16.0)
    }

    fn search_box_rect(&self) -> Rect {
        Rect::new(12.0, 46.0, SIDEBAR_W - 24.0, 26.0)
    }

    fn profile_card_rect(&self) -> Rect {
        Rect::new(12.0, 82.0, SIDEBAR_W - 24.0, 48.0)
    }

    fn sidebar_item_rect(&self, idx: usize) -> Rect {
        Rect::new(12.0, 140.0 + idx as f32 * 38.0, SIDEBAR_W - 24.0, 34.0)
    }

    fn content_area(&self) -> Rect {
        Rect::new(SIDEBAR_W + 22.0, 56.0, WIN_W - SIDEBAR_W - 44.0, WIN_H - 74.0)
    }

    fn hits(&self) -> Vec<(Hit, Rect)> {
        let mut out = Vec::new();
        out.push((Hit::CloseDot, self.close_dot_rect()));
        out.push((Hit::SearchBox, self.search_box_rect()));
        for (i, sec) in self.filtered_sections().into_iter().enumerate() {
            out.push((Hit::Nav(sec), self.sidebar_item_rect(i)));
        }

        let area = self.content_area();
        let x = area.x;
        let w = area.w;
        let mut y = area.y;

        match self.section {
            Section::Appearance => {
                let card_y = y + 26.0;
                let gap = 14.0;
                let cw = (w - gap * 2.0) / 3.0;
                for (i, m) in [ThemeMode::Auto, ThemeMode::Light, ThemeMode::Dark].iter().enumerate() {
                    out.push((Hit::ThemeCard(*m), Rect::new(x + i as f32 * (cw + gap), card_y, cw, 112.0)));
                }
                y = card_y + 128.0;

                let dot_y = y + 36.0;
                let step = 38.0;
                for (i, acc) in AccentColor::ALL.iter().enumerate() {
                    out.push((Hit::AccentDot(*acc), Rect::new(x + 14.0 + i as f32 * step, dot_y, 28.0, 28.0)));
                }
                y += 88.0;

                let seg_y = y + 36.0;
                let seg_w = (w - 28.0 - 16.0) / 3.0;
                for (i, g) in [GlassAppearance::Clear, GlassAppearance::Tinted, GlassAppearance::Opaque].iter().enumerate() {
                    out.push((
                        Hit::GlassStyleSeg(*g),
                        Rect::new(x + 14.0 + i as f32 * (seg_w + 8.0), seg_y, seg_w, 34.0),
                    ));
                }
            }
            Section::Dock => {
                out.push((Hit::DockSizeSlider, Rect::new(x + 14.0, y + 32.0, w - 28.0, 24.0)));
                out.push((Hit::DockMagSlider, Rect::new(x + 14.0, y + 86.0, w - 28.0, 24.0)));
                y += 126.0;

                let seg_w = (w - 28.0 - 16.0) / 3.0;
                for (i, m) in [AutoHideMode::Intelligent, AutoHideMode::Always, AutoHideMode::Never].iter().enumerate() {
                    out.push((
                        Hit::AutoHideSeg(*m),
                        Rect::new(x + 14.0 + i as f32 * (seg_w + 8.0), y + 32.0, seg_w, 28.0),
                    ));
                }
                y += 78.0;

                for (i, h) in [
                    Hit::ToggleHideTaskbar,
                    Hit::ToggleWidgets,
                    Hit::ToggleBarLights,
                    Hit::ToggleWindowLights,
                    Hit::ToggleKaaFinder,
                    Hit::ToggleFinderHidden,
                ]
                .into_iter()
                .enumerate()
                {
                    out.push((h, Rect::new(x, y + i as f32 * 44.0, w, 44.0)));
                }
            }
            Section::MenuBar => {
                for (i, h) in [
                    Hit::ToggleIsland,
                    Hit::ToggleBarClear,
                    Hit::ToggleBarBlur,
                    Hit::ToggleClock24,
                    Hit::ToggleSeconds,
                    Hit::ToggleBattPct,
                ]
                .into_iter()
                .enumerate()
                {
                    out.push((h, Rect::new(x, y + i as f32 * 48.0, w, 48.0)));
                }
            }
            Section::Displays => {
                if !self.brightness_unsupported {
                    out.push((Hit::BrightnessSlider, Rect::new(x + 14.0, y + 38.0, w - 28.0, 24.0)));
                }
                y += 86.0;
                out.push((Hit::ToggleNightShift, Rect::new(x, y, w, 54.0)));
                y += 174.0;
                let bw = (w - 12.0) / 2.0;
                out.push((Hit::OpenWinDisplay, Rect::new(x, y, bw, 36.0)));
                out.push((Hit::OpenWinCast, Rect::new(x + bw + 12.0, y, bw, 36.0)));
            }
            Section::Sound => {
                out.push((Hit::VolumeSlider, Rect::new(x + 14.0, y + 38.0, w - 28.0, 24.0)));
                y += 86.0;
                out.push((Hit::ToggleMute, Rect::new(x, y, w, 48.0)));
                y += 62.0;
                let dev_y = y + 32.0;
                for i in 0..self.audio_devices.len().min(6) {
                    out.push((Hit::AudioDev(i), Rect::new(x + 8.0, dev_y + i as f32 * 34.0, w - 16.0, 30.0)));
                }
                out.push((Hit::OpenWinSound, Rect::new(x, area.bottom() - 38.0, 210.0, 34.0)));
            }
            Section::Network => {
                out.push((Hit::ToggleWifi, Rect::new(x, y, w, 52.0)));
                out.push((Hit::ToggleBluetooth, Rect::new(x, y + 52.0, w, 52.0)));
                out.push((Hit::ToggleAirplane, Rect::new(x, y + 104.0, w, 52.0)));
                let btn_y = y + 174.0;
                let bw = (w - 12.0) / 2.0;
                out.push((Hit::OpenHotspotSettings, Rect::new(x, btn_y, bw, 36.0)));
                out.push((Hit::OpenBluetoothSettings, Rect::new(x + bw + 12.0, btn_y, bw, 36.0)));
            }
            Section::Focus => {
                out.push((Hit::ToggleDnd, Rect::new(x, y, w, 54.0)));
                out.push((Hit::ToggleBanners, Rect::new(x, y + 54.0, w, 54.0)));
                let btn_y = y + 128.0;
                let bw = (w - 12.0) / 2.0;
                out.push((Hit::OpenNotifCenter, Rect::new(x, btn_y, bw, 36.0)));
                out.push((Hit::OpenWinNotif, Rect::new(x + bw + 12.0, btn_y, bw, 36.0)));
            }
            Section::Wallpaper => {
                let cols = 3;
                let gap = 12.0;
                let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                let ch = 92.0;
                for i in 0..self.wallpapers.len().min(9) {
                    let col = (i % cols) as f32;
                    let row = (i / cols) as f32;
                    out.push((
                        Hit::WallpaperCard(i),
                        Rect::new(x + col * (cw + gap), y + row * (ch + gap), cw, ch),
                    ));
                }
                let btn_y = area.bottom() - 38.0;
                let bw = (w - 12.0) / 2.0;
                out.push((Hit::OpenWallpapersDir, Rect::new(x, btn_y, bw, 34.0)));
                out.push((Hit::OpenWinPersonalize, Rect::new(x + bw + 12.0, btn_y, bw, 34.0)));
            }
            Section::General => {
                // Storage card (74) + RAM card (68) + Toggles (100) + Action buttons (3 rows)
                let ram_y = y + 84.0;
                out.push((Hit::TrimMemoryNow, Rect::new(x + w - 124.0, ram_y + 17.0, 110.0, 30.0)));
                let tog_y = ram_y + 76.0;
                out.push((Hit::ToggleLaunchLogin, Rect::new(x, tog_y, w, 50.0)));
                out.push((Hit::ToggleEnergySaver, Rect::new(x, tog_y + 50.0, w, 50.0)));
                let btn_y = tog_y + 114.0;
                let bw = (w - 12.0) / 2.0;
                out.push((Hit::OpenAboutPc, Rect::new(x, btn_y, bw, 34.0)));
                out.push((Hit::OpenFinderBtn, Rect::new(x + bw + 12.0, btn_y, bw, 34.0)));
                out.push((Hit::OpenWinTrackpad, Rect::new(x, btn_y + 42.0, bw, 34.0)));
                out.push((Hit::OpenWinUpdate, Rect::new(x + bw + 12.0, btn_y + 42.0, bw, 34.0)));
                out.push((Hit::OpenConfigToml, Rect::new(x, btn_y + 84.0, bw, 34.0)));
                out.push((Hit::OpenWinSettings, Rect::new(x + bw + 12.0, btn_y + 84.0, bw, 34.0)));
            }
        }
        out
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        for (h, r) in self.hits() {
            if r.contains(x, y) {
                return Some(h);
            }
        }
        None
    }

    fn apply_slider(&mut self, cx: &mut Ctx, drag: DragSlider, mx: f32) {
        let area = self.content_area();
        let track_x = area.x + 14.0;
        let track_w = area.w - 28.0;
        let frac = ((mx - track_x - 12.0) / (track_w - 24.0)).clamp(0.0, 1.0);
        match drag {
            DragSlider::DockSize => {
                let sz = (32.0 + frac * 32.0).round();
                self.cfg = config::update(|c| {
                    c.dock.icon_size = sz;
                    if c.dock.magnified_size < sz {
                        c.dock.magnified_size = sz;
                    }
                });
                cx.post(AppEvent::ConfigChanged);
                cx.invalidate();
            }
            DragSlider::DockMag => {
                let min = self.cfg.dock.icon_size;
                let mag = (min + frac * (80.0 - min)).round();
                self.cfg = config::update(|c| c.dock.magnified_size = mag);
                cx.post(AppEvent::ConfigChanged);
                cx.invalidate();
            }
            DragSlider::Brightness => {
                if !self.brightness_unsupported {
                    self.brightness = Some(frac);
                    brightness::set_brightness(frac);
                    cx.post(AppEvent::StatusChanged);
                    cx.invalidate();
                }
            }
            DragSlider::Volume => {
                self.volume = Some(frac);
                if self.muted && frac > 0.01 {
                    self.muted = false;
                    audio::set_muted(false);
                }
                audio::set_volume(frac);
                cx.post(AppEvent::StatusChanged);
                cx.invalidate();
            }
        }
    }

    fn paint_toggle_row(
        &self,
        p: &mut Painter,
        r: Rect,
        title: &str,
        subtitle: &str,
        on: bool,
        hovered: bool,
        t: f32,
        divider: bool,
    ) {
        if hovered {
            p.fill_rrect(r.inset(2.0), 10.0, theme::hover_fill().mul_alpha(t));
        }
        let ink = theme::text().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        p.text(title, Rect::new(r.x + 14.0, r.y + 6.0, r.w - 80.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
        p.text(subtitle, Rect::new(r.x + 14.0, r.y + 24.0, r.w - 80.0, 15.0), Font::ui(10.5), dim, Align::Left);
        let sw = Rect::new(r.right() - 52.0, r.cy() - 11.0, 38.0, 22.0);
        p.draw_macos_switch(sw, on, t);
        if divider {
            p.line(r.x + 14.0, r.bottom(), r.right() - 14.0, r.bottom(), 0.75, theme::divider().mul_alpha(t));
        }
    }

    fn paint_action_btn(&self, p: &mut Painter, r: Rect, icon: char, label: &str, hovered: bool, t: f32) {
        p.draw_glass_card(r, 11.0, t, None);
        if hovered {
            p.fill_rrect(r, 11.0, theme::hover_fill().mul_alpha(t));
        }
        let ink = theme::text().mul_alpha(t);
        p.icon(icon, Rect::new(r.x + 10.0, r.y, 20.0, r.h), 13.0, theme::accent().alpha(t));
        p.text(label, Rect::new(r.x + 34.0, r.y, r.w - 44.0, r.h), Font::display_medium(12.0), ink, Align::Left);
    }

    fn paint_theme_preview(&self, p: &mut Painter, r: Rect, mode: ThemeMode, selected: bool, hovered: bool, t: f32) {
        let accent = theme::accent();
        p.draw_glass_card(r, 14.0, t, if selected { Some(accent) } else { None });
        if hovered && !selected {
            p.fill_rrect(r, 14.0, theme::hover_fill().mul_alpha(t));
        }

        let prev = Rect::new(r.x + 12.0, r.y + 12.0, r.w - 24.0, 62.0);
        match mode {
            ThemeMode::Light => {
                p.fill_rrect_grad(
                    prev,
                    9.0,
                    (prev.x, prev.y),
                    (prev.right(), prev.bottom()),
                    &[(0.0, Color::hex(0x96C5FF).alpha(t)), (1.0, Color::hex(0xFFE0C8).alpha(t))],
                );
                p.fill_rrect(Rect::new(prev.x + 12.0, prev.y + 14.0, prev.w - 24.0, 34.0), 6.0, Color::WHITE.alpha(0.92 * t));
                p.fill_circle(prev.x + 19.0, prev.y + 21.0, 2.2, Color::hex(0xFF5F57).alpha(t));
                p.fill_circle(prev.x + 26.0, prev.y + 21.0, 2.2, Color::hex(0xFEBC2E).alpha(t));
                p.fill_circle(prev.x + 33.0, prev.y + 21.0, 2.2, Color::hex(0x28C840).alpha(t));
            }
            ThemeMode::Dark => {
                p.fill_rrect_grad(
                    prev,
                    9.0,
                    (prev.x, prev.y),
                    (prev.right(), prev.bottom()),
                    &[(0.0, Color::hex(0x162244).alpha(t)), (1.0, Color::hex(0x4A2658).alpha(t))],
                );
                p.fill_rrect(Rect::new(prev.x + 12.0, prev.y + 14.0, prev.w - 24.0, 34.0), 6.0, Color::hex(0x1E2332).alpha(0.92 * t));
                p.fill_circle(prev.x + 19.0, prev.y + 21.0, 2.2, Color::hex(0xFF5F57).alpha(t));
                p.fill_circle(prev.x + 26.0, prev.y + 21.0, 2.2, Color::hex(0xFEBC2E).alpha(t));
                p.fill_circle(prev.x + 33.0, prev.y + 21.0, 2.2, Color::hex(0x28C840).alpha(t));
            }
            ThemeMode::Auto => {
                let half = prev.w / 2.0;
                p.push_clip(Rect::new(prev.x, prev.y, half, prev.h));
                p.fill_rrect_grad(
                    prev,
                    9.0,
                    (prev.x, prev.y),
                    (prev.x, prev.bottom()),
                    &[(0.0, Color::hex(0x96C5FF).alpha(t)), (1.0, Color::hex(0xFFE0C8).alpha(t))],
                );
                p.fill_rrect(Rect::new(prev.x + 12.0, prev.y + 14.0, prev.w - 24.0, 34.0), 6.0, Color::WHITE.alpha(0.92 * t));
                p.pop_clip();

                p.push_clip(Rect::new(prev.x + half, prev.y, half, prev.h));
                p.fill_rrect_grad(
                    prev,
                    9.0,
                    (prev.x, prev.y),
                    (prev.x, prev.bottom()),
                    &[(0.0, Color::hex(0x162244).alpha(t)), (1.0, Color::hex(0x4A2658).alpha(t))],
                );
                p.fill_rrect(Rect::new(prev.x + 12.0, prev.y + 14.0, prev.w - 24.0, 34.0), 6.0, Color::hex(0x1E2332).alpha(0.92 * t));
                p.pop_clip();
            }
        }
        p.stroke_rrect(
            prev,
            9.0,
            if selected { 2.0 } else { 0.85 },
            if selected { accent.alpha(t) } else { theme::divider().mul_alpha(t) },
        );

        let label = match mode {
            ThemeMode::Auto => "Auto",
            ThemeMode::Light => "Light",
            ThemeMode::Dark => "Dark",
        };
        p.text(
            label,
            Rect::new(r.x, prev.bottom() + 8.0, r.w, 20.0),
            if selected { Font::display_semibold(12.5) } else { Font::display_medium(12.5) },
            theme::text().mul_alpha(t),
            Align::Center,
        );
    }
}

impl View for SettingsView {
    fn paint(&mut self, p: &mut Painter) {
        // Upload lazily-decoded wallpaper thumbnails onto the GPU only when needed.
        let drained: Vec<(usize, (u32, u32, Vec<u8>))> = self
            .wp_thumbs_raw
            .lock()
            .map(|mut g| g.drain().collect())
            .unwrap_or_default();
        for (idx, (tw, th, px)) in drained {
            if let Ok(bmp) = gfx::bitmap_from_bgra(p.ctx, tw, th, &px) {
                self.wp_thumbs_bmp.insert(idx, bmp);
            }
        }

        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -10.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        let dark = theme::is_dark();
        let accent = theme::accent();
        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let div_c = theme::divider().mul_alpha(t);

        // Main Crystal Liquid Glass shell
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), WIN_R, t, 0.36);

        // Left sidebar frosted tint + separator
        let sb_bg = if dark { Color::BLACK.alpha(0.16 * t) } else { Color::WHITE.alpha(0.28 * t) };
        if p.push_rrect_clip(Rect::new(0.0, 0.0, w, h), WIN_R) {
            p.fill_rect(Rect::new(0.0, 0.0, SIDEBAR_W, h), sb_bg);
            p.pop_rrect_clip();
        }
        p.line(SIDEBAR_W, 10.0, SIDEBAR_W, h - 10.0, 0.9, div_c);

        // Top-left macOS traffic lights
        let cy = 22.0 + dy;
        let close_hov = self.hover == Some(Hit::CloseDot);
        p.fill_circle(22.0, cy, 6.0, Color::hex(0xFF5F57).alpha(t));
        p.stroke_circle(22.0, cy, 5.7, 0.75, Color::hex(0xE0443E).alpha(0.85 * t));
        if close_hov {
            p.line(19.4, cy - 2.6, 24.6, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
            p.line(24.6, cy - 2.6, 19.4, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
        }
        p.fill_circle(42.0, cy, 6.0, theme::pill_idle().mul_alpha(t));
        p.fill_circle(62.0, cy, 6.0, theme::pill_idle().mul_alpha(t));

        // Sidebar Search Input (authentic macOS System Settings search!)
        let sbox = shift(self.search_box_rect());
        p.fill_rrect(sbox, 8.0, theme::trough_fill().mul_alpha(t));
        p.stroke_rrect(
            sbox,
            8.0,
            if self.search_focused { 1.1 } else { 0.75 },
            if self.search_focused { accent.alpha(0.85 * t) } else { theme::trough_border().mul_alpha(t) },
        );
        p.draw_macos_search_icon(sbox.x + 13.0, sbox.cy(), muted);
        let sr_txt = Rect::new(sbox.x + 25.0, sbox.y, sbox.w - 32.0, sbox.h);
        p.push_clip(sr_txt);
        if self.search.is_empty() {
            p.text("Search", sr_txt, Font::ui(11.5), muted, Align::Left);
        } else {
            let disp = if self.search_focused { format!("{}|", self.search) } else { self.search.clone() };
            p.text(&disp, sr_txt, Font::ui(11.5), ink, Align::Left);
        }
        p.pop_clip();

        // Sidebar Apple-style User Account Card
        let prof = shift(self.profile_card_rect());
        p.fill_rrect(prof, 11.0, theme::pill_idle().mul_alpha(t));
        let av = Rect::new(prof.x + 8.0, prof.cy() - 16.0, 32.0, 32.0);
        p.fill_rrect_grad(
            av,
            16.0,
            (av.x, av.y),
            (av.right(), av.bottom()),
            &[(0.0, accent.lerp(Color::WHITE, 0.25).alpha(t)), (1.0, Color::hex(0x7B5CFF).alpha(t))],
        );
        let initial = self.user_name.chars().next().unwrap_or('U').to_ascii_uppercase().to_string();
        p.text(&initial, av, Font::display_semibold(14.5), Color::WHITE.alpha(t), Align::Center);
        let ptx = av.right() + 9.0;
        let ptw = (prof.right() - ptx - 8.0).max(20.0);
        p.push_clip(Rect::new(ptx, prof.y + 6.0, ptw, 18.0));
        p.text(&self.user_name, Rect::new(ptx, prof.y + 6.0, ptw, 18.0), Font::display_semibold(12.5), ink, Align::Left);
        p.pop_clip();
        p.push_clip(Rect::new(ptx, prof.y + 24.0, ptw, 15.0));
        p.text(&self.host_name, Rect::new(ptx, prof.y + 24.0, ptw, 15.0), Font::ui(10.0), dim, Align::Left);
        p.pop_clip();

        // Top detail header
        p.text(
            "System Settings",
            Rect::new(SIDEBAR_W + 22.0, 14.0 + dy, w - SIDEBAR_W - 44.0, 26.0),
            Font::display_semibold(16.0),
            ink,
            Align::Left,
        );
        p.text(
            self.section.label(),
            Rect::new(SIDEBAR_W + 22.0, 16.0 + dy, w - SIDEBAR_W - 44.0, 22.0),
            Font::display_medium(12.5),
            dim,
            Align::Right,
        );

        // Sidebar navigation items (filtered by search!)
        for (i, sec) in self.filtered_sections().into_iter().enumerate() {
            let r = shift(self.sidebar_item_rect(i));
            let active = self.section == sec;
            let hovered = self.hover == Some(Hit::Nav(sec));
            if active {
                p.fill_rrect(r, 9.0, accent.alpha(0.88 * t));
                p.stroke_rrect(r, 9.0, 0.75, Color::WHITE.alpha(0.25 * t));
            } else if hovered {
                p.fill_rrect(r, 9.0, theme::hover_fill().mul_alpha(t));
            }
            let badge = Rect::new(r.x + 8.0, r.cy() - 11.0, 22.0, 22.0);
            let bc = Color::hex(sec.badge_color());
            p.fill_rrect_grad(
                badge,
                6.0,
                (badge.x, badge.y),
                (badge.x, badge.bottom()),
                &[(0.0, bc.lerp(Color::WHITE, 0.18).alpha(t)), (1.0, bc.alpha(t))],
            );
            p.icon(sec.icon(), badge, 11.5, Color::WHITE.alpha(t));
            p.text(
                sec.label(),
                Rect::new(badge.right() + 9.0, r.y, r.w - 42.0, r.h),
                if active { Font::display_semibold(12.5) } else { Font::display_medium(12.5) },
                if active { Color::WHITE.alpha(t) } else { ink },
                Align::Left,
            );
        }

        // Sidebar version + live RAM footer
        p.text(
            &format!("kaa v{}  ·  {:.0} MB", env!("CARGO_PKG_VERSION"), self.ram_priv_mb),
            Rect::new(16.0, h - 26.0 + dy, SIDEBAR_W - 32.0, 16.0),
            Font::ui(10.0),
            muted,
            Align::Left,
        );

        // -------------------------------------------------------- Detail Pane Content
        let area = shift(self.content_area());
        let x = area.x;
        let w = area.w;
        let mut y = area.y;

        match self.section {
            Section::Appearance => {
                p.text("APPEARANCE", Rect::new(x + 4.0, y, 200.0, 18.0), Font::display_semibold(10.5), dim, Align::Left);
                let card_y = y + 26.0;
                let gap = 14.0;
                let cw = (w - gap * 2.0) / 3.0;
                for (i, m) in [ThemeMode::Auto, ThemeMode::Light, ThemeMode::Dark].iter().enumerate() {
                    let cr = Rect::new(x + i as f32 * (cw + gap), card_y, cw, 112.0);
                    self.paint_theme_preview(p, cr, *m, self.cfg.appearance.mode == *m, self.hover == Some(Hit::ThemeCard(*m)), t);
                }
                y = card_y + 128.0;

                let acc_card = Rect::new(x, y, w, 76.0);
                p.draw_glass_card(acc_card, 16.0, t, None);
                p.text("Accent Colour", Rect::new(x + 14.0, y + 10.0, 180.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                p.text(self.cfg.appearance.accent.label(), Rect::new(x + w - 120.0, y + 10.0, 106.0, 18.0), Font::display_medium(11.5), dim, Align::Right);
                let dot_y = y + 36.0;
                for (i, &ac) in AccentColor::ALL.iter().enumerate() {
                    let dr = Rect::new(x + 14.0 + i as f32 * 38.0, dot_y, 28.0, 28.0);
                    let col = Color::hex(ac.hex_rgb()).alpha(t);
                    p.fill_circle(dr.cx(), dr.cy(), 11.0, col);
                    if self.cfg.appearance.accent == ac {
                        p.stroke_circle(dr.cx(), dr.cy(), 13.5, 2.0, ink);
                        p.fill_circle(dr.cx(), dr.cy(), 3.6, Color::WHITE.alpha(0.95 * t));
                    } else if self.hover == Some(Hit::AccentDot(ac)) {
                        p.stroke_circle(dr.cx(), dr.cy(), 13.0, 1.3, dim);
                    }
                }
                y += 88.0;

                let g_card = Rect::new(x, y, w, 84.0);
                p.draw_glass_card(g_card, 16.0, t, None);
                p.text("Liquid Glass Style", Rect::new(x + 14.0, y + 10.0, 240.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                let seg_w = (w - 28.0 - 16.0) / 3.0;
                for (i, (g, lbl)) in [
                    (GlassAppearance::Clear, "Clear"),
                    (GlassAppearance::Tinted, "Tinted"),
                    (GlassAppearance::Opaque, "Reduce Transp."),
                ]
                .into_iter()
                .enumerate()
                {
                    let sr = Rect::new(x + 14.0 + i as f32 * (seg_w + 8.0), y + 36.0, seg_w, 34.0);
                    let sel = self.cfg.appearance.glass_style == g;
                    let hov = self.hover == Some(Hit::GlassStyleSeg(g));
                    p.fill_rrect(sr, 10.0, if sel { accent.alpha(0.90 * t) } else if hov { theme::hover_fill().mul_alpha(t) } else { theme::pill_idle().mul_alpha(t) });
                    p.text(lbl, sr, Font::display_semibold(12.0), if sel { Color::WHITE.alpha(t) } else { ink }, Align::Center);
                }
                y += 96.0;

                let status_txt = format!(
                    "Windows Theme: {}  ·  Night Shift: {}",
                    if self.win_dark { "Dark" } else { "Light" },
                    if self.night_shift { "On" } else { "Off" }
                );
                p.text(&status_txt, Rect::new(x + 4.0, y, w, 20.0), Font::ui(11.5), dim, Align::Left);
            }

            Section::Dock => {
                let c1 = Rect::new(x, y, w, 118.0);
                p.draw_glass_card(c1, 16.0, t, None);
                p.text("Dock Icon Size", Rect::new(x + 14.0, y + 8.0, 180.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                p.text(&format!("{} px", self.cfg.dock.icon_size.round() as i32), Rect::new(x + w - 80.0, y + 8.0, 66.0, 18.0), Font::display_medium(11.5), dim, Align::Right);
                let sz_frac = ((self.cfg.dock.icon_size - 32.0) / 32.0).clamp(0.0, 1.0);
                draw_apple_pill_slider(p, Rect::new(x + 14.0, y + 32.0, w - 28.0, 24.0), sz_frac, '\u{E737}', true, false, t);

                p.text("Magnification", Rect::new(x + 14.0, y + 62.0, 180.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                let mag_lbl = if self.cfg.dock.magnified_size <= self.cfg.dock.icon_size + 0.5 {
                    "Off".into()
                } else {
                    format!("{} px", self.cfg.dock.magnified_size.round() as i32)
                };
                p.text(&mag_lbl, Rect::new(x + w - 80.0, y + 62.0, 66.0, 18.0), Font::display_medium(11.5), dim, Align::Right);
                let span = (80.0 - self.cfg.dock.icon_size).max(1.0);
                let mag_frac = ((self.cfg.dock.magnified_size - self.cfg.dock.icon_size) / span).clamp(0.0, 1.0);
                draw_apple_pill_slider(p, Rect::new(x + 14.0, y + 86.0, w - 28.0, 24.0), mag_frac, '\u{E71E}', true, false, t);
                y += 126.0;

                let c2 = Rect::new(x, y, w, 70.0);
                p.draw_glass_card(c2, 16.0, t, None);
                p.text("Automatically Hide and Show the Dock", Rect::new(x + 14.0, y + 8.0, 300.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                let seg_w = (w - 28.0 - 16.0) / 3.0;
                for (i, (m, lbl)) in [
                    (AutoHideMode::Intelligent, "Intelligent"),
                    (AutoHideMode::Always, "Always"),
                    (AutoHideMode::Never, "Never"),
                ]
                .into_iter()
                .enumerate()
                {
                    let sr = Rect::new(x + 14.0 + i as f32 * (seg_w + 8.0), y + 32.0, seg_w, 28.0);
                    let sel = self.cfg.dock.auto_hide == m;
                    let hov = self.hover == Some(Hit::AutoHideSeg(m));
                    p.fill_rrect(sr, 9.0, if sel { accent.alpha(0.90 * t) } else if hov { theme::hover_fill().mul_alpha(t) } else { theme::pill_idle().mul_alpha(t) });
                    p.text(lbl, sr, Font::display_semibold(11.5), if sel { Color::WHITE.alpha(t) } else { ink }, Align::Center);
                }
                y += 78.0;

                let c3 = Rect::new(x, y, w, 264.0);
                p.draw_glass_card(c3, 16.0, t, None);
                self.paint_toggle_row(p, Rect::new(x, y, w, 44.0), "Hide Windows Taskbar", "Keep Windows taskbar tucked away while kaa runs", self.cfg.dock.hide_taskbar, self.hover == Some(Hit::ToggleHideTaskbar), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 44.0, w, 44.0), "Desktop Widgets", "Show Liquid Glass Weather, Clock, Calendar, System & Shortcuts", self.cfg.widgets.enabled, self.hover == Some(Hit::ToggleWidgets), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 88.0, w, 44.0), "Menu Bar Traffic Lights", "Show Close / Minimize / Zoom dots in the top menu bar", self.cfg.bar.traffic_lights, self.hover == Some(Hit::ToggleBarLights), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 132.0, w, 44.0), "Per-Window Traffic Lights", "Draw macOS traffic lights over open window titlebar buttons", self.cfg.bar.window_lights, self.hover == Some(Hit::ToggleWindowLights), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 176.0, w, 44.0), "macOS Liquid Glass Finder", "Open Go Menu, Desktop Shortcuts & Spotlight folders in kaa Finder", self.cfg.finder.use_for_shortcuts, self.hover == Some(Hit::ToggleKaaFinder), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 220.0, w, 44.0), "Show Hidden Files in Finder", "Display dotfiles and hidden Windows files inside kaa Finder", self.cfg.finder.show_hidden, self.hover == Some(Hit::ToggleFinderHidden), t, false);
            }

            Section::MenuBar => {
                let c = Rect::new(x, y, w, 288.0);
                p.draw_glass_card(c, 16.0, t, None);
                self.paint_toggle_row(p, Rect::new(x, y, w, 48.0), "Dynamic Island Music Pill", "Floating Liquid Glass Now Playing pill & equalizer in top center", self.cfg.bar.dynamic_island, self.hover == Some(Hit::ToggleIsland), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 48.0, w, 48.0), "Clear Menu Bar (macOS Tahoe)", "Transparent menu bar floating directly over your wallpaper", self.cfg.bar.clear, self.hover == Some(Hit::ToggleBarClear), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 96.0, w, 48.0), "Frosted Glass Blur", "Apply GPU Liquid Glass blur when Clear Menu Bar is off", self.cfg.bar.blur, self.hover == Some(Hit::ToggleBarBlur), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 144.0, w, 48.0), "24-Hour Clock", "Display time in 24-hour format (e.g. 14:30)", self.cfg.bar.clock_24h, self.hover == Some(Hit::ToggleClock24), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 192.0, w, 48.0), "Show Seconds", "Include ticking seconds in the menu bar clock", self.cfg.bar.show_seconds, self.hover == Some(Hit::ToggleSeconds), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 240.0, w, 48.0), "Show Battery Percentage", "Display numeric battery percentage beside the battery capsule", self.cfg.bar.show_battery_percent, self.hover == Some(Hit::ToggleBattPct), t, false);
            }

            Section::Displays => {
                let c1 = Rect::new(x, y, w, 74.0);
                p.draw_glass_card(c1, 16.0, t, None);
                p.text("Brightness", Rect::new(x + 14.0, y + 10.0, 180.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                let b_lbl = self.brightness.map(|b| format!("{}%", (b * 100.0).round() as i32)).unwrap_or_else(|| "Unavailable".into());
                p.text(&b_lbl, Rect::new(x + w - 90.0, y + 10.0, 76.0, 18.0), Font::display_medium(11.5), dim, Align::Right);
                draw_apple_pill_slider(p, Rect::new(x + 14.0, y + 38.0, w - 28.0, 24.0), self.brightness.unwrap_or(0.0), '\u{E706}', self.brightness.is_some(), false, t);
                y += 86.0;

                let c2 = Rect::new(x, y, w, 54.0);
                p.draw_glass_card(c2, 16.0, t, if self.night_shift { Some(theme::APPLE_ORANGE) } else { None });
                self.paint_toggle_row(p, c2, "Night Shift", "Shift display colours to warmer tones (Windows Night Light)", self.night_shift, self.hover == Some(Hit::ToggleNightShift), t, false);
                y += 66.0;

                let mon = monitor::primary();
                let info = Rect::new(x, y, w, 92.0);
                p.draw_glass_card(info, 16.0, t, None);
                p.text("Built-in / Primary Display", Rect::new(x + 14.0, y + 12.0, 240.0, 18.0), Font::display_semibold(13.0), ink, Align::Left);
                p.text(&format!("Resolution:  {} × {} px", mon.width(), mon.height()), Rect::new(x + 14.0, y + 38.0, 300.0, 18.0), Font::ui(12.0), sub, Align::Left);
                p.text(&format!("DPI Scale:   {}%", (mon.scale * 100.0).round() as i32), Rect::new(x + 14.0, y + 58.0, 300.0, 18.0), Font::ui(12.0), sub, Align::Left);
                y += 108.0;

                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, y, bw, 36.0), '\u{E7F4}', "Display Settings ↗", self.hover == Some(Hit::OpenWinDisplay), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y, bw, 36.0), '\u{EC15}', "Connect / Cast ↗", self.hover == Some(Hit::OpenWinCast), t);
            }

            Section::Sound => {
                let c1 = Rect::new(x, y, w, 74.0);
                p.draw_glass_card(c1, 16.0, t, None);
                p.text("Output Volume", Rect::new(x + 14.0, y + 10.0, 180.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                let vol = self.volume.unwrap_or(0.0);
                let v_lbl = if self.muted { "Muted".into() } else { format!("{}%", (vol * 100.0).round() as i32) };
                p.text(&v_lbl, Rect::new(x + w - 80.0, y + 10.0, 66.0, 18.0), Font::display_medium(11.5), dim, Align::Right);
                draw_apple_pill_slider(p, Rect::new(x + 14.0, y + 38.0, w - 28.0, 24.0), if self.muted { 0.0 } else { vol }, if self.muted { '\u{E74F}' } else { '\u{E995}' }, self.volume.is_some(), self.muted, t);
                y += 86.0;

                let c2 = Rect::new(x, y, w, 48.0);
                p.draw_glass_card(c2, 16.0, t, None);
                self.paint_toggle_row(p, c2, "Mute Audio", "Silence system sound output", self.muted, self.hover == Some(Hit::ToggleMute), t, false);
                y += 62.0;

                let count = self.audio_devices.len().min(6);
                let list_h = 36.0 + (count.max(1) as f32) * 34.0 + 8.0;
                let c3 = Rect::new(x, y, w, list_h);
                p.draw_glass_card(c3, 16.0, t, None);
                p.text("Output Device", Rect::new(x + 14.0, y + 10.0, 200.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                if self.audio_devices.is_empty() {
                    p.text("No audio output devices found", Rect::new(x + 14.0, y + 36.0, w - 28.0, 28.0), Font::ui(12.0), dim, Align::Left);
                } else {
                    for (i, d) in self.audio_devices.iter().take(6).enumerate() {
                        let rr = Rect::new(x + 8.0, y + 32.0 + i as f32 * 34.0, w - 16.0, 30.0);
                        if self.hover == Some(Hit::AudioDev(i)) {
                            p.fill_rrect(rr, 8.0, theme::hover_fill().mul_alpha(t));
                        }
                        let c = if d.default { accent.alpha(t) } else { ink };
                        p.icon('\u{E7F5}', Rect::new(rr.x + 6.0, rr.y, 22.0, rr.h), 13.5, c);
                        let nr = Rect::new(rr.x + 32.0, rr.y, rr.w - 64.0, rr.h);
                        p.push_clip(nr);
                        p.text(&d.name, nr, if d.default { Font::display_semibold(12.5) } else { Font::ui(12.5) }, c, Align::Left);
                        p.pop_clip();
                        if d.default {
                            p.icon('\u{E73E}', Rect::new(rr.right() - 26.0, rr.y, 20.0, rr.h), 12.5, accent.alpha(t));
                        }
                    }
                }
                self.paint_action_btn(p, Rect::new(x, area.bottom() - 38.0, 210.0, 34.0), '\u{E767}', "Windows Sound Settings ↗", self.hover == Some(Hit::OpenWinSound), t);
            }

            Section::Network => {
                let c = Rect::new(x, y, w, 156.0);
                p.draw_glass_card(c, 16.0, t, None);
                let wifi_sub = match self.net.kind {
                    NetKind::Wifi => self.net.ssid.clone().unwrap_or_else(|| "Connected".into()),
                    NetKind::Ethernet => "Connected via Ethernet".into(),
                    NetKind::Disconnected => "Not connected".into(),
                };
                self.paint_toggle_row(p, Rect::new(x, y, w, 52.0), "Wi-Fi", &wifi_sub, self.wifi_on == Some(true), self.hover == Some(Hit::ToggleWifi), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 52.0, w, 52.0), "Bluetooth", if self.bt_on == Some(true) { "Discoverable & active" } else { "Turned off" }, self.bt_on == Some(true), self.hover == Some(Hit::ToggleBluetooth), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 104.0, w, 52.0), "Airplane Mode", "Disable all wireless radios", self.airplane == Some(true), self.hover == Some(Hit::ToggleAirplane), t, false);

                let btn_y = y + 174.0;
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, btn_y, bw, 36.0), '\u{EC3F}', "Personal Hotspot ↗", self.hover == Some(Hit::OpenHotspotSettings), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y, bw, 36.0), '\u{E702}', "Bluetooth Devices ↗", self.hover == Some(Hit::OpenBluetoothSettings), t);
            }

            Section::Focus => {
                let c = Rect::new(x, y, w, 108.0);
                p.draw_glass_card(c, 16.0, t, None);
                self.paint_toggle_row(p, Rect::new(x, y, w, 54.0), "Do Not Disturb", "Silence notifications and banners (Windows Focus Assist)", self.dnd == Some(true), self.hover == Some(Hit::ToggleDnd), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 54.0, w, 54.0), "Liquid Glass Banners", "Show macOS top-right notification banners instead of Windows popups", self.cfg.notifications.banners, self.hover == Some(Hit::ToggleBanners), t, false);

                let btn_y = y + 128.0;
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, btn_y, bw, 36.0), '\u{EA8F}', "Notification Center", self.hover == Some(Hit::OpenNotifCenter), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y, bw, 36.0), '\u{E713}', "Windows Alerts ↗", self.hover == Some(Hit::OpenWinNotif), t);
            }

            Section::Wallpaper => {
                if self.wallpapers.is_empty() {
                    let c = Rect::new(x, y, w, 100.0);
                    p.draw_glass_card(c, 16.0, t, None);
                    p.text("No wallpapers found in %APPDATA%\\kaa\\wallpapers", c, Font::ui(12.5), dim, Align::Center);
                } else {
                    let cols = 3;
                    let gap = 12.0;
                    let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                    let ch = 92.0;
                    for (i, wp) in self.wallpapers.iter().take(9).enumerate() {
                        let col = (i % cols) as f32;
                        let row = (i / cols) as f32;
                        let r = Rect::new(x + col * (cw + gap), y + row * (ch + gap), cw, ch);
                        let active = self
                            .active_wallpaper
                            .as_ref()
                            .map(|a| a.to_string_lossy().eq_ignore_ascii_case(&wp.path.to_string_lossy()))
                            .unwrap_or(false);
                        let hov = self.hover == Some(Hit::WallpaperCard(i));

                        if let Some(bmp) = self.wp_thumbs_bmp.get(&i) {
                            if p.push_rrect_clip(r, 13.0) {
                                p.image(bmp, r, t);
                                p.pop_rrect_clip();
                            }
                        } else {
                            p.fill_rrect_grad(
                                r,
                                13.0,
                                (r.x, r.y),
                                (r.right(), r.bottom()),
                                &[(0.0, Color::hex(wp.swatch_top).alpha(t)), (1.0, Color::hex(wp.swatch_bot).alpha(t))],
                            );
                        }
                        p.fill_rrect_grad(
                            Rect::new(r.x, r.bottom() - 28.0, r.w, 28.0),
                            13.0,
                            (r.x, r.bottom() - 28.0),
                            (r.x, r.bottom()),
                            &[(0.0, Color::BLACK.alpha(0.0)), (1.0, Color::BLACK.alpha(0.65 * t))],
                        );
                        p.stroke_rrect(
                            r,
                            13.0,
                            if active { 2.2 } else if hov { 1.4 } else { 0.85 },
                            if active { accent.alpha(t) } else { Color::WHITE.alpha(if hov { 0.72 } else { 0.28 } * t) },
                        );
                        if active {
                            p.fill_circle(r.right() - 14.0, r.y + 14.0, 8.0, accent.alpha(t));
                            p.icon('\u{E73E}', Rect::new(r.right() - 22.0, r.y + 6.0, 16.0, 16.0), 9.5, Color::WHITE.alpha(t));
                        }
                        let tr = Rect::new(r.x + 8.0, r.bottom() - 22.0, r.w - 16.0, 18.0);
                        p.push_clip(tr);
                        p.text_shadow(&wp.name, tr, Font::display_semibold(11.0), Color::WHITE.alpha(t), Align::Left);
                        p.pop_clip();
                    }
                }
                let btn_y = area.bottom() - 38.0;
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, btn_y, bw, 34.0), '\u{E8B7}', "Open in Finder", self.hover == Some(Hit::OpenWallpapersDir), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y, bw, 34.0), '\u{EB9F}', "Windows Background ↗", self.hover == Some(Hit::OpenWinPersonalize), t);
            }

            Section::General => {
                // 1. macOS Storage Bar card
                let st_card = Rect::new(x, y, w, 74.0);
                p.draw_glass_card(st_card, 16.0, t, None);
                p.text("Local Disk (C:) Storage", Rect::new(x + 14.0, y + 10.0, 220.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                let free_gb = (self.disk_total_gb - self.disk_used_gb).max(0.0);
                p.text(
                    &format!("{:.0} GB used of {:.0} GB  ({:.0} GB free)", self.disk_used_gb, self.disk_total_gb, free_gb),
                    Rect::new(x + 180.0, y + 10.0, w - 194.0, 18.0),
                    Font::ui(11.0),
                    dim,
                    Align::Right,
                );
                let bar = Rect::new(x + 14.0, y + 38.0, w - 28.0, 14.0);
                p.fill_rrect(bar, 7.0, theme::trough_fill().mul_alpha(t));
                let frac = if self.disk_total_gb > 0.1 { (self.disk_used_gb / self.disk_total_gb).clamp(0.03, 1.0) } else { 0.5 };
                let used_w = (bar.w * frac).max(14.0);
                p.fill_rrect_grad(
                    Rect::new(bar.x, bar.y, used_w, bar.h),
                    7.0,
                    (bar.x, bar.y),
                    (bar.x + used_w, bar.y),
                    &[
                        (0.0, theme::APPLE_BLUE.alpha(t)),
                        (0.55, theme::APPLE_PURPLE.alpha(t)),
                        (1.0, theme::APPLE_ORANGE.alpha(t)),
                    ],
                );
                y += 84.0;

                // 2. Live kaa RAM & Memory Saver card
                let ram_card = Rect::new(x, y, w, 66.0);
                p.draw_glass_card(ram_card, 16.0, t, None);
                p.text("kaa Memory & Performance", Rect::new(x + 14.0, y + 10.0, 260.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
                p.text(
                    &format!("Private: {:.1} MB  ·  Working Set: {:.1} MB  ·  Shared GPU Glass", self.ram_priv_mb, self.ram_ws_mb),
                    Rect::new(x + 14.0, y + 32.0, w - 148.0, 18.0),
                    Font::ui(11.0),
                    dim,
                    Align::Left,
                );
                let trim_r = Rect::new(x + w - 124.0, y + 17.0, 110.0, 30.0);
                let trim_hov = self.hover == Some(Hit::TrimMemoryNow);
                p.fill_rrect(trim_r, 9.0, if trim_hov { accent.alpha(0.92 * t) } else { accent.alpha(0.24 * t) });
                p.stroke_rrect(trim_r, 9.0, 0.85, accent.alpha(0.65 * t));
                p.text("Trim RAM Now", trim_r, Font::display_semibold(11.5), if trim_hov { Color::WHITE.alpha(t) } else { ink }, Align::Center);
                y += 76.0;

                // 3. Startup & Energy toggles
                let c = Rect::new(x, y, w, 100.0);
                p.draw_glass_card(c, 16.0, t, None);
                self.paint_toggle_row(p, Rect::new(x, y, w, 50.0), "Launch kaa at Login", "Start kaa automatically when signing in to Windows", self.launch_login, self.hover == Some(Hit::ToggleLaunchLogin), t, true);
                let batt_txt = self.battery.map(|b| format!("Battery {}% · Reduce background power draw", b.percent)).unwrap_or_else(|| "Reduce background power draw".into());
                self.paint_toggle_row(p, Rect::new(x, y + 50.0, w, 50.0), "Energy Saver (Low Power Mode)", &batt_txt, self.energy_saver, self.hover == Some(Hit::ToggleEnergySaver), t, false);
                y += 114.0;

                // 4. Quick macOS / Windows System Links (3x2 grid)
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, y, bw, 34.0), '\u{E946}', "About This PC", self.hover == Some(Hit::OpenAboutPc), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y, bw, 34.0), '\u{E8B7}', "Open macOS Finder", self.hover == Some(Hit::OpenFinderBtn), t);
                self.paint_action_btn(p, Rect::new(x, y + 42.0, bw, 34.0), '\u{E962}', "Trackpad & Mouse ↗", self.hover == Some(Hit::OpenWinTrackpad), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y + 42.0, bw, 34.0), '\u{E895}', "Windows Update ↗", self.hover == Some(Hit::OpenWinUpdate), t);
                self.paint_action_btn(p, Rect::new(x, y + 84.0, bw, 34.0), '\u{E70F}', "Edit config.toml", self.hover == Some(Hit::OpenConfigToml), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y + 84.0, bw, 34.0), '\u{E713}', "Windows Settings ↗", self.hover == Some(Hit::OpenWinSettings), t);
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleSettings) => {
                if cx.is_visible() {
                    self.close(cx);
                } else {
                    self.open(cx, None);
                }
            }
            Event::App(AppEvent::ToggleSettingsTab(tab)) => {
                self.open(cx, Some(Section::from_u8(*tab)));
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(POPUP_NAME) && cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::App(AppEvent::StatusChanged)
            | Event::App(AppEvent::ConfigChanged)
            | Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    self.refresh_live(cx.hwnd());
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::GraphicsReset) => {
                self.wp_thumbs_bmp.clear();
                self.wp_thumbs_loaded = false;
            }
            Event::Deactivated => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::MouseMove { x, y } => {
                if let Some(drag) = self.dragging {
                    self.apply_slider(cx, drag, *x);
                    return;
                }
                let h = self.hit_test(*x, *y);
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.dragging.is_none() && self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                match self.hit_test(*x, *y) {
                    Some(Hit::DockSizeSlider) => {
                        self.dragging = Some(DragSlider::DockSize);
                        self.apply_slider(cx, DragSlider::DockSize, *x);
                    }
                    Some(Hit::DockMagSlider) => {
                        self.dragging = Some(DragSlider::DockMag);
                        self.apply_slider(cx, DragSlider::DockMag, *x);
                    }
                    Some(Hit::BrightnessSlider) => {
                        self.dragging = Some(DragSlider::Brightness);
                        self.apply_slider(cx, DragSlider::Brightness, *x);
                    }
                    Some(Hit::VolumeSlider) => {
                        self.dragging = Some(DragSlider::Volume);
                        self.apply_slider(cx, DragSlider::Volume, *x);
                    }
                    _ => {}
                }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                if self.dragging.take().is_some() {
                    return;
                }
                let hit = self.hit_test(*x, *y);
                self.search_focused = matches!(hit, Some(Hit::SearchBox));
                let Some(hit) = hit else {
                    cx.invalidate();
                    return;
                };
                match hit {
                    Hit::CloseDot => self.close(cx),
                    Hit::SearchBox => cx.invalidate(),
                    Hit::Nav(sec) => {
                        self.section = sec;
                        self.refresh_live(cx.hwnd());
                        cx.invalidate();
                    }
                    Hit::ThemeCard(mode) => {
                        self.cfg = config::update(|c| c.appearance.mode = mode);
                        match mode {
                            ThemeMode::Dark => toggle_dark_light_mode(true),
                            ThemeMode::Light => toggle_dark_light_mode(false),
                            ThemeMode::Auto => {
                                theme::sync_from_config(&self.cfg.appearance);
                                app::post(AppEvent::ThemeChanged);
                                app::redraw_all();
                            }
                        }
                        self.win_dark = appearance::is_windows_dark();
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::AccentDot(acc) => {
                        self.cfg = config::update(|c| c.appearance.accent = acc);
                        app::post(AppEvent::ThemeChanged);
                        app::redraw_all();
                        cx.invalidate();
                    }
                    Hit::GlassStyleSeg(gs) => {
                        self.cfg = config::update(|c| c.appearance.glass_style = gs);
                        app::post(AppEvent::ThemeChanged);
                        app::redraw_all();
                        cx.invalidate();
                    }
                    Hit::AutoHideSeg(m) => {
                        self.cfg = config::update(|c| c.dock.auto_hide = m);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleHideTaskbar => {
                        self.cfg = config::update(|c| c.dock.hide_taskbar = !c.dock.hide_taskbar);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleWidgets => {
                        self.cfg = config::update(|c| c.widgets.enabled = !c.widgets.enabled);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleBarLights => {
                        self.cfg = config::update(|c| c.bar.traffic_lights = !c.bar.traffic_lights);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleWindowLights => {
                        self.cfg = config::update(|c| c.bar.window_lights = !c.bar.window_lights);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleKaaFinder => {
                        self.cfg = config::update(|c| c.finder.use_for_shortcuts = !c.finder.use_for_shortcuts);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleFinderHidden => {
                        self.cfg = config::update(|c| c.finder.show_hidden = !c.finder.show_hidden);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleIsland => {
                        self.cfg = config::update(|c| c.bar.dynamic_island = !c.bar.dynamic_island);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleBarClear => {
                        self.cfg = config::update(|c| c.bar.clear = !c.bar.clear);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleBarBlur => {
                        self.cfg = config::update(|c| c.bar.blur = !c.bar.blur);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleClock24 => {
                        self.cfg = config::update(|c| c.bar.clock_24h = !c.bar.clock_24h);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleSeconds => {
                        self.cfg = config::update(|c| c.bar.show_seconds = !c.bar.show_seconds);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleBattPct => {
                        self.cfg = config::update(|c| c.bar.show_battery_percent = !c.bar.show_battery_percent);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleNightShift => {
                        let next = !self.night_shift;
                        self.night_shift = next;
                        std::thread::spawn(move || {
                            let _ = appearance::set_night_shift(next);
                        });
                        cx.invalidate();
                    }
                    Hit::OpenWinDisplay => {
                        self.close(cx);
                        power::open("ms-settings:display");
                    }
                    Hit::OpenWinCast => {
                        self.close(cx);
                        power::open("ms-settings-connectabledevices:devicediscovery");
                    }
                    Hit::ToggleMute => {
                        self.muted = !self.muted;
                        audio::set_muted(self.muted);
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::AudioDev(i) => {
                        if let Some(d) = self.audio_devices.get(i).cloned() {
                            if audio::set_default(&d.id) {
                                self.refresh_live(cx.hwnd());
                                cx.post(AppEvent::StatusChanged);
                                cx.invalidate();
                            }
                        }
                    }
                    Hit::OpenWinSound => {
                        self.close(cx);
                        power::open("ms-settings:sound");
                    }
                    Hit::ToggleWifi => {
                        let next = self.wifi_on != Some(true);
                        self.wifi_on = Some(next);
                        radios::set_on(RadioKind::Wifi, next);
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleBluetooth => {
                        let next = self.bt_on != Some(true);
                        self.bt_on = Some(next);
                        radios::set_on(RadioKind::Bluetooth, next);
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleAirplane => {
                        let next = self.airplane != Some(true);
                        self.airplane = Some(next);
                        radios::set_airplane(next);
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::OpenHotspotSettings => {
                        self.close(cx);
                        power::open("ms-settings:network-mobilehotspot");
                    }
                    Hit::OpenBluetoothSettings => {
                        self.close(cx);
                        power::open("ms-settings:bluetooth");
                    }
                    Hit::ToggleDnd => {
                        let next = self.dnd != Some(true);
                        self.dnd = Some(next);
                        focus::set(next, || {});
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::ToggleBanners => {
                        self.cfg = config::update(|c| c.notifications.banners = !c.notifications.banners);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::OpenNotifCenter => {
                        self.close(cx);
                        cx.post(AppEvent::ToggleNotifications);
                    }
                    Hit::OpenWinNotif => {
                        self.close(cx);
                        power::open("ms-settings:notifications");
                    }
                    Hit::WallpaperCard(i) => {
                        if let Some(wp) = self.wallpapers.get(i).cloned() {
                            self.active_wallpaper = Some(wp.path.clone());
                            appearance::set_wallpaper(wp.path);
                            cx.invalidate();
                        }
                    }
                    Hit::OpenWallpapersDir => {
                        let p = config::dir().join("wallpapers").to_string_lossy().into_owned();
                        self.close(cx);
                        cx.post(AppEvent::OpenFinder(p));
                    }
                    Hit::OpenWinPersonalize => {
                        self.close(cx);
                        power::open("ms-settings:personalization-background");
                    }
                    Hit::ToggleLaunchLogin => {
                        let next = !self.launch_login;
                        self.launch_login = next;
                        appearance::set_launch_at_login(next);
                        cx.invalidate();
                    }
                    Hit::ToggleEnergySaver => {
                        self.energy_saver = !self.energy_saver;
                        toggle_energy_saver(self.energy_saver, HWND::default());
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::TrimMemoryNow => {
                        gfx::trim_memory();
                        let (ws, priv_mb) = gfx::process_memory_mb();
                        self.ram_ws_mb = ws;
                        self.ram_priv_mb = priv_mb;
                        cx.invalidate();
                    }
                    Hit::OpenAboutPc => {
                        self.close(cx);
                        cx.post(AppEvent::ToggleAboutPc);
                    }
                    Hit::OpenFinderBtn => {
                        self.close(cx);
                        cx.post(AppEvent::ToggleFinder);
                    }
                    Hit::OpenWinTrackpad => {
                        self.close(cx);
                        power::open("ms-settings:devices-touchpad");
                    }
                    Hit::OpenWinUpdate => {
                        self.close(cx);
                        power::open("ms-settings:windowsupdate");
                    }
                    Hit::OpenConfigToml => {
                        self.close(cx);
                        let path = config::dir().join("config.toml");
                        power::open(&path.to_string_lossy());
                    }
                    Hit::OpenWinSettings => {
                        self.close(cx);
                        power::open("ms-settings:");
                    }
                    Hit::DockSizeSlider | Hit::DockMagSlider | Hit::BrightnessSlider | Hit::VolumeSlider => {}
                }
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_CHAR => {
                if let Some(c) = char::from_u32(*wparam as u32) {
                    if !c.is_control() && self.search.len() < 32 {
                        self.search_focused = true;
                        self.search.push(c);
                        if let Some(&first) = self.filtered_sections().first() {
                            self.section = first;
                            self.refresh_live(cx.hwnd());
                        }
                        cx.invalidate();
                    }
                }
            }
            Event::Raw { msg, .. } if *msg == WM_SETTINGS_THUMBS => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN => {
                let vk = *wparam as u16;
                if vk == VK_ESCAPE.0 {
                    if !self.search.is_empty() {
                        self.search.clear();
                        self.search_focused = false;
                        cx.invalidate();
                    } else {
                        self.close(cx);
                    }
                } else if vk == VK_BACK.0 && !self.search.is_empty() {
                    self.search.pop();
                    if let Some(&first) = self.filtered_sections().first() {
                        self.section = first;
                        self.refresh_live(cx.hwnd());
                    }
                    cx.invalidate();
                } else if vk == VK_RETURN.0 {
                    if let Some(&first) = self.filtered_sections().first() {
                        self.section = first;
                        self.refresh_live(cx.hwnd());
                        cx.invalidate();
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
