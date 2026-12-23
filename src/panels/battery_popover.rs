//! Authentic macOS Tahoe 26 Liquid Glass Battery Menu Bar Popover.
//!
//! - Triggered by clicking the Battery icon in the top menu bar
//! - Displays live percentage, Power Source (Power Adapter vs Battery), estimated
//!   time remaining / time until full, luminous visual battery gauge, interactive
//!   macOS Power Mode selector (`Low Power Mode`, `Automatic`, `High Power`),
//!   and `Battery Settings…` shortcut.

use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::battery::{self, Battery, BatteryDetails, PowerMode};
use crate::sys::power;
use crate::theme;

pub const POPUP_NAME: &str = "battery_popover";

const PANEL_W: f32 = 276.0;
const PAD: f32 = 14.0;
const POP_R: f32 = 22.0;
/// `battery::details()` queries WMI/power APIs; StatusChanged can arrive in bursts.
const DETAILS_MIN_GAP: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Mode(PowerMode),
    Settings,
}

struct BatteryPopoverView {
    glass: Glass,
    anchor: (i32, i32),
    open_spring: Spring,
    hover: Option<Hit>,
    battery: Option<Battery>,
    details: Option<BatteryDetails>,
    details_at: Option<Instant>,
    pressed: Option<Hit>,
    last_bounds_px: (i32, i32, i32, i32),
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (270.0 * s).round() as i32;
    let glass = Glass::create_liquid(GlassStyle::PANEL, POP_R * s, 0, 0, w_px, h_px)?;

    let view = BatteryPopoverView {
        glass,
        anchor: (mon.rect.right - (180.0 * s).round() as i32, (28.0 * s).round() as i32),
        open_spring: Spring::bouncy(0.0),
        hover: None,
        battery: battery::battery(),
        details: battery::details(),
        details_at: Some(Instant::now()),
        pressed: None,
        last_bounds_px: (0, 0, 0, 0),
    };

    Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
        0,
        0,
        w_px,
        h_px,
    )
}

struct Layout {
    total_h: f32,
    header: Rect,
    source_line: Rect,
    time_line: Rect,
    bar_rect: Rect,
    mode_hdr: Rect,
    mode_rows: [(PowerMode, &'static str, Rect); 3],
    settings_row: Rect,
}

impl BatteryPopoverView {
    /// `force` bypasses the 2 s throttle on the slower details query.
    fn refresh(&mut self, force: bool) {
        self.battery = battery::battery();
        let stale = self.details_at.map_or(true, |t| t.elapsed() >= DETAILS_MIN_GAP);
        if force || stale {
            self.details = battery::details();
            self.details_at = Some(Instant::now());
        }
    }

    fn compute_layout(&self) -> Layout {
        let iw = PANEL_W - PAD * 2.0;
        let mut y = PAD;

        let header = Rect::new(PAD, y, iw, 24.0);
        y += 26.0;

        let source_line = Rect::new(PAD, y, iw, 16.0);
        y += 17.0;

        let time_line = Rect::new(PAD, y, iw, 16.0);
        y += 22.0;

        let bar_rect = Rect::new(PAD, y, iw, 10.0);
        y += 22.0;

        let mode_hdr = Rect::new(PAD, y, iw, 16.0);
        y += 20.0;

        let r0 = Rect::new(PAD - 4.0, y, iw + 8.0, 28.0);
        y += 30.0;
        let r1 = Rect::new(PAD - 4.0, y, iw + 8.0, 28.0);
        y += 30.0;
        let r2 = Rect::new(PAD - 4.0, y, iw + 8.0, 28.0);
        y += 38.0;

        let settings_row = Rect::new(PAD - 4.0, y, iw + 8.0, 28.0);
        y += 28.0 + PAD - 2.0;

        Layout {
            total_h: y,
            header,
            source_line,
            time_line,
            bar_rect,
            mode_hdr,
            mode_rows: [
                (PowerMode::Efficiency, "Low Power Mode", r0),
                (PowerMode::Balanced, "Automatic", r1),
                (PowerMode::Performance, "High Power", r2),
            ],
            settings_row,
        }
    }

    fn sync_bounds(&mut self, cx: &mut Ctx) {
        let l = self.compute_layout();
        let (ax, ay) = self.anchor;
        let mon = monitor::at(ax, ay);
        let s = mon.scale;
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (l.total_h * s).round() as i32;
        let margin = (8.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;

        let x = (ax - w_px / 2).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (ay + gap).clamp(mon.rect.top + margin, mon.rect.bottom - h_px - margin);

        let b = (x, y, w_px, h_px);
        if b != self.last_bounds_px {
            self.last_bounds_px = b;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        }
    }

    fn open_at(&mut self, cx: &mut Ctx, ax: i32, ay: i32) {
        self.anchor = (ax, ay);
        self.hover = None;
        self.pressed = None;
        self.refresh(true);
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.last_bounds_px = (0, 0, 0, 0);
        self.sync_bounds(cx);
        self.glass.set_opacity(1.0);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.pressed = None;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        let l = self.compute_layout();
        for (mode, _, r) in l.mode_rows {
            if r.contains(x, y) {
                return Some(Hit::Mode(mode));
            }
        }
        if l.settings_row.contains(x, y) {
            return Some(Hit::Settings);
        }
        None
    }
}

fn fmt_duration(secs: u32) -> String {
    let mins = (secs + 30) / 60;
    let h = mins / 60;
    let m = mins % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m} min")
    }
}

impl View for BatteryPopoverView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -8.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), POP_R, t, 0.36);

        let accent = theme::accent();
        let on_accent = theme::accent_ink();
        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let div = theme::divider().mul_alpha(t);

        let l = self.compute_layout();
        let hdr = shift(l.header);
        p.text("Battery", hdr, Font::display_semibold(14.0), ink, Align::Left);

        let pct = self.battery.map(|b| b.percent).unwrap_or(100);
        let charging = self.battery.map(|b| b.charging).unwrap_or(false);
        let on_ac = self.battery.map(|b| b.on_ac).unwrap_or(true);
        let saver = self.battery.map(|b| b.saver).unwrap_or(false);

        p.text(
            &format!("{pct}%"),
            hdr,
            Font::display_semibold(15.0),
            ink,
            Align::Right,
        );

        let source_txt = if on_ac { "Power Source: Power Adapter" } else { "Power Source: Battery" };
        p.text(source_txt, shift(l.source_line), Font::ui(11.5), dim, Align::Left);

        let status_txt = if let Some(d) = self.details {
            if charging {
                if let Some(secs) = d.time_to_full_secs {
                    format!("{} until full", fmt_duration(secs))
                } else {
                    "Charging".into()
                }
            } else if on_ac {
                if pct >= 99 { "Fully Charged".into() } else { "Plugged In · Not Charging".into() }
            } else if let Some(secs) = d.time_remaining_secs {
                format!("{} remaining", fmt_duration(secs))
            } else {
                "On Battery".into()
            }
        } else if on_ac {
            "AC Power".into()
        } else {
            "On Battery".into()
        };
        p.text(&status_txt, shift(l.time_line), Font::display_medium(11.5), sub, Align::Left);

        // Luminous Liquid Glass battery charge gauge
        let bar = shift(l.bar_rect);
        p.fill_rrect(bar, 5.0, theme::trough_fill().mul_alpha(t));
        p.stroke_rrect(bar, 5.0, 0.8, theme::trough_border().mul_alpha(t));
        // A sliver stays visible down to 1%, but 0% really is empty.
        let fill_w = if pct == 0 { 0.0 } else { (bar.w * (pct as f32 / 100.0)).max(10.0) };
        let fill_c = if charging || (on_ac && pct >= 99) {
            theme::APPLE_GREEN
        } else if pct <= 15 {
            theme::APPLE_RED
        } else if saver {
            theme::APPLE_YELLOW
        } else if theme::is_dark() {
            Color::WHITE
        } else {
            accent
        };
        if fill_w > 0.0 {
            p.fill_rrect(Rect::new(bar.x, bar.y, fill_w.min(bar.w), bar.h), 5.0, fill_c.alpha(0.94 * t));
        }

        // Hairline divider
        let div1_y = bar.bottom() + 9.0;
        p.line(PAD, div1_y, w - PAD, div1_y, 0.8, div);

        // Power Mode section
        p.text("Energy Mode", shift(l.mode_hdr), Font::display_semibold(11.5), muted, Align::Left);
        let active_mode = self.details.map(|d| d.power_mode).unwrap_or(PowerMode::Balanced);
        for (mode, label, rr) in l.mode_rows {
            let r = shift(rr);
            let hovered = self.hover == Some(Hit::Mode(mode));
            if hovered {
                p.fill_rrect(r, 8.0, accent.alpha(0.86 * t));
            }
            let selected = mode == active_mode;
            if selected {
                let ck_c = if hovered { on_accent } else { accent };
                p.icon('\u{E73E}', Rect::new(r.x + 6.0, r.y, 18.0, r.h), 11.5, ck_c.alpha(t));
            }
            let fg = if hovered { on_accent.alpha(t) } else { ink };
            p.text(label, Rect::new(r.x + 28.0, r.y, r.w - 34.0, r.h), Font::display_medium(12.5), fg, Align::Left);
        }

        // Bottom hairline + Settings
        let sr = shift(l.settings_row);
        p.line(PAD, sr.y - 5.0, w - PAD, sr.y - 5.0, 0.8, div);
        let s_hov = self.hover == Some(Hit::Settings);
        if s_hov {
            p.fill_rrect(sr, 8.0, accent.alpha(0.86 * t));
        }
        let s_fg = if s_hov { on_accent.alpha(t) } else { ink };
        p.text("Battery Settings…", Rect::new(sr.x + 10.0, sr.y, sr.w - 20.0, sr.h), Font::display_medium(12.5), s_fg, Align::Left);
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleBatteryPopover { x, y }) => {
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
                    self.refresh(false);
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::Deactivated => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::MouseMove { x, y } => {
                let h = self.hit_test(*x, *y);
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                self.pressed = self.hit_test(*x, *y);
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let Some(pressed) = self.pressed.take() else { return };
                let Some(hit) = self.hit_test(*x, *y) else { return };
                if hit != pressed {
                    return;
                }
                match hit {
                    Hit::Mode(mode) => {
                        // set_power_mode posts StatusChanged itself once applied.
                        battery::set_power_mode(mode);
                        self.refresh(true);
                        cx.invalidate();
                    }
                    Hit::Settings => {
                        self.close(cx);
                        power::open("ms-settings:powersleep");
                    }
                }
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN && *wparam as u16 == VK_ESCAPE.0 => {
                self.close(cx);
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
