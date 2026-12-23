//! Right-click context menu for Finder: a small topmost Liquid Glass popup that
//! follows the Light/Dark theme. Created lazily on the first right click.
//!
//! The menu owns no Finder state. Whenever it closes it posts `WM_FINDER_MENU_PICK`
//! to Finder, which calls `take_result()` for the picked id (if any) and whether it
//! should take the focus back.
//!
//! Showing and hiding are posted to the menu window and done there with deferred
//! `Ctx` ops, so neither window is re-entered while it is handling an event
//! (activation messages are sent synchronously).

use std::cell::RefCell;
use std::rc::Rc;

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_RETURN, VK_SPACE, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, PostMessageW, WM_APP, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::theme;

pub const POPUP_NAME: &str = "finder_menu";

/// Posted to the Finder window when an item was picked.
pub const WM_FINDER_MENU_PICK: u32 = WM_APP + 0x431;
const WM_MENU_OPEN: u32 = WM_APP + 0x432;
const WM_MENU_HIDE: u32 = WM_APP + 0x436;

const ROW_H: f32 = 26.0;
const SEP_H: f32 = 9.0;
const PAD: f32 = 6.0;
const RADIUS: f32 = 12.0;

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: String,
    pub icon: char,
    pub id: u32,
    pub enabled: bool,
    pub checked: bool,
    pub danger: bool,
    pub hint: &'static str,
}

impl MenuItem {
    pub fn new(id: u32, icon: char, label: impl Into<String>) -> MenuItem {
        MenuItem { label: label.into(), icon, id, enabled: true, checked: false, danger: false, hint: "" }
    }
    pub fn hint(mut self, h: &'static str) -> Self {
        self.hint = h;
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
}

#[derive(Clone, Debug)]
pub enum MenuRow {
    Item(MenuItem),
    Separator,
}

struct State {
    rows: Vec<MenuRow>,
    choice: Option<u32>,
    /// Closed by a pick or Escape: Finder should take the focus back.
    refocus: bool,
    /// Physical px bounds for the next open.
    bounds: (i32, i32, i32, i32),
    owner: HWND,
}

pub struct FinderMenu {
    surface: Surface,
    state: Rc<RefCell<State>>,
}

impl FinderMenu {
    pub fn create(owner: HWND) -> Result<FinderMenu> {
        let mon = monitor::primary();
        let glass = Glass::create_liquid(GlassStyle::MENU, RADIUS * mon.scale, 0, 0, 220, 100)?;
        let state = Rc::new(RefCell::new(State { rows: Vec::new(), choice: None, refocus: false, bounds: (0, 0, 1, 1), owner }));
        let view = MenuView { glass, state: state.clone(), hover: None, open_spring: Spring::bouncy(0.0), pressed: None };
        let surface = Surface::create(
            Box::new(view),
            SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
            0,
            0,
            220,
            100,
        )?;
        Ok(FinderMenu { surface, state })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.surface.hwnd).as_bool() }
    }

    /// Close the menu (posted; safe to call from inside another surface's event).
    pub fn hide(&self) {
        if self.is_visible() {
            unsafe {
                let _ = PostMessageW(self.surface.hwnd, WM_MENU_HIDE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// (picked item id, Finder should refocus itself). Clears both.
    pub fn take_result(&self) -> (Option<u32>, bool) {
        let mut st = self.state.borrow_mut();
        (st.choice.take(), std::mem::take(&mut st.refocus))
    }

    /// Open with the top-left corner at the cursor (physical px), flipped so it stays on the monitor.
    pub fn show(&self, rows: Vec<MenuRow>, x_px: i32, y_px: i32) {
        if rows.is_empty() {
            return;
        }
        let mon = monitor::at(x_px, y_px);
        let s = mon.scale;
        let label_font = Font::display_medium(12.5);
        let hint_font = Font::ui(11.0);
        let mut w = 190.0f32;
        let mut h = PAD * 2.0;
        for row in &rows {
            match row {
                MenuRow::Item(it) => {
                    let lw = gfx::measure(&it.label, label_font).0;
                    let hw = if it.hint.is_empty() { 0.0 } else { gfx::measure(it.hint, hint_font).0 + 18.0 };
                    w = w.max((lw + hw + 52.0).min(340.0));
                    h += ROW_H;
                }
                MenuRow::Separator => h += SEP_H,
            }
        }
        let w_px = (w * s).round() as i32;
        let h_px = (h * s).round() as i32;
        let m = (4.0 * s).round() as i32;
        let mut x = x_px + 2;
        let mut y = y_px + 2;
        if x + w_px > mon.rect.right - m {
            x = (x_px - w_px - 2).max(mon.rect.left + m);
        }
        if y + h_px > mon.work.bottom - m {
            y = (y_px - h_px - 2).max(mon.rect.top + m);
        }
        {
            let mut st = self.state.borrow_mut();
            st.rows = rows;
            st.choice = None;
            st.refocus = false;
            st.bounds = (x, y, w_px, h_px);
        }
        crate::app::post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        unsafe {
            let _ = PostMessageW(self.surface.hwnd, WM_MENU_OPEN, WPARAM(0), LPARAM(0));
        }
    }
}

struct MenuView {
    glass: Glass,
    state: Rc<RefCell<State>>,
    hover: Option<usize>,
    pressed: Option<usize>,
    open_spring: Spring,
}

impl MenuView {
    fn row_rects(&self, w: f32) -> Vec<(usize, Rect)> {
        let st = self.state.borrow();
        let mut out = Vec::with_capacity(st.rows.len());
        let mut y = PAD;
        for (i, row) in st.rows.iter().enumerate() {
            match row {
                MenuRow::Item(_) => {
                    out.push((i, Rect::new(PAD, y, w - PAD * 2.0, ROW_H)));
                    y += ROW_H;
                }
                MenuRow::Separator => y += SEP_H,
            }
        }
        out
    }

    fn hit(&self, w: f32, x: f32, y: f32) -> Option<usize> {
        let rects = self.row_rects(w);
        let st = self.state.borrow();
        rects.into_iter().find(|(_, r)| r.contains(x, y)).and_then(|(i, _)| match st.rows.get(i) {
            Some(MenuRow::Item(it)) if it.enabled => Some(i),
            _ => None,
        })
    }

    fn dismiss(&mut self, cx: &mut Ctx, refocus_owner: bool) {
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
        self.hover = None;
        self.pressed = None;
        let owner = {
            let mut st = self.state.borrow_mut();
            st.refocus = refocus_owner;
            st.owner
        };
        unsafe {
            let _ = PostMessageW(owner, WM_FINDER_MENU_PICK, WPARAM(0), LPARAM(0));
        }
    }

    fn pick(&mut self, cx: &mut Ctx, idx: usize) {
        let id = match self.state.borrow().rows.get(idx) {
            Some(MenuRow::Item(it)) if it.enabled => it.id,
            _ => return,
        };
        self.state.borrow_mut().choice = Some(id);
        self.dismiss(cx, true);
    }

    fn move_hover(&mut self, dir: isize) {
        let st = self.state.borrow();
        let selectable: Vec<usize> = st
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| matches!(r, MenuRow::Item(it) if it.enabled).then_some(i))
            .collect();
        if selectable.is_empty() {
            return;
        }
        let next = match self.hover.and_then(|cur| selectable.iter().position(|&i| i == cur)) {
            Some(pos) => selectable[((pos as isize + dir).rem_euclid(selectable.len() as isize)) as usize],
            None if dir >= 0 => selectable[0],
            None => selectable[selectable.len() - 1],
        };
        drop(st);
        self.hover = Some(next);
    }
}

impl View for MenuView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let slide = (1.0 - t) * -4.0;
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), RADIUS, t, 0.62);

        let ink = theme::text().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let accent = theme::accent();
        let on_acc = theme::accent_ink().alpha(t);
        let div = theme::divider().mul_alpha(t);
        let st = self.state.borrow();
        let mut y = PAD + slide;
        for (i, row) in st.rows.iter().enumerate() {
            match row {
                MenuRow::Item(it) => {
                    let r = Rect::new(PAD, y, w - PAD * 2.0, ROW_H);
                    let hov = it.enabled && self.hover == Some(i);
                    if hov {
                        let fill = if it.danger { theme::APPLE_RED } else { accent };
                        p.fill_rrect(r, 6.0, fill.alpha(0.92 * t));
                    }
                    let fg = if !it.enabled {
                        muted.mul_alpha(0.7)
                    } else if hov {
                        if it.danger { Color::WHITE.alpha(t) } else { on_acc }
                    } else if it.danger {
                        theme::APPLE_RED.alpha(t)
                    } else {
                        ink
                    };
                    let glyph = if it.checked { '\u{E73E}' } else { it.icon };
                    if glyph != '\0' {
                        p.icon(glyph, Rect::new(r.x + 4.0, r.y, 22.0, r.h), 12.0, fg);
                    }
                    let hint_w = if it.hint.is_empty() { 0.0 } else { gfx::measure(it.hint, Font::ui(11.0)).0 + 10.0 };
                    let tr = Rect::new(r.x + 30.0, r.y, (r.w - 38.0 - hint_w).max(0.0), r.h);
                    p.push_clip(tr);
                    p.text(&it.label, tr, Font::display_medium(12.5), fg, Align::Left);
                    p.pop_clip();
                    if !it.hint.is_empty() {
                        let hc = if hov { fg.mul_alpha(0.8) } else { muted };
                        p.text(it.hint, Rect::new(r.right() - hint_w - 8.0, r.y, hint_w, r.h), Font::ui(11.0), hc, Align::Right);
                    }
                    y += ROW_H;
                }
                MenuRow::Separator => {
                    let sy = y + SEP_H / 2.0;
                    p.line(PAD + 8.0, sy, w - PAD - 8.0, sy, 0.8, div);
                    y += SEP_H;
                }
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                let (w, _) = cx.size();
                let h = self.hit(w, *x, *y);
                if h.is_some() && h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left | Button::Right } => {
                let (w, _) = cx.size();
                self.pressed = self.hit(w, *x, *y);
            }
            Event::MouseUp { x, y, button: Button::Left | Button::Right } => {
                let (w, _) = cx.size();
                let hit = self.hit(w, *x, *y);
                // A release that ends the opening right-click lands here without a press: allow it
                // only when the pointer moved onto a row (the press happened in Finder).
                let pressed = self.pressed.take();
                if let Some(i) = hit {
                    if pressed.is_none() || pressed == Some(i) {
                        self.pick(cx, i);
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
            Event::Deactivated => {
                if cx.is_visible() {
                    self.dismiss(cx, false);
                }
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(POPUP_NAME) && cx.is_visible() {
                    self.dismiss(cx, false);
                }
            }
            Event::App(AppEvent::CloseFinder) => {
                if cx.is_visible() {
                    self.dismiss(cx, false);
                }
            }
            Event::App(AppEvent::ThemeChanged) => cx.invalidate(),
            Event::Raw { msg, .. } if *msg == WM_MENU_OPEN => {
                let (x, y, w, h) = self.state.borrow().bounds;
                self.hover = None;
                self.pressed = None;
                self.open_spring.snap(0.0);
                self.open_spring.set(1.0);
                self.glass.set_bounds_px(x, y, w, h);
                self.glass.show();
                cx.set_bounds_px(x, y, w, h);
                cx.show(true);
                cx.focus();
                cx.animate();
                cx.invalidate();
            }
            Event::Raw { msg, .. } if *msg == WM_MENU_HIDE => {
                if cx.is_visible() {
                    self.dismiss(cx, false);
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN => {
                let vk = *wparam as u16;
                if vk == VK_ESCAPE.0 {
                    self.dismiss(cx, true);
                } else if vk == VK_DOWN.0 {
                    self.move_hover(1);
                    cx.invalidate();
                } else if vk == VK_UP.0 {
                    self.move_hover(-1);
                    cx.invalidate();
                } else if vk == VK_HOME.0 {
                    self.hover = None;
                    self.move_hover(1);
                    cx.invalidate();
                } else if vk == VK_END.0 {
                    self.hover = None;
                    self.move_hover(-1);
                    cx.invalidate();
                } else if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                    if let Some(i) = self.hover {
                        self.pick(cx, i);
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
