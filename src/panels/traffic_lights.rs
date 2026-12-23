//! Native macOS Traffic-Light Window Controls (`Red Close · Yellow Minimize · Green Maximize`)
//! embedded seamlessly inside the top menu bar at 0% idle CPU and zero DLL injection.
//!
//! - Tracks the active user window automatically via `AppEvent::StatusChanged`
//! - Vibrant Apple Red (#FF5F57), Yellow (#FEBC2E), Green (#28C840) when an app is focused;
//!   dimmed translucent glass dots when on Desktop (exact macOS inactive state)
//! - Hovering the pill reveals all three macOS symbols (`x`, `-`, `+`) simultaneously
//! - Controls ANY Windows app (Edge, Terminal, Word, VS Code, Explorer, UWP) asynchronously

use windows::core::Result;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow, IsWindow, SetTimer};

use crate::app::AppEvent;
use crate::gfx::{self, Color, Font, Painter, Rect};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{apps, foreground};

const TIMER_FULLSCREEN: usize = 71;
const PILL_W: f32 = 70.0;
const DOT_R: f32 = 6.0;
const DOT_GAP: f32 = 20.0; // center-to-center spacing

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Light {
    Close,
    Minimize,
    Maximize,
}

/// Which window the dots act on: a real app, or kaa's own Finder / System Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KaaApp {
    Finder,
    Settings,
}

fn kaa_foreground() -> Option<KaaApp> {
    let fg = unsafe { GetForegroundWindow() };
    match foreground::kaa_app_name(fg) {
        Some("Finder") => Some(KaaApp::Finder),
        Some("System Settings") => Some(KaaApp::Settings),
        _ => None,
    }
}

fn bar_height() -> f32 {
    crate::config::current().bar.height.clamp(20.0, 60.0)
}

fn want_enabled() -> bool {
    let c = crate::config::current();
    c.bar.enabled && c.bar.traffic_lights
}

struct TrafficLightsView {
    enabled: bool,
    active_hwnd: Option<HWND>,
    kaa_app: Option<KaaApp>,
    group_hover: bool,
    hover_dot: Option<Light>,
    pressed: Option<Light>,
    last_bounds: (i32, i32, i32, i32),
    fullscreen_hidden: bool,
    edge_revealed: bool,
}

pub fn create(enabled: bool) -> Result<Surface> {
    let enabled = enabled && crate::config::current().bar.enabled;
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PILL_W * s).round() as i32;
    let h_px = (bar_height() * s).round() as i32;
    let x_px = compute_x_px(&mon, foreground::app_name().as_deref());

    let view = TrafficLightsView {
        enabled,
        active_hwnd: apps::foreground_app_hwnd(),
        kaa_app: kaa_foreground(),
        group_hover: false,
        hover_dot: None,
        pressed: None,
        last_bounds: (x_px, mon.rect.top, w_px, h_px),
        fullscreen_hidden: false,
        edge_revealed: false,
    };

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: false, owner: None },
        x_px,
        mon.rect.top,
        w_px,
        h_px,
    )?;
    unsafe {
        SetTimer(surface.hwnd, TIMER_FULLSCREEN, 450, None);
    }
    if enabled {
        surface.show(false);
    }
    Ok(surface)
}

/// Compute exact x position cleanly 12 DIP after the top bar's `Help` menu item.
fn compute_x_px(mon: &monitor::Monitor, app_name: Option<&str>) -> i32 {
    let label = app_name.unwrap_or("Finder");
    let (aw, _) = gfx::measure(label, Font::display_semibold(13.0));
    let mut x = 8.0 + 34.0 + aw + 18.0;
    for item in ["Go", "Window", "Help"] {
        let (mw, _) = gfx::measure(item, Font::display_medium(12.5));
        x += mw + 16.0;
    }
    x += 12.0;
    mon.rect.left + (x * mon.scale).round() as i32
}

impl TrafficLightsView {
    fn centers(&self, w: f32, h: f32) -> [(Light, f32, f32); 3] {
        let mid_x = w / 2.0;
        let cy = h / 2.0;
        [
            (Light::Close, mid_x - DOT_GAP, cy),
            (Light::Minimize, mid_x, cy),
            (Light::Maximize, mid_x + DOT_GAP, cy),
        ]
    }

    fn hit(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Light> {
        for (light, cx, cy) in self.centers(w, h) {
            if (x - cx).hypot(y - cy) <= DOT_R + 3.5 {
                return Some(light);
            }
        }
        None
    }

    fn sync_position(&mut self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let x_px = compute_x_px(&mon, foreground::app_name().as_deref());
        let w_px = (PILL_W * mon.scale).round() as i32;
        let h_px = (bar_height() * mon.scale).round() as i32;
        let bounds = (x_px, mon.rect.top, w_px, h_px);
        if bounds != self.last_bounds {
            self.last_bounds = bounds;
            cx.set_bounds_px(bounds.0, bounds.1, bounds.2, bounds.3);
        }
    }

    fn is_active(&self) -> bool {
        self.kaa_app.is_some() || self.active_hwnd.is_some()
    }

    fn update_fullscreen_hide(&mut self, cx: &mut Ctx) {
        if !self.enabled {
            if cx.is_visible() {
                cx.hide();
            }
            return;
        }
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
                cx.hide();
            } else {
                cx.show(false);
                cx.invalidate();
            }
        }
    }

    fn trigger(&mut self, cx: &mut Ctx, light: Light) {
        // kaa's own Finder / Settings windows: drive them through their events, never the app behind.
        match self.kaa_app {
            Some(KaaApp::Finder) => {
                cx.post(match light {
                    Light::Close => AppEvent::CloseFinder,
                    Light::Minimize => AppEvent::ToggleFinder,
                    Light::Maximize => AppEvent::ToggleExpandFinder,
                });
                return;
            }
            Some(KaaApp::Settings) => {
                cx.post(match light {
                    Light::Close => AppEvent::CloseSettings,
                    Light::Minimize => AppEvent::ToggleSettings,
                    Light::Maximize => AppEvent::ToggleExpandSettings,
                });
                return;
            }
            None => {}
        }
        let Some(hwnd) = self.active_hwnd.or_else(apps::foreground_app_hwnd) else {
            return;
        };
        match light {
            Light::Close => apps::close_window(hwnd),
            Light::Minimize => crate::dock::genie_minimize(hwnd),
            Light::Maximize => apps::toggle_maximize(hwnd),
        }
    }
}

impl View for TrafficLightsView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let active = self.is_active();

        // Subtle vertical glass divider on left edge + soft pill hover halo
        p.line(2.0, 6.0, 2.0, h - 6.0, 0.9, Color::WHITE.alpha(0.18));
        if self.group_hover && active {
            let pill = Rect::new(6.0, 4.0, w - 10.0, h - 8.0);
            p.fill_rrect(pill, 10.0, Color::WHITE.alpha(0.13));
            p.stroke_rrect(pill, 10.0, 0.75, Color::WHITE.alpha(0.24));
        }

        let specs: [(Light, Color, Color, Color); 3] = [
            (Light::Close, Color::hex(0xFF5F57), Color::hex(0xE0443E), Color::hex(0x4D0000)),
            (Light::Minimize, Color::hex(0xFEBC2E), Color::hex(0xD89E24), Color::hex(0x694200)),
            (Light::Maximize, Color::hex(0x28C840), Color::hex(0x1AAB29), Color::hex(0x004D0F)),
        ];

        for ((light, cx, cy), (_, fill, rim, glyph_c)) in self.centers(w, h).into_iter().zip(specs) {
            let is_pressed = self.pressed == Some(light);
            if active {
                let c = if is_pressed { fill.lerp(Color::BLACK, 0.22) } else { fill };
                p.fill_circle(cx, cy, DOT_R, c);
                p.stroke_circle(cx, cy, DOT_R - 0.35, 0.75, rim.alpha(0.85));
                // Subtle top specular glint on each traffic-light orb
                p.fill_circle(cx - 1.5, cy - 1.8, 1.5, Color::WHITE.alpha(0.28));

                // Authentic macOS: hovering ANY dot reveals all 3 dark symbols (`x`, `-`, `+`)!
                if self.group_hover && active {
                    let ink = glyph_c.alpha(0.88);
                    match light {
                        Light::Close => {
                            let d = 2.6;
                            p.line(cx - d, cy - d, cx + d, cy + d, 1.35, ink);
                            p.line(cx + d, cy - d, cx - d, cy + d, 1.35, ink);
                        }
                        Light::Minimize => {
                            p.line(cx - 3.2, cy, cx + 3.2, cy, 1.45, ink);
                        }
                        Light::Maximize => {
                            p.line(cx - 3.0, cy, cx + 3.0, cy, 1.35, ink);
                            p.line(cx, cy - 3.0, cx, cy + 3.0, 1.35, ink);
                        }
                    }
                }
            } else {
                // Inactive Desktop state: subtle translucent glass orbs
                p.fill_circle(cx, cy, DOT_R, Color::WHITE.alpha(0.18));
                p.stroke_circle(cx, cy, DOT_R - 0.35, 0.75, Color::WHITE.alpha(0.26));
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                let (w, h) = cx.size();
                let hd = self.hit(w, h, *x, *y);
                let gh = true;
                if hd != self.hover_dot || gh != self.group_hover {
                    self.hover_dot = hd;
                    self.group_hover = gh;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.group_hover || self.hover_dot.is_some() || self.pressed.is_some() {
                    self.group_hover = false;
                    self.hover_dot = None;
                    self.pressed = None;
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                let (w, h) = cx.size();
                self.pressed = self.hit(w, h, *x, *y);
                cx.invalidate();
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, h) = cx.size();
                let hit = self.hit(w, h, *x, *y);
                let pressed = self.pressed.take();
                if let Some(l) = hit {
                    if Some(l) == pressed {
                        self.trigger(cx, l);
                    }
                }
                cx.invalidate();
            }
            Event::Timer(TIMER_FULLSCREEN) => {
                self.update_fullscreen_hide(cx);
            }
            Event::App(AppEvent::StatusChanged) | Event::App(AppEvent::DisplayChanged) | Event::App(AppEvent::Resumed) => {
                let kaa_now = kaa_foreground();
                let (next, next_kaa) = match apps::foreground_app_hwnd() {
                    Some(h) => (Some(h), None),
                    None if kaa_now.is_some() => (None, kaa_now),
                    None if apps::is_foreground_kaa() => {
                        // Keep the last target lit while interacting with a kaa popup.
                        let still = self.active_hwnd.filter(|&h| unsafe { IsWindow(h).as_bool() });
                        let kaa_still = self.kaa_app.filter(|k| match k {
                            KaaApp::Finder => crate::panels::finder::is_visible(),
                            KaaApp::Settings => crate::panels::settings::is_visible(),
                        });
                        (still, kaa_still)
                    }
                    None => (None, None),
                };
                let changed = next != self.active_hwnd || next_kaa != self.kaa_app;
                self.active_hwnd = next;
                self.kaa_app = next_kaa;
                self.sync_position(cx);
                self.update_fullscreen_hide(cx);
                if changed || matches!(ev, Event::App(AppEvent::DisplayChanged)) {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::ConfigChanged) => {
                let want = want_enabled();
                if self.enabled {
                    // Bar height may have changed.
                    self.sync_position(cx);
                }
                if want != self.enabled {
                    self.enabled = want;
                    if want && !self.fullscreen_hidden {
                        self.sync_position(cx);
                        cx.show(false);
                        cx.invalidate();
                    } else {
                        cx.hide();
                    }
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if self.enabled {
                    cx.invalidate();
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
