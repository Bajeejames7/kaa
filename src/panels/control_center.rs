//! Control Centre popup (~340 DIP, right-aligned under the top bar).
//!
//! - Wi-Fi & Bluetooth cards with round toggles + expandable network / paired-device lists
//! - Quick toggles: Do Not Disturb, Airplane mode, Energy saver
//! - Display brightness slider (WMI)
//! - Volume slider with mute button + expandable output device picker (IPolicyConfig)
//! - Now Playing tile (`sys::media`)
//! - Battery footer (`sys::battery`)

use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{s, w, GUID, Result};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_KEYDOWN};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::Glass;
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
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
const CARD_R: f32 = 11.0;

const WM_CC_SYNC: u32 = WM_APP + 0x310;
const WM_CC_WIFI_LIST: u32 = WM_APP + 0x311;
const WM_CC_BT_LIST: u32 = WM_APP + 0x312;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expanded {
    None,
    Wifi,
    Bluetooth,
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
    Dnd,
    Airplane,
    EnergySaver,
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
    BatterySettings,
}

struct AsyncLists {
    wifi: Vec<WifiNetwork>,
    wifi_scanning: bool,
    bt: Vec<BtDevice>,
    bt_loading: bool,
}

struct ControlCenterView {
    glass: Glass,
    anchor: (i32, i32),
    open_spring: Spring,
    expanded: Expanded,
    dragging: Option<DragSlider>,
    hover: Option<Hit>,

    // Cached snapshots read on open & StatusChanged.
    wifi_on: Option<bool>,
    bt_on: Option<bool>,
    airplane: Option<bool>,
    dnd: Option<bool>,
    energy_saver: bool,
    net: Network,
    brightness: Option<f32>,
    brightness_unsupported: bool,
    volume: Option<f32>,
    muted: bool,
    audio_devices: Vec<AudioDevice>,
    now_playing: Option<NowPlaying>,
    battery: Option<Battery>,

    // Album art bitmap cache.
    art_sig: Option<(String, usize)>,
    art_bmp: Option<ID2D1Bitmap1>,
    art_dirty: bool,

    // Shared async lists populated by worker threads.
    lists: Arc<Mutex<AsyncLists>>,
    last_bounds_px: (i32, i32, i32, i32),
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (440.0 * s).round() as i32;
    let rad_px = (theme::PANEL_RADIUS * s).round() as i32;

    let glass = Glass::create(theme::GLASS_TINT, rad_px, 0, 0, w_px, h_px)?;
    let view = ControlCenterView {
        glass,
        anchor: (mon.rect.right - (40.0 * s).round() as i32, (30.0 * s).round() as i32),
        open_spring: Spring::bouncy(0.0),
        expanded: Expanded::None,
        dragging: None,
        hover: None,
        wifi_on: radios::is_on(RadioKind::Wifi),
        bt_on: radios::is_on(RadioKind::Bluetooth),
        airplane: radios::airplane(),
        dnd: focus::is_on(),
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
        })),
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

    // Hook background radio & brightness notifications back to the UI thread.
    let target = surface.hwnd.0 as isize;
    radios::on_change(move || unsafe {
        let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(1), LPARAM(0));
    });
    brightness::on_change(move || unsafe {
        let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(0), LPARAM(0));
    });

    Ok(surface)
}

// ---------------------------------------------------------------- best-effort energy saver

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

fn read_energy_saver() -> bool {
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

fn toggle_energy_saver(enable: bool, notify_hwnd: HWND) {
    let target = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        // 1. Switch power overlay scheme between Best Power Efficiency and Balanced.
        if let Some(set) = overlay_api().set {
            let guid = if enable { GUID_POWER_EFFICIENCY } else { GUID_POWER_BALANCED };
            unsafe {
                let _ = set(&guid);
            }
        }
        // 2. Also update Battery Saver threshold when on battery (best effort, hidden console).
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
        unsafe {
            let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(1), LPARAM(0));
        }
    });
}

// ---------------------------------------------------------------- layout & hit regions

struct Layout {
    total_h: f32,
    wifi_card: Rect,
    wifi_toggle: Rect,
    wifi_expand_rect: Option<Rect>,
    bt_card: Rect,
    bt_toggle: Rect,
    bt_expand_rect: Option<Rect>,
    dnd_tile: Rect,
    air_tile: Rect,
    saver_tile: Rect,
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
    battery_btn: Rect,
    hits: Vec<(Hit, Rect)>,
}

impl ControlCenterView {
    fn refresh_local(&mut self) {
        audio::refresh();
        self.wifi_on = radios::is_on(RadioKind::Wifi);
        self.bt_on = radios::is_on(RadioKind::Bluetooth);
        self.airplane = radios::airplane();
        self.dnd = focus::is_on();
        self.energy_saver = read_energy_saver();
        self.net = network::status();
        self.brightness = brightness::brightness();
        self.brightness_unsupported = brightness::unsupported();
        self.volume = audio::volume();
        self.muted = audio::muted();
        self.audio_devices = audio::devices();
        self.battery = battery::battery();

        let np = media::now_playing();
        let new_sig = np.as_ref().and_then(|n| {
            n.thumbnail.as_ref().map(|(_, _, px)| (format!("{}-{}", n.title, n.artist), px.len()))
        });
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
        let mut y = PAD;
        let mut hits = Vec::new();

        // 1. Connectivity cards (Wi-Fi + Bluetooth side by side, 2 stacked rows inside a card or 2 full-width rows).
        // Full-width rows with round toggle + subtitle + expand chevron give great clarity and room for SSID/device.
        let row_h = 46.0;
        let wifi_card = Rect::new(PAD, y, inner_w, row_h);
        let wifi_toggle = Rect::new(wifi_card.x + 10.0, wifi_card.y + 7.0, 32.0, 32.0);
        hits.push((Hit::WifiToggle, wifi_toggle));
        hits.push((
            Hit::WifiExpand,
            Rect::new(wifi_toggle.right() + 4.0, wifi_card.y, wifi_card.right() - wifi_toggle.right() - 4.0, row_h),
        ));
        y += row_h + 6.0;

        let wifi_expand_rect = if self.expanded == Expanded::Wifi {
            let count = self.lists.lock().map(|g| g.wifi.len()).unwrap_or(0).min(6);
            let list_h = if count == 0 { 36.0 } else { count as f32 * 30.0 + 10.0 };
            let r = Rect::new(PAD, y, inner_w, list_h);
            for i in 0..count {
                hits.push((Hit::WifiNet(i), Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 30.0, r.w - 12.0, 28.0)));
            }
            y += list_h + 6.0;
            Some(r)
        } else {
            None
        };

        let bt_card = Rect::new(PAD, y, inner_w, row_h);
        let bt_toggle = Rect::new(bt_card.x + 10.0, bt_card.y + 7.0, 32.0, 32.0);
        hits.push((Hit::BtToggle, bt_toggle));
        hits.push((
            Hit::BtExpand,
            Rect::new(bt_toggle.right() + 4.0, bt_card.y, bt_card.right() - bt_toggle.right() - 4.0, row_h),
        ));
        y += row_h + GAP;

        let bt_expand_rect = if self.expanded == Expanded::Bluetooth {
            let count = self.lists.lock().map(|g| g.bt.len()).unwrap_or(0).min(6);
            let list_h = if count == 0 { 36.0 } else { count as f32 * 30.0 + 10.0 };
            let r = Rect::new(PAD, y, inner_w, list_h);
            for i in 0..count {
                hits.push((Hit::BtDev(i), Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 30.0, r.w - 12.0, 28.0)));
            }
            y += list_h + GAP;
            Some(r)
        } else {
            None
        };

        // 2. Three quick toggle tiles: Do Not Disturb, Airplane Mode, Energy Saver.
        let tile_gap = 8.0;
        let tile_w = (inner_w - tile_gap * 2.0) / 3.0;
        let tile_h = 54.0;
        let dnd_tile = Rect::new(PAD, y, tile_w, tile_h);
        let air_tile = Rect::new(PAD + tile_w + tile_gap, y, tile_w, tile_h);
        let saver_tile = Rect::new(PAD + (tile_w + tile_gap) * 2.0, y, tile_w, tile_h);
        hits.push((Hit::Dnd, dnd_tile));
        hits.push((Hit::Airplane, air_tile));
        hits.push((Hit::EnergySaver, saver_tile));
        y += tile_h + GAP;

        // 3. Brightness slider card.
        let slider_card_h = 54.0;
        let bright_card = Rect::new(PAD, y, inner_w, slider_card_h);
        let bright_track = Rect::new(bright_card.x + 36.0, bright_card.y + 28.0, bright_card.w - 48.0, 14.0);
        if !self.brightness_unsupported {
            hits.push((Hit::BrightnessSlider, Rect::new(bright_track.x - 4.0, bright_track.y - 6.0, bright_track.w + 8.0, 26.0)));
        }
        y += slider_card_h + GAP;

        // 4. Volume slider card + expandable output device picker.
        let vol_card = Rect::new(PAD, y, inner_w, slider_card_h);
        let vol_mute = Rect::new(vol_card.x + 6.0, vol_card.y + 21.0, 28.0, 26.0);
        let vol_chevron = Rect::new(vol_card.right() - 32.0, vol_card.y + 21.0, 26.0, 26.0);
        let vol_track = Rect::new(vol_card.x + 36.0, vol_card.y + 28.0, vol_card.w - 72.0, 14.0);
        hits.push((Hit::MuteToggle, vol_mute));
        hits.push((Hit::VolumeSlider, Rect::new(vol_track.x - 4.0, vol_track.y - 6.0, vol_track.w + 8.0, 26.0)));
        hits.push((Hit::AudioExpand, vol_chevron));
        y += slider_card_h + 6.0;

        let audio_expand_rect = if self.expanded == Expanded::Audio {
            let count = self.audio_devices.len().min(6);
            let list_h = if count == 0 { 34.0 } else { count as f32 * 30.0 + 10.0 };
            let r = Rect::new(PAD, y, inner_w, list_h);
            for i in 0..count {
                hits.push((Hit::AudioDev(i), Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 30.0, r.w - 12.0, 28.0)));
            }
            y += list_h + GAP;
            Some(r)
        } else {
            y += GAP - 6.0;
            None
        };

        // 5. Now Playing tile.
        let media_h = 66.0;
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

        // 6. Battery footer.
        let footer_h = 30.0;
        let footer_rect = Rect::new(PAD, y, inner_w, footer_h);
        let battery_btn = Rect::new(footer_rect.right() - 28.0, footer_rect.y + 1.0, 28.0, 28.0);
        hits.push((Hit::BatterySettings, battery_btn));
        y += footer_h + PAD;

        Layout {
            total_h: y,
            wifi_card,
            wifi_toggle,
            wifi_expand_rect,
            bt_card,
            bt_toggle,
            bt_expand_rect,
            dnd_tile,
            air_tile,
            saver_tile,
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
            battery_btn,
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
        let gap = (6.0 * s).round() as i32;

        // Right-aligned near the anchor (or monitor right edge), clamped to monitor.
        let x = (ax + (48.0 * s).round() as i32 - w_px).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (ay + gap).clamp(mon.rect.top + margin, mon.rect.bottom - h_px - margin);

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
        self.refresh_local();
        self.refresh_background(cx.hwnd());
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.last_bounds_px = (0, 0, 0, 0);
        self.sync_bounds(cx);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.dragging = None;
        self.hover = None;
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
                let v = ((mouse_x - layout.bright_track.x) / layout.bright_track.w).clamp(0.0, 1.0);
                self.brightness = Some(v);
                brightness::set_brightness(v);
                cx.post(AppEvent::StatusChanged);
                cx.invalidate();
            }
            DragSlider::Volume => {
                let v = ((mouse_x - layout.vol_track.x) / layout.vol_track.w).clamp(0.0, 1.0);
                self.volume = Some(v);
                if self.muted && v > 0.01 {
                    self.muted = false;
                    audio::set_muted(false);
                }
                audio::set_volume(v);
                cx.post(AppEvent::StatusChanged);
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

fn draw_card(p: &mut Painter, r: Rect, alpha: f32) {
    p.fill_rrect(r, CARD_R, theme::SURFACE0.alpha(0.55 * alpha));
    p.stroke_rrect(r, CARD_R, 1.0, theme::TEXT.alpha(0.08 * alpha));
}

fn draw_slider(p: &mut Painter, track: Rect, value: f32, enabled: bool, alpha: f32) {
    let v = value.clamp(0.0, 1.0);
    let cy = track.cy();
    let bar_h = 6.0;
    let bar_r = Rect::new(track.x, cy - bar_h / 2.0, track.w, bar_h);
    p.fill_rrect(bar_r, 3.0, theme::SURFACE2.alpha(0.75 * alpha));
    if enabled {
        let fill_w = (track.w * v).max(bar_h);
        p.fill_rrect(Rect::new(track.x, cy - bar_h / 2.0, fill_w.min(track.w), bar_h), 3.0, theme::ACCENT.alpha(alpha));
        let kx = track.x + (track.w * v).clamp(6.0, track.w - 6.0);
        p.fill_circle(kx, cy, 7.0, theme::TEXT.alpha(alpha));
    }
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

fn battery_glyph(b: &Battery) -> char {
    let level = ((b.percent as u32 + 5) / 10).min(10);
    let base = if b.charging || b.on_ac { 0xEBAB } else if b.saver { 0xEBB6 } else { 0xEBA0 };
    char::from_u32(base + level).unwrap_or('\u{EBA0}')
}

impl View for ControlCenterView {
    fn paint(&mut self, p: &mut Painter) {
        // Upload album art lazily if changed.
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
        let dy = (1.0 - t) * -10.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        // Outer glass stroke.
        p.stroke_rrect(Rect::new(0.0, 0.0, w, h), theme::PANEL_RADIUS, 1.0, theme::TEXT.alpha(0.14 * t));

        let l = self.compute_layout();

        // 1. Wi-Fi row
        {
            let card = shift(l.wifi_card);
            draw_card(p, card, t);
            let on = self.wifi_on == Some(true) || self.net.kind == NetKind::Wifi;
            let tog = shift(l.wifi_toggle);
            let tog_bg = if on { theme::ACCENT.alpha(t) } else { theme::SURFACE1.alpha(0.90 * t) };
            let tog_fg = if on { theme::CRUST.alpha(t) } else { theme::TEXT.alpha(t) };
            p.fill_circle(tog.cx(), tog.cy(), 16.0, tog_bg);
            p.icon('\u{E701}', tog, 15.0, tog_fg);

            let sub = match self.net.kind {
                NetKind::Wifi => self.net.ssid.clone().unwrap_or_else(|| "Connected".into()),
                NetKind::Ethernet => "Ethernet connected".into(),
                NetKind::Disconnected => {
                    if self.wifi_on == Some(false) { "Off".into() } else { "Not connected".into() }
                }
            };
            let tx = tog.right() + 10.0;
            let tw = card.right() - tx - 32.0;
            p.text("Wi-Fi", Rect::new(tx, card.y + 6.0, tw, 17.0), Font::semibold(13.0), theme::TEXT.alpha(t), Align::Left);
            let sub_r = Rect::new(tx, card.y + 23.0, tw, 16.0);
            p.push_clip(sub_r);
            p.text(&sub, sub_r, Font::ui(11.5), theme::SUBTEXT0.alpha(t), Align::Left);
            p.pop_clip();

            let chev = if self.expanded == Expanded::Wifi { '\u{E70E}' } else { '\u{E76C}' };
            let chev_r = Rect::new(card.right() - 30.0, card.y, 24.0, card.h);
            p.icon(chev, chev_r, 11.0, theme::SUBTEXT0.alpha(t));
        }

        // Wi-Fi expanded list
        if let Some(er) = l.wifi_expand_rect {
            let r = shift(er);
            draw_card(p, r, t);
            let (nets, scanning) = self
                .lists
                .lock()
                .map(|g| (g.wifi.clone(), g.wifi_scanning))
                .unwrap_or_default();
            if nets.is_empty() {
                let msg = if scanning { "Scanning for networks…" } else { "No networks found" };
                p.text(msg, r, Font::ui(12.0), theme::SUBTEXT0.alpha(t), Align::Center);
            } else {
                for (i, net) in nets.iter().take(6).enumerate() {
                    let rr = Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 30.0, r.w - 12.0, 28.0);
                    if self.hover == Some(Hit::WifiNet(i)) {
                        p.fill_rrect(rr, 6.0, theme::TEXT.alpha(0.11 * t));
                    }
                    let ic_c = if net.connected { theme::ACCENT.alpha(t) } else { theme::TEXT.alpha(t) };
                    p.icon(signal_glyph(net.signal), Rect::new(rr.x + 4.0, rr.y, 22.0, rr.h), 13.5, ic_c);
                    let name_r = Rect::new(rr.x + 30.0, rr.y, (rr.w - 64.0).max(0.0), rr.h);
                    p.push_clip(name_r);
                    p.text(&net.ssid, name_r, if net.connected { Font::semibold(12.5) } else { Font::ui(12.5) }, ic_c, Align::Left);
                    p.pop_clip();
                    if net.connected {
                        p.icon('\u{E73E}', Rect::new(rr.right() - 24.0, rr.y, 20.0, rr.h), 12.0, theme::ACCENT.alpha(t));
                    } else if net.secured {
                        p.icon('\u{E72E}', Rect::new(rr.right() - 24.0, rr.y, 20.0, rr.h), 11.0, theme::OVERLAY1.alpha(t));
                    }
                }
            }
        }

        // 2. Bluetooth row
        {
            let card = shift(l.bt_card);
            draw_card(p, card, t);
            let on = self.bt_on == Some(true);
            let tog = shift(l.bt_toggle);
            let tog_bg = if on { theme::ACCENT.alpha(t) } else { theme::SURFACE1.alpha(0.90 * t) };
            let tog_fg = if on { theme::CRUST.alpha(t) } else { theme::TEXT.alpha(t) };
            p.fill_circle(tog.cx(), tog.cy(), 16.0, tog_bg);
            p.icon('\u{E702}', tog, 15.0, tog_fg);

            let sub = match self.bt_on {
                Some(true) => "On".to_string(),
                Some(false) => "Off".to_string(),
                None => "Unavailable".to_string(),
            };
            let tx = tog.right() + 10.0;
            let tw = card.right() - tx - 32.0;
            p.text("Bluetooth", Rect::new(tx, card.y + 6.0, tw, 17.0), Font::semibold(13.0), theme::TEXT.alpha(t), Align::Left);
            p.text(&sub, Rect::new(tx, card.y + 23.0, tw, 16.0), Font::ui(11.5), theme::SUBTEXT0.alpha(t), Align::Left);

            let chev = if self.expanded == Expanded::Bluetooth { '\u{E70E}' } else { '\u{E76C}' };
            p.icon(chev, Rect::new(card.right() - 30.0, card.y, 24.0, card.h), 11.0, theme::SUBTEXT0.alpha(t));
        }

        // Bluetooth expanded list
        if let Some(er) = l.bt_expand_rect {
            let r = shift(er);
            draw_card(p, r, t);
            let (devs, loading) = self
                .lists
                .lock()
                .map(|g| (g.bt.clone(), g.bt_loading))
                .unwrap_or_default();
            if devs.is_empty() {
                let msg = if loading { "Loading paired devices…" } else { "No paired devices" };
                p.text(msg, r, Font::ui(12.0), theme::SUBTEXT0.alpha(t), Align::Center);
            } else {
                for (i, d) in devs.iter().take(6).enumerate() {
                    let rr = Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 30.0, r.w - 12.0, 28.0);
                    if self.hover == Some(Hit::BtDev(i)) {
                        p.fill_rrect(rr, 6.0, theme::TEXT.alpha(0.11 * t));
                    }
                    let ic_c = if d.connected { theme::ACCENT.alpha(t) } else { theme::TEXT.alpha(t) };
                    p.icon(bt_glyph(d.kind), Rect::new(rr.x + 4.0, rr.y, 22.0, rr.h), 13.5, ic_c);
                    let name_r = Rect::new(rr.x + 30.0, rr.y, (rr.w - 92.0).max(0.0), rr.h);
                    p.push_clip(name_r);
                    p.text(&d.name, name_r, Font::ui(12.5), theme::TEXT.alpha(t), Align::Left);
                    p.pop_clip();
                    let status = if d.connected { "Connected" } else { "Paired" };
                    let sc = if d.connected { theme::GREEN.alpha(t) } else { theme::OVERLAY1.alpha(t) };
                    p.text(status, Rect::new(rr.right() - 62.0, rr.y, 58.0, rr.h), Font::ui(11.0), sc, Align::Right);
                }
            }
        }

        // 3. Quick toggles row (DND, Airplane, Energy Saver)
        let quick_tiles: [(&str, char, bool, Color, Rect, Hit); 3] = [
            ("Do Not Disturb", '\u{E708}', self.dnd == Some(true), theme::MAUVE, shift(l.dnd_tile), Hit::Dnd),
            ("Airplane", '\u{E709}', self.airplane == Some(true), theme::PEACH, shift(l.air_tile), Hit::Airplane),
            ("Energy Saver", '\u{EC0A}', self.energy_saver, theme::GREEN, shift(l.saver_tile), Hit::EnergySaver),
        ];
        for (label, glyph, active, accent, tr, hit) in quick_tiles {
            let hovered = self.hover == Some(hit);
            let bg = if active {
                accent.alpha(0.24 * t)
            } else if hovered {
                theme::SURFACE1.alpha(0.70 * t)
            } else {
                theme::SURFACE0.alpha(0.55 * t)
            };
            let border = if active { accent.alpha(0.55 * t) } else { theme::TEXT.alpha(0.08 * t) };
            p.fill_rrect(tr, CARD_R, bg);
            p.stroke_rrect(tr, CARD_R, 1.0, border);
            let ic_c = if active { accent.alpha(t) } else { theme::TEXT.alpha(t) };
            p.icon(glyph, Rect::new(tr.x, tr.y + 7.0, tr.w, 22.0), 16.0, ic_c);
            p.text(label, Rect::new(tr.x + 2.0, tr.y + 31.0, tr.w - 4.0, 18.0), Font::medium(10.8), theme::TEXT.alpha(t), Align::Center);
        }

        // 4. Brightness slider
        {
            let card = shift(l.bright_card);
            draw_card(p, card, t);
            p.text("Display", Rect::new(card.x + 12.0, card.y + 5.0, 140.0, 17.0), Font::semibold(12.0), theme::SUBTEXT1.alpha(t), Align::Left);
            if let Some(b) = self.brightness {
                let pct = format!("{}%", (b * 100.0).round() as i32);
                p.text(&pct, Rect::new(card.right() - 52.0, card.y + 5.0, 40.0, 17.0), Font::medium(11.5), theme::SUBTEXT0.alpha(t), Align::Right);
                p.icon('\u{E706}', Rect::new(card.x + 8.0, card.y + 22.0, 24.0, 24.0), 14.5, theme::YELLOW.alpha(t));
                draw_slider(p, shift(l.bright_track), b, true, t);
            } else {
                let msg = if self.brightness_unsupported { "Unavailable" } else { "…" };
                p.text(msg, Rect::new(card.right() - 88.0, card.y + 5.0, 76.0, 17.0), Font::ui(11.0), theme::OVERLAY0.alpha(t), Align::Right);
                p.icon('\u{E706}', Rect::new(card.x + 8.0, card.y + 22.0, 24.0, 24.0), 14.5, theme::OVERLAY0.alpha(t));
                draw_slider(p, shift(l.bright_track), 0.5, false, t);
            }
        }

        // 5. Volume slider + output device chevron
        {
            let card = shift(l.vol_card);
            draw_card(p, card, t);
            let vol = self.volume.unwrap_or(0.0);
            let active_dev = self
                .audio_devices
                .iter()
                .find(|d| d.default)
                .map(|d| d.name.as_str())
                .unwrap_or("Sound");
            let hdr_r = Rect::new(card.x + 12.0, card.y + 5.0, card.w - 68.0, 17.0);
            p.push_clip(hdr_r);
            p.text(active_dev, hdr_r, Font::semibold(12.0), theme::SUBTEXT1.alpha(t), Align::Left);
            p.pop_clip();
            let pct = if self.muted { "Muted".into() } else { format!("{}%", (vol * 100.0).round() as i32) };
            p.text(&pct, Rect::new(card.right() - 56.0, card.y + 5.0, 44.0, 17.0), Font::medium(11.5), theme::SUBTEXT0.alpha(t), Align::Right);

            let mute_r = shift(l.vol_mute);
            if self.hover == Some(Hit::MuteToggle) {
                p.fill_rrect(mute_r, 6.0, theme::TEXT.alpha(0.12 * t));
            }
            let vc = if self.muted { theme::RED.alpha(t) } else { theme::TEXT.alpha(t) };
            p.icon(volume_glyph(vol, self.muted), mute_r, 14.5, vc);

            draw_slider(p, shift(l.vol_track), if self.muted { 0.0 } else { vol }, self.volume.is_some(), t);

            let chev_r = shift(l.vol_chevron);
            if self.hover == Some(Hit::AudioExpand) {
                p.fill_rrect(chev_r, 6.0, theme::TEXT.alpha(0.12 * t));
            }
            let ch = if self.expanded == Expanded::Audio { '\u{E70E}' } else { '\u{E76C}' };
            p.icon(ch, chev_r, 11.0, theme::SUBTEXT0.alpha(t));
        }

        // Audio output devices list
        if let Some(er) = l.audio_expand_rect {
            let r = shift(er);
            draw_card(p, r, t);
            if self.audio_devices.is_empty() {
                p.text("No audio outputs", r, Font::ui(12.0), theme::SUBTEXT0.alpha(t), Align::Center);
            } else {
                for (i, d) in self.audio_devices.iter().take(6).enumerate() {
                    let rr = Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 30.0, r.w - 12.0, 28.0);
                    if self.hover == Some(Hit::AudioDev(i)) {
                        p.fill_rrect(rr, 6.0, theme::TEXT.alpha(0.11 * t));
                    }
                    let c = if d.default { theme::ACCENT.alpha(t) } else { theme::TEXT.alpha(t) };
                    p.icon('\u{E7F5}', Rect::new(rr.x + 4.0, rr.y, 22.0, rr.h), 13.5, c);
                    let nr = Rect::new(rr.x + 30.0, rr.y, (rr.w - 58.0).max(0.0), rr.h);
                    p.push_clip(nr);
                    p.text(&d.name, nr, if d.default { Font::semibold(12.5) } else { Font::ui(12.5) }, c, Align::Left);
                    p.pop_clip();
                    if d.default {
                        p.icon('\u{E73E}', Rect::new(rr.right() - 24.0, rr.y, 20.0, rr.h), 12.0, theme::ACCENT.alpha(t));
                    }
                }
            }
        }

        // 6. Now Playing tile
        {
            let card = shift(l.media_card);
            draw_card(p, card, t);
            let art_r = Rect::new(card.x + 10.0, card.y + 10.0, 46.0, 46.0);
            if let Some(bmp) = &self.art_bmp {
                p.image(bmp, art_r, t);
            } else {
                p.fill_rrect(art_r, 8.0, theme::SURFACE1.alpha(0.85 * t));
                p.icon('\u{E8D6}', art_r, 18.0, theme::SUBTEXT0.alpha(t));
            }
            if let Some(np) = &self.now_playing {
                let tx = art_r.right() + 10.0;
                let tw = (l.media_prev.x - tx - 6.0).max(0.0);
                let title_r = Rect::new(tx, card.y + 13.0, tw, 19.0);
                p.push_clip(title_r);
                let title = if np.title.is_empty() { "Playing" } else { np.title.as_str() };
                p.text(title, title_r, Font::semibold(12.5), theme::TEXT.alpha(t), Align::Left);
                p.pop_clip();

                let sub = if !np.artist.is_empty() {
                    np.artist.as_str()
                } else if !np.app.is_empty() {
                    np.app.as_str()
                } else {
                    "Media"
                };
                let sub_r = Rect::new(tx, card.y + 33.0, tw, 17.0);
                p.push_clip(sub_r);
                p.text(sub, sub_r, Font::ui(11.5), theme::SUBTEXT0.alpha(t), Align::Left);
                p.pop_clip();

                let controls = [
                    (shift(l.media_prev), '\u{E892}', Hit::MediaPrev),
                    (shift(l.media_play), if np.playing { '\u{E769}' } else { '\u{E768}' }, Hit::MediaPlayPause),
                    (shift(l.media_next), '\u{E893}', Hit::MediaNext),
                ];
                for (br, glyph, hit) in controls {
                    if self.hover == Some(hit) {
                        p.fill_circle(br.cx(), br.cy(), 13.0, theme::TEXT.alpha(0.14 * t));
                    }
                    p.icon(glyph, br, 13.0, theme::TEXT.alpha(t));
                }
            } else {
                let tx = art_r.right() + 10.0;
                let tw = card.right() - tx - 10.0;
                p.text("Nothing Playing", Rect::new(tx, card.y + 14.0, tw, 19.0), Font::semibold(12.5), theme::SUBTEXT0.alpha(t), Align::Left);
                p.text("Media controls appear here", Rect::new(tx, card.y + 33.0, tw, 17.0), Font::ui(11.0), theme::OVERLAY0.alpha(t), Align::Left);
            }
        }

        // 7. Battery footer
        {
            let fr = shift(l.footer_rect);
            if let Some(b) = self.battery {
                let c = if b.percent <= 15 && !b.on_ac { theme::RED.alpha(t) } else { theme::TEXT.alpha(t) };
                p.icon(battery_glyph(&b), Rect::new(fr.x + 2.0, fr.y, 24.0, fr.h), 16.0, c);
                let state = if b.charging {
                    "Charging"
                } else if b.on_ac {
                    "Plugged in"
                } else if b.saver {
                    "Energy saver"
                } else {
                    "On battery"
                };
                let label = format!("{}%  ·  {}", b.percent, state);
                p.text(&label, Rect::new(fr.x + 30.0, fr.y, fr.w - 64.0, fr.h), Font::medium(12.0), theme::SUBTEXT1.alpha(t), Align::Left);
            } else {
                p.icon('\u{E83E}', Rect::new(fr.x + 2.0, fr.y, 24.0, fr.h), 15.0, theme::SUBTEXT0.alpha(t));
                p.text("AC Power", Rect::new(fr.x + 30.0, fr.y, fr.w - 64.0, fr.h), Font::medium(12.0), theme::SUBTEXT1.alpha(t), Align::Left);
            }
            let sb = shift(l.battery_btn);
            if self.hover == Some(Hit::BatterySettings) {
                p.fill_rrect(sb, 6.0, theme::TEXT.alpha(0.12 * t));
            }
            p.icon('\u{E713}', sb, 14.0, theme::SUBTEXT0.alpha(t));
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
            Event::App(AppEvent::StatusChanged) => {
                if cx.is_visible() {
                    self.refresh_local();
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
                let Some(hit) = self.hit_test(*x, *y) else { return };
                match hit {
                    Hit::WifiToggle => {
                        let next = self.wifi_on != Some(true);
                        self.wifi_on = Some(next);
                        radios::set_on(RadioKind::Wifi, next);
                        cx.post(AppEvent::StatusChanged);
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
                        cx.post(AppEvent::StatusChanged);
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
                    Hit::Dnd => {
                        let next = self.dnd != Some(true);
                        self.dnd = Some(next);
                        let target = cx.hwnd().0 as isize;
                        focus::set(next, move || unsafe {
                            let _ = PostMessageW(HWND(target as *mut _), WM_CC_SYNC, WPARAM(1), LPARAM(0));
                        });
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::Airplane => {
                        let next = self.airplane != Some(true);
                        self.airplane = Some(next);
                        radios::set_airplane(next);
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::EnergySaver => {
                        self.energy_saver = !self.energy_saver;
                        toggle_energy_saver(self.energy_saver, cx.hwnd());
                        cx.post(AppEvent::StatusChanged);
                        cx.invalidate();
                    }
                    Hit::MuteToggle => {
                        self.muted = !self.muted;
                        audio::set_muted(self.muted);
                        cx.post(AppEvent::StatusChanged);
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
                                cx.post(AppEvent::StatusChanged);
                                cx.invalidate();
                            }
                        }
                    }
                    Hit::MediaPrev => {
                        media::previous();
                        cx.post(AppEvent::StatusChanged);
                    }
                    Hit::MediaPlayPause => {
                        media::play_pause();
                        cx.post(AppEvent::StatusChanged);
                    }
                    Hit::MediaNext => {
                        media::next();
                        cx.post(AppEvent::StatusChanged);
                    }
                    Hit::BatterySettings => {
                        power::open("ms-settings:powersleep");
                        self.close(cx);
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
                    cx.post(AppEvent::StatusChanged);
                    cx.invalidate();
                } else if l.vol_card.contains(*x, *y) {
                    let cur = self.volume.unwrap_or(0.5);
                    let v = (cur + delta * 0.05).clamp(0.0, 1.0);
                    self.volume = Some(v);
                    audio::set_volume(v);
                    cx.post(AppEvent::StatusChanged);
                    cx.invalidate();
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
                let m = *msg;
                if m == WM_KEYDOWN && *wparam as u16 == VK_ESCAPE.0 {
                    self.close(cx);
                } else if m == WM_CC_SYNC {
                    self.refresh_local();
                    if *wparam != 0 {
                        cx.post(AppEvent::StatusChanged);
                    }
                    if cx.is_visible() {
                        cx.invalidate();
                    }
                } else if m == WM_CC_WIFI_LIST || m == WM_CC_BT_LIST {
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
