//! Right-click context menu for dock icons (Glass backdrop + activatable Surface).

use std::cell::RefCell;
use std::rc::Rc;

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::theme;

pub const POPUP_NAME: &str = "dock_menu";

#[derive(Clone, Debug)]
pub enum MenuAction {
    ActivateWindow(HWND),
    TogglePin(String),
    ShowInExplorer(String),
    /// Reveal the path in kaa Finder (used when Finder replaces File Explorer).
    ShowInFinder(String),
    NewWindow(String),
    QuitApp(String),
    OpenRecycleBin,
    EmptyRecycleBin,
}

#[derive(Clone, Debug)]
pub enum MenuRow {
    Item { label: String, icon: char, action: MenuAction, enabled: bool },
    Separator,
}

#[derive(Default)]
struct MenuState {
    rows: Vec<MenuRow>,
    pending_action: Option<MenuAction>,
    dock_hwnd: HWND,
    dock_msg: u32,
}

pub struct DockMenu {
    glass: Glass,
    surface: Surface,
    state: Rc<RefCell<MenuState>>,
}

impl DockMenu {
    pub fn create(dock_hwnd: HWND, dock_msg: u32) -> Result<DockMenu> {
        let mon = monitor::primary();
        let radius_px = theme::MENU_RADIUS * mon.scale;
        let glass = Glass::create_liquid(GlassStyle::MENU, radius_px, 0, 0, 220, 100)?;
        let state = Rc::new(RefCell::new(MenuState {
            rows: Vec::new(),
            pending_action: None,
            dock_hwnd,
            dock_msg,
        }));
        let view = MenuView {
            glass,
            state: state.clone(),
            hover: None,
            open_spring: Spring::bouncy(0.0),
        };
        let surface = Surface::create(
            Box::new(view),
            SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
            0,
            0,
            220,
            100,
        )?;
        Ok(DockMenu { glass, surface, state })
    }

    pub fn take_action(&self) -> Option<MenuAction> {
        self.state.borrow_mut().pending_action.take()
    }

    pub fn is_visible(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.surface.hwnd).as_bool() }
    }

    pub fn hide(&self) {
        self.surface.hide();
        self.glass.hide();
    }

    /// Open the context menu centred horizontally around `anchor_x_px`, sitting above `anchor_bottom_px`.
    pub fn show(&self, rows: Vec<MenuRow>, anchor_x_px: i32, anchor_bottom_px: i32) {
        if rows.is_empty() {
            return;
        }
        let mon = monitor::at(anchor_x_px, anchor_bottom_px);
        let s = mon.scale;

        // Measure required width & height in DIPs.
        let mut max_w = 180.0f32;
        let mut h = 12.0f32; // top + bottom padding
        for row in &rows {
            match row {
                MenuRow::Item { label, .. } => {
                    let (tw, _) = gfx::measure(label, Font::display_medium(13.0));
                    max_w = max_w.max((tw + 52.0).min(280.0));
                    h += 30.0;
                }
                MenuRow::Separator => {
                    h += 9.0;
                }
            }
        }
        let w_px = (max_w * s).round() as i32;
        let h_px = (h * s).round() as i32;
        let margin = (8.0 * s).round() as i32;

        let x = (anchor_x_px - w_px / 2).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (anchor_bottom_px - h_px - margin).max(mon.rect.top + margin);

        {
            let mut st = self.state.borrow_mut();
            st.rows = rows;
            st.pending_action = None;
        }

        crate::app::post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.glass.set_bounds_px(x, y, w_px, h_px);
        self.surface.set_bounds_px(x, y, w_px, h_px);
        self.glass.show();
        self.surface.show(true);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(self.surface.hwnd);
            // Trigger open animation & reset hover.
            let _ = PostMessageW(self.surface.hwnd, WM_MENU_OPEN, WPARAM(0), LPARAM(0));
        }
    }
}

const WM_MENU_OPEN: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x240;

struct MenuView {
    glass: Glass,
    state: Rc<RefCell<MenuState>>,
    hover: Option<usize>,
    open_spring: Spring,
}

impl MenuView {
    fn row_rects(&self, w: f32) -> Vec<(usize, Rect)> {
        let st = self.state.borrow();
        let mut out = Vec::new();
        let mut y = 6.0;
        for (i, row) in st.rows.iter().enumerate() {
            match row {
                MenuRow::Item { .. } => {
                    out.push((i, Rect::new(6.0, y, w - 12.0, 30.0)));
                    y += 30.0;
                }
                MenuRow::Separator => {
                    y += 9.0;
                }
            }
        }
        out
    }

    fn hit(&self, w: f32, x: f32, y: f32) -> Option<usize> {
        let st = self.state.borrow();
        for (i, r) in self.row_rects(w) {
            if r.contains(x, y) {
                if let Some(MenuRow::Item { enabled: true, .. }) = st.rows.get(i) {
                    return Some(i);
                }
            }
        }
        None
    }

    fn activate_index(&mut self, cx: &mut Ctx, idx: usize) {
        let mut st = self.state.borrow_mut();
        if let Some(MenuRow::Item { action, enabled: true, .. }) = st.rows.get(idx).cloned() {
            st.pending_action = Some(action);
            let hwnd = st.dock_hwnd;
            let msg = st.dock_msg;
            drop(st);
            self.glass.hide();
            cx.hide();
            cx.stop_animating();
            unsafe {
                let _ = PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn move_selection(&mut self, dir: isize) {
        let st = self.state.borrow();
        let selectable: Vec<usize> = st
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| match r {
                MenuRow::Item { enabled: true, .. } => Some(i),
                _ => None,
            })
            .collect();
        if selectable.is_empty() {
            return;
        }
        let next = match self.hover.and_then(|cur| selectable.iter().position(|&i| i == cur)) {
            Some(pos) => {
                let n = selectable.len() as isize;
                selectable[((pos as isize + dir).rem_euclid(n)) as usize]
            }
            None => {
                if dir >= 0 {
                    selectable[0]
                } else {
                    *selectable.last().unwrap()
                }
            }
        };
        self.hover = Some(next);
    }
}

impl View for MenuView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let slide = (1.0 - t) * 8.0;

        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), theme::MENU_RADIUS, t, 0.46);

        let st = self.state.borrow();
        let mut y = 6.0 + slide;
        for (i, row) in st.rows.iter().enumerate() {
            match row {
                MenuRow::Item { label, icon, enabled, .. } => {
                    let r = Rect::new(6.0, y, w - 12.0, 30.0);
                    let hovered = *enabled && self.hover == Some(i);
                    if hovered {
                        p.fill_rrect(r, 7.0, theme::APPLE_BLUE.alpha(0.88 * t));
                        p.stroke_rrect(r, 7.0, 0.75, Color::WHITE.alpha(0.22 * t));
                    }
                    let fg = if *enabled { Color::WHITE.alpha(t) } else { theme::OVERLAY0.alpha(t) };
                    p.icon(*icon, Rect::new(r.x + 6.0, r.y, 22.0, r.h), 13.0, fg);
                    let text_r = Rect::new(r.x + 32.0, r.y, (r.w - 40.0).max(0.0), r.h);
                    p.push_clip(text_r);
                    p.text(label, text_r, Font::display_medium(13.0), fg, Align::Left);
                    p.pop_clip();
                    y += 30.0;
                }
                MenuRow::Separator => {
                    let sy = y + 4.5;
                    p.line(12.0, sy, w - 12.0, sy, 0.8, Color::WHITE.alpha(0.14 * t));
                    y += 9.0;
                }
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                let (w, _) = cx.size();
                let h = self.hit(w, *x, *y);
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
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, _) = cx.size();
                if let Some(i) = self.hit(w, *x, *y) {
                    self.activate_index(cx, i);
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
                self.glass.hide();
                cx.hide();
                cx.stop_animating();
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(POPUP_NAME) && cx.is_visible() {
                    self.glass.hide();
                    cx.hide();
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_MENU_OPEN => {
                self.hover = None;
                self.open_spring.snap(0.0);
                self.open_spring.set(1.0);
                cx.animate();
                cx.invalidate();
                let _ = wparam;
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN => {
                let vk = *wparam as u16;
                if vk == VK_ESCAPE.0 {
                    self.glass.hide();
                    cx.hide();
                    cx.stop_animating();
                } else if vk == VK_DOWN.0 {
                    self.move_selection(1);
                    cx.invalidate();
                } else if vk == VK_UP.0 {
                    self.move_selection(-1);
                    cx.invalidate();
                } else if vk == VK_RETURN.0 {
                    if let Some(i) = self.hover {
                        self.activate_index(cx, i);
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
