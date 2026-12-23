//! Authentic macOS Tahoe 26 Liquid Glass **Go** and **Window** top-bar dropdown menus.
//!
//! - **Go Menu** (macOS Finder Go): Home, Desktop, Documents, Downloads, Pictures,
//!   Music, Applications, Computer, Network, Recycle Bin.
//! - **Window Menu** (macOS Sequoia/Tahoe Window): Minimize (plays 60 fps Genie!),
//!   Zoom / Maximize, Tile Left, Tile Right, Center Window, Snap Layouts (`Win+Z`),
//!   Mission Control / Task View (`Win+Tab`), Close Window.

use std::path::PathBuf;

use windows::core::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_DOWN, VK_ESCAPE, VK_LEFT, VK_LWIN, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, IsWindow, IsZoomed, SetWindowPos, ShowWindowAsync, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, WM_KEYDOWN,
};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{apps, power};
use crate::theme;

pub const GO_POPUP_NAME: &str = "go_menu";
pub const WINDOW_POPUP_NAME: &str = "window_menu";

const PANEL_W: f32 = 224.0;
const ROW_H: f32 = 29.0;
const SEP_H: f32 = 9.0;
const PAD: f32 = 6.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuKind {
    Go,
    Window,
}

#[derive(Clone)]
enum MenuAction {
    OpenFinder(String),
    OpenPath(String),
    Minimize,
    Zoom,
    TileLeft,
    TileRight,
    CenterWindow,
    SnapLayouts,
    TaskView,
    CloseWindow,
}

enum Row {
    Item { label: &'static str, shortcut: &'static str, icon: char, action: MenuAction, danger: bool },
    Separator,
}

struct BarMenuView {
    kind: MenuKind,
    glass: Glass,
    rows: Vec<Row>,
    hover: Option<usize>,
    open_spring: Spring,
    target_window: Option<HWND>,
}

pub fn create_go() -> Result<Surface> {
    create_menu(MenuKind::Go)
}

pub fn create_window() -> Result<Surface> {
    create_menu(MenuKind::Window)
}

fn user_folder(name: &str) -> String {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Users"));
    if name.is_empty() {
        return home.to_string_lossy().into_owned();
    }
    let od = home.join("OneDrive").join(name);
    if od.exists() {
        od.to_string_lossy().into_owned()
    } else {
        home.join(name).to_string_lossy().into_owned()
    }
}

fn build_rows(kind: MenuKind) -> Vec<Row> {
    match kind {
        MenuKind::Go => vec![
            Row::Item { label: "Home", shortcut: "", icon: '\u{E80F}', action: MenuAction::OpenFinder(user_folder("")), danger: false },
            Row::Item { label: "Desktop", shortcut: "", icon: '\u{E7F4}', action: MenuAction::OpenFinder(user_folder("Desktop")), danger: false },
            Row::Item { label: "Documents", shortcut: "", icon: '\u{E8A5}', action: MenuAction::OpenFinder(user_folder("Documents")), danger: false },
            Row::Item { label: "Downloads", shortcut: "", icon: '\u{E896}', action: MenuAction::OpenFinder(user_folder("Downloads")), danger: false },
            Row::Item { label: "Pictures", shortcut: "", icon: '\u{EB9F}', action: MenuAction::OpenFinder(user_folder("Pictures")), danger: false },
            Row::Item { label: "Music", shortcut: "", icon: '\u{EC4F}', action: MenuAction::OpenFinder(user_folder("Music")), danger: false },
            Row::Separator,
            Row::Item { label: "Applications", shortcut: "", icon: '\u{E71D}', action: MenuAction::OpenPath("shell:AppsFolder".into()), danger: false },
            Row::Item { label: "Computer (C:)", shortcut: "", icon: '\u{E7F8}', action: MenuAction::OpenFinder(r"C:\".into()), danger: false },
            Row::Item { label: "Windows Explorer ↗", shortcut: "", icon: '\u{E8A7}', action: MenuAction::OpenPath("explorer.exe".into()), danger: false },
            Row::Separator,
            Row::Item { label: "Recycle Bin", shortcut: "", icon: '\u{E74D}', action: MenuAction::OpenPath("shell:RecycleBinFolder".into()), danger: false },
        ],
        MenuKind::Window => vec![
            Row::Item { label: "Minimize", shortcut: "Win+↓", icon: '\u{E921}', action: MenuAction::Minimize, danger: false },
            Row::Item { label: "Zoom", shortcut: "Win+↑", icon: '\u{E922}', action: MenuAction::Zoom, danger: false },
            Row::Separator,
            Row::Item { label: "Move to Left Half", shortcut: "Win+←", icon: '\u{E9A8}', action: MenuAction::TileLeft, danger: false },
            Row::Item { label: "Move to Right Half", shortcut: "Win+→", icon: '\u{E9A9}', action: MenuAction::TileRight, danger: false },
            Row::Item { label: "Center Window", shortcut: "", icon: '\u{E73F}', action: MenuAction::CenterWindow, danger: false },
            Row::Separator,
            Row::Item { label: "Snap Layouts…", shortcut: "Win+Z", icon: '\u{F0E2}', action: MenuAction::SnapLayouts, danger: false },
            Row::Item { label: "Mission Control", shortcut: "Win+Tab", icon: '\u{E7C4}', action: MenuAction::TaskView, danger: false },
            Row::Separator,
            Row::Item { label: "Close Window", shortcut: "Alt+F4", icon: '\u{E8BB}', action: MenuAction::CloseWindow, danger: true },
        ],
    }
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

fn create_menu(kind: MenuKind) -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let rows = build_rows(kind);
    let h_dip = measure_height(&rows);
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (h_dip * s).round() as i32;

    let glass = Glass::create_liquid(GlassStyle::MENU, theme::MENU_RADIUS * s, 0, 0, w_px, h_px)?;
    let view = BarMenuView {
        kind,
        glass,
        rows,
        hover: None,
        open_spring: Spring::bouncy(0.0),
        target_window: None,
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

fn press_win_key(vk: VIRTUAL_KEY) {
    let k = |code: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [k(VK_LWIN, false), k(vk, false), k(vk, true), k(VK_LWIN, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn center_window_on_workarea(hwnd: HWND) {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return;
        }
        if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let mon = monitor::primary();
        let ww = (mon.work.right - mon.work.left).max(400);
        let wh = (mon.work.bottom - mon.work.top).max(300);
        let w = (ww as f32 * 0.78).round() as i32;
        let h = (wh as f32 * 0.82).round() as i32;
        let x = mon.work.left + (ww - w) / 2;
        let y = mon.work.top + (wh - h) / 2;
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

impl BarMenuView {
    fn popup_name(&self) -> &'static str {
        match self.kind {
            MenuKind::Go => GO_POPUP_NAME,
            MenuKind::Window => WINDOW_POPUP_NAME,
        }
    }

    fn hit_row(&self, w: f32, x: f32, y: f32) -> Option<usize> {
        let mut cy = PAD;
        for (i, r) in self.rows.iter().enumerate() {
            match r {
                Row::Item { .. } => {
                    if Rect::new(PAD, cy, w - PAD * 2.0, ROW_H).contains(x, y) {
                        return Some(i);
                    }
                    cy += ROW_H;
                }
                Row::Separator => cy += SEP_H,
            }
        }
        None
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn open_at(&mut self, cx: &mut Ctx, anchor_x: i32, anchor_y: i32) {
        if self.kind == MenuKind::Window {
            self.target_window = apps::foreground_app_hwnd();
        }
        let mon = monitor::at(anchor_x, anchor_y);
        let s = mon.scale;
        let h_dip = measure_height(&self.rows);
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (h_dip * s).round() as i32;
        let gap = (6.0 * s).round() as i32;
        let margin = (8.0 * s).round() as i32;
        let x = (anchor_x - (24.0 * s).round() as i32).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (anchor_y + gap).clamp(mon.rect.top + margin, mon.rect.bottom - h_px - margin);

        self.hover = None;
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(self.popup_name()) });
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn run_action(&mut self, cx: &mut Ctx, action: MenuAction) {
        let target = self.target_window;
        self.close(cx);
        match action {
            MenuAction::OpenFinder(p) => {
                if crate::config::current().finder.use_for_shortcuts {
                    cx.post(AppEvent::OpenFinder(p));
                } else {
                    power::open(&p);
                }
            }
            MenuAction::OpenPath(p) => power::open(&p),
            MenuAction::Minimize => {
                if let Some(h) = target {
                    crate::dock::genie_minimize(h);
                }
            }
            MenuAction::Zoom => {
                if let Some(h) = target {
                    apps::toggle_maximize(h);
                }
            }
            MenuAction::TileLeft => {
                if let Some(h) = target {
                    apps::activate_window(h);
                    std::thread::spawn(|| {
                        std::thread::sleep(std::time::Duration::from_millis(60));
                        press_win_key(VK_LEFT);
                    });
                }
            }
            MenuAction::TileRight => {
                if let Some(h) = target {
                    apps::activate_window(h);
                    std::thread::spawn(|| {
                        std::thread::sleep(std::time::Duration::from_millis(60));
                        press_win_key(VK_RIGHT);
                    });
                }
            }
            MenuAction::CenterWindow => {
                if let Some(h) = target {
                    center_window_on_workarea(h);
                    apps::activate_window(h);
                }
            }
            MenuAction::SnapLayouts => {
                if let Some(h) = target {
                    apps::activate_window(h);
                }
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    press_win_key(VIRTUAL_KEY(b'Z' as u16));
                });
            }
            MenuAction::TaskView => {
                press_win_key(VK_TAB);
            }
            MenuAction::CloseWindow => {
                if let Some(h) = target {
                    apps::close_window(h);
                }
            }
        }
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
            None => if dir >= 0 { items[0] } else { *items.last().unwrap() },
        };
        self.hover = Some(next);
    }
}

impl View for BarMenuView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let slide = (1.0 - t) * -8.0;
        let accent = theme::accent();
        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::muted().mul_alpha(t);

        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), theme::MENU_RADIUS, t, 0.36);

        let mut y = PAD + slide;
        for (i, row) in self.rows.iter().enumerate() {
            match row {
                Row::Item { label, shortcut, icon, danger, .. } => {
                    let r = Rect::new(PAD, y, w - PAD * 2.0, ROW_H);
                    let hovered = self.hover == Some(i);
                    if hovered {
                        let bg = if *danger { theme::APPLE_RED.alpha(0.86 * t) } else { accent.alpha(0.88 * t) };
                        p.fill_rrect(r, 7.0, bg);
                        p.stroke_rrect(r, 7.0, 0.75, Color::WHITE.alpha(0.22 * t));
                    }
                    let fg = if hovered { Color::WHITE.alpha(t) } else { ink };
                    let ic_c = if hovered {
                        Color::WHITE.alpha(t)
                    } else if *danger {
                        theme::APPLE_RED.alpha(0.90 * t)
                    } else {
                        sub
                    };
                    p.icon(*icon, Rect::new(r.x + 6.0, r.y, 20.0, r.h), 12.5, ic_c);
                    let text_r = Rect::new(r.x + 32.0, r.y, r.w - 86.0, r.h);
                    p.push_clip(text_r);
                    p.text(label, text_r, Font::display_medium(12.5), fg, Align::Left);
                    p.pop_clip();
                    if !shortcut.is_empty() {
                        let sc_c = if hovered { Color::WHITE.alpha(0.82 * t) } else { dim };
                        p.text(shortcut, Rect::new(r.right() - 56.0, r.y, 48.0, r.h), Font::ui(10.5), sc_c, Align::Right);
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
            Event::App(AppEvent::ToggleGoMenu { x, y }) if self.kind == MenuKind::Go => {
                if cx.is_visible() { self.close(cx); } else { self.open_at(cx, *x, *y); }
            }
            Event::App(AppEvent::ToggleWindowMenu { x, y }) if self.kind == MenuKind::Window => {
                if cx.is_visible() { self.close(cx); } else { self.open_at(cx, *x, *y); }
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(self.popup_name()) && cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() { cx.invalidate(); }
            }
            Event::Deactivated => {
                if cx.is_visible() { self.close(cx); }
            }
            Event::MouseMove { x, y } => {
                let (w, _) = cx.size();
                let h = self.hit_row(w, *x, *y);
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() { cx.invalidate(); }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, _) = cx.size();
                if let Some(idx) = self.hit_row(w, *x, *y) {
                    if let Some(Row::Item { action, .. }) = self.rows.get(idx) {
                        let act = action.clone();
                        self.run_action(cx, act);
                    }
                }
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() { cx.stop_animating(); }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN => {
                let vk = *wparam as u16;
                if vk == VK_ESCAPE.0 {
                    self.close(cx);
                } else if vk == VK_DOWN.0 {
                    self.move_selection(1);
                    cx.invalidate();
                } else if vk == VK_UP.0 {
                    self.move_selection(-1);
                    cx.invalidate();
                } else if vk == VK_RETURN.0 {
                    if let Some(idx) = self.hover {
                        if let Some(Row::Item { action, .. }) = self.rows.get(idx) {
                            let act = action.clone();
                            self.run_action(cx, act);
                        }
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
