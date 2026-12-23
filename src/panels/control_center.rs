//! macOS Tahoe 26 Liquid Glass Control Centre (bento grid layout):
//! - True 24 DIP GPU Liquid Glass panel (`GlassStyle::PANEL`) adapting live to Dark & Light Mode
//! - Top Bento Row:
//!   * Left tall Connectivity module (Wi-Fi + Bluetooth + Personal Hotspot with expandable drawers)
//!   * Right column: Focus wide pill + **Dark / Light Mode** & **Night Shift** glass mini-tiles
//! - Quick Controls strip: Airplane Mode, Energy Saver, Screenshot (`ms-screenclip:`), Screen Cast (`Win+K`)
//! - Full-width Display & Sound modules with iconic Apple thick 24 DIP Liquid Glass pill sliders
//! - Now Playing card with rounded-clipped album art & glass media controls
//! - Sleek Battery footer with vector macOS battery capsule + **System Settings** button

use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{s, w, GUID, Result};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_ESCAPE, VK_LBUTTON, VK_LWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::{self, AppEvent};
use crate::config::{self, ThemeMode};
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::appearance;
use crate::sys::audio::{self, AudioDevice};
use crate::sys::battery::{self, Battery};
use crate::sys::bluetooth::{self, BtDevice, BtKind};
use crate::sys::brightness;
use crate::sys::focus;
use crate::sys::media::{self, NowPlaying};
use crate::sys::network::{self, NetKind, Network};
use crate::sys::power;
use crate::sys::radios::{self, RadioKind};
use crate::sys::wifi_list::{self, WifiNetwork};
use crate::theme;

pub const POPUP_NAME: &str = "control_center";

const PANEL_W: f32 = 340.0;
const PAD: f32 = 12.0;
const GAP: f32 = 10.0;
const CARD_R: f32 = theme::CARD_RADIUS;

const WM_CC_SYNC: u32 = WM_APP + 0x310;
const WM_CC_WIFI_LIST: u32 = WM_APP + 0x311;
const WM_CC_BT_LIST: u32 = WM_APP + 0x312;
const WM_CC_HOTSPOT: u32 = WM_APP + 0x313;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expanded {
    None,
    Wifi,
    Bluetooth,
    Hotspot,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragSlider {
    Brightness,
    Volume,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Hit {
    WifiToggle,
    WifiExpand,
    BtToggle,
    BtExpand,
    HotspotToggle,
    HotspotExpand,
    HotspotSettings,
    Dnd,
    DarkMode,
    NightShift,
    Airplane,
    EnergySaver,
    Screenshot,
    ScreenCast,
    BrightnessSlider,
    MuteToggle,
    VolumeSlider,
    AudioExpand,
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    WifiNet(usize),
    BtDev(usize),
    AudioDev(usize),
    OpenSettings,
}

#[derive(Clone, Debug)]
struct HotspotClient {
    name: String,
    mac: String,
}

#[derive(Clone, Debug, Default)]
struct HotspotState {
    on: bool,
    busy: bool,
    clients: u32,
    ssid: String,
    passphrase: String,
    connected_devices: Vec<HotspotClient>,
}

struct AsyncLists {
    wifi: Vec<WifiNetwork>,
    wifi_scanning: bool,
    bt: Vec<BtDevice>,
    bt_loading: bool,
    hotspot: HotspotState,
    /// Bumped by every hotspot toggle; status reads started before it are dropped.
    hotspot_op: u64,
}

struct ControlCenterView {
    glass: Glass,
    anchor: (i32, i32),
    open_spring: Spring,
    expanded: Expanded,
    dragging: Option<DragSlider>,
    hover: Option<Hit>,
    /// Hit under the pointer at MouseDown; MouseUp only acts on the same hit.
    pressed: Option<Hit>,

    wifi_on: Option<bool>,
    bt_on: Option<bool>,
    airplane: Option<bool>,
    dnd: Option<bool>,
    dark_mode: bool,
    night_shift: bool,
    energy_saver: bool,
    net: Network,
    brightness: Option<f32>,
    brightness_unsupported: bool,
    volume: Option<f32>,
    muted: bool,
    audio_devices: Vec<AudioDevice>,
    now_playing: Option<NowPlaying>,
    battery: Option<Battery>,

    art_sig: Option<u64>,
    art_bmp: Option<ID2D1Bitmap1>,
    art_dirty: bool,

    lists: Arc<Mutex<AsyncLists>>,
    last_bounds_px: (i32, i32, i32, i32),
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (490.0 * s).round() as i32;
    let rad_px = theme::PANEL_RADIUS * s;

    let glass = Glass::create_liquid(GlassStyle::PANEL, rad_px, 0, 0, w_px, h_px)?;
    let view = ControlCenterView {
        glass,
        anchor: (mon.rect.right - (40.0 * s).round() as i32, (28.0 * s).round() as i32),
        open_spring: Spring::bouncy(0.0),
        expanded: Expanded::None,
        dragging: None,
        hover: None,
        wifi_on: radios::is_on(RadioKind::Wifi),
        bt_on: radios::is_on(RadioKind::Bluetooth),
        airplane: radios::airplane(),
        dnd: focus::is_on(),
        dark_mode: theme::is_dark(),
        night_shift: appearance::is_night_shift_on(),
        energy_saver: read_energy_saver(),
        net: network::status(),
        brightness: brightness::brightness(),
        brightness_unsupported: brightness::unsupported(),
        volume: audio::volume(),
        muted: audio::muted(),
        audio_devices: Vec::new(),
        now_playing: media::now_playing(),
        battery: battery::battery(),
        art_sig: None,
        art_bmp: None,
        art_dirty: false,
        lists: Arc::new(Mutex::new(AsyncLists {
            wifi: Vec::new(),
            wifi_scanning: false,
            bt: Vec::new(),
            bt_loading: false,
            hotspot: HotspotState::default(),
            hotspot_op: 0,
        })),
        pressed: None,
        last_bounds_px: (0, 0, 0, 0),
    };
    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
        0,
        0,
        w_px,
        h_px,
    )?;

    let target = surface.hwnd.0 as isize;
    radios::on_change(move || unsafe {
        let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(0), LPARAM(0));
    });
    brightness::on_change(move || unsafe {
        let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(0), LPARAM(0));
    });

    Ok(surface)
}

// ---------------------------------------------------------------- energy saver helper

const GUID_POWER_EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const GUID_POWER_BALANCED: GUID = GUID::from_u128(0x00000000_0000_0000_0000_000000000000);

type GetOverlayFn = unsafe extern "system" fn(*mut GUID) -> u32;
type SetOverlayFn = unsafe extern "system" fn(*const GUID) -> u32;

struct OverlayApi {
    get: Option<GetOverlayFn>,
    set: Option<SetOverlayFn>,
}

fn overlay_api() -> &'static OverlayApi {
    static API: OnceLock<OverlayApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let Ok(m) = LoadLibraryW(w!("powrprof.dll")) else {
            return OverlayApi { get: None, set: None };
        };
        let get = GetProcAddress(m, s!("PowerGetEffectiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, GetOverlayFn>(p));
        let set = GetProcAddress(m, s!("PowerSetActiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, SetOverlayFn>(p));
        OverlayApi { get, set }
    })
}

pub(crate) fn read_energy_saver() -> bool {
    if let Some(b) = battery::battery() {
        if b.saver {
            return true;
        }
    }
    if let Some(get) = overlay_api().get {
        let mut guid = GUID::zeroed();
        if unsafe { get(&mut guid) } == 0 && guid == GUID_POWER_EFFICIENCY {
            return true;
        }
    }
    false
}

pub(crate) fn toggle_energy_saver(enable: bool, notify_hwnd: HWND) {
    let target = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        if let Some(set) = overlay_api().set {
            let guid = if enable { GUID_POWER_EFFICIENCY } else { GUID_POWER_BALANCED };
            unsafe {
                let _ = set(&guid);
            }
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let thresh = if enable { "100" } else { "20" };
        let _ = std::process::Command::new("powercfg")
            .args(["/setdcvalueindex", "SCHEME_CURRENT", "SUB_ENERGYSAVER", "ESBATTTHRESHOLD", thresh])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = std::process::Command::new("powercfg")
            .args(["/setactive", "SCHEME_CURRENT"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if target != 0 {
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(0), LPARAM(0));
            }
        }
        // The overlay scheme is applied now, so readers see the new state.
        app::post_status();
    });
}

/// Hash of the album art bytes, so a new cover with the same size is noticed.
fn art_signature(np: &NowPlaying) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let (w, h, px) = np.thumbnail.as_ref()?;
    let mut hs = std::collections::hash_map::DefaultHasher::new();
    (*w, *h, px.len()).hash(&mut hs);
    px.hash(&mut hs);
    Some(hs.finish())
}

/// `clamp` that never panics when the window is larger than the monitor.
fn clamp_px(v: i32, lo: i32, hi: i32) -> i32 {
    v.clamp(lo, hi.max(lo))
}

fn press_win_k() {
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
    let inputs = [
        k(VK_LWIN, false),
        k(VIRTUAL_KEY(b'K' as u16), false),
        k(VIRTUAL_KEY(b'K' as u16), true),
        k(VK_LWIN, true),
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Toggle both Windows 11 Dark/Light mode and kaa's own Liquid Glass appearance immediately.
pub(crate) fn toggle_dark_light_mode(want_dark: bool) {
    theme::set_dark_now(want_dark);
    appearance::set_windows_dark(want_dark);
    let _ = config::update(|c| {
        if c.appearance.mode != ThemeMode::Auto {
            c.appearance.mode = if want_dark { ThemeMode::Dark } else { ThemeMode::Light };
        }
    });
    // Ensure theme atomic reflects the toggled target right away even before WM_SETTINGCHANGE arrives.
    theme::set_dark_now(want_dark);
    app::post(AppEvent::ThemeChanged);
    app::redraw_all();
}

// ---------------------------------------------------------------- macOS Bento layout

struct Layout {
    total_h: f32,
    conn_card: Rect,
    wifi_row: Rect,
    wifi_toggle: Rect,
    bt_row: Rect,
    bt_toggle: Rect,
    hs_row: Rect,
    hs_toggle: Rect,
    dnd_tile: Rect,
    dark_tile: Rect,
    night_tile: Rect,
    quick_tiles: [(Hit, &'static str, char, Rect); 4],
    wifi_expand_rect: Option<Rect>,
    bt_expand_rect: Option<Rect>,
    hs_expand_rect: Option<Rect>,
    hs_settings_btn: Option<Rect>,
    bright_card: Rect,
    bright_track: Rect,
    vol_card: Rect,
    vol_mute: Rect,
    vol_track: Rect,
    vol_chevron: Rect,
    audio_expand_rect: Option<Rect>,
    media_card: Rect,
    media_prev: Rect,
    media_play: Rect,
    media_next: Rect,
    footer_rect: Rect,
    settings_btn: Rect,
    hits: Vec<(Hit, Rect)>,
}

impl ControlCenterView {
    fn refresh_local(&mut self) {
        audio::refresh();
        self.wifi_on = radios::is_on(RadioKind::Wifi);
        self.bt_on = radios::is_on(RadioKind::Bluetooth);
        self.airplane = radios::airplane();
        self.dnd = focus::is_on();
        self.dark_mode = theme::is_dark();
        self.night_shift = appearance::is_night_shift_on();
        self.energy_saver = read_energy_saver();
        self.net = network::status();
        self.brightness = brightness::brightness();
        self.brightness_unsupported = brightness::unsupported();
        self.volume = audio::volume();
        self.muted = audio::muted();
        self.audio_devices = audio::devices();
        self.battery = battery::battery();

        let np = media::now_playing();
        let new_sig = np.as_ref().and_then(art_signature);
        if new_sig != self.art_sig {
            self.art_sig = new_sig;
            self.art_dirty = true;
        }
        self.now_playing = np;
    }

    fn refresh_background(&self, hwnd: HWND) {
        radios::refresh();
        brightness::refresh();
        let target = hwnd.0 as isize;
        focus::refresh(move || unsafe {
            let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(0), LPARAM(0));
        });
        self.refresh_hotspot(hwnd);
    }

    fn refresh_hotspot(&self, hwnd: HWND) {
        let lists = self.lists.clone();
        let target = hwnd.0 as isize;
        let op = match lists.lock() {
            Ok(g) if !g.hotspot.busy => g.hotspot_op,
            _ => return,
        };
        std::thread::spawn(move || {
            if let Some(st) = query_hotspot_status() {
                if let Ok(mut g) = lists.lock() {
                    if g.hotspot_op != op || g.hotspot.busy {
                        return;
                    }
                    g.hotspot = st;
                }
                unsafe {
                    let _ = PostMessageW(HWND(target as *mut _), WM_CC_HOTSPOT, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    fn toggle_hotspot(&self, hwnd: HWND, want_on: bool) {
        let lists = self.lists.clone();
        let target = hwnd.0 as isize;
        let op = {
            let Ok(mut g) = lists.lock() else { return };
            if g.hotspot.busy {
                return;
            }
            g.hotspot_op = g.hotspot_op.wrapping_add(1);
            g.hotspot.busy = true;
            g.hotspot.on = want_on;
            g.hotspot_op
        };
        std::thread::spawn(move || {
            let res = set_hotspot_enabled(want_on);
            if let Ok(mut g) = lists.lock() {
                if g.hotspot_op == op {
                    match res {
                        Some(st) => g.hotspot = st,
                        None => {
                            g.hotspot.on = !want_on;
                            g.hotspot.busy = false;
                        }
                    }
                }
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_CC_HOTSPOT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn start_wifi_scan(&self, hwnd: HWND) {
        let lists = self.lists.clone();
        let target = hwnd.0 as isize;
        if let Ok(mut g) = lists.lock() {
            g.wifi_scanning = true;
        }
        std::thread::spawn(move || {
            let fast = wifi_list::cached();
            if let Ok(mut g) = lists.lock() {
                g.wifi = fast;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_CC_WIFI_LIST, WPARAM(0), LPARAM(0));
            }
            let fresh = wifi_list::scan();
            if let Ok(mut g) = lists.lock() {
                g.wifi = fresh;
                g.wifi_scanning = false;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_CC_WIFI_LIST, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn start_bt_query(&self, hwnd: HWND) {
        let lists = self.lists.clone();
        let target = hwnd.0 as isize;
        if let Ok(mut g) = lists.lock() {
            g.bt_loading = true;
        }
        std::thread::spawn(move || {
            let devs = bluetooth::paired();
            if let Ok(mut g) = lists.lock() {
                g.bt = devs;
                g.bt_loading = false;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_CC_BT_LIST, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn compute_layout(&self) -> Layout {
        let inner_w = PANEL_W - PAD * 2.0;
        let col_w = (inner_w - GAP) / 2.0;
        let mut y = PAD;
        let mut hits = Vec::new();

        // 1. Authentic macOS Top Bento Row (height 156 DIP: Wi-Fi + Bluetooth + Personal Hotspot)
        let bento_h = 156.0;
        let row_h = bento_h / 3.0;
        let conn_card = Rect::new(PAD, y, col_w, bento_h);
        let wifi_row = Rect::new(conn_card.x, conn_card.y, conn_card.w, row_h);
        let wifi_toggle = Rect::new(wifi_row.x + 10.0, wifi_row.cy() - 14.0, 28.0, 28.0);
        hits.push((Hit::WifiToggle, wifi_toggle));
        hits.push((
            Hit::WifiExpand,
            Rect::new(wifi_toggle.right() + 2.0, wifi_row.y, wifi_row.right() - wifi_toggle.right() - 2.0, wifi_row.h),
        ));

        let bt_row = Rect::new(conn_card.x, conn_card.y + row_h, conn_card.w, row_h);
        let bt_toggle = Rect::new(bt_row.x + 10.0, bt_row.cy() - 14.0, 28.0, 28.0);
        hits.push((Hit::BtToggle, bt_toggle));
        hits.push((
            Hit::BtExpand,
            Rect::new(bt_toggle.right() + 2.0, bt_row.y, bt_row.right() - bt_toggle.right() - 2.0, bt_row.h),
        ));

        let hs_row = Rect::new(conn_card.x, conn_card.y + row_h * 2.0, conn_card.w, row_h);
        let hs_toggle = Rect::new(hs_row.x + 10.0, hs_row.cy() - 14.0, 28.0, 28.0);
        hits.push((Hit::HotspotToggle, hs_toggle));
        hits.push((
            Hit::HotspotExpand,
            Rect::new(hs_toggle.right() + 2.0, hs_row.y, hs_row.right() - hs_toggle.right() - 2.0, hs_row.h),
        ));

        // Right column: Focus wide pill on top + Dark/Light Mode & Night Shift mini-tiles below!
        let rx = PAD + col_w + GAP;
        let top_right_h = 68.0;
        let bot_right_h = bento_h - top_right_h - GAP;
        let dnd_tile = Rect::new(rx, y, col_w, top_right_h);
        let mini_w = (col_w - GAP) / 2.0;
        let dark_tile = Rect::new(rx, y + top_right_h + GAP, mini_w, bot_right_h);
        let night_tile = Rect::new(rx + mini_w + GAP, y + top_right_h + GAP, mini_w, bot_right_h);
        hits.push((Hit::Dnd, dnd_tile));
        hits.push((Hit::DarkMode, dark_tile));
        hits.push((Hit::NightShift, night_tile));
        y += bento_h + GAP;

        // Expandable Wi-Fi list right beneath Bento row
        let wifi_expand_rect = if self.expanded == Expanded::Wifi {
            let count = self.lists.lock().map(|g| g.wifi.len()).unwrap_or(0).min(6);
            let list_h = if count == 0 { 38.0 } else { count as f32 * 30.0 + 12.0 };
            let r = Rect::new(PAD, y, inner_w, list_h);
            for i in 0..count {
                hits.push((Hit::WifiNet(i), Rect::new(r.x + 6.0, r.y + 6.0 + i as f32 * 30.0, r.w - 12.0, 28.0)));
            }
            y += list_h + GAP;
            Some(r)
        } else {
            None
        };

        // Expandable Bluetooth list right beneath Bento row
        let bt_expand_rect = if self.expanded == Expanded::Bluetooth {
            let count = self.lists.lock().map(|g| g.bt.len()).unwrap_or(0).min(6);
            let list_h = if count == 0 { 38.0 } else { count as f32 * 30.0 + 12.0 };
            let r = Rect::new(PAD, y, inner_w, list_h);
            for i in 0..count {
                hits.push((Hit::BtDev(i), Rect::new(r.x + 6.0, r.y + 6.0 + i as f32 * 30.0, r.w - 12.0, 28.0)));
            }
            y += list_h + GAP;
            Some(r)
        } else {
            None
        };

        // Expandable Hotspot connected devices drawer right beneath Bento row
        let (hs_expand_rect, hs_settings_btn) = if self.expanded == Expanded::Hotspot {
            let count = self.lists.lock().map(|g| g.hotspot.connected_devices.len()).unwrap_or(0).min(6);
            let dev_h = if count == 0 { 30.0 } else { count as f32 * 30.0 };
            let list_h = 44.0 + dev_h + 28.0;
            let r = Rect::new(PAD, y, inner_w, list_h);
            let sbtn = Rect::new(r.x + 8.0, r.bottom() - 26.0, r.w - 16.0, 22.0);
            hits.push((Hit::HotspotSettings, sbtn));
            y += list_h + GAP;
            (Some(r), Some(sbtn))
        } else {
            (None, None)
        };

        // 1C. Quick Controls Strip (4 sleek macOS Tahoe pill mini-tiles: Airplane, Energy, Capture, Cast)
        let strip_h = 52.0;
        let q_gap = 8.0;
        let qw = (inner_w - q_gap * 3.0) / 4.0;
        let quick_tiles = [
            (Hit::Airplane, "Airplane", '\u{E709}', Rect::new(PAD, y, qw, strip_h)),
            (Hit::EnergySaver, "Energy", '\u{EC0A}', Rect::new(PAD + (qw + q_gap), y, qw, strip_h)),
            (Hit::Screenshot, "Capture", '\u{E722}', Rect::new(PAD + (qw + q_gap) * 2.0, y, qw, strip_h)),
            (Hit::ScreenCast, "Cast", '\u{EC15}', Rect::new(PAD + (qw + q_gap) * 3.0, y, qw, strip_h)),
        ];
        for (h, _, _, r) in &quick_tiles {
            hits.push((h.clone(), *r));
        }
        y += strip_h + GAP;

        // 2. Display Brightness Card (thick Apple Liquid Glass pill slider)
        let slider_card_h = 62.0;
        let bright_card = Rect::new(PAD, y, inner_w, slider_card_h);
        let bright_track = Rect::new(bright_card.x + 12.0, bright_card.y + 28.0, bright_card.w - 24.0, 24.0);
        if !self.brightness_unsupported {
            hits.push((Hit::BrightnessSlider, bright_track));
        }
        y += slider_card_h + GAP;

        // 3. Sound Volume Card (thick Apple pill slider + output picker button)
        let vol_card = Rect::new(PAD, y, inner_w, slider_card_h);
        let vol_chevron = Rect::new(vol_card.right() - 34.0, vol_card.y + 28.0, 24.0, 24.0);
        let vol_track = Rect::new(vol_card.x + 12.0, vol_card.y + 28.0, vol_card.w - 52.0, 24.0);
        let vol_mute = Rect::new(vol_track.x, vol_track.y, 24.0, 24.0);
        hits.push((Hit::MuteToggle, vol_mute));
        hits.push((Hit::VolumeSlider, Rect::new(vol_track.x + 24.0, vol_track.y, vol_track.w - 24.0, 24.0)));
        hits.push((Hit::AudioExpand, vol_chevron));
        y += slider_card_h + GAP;

        let audio_expand_rect = if self.expanded == Expanded::Audio {
            let count = self.audio_devices.len().min(6);
            let list_h = if count == 0 { 36.0 } else { count as f32 * 30.0 + 12.0 };
            let r = Rect::new(PAD, y, inner_w, list_h);
            for i in 0..count {
                hits.push((Hit::AudioDev(i), Rect::new(r.x + 6.0, r.y + 6.0 + i as f32 * 30.0, r.w - 12.0, 28.0)));
            }
            y += list_h + GAP;
            Some(r)
        } else {
            None
        };

        // 4. Now Playing Media Card
        let media_h = 64.0;
        let media_card = Rect::new(PAD, y, inner_w, media_h);
        let btn_s = 28.0;
        let btn_y = media_card.cy() - btn_s / 2.0;
        let media_next = Rect::new(media_card.right() - 10.0 - btn_s, btn_y, btn_s, btn_s);
        let media_play = Rect::new(media_next.x - 4.0 - btn_s, btn_y, btn_s, btn_s);
        let media_prev = Rect::new(media_play.x - 4.0 - btn_s, btn_y, btn_s, btn_s);
        if self.now_playing.is_some() {
            hits.push((Hit::MediaPrev, media_prev));
            hits.push((Hit::MediaPlayPause, media_play));
            hits.push((Hit::MediaNext, media_next));
        }
        y += media_h + GAP;

        // 5. Battery & Settings Footer
        let footer_h = 28.0;
        let footer_rect = Rect::new(PAD, y, inner_w, footer_h);
        let settings_btn = Rect::new(footer_rect.right() - 88.0, footer_rect.y + 1.0, 88.0, 26.0);
        hits.push((Hit::OpenSettings, settings_btn));
        y += footer_h + PAD;

        Layout {
            total_h: y,
            conn_card,
            wifi_row,
            wifi_toggle,
            bt_row,
            bt_toggle,
            hs_row,
            hs_toggle,
            dnd_tile,
            dark_tile,
            night_tile,
            quick_tiles,
            wifi_expand_rect,
            bt_expand_rect,
            hs_expand_rect,
            hs_settings_btn,
            bright_card,
            bright_track,
            vol_card,
            vol_mute,
            vol_track,
            vol_chevron,
            audio_expand_rect,
            media_card,
            media_prev,
            media_play,
            media_next,
            footer_rect,
            settings_btn,
            hits,
        }
    }

    fn sync_bounds(&mut self, cx: &mut Ctx) {
        let layout = self.compute_layout();
        let (ax, ay) = self.anchor;
        let mon = monitor::at(ax, ay);
        let s = mon.scale;
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (layout.total_h * s).round() as i32;
        let margin = (8.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;

        let x = clamp_px(ax + (52.0 * s).round() as i32 - w_px, mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = clamp_px(ay + gap, mon.rect.top + margin, mon.rect.bottom - h_px - margin);

        let b = (x, y, w_px, h_px);
        if b != self.last_bounds_px {
            self.last_bounds_px = b;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        }
    }

    fn open_at(&mut self, cx: &mut Ctx, anchor_x: i32, anchor_y: i32) {
        self.anchor = (anchor_x, anchor_y);
        self.expanded = Expanded::None;
        self.dragging = None;
        self.hover = None;
        self.pressed = None;
        self.refresh_local();
        self.refresh_background(cx.hwnd());
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.last_bounds_px = (0, 0, 0, 0);
        self.sync_bounds(cx);
        // Fade the glass in with the open spring (see Tick).
        self.glass.set_opacity(0.0);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn end_drag(&mut self, cx: &mut Ctx) -> bool {
        if self.dragging.take().is_some() {
            cx.capture(false);
            true
        } else {
            false
        }
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.end_drag(cx);
        self.hover = None;
        self.pressed = None;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn apply_slider(&mut self, cx: &mut Ctx, which: DragSlider, mouse_x: f32) {
        let layout = self.compute_layout();
        match which {
            DragSlider::Brightness => {
                if self.brightness_unsupported {
                    return;
                }
                let r = layout.bright_track;
                let v = ((mouse_x - r.x - 12.0) / (r.w - 24.0)).clamp(0.0, 1.0);
                self.brightness = Some(v);
                brightness::set_brightness(v);
                app::post_status();
                cx.invalidate();
            }
            DragSlider::Volume => {
                let r = layout.vol_track;
                let v = ((mouse_x - r.x - 12.0) / (r.w - 24.0)).clamp(0.0, 1.0);
                self.volume = Some(v);
                if self.muted && v > 0.01 {
                    self.muted = false;
                    audio::set_muted(false);
                }
                audio::set_volume(v);
                // The endpoint callback broadcasts the change when watching.
                if !audio::is_watching() {
                    app::post_status();
                }
                cx.invalidate();
            }
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        let layout = self.compute_layout();
        for (h, r) in &layout.hits {
            if r.contains(x, y) {
                return Some(h.clone());
            }
        }
        None
    }
}

/// Iconic macOS Control Centre thick 24 DIP Liquid Glass pill slider with embedded glyph.
pub(crate) fn draw_apple_pill_slider(
    p: &mut Painter,
    track: Rect,
    value: f32,
    glyph: char,
    enabled: bool,
    muted: bool,
    alpha: f32,
) {
    let rad = track.h / 2.0;
    let dark = theme::is_dark();
    p.fill_rrect(track, rad, theme::trough_fill().mul_alpha(alpha));
    p.stroke_rrect(track, rad, 0.9, theme::trough_border().mul_alpha(alpha));

    let v = if enabled { value.clamp(0.0, 1.0) } else { 0.0 };
    let fill_w = (track.h + (track.w - track.h) * v).clamp(track.h, track.w);
    let fill_r = Rect::new(track.x, track.y, fill_w, track.h);

    if enabled {
        let (top_c, bot_c) = if dark {
            (Color::WHITE.alpha(0.96 * alpha), Color::hexa(0xE8EEF8, 0.90 * alpha))
        } else {
            (Color::WHITE.alpha(0.98 * alpha), Color::hexa(0xF0F4FB, 0.96 * alpha))
        };
        p.fill_rrect_grad(fill_r, rad, (fill_r.x, fill_r.y), (fill_r.x, fill_r.bottom()), &[(0.0, top_c), (1.0, bot_c)]);
        if !dark {
            p.stroke_rrect(fill_r, rad, 0.8, Color::hexa(0x182032, 0.14 * alpha));
        }
        let knob_cx = fill_r.right() - rad;
        p.stroke_circle(knob_cx, track.cy(), rad - 1.2, 0.9, Color::BLACK.alpha(0.12 * alpha));
    }

    let icon_r = Rect::new(track.x, track.y, track.h, track.h);
    let icon_c = if !enabled {
        theme::muted().mul_alpha(alpha)
    } else if muted {
        theme::APPLE_RED.alpha(alpha)
    } else {
        Color::hexa(0x181C26, 0.88 * alpha)
    };
    p.icon(glyph, icon_r, 12.5, icon_c);
}

fn bt_glyph(kind: BtKind) -> char {
    match kind {
        BtKind::Audio => '\u{E7F6}',
        BtKind::Keyboard => '\u{E765}',
        BtKind::Mouse => '\u{E962}',
        BtKind::Phone => '\u{E8EA}',
        BtKind::Other => '\u{E702}',
    }
}

fn signal_glyph(sig: u8) -> char {
    match sig {
        0..=25 => '\u{E872}',
        26..=50 => '\u{E873}',
        51..=75 => '\u{E874}',
        _ => '\u{E701}',
    }
}

fn volume_glyph(vol: f32, muted: bool) -> char {
    if muted || vol <= 0.001 {
        '\u{E74F}'
    } else if vol < 0.33 {
        '\u{E993}'
    } else if vol < 0.66 {
        '\u{E994}'
    } else {
        '\u{E995}'
    }
}

impl View for ControlCenterView {
    fn paint(&mut self, p: &mut Painter) {
        if self.art_dirty {
            self.art_dirty = false;
            self.art_bmp = self.now_playing.as_ref().and_then(|np| {
                np.thumbnail
                    .as_ref()
                    .and_then(|(w, h, px)| gfx::bitmap_from_bgra(p.ctx, *w, *h, px).ok())
            });
        }

        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -8.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        let dark = theme::is_dark();
        let accent = theme::accent();
        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted_c = theme::muted().mul_alpha(t);
        let div_c = theme::divider().mul_alpha(t);
        let idle_c = theme::pill_idle().mul_alpha(t);
        let hov_c = theme::hover_fill().mul_alpha(t);

        // Main Crystal iOS 26 Liquid Glass panel shell
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), theme::PANEL_RADIUS, t, 0.34);

        let l = self.compute_layout();

        // 1A. Left Connectivity Bento Module (Wi-Fi + Bluetooth + Personal Hotspot)
        {
            let card = shift(l.conn_card);
            p.draw_glass_card(card, CARD_R, t, None);

            let row_h = card.h / 3.0;
            p.line(card.x + 12.0, card.y + row_h, card.right() - 12.0, card.y + row_h, 0.75, div_c);
            p.line(card.x + 12.0, card.y + row_h * 2.0, card.right() - 12.0, card.y + row_h * 2.0, 0.75, div_c);

            // Wi-Fi row
            let w_on = self.wifi_on.unwrap_or(self.net.kind == NetKind::Wifi);
            let wt = shift(l.wifi_toggle);
            p.fill_circle(wt.cx(), wt.cy(), 14.0, if w_on { accent.alpha(t) } else { idle_c });
            if w_on {
                p.stroke_circle(wt.cx(), wt.cy(), 14.0, 0.8, Color::WHITE.alpha(0.32 * t));
            }
            p.icon('\u{E701}', wt, 13.5, if w_on { Color::WHITE.alpha(t) } else { ink });

            let w_sub = match self.net.kind {
                _ if !w_on && self.net.kind != NetKind::Ethernet => "Off".into(),
                NetKind::Wifi => self.net.ssid.clone().unwrap_or_else(|| "Connected".into()),
                NetKind::Ethernet => "Ethernet".into(),
                NetKind::Disconnected => "Not Connected".into(),
            };
            let tx = wt.right() + 8.0;
            let tw = (card.right() - tx - 18.0).max(0.0);
            let wr = shift(l.wifi_row);
            p.text("Wi-Fi", Rect::new(tx, wr.y + 9.0, tw, 16.0), Font::display_semibold(12.5), ink, Align::Left);
            let sr = Rect::new(tx, wr.y + 25.0, tw, 14.0);
            p.push_clip(sr);
            p.text(&w_sub, sr, Font::ui(10.5), dim, Align::Left);
            p.pop_clip();
            let wc = if self.expanded == Expanded::Wifi { '\u{E70E}' } else { '\u{E76C}' };
            p.icon(wc, Rect::new(card.right() - 18.0, wr.y, 14.0, wr.h), 9.0, muted_c);

            // Bluetooth row
            let b_on = self.bt_on == Some(true);
            let bt = shift(l.bt_toggle);
            p.fill_circle(bt.cx(), bt.cy(), 14.0, if b_on { accent.alpha(t) } else { idle_c });
            if b_on {
                p.stroke_circle(bt.cx(), bt.cy(), 14.0, 0.8, Color::WHITE.alpha(0.32 * t));
            }
            p.icon('\u{E702}', bt, 13.5, if b_on { Color::WHITE.alpha(t) } else { ink });

            let b_sub = match self.bt_on {
                Some(true) => "On",
                Some(false) => "Off",
                None => "Unavailable",
            };
            let br = shift(l.bt_row);
            p.text("Bluetooth", Rect::new(tx, br.y + 9.0, tw, 16.0), Font::display_semibold(12.5), ink, Align::Left);
            p.text(b_sub, Rect::new(tx, br.y + 25.0, tw, 14.0), Font::ui(10.5), dim, Align::Left);
            let bc = if self.expanded == Expanded::Bluetooth { '\u{E70E}' } else { '\u{E76C}' };
            p.icon(bc, Rect::new(card.right() - 18.0, br.y, 14.0, br.h), 9.0, muted_c);

            // Personal Hotspot row
            let hs = self.lists.lock().map(|g| g.hotspot.clone()).unwrap_or_default();
            let ht = shift(l.hs_toggle);
            p.fill_circle(ht.cx(), ht.cy(), 14.0, if hs.on { theme::APPLE_GREEN.alpha(t) } else { idle_c });
            if hs.on {
                p.stroke_circle(ht.cx(), ht.cy(), 14.0, 0.8, Color::WHITE.alpha(0.32 * t));
            }
            p.icon('\u{EC3F}', ht, 13.5, if hs.on { Color::WHITE.alpha(t) } else { ink });

            let h_sub = if hs.busy {
                if hs.on { "Starting…".into() } else { "Stopping…".into() }
            } else if hs.on {
                if hs.clients > 0 {
                    format!("{} connected", hs.clients)
                } else if !hs.ssid.is_empty() {
                    hs.ssid.clone()
                } else {
                    "On".into()
                }
            } else {
                "Off".into()
            };
            let hr = shift(l.hs_row);
            p.text("Hotspot", Rect::new(tx, hr.y + 9.0, tw, 16.0), Font::display_semibold(12.5), ink, Align::Left);
            let hsr = Rect::new(tx, hr.y + 25.0, tw, 14.0);
            p.push_clip(hsr);
            let hs_col = if hs.on {
                if dark { theme::APPLE_GREEN.lerp(Color::WHITE, 0.28).alpha(t) } else { Color::hex(0x148F3A).alpha(t) }
            } else {
                dim
            };
            p.text(&h_sub, hsr, Font::ui(10.5), hs_col, Align::Left);
            p.pop_clip();
            let hc = if self.expanded == Expanded::Hotspot { '\u{E70E}' } else { '\u{E76C}' };
            p.icon(hc, Rect::new(card.right() - 18.0, hr.y, 14.0, hr.h), 9.0, muted_c);
        }

        // 1B. Right Column: Focus wide card + Dark/Light Mode & Night Shift mini-tiles!
        {
            let dnd_on = self.dnd == Some(true);
            let r = shift(l.dnd_tile);
            p.draw_glass_card(r, CARD_R, t, if dnd_on { Some(theme::APPLE_PURPLE) } else { None });
            if self.hover == Some(Hit::Dnd) && !dnd_on {
                p.fill_rrect(r, CARD_R, hov_c);
            }
            let circ = Rect::new(r.x + 10.0, r.cy() - 15.0, 30.0, 30.0);
            p.fill_circle(circ.cx(), circ.cy(), 15.0, if dnd_on { theme::APPLE_PURPLE.alpha(t) } else { idle_c });
            p.icon('\u{E708}', circ, 14.0, if dnd_on { Color::WHITE.alpha(t) } else { ink });
            let tx = circ.right() + 9.0;
            let tw = (r.right() - tx - 8.0).max(0.0);
            p.text("Focus", Rect::new(tx, r.y + 12.0, tw, 17.0), Font::display_semibold(12.5), ink, Align::Left);
            p.text(
                if dnd_on { "Do Not Disturb" } else { "Off" },
                Rect::new(tx, r.y + 30.0, tw, 15.0),
                Font::ui(11.0),
                dim,
                Align::Left,
            );
        }

        // Dark / Light Mode & Night Shift hero tiles
        {
            let dark_tr = shift(l.dark_tile);
            let dark_hov = self.hover == Some(Hit::DarkMode);
            let dark_accent = if self.dark_mode { Color::hex(0x5E5CE6) } else { theme::APPLE_ORANGE };
            p.draw_glass_card(dark_tr, CARD_R, t, Some(dark_accent));
            if dark_hov {
                p.fill_rrect(dark_tr, CARD_R, hov_c);
            }
            let ic_glyph = if self.dark_mode { '\u{E708}' } else { '\u{E706}' };
            let ic_col = if dark { dark_accent.lerp(Color::WHITE, 0.35).alpha(t) } else { dark_accent.lerp(Color::BLACK, 0.15).alpha(t) };
            p.icon(ic_glyph, Rect::new(dark_tr.x, dark_tr.y + 11.0, dark_tr.w, 24.0), 18.0, ic_col);
            p.text(
                if self.dark_mode { "Dark" } else { "Light" },
                Rect::new(dark_tr.x + 2.0, dark_tr.y + 37.0, dark_tr.w - 4.0, 16.0),
                Font::display_semibold(11.5),
                ink,
                Align::Center,
            );
            p.text(
                "Mode",
                Rect::new(dark_tr.x + 2.0, dark_tr.y + 52.0, dark_tr.w - 4.0, 14.0),
                Font::ui(10.0),
                dim,
                Align::Center,
            );

            let ns_tr = shift(l.night_tile);
            let ns_hov = self.hover == Some(Hit::NightShift);
            p.draw_glass_card(ns_tr, CARD_R, t, if self.night_shift { Some(theme::APPLE_ORANGE) } else { None });
            if ns_hov && !self.night_shift {
                p.fill_rrect(ns_tr, CARD_R, hov_c);
            }
            let ns_ic_col = if self.night_shift {
                if dark { theme::APPLE_ORANGE.lerp(Color::WHITE, 0.25).alpha(t) } else { Color::hex(0xC66A00).alpha(t) }
            } else {
                ink
            };
            p.icon('\u{F0CE}', Rect::new(ns_tr.x, ns_tr.y + 11.0, ns_tr.w, 24.0), 17.0, ns_ic_col);
            p.text(
                "Night",
                Rect::new(ns_tr.x + 2.0, ns_tr.y + 37.0, ns_tr.w - 4.0, 16.0),
                Font::display_semibold(11.5),
                ink,
                Align::Center,
            );
            p.text(
                if self.night_shift { "Shift On" } else { "Shift" },
                Rect::new(ns_tr.x + 2.0, ns_tr.y + 52.0, ns_tr.w - 4.0, 14.0),
                Font::ui(10.0),
                if self.night_shift { ns_ic_col } else { dim },
                Align::Center,
            );
        }

        // Expandable Wi-Fi list
        if let Some(er) = l.wifi_expand_rect {
            let r = shift(er);
            p.draw_glass_card(r, CARD_R, t, None);
            let (nets, scanning) = self
                .lists
                .lock()
                .map(|g| (g.wifi.clone(), g.wifi_scanning))
                .unwrap_or_default();
            if nets.is_empty() {
                let msg = if scanning { "Scanning for networks…" } else { "No networks found" };
                p.text(msg, r, Font::ui(12.0), dim, Align::Center);
            } else {
                for (i, net) in nets.iter().take(6).enumerate() {
                    let rr = Rect::new(r.x + 6.0, r.y + 6.0 + i as f32 * 30.0, r.w - 12.0, 28.0);
                    if self.hover == Some(Hit::WifiNet(i)) {
                        p.fill_rrect(rr, 7.0, hov_c);
                    }
                    let ic_c = if net.connected { accent.alpha(t) } else { ink };
                    p.icon(signal_glyph(net.signal), Rect::new(rr.x + 4.0, rr.y, 22.0, rr.h), 13.5, ic_c);
                    let name_r = Rect::new(rr.x + 30.0, rr.y, (rr.w - 64.0).max(0.0), rr.h);
                    p.push_clip(name_r);
                    p.text(
                        &net.ssid,
                        name_r,
                        if net.connected { Font::display_semibold(12.5) } else { Font::ui(12.5) },
                        ic_c,
                        Align::Left,
                    );
                    p.pop_clip();
                    if net.connected {
                        p.icon('\u{E73E}', Rect::new(rr.right() - 24.0, rr.y, 20.0, rr.h), 12.0, accent.alpha(t));
                    } else if net.secured {
                        p.icon('\u{E72E}', Rect::new(rr.right() - 24.0, rr.y, 20.0, rr.h), 11.0, muted_c);
                    }
                }
            }
        }

        // Expandable Bluetooth list
        if let Some(er) = l.bt_expand_rect {
            let r = shift(er);
            p.draw_glass_card(r, CARD_R, t, None);
            let (devs, loading) = self
                .lists
                .lock()
                .map(|g| (g.bt.clone(), g.bt_loading))
                .unwrap_or_default();
            if devs.is_empty() {
                let msg = if loading { "Loading paired devices…" } else { "No paired devices" };
                p.text(msg, r, Font::ui(12.0), dim, Align::Center);
            } else {
                for (i, d) in devs.iter().take(6).enumerate() {
                    let rr = Rect::new(r.x + 6.0, r.y + 6.0 + i as f32 * 30.0, r.w - 12.0, 28.0);
                    if self.hover == Some(Hit::BtDev(i)) {
                        p.fill_rrect(rr, 7.0, hov_c);
                    }
                    let ic_c = if d.connected { accent.alpha(t) } else { ink };
                    p.icon(bt_glyph(d.kind), Rect::new(rr.x + 4.0, rr.y, 22.0, rr.h), 13.5, ic_c);
                    let name_r = Rect::new(rr.x + 30.0, rr.y, (rr.w - 92.0).max(0.0), rr.h);
                    p.push_clip(name_r);
                    p.text(&d.name, name_r, Font::ui(12.5), ink, Align::Left);
                    p.pop_clip();
                    let status = if d.connected { "Connected" } else { "Paired" };
                    let sc = if d.connected {
                        if dark { theme::APPLE_GREEN.alpha(t) } else { Color::hex(0x148F3A).alpha(t) }
                    } else {
                        muted_c
                    };
                    p.text(status, Rect::new(rr.right() - 62.0, rr.y, 58.0, rr.h), Font::ui(11.0), sc, Align::Right);
                }
            }
        }

        // Expandable Hotspot connected devices drawer
        if let Some(er) = l.hs_expand_rect {
            let r = shift(er);
            p.draw_glass_card(r, CARD_R, t, None);
            let hs = self.lists.lock().map(|g| g.hotspot.clone()).unwrap_or_default();

            let ssid_lbl = if hs.ssid.is_empty() { "Personal Hotspot".into() } else { hs.ssid.clone() };
            let hdr_r = Rect::new(r.x + 12.0, r.y + 8.0, r.w - 92.0, 16.0);
            p.push_clip(hdr_r);
            p.text(&ssid_lbl, hdr_r, Font::display_semibold(12.0), ink, Align::Left);
            p.pop_clip();

            let state_lbl = if hs.on { format!("{} connected", hs.clients) } else { "Off".into() };
            let sc = if hs.on {
                if dark { theme::APPLE_GREEN.alpha(t) } else { Color::hex(0x148F3A).alpha(t) }
            } else {
                muted_c
            };
            p.text(&state_lbl, Rect::new(r.right() - 92.0, r.y + 8.0, 80.0, 16.0), Font::display_medium(10.5), sc, Align::Right);

            if !hs.passphrase.is_empty() {
                p.text(
                    &format!("Password: {}", hs.passphrase),
                    Rect::new(r.x + 12.0, r.y + 24.0, r.w - 24.0, 14.0),
                    Font::ui(10.0),
                    dim,
                    Align::Left,
                );
            }
            p.line(r.x + 12.0, r.y + 42.0, r.right() - 12.0, r.y + 42.0, 0.75, div_c);

            if hs.connected_devices.is_empty() {
                let msg = if hs.on { "No devices connected" } else { "Turn on Hotspot to share connection" };
                p.text(msg, Rect::new(r.x + 12.0, r.y + 45.0, r.w - 24.0, 26.0), Font::ui(11.5), dim, Align::Center);
            } else {
                for (i, dev) in hs.connected_devices.iter().take(6).enumerate() {
                    let rr = Rect::new(r.x + 8.0, r.y + 45.0 + i as f32 * 30.0, r.w - 16.0, 28.0);
                    p.icon('\u{E8EA}', Rect::new(rr.x + 4.0, rr.y, 20.0, rr.h), 13.0, theme::APPLE_GREEN.alpha(t));
                    let nr = Rect::new(rr.x + 28.0, rr.y, rr.w - 134.0, rr.h);
                    p.push_clip(nr);
                    p.text(&dev.name, nr, Font::display_medium(12.0), ink, Align::Left);
                    p.pop_clip();
                    p.text(&dev.mac, Rect::new(rr.right() - 104.0, rr.y, 100.0, rr.h), Font::ui(10.0), muted_c, Align::Right);
                }
            }

            if let Some(sb) = l.hs_settings_btn {
                let sb = shift(sb);
                p.line(r.x + 12.0, sb.y - 2.0, r.right() - 12.0, sb.y - 2.0, 0.75, div_c);
                let c = if self.hover == Some(Hit::HotspotSettings) { ink } else { accent.alpha(t) };
                p.text("Mobile Hotspot Settings ↗", sb, Font::display_medium(11.0), c, Align::Center);
            }
        }

        // 1C. Quick Controls Strip (Airplane, Energy, Capture, Cast)
        for (hit, label, glyph, tr) in &l.quick_tiles {
            let tr = shift(*tr);
            let (active, tile_accent) = match hit {
                Hit::Airplane => (self.airplane == Some(true), theme::APPLE_ORANGE),
                Hit::EnergySaver => (self.energy_saver, theme::APPLE_GREEN),
                _ => (false, accent),
            };
            p.draw_glass_card(tr, 14.0, t, if active { Some(tile_accent) } else { None });
            if self.hover.as_ref() == Some(hit) && !active {
                p.fill_rrect(tr, 14.0, hov_c);
            }
            let ic_c = if active {
                if dark { tile_accent.lerp(Color::WHITE, 0.25).alpha(t) } else { tile_accent.lerp(Color::BLACK, 0.18).alpha(t) }
            } else {
                ink
            };
            p.icon(*glyph, Rect::new(tr.x, tr.y + 6.0, tr.w, 22.0), 15.0, ic_c);
            p.text(*label, Rect::new(tr.x + 2.0, tr.y + 29.0, tr.w - 4.0, 16.0), Font::display_medium(10.5), sub, Align::Center);
        }

        // 2. Display Brightness Card
        {
            let card = shift(l.bright_card);
            p.draw_glass_card(card, CARD_R, t, None);
            p.text("Display", Rect::new(card.x + 12.0, card.y + 6.0, 140.0, 17.0), Font::display_semibold(12.0), ink, Align::Left);
            if let Some(b) = self.brightness {
                let pct = format!("{}%", (b * 100.0).round() as i32);
                p.text(&pct, Rect::new(card.right() - 52.0, card.y + 6.0, 40.0, 17.0), Font::display_medium(11.5), dim, Align::Right);
                draw_apple_pill_slider(p, shift(l.bright_track), b, '\u{E706}', true, false, t);
            } else {
                let msg = if self.brightness_unsupported { "Unavailable" } else { "…" };
                p.text(msg, Rect::new(card.right() - 88.0, card.y + 6.0, 76.0, 17.0), Font::ui(11.0), muted_c, Align::Right);
                draw_apple_pill_slider(p, shift(l.bright_track), 0.0, '\u{E706}', false, false, t);
            }
        }

        // 3. Sound Volume Card
        {
            let card = shift(l.vol_card);
            p.draw_glass_card(card, CARD_R, t, None);
            let vol = self.volume.unwrap_or(0.0);
            let active_dev = self
                .audio_devices
                .iter()
                .find(|d| d.default)
                .map(|d| d.name.as_str())
                .unwrap_or("Sound");
            let hdr_r = Rect::new(card.x + 12.0, card.y + 6.0, card.w - 70.0, 17.0);
            p.push_clip(hdr_r);
            p.text(active_dev, hdr_r, Font::display_semibold(12.0), ink, Align::Left);
            p.pop_clip();
            let pct = if self.muted { "Muted".into() } else { format!("{}%", (vol * 100.0).round() as i32) };
            p.text(&pct, Rect::new(card.right() - 56.0, card.y + 6.0, 44.0, 17.0), Font::display_medium(11.5), dim, Align::Right);

            draw_apple_pill_slider(
                p,
                shift(l.vol_track),
                if self.muted { 0.0 } else { vol },
                volume_glyph(vol, self.muted),
                self.volume.is_some(),
                self.muted,
                t,
            );

            let chev_r = shift(l.vol_chevron);
            let chev_bg = if self.hover == Some(Hit::AudioExpand) || self.expanded == Expanded::Audio {
                hov_c
            } else {
                idle_c
            };
            p.fill_circle(chev_r.cx(), chev_r.cy(), 12.0, chev_bg);
            let ch = if self.expanded == Expanded::Audio { '\u{E70E}' } else { '\u{E7F5}' };
            p.icon(ch, chev_r, 11.5, ink);
        }

        // Audio output devices list
        if let Some(er) = l.audio_expand_rect {
            let r = shift(er);
            p.draw_glass_card(r, CARD_R, t, None);
            if self.audio_devices.is_empty() {
                p.text("No audio outputs", r, Font::ui(12.0), dim, Align::Center);
            } else {
                for (i, d) in self.audio_devices.iter().take(6).enumerate() {
                    let rr = Rect::new(r.x + 6.0, r.y + 6.0 + i as f32 * 30.0, r.w - 12.0, 28.0);
                    if self.hover == Some(Hit::AudioDev(i)) {
                        p.fill_rrect(rr, 7.0, hov_c);
                    }
                    let c = if d.default { accent.alpha(t) } else { ink };
                    p.icon('\u{E7F5}', Rect::new(rr.x + 4.0, rr.y, 22.0, rr.h), 13.5, c);
                    let nr = Rect::new(rr.x + 30.0, rr.y, (rr.w - 58.0).max(0.0), rr.h);
                    p.push_clip(nr);
                    p.text(&d.name, nr, if d.default { Font::display_semibold(12.5) } else { Font::ui(12.5) }, c, Align::Left);
                    p.pop_clip();
                    if d.default {
                        p.icon('\u{E73E}', Rect::new(rr.right() - 24.0, rr.y, 20.0, rr.h), 12.0, accent.alpha(t));
                    }
                }
            }
        }

        // 4. Now Playing Media Card
        {
            let card = shift(l.media_card);
            p.draw_glass_card(card, CARD_R, t, None);
            let art_r = Rect::new(card.x + 10.0, card.y + 9.0, 46.0, 46.0);
            if let Some(bmp) = &self.art_bmp {
                if p.push_rrect_clip(art_r, 9.0) {
                    p.image(bmp, art_r, t);
                    p.pop_rrect_clip();
                }
                p.stroke_rrect(art_r, 9.0, 0.8, div_c);
            } else {
                p.fill_rrect(art_r, 9.0, idle_c);
                p.icon('\u{E8D6}', art_r, 18.0, dim);
            }
            if let Some(np) = &self.now_playing {
                let tx = art_r.right() + 10.0;
                let tw = (l.media_prev.x - tx - 6.0).max(0.0);
                let title_r = Rect::new(tx, card.y + 12.0, tw, 19.0);
                p.push_clip(title_r);
                let title = if np.title.is_empty() { "Playing" } else { np.title.as_str() };
                p.text(title, title_r, Font::display_semibold(12.5), ink, Align::Left);
                p.pop_clip();

                let sub_txt = if !np.artist.is_empty() {
                    np.artist.as_str()
                } else if !np.app.is_empty() {
                    np.app.as_str()
                } else {
                    "Media"
                };
                let sub_r = Rect::new(tx, card.y + 32.0, tw, 17.0);
                p.push_clip(sub_r);
                p.text(sub_txt, sub_r, Font::ui(11.5), dim, Align::Left);
                p.pop_clip();

                let controls = [
                    (shift(l.media_prev), '\u{E892}', Hit::MediaPrev),
                    (shift(l.media_play), if np.playing { '\u{E769}' } else { '\u{E768}' }, Hit::MediaPlayPause),
                    (shift(l.media_next), '\u{E893}', Hit::MediaNext),
                ];
                for (br, glyph, hit) in controls {
                    if self.hover == Some(hit) {
                        p.fill_circle(br.cx(), br.cy(), 13.0, hov_c);
                    }
                    p.icon(glyph, br, 13.0, ink);
                }
            } else {
                let tx = art_r.right() + 10.0;
                let tw = card.right() - tx - 10.0;
                p.text("Not Playing", Rect::new(tx, card.y + 13.0, tw, 19.0), Font::display_semibold(12.5), sub, Align::Left);
                p.text("Music & video controls appear here", Rect::new(tx, card.y + 32.0, tw, 17.0), Font::ui(11.0), muted_c, Align::Left);
            }
        }

        // 5. Battery & System Settings Footer
        {
            let fr = shift(l.footer_rect);
            if let Some(b) = self.battery {
                p.draw_macos_battery(Rect::new(fr.x + 2.0, fr.y, 26.0, fr.h), b.percent, b.charging, b.on_ac, b.saver, t);
                let state = if b.charging {
                    "Charging"
                } else if b.on_ac {
                    "Plugged In"
                } else if b.saver {
                    "Energy Saver"
                } else {
                    "On Battery"
                };
                let label = format!("{}%  ·  {}", b.percent, state);
                p.text(&label, Rect::new(fr.x + 34.0, fr.y, fr.w - 128.0, fr.h), Font::display_medium(12.0), sub, Align::Left);
            } else {
                p.icon('\u{E83E}', Rect::new(fr.x + 2.0, fr.y, 24.0, fr.h), 15.0, dim);
                p.text("AC Power", Rect::new(fr.x + 30.0, fr.y, fr.w - 124.0, fr.h), Font::display_medium(12.0), sub, Align::Left);
            }

            let sb = shift(l.settings_btn);
            let sb_hov = self.hover == Some(Hit::OpenSettings);
            p.fill_rrect(sb, 13.0, if sb_hov { hov_c } else { idle_c });
            p.stroke_rrect(sb, 13.0, 0.75, div_c);
            p.icon('\u{E713}', Rect::new(sb.x + 7.0, sb.y, 16.0, sb.h), 12.5, sub);
            p.text("Settings", Rect::new(sb.x + 24.0, sb.y, sb.w - 30.0, sb.h), Font::display_medium(11.5), sub, Align::Left);
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleControlCenter { x, y }) => {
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
            Event::App(AppEvent::StatusChanged)
            | Event::App(AppEvent::Resumed)
            | Event::App(AppEvent::ThemeChanged)
            | Event::App(AppEvent::ConfigChanged) => {
                self.dark_mode = theme::is_dark();
                if cx.is_visible() {
                    self.refresh_local();
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::GraphicsReset) => {
                self.art_bmp = None;
                self.art_dirty = true;
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::Deactivated => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::MouseMove { x, y } => {
                if let Some(drag) = self.dragging {
                    // A lost MouseUp (capture stolen) must not leave the slider stuck.
                    let down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 != 0;
                    if !down {
                        self.end_drag(cx);
                        self.pressed = None;
                        return;
                    }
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
                let hit = self.hit_test(*x, *y);
                self.pressed = hit.clone();
                match hit {
                    Some(Hit::BrightnessSlider) if !self.brightness_unsupported => {
                        self.dragging = Some(DragSlider::Brightness);
                        cx.capture(true);
                        self.apply_slider(cx, DragSlider::Brightness, *x);
                    }
                    Some(Hit::VolumeSlider) => {
                        self.dragging = Some(DragSlider::Volume);
                        cx.capture(true);
                        self.apply_slider(cx, DragSlider::Volume, *x);
                    }
                    _ => {}
                }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                if self.end_drag(cx) {
                    self.pressed = None;
                    return;
                }
                let pressed = self.pressed.take();
                let Some(hit) = self.hit_test(*x, *y) else { return };
                if pressed.as_ref() != Some(&hit) {
                    return;
                }
                match hit {
                    Hit::WifiToggle => {
                        let next = !self.wifi_on.unwrap_or(self.net.kind == NetKind::Wifi);
                        self.wifi_on = Some(next);
                        radios::set_on(RadioKind::Wifi, next);
                        cx.invalidate();
                    }
                    Hit::WifiExpand => {
                        self.expanded = if self.expanded == Expanded::Wifi { Expanded::None } else { Expanded::Wifi };
                        if self.expanded == Expanded::Wifi {
                            self.start_wifi_scan(cx.hwnd());
                        }
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::BtToggle => {
                        let next = self.bt_on != Some(true);
                        self.bt_on = Some(next);
                        radios::set_on(RadioKind::Bluetooth, next);
                        cx.invalidate();
                    }
                    Hit::BtExpand => {
                        self.expanded = if self.expanded == Expanded::Bluetooth { Expanded::None } else { Expanded::Bluetooth };
                        if self.expanded == Expanded::Bluetooth {
                            self.start_bt_query(cx.hwnd());
                        }
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::HotspotToggle => {
                        let (cur, busy) =
                            self.lists.lock().map(|g| (g.hotspot.on, g.hotspot.busy)).unwrap_or((false, true));
                        if !busy {
                            self.toggle_hotspot(cx.hwnd(), !cur);
                            cx.invalidate();
                        }
                    }
                    Hit::HotspotExpand => {
                        self.expanded = if self.expanded == Expanded::Hotspot { Expanded::None } else { Expanded::Hotspot };
                        if self.expanded == Expanded::Hotspot {
                            self.refresh_hotspot(cx.hwnd());
                        }
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::HotspotSettings => {
                        power::open("ms-settings:network-mobilehotspot");
                        self.close(cx);
                    }
                    Hit::Dnd => {
                        let next = self.dnd != Some(true);
                        self.dnd = Some(next);
                        let target = cx.hwnd().0 as isize;
                        focus::set(next, move || unsafe {
                            let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(1), LPARAM(0));
                        });
                        cx.invalidate();
                    }
                    Hit::DarkMode => {
                        let next_dark = !self.dark_mode;
                        self.dark_mode = next_dark;
                        toggle_dark_light_mode(next_dark);
                        cx.invalidate();
                    }
                    Hit::NightShift => {
                        let next = !self.night_shift;
                        self.night_shift = next;
                        std::thread::spawn(move || {
                            let _ = appearance::set_night_shift(next);
                            app::post_status();
                        });
                        cx.invalidate();
                    }
                    Hit::Airplane => {
                        let next = self.airplane != Some(true);
                        self.airplane = Some(next);
                        radios::set_airplane(next);
                        cx.invalidate();
                    }
                    Hit::EnergySaver => {
                        self.energy_saver = !self.energy_saver;
                        toggle_energy_saver(self.energy_saver, cx.hwnd());
                        cx.invalidate();
                    }
                    Hit::Screenshot => {
                        self.close(cx);
                        // Let the panel leave the screen before the snipping overlay freezes it.
                        std::thread::spawn(|| {
                            std::thread::sleep(std::time::Duration::from_millis(150));
                            power::open("ms-screenclip:");
                        });
                    }
                    Hit::ScreenCast => {
                        self.close(cx);
                        press_win_k();
                    }
                    Hit::MuteToggle => {
                        self.muted = !self.muted;
                        audio::set_muted(self.muted);
                        if !audio::is_watching() {
                            app::post_status();
                        }
                        cx.invalidate();
                    }
                    Hit::AudioExpand => {
                        self.expanded = if self.expanded == Expanded::Audio { Expanded::None } else { Expanded::Audio };
                        if self.expanded == Expanded::Audio {
                            self.audio_devices = audio::devices();
                        }
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::WifiNet(i) => {
                        let net = self.lists.lock().ok().and_then(|g| g.wifi.get(i).cloned());
                        if let Some(net) = net {
                            if let Some(profile) = net.profile {
                                let target = cx.hwnd().0 as isize;
                                std::thread::spawn(move || {
                                    let _ = wifi_list::connect(&profile);
                                    unsafe {
                                        let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(1), LPARAM(0));
                                    }
                                });
                            } else {
                                power::open("ms-settings:network-wifi");
                                self.close(cx);
                            }
                        }
                    }
                    Hit::BtDev(_) => {
                        power::open("ms-settings:bluetooth");
                        self.close(cx);
                    }
                    Hit::AudioDev(i) => {
                        if let Some(dev) = self.audio_devices.get(i).cloned() {
                            if audio::set_default(&dev.id) {
                                self.refresh_local();
                                app::post_status();
                                cx.invalidate();
                            }
                        }
                    }
                    // The media session watcher reports the new state once it lands.
                    Hit::MediaPrev => media::previous(),
                    Hit::MediaPlayPause => media::play_pause(),
                    Hit::MediaNext => media::next(),
                    Hit::OpenSettings => {
                        self.close(cx);
                        cx.post(AppEvent::ToggleSettings);
                    }
                    Hit::BrightnessSlider | Hit::VolumeSlider => {}
                }
            }
            Event::Wheel { x, y, delta } => {
                let l = self.compute_layout();
                if l.bright_card.contains(*x, *y) && !self.brightness_unsupported {
                    let cur = self.brightness.unwrap_or(0.5);
                    let v = (cur + delta * 0.05).clamp(0.0, 1.0);
                    self.brightness = Some(v);
                    brightness::set_brightness(v);
                    app::post_status();
                    cx.invalidate();
                } else if l.vol_card.contains(*x, *y) {
                    let cur = self.volume.unwrap_or(0.5);
                    let v = (cur + delta * 0.05).clamp(0.0, 1.0);
                    self.volume = Some(v);
                    if *delta > 0.0 && self.muted {
                        self.muted = false;
                        audio::set_muted(false);
                    }
                    audio::set_volume(v);
                    if !audio::is_watching() {
                        app::post_status();
                    }
                    cx.invalidate();
                }
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                self.glass.set_opacity(self.open_spring.value.clamp(0.0, 1.0));
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } => {
                let m = *msg;
                if m == WM_KEYDOWN && *wparam as u16 == VK_ESCAPE.0 {
                    self.close(cx);
                } else if m == WM_CC_SYNC {
                    if *wparam != 0 {
                        app::post_status();
                    }
                    if cx.is_visible() {
                        self.refresh_local();
                        cx.invalidate();
                    }
                } else if m == WM_CC_WIFI_LIST || m == WM_CC_BT_LIST || m == WM_CC_HOTSPOT {
                    if cx.is_visible() {
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- Personal Hotspot (WinRT TetheringManager)

fn run_hotspot_ps(action: &str) -> Option<HotspotState> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let script = format!(
        r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$at = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }})[0]
function Aw($t, $ty) {{ $m = $at.MakeGenericMethod($ty); $nt = $m.Invoke($null, @($t)); $nt.Wait(8000) | Out-Null; $nt.Result }}
$ni = [Windows.Networking.Connectivity.NetworkInformation,Windows.Networking.Connectivity,ContentType=WindowsRuntime]
$tm = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager,Windows.Networking.NetworkOperators,ContentType=WindowsRuntime]
$p = $ni::GetInternetConnectionProfile()
if (-not $p) {{ $p = $ni::GetConnectionProfiles() | Where-Object {{ $_.ProfileName -like 'vEthernet*' }} | Select-Object -First 1 }}
if (-not $p) {{ exit 1 }}
$m = $tm::CreateFromConnectionProfile($p)
$act = '{action}'
if ($act -eq 'on' -and $m.TetheringOperationalState -ne 'On') {{
    Aw ($m.StartTetheringAsync()) ([Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult]) | Out-Null
}} elseif ($act -eq 'off' -and $m.TetheringOperationalState -eq 'On') {{
    Aw ($m.StopTetheringAsync()) ([Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult]) | Out-Null
}}
$st = if ($m.TetheringOperationalState -eq 'On') {{ '1' }} else {{ '0' }}
$cc = $m.ClientCount
$cfg = $m.GetCurrentAccessPointConfiguration()
Write-Output "HDR|$st|$cc|$($cfg.Ssid)|$($cfg.Passphrase)"
try {{
    foreach ($c in $m.GetTetheringClients()) {{
        $hn = ($c.HostNames | ForEach-Object {{ $_.DisplayName }} | Select-Object -First 1)
        if (-not $hn) {{ $hn = 'Connected device' }}
        Write-Output "CLI|$hn|$($c.MacAddress)"
    }}
}} catch {{}}
"#
    );
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let txt = String::from_utf8_lossy(&out.stdout);
    let mut state = HotspotState::default();
    let mut got_hdr = false;
    for line in txt.lines() {
        // The passphrase is last and may itself contain '|'.
        let parts: Vec<&str> = line.splitn(5, '|').collect();
        match parts.first().copied() {
            Some("HDR") if parts.len() >= 5 => {
                got_hdr = true;
                state.on = parts[1].trim() == "1";
                state.clients = parts[2].trim().parse::<u32>().unwrap_or(0);
                state.ssid = parts[3].trim().to_string();
                state.passphrase = parts[4].trim().to_string();
            }
            Some("CLI") if parts.len() >= 3 => {
                state.connected_devices.push(HotspotClient {
                    name: parts[1].trim().to_string(),
                    mac: parts[2].trim().to_string(),
                });
            }
            _ => {}
        }
    }
    if got_hdr { Some(state) } else { None }
}

fn query_hotspot_status() -> Option<HotspotState> {
    run_hotspot_ps("status")
}

fn set_hotspot_enabled(want_on: bool) -> Option<HotspotState> {
    run_hotspot_ps(if want_on { "on" } else { "off" })
}
