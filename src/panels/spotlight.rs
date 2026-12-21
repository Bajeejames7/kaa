//! macOS Tahoe 26 Liquid Glass Spotlight Search.
//!
//! - Triggered via top bar Search icon or global `Alt+Space` hotkey
//! - True 18 DIP GPU Liquid Glass floating command palette centred in upper-middle screen
//! - Zero-lag background index of installed apps (Start Menu `.lnk` + `shell:AppsFolder`
//!   UWP/MSIX apps), system commands, and user files/folders, plus a live math calculator
//!   and instant web search fallback.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_NOREPEAT, VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, ShellExecuteW,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP, WM_CHAR, WM_HOTKEY, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, LaunchTarget};
use crate::sys::icons::{Icon, IconSource, Loader};
use crate::sys::power;
use crate::theme;

pub const POPUP_NAME: &str = "spotlight";

const PANEL_W: f32 = 620.0;
const INPUT_H: f32 = 56.0;
const ROW_H: f32 = 44.0;
const MAX_RESULTS: usize = 7;
const SPOT_RADIUS: f32 = 22.0;
const QUICK_GRID_H: f32 = 204.0;
const HOTKEY_ID: i32 = 0x5350;

const WM_SPOT_INDEX_READY: u32 = WM_APP + 0x410;
const WM_SPOT_ICON: u32 = WM_APP + 0x411;
const TIMER_CARET: usize = 41;

#[derive(Clone)]
enum EntryKind {
    App { launch: LaunchTarget, icon: IconSource },
    System { glyph: char, cmd: SysCmd },
    File { path: String, is_dir: bool },
    Calc { result: String },
    Web { query: String },
}

#[derive(Clone, Copy)]
enum SysCmd {
    Settings(&'static str),
    TaskManager,
    Sleep,
    Lock,
    Restart,
    ShutDown,
    EmptyBin,
    QuitKaa,
}

#[derive(Clone)]
struct IndexEntry {
    key: String,
    name: String,
    name_lower: String,
    subtitle: String,
    category: &'static str,
    kind: EntryKind,
}

struct MatchItem {
    entry: IndexEntry,
    score: i32,
}

struct SpotlightView {
    glass: Glass,
    open_spring: Spring,
    query: String,
    caret_on: bool,
    selected: usize,
    hover: Option<usize>,

    index: Arc<Mutex<Vec<IndexEntry>>>,
    quick_apps: Vec<IndexEntry>,
    results: Vec<MatchItem>,
    hover_quick: Option<usize>,

    loader: Option<Loader>,
    requested_icons: HashSet<String>,
    pending_raw: HashMap<String, Option<Icon>>,
    bitmaps: HashMap<String, Option<ID2D1Bitmap1>>,

    last_bounds_px: (i32, i32, i32, i32),
}

pub fn create() -> windows::core::Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (INPUT_H * s).round() as i32;
    let rad_px = SPOT_RADIUS * s;

    let glass = Glass::create_liquid(GlassStyle::PANEL, rad_px, 0, 0, w_px, h_px)?;
    let index = Arc::new(Mutex::new(builtin_system_entries()));

    let view = SpotlightView {
        glass,
        open_spring: Spring::bouncy(0.0),
        query: String::new(),
        caret_on: true,
        selected: 0,
        hover: None,
        index: index.clone(),
        quick_apps: build_quick_apps(),
        results: Vec::new(),
        hover_quick: None,
        loader: None,
        requested_icons: HashSet::new(),
        pending_raw: HashMap::new(),
        bitmaps: HashMap::new(),
        last_bounds_px: (0, 0, 0, 0),
    };

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
        0,
        0,
        w_px,
        h_px,
    )?;

    // Register global Alt+Space hotkey (macOS Cmd+Space equivalent on Windows).
    unsafe {
        let _ = RegisterHotKey(surface.hwnd, HOTKEY_ID, MOD_ALT | MOD_NOREPEAT, VK_SPACE.0 as u32);
    }

    // Build app + file index once on a low-priority background thread (zero UI lag!).
    let target = surface.hwnd.0 as isize;
    std::thread::Builder::new()
        .name("kaa-spotlight-index".into())
        .spawn(move || {
            let items = build_full_index();
            if let Ok(mut guard) = index.lock() {
                *guard = items;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_SPOT_INDEX_READY, WPARAM(0), LPARAM(0));
            }
        })
        .ok();

    Ok(surface)
}

impl Drop for SpotlightView {
    fn drop(&mut self) {
        // Unregister hotkey cleanly on exit if needed.
        unsafe {
            let _ = UnregisterHotKey(HWND::default(), HOTKEY_ID);
        }
    }
}

impl SpotlightView {
    fn ensure_loader(&mut self, cx: &Ctx) {
        if self.loader.is_none() {
            self.loader = Some(Loader::new(cx.hwnd(), WM_SPOT_ICON));
        }
    }

    fn panel_height(&self) -> f32 {
        if self.query.trim().is_empty() {
            if self.quick_apps.is_empty() { INPUT_H } else { INPUT_H + QUICK_GRID_H }
        } else if self.results.is_empty() {
            INPUT_H
        } else {
            INPUT_H + 8.0 + (self.results.len() as f32 * ROW_H) + 10.0
        }
    }

    fn quick_tile_rect(&self, i: usize, w: f32) -> Rect {
        let cols = 4usize;
        let pad_x = 18.0;
        let gap = 10.0;
        let tile_w = (w - pad_x * 2.0 - gap * (cols as f32 - 1.0)) / cols as f32;
        let tile_h = 80.0;
        let col = i % cols;
        let row = i / cols;
        Rect::new(
            pad_x + col as f32 * (tile_w + gap),
            INPUT_H + 28.0 + row as f32 * (tile_h + 8.0),
            tile_w,
            tile_h,
        )
    }

    fn request_quick_icons(&mut self, scale: f32) {
        let Some(loader) = &self.loader else { return };
        let px = (44.0 * scale).ceil() as u32;
        for app in &self.quick_apps {
            if let EntryKind::App { icon, .. } = &app.kind {
                if self.requested_icons.insert(app.key.clone()) {
                    loader.request(&app.key, icon.clone(), px.clamp(48, 96), true);
                }
            }
        }
    }

    fn sync_bounds(&mut self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let s = mon.scale;
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (self.panel_height() * s).round() as i32;
        let x = mon.rect.left + (mon.width() - w_px) / 2;
        let y = mon.rect.top + ((mon.height() as f32) * 0.20).round() as i32;

        let b = (x, y, w_px, h_px);
        if b != self.last_bounds_px {
            self.last_bounds_px = b;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        }
    }

    fn open(&mut self, cx: &mut Ctx) {
        self.ensure_loader(cx);
        self.query.clear();
        self.selected = 0;
        self.hover = None;
        self.hover_quick = None;
        self.caret_on = true;
        self.request_quick_icons(cx.scale());
        self.recompute_results(cx.scale());
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.last_bounds_px = (0, 0, 0, 0);
        self.sync_bounds(cx);
        self.glass.set_opacity(1.0);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.set_timer(TIMER_CARET, 530);
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        cx.kill_timer(TIMER_CARET);
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn recompute_results(&mut self, scale: f32) {
        let q = self.query.trim();
        let mut out: Vec<MatchItem> = Vec::new();

        if q.is_empty() {
            self.results = out;
            self.selected = 0;
            return;
        }

        // 1. Live macOS Calculator match
        if let Some(val) = eval_math(q) {
            let formatted = format_number(val);
            out.push(MatchItem {
                score: 10_000,
                entry: IndexEntry {
                    key: format!("calc:{formatted}"),
                    name: formatted.clone(),
                    name_lower: String::new(),
                    subtitle: format!("= {q}  ·  Enter to copy"),
                    category: "Calculator",
                    kind: EntryKind::Calc { result: formatted },
                },
            });
        }

        // 2. Fuzzy / prefix match against indexed apps, system actions & user files
        let ql = q.to_ascii_lowercase();
        if let Ok(entries) = self.index.lock() {
            for e in entries.iter() {
                if let Some(mut score) = match_score(&e.name_lower, &ql) {
                    // Prefer Applications and System commands over loose files.
                    match e.kind {
                        EntryKind::App { .. } => score += 40,
                        EntryKind::System { .. } => score += 25,
                        EntryKind::File { is_dir: true, .. } => score += 5,
                        _ => {}
                    }
                    out.push(MatchItem { entry: e.clone(), score });
                }
            }
        }

        out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.entry.name.len().cmp(&b.entry.name.len())));
        out.truncate(MAX_RESULTS - 1);

        // 3. Always offer quick Web Search fallback at bottom
        out.push(MatchItem {
            score: 0,
            entry: IndexEntry {
                key: format!("web:{q}"),
                name: format!("Search Web for \"{q}\""),
                name_lower: String::new(),
                subtitle: "Open in default browser".into(),
                category: "Web",
                kind: EntryKind::Web { query: q.to_string() },
            },
        });

        // Request icons for visible app/file results
        if let Some(loader) = &self.loader {
            let px = (34.0 * scale).ceil() as u32;
            for m in &out {
                let src = match &m.entry.kind {
                    EntryKind::App { icon, .. } => Some(icon.clone()),
                    EntryKind::File { path, .. } => Some(IconSource::Parse(path.clone())),
                    _ => None,
                };
                if let Some(s) = src {
                    if self.requested_icons.insert(m.entry.key.clone()) {
                        loader.request(&m.entry.key, s, px.clamp(32, 64), false);
                    }
                }
            }
        }

        self.results = out;
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
    }

    fn execute_selected(&mut self, cx: &mut Ctx) {
        let Some(item) = self.results.get(self.selected).map(|m| m.entry.clone()) else {
            return;
        };
        self.close(cx);
        match item.kind {
            EntryKind::App { launch, .. } => apps::launch(&launch),
            EntryKind::File { path, .. } => {
                let p = HSTRING::from(path);
                unsafe {
                    let _ = ShellExecuteW(None, w!("open"), &p, None, None, SW_SHOWNORMAL);
                }
            }
            EntryKind::Calc { result } => copy_to_clipboard(&result),
            EntryKind::Web { query } => {
                let encoded = url_encode(&query);
                let url = format!("https://www.google.com/search?q={encoded}");
                power::open(&url);
            }
            EntryKind::System { cmd, .. } => match cmd {
                SysCmd::Settings(uri) => power::open(uri),
                SysCmd::TaskManager => power::open("taskmgr.exe"),
                SysCmd::Sleep => power::sleep(),
                SysCmd::Lock => power::lock(),
                SysCmd::Restart => power::restart(),
                SysCmd::ShutDown => power::shut_down(),
                SysCmd::EmptyBin => apps::empty_recycle_bin(cx.hwnd()),
                SysCmd::QuitKaa => cx.post(AppEvent::Quit),
            },
        }
    }

    fn row_rect(&self, i: usize, w: f32) -> Rect {
        Rect::new(10.0, INPUT_H + 8.0 + i as f32 * ROW_H, w - 20.0, ROW_H - 2.0)
    }

    fn hit_row(&self, w: f32, x: f32, y: f32) -> Option<usize> {
        for i in 0..self.results.len() {
            if self.row_rect(i, w).contains(x, y) {
                return Some(i);
            }
        }
        None
    }
}

impl View for SpotlightView {
    fn paint(&mut self, p: &mut Painter) {
        if !self.pending_raw.is_empty() {
            let drained: Vec<(String, Option<Icon>)> = self.pending_raw.drain().collect();
            for (key, icon_opt) in drained {
                let bmp = icon_opt.and_then(|ic| gfx::bitmap_from_bgra(p.ctx, ic.width, ic.height, &ic.pixels).ok());
                self.bitmaps.insert(key, bmp);
            }
        }

        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);

        // Main Crystal Liquid Glass Spotlight capsule
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), SPOT_RADIUS, t, 0.36);

        // Search icon on left
        p.draw_macos_search_icon(29.0, INPUT_H / 2.0, Color::WHITE.alpha(0.88 * t));

        // Search query or placeholder
        let input_r = Rect::new(54.0, 0.0, w - 134.0, INPUT_H);
        let font = Font::display_medium(21.0);
        if self.query.is_empty() {
            p.text("Spotlight Search", input_r, font, Color::WHITE.alpha(0.42 * t), Align::Left);
            if self.caret_on {
                p.fill_rrect(Rect::new(input_r.x, 15.0, 2.0, INPUT_H - 30.0), 1.0, theme::APPLE_BLUE.alpha(t));
            }
        } else {
            p.push_clip(input_r);
            p.text(&self.query, input_r, font, Color::WHITE.alpha(0.98 * t), Align::Left);
            if self.caret_on {
                let (tw, _) = gfx::measure(&self.query, font);
                let cx_caret = (input_r.x + tw + 1.0).min(input_r.right() - 3.0);
                p.fill_rrect(Rect::new(cx_caret, 15.0, 2.0, INPUT_H - 30.0), 1.0, theme::APPLE_BLUE.alpha(t));
            }
            p.pop_clip();
        }

        // Subtle shortcut badge on right
        let badge = Rect::new(w - 74.0, (INPUT_H - 22.0) / 2.0, 58.0, 22.0);
        p.fill_rrect(badge, 7.0, Color::WHITE.alpha(0.11 * t));
        p.stroke_rrect(badge, 7.0, 0.8, Color::WHITE.alpha(0.20 * t));
        p.text("Win / Alt", badge, Font::ui(10.0), Color::WHITE.alpha(0.65 * t), Align::Center);

        // macOS Tahoe 26 Quick Apps Launcher Grid when query is empty!
        if self.query.trim().is_empty() {
            if self.quick_apps.is_empty() {
                return;
            }
            p.line(16.0, INPUT_H + 1.0, w - 16.0, INPUT_H + 1.0, 0.8, Color::WHITE.alpha(0.16 * t));
            p.text(
                "Applications",
                Rect::new(20.0, INPUT_H + 7.0, 200.0, 16.0),
                Font::display_semibold(11.0),
                theme::OVERLAY1.alpha(t),
                Align::Left,
            );
            for (i, app) in self.quick_apps.iter().take(8).enumerate() {
                let tr = self.quick_tile_rect(i, w);
                let hov = self.hover_quick == Some(i);
                if hov {
                    p.draw_glass_card(tr, 14.0, t, None);
                }
                let ic_s = 44.0;
                let ic_r = Rect::new(tr.cx() - ic_s / 2.0, tr.y + 8.0, ic_s, ic_s);
                if let Some(Some(bmp)) = self.bitmaps.get(&app.key) {
                    p.image(bmp, ic_r, t);
                } else {
                    p.fill_rrect(ic_r, 10.0, Color::WHITE.alpha(0.14 * t));
                    p.icon('\u{E74C}', ic_r, 18.0, Color::WHITE.alpha(t));
                }
                let lbl_r = Rect::new(tr.x + 4.0, ic_r.bottom() + 4.0, tr.w - 8.0, 18.0);
                p.push_clip(lbl_r);
                p.text(&app.name, lbl_r, Font::display_medium(11.5), Color::WHITE.alpha(0.95 * t), Align::Center);
                p.pop_clip();
            }
            return;
        }

        if self.results.is_empty() {
            return;
        }

        // Crisp hairline divider between input and results
        p.line(14.0, INPUT_H + 1.0, w - 14.0, INPUT_H + 1.0, 0.8, Color::WHITE.alpha(0.14 * t));

        // Result rows
        for (i, item) in self.results.iter().enumerate() {
            let r = self.row_rect(i, w);
            let is_sel = i == self.selected;
            let is_hov = self.hover == Some(i);

            if is_sel {
                p.fill_rrect(r, 10.0, theme::APPLE_BLUE.alpha(0.86 * t));
                p.stroke_rrect(r, 10.0, 0.8, Color::WHITE.alpha(0.24 * t));
            } else if is_hov {
                p.fill_rrect(r, 10.0, Color::WHITE.alpha(0.10 * t));
            }

            // Left icon (30x30)
            let icon_r = Rect::new(r.x + 10.0, r.cy() - 15.0, 30.0, 30.0);
            if let Some(Some(bmp)) = self.bitmaps.get(&item.entry.key) {
                p.image(bmp, icon_r, t);
            } else {
                let (bg, glyph) = match &item.entry.kind {
                    EntryKind::Calc { .. } => (theme::APPLE_ORANGE, '\u{E8EF}'),
                    EntryKind::Web { .. } => (theme::APPLE_BLUE, '\u{E774}'),
                    EntryKind::System { glyph, .. } => (Color::hexa(0x3B445C, 1.0), *glyph),
                    EntryKind::File { is_dir: true, .. } => (theme::APPLE_BLUE, '\u{E8B7}'),
                    EntryKind::File { is_dir: false, .. } => (Color::hexa(0x3B445C, 1.0), '\u{E8A5}'),
                    EntryKind::App { .. } => (Color::hexa(0x3B445C, 1.0), '\u{E74C}'),
                };
                p.fill_rrect(icon_r, 8.0, bg.alpha(0.85 * t));
                p.icon(glyph, icon_r, 15.0, Color::WHITE.alpha(t));
            }

            // Title & subtitle
            let tx = icon_r.right() + 12.0;
            let cat_w = 78.0;
            let tw = (r.right() - tx - cat_w - 10.0).max(0.0);
            let title_r = Rect::new(tx, r.y + 4.0, tw, 19.0);
            let sub_r = Rect::new(tx, r.y + 22.0, tw, 15.0);

            p.push_clip(title_r);
            p.text(&item.entry.name, title_r, Font::display_semibold(13.5), Color::WHITE.alpha(t), Align::Left);
            p.pop_clip();

            p.push_clip(sub_r);
            let sub_c = if is_sel { Color::WHITE.alpha(0.84 * t) } else { theme::SUBTEXT0.alpha(t) };
            p.text(&item.entry.subtitle, sub_r, Font::ui(11.0), sub_c, Align::Left);
            p.pop_clip();

            // Right category label
            let cat_r = Rect::new(r.right() - cat_w - 10.0, r.y, cat_w, r.h);
            let cat_c = if is_sel { Color::WHITE.alpha(0.82 * t) } else { theme::OVERLAY1.alpha(t) };
            p.text(item.entry.category, cat_r, Font::display_medium(11.0), cat_c, Align::Right);
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleSpotlight) => {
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
            Event::Deactivated => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::MouseMove { x, y } => {
                let (w, _) = cx.size();
                if self.query.trim().is_empty() {
                    let hq = (0..self.quick_apps.len().min(8)).find(|&i| self.quick_tile_rect(i, w).contains(*x, *y));
                    if hq != self.hover_quick {
                        self.hover_quick = hq;
                        cx.invalidate();
                    }
                    return;
                }
                let h = self.hit_row(w, *x, *y);
                if h != self.hover {
                    self.hover = h;
                    if let Some(idx) = h {
                        self.selected = idx;
                    }
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() || self.hover_quick.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (w, _) = cx.size();
                if self.query.trim().is_empty() {
                    if let Some(i) =
                        (0..self.quick_apps.len().min(8)).find(|&i| self.quick_tile_rect(i, w).contains(*x, *y))
                    {
                        if let EntryKind::App { launch, .. } = &self.quick_apps[i].kind {
                            let target = launch.clone();
                            self.close(cx);
                            apps::launch(&target);
                        }
                    }
                    return;
                }
                if let Some(idx) = self.hit_row(w, *x, *y) {
                    self.selected = idx;
                    self.execute_selected(cx);
                }
            }
            Event::Timer(TIMER_CARET) => {
                self.caret_on = !self.caret_on;
                cx.invalidate();
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } => {
                let m = *msg;
                if m == WM_HOTKEY && *wparam as i32 == HOTKEY_ID {
                    if cx.is_visible() {
                        self.close(cx);
                    } else {
                        self.open(cx);
                    }
                } else if m == WM_SPOT_INDEX_READY {
                    if cx.is_visible() && !self.query.is_empty() {
                        self.recompute_results(cx.scale());
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                } else if m == WM_SPOT_ICON {
                    if let Some(loader) = &self.loader {
                        let items = loader.drain();
                        if !items.is_empty() {
                            for loaded in items {
                                if let Some(name) = loaded.name {
                                    for app in &mut self.quick_apps {
                                        if app.key == loaded.key {
                                            app.name = name.clone();
                                            app.name_lower = name.to_ascii_lowercase();
                                        }
                                    }
                                }
                                self.pending_raw.insert(loaded.key, loaded.icon);
                            }
                            if cx.is_visible() {
                                cx.invalidate();
                            }
                        }
                    }
                } else if m == WM_KEYDOWN {
                    let vk = *wparam as u16;
                    if vk == VK_ESCAPE.0 {
                        self.close(cx);
                    } else if vk == VK_DOWN.0 && !self.results.is_empty() {
                        self.selected = (self.selected + 1) % self.results.len();
                        cx.invalidate();
                    } else if vk == VK_UP.0 && !self.results.is_empty() {
                        self.selected = (self.selected + self.results.len() - 1) % self.results.len();
                        cx.invalidate();
                    } else if vk == VK_RETURN.0 {
                        self.execute_selected(cx);
                    } else if vk == VK_BACK.0 && !self.query.is_empty() {
                        self.query.pop();
                        self.caret_on = true;
                        self.recompute_results(cx.scale());
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                } else if m == WM_CHAR {
                    if let Some(ch) = char::from_u32(*wparam as u32) {
                        if !ch.is_control() && self.query.chars().count() < 80 {
                            self.query.push(ch);
                            self.caret_on = true;
                            self.selected = 0;
                            self.recompute_results(cx.scale());
                            self.sync_bounds(cx);
                            cx.invalidate();
                        }
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- Index builder (background thread)

fn build_quick_apps() -> Vec<IndexEntry> {
    let cfg = crate::config::load();
    cfg.dock
        .pinned
        .iter()
        .take(8)
        .map(|raw| {
            let pin = apps::resolve_pinned(raw);
            IndexEntry {
                key: format!("qapp:{}", pin.key),
                name: pin.display_name.clone(),
                name_lower: pin.display_name.to_ascii_lowercase(),
                subtitle: "Application".into(),
                category: "Application",
                kind: EntryKind::App { launch: pin.launch, icon: pin.icon_source },
            }
        })
        .collect()
}

fn builtin_system_entries() -> Vec<IndexEntry> {
    let items: [(&str, &str, char, SysCmd); 12] = [
        ("System Settings", "Windows Settings", '\u{E713}', SysCmd::Settings("ms-settings:")),
        ("Wi-Fi Settings", "Network & Internet", '\u{E701}', SysCmd::Settings("ms-settings:network-wifi")),
        ("Bluetooth & Devices", "Pair and manage devices", '\u{E702}', SysCmd::Settings("ms-settings:bluetooth")),
        ("Display Settings", "Resolution, scale, night light", '\u{E7F4}', SysCmd::Settings("ms-settings:display")),
        ("Sound Settings", "Audio input & output", '\u{E767}', SysCmd::Settings("ms-settings:sound")),
        ("Battery & Power", "Power mode and sleep", '\u{E83F}', SysCmd::Settings("ms-settings:powersleep")),
        ("Task Manager", "Force quit & processes", '\u{E9D9}', SysCmd::TaskManager),
        ("Lock Screen", "Lock Windows now", '\u{E72E}', SysCmd::Lock),
        ("Sleep", "Put PC to sleep", '\u{E708}', SysCmd::Sleep),
        ("Restart PC", "Restart Windows", '\u{E777}', SysCmd::Restart),
        ("Shut Down PC", "Power off Windows", '\u{E7E8}', SysCmd::ShutDown),
        ("Quit kaa", "Exit kaa and restore Windows taskbar", '\u{E8BB}', SysCmd::QuitKaa),
    ];
    items
        .into_iter()
        .map(|(name, sub, glyph, cmd)| IndexEntry {
            key: format!("sys:{name}"),
            name: name.into(),
            name_lower: name.to_ascii_lowercase(),
            subtitle: sub.into(),
            category: "System",
            kind: EntryKind::System { glyph, cmd },
        })
        .collect()
}

fn build_full_index() -> Vec<IndexEntry> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut out = builtin_system_entries();
    let mut seen_names: HashSet<String> = HashSet::new();

    // 1. All installed apps from shell:AppsFolder (includes UWP/MSIX + registered desktop apps!)
    for (name, aumid) in enumerate_apps_folder() {
        let nl = name.to_ascii_lowercase();
        if seen_names.insert(nl.clone()) {
            out.push(IndexEntry {
                key: format!("app:{aumid}"),
                name,
                name_lower: nl,
                subtitle: "Application".into(),
                category: "Application",
                kind: EntryKind::App {
                    launch: LaunchTarget::AppsFolder(aumid.clone()),
                    icon: IconSource::Aumid { aumid, fallback: None },
                },
            });
        }
    }

    // 2. Start Menu .lnk shortcuts (catches portable / non-AppsFolder tools)
    let mut start_dirs = Vec::new();
    if let Some(ad) = std::env::var_os("APPDATA") {
        start_dirs.push(PathBuf::from(ad).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(pd) = std::env::var_os("ProgramData") {
        start_dirs.push(PathBuf::from(pd).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    for dir in start_dirs {
        collect_shortcuts(&dir, 0, &mut seen_names, &mut out);
    }

    // 3. Top-level user folders & files (Desktop, Downloads, Documents, Projects)
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let base = PathBuf::from(profile);
        for sub in ["Desktop", "Downloads", "Documents", "Projects"] {
            let folder = base.join(sub);
            if let Ok(rd) = std::fs::read_dir(&folder) {
                for entry in rd.flatten().take(80) {
                    let p = entry.path();
                    let Some(fname) = p.file_name().and_then(|s| s.to_str()) else { continue };
                    if fname.starts_with('.') || fname.eq_ignore_ascii_case("desktop.ini") {
                        continue;
                    }
                    let is_dir = p.is_dir();
                    let path_str = p.to_string_lossy().into_owned();
                    out.push(IndexEntry {
                        key: format!("file:{path_str}"),
                        name: fname.to_string(),
                        name_lower: fname.to_ascii_lowercase(),
                        subtitle: sub.to_string(),
                        category: if is_dir { "Folder" } else { "File" },
                        kind: EntryKind::File { path: path_str, is_dir },
                    });
                }
            }
        }
    }

    out
}

fn enumerate_apps_folder() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(folder): windows::core::Result<IShellItem> =
            SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)
        else {
            return out;
        };
        let Ok(enumerator): windows::core::Result<IEnumShellItems> =
            folder.BindToHandler(None, &BHID_EnumItems)
        else {
            return out;
        };
        let mut batch: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;
        while enumerator.Next(&mut batch, Some(&mut fetched)).is_ok() && fetched > 0 {
            if let Some(item) = batch[0].take() {
                let disp = shell_name(&item, SIGDN_NORMALDISPLAY);
                let parse = shell_name(&item, SIGDN_DESKTOPABSOLUTEPARSING);
                if let (Some(name), Some(id)) = (disp, parse) {
                    if !name.is_empty() && !id.is_empty() {
                        out.push((name, id));
                    }
                }
            }
        }
    }
    out
}

unsafe fn shell_name(item: &IShellItem, sigdn: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    let p: PWSTR = item.GetDisplayName(sigdn).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const _));
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn collect_shortcuts(dir: &Path, depth: usize, seen: &mut HashSet<String>, out: &mut Vec<IndexEntry>) {
    if depth > 3 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_shortcuts(&p, depth + 1, seen, out);
        } else if p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("lnk")).unwrap_or(false) {
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
            let nl = stem.to_ascii_lowercase();
            if nl.contains("uninstall") || nl.contains("readme") || nl.contains("help") {
                continue;
            }
            if seen.insert(nl.clone()) {
                let path_str = p.to_string_lossy().into_owned();
                out.push(IndexEntry {
                    key: format!("lnk:{path_str}"),
                    name: stem.to_string(),
                    name_lower: nl,
                    subtitle: "Application".into(),
                    category: "Application",
                    kind: EntryKind::App {
                        launch: LaunchTarget::Shell(path_str.clone()),
                        icon: IconSource::Parse(path_str),
                    },
                });
            }
        }
    }
}

fn match_score(haystack: &str, needle: &str) -> Option<i32> {
    if haystack == needle {
        return Some(500);
    }
    if haystack.starts_with(needle) {
        return Some(350 - (haystack.len() as i32 - needle.len() as i32).min(100));
    }
    if let Some(pos) = haystack.find(needle) {
        let word_bonus = if pos == 0 || !haystack.as_bytes()[pos - 1].is_ascii_alphanumeric() { 90 } else { 0 };
        return Some(200 + word_bonus - (pos as i32).min(80));
    }
    // Lightweight ordered subsequence fuzzy match
    let mut hi = haystack.chars();
    let mut matched = 0i32;
    for nc in needle.chars() {
        if hi.any(|hc| hc == nc) {
            matched += 1;
        } else {
            return None;
        }
    }
    if matched >= 2 { Some(80 + matched * 5) } else { None }
}

// ---------------------------------------------------------------- Live math calculator

fn eval_math(expr: &str) -> Option<f64> {
    let trimmed = expr.trim();
    if !trimmed.chars().any(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '×' | '÷')) {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '×' => '*',
            '÷' => '/',
            _ => c,
        })
        .collect();
    let bytes = clean.as_bytes();
    let mut pos = 0usize;
    let val = parse_expr(bytes, &mut pos)?;
    if pos == bytes.len() && val.is_finite() {
        Some(val)
    } else {
        None
    }
}

fn parse_expr(b: &[u8], pos: &mut usize) -> Option<f64> {
    let mut v = parse_term(b, pos)?;
    while *pos < b.len() {
        match b[*pos] {
            b'+' => {
                *pos += 1;
                v += parse_term(b, pos)?;
            }
            b'-' => {
                *pos += 1;
                v -= parse_term(b, pos)?;
            }
            _ => break,
        }
    }
    Some(v)
}

fn parse_term(b: &[u8], pos: &mut usize) -> Option<f64> {
    let mut v = parse_power(b, pos)?;
    while *pos < b.len() {
        match b[*pos] {
            b'*' => {
                *pos += 1;
                v *= parse_power(b, pos)?;
            }
            b'/' => {
                *pos += 1;
                let d = parse_power(b, pos)?;
                if d == 0.0 {
                    return None;
                }
                v /= d;
            }
            _ => break,
        }
    }
    Some(v)
}

fn parse_power(b: &[u8], pos: &mut usize) -> Option<f64> {
    let base = parse_unary(b, pos)?;
    if *pos < b.len() && b[*pos] == b'^' {
        *pos += 1;
        let exp = parse_power(b, pos)?;
        Some(base.powf(exp))
    } else {
        Some(base)
    }
}

fn parse_unary(b: &[u8], pos: &mut usize) -> Option<f64> {
    if *pos < b.len() && b[*pos] == b'-' {
        *pos += 1;
        return Some(-parse_unary(b, pos)?);
    }
    if *pos < b.len() && b[*pos] == b'+' {
        *pos += 1;
        return parse_unary(b, pos);
    }
    parse_primary(b, pos)
}

fn parse_primary(b: &[u8], pos: &mut usize) -> Option<f64> {
    if *pos < b.len() && b[*pos] == b'(' {
        *pos += 1;
        let v = parse_expr(b, pos)?;
        if *pos < b.len() && b[*pos] == b')' {
            *pos += 1;
            return Some(v);
        }
        return None;
    }
    let start = *pos;
    let mut has_dot = false;
    while *pos < b.len() {
        let c = b[*pos];
        if c.is_ascii_digit() {
            *pos += 1;
        } else if c == b'.' && !has_dot {
            has_dot = true;
            *pos += 1;
        } else {
            break;
        }
    }
    if *pos == start {
        return None;
    }
    std::str::from_utf8(&b[start..*pos]).ok()?.parse::<f64>().ok()
}

fn format_number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        let n = v.round() as i64;
        let s = n.abs().to_string();
        let mut out = String::new();
        for (i, ch) in s.chars().rev().enumerate() {
            if i > 0 && i % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        if n < 0 {
            out.push('-');
        }
        out.chars().rev().collect()
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    if let Ok(mut child) = Command::new("clip")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
