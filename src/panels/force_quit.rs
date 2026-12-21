//! Authentic macOS Tahoe 26 Crystal Liquid Glass "Force Quit Applications" dialog.
//!
//! Triggered from Apple menu -> Force Quit… (`AppEvent::ToggleForceQuit`).
//! Lists running apps with real icons, live `(not responding)` detection via
//! `IsHungAppWindow`, keyboard + mouse selection, and safe instant Force Quit.

use std::collections::{HashMap, HashSet};

use windows::core::Result;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, IsHungAppWindow, WM_APP, WM_KEYDOWN,
};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, AppGroup};
use crate::sys::icons::{Icon, Loader};
use crate::sys::power;
use crate::theme;

pub const POPUP_NAME: &str = "force_quit";
const WM_FQ_ICON: u32 = WM_APP + 0x270;

const WIN_W: f32 = 360.0;
const WIN_H: f32 = 408.0;
const WIN_R: f32 = 26.0;
const PAD: f32 = 16.0;
const ROW_H: f32 = 36.0;
const MAX_VISIBLE: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    CloseDot,
    Row(usize),
    ActivityMonitor,
    ForceQuitBtn,
}

struct RunningEntry {
    group: AppGroup,
    not_responding: bool,
}

struct ForceQuitView {
    glass: Glass,
    open_spring: Spring,
    entries: Vec<RunningEntry>,
    selected: usize,
    hover: Option<Hit>,
    loader: Option<Loader>,
    requested_icons: HashSet<String>,
    pending_raw: HashMap<String, Option<Icon>>,
    bitmaps: HashMap<String, Option<ID2D1Bitmap1>>,
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (WIN_W * s).round() as i32;
    let h_px = (WIN_H * s).round() as i32;
    let x = mon.rect.left + (mon.width() - w_px) / 2;
    let y = mon.rect.top + (mon.height() - h_px) / 2;

    let glass = Glass::create_liquid(GlassStyle::PANEL, WIN_R * s, x, y, w_px, h_px)?;
    let view = ForceQuitView {
        glass,
        open_spring: Spring::bouncy(0.0),
        entries: Vec::new(),
        selected: 0,
        hover: None,
        loader: None,
        requested_icons: HashSet::new(),
        pending_raw: HashMap::new(),
        bitmaps: HashMap::new(),
    };

    Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )
}

impl ForceQuitView {
    fn ensure_loader(&mut self, cx: &Ctx) {
        if self.loader.is_none() {
            self.loader = Some(Loader::new(cx.hwnd(), WM_FQ_ICON));
        }
    }

    fn refresh(&mut self, cx: &Ctx) {
        self.ensure_loader(cx);
        let groups = apps::enumerate_apps();
        self.entries = groups
            .into_iter()
            .map(|g| {
                let hung = g.windows.iter().any(|w| unsafe { IsHungAppWindow(w.hwnd).as_bool() });
                RunningEntry { group: g, not_responding: hung }
            })
            .collect();
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));

        let px = ((28.0 * cx.scale()).ceil() as u32).clamp(32, 96);
        if let Some(loader) = &self.loader {
            for e in &self.entries {
                if self.requested_icons.insert(e.group.key.clone()) {
                    loader.request(&e.group.key, e.group.icon_source.clone(), px, false);
                }
            }
        }
    }

    fn close_dot_rect(&self) -> Rect {
        Rect::new(14.0, 14.0, 16.0, 16.0)
    }

    fn list_rect(&self) -> Rect {
        Rect::new(PAD, 92.0, WIN_W - PAD * 2.0, ROW_H * MAX_VISIBLE as f32 + 12.0)
    }

    fn row_rect(&self, idx: usize) -> Rect {
        let lr = self.list_rect();
        Rect::new(lr.x + 6.0, lr.y + 6.0 + idx as f32 * ROW_H, lr.w - 12.0, ROW_H - 2.0)
    }

    fn activity_btn_rect(&self) -> Rect {
        Rect::new(PAD, WIN_H - 48.0, 146.0, 30.0)
    }

    fn force_quit_btn_rect(&self) -> Rect {
        Rect::new(WIN_W - PAD - 116.0, WIN_H - 48.0, 116.0, 30.0)
    }

    fn open(&mut self, cx: &mut Ctx) {
        self.refresh(cx);
        self.hover = None;
        let mon = monitor::primary();
        let s = mon.scale;
        let w_px = (WIN_W * s).round() as i32;
        let h_px = (WIN_H * s).round() as i32;
        let x = mon.rect.left + (mon.width() - w_px) / 2;
        let y = mon.rect.top + (mon.height() - h_px) / 2;

        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
        self.glass.set_opacity(1.0);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        if self.close_dot_rect().contains(x, y) {
            return Some(Hit::CloseDot);
        }
        if self.force_quit_btn_rect().contains(x, y) && !self.entries.is_empty() {
            return Some(Hit::ForceQuitBtn);
        }
        if self.activity_btn_rect().contains(x, y) {
            return Some(Hit::ActivityMonitor);
        }
        for i in 0..self.entries.len().min(MAX_VISIBLE) {
            if self.row_rect(i).contains(x, y) {
                return Some(Hit::Row(i));
            }
        }
        None
    }

    fn execute_force_quit(&mut self, cx: &mut Ctx) {
        let Some(entry) = self.entries.get(self.selected) else { return };
        let is_explorer = entry
            .group
            .exe_path
            .as_deref()
            .map(|p| p.to_ascii_lowercase().ends_with("\\explorer.exe"))
            .unwrap_or(false)
            || entry.group.display_name.eq_ignore_ascii_case("File Explorer");

        if is_explorer {
            // Never kill the desktop shell process; cleanly close its open File Explorer windows!
            for w in &entry.group.windows {
                apps::close_window(w.hwnd);
            }
        } else {
            let mut pids: HashSet<u32> = HashSet::new();
            for w in &entry.group.windows {
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(w.hwnd, Some(&mut pid));
                }
                if pid != 0 {
                    pids.insert(pid);
                }
                apps::close_window(w.hwnd);
            }
            let pid_vec: Vec<u32> = pids.into_iter().collect();
            let _ = std::thread::spawn(move || unsafe {
                for pid in pid_vec {
                    if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                        let _ = TerminateProcess(h, 1);
                        let _ = CloseHandle(h);
                    }
                }
            });
        }

        if self.selected < self.entries.len() {
            self.entries.remove(self.selected);
            self.selected = self.selected.min(self.entries.len().saturating_sub(1));
        }
        cx.invalidate();
    }
}

impl View for ForceQuitView {
    fn paint(&mut self, p: &mut Painter) {
        if !self.pending_raw.is_empty() {
            if self.bitmaps.len() > 32 {
                let keep: HashSet<String> = self.entries.iter().map(|e| e.group.key.clone()).collect();
                self.bitmaps.retain(|k, _| keep.contains(k));
                self.requested_icons.retain(|k| keep.contains(k));
            }
            let drained: Vec<(String, Option<Icon>)> = self.pending_raw.drain().collect();
            for (k, ic) in drained {
                let bmp = ic.and_then(|i| gfx::bitmap_from_bgra(p.ctx, i.width, i.height, &i.pixels).ok());
                self.bitmaps.insert(k, bmp);
            }
        }

        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -10.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), WIN_R, t, 0.36);

        // macOS top-left traffic lights (Red Close active)
        let cy = 22.0 + dy;
        let close_hov = self.hover == Some(Hit::CloseDot);
        p.fill_circle(22.0, cy, 6.0, Color::hex(0xFF5F57).alpha(t));
        p.stroke_circle(22.0, cy, 5.7, 0.75, Color::hex(0xE0443E).alpha(0.85 * t));
        if close_hov {
            p.line(19.4, cy - 2.6, 24.6, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
            p.line(24.6, cy - 2.6, 19.4, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
        }
        p.fill_circle(42.0, cy, 6.0, Color::WHITE.alpha(0.16 * t));
        p.fill_circle(62.0, cy, 6.0, Color::WHITE.alpha(0.16 * t));

        // Centered macOS header & instructions
        p.text_shadow(
            "Force Quit Applications",
            Rect::new(16.0, 16.0 + dy, w - 32.0, 22.0),
            Font::display_semibold(14.5),
            Color::WHITE.alpha(t),
            Align::Center,
        );
        p.text(
            "Select an app and click Force Quit to close it immediately.",
            Rect::new(PAD, 48.0 + dy, w - PAD * 2.0, 32.0),
            Font::ui(11.5),
            theme::SUBTEXT0.alpha(t),
            Align::Center,
        );

        // Glass application list card
        let lr = shift(self.list_rect());
        p.draw_glass_card(lr, 16.0, t, None);

        if self.entries.is_empty() {
            p.text(
                "No open applications",
                lr,
                Font::display_medium(13.0),
                theme::SUBTEXT0.alpha(t),
                Align::Center,
            );
        } else {
            for (i, entry) in self.entries.iter().take(MAX_VISIBLE).enumerate() {
                let rr = shift(self.row_rect(i));
                let is_sel = i == self.selected;
                let is_hov = self.hover == Some(Hit::Row(i));

                if is_sel {
                    p.fill_rrect(rr, 9.0, theme::APPLE_BLUE.alpha(0.86 * t));
                    p.stroke_rrect(rr, 9.0, 0.75, Color::WHITE.alpha(0.24 * t));
                } else if is_hov {
                    p.fill_rrect(rr, 9.0, Color::WHITE.alpha(0.11 * t));
                }

                let ir = Rect::new(rr.x + 8.0, rr.y + (rr.h - 22.0) * 0.5, 22.0, 22.0);
                if let Some(Some(bmp)) = self.bitmaps.get(&entry.group.key) {
                    p.image(bmp, ir, t);
                } else {
                    p.fill_rrect(ir, 5.5, Color::WHITE.alpha(0.18 * t));
                    let ch = entry.group.display_name.chars().next().unwrap_or('A').to_ascii_uppercase().to_string();
                    p.text(&ch, ir, Font::display_semibold(11.0), Color::WHITE.alpha(t), Align::Center);
                }

                let tx = ir.right() + 9.0;
                let badge_w = if entry.not_responding { 106.0 } else { 0.0 };
                let nr = Rect::new(tx, rr.y, (rr.right() - tx - badge_w - 8.0).max(40.0), rr.h);
                p.push_clip(nr);
                p.text(
                    &entry.group.display_name,
                    nr,
                    Font::display_medium(12.5),
                    Color::WHITE.alpha(0.96 * t),
                    Align::Left,
                );
                p.pop_clip();

                if entry.not_responding {
                    let br = Rect::new(rr.right() - 104.0, rr.y, 96.0, rr.h);
                    let c = if is_sel { Color::WHITE } else { theme::APPLE_RED };
                    p.text("(not responding)", br, Font::display_semibold(10.5), c.alpha(0.95 * t), Align::Right);
                }
            }
        }

        // Bottom action buttons
        let act = shift(self.activity_btn_rect());
        let act_hov = self.hover == Some(Hit::ActivityMonitor);
        p.fill_rrect(act, 10.0, Color::WHITE.alpha((if act_hov { 0.22 } else { 0.13 }) * t));
        p.stroke_rrect(act, 10.0, 0.8, Color::WHITE.alpha((if act_hov { 0.38 } else { 0.22 }) * t));
        p.text("Activity Monitor…", act, Font::display_medium(12.0), Color::WHITE.alpha(0.94 * t), Align::Center);

        let fq = shift(self.force_quit_btn_rect());
        let can_quit = !self.entries.is_empty();
        let fq_hov = self.hover == Some(Hit::ForceQuitBtn);
        let fq_bg = if !can_quit {
            Color::WHITE.alpha(0.10 * t)
        } else if fq_hov {
            theme::APPLE_RED.alpha(0.98 * t)
        } else {
            theme::APPLE_RED.alpha(0.84 * t)
        };
        p.fill_rrect(fq, 10.0, fq_bg);
        p.stroke_rrect(fq, 10.0, 0.85, Color::WHITE.alpha((if can_quit { 0.30 } else { 0.14 }) * t));
        p.text(
            "Force Quit",
            fq,
            Font::display_semibold(12.5),
            Color::WHITE.alpha((if can_quit { 1.0 } else { 0.45 }) * t),
            Align::Center,
        );
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleForceQuit) => {
                if cx.is_visible() {
                    self.close(cx);
                } else {
                    self.open(cx);
                }
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(POPUP_NAME) && cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::App(AppEvent::GraphicsReset) => {
                self.bitmaps.clear();
                self.requested_icons.clear();
                if cx.is_visible() {
                    self.refresh(cx);
                    cx.invalidate();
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
            Event::MouseUp { x, y, button: Button::Left } => match self.hit_test(*x, *y) {
                Some(Hit::CloseDot) => self.close(cx),
                Some(Hit::Row(i)) => {
                    self.selected = i;
                    cx.invalidate();
                }
                Some(Hit::ActivityMonitor) => {
                    self.close(cx);
                    power::open("taskmgr.exe");
                }
                Some(Hit::ForceQuitBtn) => self.execute_force_quit(cx),
                None => {}
            },
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } => {
                if *msg == WM_FQ_ICON {
                    if let Some(loader) = &self.loader {
                        let items = loader.drain();
                        if !items.is_empty() {
                            for loaded in items {
                                self.pending_raw.insert(loaded.key, loaded.icon);
                            }
                            cx.invalidate();
                        }
                    }
                } else if *msg == WM_KEYDOWN {
                    let vk = *wparam as u16;
                    if vk == VK_ESCAPE.0 {
                        self.close(cx);
                    } else if vk == VK_DOWN.0 && !self.entries.is_empty() {
                        let n = self.entries.len().min(MAX_VISIBLE);
                        self.selected = (self.selected + 1) % n;
                        cx.invalidate();
                    } else if vk == VK_UP.0 && !self.entries.is_empty() {
                        let n = self.entries.len().min(MAX_VISIBLE);
                        self.selected = (self.selected + n - 1) % n;
                        cx.invalidate();
                    } else if vk == VK_RETURN.0 && !self.entries.is_empty() {
                        self.execute_force_quit(cx);
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
