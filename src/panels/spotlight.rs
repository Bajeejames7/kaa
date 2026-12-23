//! macOS Tahoe 26 Crystal Liquid Glass Spotlight Search:
//! - Triggered via standalone `Win` key tap, `Alt+Space`, or top-bar Search icon
//! - Empty query: 4x2 macOS Tahoe Quick Apps Grid
//! - Active query: authentic macOS Two-Pane Split View!
//!   * Left pane: grouped category sections (`Top Hit`, `Applications`, `Folders`,
//!     `Files`, `System Settings`, `Web`) with crisp icons & Apple Blue selection pill
//!   * Right pane: macOS Quick Look Preview Card (large 72x72 icon / live calculator
//!     display, full name, kind, size/item count, location, and Enter / Ctrl+Enter hints)

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_NOREPEAT, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE,
    VK_RETURN, VK_SPACE, VK_UP,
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

const PANEL_W: f32 = 680.0;
const INPUT_H: f32 = 56.0;
const SPLIT_H: f32 = 342.0;
const LEFT_W: f32 = 344.0;
const SEC_H: f32 = 22.0;
const ROW_H: f32 = 34.0;
const MAX_RESULTS: usize = 8;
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
    KaaSettings(u8),
    OpenFinder,
    ToggleDarkLight,
    ToggleNightShift,
    AboutPc,
    ForceQuit,
    Help,
    TaskManager,
    Sleep,
    Lock,
    Restart,
    ShutDown,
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

enum LeftRow {
    Header(&'static str),
    Item(usize),
}

struct SpotlightView {
    glass: Glass,
    open_spring: Spring,
    query: String,
    caret_on: bool,
    selected: usize,
    hover: Option<usize>,

    index: Arc<Mutex<Vec<IndexEntry>>>,
    indexing: Arc<AtomicBool>,
    last_indexed: Instant,
    quick_apps: Vec<IndexEntry>,
    results: Vec<MatchItem>,
    left_rows: Vec<LeftRow>,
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
    let h_px = ((INPUT_H + QUICK_GRID_H) * s).round() as i32;
    let rad_px = SPOT_RADIUS * s;

    let glass = Glass::create_liquid(GlassStyle::PANEL, rad_px, 0, 0, w_px, h_px)?;
    let index = Arc::new(Mutex::new(builtin_system_entries()));
    let indexing = Arc::new(AtomicBool::new(true));

    let view = SpotlightView {
        glass,
        open_spring: Spring::bouncy(0.0),
        query: String::new(),
        caret_on: true,
        selected: 0,
        hover: None,
        index: index.clone(),
        indexing: indexing.clone(),
        last_indexed: Instant::now(),
        quick_apps: build_quick_apps(),
        results: Vec::new(),
        left_rows: Vec::new(),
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

    unsafe {
        let _ = RegisterHotKey(surface.hwnd, HOTKEY_ID, MOD_ALT | MOD_NOREPEAT, VK_SPACE.0 as u32);
    }

    let target = surface.hwnd.0 as isize;
    std::thread::Builder::new()
        .name("kaa-spotlight-index".into())
        .spawn(move || {
            let items = build_full_index();
            if let Ok(mut guard) = index.lock() {
                *guard = items;
            }
            indexing.store(false, Ordering::Release);
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_SPOT_INDEX_READY, WPARAM(0), LPARAM(0));
            }
        })
        .ok();

    Ok(surface)
}

impl Drop for SpotlightView {
    fn drop(&mut self) {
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
            INPUT_H + SPLIT_H
        }
    }

    fn quick_tile_rect(&self, i: usize, w: f32) -> Rect {
        let cols = 4usize;
        let pad_x = 20.0;
        let gap = 12.0;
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
        let px = (48.0 * scale).ceil() as u32;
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
        let y = mon.rect.top + ((mon.height() as f32) * 0.18).round() as i32;

        let b = (x, y, w_px, h_px);
        if b != self.last_bounds_px {
            self.last_bounds_px = b;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        }
    }

    fn open(&mut self, cx: &mut Ctx) {
        self.ensure_loader(cx);
        // Silently refresh installed apps & files in the background if >30s stale so
        // newly installed apps appear immediately without restarting kaa.
        if self.last_indexed.elapsed() >= Duration::from_secs(30)
            && !self.indexing.swap(true, Ordering::AcqRel)
        {
            self.last_indexed = Instant::now();
            let index = self.index.clone();
            let indexing = self.indexing.clone();
            let target = cx.hwnd().0 as isize;
            let _ = std::thread::Builder::new().name("kaa-spotlight-reindex".into()).spawn(move || {
                let items = build_full_index();
                if let Ok(mut guard) = index.lock() {
                    *guard = items;
                }
                indexing.store(false, Ordering::Release);
                unsafe {
                    let _ = PostMessageW(HWND(target as *mut _), WM_SPOT_INDEX_READY, WPARAM(0), LPARAM(0));
                }
            });
        }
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
        // Keep RAM lean: drop search-result icon bitmaps on close (only keep 8 quick apps).
        if self.bitmaps.len() > 10 {
            self.bitmaps.retain(|k, _| k.starts_with("qapp:"));
            self.requested_icons.retain(|k| k.starts_with("qapp:"));
        }
    }

    fn recompute_results(&mut self, scale: f32) {
        let q = self.query.trim();
        let mut raw: Vec<MatchItem> = Vec::new();

        if q.is_empty() {
            self.results.clear();
            self.left_rows.clear();
            self.selected = 0;
            return;
        }

        // 1. Live macOS Calculator match
        if let Some(val) = eval_math(q) {
            let formatted = format_number(val);
            raw.push(MatchItem {
                score: 10_000,
                entry: IndexEntry {
                    key: format!("calc:{formatted}"),
                    name: formatted.clone(),
                    name_lower: String::new(),
                    subtitle: format!("= {q}"),
                    category: "Calculator",
                    kind: EntryKind::Calc { result: formatted },
                },
            });
        }

        // 2. Match against indexed apps, folders, files & system commands
        let ql = q.to_ascii_lowercase();
        if let Ok(entries) = self.index.lock() {
            for e in entries.iter() {
                if let Some(mut score) = match_score(&e.name_lower, &ql) {
                    match e.kind {
                        EntryKind::App { .. } => score += 45,
                        EntryKind::File { is_dir: true, .. } => score += 30,
                        EntryKind::System { .. } => score += 20,
                        _ => {}
                    }
                    raw.push(MatchItem { entry: e.clone(), score });
                }
            }
        }

        raw.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.entry.name.len().cmp(&b.entry.name.len())));
        raw.truncate(MAX_RESULTS - 1);

        // 3. Organize into macOS Spotlight grouped sections: Top Hit, then grouped by category!
        let mut ordered: Vec<MatchItem> = Vec::new();
        let mut left_rows: Vec<LeftRow> = Vec::new();

        if !raw.is_empty() {
            let top = raw.remove(0);
            left_rows.push(LeftRow::Header("Top Hit"));
            left_rows.push(LeftRow::Item(0));
            ordered.push(top);

            for cat in ["Applications", "Folders", "Files", "System Settings"] {
                let matches: Vec<MatchItem> = {
                    let mut keep = Vec::new();
                    let mut picked = Vec::new();
                    for item in raw.drain(..) {
                        if item.entry.category == cat {
                            picked.push(item);
                        } else {
                            keep.push(item);
                        }
                    }
                    raw = keep;
                    picked
                };
                if !matches.is_empty() {
                    left_rows.push(LeftRow::Header(cat));
                    for m in matches {
                        let idx = ordered.len();
                        left_rows.push(LeftRow::Item(idx));
                        ordered.push(m);
                    }
                }
            }
            for m in raw {
                let idx = ordered.len();
                left_rows.push(LeftRow::Item(idx));
                ordered.push(m);
            }
        }

        // 4. Web Search fallback
        let web_idx = ordered.len();
        left_rows.push(LeftRow::Header("Web"));
        left_rows.push(LeftRow::Item(web_idx));
        ordered.push(MatchItem {
            score: 0,
            entry: IndexEntry {
                key: format!("web:{q}"),
                name: format!("Search Web for \"{q}\""),
                name_lower: String::new(),
                subtitle: "Google Search in default browser".into(),
                category: "Web",
                kind: EntryKind::Web { query: q.to_string() },
            },
        });

        // Request crisp high-res icons (72px for Quick Look preview pane too!)
        if let Some(loader) = &self.loader {
            let px = (72.0 * scale).ceil() as u32;
            for m in &ordered {
                let src = match &m.entry.kind {
                    EntryKind::App { icon, .. } => Some(icon.clone()),
                    EntryKind::File { path, is_dir: false } => Some(IconSource::Parse(path.clone())),
                    _ => None,
                };
                if let Some(s) = src {
                    if self.requested_icons.insert(m.entry.key.clone()) {
                        loader.request(&m.entry.key, s, px.clamp(64, 128), false);
                    }
                }
            }
        }

        self.results = ordered;
        self.left_rows = left_rows;
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
    }

    fn execute_selected(&mut self, cx: &mut Ctx, reveal_in_folder: bool) {
        let Some(item) = self.results.get(self.selected).map(|m| m.entry.clone()) else {
            return;
        };
        self.close(cx);
        match item.kind {
            EntryKind::App { launch, .. } => {
                let is_win_settings = match &launch {
                    LaunchTarget::AppsFolder(id) => id.to_ascii_lowercase().contains("immersivecontrolpanel"),
                    LaunchTarget::Shell(s) => s.to_ascii_lowercase().starts_with("ms-settings"),
                    _ => false,
                };
                let is_explorer = match &launch {
                    LaunchTarget::AppsFolder(id) => id.eq_ignore_ascii_case("Microsoft.Windows.Explorer"),
                    LaunchTarget::Exe(p) | LaunchTarget::Shell(p) => {
                        let pl = p.to_ascii_lowercase();
                        pl.ends_with("explorer.exe") || pl.ends_with("file explorer.lnk")
                    }
                };
                if is_win_settings && crate::config::current().settings.use_for_shortcuts {
                    cx.post(AppEvent::ToggleSettings);
                } else if is_explorer && crate::config::current().finder.use_for_shortcuts {
                    cx.post(AppEvent::ToggleFinder);
                } else {
                    apps::launch(&launch);
                }
            }
            EntryKind::File { path, is_dir } => {
                if reveal_in_folder {
                    apps::show_in_explorer(&path);
                } else if is_dir && crate::config::current().finder.use_for_shortcuts {
                    cx.post(AppEvent::OpenFinder(path));
                } else {
                    let p = HSTRING::from(path);
                    unsafe {
                        let _ = ShellExecuteW(None, w!("open"), &p, None, None, SW_SHOWNORMAL);
                    }
                }
            }
            EntryKind::Calc { result } => copy_to_clipboard(&result),
            EntryKind::Web { query } => {
                let encoded = url_encode(&query);
                power::open(&format!("https://www.google.com/search?q={encoded}"));
            }
            EntryKind::System { cmd, .. } => match cmd {
                SysCmd::Settings(uri) => power::open(uri),
                SysCmd::KaaSettings(tab) => cx.post(AppEvent::ToggleSettingsTab(tab)),
                SysCmd::OpenFinder => cx.post(AppEvent::ToggleFinder),
                SysCmd::ToggleDarkLight => super::control_center::toggle_dark_light_mode(!theme::is_dark()),
                SysCmd::ToggleNightShift => {
                    std::thread::spawn(|| {
                        let next = !crate::sys::appearance::is_night_shift_on();
                        let _ = crate::sys::appearance::set_night_shift(next);
                    });
                }
                SysCmd::AboutPc => cx.post(AppEvent::ToggleAboutPc),
                SysCmd::ForceQuit => cx.post(AppEvent::ToggleForceQuit),
                SysCmd::Help => cx.post(AppEvent::ToggleHelp),
                SysCmd::TaskManager => power::open("taskmgr.exe"),
                SysCmd::Sleep => power::sleep(),
                SysCmd::Lock => power::lock(),
                SysCmd::Restart => power::restart(),
                SysCmd::ShutDown => power::shut_down(),
                SysCmd::QuitKaa => cx.post(AppEvent::Quit),
            },
        }
    }

    fn left_item_rects(&self) -> Vec<(usize, Rect)> {
        let mut out = Vec::new();
        let mut y = INPUT_H + 8.0;
        let max_y = INPUT_H + SPLIT_H - 8.0;
        for row in &self.left_rows {
            match row {
                LeftRow::Header(_) => {
                    y += SEC_H;
                }
                LeftRow::Item(idx) => {
                    if y + ROW_H <= max_y {
                        out.push((*idx, Rect::new(10.0, y, LEFT_W - 20.0, ROW_H - 2.0)));
                    }
                    y += ROW_H;
                }
            }
        }
        out
    }

    fn hit_left(&self, x: f32, y: f32) -> Option<usize> {
        for (idx, r) in self.left_item_rects() {
            if r.contains(x, y) {
                return Some(idx);
            }
        }
        None
    }
}

/// Crisp vector macOS blue folder icon (authentic macOS Finder/Spotlight blue folder!).
fn draw_macos_folder_icon(p: &mut Painter, r: Rect, alpha: f32) {
    let tab_w = r.w * 0.42;
    let tab_h = r.h * 0.16;
    let body_y = r.y + r.h * 0.18;
    let body_h = r.h * 0.72;
    let rad = (r.w * 0.14).max(3.0);

    // Back tab
    p.fill_rrect(
        Rect::new(r.x + r.w * 0.04, r.y + r.h * 0.10, tab_w, tab_h + rad),
        rad * 0.8,
        Color::hex(0x3AA0F5).alpha(alpha),
    );
    // Main front folder body with macOS blue sky gradient
    let body = Rect::new(r.x + r.w * 0.04, body_y, r.w * 0.92, body_h);
    p.fill_rrect_grad(
        body,
        rad,
        (body.x, body.y),
        (body.x, body.bottom()),
        &[
            (0.0, Color::hex(0x64C7FF).alpha(alpha)),
            (1.0, Color::hex(0x1E87F0).alpha(alpha)),
        ],
    );
    // Subtle top specular highlight on folder lip
    p.stroke_rrect(body, rad, 0.9, Color::WHITE.alpha(0.32 * alpha));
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

        // Crystal iOS 26 / macOS Tahoe Liquid Glass capsule
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), SPOT_RADIUS, t, 0.36);

        let accent = theme::accent();
        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let div = theme::divider().mul_alpha(t);

        // Top Search Input Bar
        p.draw_macos_search_icon(29.0, INPUT_H / 2.0, sub);
        let input_r = Rect::new(54.0, 0.0, w - 134.0, INPUT_H);
        let font = Font::display_medium(21.0);
        if self.query.is_empty() {
            p.text("Spotlight Search", input_r, font, muted, Align::Left);
            if self.caret_on {
                p.fill_rrect(Rect::new(input_r.x, 15.0, 2.0, INPUT_H - 30.0), 1.0, accent.alpha(t));
            }
        } else {
            p.push_clip(input_r);
            p.text(&self.query, input_r, font, ink, Align::Left);
            if self.caret_on {
                let (tw, _) = gfx::measure(&self.query, font);
                let cx_caret = (input_r.x + tw + 1.0).min(input_r.right() - 3.0);
                p.fill_rrect(Rect::new(cx_caret, 15.0, 2.0, INPUT_H - 30.0), 1.0, accent.alpha(t));
            }
            p.pop_clip();
        }

        let badge = Rect::new(w - 74.0, (INPUT_H - 22.0) / 2.0, 58.0, 22.0);
        p.fill_rrect(badge, 7.0, theme::pill_idle().mul_alpha(t));
        p.stroke_rrect(badge, 7.0, 0.8, div);
        p.text("Win / Alt", badge, Font::ui(10.0), dim, Align::Center);

        // Mode A: macOS Tahoe Quick Apps Grid when empty
        if self.query.trim().is_empty() {
            if self.quick_apps.is_empty() {
                return;
            }
            p.line(16.0, INPUT_H + 1.0, w - 16.0, INPUT_H + 1.0, 0.8, div);
            p.text(
                "Applications",
                Rect::new(22.0, INPUT_H + 7.0, 200.0, 16.0),
                Font::display_semibold(11.0),
                muted,
                Align::Left,
            );
            for (i, app) in self.quick_apps.iter().take(8).enumerate() {
                let tr = self.quick_tile_rect(i, w);
                if self.hover_quick == Some(i) {
                    p.draw_glass_card(tr, 14.0, t, None);
                }
                let ic_s = 44.0;
                let ic_r = Rect::new(tr.cx() - ic_s / 2.0, tr.y + 8.0, ic_s, ic_s);
                if let Some(Some(bmp)) = self.bitmaps.get(&app.key) {
                    p.image(bmp, ic_r, t);
                } else {
                    p.fill_rrect(ic_r, 10.0, theme::pill_idle().mul_alpha(t));
                    p.icon('\u{E74C}', ic_r, 18.0, ink);
                }
                let lbl_r = Rect::new(tr.x + 4.0, ic_r.bottom() + 4.0, tr.w - 8.0, 18.0);
                p.push_clip(lbl_r);
                p.text(&app.name, lbl_r, Font::display_medium(11.5), ink, Align::Center);
                p.pop_clip();
            }
            return;
        }

        if self.results.is_empty() {
            return;
        }

        // Mode B: Authentic macOS Two-Pane Split View!
        p.line(14.0, INPUT_H + 1.0, w - 14.0, INPUT_H + 1.0, 0.8, div);
        p.line(LEFT_W, INPUT_H + 10.0, LEFT_W, h - 12.0, 0.8, div);

        // Left Pane: Grouped macOS sections
        let mut y = INPUT_H + 8.0;
        let max_y = h - 8.0;
        for row in &self.left_rows {
            match row {
                LeftRow::Header(title) => {
                    if y + SEC_H <= max_y {
                        p.text(
                            title,
                            Rect::new(18.0, y + 2.0, LEFT_W - 28.0, SEC_H - 2.0),
                            Font::display_semibold(10.5),
                            muted,
                            Align::Left,
                        );
                    }
                    y += SEC_H;
                }
                LeftRow::Item(idx) => {
                    if y + ROW_H <= max_y {
                        let r = Rect::new(10.0, y, LEFT_W - 20.0, ROW_H - 2.0);
                        let item = &self.results[*idx];
                        let is_sel = *idx == self.selected;
                        let is_hov = self.hover == Some(*idx);

                        if is_sel {
                            p.fill_rrect(r, 9.0, accent.alpha(0.88 * t));
                            p.stroke_rrect(r, 9.0, 0.75, Color::WHITE.alpha(0.24 * t));
                        } else if is_hov {
                            p.fill_rrect(r, 9.0, theme::hover_fill().mul_alpha(t));
                        }

                        let icon_r = Rect::new(r.x + 8.0, r.cy() - 11.0, 22.0, 22.0);
                        draw_entry_icon(p, &item.entry, self.bitmaps.get(&item.entry.key).and_then(|b| b.as_ref()), icon_r, t);

                        let tx = icon_r.right() + 9.0;
                        let tw = (r.right() - tx - 8.0).max(0.0);
                        let tr = Rect::new(tx, r.y, tw, r.h);
                        p.push_clip(tr);
                        let row_fg = if is_sel { Color::WHITE.alpha(t) } else { ink };
                        p.text(&item.entry.name, tr, Font::display_medium(13.0), row_fg, Align::Left);
                        p.pop_clip();
                    }
                    y += ROW_H;
                }
            }
        }

        // Right Pane: macOS Quick Look Preview Card for the selected item!
        if let Some(sel) = self.results.get(self.selected) {
            let rx = LEFT_W + 16.0;
            let rw = w - rx - 16.0;
            let ry = INPUT_H + 14.0;

            match &sel.entry.kind {
                EntryKind::Calc { result } => {
                    let box_r = Rect::new(rx, ry + 26.0, rw, 148.0);
                    p.draw_glass_card(box_r, 16.0, t, None);
                    p.text(
                        &sel.entry.subtitle,
                        Rect::new(box_r.x + 12.0, box_r.y + 24.0, box_r.w - 24.0, 22.0),
                        Font::display_medium(14.0),
                        dim,
                        Align::Center,
                    );
                    p.text(
                        result,
                        Rect::new(box_r.x + 12.0, box_r.y + 58.0, box_r.w - 24.0, 44.0),
                        Font::display_semibold(32.0),
                        ink,
                        Align::Center,
                    );
                    p.text(
                        "Press Enter to copy result",
                        Rect::new(box_r.x + 12.0, box_r.bottom() - 30.0, box_r.w - 24.0, 18.0),
                        Font::ui(11.0),
                        muted,
                        Align::Center,
                    );
                }
                _ => {
                    let ic_r = Rect::new(rx + (rw - 72.0) / 2.0, ry + 14.0, 72.0, 72.0);
                    draw_entry_icon(p, &sel.entry, self.bitmaps.get(&sel.entry.key).and_then(|b| b.as_ref()), ic_r, t);

                    let name_r = Rect::new(rx + 4.0, ic_r.bottom() + 12.0, rw - 8.0, 22.0);
                    p.push_clip(name_r);
                    p.text(&sel.entry.name, name_r, Font::display_semibold(15.5), ink, Align::Center);
                    p.pop_clip();

                    let kind_label = match &sel.entry.kind {
                        EntryKind::File { is_dir: true, .. } => "Folder".to_string(),
                        EntryKind::File { path, is_dir: false } => {
                            let ext = Path::new(path)
                                .extension()
                                .and_then(|s| s.to_str())
                                .map(|s| format!("{} File", s.to_ascii_uppercase()))
                                .unwrap_or_else(|| "File".into());
                            ext
                        }
                        EntryKind::App { .. } => "Application".into(),
                        EntryKind::System { .. } => "System Settings".into(),
                        EntryKind::Web { .. } => "Web Search".into(),
                        EntryKind::Calc { .. } => "Calculator".into(),
                    };
                    p.text(
                        &kind_label,
                        Rect::new(rx, name_r.bottom() + 2.0, rw, 16.0),
                        Font::ui(11.5),
                        dim,
                        Align::Center,
                    );

                    let div_y = name_r.bottom() + 28.0;
                    p.line(rx + 8.0, div_y, rx + rw - 8.0, div_y, 0.8, div);

                    let mut my = div_y + 10.0;
                    let draw_meta = |p: &mut Painter, y: f32, k: &str, v: &str| {
                        p.text(k, Rect::new(rx + 6.0, y, 72.0, 18.0), Font::ui(11.5), muted, Align::Right);
                        let vr = Rect::new(rx + 86.0, y, (rw - 92.0).max(0.0), 18.0);
                        p.push_clip(vr);
                        p.text(v, vr, Font::display_medium(11.5), sub, Align::Left);
                        p.pop_clip();
                    };

                    match &sel.entry.kind {
                        EntryKind::File { path, is_dir } => {
                            draw_meta(p, my, "Where", &sel.entry.subtitle);
                            my += 21.0;
                            if *is_dir {
                                let count = std::fs::read_dir(path).map(|rd| rd.take(100).count()).unwrap_or(0);
                                let lbl = if count >= 100 { "100+ items".into() } else { format!("{count} items") };
                                draw_meta(p, my, "Contents", &lbl);
                            } else if let Ok(meta) = std::fs::metadata(path) {
                                draw_meta(p, my, "Size", &fmt_bytes(meta.len()));
                            }
                            my += 21.0;
                            draw_meta(p, my, "Path", path);
                        }
                        EntryKind::App { .. } => {
                            draw_meta(p, my, "Kind", "Windows Application");
                            my += 21.0;
                            draw_meta(p, my, "Action", "Launch or switch to app");
                        }
                        EntryKind::System { .. } => {
                            draw_meta(p, my, "Section", &sel.entry.subtitle);
                        }
                        EntryKind::Web { query } => {
                            draw_meta(p, my, "Engine", "Google Search");
                            my += 21.0;
                            draw_meta(p, my, "Query", query);
                        }
                        EntryKind::Calc { .. } => {}
                    }

                    // Bottom shortcut hint strip
                    let hint = match &sel.entry.kind {
                        EntryKind::File { .. } => "↵ Open   ·   Ctrl+↵ Show in Folder",
                        _ => "↵ Open   ·   Esc Close",
                    };
                    p.text(
                        hint,
                        Rect::new(rx, h - 30.0, rw, 18.0),
                        Font::ui(10.5),
                        theme::OVERLAY1.alpha(t),
                        Align::Center,
                    );
                }
            }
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
            Event::App(AppEvent::GraphicsReset) => {
                self.bitmaps.clear();
                self.requested_icons.clear();
                if cx.is_visible() {
                    self.request_quick_icons(cx.scale());
                    self.recompute_results(cx.scale());
                    cx.invalidate();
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
                let h = self.hit_left(*x, *y);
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
                            let is_win_settings = match &target {
                                LaunchTarget::AppsFolder(id) => id.to_ascii_lowercase().contains("immersivecontrolpanel"),
                                LaunchTarget::Shell(s) => s.to_ascii_lowercase().starts_with("ms-settings"),
                                _ => false,
                            };
                            let is_explorer = match &target {
                                LaunchTarget::AppsFolder(id) => id.eq_ignore_ascii_case("Microsoft.Windows.Explorer"),
                                LaunchTarget::Exe(p) | LaunchTarget::Shell(p) => {
                                    let pl = p.to_ascii_lowercase();
                                    pl.ends_with("explorer.exe") || pl.ends_with("file explorer.lnk")
                                }
                            };
                            if is_win_settings && crate::config::current().settings.use_for_shortcuts {
                                cx.post(AppEvent::ToggleSettings);
                            } else if is_explorer && crate::config::current().finder.use_for_shortcuts {
                                cx.post(AppEvent::ToggleFinder);
                            } else {
                                apps::launch(&target);
                            }
                        }
                    }
                    return;
                }
                if let Some(idx) = self.hit_left(*x, *y) {
                    self.selected = idx;
                    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                    self.execute_selected(cx, ctrl);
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
                        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                        self.execute_selected(cx, ctrl);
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

fn draw_entry_icon(p: &mut Painter, entry: &IndexEntry, bmp: Option<&ID2D1Bitmap1>, r: Rect, alpha: f32) {
    if matches!(entry.kind, EntryKind::File { is_dir: true, .. }) {
        draw_macos_folder_icon(p, r, alpha);
        return;
    }
    if let Some(b) = bmp {
        p.image(b, r, alpha);
        return;
    }
    let (bg, glyph) = match &entry.kind {
        EntryKind::Calc { .. } => (theme::APPLE_ORANGE, '\u{E8EF}'),
        EntryKind::Web { .. } => (theme::APPLE_BLUE, '\u{E774}'),
        EntryKind::System { glyph, .. } => (Color::hexa(0x4A556E, 1.0), *glyph),
        EntryKind::File { .. } => (Color::hexa(0x4A556E, 1.0), '\u{E8A5}'),
        EntryKind::App { .. } => (Color::hexa(0x4A556E, 1.0), '\u{E74C}'),
    };
    p.fill_rrect(r, r.w * 0.22, bg.alpha(0.88 * alpha));
    p.icon(glyph, r, (r.w * 0.52).clamp(12.0, 34.0), Color::WHITE.alpha(alpha));
}

fn fmt_bytes(b: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if b >= GB {
        format!("{:.1} GB", b as f64 / GB as f64)
    } else if b >= MB {
        format!("{:.1} MB", b as f64 / MB as f64)
    } else if b >= KB {
        format!("{:.0} KB", b as f64 / KB as f64)
    } else {
        format!("{b} B")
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
                category: "Applications",
                kind: EntryKind::App { launch: pin.launch, icon: pin.icon_source },
            }
        })
        .collect()
}

fn builtin_system_entries() -> Vec<IndexEntry> {
    let items: &[(&str, &str, char, SysCmd)] = &[
        ("Finder", "macOS Liquid Glass File Explorer", '\u{E8B7}', SysCmd::OpenFinder),
        ("System Settings", "kaa macOS Settings & Appearance", '\u{E713}', SysCmd::KaaSettings(0)),
        ("Toggle Dark / Light Mode", "Switch Windows & kaa Liquid Glass theme", '\u{E708}', SysCmd::ToggleDarkLight),
        ("Appearance Settings", "Light/Dark, Accent colour & Liquid Glass", '\u{E790}', SysCmd::KaaSettings(0)),
        ("Desktop & Dock Settings", "Dock size, magnification, auto-hide & widgets", '\u{E737}', SysCmd::KaaSettings(1)),
        ("Menu Bar & Dynamic Island", "Music pill, clear bar & clock options", '\u{E700}', SysCmd::KaaSettings(2)),
        ("Toggle Night Shift", "Toggle Windows Night Light warm display", '\u{F0CE}', SysCmd::ToggleNightShift),
        ("Wallpaper Settings", "Choose kaa Liquid Glass wallpapers", '\u{EB9F}', SysCmd::KaaSettings(7)),
        ("About This PC", "Hardware specs & Windows version", '\u{E946}', SysCmd::AboutPc),
        ("Force Quit Applications", "Close unresponsive windows", '\u{E711}', SysCmd::ForceQuit),
        ("kaa Help", "Shortcuts & guide", '\u{E897}', SysCmd::Help),
        ("Windows Settings", "Microsoft Windows Settings", '\u{E713}', SysCmd::Settings("ms-settings:")),
        ("Wi-Fi & Network Settings", "Wi-Fi, Bluetooth & Airplane Mode", '\u{E701}', SysCmd::KaaSettings(5)),
        ("Bluetooth & Devices", "Pair and manage wireless devices", '\u{E702}', SysCmd::KaaSettings(5)),
        ("Display Settings", "Brightness, Night Shift & resolution", '\u{E7F4}', SysCmd::KaaSettings(3)),
        ("Sound Settings", "Volume, mute & audio outputs", '\u{E767}', SysCmd::KaaSettings(4)),
        ("Battery & Power", "Battery status, Energy Saver & sleep", '\u{E83F}', SysCmd::KaaSettings(9)),
        ("Keyboard & Trackpad", "Shortcuts, touchpad & mouse settings", '\u{E962}', SysCmd::KaaSettings(10)),
        ("Privacy & Security", "Defender, permissions & sign-in", '\u{E72E}', SysCmd::KaaSettings(11)),
        ("Storage & Memory", "Disk space & kaa RAM optimizer", '\u{EDA2}', SysCmd::KaaSettings(8)),
        ("Task Manager", "Force quit & processes", '\u{E9D9}', SysCmd::TaskManager),
        ("Lock Screen", "Lock Windows now", '\u{E72E}', SysCmd::Lock),
        ("Sleep", "Put PC to sleep", '\u{E708}', SysCmd::Sleep),
        ("Restart PC", "Restart Windows", '\u{E777}', SysCmd::Restart),
        ("Shut Down PC", "Power off Windows", '\u{E7E8}', SysCmd::ShutDown),
        ("Quit kaa", "Exit kaa and restore Windows taskbar", '\u{E8BB}', SysCmd::QuitKaa),
    ];
    items
        .iter()
        .copied()
        .map(|(name, sub, glyph, cmd)| IndexEntry {
            key: format!("sys:{name}"),
            name: name.into(),
            name_lower: name.to_ascii_lowercase(),
            subtitle: sub.into(),
            category: "System Settings",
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

    // 1. All installed apps from shell:AppsFolder
    for (name, aumid) in enumerate_apps_folder() {
        let nl = name.to_ascii_lowercase();
        if seen_names.insert(nl.clone()) {
            out.push(IndexEntry {
                key: format!("app:{aumid}"),
                name,
                name_lower: nl,
                subtitle: "Application".into(),
                category: "Applications",
                kind: EntryKind::App {
                    launch: LaunchTarget::AppsFolder(aumid.clone()),
                    icon: IconSource::Aumid { aumid, fallback: None },
                },
            });
        }
    }

    // 2. Start Menu .lnk shortcuts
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

    // 3. User root folders + up to 2 levels deep inside Desktop, Downloads, Documents, Pictures, Music, Videos, Projects
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let base = PathBuf::from(profile);
        let mut count = 0usize;
        for sub in ["Desktop", "Downloads", "Documents", "Projects", "Pictures", "Music", "Videos"] {
            let folder = base.join(sub);
            if !folder.exists() {
                continue;
            }
            let folder_str = folder.to_string_lossy().into_owned();
            out.push(IndexEntry {
                key: format!("dir:{folder_str}"),
                name: sub.to_string(),
                name_lower: sub.to_ascii_lowercase(),
                subtitle: "Home".into(),
                category: "Folders",
                kind: EntryKind::File { path: folder_str, is_dir: true },
            });
            collect_user_files(&folder, sub, 0, &mut count, &mut out);
        }
    }

    out
}

fn collect_user_files(dir: &Path, label: &str, depth: usize, count: &mut usize, out: &mut Vec<IndexEntry>) {
    if depth > 1 || *count > 550 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten().take(90) {
        if *count > 550 {
            break;
        }
        let p = entry.path();
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if fname.starts_with('.') || fname.eq_ignore_ascii_case("desktop.ini") || fname == "node_modules" || fname == "target" {
            continue;
        }
        let is_dir = p.is_dir();
        let path_str = p.to_string_lossy().into_owned();
        *count += 1;
        out.push(IndexEntry {
            key: format!("file:{path_str}"),
            name: fname.to_string(),
            name_lower: fname.to_ascii_lowercase(),
            subtitle: label.to_string(),
            category: if is_dir { "Folders" } else { "Files" },
            kind: EntryKind::File { path: path_str, is_dir },
        });
        if is_dir && depth == 0 {
            let sub_lbl = format!("{label} / {fname}");
            collect_user_files(&p, &sub_lbl, depth + 1, count, out);
        }
    }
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
                    category: "Applications",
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
    if pos == bytes.len() && val.is_finite() { Some(val) } else { None }
}

fn parse_expr(b: &[u8], pos: &mut usize) -> Option<f64> {
    let mut v = parse_term(b, pos)?;
    while *pos < b.len() {
        match b[*pos] {
            b'+' => { *pos += 1; v += parse_term(b, pos)?; }
            b'-' => { *pos += 1; v -= parse_term(b, pos)?; }
            _ => break,
        }
    }
    Some(v)
}

fn parse_term(b: &[u8], pos: &mut usize) -> Option<f64> {
    let mut v = parse_power(b, pos)?;
    while *pos < b.len() {
        match b[*pos] {
            b'*' => { *pos += 1; v *= parse_power(b, pos)?; }
            b'/' => {
                *pos += 1;
                let d = parse_power(b, pos)?;
                if d == 0.0 { return None; }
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
        if c.is_ascii_digit() { *pos += 1; }
        else if c == b'.' && !has_dot { has_dot = true; *pos += 1; }
        else { break; }
    }
    if *pos == start { return None; }
    std::str::from_utf8(&b[start..*pos]).ok()?.parse::<f64>().ok()
}

fn format_number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        let n = v.round() as i64;
        let s = n.abs().to_string();
        let mut out = String::new();
        for (i, ch) in s.chars().rev().enumerate() {
            if i > 0 && i % 3 == 0 { out.push(','); }
            out.push(ch);
        }
        if n < 0 { out.push('-'); }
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
