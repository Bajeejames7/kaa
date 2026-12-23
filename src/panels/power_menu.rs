//! Power / system menu (left-aligned under the top-bar logo).
//!
//! Items: About This PC, System Settings…, App Store…, Force Quit…,
//! Sleep, Restart…, Shut Down… (inline confirmation), Lock Screen,
//! Log Out <user>, Quit kaa. Keyboard (Up/Down/Enter/Esc) + mouse.

use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::power;
use crate::theme;

pub const POPUP_NAME: &str = "power_menu";

const PANEL_W: f32 = 240.0;
const ROW_H: f32 = 30.0;
const SEP_H: f32 = 9.0;
const PAD: f32 = 6.0;
/// Clicks on Confirm this soon after the confirmation appeared are ignored,
/// so a double-click on Restart/Shut Down can never skip the prompt.
const CONFIRM_ARM: Duration = Duration::from_millis(450);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    About,
    Settings,
    Store,
    ForceQuit,
    Sleep,
    Restart,
    ShutDown,
    Lock,
    LogOut,
    QuitKaa,
}

enum Row {
    Item { label: String, icon: char, action: Action, danger: bool },
    Separator,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    Row(usize),
    Ok,
    Cancel,
    /// Inside the confirming row but on neither button: does nothing.
    Inert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmChoice {
    Confirm,
    Cancel,
}

struct PowerMenuView {
    glass: Glass,
    rows: Vec<Row>,
    hover: Option<usize>,
    /// Row index currently showing inline confirmation (Restart / Shut Down).
    confirming: Option<usize>,
    confirm_choice: ConfirmChoice,
    /// When the inline confirmation appeared.
    confirm_at: Option<Instant>,
    /// Target under the cursor at MouseDown; MouseUp only acts on the same target.
    pressed: Option<Press>,
    open_spring: Spring,
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let rows = build_rows();
    let h_dip = measure_height(&rows);
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (h_dip * s).round() as i32;
    let rad_px = theme::MENU_RADIUS * s;

    let glass = Glass::create_liquid(GlassStyle::MENU, rad_px, 0, 0, w_px, h_px)?;
    let view = PowerMenuView {
        glass,
        rows,
        hover: None,
        confirming: None,
        confirm_choice: ConfirmChoice::Cancel,
        confirm_at: None,
        pressed: None,
        open_spring: Spring::bouncy(0.0),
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

fn build_rows() -> Vec<Row> {
    let user = power::user_name();
    vec![
        Row::Item { label: "About This PC".into(), icon: '\u{E946}', action: Action::About, danger: false },
        Row::Item { label: "System Settings…".into(), icon: '\u{E713}', action: Action::Settings, danger: false },
        Row::Item { label: "App Store…".into(), icon: '\u{E719}', action: Action::Store, danger: false },
        Row::Separator,
        Row::Item { label: "Force Quit…".into(), icon: '\u{E711}', action: Action::ForceQuit, danger: false },
        Row::Separator,
        Row::Item { label: "Sleep".into(), icon: '\u{E708}', action: Action::Sleep, danger: false },
        Row::Item { label: "Restart…".into(), icon: '\u{E777}', action: Action::Restart, danger: true },
        Row::Item { label: "Shut Down…".into(), icon: '\u{E7E8}', action: Action::ShutDown, danger: true },
        Row::Separator,
        Row::Item { label: "Lock Screen".into(), icon: '\u{E72E}', action: Action::Lock, danger: false },
        Row::Item { label: format!("Log Out {user}"), icon: '\u{F3B1}', action: Action::LogOut, danger: false },
        Row::Separator,
        Row::Item { label: "Quit kaa".into(), icon: '\u{E8BB}', action: Action::QuitKaa, danger: true },
    ]
}

fn measure_height(rows: &[Row]) -> f32 {
    let mut h = PAD * 2.0;
    for r in rows {
        h += match r {
            Row::Item { .. } => ROW_H,
            Row::Separator => SEP_H,
        };
    }
    h
}

impl PowerMenuView {
    fn row_rect(&self, target: usize, w: f32) -> Option<Rect> {
        let mut y = PAD;
        for (i, r) in self.rows.iter().enumerate() {
            let h = match r {
                Row::Item { .. } => ROW_H,
                Row::Separator => SEP_H,
            };
            if i == target {
                return Some(Rect::new(PAD, y, w - PAD * 2.0, h));
            }
            y += h;
        }
        None
    }

    fn confirm_rects(&self, row_r: Rect) -> (Rect, Rect) {
        let btn_h = 22.0;
        let btn_y = row_r.y + (row_r.h - btn_h) / 2.0;
        let cancel_w = 52.0;
        let ok_w = 58.0;
        let cancel_r = Rect::new(row_r.right() - cancel_w - 4.0, btn_y, cancel_w, btn_h);
        let ok_r = Rect::new(cancel_r.x - ok_w - 4.0, btn_y, ok_w, btn_h);
        (ok_r, cancel_r)
    }

    fn hit_row(&self, w: f32, x: f32, y: f32) -> Option<usize> {
        let mut cy = PAD;
        for (i, r) in self.rows.iter().enumerate() {
            match r {
                Row::Item { .. } => {
                    let rect = Rect::new(PAD, cy, w - PAD * 2.0, ROW_H);
                    if rect.contains(x, y) {
                        return Some(i);
                    }
                    cy += ROW_H;
                }
                Row::Separator => {
                    cy += SEP_H;
                }
            }
        }
        None
    }

    /// What a click at (x, y) would act on.
    fn press_at(&self, w: f32, x: f32, y: f32) -> Option<Press> {
        if let Some(ci) = self.confirming {
            if let Some(rr) = self.row_rect(ci, w) {
                let (ok_r, cancel_r) = self.confirm_rects(rr);
                if ok_r.contains(x, y) {
                    return Some(Press::Ok);
                }
                if cancel_r.contains(x, y) {
                    return Some(Press::Cancel);
                }
                if rr.contains(x, y) {
                    return Some(Press::Inert);
                }
            }
        }
        self.hit_row(w, x, y).map(Press::Row)
    }

    fn confirm_armed(&self) -> bool {
        self.confirm_at.map_or(false, |t| t.elapsed() >= CONFIRM_ARM)
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.confirming = None;
        self.confirm_at = None;
        self.pressed = None;
        self.hover = None;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn open_at(&mut self, cx: &mut Ctx, anchor_x: i32, anchor_y: i32) {
        let mon = monitor::at(anchor_x, anchor_y);
        let s = mon.scale;
        let h_dip = measure_height(&self.rows);
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (h_dip * s).round() as i32;
        let gap = (6.0 * s).round() as i32;
        let margin = (8.0 * s).round() as i32;

        // Left-aligned under the logo anchor, clamped to monitor.
        let x = (anchor_x - (16.0 * s).round() as i32).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (anchor_y + gap).clamp(mon.rect.top + margin, mon.rect.bottom - h_px - margin);

        self.confirming = None;
        self.confirm_at = None;
        self.pressed = None;
        self.hover = None;
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn run_action(&mut self, cx: &mut Ctx, action: Action) {
        self.close(cx);
        match action {
            Action::About => cx.post(AppEvent::ToggleAboutPc),
            Action::Settings => cx.post(AppEvent::ToggleSettings),
            Action::Store => power::open("ms-windows-store:"),
            Action::ForceQuit => cx.post(AppEvent::ToggleForceQuit),
            Action::Sleep => power::sleep(),
            Action::Restart => power::restart(),
            Action::ShutDown => power::shut_down(),
            Action::Lock => power::lock(),
            Action::LogOut => power::sign_out(),
            Action::QuitKaa => cx.post(AppEvent::Quit),
        }
    }

    fn trigger_row(&mut self, cx: &mut Ctx, idx: usize) {
        let Some(Row::Item { action, .. }) = self.rows.get(idx) else { return };
        let action = *action;
        if matches!(action, Action::Restart | Action::ShutDown) {
            // Activating the row again never confirms: only the Confirm button
            // (or Enter with Confirm selected) does.
            if self.confirming != Some(idx) {
                self.confirming = Some(idx);
                self.confirm_at = Some(Instant::now());
                self.confirm_choice = ConfirmChoice::Cancel;
                cx.invalidate();
            }
            return;
        }
        self.run_action(cx, action);
    }

    fn move_selection(&mut self, dir: isize) {
        let items: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| matches!(r, Row::Item { .. }).then_some(i))
            .collect();
        if items.is_empty() {
            return;
        }
        let next = match self.hover.and_then(|cur| items.iter().position(|&i| i == cur)) {
            Some(pos) => items[((pos as isize + dir).rem_euclid(items.len() as isize)) as usize],
            None => {
                if dir >= 0 {
                    items[0]
                } else {
                    *items.last().unwrap()
                }
            }
        };
        self.hover = Some(next);
        if self.confirming.is_some() && self.confirming != Some(next) {
            self.confirming = None;
            self.confirm_at = None;
        }
    }
}

impl View for PowerMenuView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let slide = (1.0 - t) * -10.0;

        // Authentic iOS 26 / macOS Tahoe Crystal Liquid Glass menu surface.
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), theme::MENU_RADIUS, t, 0.36);

        let mut y = PAD + slide;
        for (i, row) in self.rows.iter().enumerate() {
            match row {
                Row::Item { label, icon, action, danger } => {
                    let r = Rect::new(PAD, y, w - PAD * 2.0, ROW_H);
                    if self.confirming == Some(i) {
                        p.fill_rrect(r, 7.0, theme::APPLE_RED.alpha(0.22 * t));
                        let prompt = if *action == Action::Restart { "Restart?" } else { "Shut down?" };
                        p.text(
                            prompt,
                            Rect::new(r.x + 10.0, r.y, r.w - 122.0, r.h),
                            Font::display_semibold(12.5),
                            theme::APPLE_RED.alpha(t),
                            Align::Left,
                        );
                        let (ok_r, cancel_r) = self.confirm_rects(r);
                        let ok_bg = if self.confirm_choice == ConfirmChoice::Confirm {
                            theme::APPLE_RED.alpha(0.95 * t)
                        } else {
                            theme::APPLE_RED.alpha(0.70 * t)
                        };
                        p.fill_rrect(ok_r, 6.0, ok_bg);
                        p.text("Confirm", ok_r, Font::display_semibold(11.0), Color::WHITE.alpha(t), Align::Center);

                        let cancel_bg = if self.confirm_choice == ConfirmChoice::Cancel {
                            theme::pill_idle().mul_alpha(1.8 * t)
                        } else {
                            theme::pill_idle().mul_alpha(t)
                        };
                        p.fill_rrect(cancel_r, 6.0, cancel_bg);
                        if self.confirm_choice == ConfirmChoice::Cancel {
                            p.stroke_rrect(cancel_r, 6.0, 0.75, theme::trough_border().mul_alpha(t));
                        }
                        p.text("Cancel", cancel_r, Font::display_medium(11.0), theme::text().mul_alpha(t), Align::Center);
                    } else {
                        let hovered = self.hover == Some(i);
                        if hovered {
                            let bg = if *danger { theme::APPLE_RED.alpha(0.85 * t) } else { theme::accent().alpha(0.88 * t) };
                            p.fill_rrect(r, 7.0, bg);
                            p.stroke_rrect(r, 7.0, 0.75, Color::WHITE.alpha(0.22 * t));
                        }
                        let ink = if *danger { Color::WHITE } else { theme::accent_ink() };
                        let fg = if hovered { ink.alpha(t) } else { theme::text().mul_alpha(t) };
                        let ic_c = if hovered {
                            ink.alpha(t)
                        } else if *danger {
                            theme::APPLE_RED.alpha(0.90 * t)
                        } else {
                            theme::subtext().mul_alpha(t)
                        };
                        p.icon(*icon, Rect::new(r.x + 6.0, r.y, 22.0, r.h), 13.0, ic_c);
                        let text_r = Rect::new(r.x + 34.0, r.y, (r.w - 42.0).max(0.0), r.h);
                        p.push_clip(text_r);
                        p.text(label, text_r, Font::display_medium(13.0), fg, Align::Left);
                        p.pop_clip();
                    }
                    y += ROW_H;
                }
                Row::Separator => {
                    let sy = y + SEP_H / 2.0;
                    p.line(12.0, sy, w - 12.0, sy, 0.8, theme::divider().mul_alpha(t));
                    y += SEP_H;
                }
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::TogglePowerMenu { x, y }) => {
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
            Event::Deactivated => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::MouseMove { x, y } => {
                let (w, _) = cx.size();
                let h = self.hit_row(w, *x, *y);
                let mut changed = h != self.hover;
                self.hover = h;
                if let Some(ci) = self.confirming {
                    if let Some(rr) = self.row_rect(ci, w) {
                        let (ok_r, cancel_r) = self.confirm_rects(rr);
                        let choice = if ok_r.contains(*x, *y) {
                            Some(ConfirmChoice::Confirm)
                        } else if cancel_r.contains(*x, *y) {
                            Some(ConfirmChoice::Cancel)
                        } else {
                            None
                        };
                        if let Some(c) = choice {
                            if c != self.confirm_choice {
                                self.confirm_choice = c;
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                let (w, _) = cx.size();
                self.pressed = self.press_at(w, *x, *y);
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, _) = cx.size();
                let Some(pressed) = self.pressed.take() else { return };
                let target = self.press_at(w, *x, *y);
                if target != Some(pressed) {
                    return;
                }
                match pressed {
                    Press::Ok => {
                        // Ignore a Confirm click that is really the tail of a double-click.
                        if !self.confirm_armed() {
                            return;
                        }
                        if let Some(ci) = self.confirming {
                            if let Some(Row::Item { action, .. }) = self.rows.get(ci) {
                                let act = *action;
                                self.run_action(cx, act);
                            }
                        }
                    }
                    Press::Cancel => {
                        self.confirming = None;
                        self.confirm_at = None;
                        cx.invalidate();
                    }
                    Press::Inert => {}
                    Press::Row(idx) => {
                        if self.confirming.is_some() && self.confirming != Some(idx) {
                            self.confirming = None;
                            self.confirm_at = None;
                            cx.invalidate();
                        }
                        self.trigger_row(cx, idx);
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
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN => {
                let vk = *wparam as u16;
                if vk == VK_ESCAPE.0 {
                    if self.confirming.take().is_some() {
                        self.confirm_at = None;
                        cx.invalidate();
                    } else {
                        self.close(cx);
                    }
                } else if vk == VK_DOWN.0 {
                    self.move_selection(1);
                    cx.invalidate();
                } else if vk == VK_UP.0 {
                    self.move_selection(-1);
                    cx.invalidate();
                } else if vk == VK_LEFT.0 && self.confirming.is_some() {
                    self.confirm_choice = ConfirmChoice::Confirm;
                    cx.invalidate();
                } else if vk == VK_RIGHT.0 && self.confirming.is_some() {
                    self.confirm_choice = ConfirmChoice::Cancel;
                    cx.invalidate();
                } else if vk == VK_RETURN.0 {
                    if let Some(ci) = self.confirming {
                        if self.confirm_choice == ConfirmChoice::Confirm {
                            if let Some(Row::Item { action, .. }) = self.rows.get(ci) {
                                let act = *action;
                                self.run_action(cx, act);
                            }
                        } else {
                            self.confirming = None;
                            self.confirm_at = None;
                            cx.invalidate();
                        }
                    } else if let Some(idx) = self.hover {
                        self.trigger_row(cx, idx);
                    }
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                // The anchor under the logo moved; close rather than float in a stale spot.
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
