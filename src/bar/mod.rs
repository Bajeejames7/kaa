//! The top bar: logo + focused app on the left, status icons, Control
//! Centre and clock on the right. Reserves screen space like the taskbar.

use windows::core::Result;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

use crate::app::AppEvent;
use crate::appbar;
use crate::config::BarConfig;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::Glass;
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{battery, foreground, network, radios};
use crate::theme;

const TIMER_CLOCK: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Logo,
    AppName,
    Wifi,
    Bluetooth,
    Battery,
    Control,
    Clock,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Status {
    app: Option<String>,
    battery: Option<battery::Battery>,
    net: network::Network,
    bluetooth: Option<bool>,
    clock: String,
}

pub struct BarView {
    cfg: BarConfig,
    status: Status,
    hover: Option<Item>,
    pressed: Option<Item>,
    ticks: u32,
}

pub struct BarHandle {
    pub surface: Surface,
    pub glass: Option<Glass>,
    appbar_hwnd: windows::Win32::Foundation::HWND,
}

impl BarHandle {
    pub fn shutdown(&self) {
        appbar::unregister(self.appbar_hwnd);
    }
}

pub fn create(cfg: &BarConfig) -> Result<BarHandle> {
    let mon = monitor::primary();
    let h = (cfg.height * mon.scale).round() as i32;
    let (x, y, w) = (mon.rect.left, mon.rect.top, mon.width());
    let glass = if cfg.blur { Some(Glass::create(theme::GLASS_TINT, 0, x, y, w, h)?) } else { None };
    let mut view = BarView { cfg: cfg.clone(), status: Status::default(), hover: None, pressed: None, ticks: 0 };
    view.refresh_all();
    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: false, owner: glass.map(|g| g.hwnd) },
        x,
        y,
        w,
        h,
    )?;
    let appbar_hwnd = glass.map(|g| g.hwnd).unwrap_or(surface.hwnd);
    appbar::register_top(appbar_hwnd, mon.rect, h);
    if let Some(g) = glass {
        g.show();
    }
    surface.show(false);
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetTimer(surface.hwnd, TIMER_CLOCK, 1000, None);
    }
    Ok(BarHandle { surface, glass, appbar_hwnd })
}

impl BarView {
    fn clock_text(&self) -> String {
        let t = unsafe { GetLocalTime() };
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let day = DAYS[(t.wDayOfWeek as usize) % 7];
        let mon = MONTHS[((t.wMonth as usize).max(1) - 1) % 12];
        let time = if self.cfg.clock_24h {
            format!("{:02}:{:02}", t.wHour, t.wMinute)
        } else {
            let h12 = match t.wHour % 12 {
                0 => 12,
                h => h,
            };
            format!("{}:{:02} {}", h12, t.wMinute, if t.wHour < 12 { "AM" } else { "PM" })
        };
        let time = if self.cfg.show_seconds { format!("{time}:{:02}", t.wSecond) } else { time };
        format!("{day} {} {mon}  {time}", t.wDay)
    }

    fn refresh_all(&mut self) {
        self.status.app = foreground::app_name();
        self.status.battery = battery::battery();
        self.status.net = network::status();
        self.status.bluetooth = radios::is_on(radios::RadioKind::Bluetooth);
        self.status.clock = self.clock_text();
    }

    /// Item rects in DIPs.
    fn layout(&self, w: f32, h: f32) -> Vec<(Item, Rect)> {
        let pad = 6.0;
        let mut out = Vec::new();
        // Left side.
        let mut x = 10.0;
        out.push((Item::Logo, Rect::new(x, 0.0, 34.0, h)));
        x += 34.0 + 2.0;
        if let Some(name) = &self.status.app {
            let (tw, _) = gfx::measure(name, Font::bold(13.0));
            out.push((Item::AppName, Rect::new(x, 0.0, tw + pad * 2.0, h)));
        }
        // Right side, laid out right-to-left.
        let mut r = w - 10.0;
        let mut push_right = |item: Item, width: f32, out: &mut Vec<(Item, Rect)>| {
            r -= width;
            out.push((item, Rect::new(r, 0.0, width, h)));
            r -= 2.0;
        };
        let (cw, _) = gfx::measure(&self.status.clock, Font::medium(13.0));
        push_right(Item::Clock, cw + pad * 2.0, &mut out);
        push_right(Item::Control, 34.0, &mut out);
        if let Some(b) = self.status.battery {
            let (tw, _) = gfx::measure(&format!("{}%", b.percent), Font::medium(12.0));
            push_right(Item::Battery, tw + 30.0 + pad, &mut out);
        }
        if self.status.bluetooth.is_some() {
            push_right(Item::Bluetooth, 30.0, &mut out);
        }
        push_right(Item::Wifi, 30.0, &mut out);
        out
    }

    fn hit(&self, cx: &Ctx, x: f32, y: f32) -> Option<Item> {
        let (w, h) = cx.size();
        self.layout(w, h).into_iter().find(|(_, r)| r.contains(x, y)).map(|(i, _)| i)
    }

    fn anchor(&self, cx: &Ctx, item: Item) -> (i32, i32) {
        let (w, h) = cx.size();
        let r = self.layout(w, h).into_iter().find(|(i, _)| *i == item).map(|(_, r)| r).unwrap_or_default();
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        (ox + (r.cx() * s) as i32, oy + (h * s) as i32)
    }

    fn click(&mut self, cx: &mut Ctx, item: Item) {
        let (x, y) = self.anchor(cx, item);
        match item {
            Item::Logo => cx.post(AppEvent::TogglePowerMenu { x, y }),
            Item::Wifi | Item::Bluetooth | Item::Battery | Item::Control => {
                cx.post(AppEvent::ToggleControlCenter { x, y })
            }
            // Windows' own Notification Centre + calendar (Win+N), like clicking the clock on a Mac.
            Item::Clock => {
                cx.post(AppEvent::ClosePopups { except: None });
                press_win_plus(VIRTUAL_KEY(b'N' as u16));
            }
            Item::AppName => {}
        }
    }
}

fn press_win_plus(key: VIRTUAL_KEY) {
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
    let inputs = [k(VK_LWIN, false), k(key, false), k(key, true), k(VK_LWIN, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn wifi_glyph(n: &network::Network) -> (char, Color) {
    match n.kind {
        network::NetKind::Ethernet => ('\u{E839}', theme::TEXT),
        network::NetKind::Wifi => {
            let g = match n.signal {
                0..=25 => '\u{E872}',
                26..=50 => '\u{E873}',
                51..=75 => '\u{E874}',
                _ => '\u{E701}',
            };
            (g, if n.internet { theme::TEXT } else { theme::YELLOW })
        }
        network::NetKind::Disconnected => ('\u{F384}', theme::OVERLAY0),
    }
}

fn battery_glyph(b: &battery::Battery) -> char {
    let level = ((b.percent as u32 + 5) / 10).min(10);
    let base = if b.charging || b.on_ac { 0xEBAB } else if b.saver { 0xEBB6 } else { 0xEBA0 };
    char::from_u32(base + level).unwrap_or('\u{EBA0}')
}

impl View for BarView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        if !self.cfg.blur {
            p.fill_rect(Rect::new(0.0, 0.0, w, h), theme::BASE.alpha(0.92));
        }
        p.fill_rect(Rect::new(0.0, h - 1.0, w, 1.0), theme::EDGE);
        let layout = self.layout(w, h);
        for (item, r) in &layout {
            if self.hover == Some(*item) && *item != Item::AppName {
                let a = if self.pressed == Some(*item) { 0.22 } else { 0.12 };
                p.fill_rrect(Rect::new(r.x, 4.0, r.w, h - 8.0), 6.0, theme::TEXT.alpha(a));
            }
            match item {
                Item::Logo => {
                    // Four-pane window logo.
                    let s = 6.0;
                    let gap = 1.6;
                    let (x0, y0) = (r.cx() - s - gap / 2.0, r.cy() - s - gap / 2.0);
                    for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                        p.fill_rrect(Rect::new(x0 + dx * (s + gap), y0 + dy * (s + gap), s, s), 1.2, theme::TEXT);
                    }
                }
                Item::AppName => {
                    if let Some(name) = &self.status.app {
                        p.text(name, *r, Font::bold(13.0), theme::TEXT, Align::Center);
                    }
                }
                Item::Wifi => {
                    let (g, c) = wifi_glyph(&self.status.net);
                    p.icon(g, *r, 15.0, c);
                }
                Item::Bluetooth => {
                    let on = self.status.bluetooth == Some(true);
                    p.icon('\u{E702}', *r, 15.0, if on { theme::TEXT } else { theme::OVERLAY0 });
                }
                Item::Battery => {
                    if let Some(b) = self.status.battery {
                        let txt = format!("{}%", b.percent);
                        let tr = Rect::new(r.x + 4.0, r.y, r.w - 30.0, r.h);
                        p.text(&txt, tr, Font::medium(12.0), theme::TEXT, Align::Right);
                        let c = if b.percent <= 15 && !b.on_ac { theme::RED } else { theme::TEXT };
                        p.icon(battery_glyph(&b), Rect::new(r.right() - 28.0, r.y, 26.0, r.h), 16.0, c);
                    }
                }
                Item::Control => {
                    // Two little toggles, like the macOS Control Centre icon.
                    let (cx, cy) = (r.cx(), r.cy());
                    for (i, knob_right) in [(0, false), (1, true)] {
                        let y = cy - 4.5 + i as f32 * 9.0;
                        let t = Rect::new(cx - 8.0, y - 3.0, 16.0, 6.0);
                        p.stroke_rrect(t, 3.0, 1.3, theme::TEXT);
                        let kx = if knob_right { t.right() - 3.0 } else { t.x + 3.0 };
                        p.fill_circle(kx, y, 2.4, theme::TEXT);
                    }
                }
                Item::Clock => {
                    p.text(&self.status.clock, *r, Font::medium(13.0), theme::TEXT, Align::Center);
                }
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                let h = self.hit(cx, *x, *y);
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() || self.pressed.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                self.pressed = self.hit(cx, *x, *y);
                cx.invalidate();
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let item = self.hit(cx, *x, *y);
                if item.is_some() && item == self.pressed {
                    self.click(cx, item.unwrap());
                }
                self.pressed = None;
                cx.invalidate();
            }
            Event::Timer(TIMER_CLOCK) => {
                self.ticks = self.ticks.wrapping_add(1);
                let before = self.status.clone();
                self.status.clock = self.clock_text();
                self.status.app = foreground::app_name();
                if self.ticks % 5 == 0 {
                    self.status.battery = battery::battery();
                    self.status.net = network::status();
                    self.status.bluetooth = radios::is_on(radios::RadioKind::Bluetooth);
                }
                if self.status != before {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::StatusChanged) => {
                self.refresh_all();
                cx.invalidate();
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
