//! macOS Tahoe 26 Liquid Glass top menu bar.
//!
//! - Crisp vector Apple logo + focused app name + quick menu anchors on the left
//! - Battery capsule, Wi-Fi vector arcs, Spotlight search, Control Centre icon,
//!   and macOS Date & Time on the right
//! - Real-time GPU Liquid Glass backdrop (`GlassStyle::BAR`) with legibility drop shadows

use windows::core::Result;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::app::AppEvent;
use crate::appbar;
use crate::config::BarConfig;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{apps, battery, foreground, network, power, radios};
use crate::theme;

const TIMER_CLOCK: usize = 1;
/// Safety refresh for things without change notifications (Bluetooth state).
const TIMER_SLOW: usize = 2;
/// Fullscreen auto-hide & top-edge reveal poll (450 ms, zero-allocation).
const TIMER_FULLSCREEN: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Logo,
    AppName,
    MenuGo,
    MenuWindow,
    MenuHelp,
    Tray,
    Battery,
    Wifi,
    Search,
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
    glass: Option<Glass>,
    appbar_hwnd: Option<windows::Win32::Foundation::HWND>,
    status: Status,
    hover: Option<Item>,
    pressed: Option<Item>,
    fullscreen_hidden: bool,
    edge_revealed: bool,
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
    let glass = if cfg.blur && !cfg.clear { Some(Glass::create_liquid(GlassStyle::BAR, 0.0, x, y, w, h)?) } else { None };
    let appbar_hwnd = glass.map(|g| g.hwnd);
    let mut view = BarView {
        cfg: cfg.clone(),
        glass,
        appbar_hwnd,
        status: Status::default(),
        hover: None,
        pressed: None,
        fullscreen_hidden: false,
        edge_revealed: false,
    };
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
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;
        SetTimer(surface.hwnd, TIMER_CLOCK, ms_to_next_tick(cfg.show_seconds), None);
        SetTimer(surface.hwnd, TIMER_SLOW, 30_000, None);
        SetTimer(surface.hwnd, TIMER_FULLSCREEN, 450, None);
    }
    Ok(BarHandle { surface, glass, appbar_hwnd })
}

/// Milliseconds until the clock text next changes (next second or next minute),
/// so an idle bar wakes once a minute instead of every second.
fn ms_to_next_tick(seconds: bool) -> u32 {
    let t = unsafe { GetLocalTime() };
    let ms = t.wMilliseconds as u32;
    if seconds {
        1000 - ms.min(999)
    } else {
        (60 - t.wSecond as u32) * 1000 - ms + 30
    }
}

impl BarView {
    /// Monitor geometry changed (resolution, scaling, monitor plugged in,
    /// Explorer restarted): move to the new top edge and re-reserve the strip.
    fn relayout(&mut self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let h = (self.cfg.height * mon.scale).round() as i32;
        let (x, y, w) = (mon.rect.left, mon.rect.top, mon.width());
        if let Some(g) = self.glass {
            g.set_bounds_px(x, y, w, h);
        }
        cx.set_bounds_px(x, y, w, h);
        let ab = self.appbar_hwnd.unwrap_or(cx.hwnd());
        appbar::unregister(ab);
        appbar::register_top(ab, mon.rect, h);
        cx.invalidate();
    }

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
        format!("{day} {mon} {}  {time}", t.wDay)
    }

    fn refresh_all(&mut self) {
        self.status.app = foreground::app_name();
        self.status.battery = battery::battery();
        self.status.net = network::status();
        self.status.bluetooth = radios::is_on(radios::RadioKind::Bluetooth);
        self.status.clock = self.clock_text();
    }

    /// Hide the top menu bar cleanly during fullscreen video/games (YouTube F11,
    /// Movie Night player, etc.) and slide it back when the cursor hits the top edge.
    fn update_fullscreen_hide(&mut self, cx: &mut Ctx) {
        let fs = apps::is_foreground_fullscreen();
        if fs {
            let mon = monitor::primary();
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt).is_ok() } {
                if pt.y <= mon.rect.top + 2 && pt.x >= mon.rect.left && pt.x <= mon.rect.right {
                    self.edge_revealed = true;
                } else if self.edge_revealed && pt.y > mon.rect.top + (42.0 * mon.scale) as i32 {
                    self.edge_revealed = false;
                }
            }
        } else {
            self.edge_revealed = false;
        }
        let want_hidden = fs && !self.edge_revealed;
        if want_hidden != self.fullscreen_hidden {
            self.fullscreen_hidden = want_hidden;
            if want_hidden {
                if let Some(g) = self.glass {
                    g.hide();
                }
                cx.hide();
            } else {
                if let Some(g) = self.glass {
                    g.show();
                }
                cx.show(false);
                cx.invalidate();
            }
        }
    }

    /// Item rects in DIPs, matching macOS Tahoe spacing.
    fn layout(&self, w: f32, h: f32) -> Vec<(Item, Rect)> {
        let mut out = Vec::new();

        // Left side: Apple logo + active app name (bold) + sleek macOS menu items
        let mut x = 8.0;
        out.push((Item::Logo, Rect::new(x, 0.0, 32.0, h)));
        x += 34.0;

        let app_label = self.status.app.as_deref().unwrap_or("Desktop");
        let (aw, _) = gfx::measure(app_label, Font::display_semibold(13.0));
        out.push((Item::AppName, Rect::new(x, 0.0, aw + 16.0, h)));
        x += aw + 18.0;

        for (item, label) in [(Item::MenuGo, "Go"), (Item::MenuWindow, "Window"), (Item::MenuHelp, "Help")] {
            let (mw, _) = gfx::measure(label, Font::display_medium(12.5));
            out.push((item, Rect::new(x, 0.0, mw + 16.0, h)));
            x += mw + 16.0;
        }

        // Right side, laid out right-to-left (exact macOS order: Clock, Control Centre, Spotlight, Wi-Fi, Battery)
        let mut r = w - 8.0;
        let mut push_right = |item: Item, width: f32, out: &mut Vec<(Item, Rect)>| {
            r -= width;
            out.push((item, Rect::new(r, 0.0, width, h)));
            r -= 2.0;
        };

        let (cw, _) = gfx::measure(&self.status.clock, Font::display_medium(12.5));
        push_right(Item::Clock, cw + 16.0, &mut out);
        push_right(Item::Control, 30.0, &mut out);
        push_right(Item::Search, 28.0, &mut out);
        push_right(Item::Wifi, 30.0, &mut out);

        if let Some(b) = self.status.battery {
            let (tw, _) = gfx::measure(&format!("{}%", b.percent), Font::display_medium(12.0));
            push_right(Item::Battery, tw + 34.0, &mut out);
        }
        push_right(Item::Tray, 26.0, &mut out);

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
            Item::MenuGo => {
                cx.post(AppEvent::ClosePopups { except: None });
                power::open("explorer.exe");
            }
            Item::MenuWindow => {
                cx.post(AppEvent::ClosePopups { except: None });
                press_win_plus(VIRTUAL_KEY(b'Z' as u16));
            }
            Item::MenuHelp => {
                cx.post(AppEvent::ClosePopups { except: None });
                power::open("ms-settings:");
            }
            Item::Search => {
                cx.post(AppEvent::ToggleSpotlight);
            }
            Item::Tray => {
                cx.post(AppEvent::ToggleTrayPopover { x, y });
            }
            Item::Battery => {
                cx.post(AppEvent::ToggleBatteryPopover { x, y });
            }
            Item::Wifi => {
                cx.post(AppEvent::ToggleWifiPopover { x, y });
            }
            Item::Control => {
                cx.post(AppEvent::ToggleControlCenter { x, y });
            }
            Item::Clock => {
                cx.post(AppEvent::ToggleNotifications);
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

impl View for BarView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        if self.cfg.clear {
            // macOS Tahoe: fully transparent menu bar. Only a faint top scrim so
            // white text stays readable on bright wallpapers; no strip, no edge.
            p.fill_rect_vgrad(
                Rect::new(0.0, 0.0, w, h),
                &[(0.0, Color::BLACK.alpha(0.16)), (1.0, Color::BLACK.alpha(0.0))],
            );
        } else {
            if self.cfg.blur {
                p.fill_rect_vgrad(
                    Rect::new(0.0, 0.0, w, h),
                    &[
                        (0.0, Color::hexa(0xFFFFFF, 0.14)),
                        (0.35, Color::hexa(0x1C2232, 0.14)),
                        (1.0, Color::hexa(0x141824, 0.18)),
                    ],
                );
            } else {
                p.fill_rect(Rect::new(0.0, 0.0, w, h), theme::BASE.alpha(0.92));
            }
            p.fill_rect(Rect::new(0.0, h - 1.25, w, 0.75), Color::WHITE.alpha(0.18));
            p.fill_rect(Rect::new(0.0, h - 0.5, w, 0.5), Color::BLACK.alpha(0.24));
        }

        let layout = self.layout(w, h);
        for (item, r) in &layout {
            if self.hover == Some(*item) && *item != Item::AppName {
                let pill = Rect::new(r.x + 1.0, 3.0, r.w - 2.0, h - 6.0);
                let fill_a = if self.pressed == Some(*item) { 0.28 } else { 0.17 };
                p.fill_rrect(pill, 6.0, Color::WHITE.alpha(fill_a));
                p.stroke_rrect(pill, 6.0, 0.8, Color::WHITE.alpha(0.24));
            }

            match item {
                Item::Logo => {
                    p.draw_apple_logo(r.cx(), r.cy() - 0.5, 15.0, Color::WHITE.alpha(0.96));
                }
                Item::AppName => {
                    let name = self.status.app.as_deref().unwrap_or("Desktop");
                    p.text_shadow(name, *r, Font::display_semibold(13.0), Color::WHITE.alpha(0.98), Align::Center);
                }
                Item::MenuGo => {
                    p.text_shadow("Go", *r, Font::display_medium(12.5), Color::WHITE.alpha(0.88), Align::Center);
                }
                Item::MenuWindow => {
                    p.text_shadow("Window", *r, Font::display_medium(12.5), Color::WHITE.alpha(0.88), Align::Center);
                }
                Item::MenuHelp => {
                    p.text_shadow("Help", *r, Font::display_medium(12.5), Color::WHITE.alpha(0.88), Align::Center);
                }
                Item::Tray => {
                    // Chevron, like the taskbar's "Show hidden icons".
                    p.icon('\u{E70E}', *r, 11.0, Color::WHITE.alpha(0.9));
                }
                Item::Battery => {
                    if let Some(b) = self.status.battery {
                        let txt = format!("{}%", b.percent);
                        let tr = Rect::new(r.x + 2.0, r.y, r.w - 30.0, r.h);
                        p.text_shadow(&txt, tr, Font::display_medium(11.5), Color::WHITE.alpha(0.92), Align::Right);
                        let br = Rect::new(r.right() - 28.0, r.y, 26.0, r.h);
                        p.draw_macos_battery(br, b.percent, b.charging, b.on_ac, b.saver, 1.0);
                    }
                }
                Item::Wifi => match self.status.net.kind {
                    network::NetKind::Ethernet => {
                        p.icon('\u{E839}', *r, 14.0, Color::WHITE.alpha(0.95));
                    }
                    network::NetKind::Wifi => {
                        p.draw_macos_wifi(r.cx(), r.cy(), self.status.net.signal, true, self.status.net.internet, 1.0);
                    }
                    network::NetKind::Disconnected => {
                        p.draw_macos_wifi(r.cx(), r.cy(), 0, false, false, 1.0);
                    }
                },
                Item::Search => {
                    p.draw_macos_search_icon(r.cx(), r.cy(), Color::WHITE.alpha(0.92));
                }
                Item::Control => {
                    p.draw_macos_cc_icon(r.cx(), r.cy(), Color::WHITE.alpha(0.95));
                }
                Item::Clock => {
                    p.text_shadow(&self.status.clock, *r, Font::display_medium(12.5), Color::WHITE.alpha(0.96), Align::Center);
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
                // Re-arm for the next minute (or second) boundary.
                cx.set_timer(TIMER_CLOCK, ms_to_next_tick(self.cfg.show_seconds));
                let clock = self.clock_text();
                if clock != self.status.clock {
                    self.status.clock = clock;
                    cx.invalidate();
                }
            }
            Event::Timer(TIMER_SLOW) => {
                // Foreground, network, battery and media push changes; this only
                // catches things without notifications (Bluetooth on/off).
                let before = self.status.clone();
                self.refresh_all();
                if self.status != before {
                    cx.invalidate();
                }
            }
            Event::Timer(TIMER_FULLSCREEN) => {
                self.update_fullscreen_hide(cx);
            }
            Event::App(AppEvent::DisplayChanged) => {
                self.relayout(cx);
                self.update_fullscreen_hide(cx);
            }
            Event::App(AppEvent::Resumed) => {
                cx.set_timer(TIMER_CLOCK, ms_to_next_tick(self.cfg.show_seconds));
                self.refresh_all();
                self.update_fullscreen_hide(cx);
                cx.invalidate();
            }
            Event::App(AppEvent::StatusChanged) => {
                self.refresh_all();
                self.update_fullscreen_hide(cx);
                cx.invalidate();
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
