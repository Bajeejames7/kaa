//! Native macOS Tahoe 26 Crystal Liquid Glass **System Settings** window.
//!
//! Full macOS-style System Settings app built natively in Rust (zero WebView2, 0 KB idle blur RAM):
//! - Traffic lights (Red Close + Green Expand `800×600` <-> `960×680`), Back/Forward history
//! - Scrollable macOS sidebar with Search, Apple-ID-style User Profile card, and 12 sections:
//!   * Appearance (Auto / Light / Dark preview cards, 8 Apple Accent Colours, Clear / Tinted / Reduce Transp.)
//!   * Desktop & Dock (Size, Magnification, Auto-Hide, Taskbar, Widgets, Traffic Lights, kaa Finder & Settings shortcuts)
//!   * Menu Bar & Island (Dynamic Island pill, Clear/Frosted bar, Blur, 24h, Seconds, Battery %)
//!   * Displays (Live Brightness slider, Night Shift toggle, Display info & Cast)
//!   * Sound (Live Volume slider, Mute, Output Device picker)
//!   * Network & Bluetooth (Wi-Fi, Bluetooth, Airplane Mode, Hotspot, Ethernet/VPN links)
//!   * Focus & Alerts (Do Not Disturb, Liquid Glass Banners, Notification Center)
//!   * Battery & Power (Live Battery bar + charging badge, Energy Saver, Sleep/Lock/Restart)
//!   * Wallpaper (Off-thread WIC thumbnail gallery of `%APPDATA%\kaa\wallpapers`, freed on close)
//!   * Keyboard & Trackpad (Live kaa macOS shortcuts reference + Touchpad/Mouse/Keyboard links)
//!   * Privacy & Security (Windows Security, Permissions, Lock Screen, Startup & Installed Apps)
//!   * General (C: Storage bar, live kaa RAM + Trim Now, Launch at Login, About PC, Update, Config)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::{HSTRING, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, VK_BACK, VK_ESCAPE, VK_LBUTTON, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW, WM_APP, WM_CHAR, WM_KEYDOWN};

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

// ---------------------------------------------------------------- shared window drag
//
// Used by System Settings and the persistent dialogs (About This PC, Help,
// Force Quit): drag by the title bar, moving the glass backdrop together with
// the surface, never letting the title bar slide under the menu bar.

/// An in-progress title-bar drag: cursor and window origin at mouse-down.
#[derive(Clone, Copy, Debug)]
pub(super) struct WinDrag {
    start_cursor: (i32, i32),
    start_win: (i32, i32),
}

impl WinDrag {
    /// Start dragging (captures the mouse). `None` if the cursor can't be read.
    pub(super) fn begin(cx: &Ctx) -> Option<WinDrag> {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).ok()? };
        let d = WinDrag { start_cursor: (pt.x, pt.y), start_win: cx.screen_origin() };
        unsafe {
            let _ = SetCapture(cx.hwnd());
        }
        Some(d)
    }

    /// Follow the cursor, clamped to the work area of the monitor under it.
    pub(super) fn update(&self, cx: &mut Ctx, glass: &Glass) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt).is_err() } {
            return;
        }
        // Lost capture (e.g. Alt+Tab mid-drag) without a MouseUp: stop following.
        if unsafe { GetCapture() } != cx.hwnd() {
            return;
        }
        let (dw, dh) = cx.size();
        let s = cx.scale();
        let w_px = (dw * s).round() as i32;
        let h_px = (dh * s).round() as i32;
        let mon = monitor::at(pt.x, pt.y);
        let work = mon.work;
        let keep = (80.0 * mon.scale) as i32;
        let mut nx = self.start_win.0 + (pt.x - self.start_cursor.0);
        let mut ny = self.start_win.1 + (pt.y - self.start_cursor.1);
        nx = nx.clamp(work.left - w_px + keep, (work.right - keep).max(work.left - w_px + keep));
        ny = ny.clamp(work.top, (work.bottom - (40.0 * mon.scale) as i32).max(work.top));
        glass.set_bounds_px(nx, ny, w_px, h_px);
        cx.set_bounds_px(nx, ny, w_px, h_px);
    }

    pub(super) fn end() {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

/// Clamp a window rect (physical px) so it is on a monitor and below the menu bar.
pub(super) fn clamp_to_work(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let mon = monitor::at(x + w / 2, y + 16);
    let work = mon.work;
    let nx = x.clamp(work.left, (work.right - w).max(work.left));
    let ny = y.clamp(work.top, (work.bottom - h).max(work.top));
    (nx, ny)
}

const COMPACT_W: f32 = 800.0;
const COMPACT_H: f32 = 600.0;
const EXPAND_W: f32 = 960.0;
const EXPAND_H: f32 = 680.0;
const WIN_R: f32 = 26.0;
const SIDEBAR_W: f32 = 220.0;
const SIDEBAR_ROW_H: f32 = 32.0;
const SIDEBAR_TOP: f32 = 136.0;
const SIDEBAR_FOOTER_H: f32 = 30.0;
const DETAIL_TOP: f32 = 54.0;
const WM_SETTINGS_THUMBS: u32 = WM_APP + 0x520;
/// Disarms the "click again to restart" confirmation.
const TIMER_RESTART_DISARM: usize = 2;
/// Upper bound on wallpapers listed (each thumbnail is ~48 KB while Settings is open).
const MAX_WALLPAPERS: usize = 60;
const WP_COLS: usize = 3;
const WP_CARD_H: f32 = 96.0;
const WP_GAP: f32 = 12.0;

// ---------------------------------------------------------------- window state (lock-free, any thread)

static WIN_OPEN: AtomicBool = AtomicBool::new(false);
static WIN_VISIBLE: AtomicBool = AtomicBool::new(false);
static WIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// System Settings is open (shown or minimised).
pub fn is_open() -> bool {
    WIN_OPEN.load(Ordering::Relaxed)
}

/// System Settings is on screen (open and not minimised).
pub fn is_visible() -> bool {
    WIN_VISIBLE.load(Ordering::Relaxed)
}

/// The Settings surface window, once created.
pub fn window_hwnd() -> Option<HWND> {
    let h = WIN_HWND.load(Ordering::Relaxed);
    (h != 0).then(|| HWND(h as *mut _))
}

fn set_window_state(open: bool, visible: bool) {
    let changed = WIN_OPEN.swap(open, Ordering::Relaxed) != open;
    let changed = (WIN_VISIBLE.swap(visible, Ordering::Relaxed) != visible) || changed;
    if changed {
        app::post_status();
    }
}

/// Part of `r` inside `vp`, or None when it is fully outside.
fn clip_to(r: Rect, vp: Rect) -> Option<Rect> {
    let x0 = r.x.max(vp.x);
    let y0 = r.y.max(vp.y);
    let x1 = r.right().min(vp.right());
    let y1 = r.bottom().min(vp.bottom());
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// `X:\` of the Windows system drive.
fn system_drive_root() -> String {
    let d = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let d = d.trim_end_matches('\\');
    format!("{d}\\")
}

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
    Battery = 9,
    Input = 10,
    Privacy = 11,
}

impl Section {
    /// Display order in the macOS sidebar (matching Apple System Settings grouping).
    const SIDEBAR_ORDER: [Section; 12] = [
        Section::Network,
        Section::Appearance,
        Section::Dock,
        Section::MenuBar,
        Section::Displays,
        Section::Sound,
        Section::Focus,
        Section::Battery,
        Section::Wallpaper,
        Section::Input,
        Section::Privacy,
        Section::General,
    ];

    fn from_u8(v: u8) -> Section {
        match v {
            0 => Section::Appearance,
            1 => Section::Dock,
            2 => Section::MenuBar,
            3 => Section::Displays,
            4 => Section::Sound,
            5 => Section::Network,
            6 => Section::Focus,
            7 => Section::Wallpaper,
            8 => Section::General,
            9 => Section::Battery,
            10 => Section::Input,
            11 => Section::Privacy,
            _ => Section::Appearance,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Dock => "Desktop & Dock",
            Section::MenuBar => "Menu Bar & Island",
            Section::Displays => "Displays",
            Section::Sound => "Sound",
            Section::Network => "Wi-Fi & Network",
            Section::Focus => "Focus & Alerts",
            Section::Battery => "Battery & Power",
            Section::Wallpaper => "Wallpaper",
            Section::Input => "Keyboard & Trackpad",
            Section::Privacy => "Privacy & Security",
            Section::General => "General",
        }
    }

    fn keywords(self) -> &'static str {
        match self {
            Section::Appearance => "appearance dark light mode theme accent color colour liquid glass clear tinted opaque transparency",
            Section::Dock => "desktop dock size magnification autohide taskbar widgets traffic lights finder hidden files explorer win+e win+i settings shortcuts",
            Section::MenuBar => "menu bar dynamic island music pill clear blur clock 24h seconds battery percentage time",
            Section::Displays => "display screen brightness night shift light resolution scale cast monitor",
            Section::Sound => "sound audio volume mute speakers headphones output device",
            Section::Network => "network wifi wi-fi bluetooth airplane hotspot internet vpn proxy ethernet",
            Section::Focus => "focus do not disturb dnd notifications banners alerts",
            Section::Battery => "battery power energy saver low power charging sleep lock restart shutdown",
            Section::Wallpaper => "wallpaper background picture photo desktop",
            Section::Input => "keyboard trackpad touchpad mouse shortcuts hotkeys language typing win+e win+i spotlight",
            Section::Privacy => "privacy security defender firewall lock screen sign-in password permissions startup apps installed",
            Section::General => "general storage disk ram memory trim startup login about help config update windows",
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
            Section::Battery => '\u{E83F}',
            Section::Wallpaper => '\u{EB9F}',
            Section::Input => '\u{E962}',
            Section::Privacy => '\u{E72E}',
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
            Section::Battery => 0x34C759,
            Section::Wallpaper => 0xFF9F0A,
            Section::Input => 0x64748B,
            Section::Privacy => 0x007AFF,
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
    MinimizeDot,
    ExpandDot,
    NavBack,
    NavForward,
    SearchBox,
    ProfileCard,
    Nav(Section),
    // Appearance
    ThemeCard(ThemeMode),
    AccentDot(AccentColor),
    GlassStyleSeg(GlassAppearance),
    // Dock & Shortcuts
    DockSizeSlider,
    DockMagSlider,
    AutoHideSeg(AutoHideMode),
    ToggleHideTaskbar,
    ToggleWidgets,
    ToggleBarLights,
    ToggleWindowLights,
    ToggleKaaFinder,
    ToggleFinderHidden,
    ToggleKaaSettings,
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
    OpenWinVpn,
    OpenWinEthernet,
    // Focus
    ToggleDnd,
    ToggleBanners,
    OpenNotifCenter,
    OpenWinNotif,
    // Battery & Power
    ToggleEnergySaver,
    PowerSleep,
    PowerLock,
    PowerRestart,
    OpenWinPower,
    // Wallpaper
    WallpaperCard(usize),
    OpenWallpapersDir,
    OpenWinPersonalize,
    // Keyboard & Trackpad
    OpenWinTrackpad,
    OpenWinMouse,
    OpenWinKeyboard,
    OpenWinLanguage,
    // Privacy & Security
    OpenWinSecurity,
    OpenWinPrivacy,
    OpenWinAccounts,
    OpenWinLockScreen,
    OpenWinStartup,
    OpenWinApps,
    // General
    ToggleLaunchLogin,
    TrimMemoryNow,
    OpenAboutPc,
    OpenFinderBtn,
    OpenWinUpdate,
    OpenWinTime,
    OpenConfigToml,
    OpenWinSettings,
}

struct SettingsView {
    glass: Glass,
    open_spring: Spring,
    expanded_win: bool,
    section: Section,
    history: Vec<Section>,
    history_idx: usize,
    hover: Option<Hit>,
    /// Control under the mouse at MouseDown; a click only fires if MouseUp lands on it too.
    pressed: Option<Hit>,
    dragging: Option<DragSlider>,
    win_drag: Option<WinDrag>,
    /// Hidden by the yellow dot; state is kept and ToggleSettings restores it.
    minimized: bool,
    /// First click on "Restart PC" arms this; the second click restarts.
    restart_armed: bool,
    sidebar_scroll: f32,
    detail_scroll: f32,

    search: String,
    search_focused: bool,
    user_name: String,
    host_name: String,
    avatar_raw: Option<(u32, u32, Vec<u8>)>,
    avatar_bmp: Option<ID2D1Bitmap1>,
    avatar_loaded: bool,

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
    let w_px = (COMPACT_W * s).round() as i32;
    let h_px = (COMPACT_H * s).round() as i32;
    let x = mon.rect.left + (mon.width() - w_px) / 2;
    let y = mon.rect.top + (mon.height() - h_px) / 2;

    let glass = Glass::create_liquid_window(GlassStyle::PANEL, WIN_R * s, x, y, w_px, h_px)?;
    let view = SettingsView {
        glass,
        open_spring: Spring::bouncy(0.0),
        expanded_win: false,
        section: Section::Appearance,
        history: vec![Section::Appearance],
        history_idx: 0,
        hover: None,
        pressed: None,
        dragging: None,
        win_drag: None,
        minimized: false,
        restart_armed: false,
        sidebar_scroll: 0.0,
        detail_scroll: 0.0,
        search: String::new(),
        search_focused: false,
        user_name: power::user_name(),
        host_name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
        avatar_raw: None,
        avatar_bmp: None,
        avatar_loaded: false,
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

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: false, activatable: true, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )?;
    WIN_HWND.store(surface.hwnd.0 as isize, Ordering::Relaxed);
    Ok(surface)
}

fn query_disk_usage_gb() -> (f32, f32) {
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let root = HSTRING::from(system_drive_root());
    if unsafe { GetDiskFreeSpaceExW(&root, Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() }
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
    fn win_size(&self) -> (f32, f32) {
        if self.expanded_win {
            (EXPAND_W, EXPAND_H)
        } else {
            (COMPACT_W, COMPACT_H)
        }
    }

    fn apply_bounds(&self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let s = mon.scale;
        let (dw, dh) = self.win_size();
        let w_px = (dw * s).round().min((mon.width() - 32) as f32) as i32;
        let h_px = (dh * s).round().min((mon.height() - 64) as f32) as i32;
        let x = mon.rect.left + (mon.width() - w_px) / 2;
        let y = mon.rect.top + (mon.height() - h_px) / 2;
        let (x, y) = clamp_to_work(x, y, w_px, h_px);
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
    }

    /// After a display change: keep the current position, rescale to the
    /// monitor's DPI and pull the window back on screen.
    fn reclamp_bounds(&self, cx: &mut Ctx) {
        let (ox, oy) = cx.screen_origin();
        let mon = monitor::at(ox, oy);
        let s = mon.scale;
        let (dw, dh) = self.win_size();
        let work_w = mon.work.right - mon.work.left;
        let work_h = mon.work.bottom - mon.work.top;
        let w_px = ((dw * s).round() as i32).min(work_w - 16).max(1);
        let h_px = ((dh * s).round() as i32).min(work_h - 16).max(1);
        let (x, y) = clamp_to_work(ox, oy, w_px, h_px);
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
    }

    fn filtered_sections(&self) -> Vec<Section> {
        let q = self.search.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Section::SIDEBAR_ORDER.to_vec();
        }
        Section::SIDEBAR_ORDER
            .iter()
            .copied()
            .filter(|s| s.label().to_ascii_lowercase().contains(&q) || s.keywords().contains(&q))
            .collect()
    }

    fn navigate_to(&mut self, sec: Section, hwnd: HWND) {
        if self.section != sec {
            self.section = sec;
            self.detail_scroll = 0.0;
            self.history.truncate(self.history_idx + 1);
            self.history.push(sec);
            self.history_idx = self.history.len() - 1;
            self.restart_armed = false;
        }
        self.refresh_live(hwnd);
        self.on_section_shown(hwnd);
    }

    /// Show a section while typing in search without adding a history step
    /// per keystroke: the current history entry is replaced instead.
    fn preview_section(&mut self, sec: Section, hwnd: HWND) {
        if self.section != sec {
            self.section = sec;
            self.detail_scroll = 0.0;
            if let Some(slot) = self.history.get_mut(self.history_idx) {
                *slot = sec;
            }
            self.restart_armed = false;
            self.refresh_live(hwnd);
            self.on_section_shown(hwnd);
        }
    }

    /// Pane-specific refreshes that are too costly for every StatusChanged.
    fn on_section_shown(&mut self, hwnd: HWND) {
        match self.section {
            Section::Wallpaper => self.reload_wallpapers(hwnd),
            Section::Focus => focus::refresh(app::post_status),
            Section::Displays => brightness::refresh(),
            Section::Network => radios::refresh(),
            _ => {}
        }
    }

    /// Re-list `%APPDATA%\kaa\wallpapers`; thumbnails are regenerated if the list changed.
    fn reload_wallpapers(&mut self, hwnd: HWND) {
        let mut list = appearance::list_wallpapers();
        list.truncate(MAX_WALLPAPERS);
        let same = list.len() == self.wallpapers.len()
            && list.iter().zip(self.wallpapers.iter()).all(|(a, b)| a.path == b.path);
        if !same {
            self.wallpapers = list;
            self.wp_thumbs_bmp.clear();
            // A fresh slot, so a decoder thread still running for the old list
            // can't drop thumbnails into the wrong cards.
            self.wp_thumbs_raw = Arc::new(Mutex::new(HashMap::new()));
            self.wp_thumbs_loaded = false;
        }
        self.active_wallpaper = appearance::current_wallpaper();
        self.ensure_wallpaper_thumbs(hwnd);
    }

    fn wallpaper_rows(&self) -> usize {
        self.wallpapers.len().div_ceil(WP_COLS).max(1)
    }

    fn can_back(&self) -> bool {
        self.history_idx > 0
    }

    fn can_forward(&self) -> bool {
        self.history_idx + 1 < self.history.len()
    }

    fn ensure_wallpaper_thumbs(&mut self, hwnd: HWND) {
        if self.wp_thumbs_loaded || self.wallpapers.is_empty() {
            return;
        }
        self.wp_thumbs_loaded = true;
        let paths: Vec<(usize, PathBuf)> = self
            .wallpapers
            .iter()
            .take(MAX_WALLPAPERS)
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
                // Settings closed or the list changed: this slot is orphaned, stop early.
                if Arc::strong_count(&slot) == 1 {
                    break;
                }
                if let Some(raw) = decode_wallpaper_thumb(&p, 144, 84) {
                    if let Ok(mut g) = slot.lock() {
                        g.insert(i, raw);
                    }
                }
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_SETTINGS_THUMBS, WPARAM(0), LPARAM(0));
                CoUninitialize();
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
                self.wallpapers.truncate(MAX_WALLPAPERS);
            }
            self.active_wallpaper = appearance::current_wallpaper();
            self.ensure_wallpaper_thumbs(hwnd);
        }
    }

    fn ensure_avatar(&mut self) {
        if self.avatar_loaded {
            return;
        }
        self.avatar_loaded = true;
        if let Some(p) = appearance::user_avatar_path() {
            self.avatar_raw = decode_wallpaper_thumb(&p, 96, 96);
        }
    }

    fn open(&mut self, cx: &mut Ctx, section: Option<Section>) {
        if self.minimized {
            self.restore(cx);
        }
        let already_visible = cx.is_visible();
        if let Some(sec) = section {
            if self.section != sec {
                self.section = sec;
                self.detail_scroll = 0.0;
                if already_visible {
                    self.history.truncate(self.history_idx + 1);
                    self.history.push(sec);
                    self.history_idx = self.history.len() - 1;
                } else {
                    self.history = vec![sec];
                    self.history_idx = 0;
                }
            }
        }
        self.hover = None;
        self.pressed = None;
        self.end_slider_drag();
        if self.win_drag.take().is_some() {
            WinDrag::end();
        }
        self.ensure_avatar();
        self.refresh_live(cx.hwnd());
        // Ask the slow backends for fresh values; their listeners post StatusChanged.
        brightness::refresh();
        radios::refresh();
        focus::refresh(app::post_status);
        self.on_section_shown(cx.hwnd());

        if already_visible {
            self.glass.raise();
            cx.focus();
            cx.invalidate();
            return;
        }

        self.search.clear();
        self.search_focused = false;
        self.detail_scroll = 0.0;

        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        self.apply_bounds(cx);
        self.glass.set_opacity(1.0);
        self.glass.show();
        self.glass.raise();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
        set_window_state(true, true);
    }

    /// Yellow dot: hide but keep every bit of state, like a minimised window.
    fn minimize(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.pressed = None;
        self.end_slider_drag();
        if self.win_drag.take().is_some() {
            WinDrag::end();
        }
        self.minimized = true;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
        set_window_state(true, false);
    }

    fn restore(&mut self, cx: &mut Ctx) {
        self.minimized = false;
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);
        self.glass.set_opacity(1.0);
        self.glass.show();
        self.glass.raise();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
        set_window_state(true, true);
    }

    fn toggle_expand(&mut self, cx: &mut Ctx) {
        self.expanded_win = !self.expanded_win;
        self.detail_scroll = 0.0;
        self.sidebar_scroll = 0.0;
        self.apply_bounds(cx);
        cx.invalidate();
    }

    /// Finish a slider drag: release the mouse and persist dock changes made in memory.
    fn end_slider_drag(&mut self) {
        if let Some(drag) = self.dragging.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            if matches!(drag, DragSlider::DockSize | DragSlider::DockMag) {
                config::save_current();
            }
        }
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.pressed = None;
        self.end_slider_drag();
        if self.win_drag.take().is_some() {
            WinDrag::end();
        }
        self.minimized = false;
        self.restart_armed = false;
        cx.kill_timer(TIMER_RESTART_DISARM);
        self.search_focused = false;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
        set_window_state(false, false);
        // Release decoded thumbnails & avatar immediately on close (0 KB idle RAM!).
        self.wp_thumbs_bmp.clear();
        self.wp_thumbs_raw = Arc::new(Mutex::new(HashMap::new()));
        self.wp_thumbs_loaded = false;
        self.wallpapers.clear();
        self.wallpapers.shrink_to_fit();
        self.avatar_bmp = None;
        self.avatar_raw = None;
        self.avatar_loaded = false;
        self.audio_devices.clear();
        self.audio_devices.shrink_to_fit();
        gfx::trim_memory();
    }

    fn close_dot_rect(&self) -> Rect {
        Rect::new(14.0, 14.0, 16.0, 16.0)
    }

    fn minimize_dot_rect(&self) -> Rect {
        Rect::new(34.0, 14.0, 16.0, 16.0)
    }

    fn expand_dot_rect(&self) -> Rect {
        Rect::new(54.0, 14.0, 16.0, 16.0)
    }

    fn nav_back_rect(&self) -> Rect {
        Rect::new(SIDEBAR_W + 16.0, 13.0, 26.0, 26.0)
    }

    fn nav_fwd_rect(&self) -> Rect {
        Rect::new(SIDEBAR_W + 44.0, 13.0, 26.0, 26.0)
    }

    fn search_box_rect(&self) -> Rect {
        Rect::new(12.0, 44.0, SIDEBAR_W - 24.0, 26.0)
    }

    fn profile_card_rect(&self) -> Rect {
        Rect::new(12.0, 78.0, SIDEBAR_W - 24.0, 48.0)
    }

    fn sidebar_viewport(&self, win_h: f32) -> Rect {
        Rect::new(0.0, SIDEBAR_TOP, SIDEBAR_W, (win_h - SIDEBAR_TOP - SIDEBAR_FOOTER_H).max(60.0))
    }

    fn sidebar_max_scroll(&self, win_h: f32) -> f32 {
        let count = self.filtered_sections().len();
        let total = count as f32 * (SIDEBAR_ROW_H + 2.0) + 6.0;
        let vis = self.sidebar_viewport(win_h).h;
        (total - vis).max(0.0)
    }

    fn sidebar_item_rect(&self, idx: usize) -> Rect {
        Rect::new(12.0, SIDEBAR_TOP + idx as f32 * (SIDEBAR_ROW_H + 2.0) - self.sidebar_scroll, SIDEBAR_W - 24.0, SIDEBAR_ROW_H)
    }

    fn detail_viewport(&self, win_w: f32, win_h: f32) -> Rect {
        Rect::new(SIDEBAR_W + 1.0, DETAIL_TOP, win_w - SIDEBAR_W - 1.0, (win_h - DETAIL_TOP - 8.0).max(100.0))
    }

    fn content_area(&self, win_w: f32, win_h: f32) -> Rect {
        Rect::new(SIDEBAR_W + 22.0, DETAIL_TOP + 6.0 - self.detail_scroll, win_w - SIDEBAR_W - 44.0, win_h - DETAIL_TOP - 22.0)
    }

    fn detail_content_height(&self) -> f32 {
        match self.section {
            Section::Appearance => 380.0,
            Section::Dock => 552.0,
            Section::MenuBar => 310.0,
            Section::Displays => 320.0,
            Section::Sound => 220.0 + (self.audio_devices.len().min(6).max(1) as f32) * 34.0 + 70.0,
            Section::Network => 310.0,
            Section::Focus => 210.0,
            Section::Battery => 340.0,
            Section::Wallpaper => self.wallpaper_rows() as f32 * (WP_CARD_H + WP_GAP) + 60.0,
            Section::Input => 410.0,
            Section::Privacy => 340.0,
            Section::General => 555.0,
        }
    }

    fn detail_max_scroll(&self, win_h: f32) -> f32 {
        let vis = (win_h - DETAIL_TOP - 22.0).max(100.0);
        (self.detail_content_height() - vis).max(0.0)
    }

    fn hits(&self, win_w: f32, win_h: f32) -> Vec<(Hit, Rect)> {
        let mut out = Vec::new();
        out.push((Hit::CloseDot, self.close_dot_rect()));
        out.push((Hit::MinimizeDot, self.minimize_dot_rect()));
        out.push((Hit::ExpandDot, self.expand_dot_rect()));
        out.push((Hit::NavBack, self.nav_back_rect()));
        out.push((Hit::NavForward, self.nav_fwd_rect()));
        out.push((Hit::SearchBox, self.search_box_rect()));
        out.push((Hit::ProfileCard, self.profile_card_rect()));

        let sb_vp = self.sidebar_viewport(win_h);
        for (i, sec) in self.filtered_sections().into_iter().enumerate() {
            if let Some(r) = clip_to(self.sidebar_item_rect(i), sb_vp) {
                out.push((Hit::Nav(sec), r));
            }
        }

        let det_vp = self.detail_viewport(win_w, win_h);
        let area = self.content_area(win_w, win_h);
        let x = area.x;
        let w = area.w;
        let mut y = area.y;

        let mut push_det = |h: Hit, r: Rect| {
            if let Some(r) = clip_to(r, det_vp) {
                out.push((h, r));
            }
        };

        match self.section {
            Section::Appearance => {
                let card_y = y + 24.0;
                let gap = 14.0;
                let cw = (w - gap * 2.0) / 3.0;
                for (i, m) in [ThemeMode::Auto, ThemeMode::Light, ThemeMode::Dark].iter().enumerate() {
                    push_det(Hit::ThemeCard(*m), Rect::new(x + i as f32 * (cw + gap), card_y, cw, 112.0));
                }
                y = card_y + 128.0;

                let dot_y = y + 36.0;
                let step = 38.0;
                for (i, acc) in AccentColor::ALL.iter().enumerate() {
                    push_det(Hit::AccentDot(*acc), Rect::new(x + 14.0 + i as f32 * step, dot_y, 28.0, 28.0));
                }
                y += 88.0;

                let seg_y = y + 36.0;
                let seg_w = (w - 28.0 - 16.0) / 3.0;
                for (i, g) in [GlassAppearance::Clear, GlassAppearance::Tinted, GlassAppearance::Opaque].iter().enumerate() {
                    push_det(
                        Hit::GlassStyleSeg(*g),
                        Rect::new(x + 14.0 + i as f32 * (seg_w + 8.0), seg_y, seg_w, 34.0),
                    );
                }
            }
            Section::Dock => {
                push_det(Hit::DockSizeSlider, Rect::new(x + 14.0, y + 32.0, w - 28.0, 24.0));
                push_det(Hit::DockMagSlider, Rect::new(x + 14.0, y + 86.0, w - 28.0, 24.0));
                y += 126.0;

                let seg_w = (w - 28.0 - 16.0) / 3.0;
                for (i, m) in [AutoHideMode::Intelligent, AutoHideMode::Always, AutoHideMode::Never].iter().enumerate() {
                    push_det(
                        Hit::AutoHideSeg(*m),
                        Rect::new(x + 14.0 + i as f32 * (seg_w + 8.0), y + 32.0, seg_w, 28.0),
                    );
                }
                y += 78.0;

                for (i, h) in [
                    Hit::ToggleHideTaskbar,
                    Hit::ToggleWidgets,
                    Hit::ToggleBarLights,
                    Hit::ToggleWindowLights,
                    Hit::ToggleKaaFinder,
                    Hit::ToggleFinderHidden,
                    Hit::ToggleKaaSettings,
                ]
                .into_iter()
                .enumerate()
                {
                    push_det(h, Rect::new(x, y + i as f32 * 44.0, w, 44.0));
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
                    push_det(h, Rect::new(x, y + i as f32 * 48.0, w, 48.0));
                }
            }
            Section::Displays => {
                if !self.brightness_unsupported {
                    push_det(Hit::BrightnessSlider, Rect::new(x + 14.0, y + 38.0, w - 28.0, 24.0));
                }
                y += 86.0;
                push_det(Hit::ToggleNightShift, Rect::new(x, y, w, 54.0));
                y += 174.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::OpenWinDisplay, Rect::new(x, y, bw, 36.0));
                push_det(Hit::OpenWinCast, Rect::new(x + bw + 12.0, y, bw, 36.0));
            }
            Section::Sound => {
                if self.volume.is_some() {
                    push_det(Hit::VolumeSlider, Rect::new(x + 14.0, y + 38.0, w - 28.0, 24.0));
                }
                y += 86.0;
                push_det(Hit::ToggleMute, Rect::new(x, y, w, 48.0));
                y += 62.0;
                let dev_y = y + 32.0;
                let count = self.audio_devices.len().min(6);
                for i in 0..count {
                    push_det(Hit::AudioDev(i), Rect::new(x + 8.0, dev_y + i as f32 * 34.0, w - 16.0, 30.0));
                }
                let btn_y = y + 36.0 + (count.max(1) as f32) * 34.0 + 20.0;
                push_det(Hit::OpenWinSound, Rect::new(x, btn_y, 220.0, 34.0));
            }
            Section::Network => {
                push_det(Hit::ToggleWifi, Rect::new(x, y, w, 52.0));
                push_det(Hit::ToggleBluetooth, Rect::new(x, y + 52.0, w, 52.0));
                push_det(Hit::ToggleAirplane, Rect::new(x, y + 104.0, w, 52.0));
                let btn_y = y + 174.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::OpenHotspotSettings, Rect::new(x, btn_y, bw, 36.0));
                push_det(Hit::OpenBluetoothSettings, Rect::new(x + bw + 12.0, btn_y, bw, 36.0));
                push_det(Hit::OpenWinVpn, Rect::new(x, btn_y + 46.0, bw, 36.0));
                push_det(Hit::OpenWinEthernet, Rect::new(x + bw + 12.0, btn_y + 46.0, bw, 36.0));
            }
            Section::Focus => {
                push_det(Hit::ToggleDnd, Rect::new(x, y, w, 54.0));
                push_det(Hit::ToggleBanners, Rect::new(x, y + 54.0, w, 54.0));
                let btn_y = y + 128.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::OpenNotifCenter, Rect::new(x, btn_y, bw, 36.0));
                push_det(Hit::OpenWinNotif, Rect::new(x + bw + 12.0, btn_y, bw, 36.0));
            }
            Section::Battery => {
                y += 108.0; // Battery status hero card
                push_det(Hit::ToggleEnergySaver, Rect::new(x, y, w, 54.0));
                y += 72.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::PowerSleep, Rect::new(x, y, bw, 36.0));
                push_det(Hit::PowerLock, Rect::new(x + bw + 12.0, y, bw, 36.0));
                push_det(Hit::PowerRestart, Rect::new(x, y + 46.0, bw, 36.0));
                push_det(Hit::OpenWinPower, Rect::new(x + bw + 12.0, y + 46.0, bw, 36.0));
            }
            Section::Wallpaper => {
                let cw = (w - WP_GAP * (WP_COLS as f32 - 1.0)) / WP_COLS as f32;
                if !self.wallpapers.is_empty() {
                    for i in 0..self.wallpapers.len() {
                        let col = (i % WP_COLS) as f32;
                        let row = (i / WP_COLS) as f32;
                        push_det(
                            Hit::WallpaperCard(i),
                            Rect::new(x + col * (cw + WP_GAP), y + row * (WP_CARD_H + WP_GAP), cw, WP_CARD_H),
                        );
                    }
                }
                let btn_y = y + self.wallpaper_grid_h() + 8.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::OpenWallpapersDir, Rect::new(x, btn_y, bw, 34.0));
                push_det(Hit::OpenWinPersonalize, Rect::new(x + bw + 12.0, btn_y, bw, 34.0));
            }
            Section::Input => {
                // Shortcuts card (216px) + toggle card (88px) + 2x2 action links
                let tog_y = y + 228.0;
                push_det(Hit::ToggleKaaFinder, Rect::new(x, tog_y, w, 44.0));
                push_det(Hit::ToggleKaaSettings, Rect::new(x, tog_y + 44.0, w, 44.0));
                let btn_y = tog_y + 102.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::OpenWinTrackpad, Rect::new(x, btn_y, bw, 36.0));
                push_det(Hit::OpenWinMouse, Rect::new(x + bw + 12.0, btn_y, bw, 36.0));
                push_det(Hit::OpenWinKeyboard, Rect::new(x, btn_y + 46.0, bw, 36.0));
                push_det(Hit::OpenWinLanguage, Rect::new(x + bw + 12.0, btn_y + 46.0, bw, 36.0));
            }
            Section::Privacy => {
                // Hero card (76px) + 3x2 quick links
                let btn_y = y + 90.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::OpenWinSecurity, Rect::new(x, btn_y, bw, 38.0));
                push_det(Hit::OpenWinPrivacy, Rect::new(x + bw + 12.0, btn_y, bw, 38.0));
                push_det(Hit::OpenWinAccounts, Rect::new(x, btn_y + 48.0, bw, 38.0));
                push_det(Hit::OpenWinLockScreen, Rect::new(x + bw + 12.0, btn_y + 48.0, bw, 38.0));
                push_det(Hit::OpenWinStartup, Rect::new(x, btn_y + 96.0, bw, 38.0));
                push_det(Hit::OpenWinApps, Rect::new(x + bw + 12.0, btn_y + 96.0, bw, 38.0));
            }
            Section::General => {
                // Account card (68) + Storage card (74) + RAM card (66) + Toggles (100) + 3x2 action buttons
                push_det(Hit::OpenWinAccounts, Rect::new(x + w - 110.0, y + 18.0, 96.0, 30.0));
                let st_y = y + 78.0;
                let ram_y = st_y + 84.0;
                push_det(Hit::TrimMemoryNow, Rect::new(x + w - 124.0, ram_y + 17.0, 110.0, 30.0));
                let tog_y = ram_y + 76.0;
                push_det(Hit::ToggleLaunchLogin, Rect::new(x, tog_y, w, 50.0));
                push_det(Hit::ToggleEnergySaver, Rect::new(x, tog_y + 50.0, w, 50.0));
                let btn_y = tog_y + 114.0;
                let bw = (w - 12.0) / 2.0;
                push_det(Hit::OpenAboutPc, Rect::new(x, btn_y, bw, 34.0));
                push_det(Hit::OpenFinderBtn, Rect::new(x + bw + 12.0, btn_y, bw, 34.0));
                push_det(Hit::OpenWinUpdate, Rect::new(x, btn_y + 42.0, bw, 34.0));
                push_det(Hit::OpenWinTime, Rect::new(x + bw + 12.0, btn_y + 42.0, bw, 34.0));
                push_det(Hit::OpenConfigToml, Rect::new(x, btn_y + 84.0, bw, 34.0));
                push_det(Hit::OpenWinSettings, Rect::new(x + bw + 12.0, btn_y + 84.0, bw, 34.0));
            }
        }
        out
    }

    /// Height of the wallpaper grid (or the "none found" card).
    fn wallpaper_grid_h(&self) -> f32 {
        if self.wallpapers.is_empty() {
            108.0
        } else {
            self.wallpaper_rows() as f32 * (WP_CARD_H + WP_GAP)
        }
    }

    fn hit_test(&self, win_w: f32, win_h: f32, x: f32, y: f32) -> Option<Hit> {
        for (h, r) in self.hits(win_w, win_h) {
            if r.contains(x, y) {
                return Some(h);
            }
        }
        None
    }

    fn apply_slider(&mut self, cx: &mut Ctx, drag: DragSlider, mx: f32) {
        let (win_w, win_h) = cx.size();
        let area = self.content_area(win_w, win_h);
        let track_x = area.x + 14.0;
        let track_w = area.w - 28.0;
        let frac = ((mx - track_x - 12.0) / (track_w - 24.0)).clamp(0.0, 1.0);
        match drag {
            // Dock sliders change memory only while dragging; MouseUp saves once.
            DragSlider::DockSize => {
                let sz = (32.0 + frac * 32.0).round();
                if (sz - self.cfg.dock.icon_size).abs() < 0.5 {
                    return;
                }
                self.cfg = config::update_memory(|c| {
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
                if (mag - self.cfg.dock.magnified_size).abs() < 0.5 {
                    return;
                }
                self.cfg = config::update_memory(|c| c.dock.magnified_size = mag);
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

    fn paint_avatar(&self, p: &mut Painter, av: Rect, font_sz: f32, t: f32) {
        let rad = av.w / 2.0;
        if let Some(bmp) = &self.avatar_bmp {
            if p.push_rrect_clip(av, rad) {
                p.image(bmp, av, t);
                p.pop_rrect_clip();
            }
            p.stroke_circle(av.cx(), av.cy(), rad - 0.5, 1.0, Color::WHITE.alpha(0.38 * t));
        } else {
            let accent = theme::accent();
            p.fill_rrect_grad(
                av,
                rad,
                (av.x, av.y),
                (av.right(), av.bottom()),
                &[(0.0, accent.lerp(Color::WHITE, 0.25).alpha(t)), (1.0, Color::hex(0x7B5CFF).alpha(t))],
            );
            let initial = self.user_name.chars().next().unwrap_or('U').to_ascii_uppercase().to_string();
            p.text(&initial, av, Font::display_semibold(font_sz), Color::WHITE.alpha(t), Align::Center);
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
        // Upload user profile photo & lazily-decoded wallpaper thumbnails onto the GPU.
        if let Some((aw, ah, px)) = self.avatar_raw.take() {
            if let Ok(bmp) = gfx::bitmap_from_bgra(p.ctx, aw, ah, &px) {
                self.avatar_bmp = Some(bmp);
            }
        }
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

        let (win_w, win_h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -10.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        let dark = theme::is_dark();
        let accent = theme::accent();
        let accent_ink = theme::accent_ink().mul_alpha(t);
        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let div_c = theme::divider().mul_alpha(t);

        // Main Crystal Liquid Glass shell
        p.draw_liquid_glass(Rect::new(0.0, 0.0, win_w, win_h), WIN_R, t, 0.36);

        // Left sidebar frosted tint + separator
        let sb_bg = if dark { Color::BLACK.alpha(0.16 * t) } else { Color::WHITE.alpha(0.28 * t) };
        if p.push_rrect_clip(Rect::new(0.0, 0.0, win_w, win_h), WIN_R) {
            p.fill_rect(Rect::new(0.0, 0.0, SIDEBAR_W, win_h), sb_bg);
            p.pop_rrect_clip();
        }
        p.line(SIDEBAR_W, 10.0, SIDEBAR_W, win_h - 10.0, 0.9, div_c);

        // Top-left macOS traffic lights (Red Close + Yellow + Green Expand)
        let cy = 22.0 + dy;
        let close_hov = self.hover == Some(Hit::CloseDot);
        let min_hov = self.hover == Some(Hit::MinimizeDot);
        let exp_hov = self.hover == Some(Hit::ExpandDot);
        p.fill_circle(22.0, cy, 6.0, Color::hex(0xFF5F57).alpha(t));
        p.stroke_circle(22.0, cy, 5.7, 0.75, Color::hex(0xE0443E).alpha(0.85 * t));
        if close_hov {
            p.line(19.4, cy - 2.6, 24.6, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
            p.line(24.6, cy - 2.6, 19.4, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
        }
        p.fill_circle(42.0, cy, 6.0, Color::hex(0xFEBC2E).alpha(t));
        p.stroke_circle(42.0, cy, 5.7, 0.75, Color::hex(0xDEA123).alpha(0.85 * t));
        if min_hov {
            p.line(39.4, cy, 44.6, cy, 1.35, Color::hex(0x5A3A00).alpha(t));
        }
        p.fill_circle(62.0, cy, 6.0, Color::hex(0x28C840).alpha(t));
        p.stroke_circle(62.0, cy, 5.7, 0.75, Color::hex(0x1AAB29).alpha(0.85 * t));
        if exp_hov {
            p.line(59.4, cy, 64.6, cy, 1.35, Color::hex(0x004D00).alpha(t));
            p.line(62.0, cy - 2.6, 62.0, cy + 2.6, 1.35, Color::hex(0x004D00).alpha(t));
        }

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

        // Sidebar Apple-style User Account Card (real Windows profile photo, clickable -> General)
        let prof = shift(self.profile_card_rect());
        let prof_hov = self.hover == Some(Hit::ProfileCard);
        p.fill_rrect(prof, 11.0, if prof_hov { theme::hover_fill().mul_alpha(t) } else { theme::pill_idle().mul_alpha(t) });
        let av = Rect::new(prof.x + 7.0, prof.cy() - 17.0, 34.0, 34.0);
        self.paint_avatar(p, av, 14.5, t);
        let ptx = av.right() + 9.0;
        let ptw = (prof.right() - ptx - 8.0).max(20.0);
        p.push_clip(Rect::new(ptx, prof.y + 6.0, ptw, 18.0));
        p.text(&self.user_name, Rect::new(ptx, prof.y + 6.0, ptw, 18.0), Font::display_semibold(12.5), ink, Align::Left);
        p.pop_clip();
        p.push_clip(Rect::new(ptx, prof.y + 24.0, ptw, 15.0));
        p.text(&self.host_name, Rect::new(ptx, prof.y + 24.0, ptw, 15.0), Font::ui(10.0), dim, Align::Left);
        p.pop_clip();

        // Top detail header: Back/Forward arrows + Active Section Title
        let back_r = shift(self.nav_back_rect());
        let fwd_r = shift(self.nav_fwd_rect());
        if self.hover == Some(Hit::NavBack) && self.can_back() {
            p.fill_rrect(back_r, 7.0, theme::hover_fill().mul_alpha(t));
        }
        if self.hover == Some(Hit::NavForward) && self.can_forward() {
            p.fill_rrect(fwd_r, 7.0, theme::hover_fill().mul_alpha(t));
        }
        p.icon('\u{E76B}', back_r, 11.5, if self.can_back() { ink } else { muted });
        p.icon('\u{E76C}', fwd_r, 11.5, if self.can_forward() { ink } else { muted });

        p.text(
            self.section.label(),
            Rect::new(SIDEBAR_W + 80.0, 14.0 + dy, win_w - SIDEBAR_W - 180.0, 26.0),
            Font::display_semibold(16.0),
            ink,
            Align::Left,
        );
        if config::load_failed() {
            // config.toml has a syntax error: say so, since changes are not being saved.
            p.text(
                "config.toml has an error · changes not saved",
                Rect::new(win_w - 300.0, 16.0 + dy, 278.0, 22.0),
                Font::display_medium(11.0),
                theme::APPLE_RED.alpha(t),
                Align::Right,
            );
        } else {
            p.text(
                "System Settings",
                Rect::new(win_w - 134.0, 16.0 + dy, 112.0, 22.0),
                Font::display_medium(11.5),
                muted,
                Align::Right,
            );
        }
        p.line(SIDEBAR_W + 14.0, DETAIL_TOP - 2.0 + dy, win_w - 14.0, DETAIL_TOP - 2.0 + dy, 0.75, div_c);

        // Scrollable Sidebar navigation items (filtered by search!)
        let sb_vp = shift(self.sidebar_viewport(win_h));
        p.push_clip(sb_vp);
        let sections = self.filtered_sections();
        if sections.is_empty() {
            p.text(
                "No Results",
                Rect::new(12.0, sb_vp.y + 8.0, SIDEBAR_W - 24.0, 28.0),
                Font::display_medium(12.0),
                muted,
                Align::Center,
            );
        }
        for (i, sec) in sections.into_iter().enumerate() {
            let r = shift(self.sidebar_item_rect(i));
            if r.bottom() < sb_vp.y || r.y > sb_vp.bottom() {
                continue;
            }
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
                if active { Font::display_semibold(12.2) } else { Font::display_medium(12.2) },
                if active { accent_ink } else { ink },
                Align::Left,
            );
        }
        p.pop_clip();

        // Sidebar scrollbar thumb if scrollable
        let sb_max = self.sidebar_max_scroll(win_h);
        if sb_max > 1.0 {
            let frac = (self.sidebar_scroll / sb_max).clamp(0.0, 1.0);
            let th = (sb_vp.h * 0.55).max(28.0);
            let ty = sb_vp.y + frac * (sb_vp.h - th);
            p.fill_rrect(Rect::new(SIDEBAR_W - 5.0, ty, 3.0, th), 1.5, muted);
        }

        // Sidebar version + live RAM footer
        p.text(
            &format!("kaa v{}  ·  {:.0} MB", env!("CARGO_PKG_VERSION"), self.ram_priv_mb),
            Rect::new(16.0, win_h - 24.0 + dy, SIDEBAR_W - 32.0, 16.0),
            Font::ui(10.0),
            muted,
            Align::Left,
        );

        // -------------------------------------------------------- Detail Pane Content (clipped & scrollable!)
        let det_vp = shift(self.detail_viewport(win_w, win_h));
        p.push_clip(det_vp);

        let area = shift(self.content_area(win_w, win_h));
        let x = area.x;
        let w = area.w;
        let mut y = area.y;

        match self.section {
            Section::Appearance => {
                p.text("APPEARANCE", Rect::new(x + 4.0, y, 200.0, 18.0), Font::display_semibold(10.5), dim, Align::Left);
                let card_y = y + 24.0;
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
                        p.fill_circle(dr.cx(), dr.cy(), 3.6, accent_ink.mul_alpha(0.95));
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
                    p.text(lbl, sr, Font::display_semibold(12.0), if sel { accent_ink } else { ink }, Align::Center);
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
                    p.text(lbl, sr, Font::display_semibold(11.5), if sel { accent_ink } else { ink }, Align::Center);
                }
                y += 78.0;

                let c3 = Rect::new(x, y, w, 308.0);
                p.draw_glass_card(c3, 16.0, t, None);
                self.paint_toggle_row(p, Rect::new(x, y, w, 44.0), "Hide Windows Taskbar", "Keep Windows taskbar tucked away while kaa runs", self.cfg.dock.hide_taskbar, self.hover == Some(Hit::ToggleHideTaskbar), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 44.0, w, 44.0), "Desktop Widgets", "Show Liquid Glass Weather, Clock, Calendar, System & Shortcuts", self.cfg.widgets.enabled, self.hover == Some(Hit::ToggleWidgets), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 88.0, w, 44.0), "Menu Bar Traffic Lights", "Show Close / Minimize / Zoom dots in the top menu bar", self.cfg.bar.traffic_lights, self.hover == Some(Hit::ToggleBarLights), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 132.0, w, 44.0), "Per-Window Traffic Lights", "Draw macOS traffic lights over open window titlebar buttons", self.cfg.bar.window_lights, self.hover == Some(Hit::ToggleWindowLights), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 176.0, w, 44.0), "macOS Finder (Dock & Win+E)", "Use kaa Liquid Glass Finder for Dock, Win+E, Go Menu & Spotlight", self.cfg.finder.use_for_shortcuts, self.hover == Some(Hit::ToggleKaaFinder), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 220.0, w, 44.0), "Show Hidden Files in Finder", "Display dotfiles and hidden Windows files inside kaa Finder", self.cfg.finder.show_hidden, self.hover == Some(Hit::ToggleFinderHidden), t, true);
                self.paint_toggle_row(p, Rect::new(x, y + 264.0, w, 44.0), "macOS System Settings (Dock & Win+I)", "Use kaa System Settings for Dock gear icon, Win+I & Spotlight", self.cfg.settings.use_for_shortcuts, self.hover == Some(Hit::ToggleKaaSettings), t, false);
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
                let btn_y = y + list_h + 12.0;
                self.paint_action_btn(p, Rect::new(x, btn_y, 220.0, 34.0), '\u{E767}', "Windows Sound Settings ↗", self.hover == Some(Hit::OpenWinSound), t);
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
                self.paint_action_btn(p, Rect::new(x, btn_y + 46.0, bw, 36.0), '\u{E705}', "VPN & Proxy ↗", self.hover == Some(Hit::OpenWinVpn), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y + 46.0, bw, 36.0), '\u{E839}', "Ethernet & Adapters ↗", self.hover == Some(Hit::OpenWinEthernet), t);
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

            Section::Battery => {
                // Hero live Battery Level card (macOS Battery pane style)
                let hero = Rect::new(x, y, w, 96.0);
                p.draw_glass_card(hero, 16.0, t, None);
                let (pct, charging, status_str) = match self.battery {
                    Some(b) => {
                        let st = if b.charging {
                            "Charging · Power Adapter Connected".to_string()
                        } else if b.on_ac {
                            "Fully Charged · Power Adapter".to_string()
                        } else if b.saver {
                            "On Battery · Energy Saver Active".to_string()
                        } else {
                            "On Battery Power".to_string()
                        };
                        (b.percent as f32, b.charging, st)
                    }
                    None => (100.0, false, "AC Power (Desktop / No Battery)".to_string()),
                };
                p.text("Battery Health & Charge", Rect::new(x + 14.0, y + 12.0, 240.0, 18.0), Font::display_semibold(13.0), ink, Align::Left);
                p.text(
                    &format!("{:.0}%{}", pct, if charging { " ⚡" } else { "" }),
                    Rect::new(x + w - 120.0, y + 10.0, 106.0, 22.0),
                    Font::display_semibold(16.0),
                    if pct <= 20.0 && !charging {
                        theme::APPLE_RED.alpha(t)
                    } else if dark {
                        theme::APPLE_GREEN.alpha(t)
                    } else {
                        // Darker green stays readable on light glass.
                        Color::hex(0x1E8E3E).alpha(t)
                    },
                    Align::Right,
                );
                p.text(&status_str, Rect::new(x + 14.0, y + 32.0, w - 28.0, 16.0), Font::ui(11.5), dim, Align::Left);

                let bar = Rect::new(x + 14.0, y + 60.0, w - 28.0, 18.0);
                p.fill_rrect(bar, 9.0, theme::trough_fill().mul_alpha(t));
                let fill_w = (bar.w * (pct / 100.0).clamp(0.03, 1.0)).max(18.0);
                let (c0, c1) = if pct <= 20.0 && !charging {
                    (Color::hex(0xFF453A), Color::hex(0xFF9F0A))
                } else if self.energy_saver {
                    (Color::hex(0xFFD60A), Color::hex(0xFF9F0A))
                } else {
                    (Color::hex(0x30D158), Color::hex(0x34C759))
                };
                p.fill_rrect_grad(
                    Rect::new(bar.x, bar.y, fill_w, bar.h),
                    9.0,
                    (bar.x, bar.y),
                    (bar.x + fill_w, bar.y),
                    &[(0.0, c0.alpha(t)), (1.0, c1.alpha(t))],
                );
                y += 108.0;

                // Energy Saver card
                let c2 = Rect::new(x, y, w, 54.0);
                p.draw_glass_card(c2, 16.0, t, if self.energy_saver { Some(theme::APPLE_ORANGE) } else { None });
                self.paint_toggle_row(p, c2, "Low Power Mode (Energy Saver)", "Reduce CPU boost & background activity to extend battery life", self.energy_saver, self.hover == Some(Hit::ToggleEnergySaver), t, false);
                y += 72.0;

                // Quick Power Actions
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, y, bw, 36.0), '\u{E708}', "Sleep PC Now", self.hover == Some(Hit::PowerSleep), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y, bw, 36.0), '\u{E72E}', "Lock Screen", self.hover == Some(Hit::PowerLock), t);
                let restart_lbl = if self.restart_armed { "Click Again to Restart" } else { "Restart PC" };
                self.paint_action_btn(p, Rect::new(x, y + 46.0, bw, 36.0), '\u{E777}', restart_lbl, self.hover == Some(Hit::PowerRestart) || self.restart_armed, t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y + 46.0, bw, 36.0), '\u{E83F}', "Power & Battery ↗", self.hover == Some(Hit::OpenWinPower), t);
            }

            Section::Wallpaper => {
                if self.wallpapers.is_empty() {
                    let c = Rect::new(x, y, w, 100.0);
                    p.draw_glass_card(c, 16.0, t, None);
                    p.text("No wallpapers found in %APPDATA%\\kaa\\wallpapers", c, Font::ui(12.5), dim, Align::Center);
                } else {
                    let cw = (w - WP_GAP * (WP_COLS as f32 - 1.0)) / WP_COLS as f32;
                    for (i, wp) in self.wallpapers.iter().enumerate() {
                        let col = (i % WP_COLS) as f32;
                        let row = (i / WP_COLS) as f32;
                        let r = Rect::new(x + col * (cw + WP_GAP), y + row * (WP_CARD_H + WP_GAP), cw, WP_CARD_H);
                        if r.bottom() < det_vp.y || r.y > det_vp.bottom() {
                            continue;
                        }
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
                            p.icon('\u{E73E}', Rect::new(r.right() - 22.0, r.y + 6.0, 16.0, 16.0), 9.5, accent_ink);
                        }
                        let tr = Rect::new(r.x + 8.0, r.bottom() - 22.0, r.w - 16.0, 18.0);
                        p.push_clip(tr);
                        p.text_shadow(&wp.name, tr, Font::display_semibold(11.0), Color::WHITE.alpha(t), Align::Left);
                        p.pop_clip();
                    }
                }
                let btn_y = y + self.wallpaper_grid_h() + 8.0;
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, btn_y, bw, 34.0), '\u{E8B7}', "Open in Finder", self.hover == Some(Hit::OpenWallpapersDir), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y, bw, 34.0), '\u{EB9F}', "Windows Background ↗", self.hover == Some(Hit::OpenWinPersonalize), t);
            }

            Section::Input => {
                // macOS Shortcuts Reference Card
                let card = Rect::new(x, y, w, 216.0);
                p.draw_glass_card(card, 16.0, t, None);
                p.text("kaa macOS Keyboard Shortcuts", Rect::new(x + 14.0, y + 12.0, 300.0, 18.0), Font::display_semibold(13.0), ink, Align::Left);
                const KEYS: [(&str, &str); 5] = [
                    ("Spotlight Search & Quick Apps", "Win  /  Alt+Space"),
                    ("macOS Liquid Glass Finder", "Win + E"),
                    ("macOS System Settings", "Win + I"),
                    ("Genie Minimize Active Window", "Win + Down"),
                    ("Quick Scroll Volume (Dynamic Island)", "Scroll over Pill"),
                ];
                for (i, (desc, combo)) in KEYS.iter().enumerate() {
                    let ry = y + 40.0 + i as f32 * 34.0;
                    p.text(desc, Rect::new(x + 16.0, ry, w - 180.0, 26.0), Font::ui(12.0), sub, Align::Left);
                    let badge = Rect::new(x + w - 156.0, ry + 2.0, 142.0, 22.0);
                    p.fill_rrect(badge, 7.0, theme::trough_fill().mul_alpha(t));
                    p.stroke_rrect(badge, 7.0, 0.75, div_c);
                    p.text(combo, badge, Font::display_semibold(11.0), ink, Align::Center);
                    if i + 1 < KEYS.len() {
                        p.line(x + 14.0, ry + 31.0, x + w - 14.0, ry + 31.0, 0.7, div_c);
                    }
                }
                let tog_y = y + 228.0;
                let tc = Rect::new(x, tog_y, w, 88.0);
                p.draw_glass_card(tc, 16.0, t, None);
                self.paint_toggle_row(p, Rect::new(x, tog_y, w, 44.0), "Intercept Win+E for macOS Finder", "Open kaa Finder instead of Windows Explorer on Win+E", self.cfg.finder.use_for_shortcuts, self.hover == Some(Hit::ToggleKaaFinder), t, true);
                self.paint_toggle_row(p, Rect::new(x, tog_y + 44.0, w, 44.0), "Intercept Win+I for System Settings", "Open kaa System Settings instead of Windows Settings on Win+I", self.cfg.settings.use_for_shortcuts, self.hover == Some(Hit::ToggleKaaSettings), t, false);

                let btn_y = tog_y + 102.0;
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, btn_y, bw, 36.0), '\u{E962}', "Trackpad Gestures ↗", self.hover == Some(Hit::OpenWinTrackpad), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y, bw, 36.0), '\u{E962}', "Mouse Speed & Scroll ↗", self.hover == Some(Hit::OpenWinMouse), t);
                self.paint_action_btn(p, Rect::new(x, btn_y + 46.0, bw, 36.0), '\u{E765}', "Keyboard & Typing ↗", self.hover == Some(Hit::OpenWinKeyboard), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y + 46.0, bw, 36.0), '\u{F2B7}', "Language & Region ↗", self.hover == Some(Hit::OpenWinLanguage), t);
            }

            Section::Privacy => {
                let hero = Rect::new(x, y, w, 76.0);
                p.draw_glass_card(hero, 16.0, t, None);
                p.icon('\u{E72E}', Rect::new(x + 14.0, y + 18.0, 38.0, 38.0), 22.0, theme::APPLE_BLUE.alpha(t));
                p.text("Windows Security & Privacy", Rect::new(x + 62.0, y + 16.0, w - 80.0, 20.0), Font::display_semibold(13.5), ink, Align::Left);
                p.text("Manage Microsoft Defender, app permissions, sign-in PIN, and startup programs.", Rect::new(x + 62.0, y + 38.0, w - 80.0, 18.0), Font::ui(11.5), dim, Align::Left);

                let btn_y = y + 90.0;
                let bw = (w - 12.0) / 2.0;
                self.paint_action_btn(p, Rect::new(x, btn_y, bw, 38.0), '\u{EA18}', "Windows Security ↗", self.hover == Some(Hit::OpenWinSecurity), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y, bw, 38.0), '\u{E72E}', "App Permissions ↗", self.hover == Some(Hit::OpenWinPrivacy), t);
                self.paint_action_btn(p, Rect::new(x, btn_y + 48.0, bw, 38.0), '\u{E77B}', "Accounts & Sign-in ↗", self.hover == Some(Hit::OpenWinAccounts), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y + 48.0, bw, 38.0), '\u{EE3F}', "Lock Screen ↗", self.hover == Some(Hit::OpenWinLockScreen), t);
                self.paint_action_btn(p, Rect::new(x, btn_y + 96.0, bw, 38.0), '\u{E71D}', "Startup Apps ↗", self.hover == Some(Hit::OpenWinStartup), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, btn_y + 96.0, bw, 38.0), '\u{E74C}', "Installed Apps ↗", self.hover == Some(Hit::OpenWinApps), t);
            }

            Section::General => {
                // 0. Apple-style User Account & Device Card (with real Windows profile photo!)
                let acct_card = Rect::new(x, y, w, 68.0);
                p.draw_glass_card(acct_card, 16.0, t, None);
                let big_av = Rect::new(x + 14.0, y + 11.0, 46.0, 46.0);
                self.paint_avatar(p, big_av, 20.0, t);
                p.text(&self.user_name, Rect::new(x + 72.0, y + 14.0, w - 196.0, 20.0), Font::display_semibold(14.5), ink, Align::Left);
                p.text(
                    &format!("{}  ·  Windows 11 Account", self.host_name),
                    Rect::new(x + 72.0, y + 36.0, w - 196.0, 16.0),
                    Font::ui(11.0),
                    dim,
                    Align::Left,
                );
                let acct_btn = Rect::new(x + w - 110.0, y + 18.0, 96.0, 30.0);
                let acct_hov = self.hover == Some(Hit::OpenWinAccounts);
                p.fill_rrect(acct_btn, 9.0, if acct_hov { theme::hover_fill().mul_alpha(t) } else { theme::pill_idle().mul_alpha(t) });
                p.stroke_rrect(acct_btn, 9.0, 0.75, div_c);
                p.text("Account ↗", acct_btn, Font::display_medium(11.5), ink, Align::Center);
                y += 78.0;

                // 1. macOS Storage Bar card
                let st_card = Rect::new(x, y, w, 74.0);
                p.draw_glass_card(st_card, 16.0, t, None);
                let drive = system_drive_root();
                let drive_lbl = format!("Local Disk ({}) Storage", drive.trim_end_matches('\\'));
                p.text(&drive_lbl, Rect::new(x + 14.0, y + 10.0, 220.0, 18.0), Font::display_semibold(12.5), ink, Align::Left);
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
                p.text("Trim RAM Now", trim_r, Font::display_semibold(11.5), if trim_hov { accent_ink } else { ink }, Align::Center);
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
                self.paint_action_btn(p, Rect::new(x, y + 42.0, bw, 34.0), '\u{E895}', "Windows Update ↗", self.hover == Some(Hit::OpenWinUpdate), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y + 42.0, bw, 34.0), '\u{E823}', "Date & Time ↗", self.hover == Some(Hit::OpenWinTime), t);
                self.paint_action_btn(p, Rect::new(x, y + 84.0, bw, 34.0), '\u{E70F}', "Edit config.toml", self.hover == Some(Hit::OpenConfigToml), t);
                self.paint_action_btn(p, Rect::new(x + bw + 12.0, y + 84.0, bw, 34.0), '\u{E713}', "Windows Settings ↗", self.hover == Some(Hit::OpenWinSettings), t);
            }
        }

        p.pop_clip();

        // Detail pane subtle macOS scrollbar when content overflows
        let det_max = self.detail_max_scroll(win_h);
        if det_max > 1.0 {
            let frac = (self.detail_scroll / det_max).clamp(0.0, 1.0);
            let th = (det_vp.h * 0.45).max(32.0);
            let ty = det_vp.y + 4.0 + frac * (det_vp.h - th - 8.0);
            p.fill_rrect(Rect::new(win_w - 6.0, ty, 3.5, th), 1.75, muted);
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleSettings) => {
                self.open(cx, None);
            }
            Event::App(AppEvent::ToggleSettingsTab(tab)) => {
                self.open(cx, Some(Section::from_u8(*tab)));
            }
            Event::App(AppEvent::CloseSettings) => {
                if cx.is_visible() || self.minimized {
                    self.close(cx);
                }
            }
            Event::App(AppEvent::ToggleExpandSettings) => {
                if cx.is_visible() {
                    self.toggle_expand(cx);
                }
            }
            Event::App(AppEvent::StatusChanged)
            | Event::App(AppEvent::ConfigChanged)
            | Event::App(AppEvent::ThemeChanged)
            | Event::App(AppEvent::Resumed) => {
                // Don't clobber the dock slider value mid-drag with a stale snapshot.
                if cx.is_visible() && self.dragging.is_none() {
                    self.refresh_live(cx.hwnd());
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.reclamp_bounds(cx);
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::GraphicsReset) => {
                self.wp_thumbs_bmp.clear();
                self.wp_thumbs_raw = Arc::new(Mutex::new(HashMap::new()));
                self.wp_thumbs_loaded = false;
                self.avatar_bmp = None;
                self.avatar_raw = None;
                self.avatar_loaded = false;
                if cx.is_visible() {
                    // Rebuild what the old device held, on the new one.
                    self.ensure_avatar();
                    if self.section == Section::Wallpaper {
                        self.ensure_wallpaper_thumbs(cx.hwnd());
                    }
                    cx.invalidate();
                }
            }
            Event::Timer(id) if *id == TIMER_RESTART_DISARM => {
                cx.kill_timer(TIMER_RESTART_DISARM);
                if self.restart_armed {
                    self.restart_armed = false;
                    cx.invalidate();
                }
            }
            Event::Deactivated => {
                // Persistent app window: never auto-close when clicking elsewhere.
                if self.win_drag.take().is_some() {
                    WinDrag::end();
                }
                self.end_slider_drag();
                self.pressed = None;
            }
            Event::Wheel { x, delta, .. } => {
                let (_, win_h) = cx.size();
                if *x < SIDEBAR_W {
                    let max_s = self.sidebar_max_scroll(win_h);
                    self.sidebar_scroll = (self.sidebar_scroll - *delta * 36.0).clamp(0.0, max_s);
                } else {
                    let max_d = self.detail_max_scroll(win_h);
                    self.detail_scroll = (self.detail_scroll - *delta * 42.0).clamp(0.0, max_d);
                }
                cx.invalidate();
            }
            Event::MouseMove { x, y } => {
                if let Some(d) = self.win_drag {
                    d.update(cx, &self.glass);
                    return;
                }
                if let Some(drag) = self.dragging {
                    // Button released outside the window without a MouseUp reaching us.
                    let down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 != 0;
                    if !down {
                        self.end_slider_drag();
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                        return;
                    }
                    self.apply_slider(cx, drag, *x);
                    return;
                }
                let (win_w, win_h) = cx.size();
                let h = self.hit_test(win_w, win_h, *x, *y);
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.dragging.is_none() && self.win_drag.is_none() && self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                let (win_w, win_h) = cx.size();
                let hit = self.hit_test(win_w, win_h, *x, *y);
                let slider = match hit {
                    Some(Hit::DockSizeSlider) => Some(DragSlider::DockSize),
                    Some(Hit::DockMagSlider) => Some(DragSlider::DockMag),
                    Some(Hit::BrightnessSlider) => Some(DragSlider::Brightness),
                    Some(Hit::VolumeSlider) => Some(DragSlider::Volume),
                    _ => None,
                };
                if let Some(drag) = slider {
                    self.dragging = Some(drag);
                    // Keep receiving moves when the cursor leaves the window mid-drag.
                    unsafe {
                        let _ = SetCapture(cx.hwnd());
                    }
                    self.apply_slider(cx, drag, *x);
                    return;
                }
                match hit {
                    None if *y < DETAIL_TOP => {
                        // Drag the window by its title bar.
                        self.win_drag = WinDrag::begin(cx);
                    }
                    other => self.pressed = other,
                }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                if self.win_drag.take().is_some() {
                    WinDrag::end();
                    return;
                }
                if let Some(drag) = self.dragging {
                    self.end_slider_drag();
                    if matches!(drag, DragSlider::DockSize | DragSlider::DockMag) {
                        cx.post(AppEvent::ConfigChanged);
                    }
                    cx.invalidate();
                    return;
                }
                let (win_w, win_h) = cx.size();
                let hit = self.hit_test(win_w, win_h, *x, *y);
                let pressed = self.pressed.take();
                self.search_focused = matches!(hit, Some(Hit::SearchBox));
                let Some(hit) = hit else {
                    cx.invalidate();
                    return;
                };
                // A click must start and end on the same control.
                if pressed.as_ref() != Some(&hit) {
                    cx.invalidate();
                    return;
                }
                if hit != Hit::PowerRestart && self.restart_armed {
                    self.restart_armed = false;
                    cx.kill_timer(TIMER_RESTART_DISARM);
                }
                match hit {
                    Hit::CloseDot => self.close(cx),
                    Hit::MinimizeDot => self.minimize(cx),
                    Hit::ExpandDot => self.toggle_expand(cx),
                    Hit::NavBack => {
                        if self.can_back() {
                            self.history_idx -= 1;
                            self.section = self.history[self.history_idx];
                            self.detail_scroll = 0.0;
                            self.refresh_live(cx.hwnd());
                            self.on_section_shown(cx.hwnd());
                            cx.invalidate();
                        }
                    }
                    Hit::NavForward => {
                        if self.can_forward() {
                            self.history_idx += 1;
                            self.section = self.history[self.history_idx];
                            self.detail_scroll = 0.0;
                            self.refresh_live(cx.hwnd());
                            self.on_section_shown(cx.hwnd());
                            cx.invalidate();
                        }
                    }
                    Hit::SearchBox => cx.invalidate(),
                    Hit::ProfileCard => {
                        self.navigate_to(Section::General, cx.hwnd());
                        cx.invalidate();
                    }
                    Hit::Nav(sec) => {
                        self.navigate_to(sec, cx.hwnd());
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
                    Hit::ToggleKaaSettings => {
                        self.cfg = config::update(|c| c.settings.use_for_shortcuts = !c.settings.use_for_shortcuts);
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
                            app::post_status();
                        });
                        cx.invalidate();
                    }
                    Hit::OpenWinDisplay => power::open("ms-settings:display"),
                    Hit::OpenWinCast => power::open("ms-settings-connectabledevices:devicediscovery"),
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
                    Hit::OpenWinSound => power::open("ms-settings:sound"),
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
                    Hit::OpenHotspotSettings => power::open("ms-settings:network-mobilehotspot"),
                    Hit::OpenBluetoothSettings => power::open("ms-settings:bluetooth"),
                    Hit::OpenWinVpn => power::open("ms-settings:network-vpn"),
                    Hit::OpenWinEthernet => power::open("ms-settings:network-ethernet"),
                    Hit::ToggleDnd => {
                        let next = self.dnd != Some(true);
                        self.dnd = Some(next);
                        focus::set(next, app::post_status);
                        cx.invalidate();
                    }
                    Hit::ToggleBanners => {
                        self.cfg = config::update(|c| c.notifications.banners = !c.notifications.banners);
                        cx.post(AppEvent::ConfigChanged);
                        cx.invalidate();
                    }
                    Hit::OpenNotifCenter => cx.post(AppEvent::ToggleNotifications),
                    Hit::OpenWinNotif => power::open("ms-settings:notifications"),
                    Hit::PowerSleep => power::sleep(),
                    Hit::PowerLock => power::lock(),
                    Hit::PowerRestart => {
                        // Two clicks: the first arms, the second (within 4 s) restarts.
                        if self.restart_armed {
                            self.restart_armed = false;
                            cx.kill_timer(TIMER_RESTART_DISARM);
                            power::restart();
                        } else {
                            self.restart_armed = true;
                            cx.set_timer(TIMER_RESTART_DISARM, 4000);
                        }
                        cx.invalidate();
                    }
                    Hit::OpenWinPower => power::open("ms-settings:powersleep"),
                    Hit::WallpaperCard(i) => {
                        if let Some(wp) = self.wallpapers.get(i).cloned() {
                            self.active_wallpaper = Some(wp.path.clone());
                            appearance::set_wallpaper(wp.path);
                            cx.invalidate();
                        }
                    }
                    Hit::OpenWallpapersDir => {
                        let dir = config::dir().join("wallpapers");
                        let _ = std::fs::create_dir_all(&dir);
                        cx.post(AppEvent::OpenFinder(dir.to_string_lossy().into_owned()));
                    }
                    Hit::OpenWinPersonalize => power::open("ms-settings:personalization-background"),
                    Hit::OpenWinTrackpad => power::open("ms-settings:devices-touchpad"),
                    Hit::OpenWinMouse => power::open("ms-settings:mousetouchpad"),
                    Hit::OpenWinKeyboard => power::open("ms-settings:typing"),
                    Hit::OpenWinLanguage => power::open("ms-settings:regionlanguage"),
                    Hit::OpenWinSecurity => power::open("windowsdefender:"),
                    Hit::OpenWinPrivacy => power::open("ms-settings:privacy"),
                    Hit::OpenWinAccounts => power::open("ms-settings:yourinfo"),
                    Hit::OpenWinLockScreen => power::open("ms-settings:lockscreen"),
                    Hit::OpenWinStartup => power::open("ms-settings:startupapps"),
                    Hit::OpenWinApps => power::open("ms-settings:appsfeatures"),
                    Hit::ToggleLaunchLogin => {
                        let next = !self.launch_login;
                        appearance::set_launch_at_login(next);
                        self.launch_login = appearance::is_launch_at_login();
                        cx.invalidate();
                    }
                    Hit::ToggleEnergySaver => {
                        // toggle_energy_saver posts StatusChanged itself once Windows applied it.
                        self.energy_saver = !self.energy_saver;
                        toggle_energy_saver(self.energy_saver, HWND::default());
                        cx.invalidate();
                    }
                    Hit::TrimMemoryNow => {
                        gfx::trim_memory();
                        let (ws, priv_mb) = gfx::process_memory_mb();
                        self.ram_ws_mb = ws;
                        self.ram_priv_mb = priv_mb;
                        cx.invalidate();
                    }
                    Hit::OpenAboutPc => cx.post(AppEvent::ToggleAboutPc),
                    Hit::OpenFinderBtn => cx.post(AppEvent::ToggleFinder),
                    Hit::OpenWinUpdate => power::open("ms-settings:windowsupdate"),
                    Hit::OpenWinTime => power::open("ms-settings:dateandtime"),
                    Hit::OpenConfigToml => {
                        let path = config::dir().join("config.toml");
                        power::open(&path.to_string_lossy());
                    }
                    Hit::OpenWinSettings => power::open("ms-settings:"),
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
                        self.sidebar_scroll = 0.0;
                        if let Some(&first) = self.filtered_sections().first() {
                            self.preview_section(first, cx.hwnd());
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
                    // Escape clears/unfocuses search; it does not close the window.
                    if !self.search.is_empty() || self.search_focused {
                        self.search.clear();
                        self.search_focused = false;
                        self.sidebar_scroll = 0.0;
                        cx.invalidate();
                    }
                } else if vk == VK_BACK.0 && !self.search.is_empty() {
                    self.search.pop();
                    self.sidebar_scroll = 0.0;
                    if let Some(&first) = self.filtered_sections().first() {
                        self.preview_section(first, cx.hwnd());
                    }
                    cx.invalidate();
                } else if vk == VK_RETURN.0 && self.search_focused {
                    if let Some(&first) = self.filtered_sections().first() {
                        self.navigate_to(first, cx.hwnd());
                        cx.invalidate();
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
