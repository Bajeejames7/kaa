//! Authentic macOS Tahoe 26 Crystal Liquid Glass "Force Quit Applications" dialog.
//!
//! Triggered from Apple menu -> Force Quit… (`AppEvent::ToggleForceQuit`).
//! Lists running apps with real icons, live `(not responding)` detection via
//! `IsHungAppWindow`, keyboard + mouse selection, and safe instant Force Quit.

use std::collections::{HashMap, HashSet};

use windows::core::{w, Result, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClassNameW, GetWindowThreadProcessId, IsHungAppWindow, WM_APP, WM_KEYDOWN,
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

use super::settings::{clamp_to_work, WinDrag};

pub const POPUP_NAME: &str = "force_quit";
const WM_FQ_ICON: u32 = WM_APP + 0x270;

const WIN_W: f32 = 360.0;
const WIN_H: f32 = 408.0;
const WIN_R: f32 = 26.0;
const PAD: f32 = 16.0;
const ROW_H: f32 = 36.0;
const MAX_VISIBLE: usize = 6;
/// Live refresh of the list (and "not responding" badges) while open.
const TIMER_REFRESH: usize = 1;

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
    /// Index of the first visible row.
    scroll: usize,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    win_drag: Option<WinDrag>,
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

    // A normal (non-topmost) window like Finder and System Settings: it stays
    // open when you click elsewhere and only closes from the red dot or Escape.
    let glass = Glass::create_liquid_window(GlassStyle::PANEL, WIN_R * s, x, y, w_px, h_px)?;
    let view = ForceQuitView {
        glass,
        open_spring: Spring::bouncy(0.0),
        entries: Vec::new(),
        selected: 0,
        scroll: 0,
        hover: None,
        pressed: None,
        win_drag: None,
        loader: None,
        requested_icons: HashSet::new(),
        pending_raw: HashMap::new(),
        bitmaps: HashMap::new(),
    };

    Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: false, activatable: true, owner: Some(glass.hwnd) },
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
        let sel_key = self.entries.get(self.selected).map(|e| e.group.key.clone());
        let groups = apps::enumerate_apps();
        self.entries = groups
            .into_iter()
            .map(|g| {
                let hung = g.windows.iter().any(|w| unsafe { IsHungAppWindow(w.hwnd).as_bool() });
                RunningEntry { group: g, not_responding: hung }
            })
            .collect();
        if let Some(k) = sel_key {
            if let Some(i) = self.entries.iter().position(|e| e.group.key == k) {
                self.selected = i;
            }
        }
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
        self.ensure_selected_visible();

        let px = ((28.0 * cx.scale()).ceil() as u32).clamp(32, 96);
        if let Some(loader) = &self.loader {
            for e in &self.entries {
                if self.requested_icons.insert(e.group.key.clone()) {
                    loader.request(&e.group.key, e.group.icon_source.clone(), px, false);
                }
            }
        }
    }

    fn max_scroll(&self) -> usize {
        self.entries.len().saturating_sub(MAX_VISIBLE)
    }

    fn ensure_selected_visible(&mut self) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + MAX_VISIBLE {
            self.scroll = self.selected + 1 - MAX_VISIBLE;
        }
        self.scroll = self.scroll.min(self.max_scroll());
    }

    fn select(&mut self, idx: usize, cx: &mut Ctx) {
        if self.entries.is_empty() {
            return;
        }
        self.selected = idx.min(self.entries.len() - 1);
        self.ensure_selected_visible();
        cx.invalidate();
    }

    fn raise(&mut self, cx: &mut Ctx) {
        self.refresh(cx);
        self.glass.raise();
        cx.focus();
        cx.invalidate();
    }

    /// Keep the window on screen and at the current DPI after display changes.
    fn reclamp(&mut self, cx: &mut Ctx) {
        let (ox, oy) = cx.screen_origin();
        let mon = monitor::at(ox, oy);
        let w_px = (WIN_W * mon.scale).round() as i32;
        let h_px = (WIN_H * mon.scale).round() as i32;
        let (x, y) = clamp_to_work(ox, oy, w_px, h_px);
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
        cx.invalidate();
    }

    fn close_dot_rect(&self) -> Rect {
        Rect::new(14.0, 14.0, 16.0, 16.0)
    }

    fn list_rect(&self) -> Rect {
        Rect::new(PAD, 92.0, WIN_W - PAD * 2.0, ROW_H * MAX_VISIBLE as f32 + 12.0)
    }

    /// `slot` is the visible row position (0..MAX_VISIBLE), not the entry index.
    fn row_rect(&self, slot: usize) -> Rect {
        let lr = self.list_rect();
        Rect::new(lr.x + 6.0, lr.y + 6.0 + slot as f32 * ROW_H, lr.w - 12.0, ROW_H - 2.0)
    }

    fn activity_btn_rect(&self) -> Rect {
        Rect::new(PAD, WIN_H - 48.0, 146.0, 30.0)
    }

    fn force_quit_btn_rect(&self) -> Rect {
        Rect::new(WIN_W - PAD - 116.0, WIN_H - 48.0, 116.0, 30.0)
    }

    fn open(&mut self, cx: &mut Ctx) {
        self.selected = 0;
        self.scroll = 0;
        self.refresh(cx);
        self.hover = None;
        self.pressed = None;
        let mon = monitor::primary();
        let s = mon.scale;
        let w_px = (WIN_W * s).round() as i32;
        let h_px = (WIN_H * s).round() as i32;
        let x = mon.rect.left + (mon.width() - w_px) / 2;
        let y = mon.rect.top + (mon.height() - h_px) / 2;
        let (x, y) = clamp_to_work(x, y, w_px, h_px);

        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
        self.glass.set_opacity(1.0);
        self.glass.show();
        self.glass.raise();
        cx.show(true);
        cx.focus();
        cx.set_timer(TIMER_REFRESH, 2000);
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.pressed = None;
        if self.win_drag.take().is_some() {
            WinDrag::end();
        }
        cx.kill_timer(TIMER_REFRESH);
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
        let visible = self.entries.len().saturating_sub(self.scroll).min(MAX_VISIBLE);
        for slot in 0..visible {
            if self.row_rect(slot).contains(x, y) {
                return Some(Hit::Row(self.scroll + slot));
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
                // Resolve the PID before closing: UWP frames lose their CoreWindow child.
                if let Some(pid) = target_pid(w.hwnd) {
                    pids.insert(pid);
                }
                apps::close_window(w.hwnd);
            }
            let pid_vec: Vec<u32> = pids.into_iter().collect();
            let _ = std::thread::Builder::new().name("kaa-force-quit".into()).spawn(move || unsafe {
                for pid in pid_vec {
                    if is_protected_pid(pid) {
                        continue;
                    }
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
            self.ensure_selected_visible();
        }
        cx.invalidate();
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

/// The process that really owns a top-level window. For UWP apps hosted in an
/// `ApplicationFrameWindow` this is the PID of the `CoreWindow` child, never
/// ApplicationFrameHost.exe (which hosts every UWP window at once).
fn target_pid(hwnd: HWND) -> Option<u32> {
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    let class = String::from_utf16_lossy(&class[..n.min(class.len())]);
    let frame_pid = window_pid(hwnd);
    if class == "ApplicationFrameWindow" {
        let mut child = unsafe { FindWindowExW(hwnd, None, w!("Windows.UI.Core.CoreWindow"), None) }.unwrap_or_default();
        while !child.is_invalid() {
            let pid = window_pid(child);
            if pid != 0 && pid != frame_pid {
                return Some(pid);
            }
            child = unsafe { FindWindowExW(hwnd, child, w!("Windows.UI.Core.CoreWindow"), None) }.unwrap_or_default();
        }
        return None;
    }
    (frame_pid != 0).then_some(frame_pid)
}

/// Processes Force Quit must never terminate.
fn is_protected_pid(pid: u32) -> bool {
    if pid == 0 || pid == 4 || pid == unsafe { GetCurrentProcessId() } {
        return true;
    }
    let Some(path) = process_image(pid) else { return false };
    let name = path.rsplit('\\').next().unwrap_or(&path).to_ascii_lowercase();
    matches!(
        name.as_str(),
        "applicationframehost.exe" | "explorer.exe" | "dwm.exe" | "csrss.exe" | "winlogon.exe" | "sihost.exe" | "kaa.exe"
    )
}

fn process_image(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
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
        p.fill_circle(42.0, cy, 6.0, theme::pill_idle().mul_alpha(t));
        p.fill_circle(62.0, cy, 6.0, theme::pill_idle().mul_alpha(t));

        let ink = theme::text();
        let accent = theme::accent();
        let accent_ink = theme::accent_ink();

        // Centered macOS header & instructions
        p.text(
            "Force Quit Applications",
            Rect::new(16.0, 16.0 + dy, w - 32.0, 22.0),
            Font::display_semibold(14.5),
            ink.mul_alpha(t),
            Align::Center,
        );
        p.text(
            "Select an app and click Force Quit to close it immediately.",
            Rect::new(PAD, 48.0 + dy, w - PAD * 2.0, 32.0),
            Font::ui(11.5),
            theme::subtext_dim().mul_alpha(t),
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
                theme::subtext_dim().mul_alpha(t),
                Align::Center,
            );
        } else {
            for (slot, entry) in self.entries.iter().skip(self.scroll).take(MAX_VISIBLE).enumerate() {
                let i = self.scroll + slot;
                let rr = shift(self.row_rect(slot));
                let is_sel = i == self.selected;
                let is_hov = self.hover == Some(Hit::Row(i)) || self.pressed == Some(Hit::Row(i));

                if is_sel {
                    p.fill_rrect(rr, 9.0, accent.alpha(0.86 * t));
                    p.stroke_rrect(rr, 9.0, 0.75, Color::WHITE.alpha(0.24 * t));
                } else if is_hov {
                    p.fill_rrect(rr, 9.0, theme::hover_fill().mul_alpha(t));
                }
                let row_ink = if is_sel { accent_ink } else { ink };

                let ir = Rect::new(rr.x + 8.0, rr.y + (rr.h - 22.0) * 0.5, 22.0, 22.0);
                if let Some(Some(bmp)) = self.bitmaps.get(&entry.group.key) {
                    p.image(bmp, ir, t);
                } else {
                    p.fill_rrect(ir, 5.5, theme::pill_idle().mul_alpha(t));
                    let ch = entry.group.display_name.chars().next().unwrap_or('A').to_ascii_uppercase().to_string();
                    p.text(&ch, ir, Font::display_semibold(11.0), row_ink.mul_alpha(t), Align::Center);
                }

                let tx = ir.right() + 9.0;
                let badge_w = if entry.not_responding { 106.0 } else { 0.0 };
                let nr = Rect::new(tx, rr.y, (rr.right() - tx - badge_w - 8.0).max(40.0), rr.h);
                p.push_clip(nr);
                p.text(
                    &entry.group.display_name,
                    nr,
                    Font::display_medium(12.5),
                    row_ink.mul_alpha(0.96 * t),
                    Align::Left,
                );
                p.pop_clip();

                if entry.not_responding {
                    let br = Rect::new(rr.right() - 104.0, rr.y, 96.0, rr.h);
                    let c = if is_sel { accent_ink } else { theme::APPLE_RED };
                    p.text("(not responding)", br, Font::display_semibold(10.5), c.alpha(0.95 * t), Align::Right);
                }
            }

            // Scroll indicator when there are more apps than rows.
            let max = self.max_scroll();
            if max > 0 {
                let track_h = lr.h - 16.0;
                let th = (track_h * MAX_VISIBLE as f32 / self.entries.len() as f32).max(18.0);
                let ty = lr.y + 8.0 + (track_h - th) * (self.scroll as f32 / max as f32);
                p.fill_rrect(Rect::new(lr.right() - 5.0, ty, 3.0, th), 1.5, theme::muted().mul_alpha(t));
            }
        }

        // Bottom action buttons
        let act = shift(self.activity_btn_rect());
        let act_hov = self.hover == Some(Hit::ActivityMonitor) || self.pressed == Some(Hit::ActivityMonitor);
        p.fill_rrect(act, 10.0, if act_hov { theme::hover_fill().mul_alpha(t) } else { theme::pill_idle().mul_alpha(t) });
        p.stroke_rrect(act, 10.0, 0.8, theme::divider().mul_alpha(t));
        p.text("Activity Monitor…", act, Font::display_medium(12.0), ink.mul_alpha(0.94 * t), Align::Center);

        let fq = shift(self.force_quit_btn_rect());
        let can_quit = !self.entries.is_empty();
        let fq_hov = self.hover == Some(Hit::ForceQuitBtn) || self.pressed == Some(Hit::ForceQuitBtn);
        let fq_bg = if !can_quit {
            theme::pill_idle().mul_alpha(t)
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
            if can_quit { Color::WHITE.alpha(t) } else { theme::muted().mul_alpha(t) },
            Align::Center,
        );
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleForceQuit) => {
                if cx.is_visible() {
                    self.raise(cx);
                } else {
                    self.open(cx);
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
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.reclamp(cx);
                }
            }
            // Persistent window: ClosePopups and focus loss never close it.
            Event::Deactivated => {
                if self.win_drag.take().is_some() {
                    WinDrag::end();
                }
                if self.pressed.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::Timer(id) if *id == TIMER_REFRESH => {
                if cx.is_visible() && self.win_drag.is_none() {
                    self.refresh(cx);
                    cx.invalidate();
                } else if !cx.is_visible() {
                    cx.kill_timer(TIMER_REFRESH);
                }
            }
            Event::Wheel { delta, .. } => {
                let max = self.max_scroll();
                if max > 0 {
                    let next = if *delta > 0.0 { self.scroll.saturating_sub(1) } else { (self.scroll + 1).min(max) };
                    if next != self.scroll {
                        self.scroll = next;
                        cx.invalidate();
                    }
                }
            }
            Event::MouseMove { x, y } => {
                if let Some(d) = self.win_drag {
                    d.update(cx, &self.glass);
                    return;
                }
                let h = self.hit_test(*x, *y);
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.win_drag.is_none() && self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => match self.hit_test(*x, *y) {
                Some(Hit::Row(i)) => {
                    self.pressed = Some(Hit::Row(i));
                    self.select(i, cx);
                }
                Some(h) => {
                    self.pressed = Some(h);
                    cx.invalidate();
                }
                None if *y < 44.0 => {
                    self.win_drag = WinDrag::begin(cx);
                }
                None => {}
            },
            Event::MouseUp { x, y, button: Button::Left } => {
                if self.win_drag.take().is_some() {
                    WinDrag::end();
                    return;
                }
                let pressed = self.pressed.take();
                let hit = self.hit_test(*x, *y);
                if pressed.is_some() {
                    cx.invalidate();
                }
                if hit.is_none() || hit != pressed {
                    return;
                }
                match hit {
                    Some(Hit::CloseDot) => self.close(cx),
                    Some(Hit::Row(i)) => self.select(i, cx),
                    Some(Hit::ActivityMonitor) => power::open("taskmgr.exe"),
                    Some(Hit::ForceQuitBtn) => self.execute_force_quit(cx),
                    None => {}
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
                    let n = self.entries.len();
                    if vk == VK_ESCAPE.0 {
                        self.close(cx);
                    } else if n == 0 {
                    } else if vk == VK_DOWN.0 {
                        self.select((self.selected + 1) % n, cx);
                    } else if vk == VK_UP.0 {
                        self.select((self.selected + n - 1) % n, cx);
                    } else if vk == VK_HOME.0 {
                        self.select(0, cx);
                    } else if vk == VK_END.0 {
                        self.select(n - 1, cx);
                    } else if vk == VK_RETURN.0 {
                        self.execute_force_quit(cx);
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
