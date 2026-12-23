//! macOS Tahoe 26 Liquid Glass bottom dock:
//! - True GPU-composited super-rounded Liquid Glass capsule (`DOCK_RADIUS = 18 DIP`)
//!   with directional specular rim, luminous top glass reflection, ambient drop shadow
//! - Intelligent macOS auto-hide (NO wasted full-width empty side strips: maximised
//!   windows extend cleanly to the bottom; dock stays visible on desktop and springs
//!   up smoothly when cursor touches the bottom edge!)
//! - Spring cosine-falloff hover magnification, bounce on launch/flash, glowing white
//!   running dots, Liquid Glass hover tooltip with downward pointer caret, live DWM
//!   window previews, right-click menu, Recycle Bin, and permanent Windows taskbar hiding.

mod genie;
mod menu;
mod preview;
mod taskbar;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;
use std::rc::Rc;

use windows::core::Result;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Shell::{SIID_RECYCLER, SIID_RECYCLERFULL};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongPtrW, PostMessageW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
    GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED, WS_EX_TRANSPARENT, EVENT_SYSTEM_MINIMIZESTART, HSHELL_WINDOWACTIVATED, HSHELL_WINDOWCREATED,
    HSHELL_WINDOWDESTROYED, HTCLIENT, HTTRANSPARENT, WM_APP, WM_NCHITTEST,
};

const HSHELL_RUDEAPPACTIVATED: u32 = 0x8004;
const HSHELL_FLASH: u32 = 0x8006;

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::config::{AutoHideMode, DockConfig};
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, AppWindow, LaunchTarget, PinnedEntry, WindowWatcher};
use crate::sys::icons::{Icon, IconSource, Loader};
use crate::theme;

use self::genie::GenieAnimator;
use self::menu::{DockMenu, MenuAction, MenuRow};
use self::preview::DockPreview;
use self::taskbar::TaskbarHider;

const WM_DOCK_ICON: u32 = WM_APP + 0x250;
const WM_DOCK_WINDOWS: u32 = WM_APP + 0x251;
const WM_DOCK_MENU_ACTION: u32 = WM_APP + 0x252;
const WM_DOCK_PREVIEW_LEAVE: u32 = WM_APP + 0x253;
const WM_DOCK_INIT: u32 = WM_APP + 0x254;
const WM_DOCK_GENIE_MIN: u32 = WM_APP + 0x255;
const WM_DOCK_GENIE_PRECAP: u32 = WM_APP + 0x256;

static DOCK_SURFACE_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Trigger the 60 fps macOS Genie minimise animation for `hwnd` toward its matching dock icon.
pub fn genie_minimize(hwnd: HWND) {
    let dock = DOCK_SURFACE_HWND.load(std::sync::atomic::Ordering::Acquire);
    if dock != 0 {
        unsafe {
            let _ = PostMessageW(HWND(dock as *mut _), WM_DOCK_GENIE_MIN, WPARAM(hwnd.0 as usize), LPARAM(0));
        }
    } else {
        apps::minimize_window(hwnd);
    }
}

/// Pre-capture `hwnd` on mouse-down over its native `_` minimize button so Genie plays seamlessly.
pub fn genie_precapture(hwnd: HWND) {
    let dock = DOCK_SURFACE_HWND.load(std::sync::atomic::Ordering::Acquire);
    if dock != 0 {
        unsafe {
            let _ = PostMessageW(HWND(dock as *mut _), WM_DOCK_GENIE_PRECAP, WPARAM(hwnd.0 as usize), LPARAM(0));
        }
    }
}

const TIMER_REFRESH: usize = 10;
const TIMER_PREVIEW_SHOW: usize = 11;
const TIMER_PREVIEW_HIDE: usize = 12;
const TIMER_RECYCLE_BIN: usize = 13;
const TIMER_CURSOR_POLL: usize = 14;
const TIMER_OVERLAP_CHECK: usize = 15;
const TIMER_TASKBAR_WATCHDOG: usize = 16;
const TIMER_REFRESH_FOLLOWUP: usize = 17;
const TIMER_GENIE_PRECAP: usize = 18;

const PILL_RADIUS: f32 = theme::DOCK_RADIUS;
const PILL_PAD_X: f32 = 10.0;
const ICON_GAP: f32 = 6.0;
const SEP_WIDTH: f32 = 12.0;
const BOTTOM_MARGIN: f32 = 6.0;
const MAG_NEIGHBOURS: f32 = 2.2;
const BOUNCE_DURATION: f32 = 0.85;

const KEY_LAUNCHPAD: &str = "__launchpad__";
const KEY_RECYCLE_EMPTY: &str = "__recycle_empty__";
const KEY_RECYCLE_FULL: &str = "__recycle_full__";

pub struct DockHandle {
    pub surface: Surface,
    pub glass: Glass,
    taskbar: Rc<TaskbarHider>,
    watcher: Rc<RefCell<Option<WindowWatcher>>>,
}

impl DockHandle {
    /// Called on exit: unhook watchers and cleanly restore the Windows taskbar.
    pub fn shutdown(&self) {
        if let Some(mut w) = self.watcher.borrow_mut().take() {
            w.stop();
        }
        self.taskbar.restore();
    }
}

pub fn create(cfg: &DockConfig) -> Result<Option<DockHandle>> {
    let mon = monitor::primary();
    let s = mon.scale;

    let icon_base = cfg.icon_size.clamp(32.0, 64.0);
    let icon_mag = cfg.magnified_size.max(icon_base).clamp(icon_base, 84.0);
    let pill_h = icon_base + 16.0;
    let surface_h = icon_mag + 84.0;

    let surf_w_px = mon.width();
    let surf_h_px = (surface_h * s).round() as i32;
    let surf_x_px = mon.rect.left;
    let surf_y_px = mon.rect.bottom - surf_h_px;

    let pill_radius_px = PILL_RADIUS * s;

    // Fixed-size Glass window matching the Surface bounds; we animate ONLY the GPU
    // Composition SpriteVisual offset & rounded-clip size inside it (zero SetWindowPos lag!).
    let glass = Glass::create_liquid(
        GlassStyle::DOCK,
        pill_radius_px,
        surf_x_px,
        surf_y_px,
        surf_w_px,
        surf_h_px,
    )?;
    let taskbar_hider = Rc::new(TaskbarHider::new(cfg.hide_taskbar));
    let watcher_slot: Rc<RefCell<Option<WindowWatcher>>> = Rc::new(RefCell::new(None));

    // Notice: NO full-width bottom AppBar reservation!
    // Maximised windows extend cleanly to the bottom of the screen with ZERO empty side space,
    // and the dock uses macOS-style intelligent auto-hide.

    let view = DockView::new(cfg.clone(), glass, taskbar_hider.clone(), icon_base, icon_mag, pill_h, surface_h);
    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: false, owner: Some(glass.hwnd) },
        surf_x_px,
        surf_y_px,
        surf_w_px,
        surf_h_px,
    )?;
    DOCK_SURFACE_HWND.store(surface.hwnd.0 as isize, std::sync::atomic::Ordering::Release);
    // Layered (fully opaque) so `sync_click_through` can flip WS_EX_TRANSPARENT: only a
    // layered + transparent window lets clicks reach other apps' windows underneath.
    unsafe {
        let ex = GetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE) as u32 | WS_EX_LAYERED.0;
        SetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE, ex as isize);
        let _ = SetLayeredWindowAttributes(surface.hwnd, COLORREF(0), 255, LWA_ALPHA);
    }

    let watcher = WindowWatcher::start(surface.hwnd, WM_DOCK_WINDOWS);
    let shell_msg = watcher.shell_msg;
    *watcher_slot.borrow_mut() = Some(watcher);

    unsafe {
        let _ = PostMessageW(surface.hwnd, WM_DOCK_INIT, WPARAM(shell_msg as usize), LPARAM(0));
        SetTimer(surface.hwnd, TIMER_RECYCLE_BIN, 8000, None);
        SetTimer(surface.hwnd, TIMER_CURSOR_POLL, 70, None);
        SetTimer(surface.hwnd, TIMER_OVERLAP_CHECK, 650, None);
        SetTimer(surface.hwnd, TIMER_TASKBAR_WATCHDOG, 400, None);
    }

    glass.show();
    surface.show(false);

    Ok(Some(DockHandle {
        surface,
        glass,
        taskbar: taskbar_hider,
        watcher: watcher_slot,
    }))
}

// ---------------------------------------------------------------- dock items & layout

#[derive(Clone)]
enum SlotKind {
    Launchpad,
    App {
        key: String,
        raw_pin: Option<String>,
        display_name: String,
        aumid: Option<String>,
        exe_path: Option<String>,
        launch: LaunchTarget,
        icon_source: IconSource,
        windows: Vec<AppWindow>,
        is_foreground: bool,
        pinned: bool,
    },
    Separator,
    RecycleBin {
        empty: bool,
    },
}

struct Slot {
    kind: SlotKind,
    size: Spring,
    bounce_rem: f32,
}

impl Slot {
    fn is_interactive(&self) -> bool {
        !matches!(self.kind, SlotKind::Separator)
    }

    fn icon_key(&self) -> Option<String> {
        match &self.kind {
            SlotKind::Launchpad => Some(KEY_LAUNCHPAD.into()),
            SlotKind::App { key, .. } => Some(key.clone()),
            SlotKind::RecycleBin { empty } => Some(if *empty { KEY_RECYCLE_EMPTY } else { KEY_RECYCLE_FULL }.into()),
            SlotKind::Separator => None,
        }
    }

    fn label(&self) -> Option<&str> {
        match &self.kind {
            SlotKind::Launchpad => Some("Apps"),
            SlotKind::App { key, display_name, .. } => {
                if is_explorer_slot(key, display_name) && crate::config::finder_use_for_shortcuts() {
                    Some("Finder")
                } else if is_settings_slot(key, display_name) && crate::config::settings_use_for_shortcuts() {
                    Some("System Settings")
                } else {
                    Some(display_name.as_str())
                }
            }
            SlotKind::RecycleBin { .. } => Some("Recycle Bin"),
            SlotKind::Separator => None,
        }
    }

    fn bounce_offset(&self) -> f32 {
        if self.bounce_rem <= 0.0 {
            return 0.0;
        }
        let elapsed = BOUNCE_DURATION - self.bounce_rem;
        let half_period = BOUNCE_DURATION / 2.0;
        let phase = (elapsed / half_period) * PI;
        let decay = (self.bounce_rem / BOUNCE_DURATION).powf(0.45);
        phase.sin().abs() * 16.0 * decay
    }
}

struct LayoutSlot {
    index: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    cx: f32,
    base_cx: f32,
}

struct DockLayout {
    pill: Rect,
    slots: Vec<LayoutSlot>,
    tooltip: Option<(Rect, f32, String)>, // (rect, anchor_cx, label)
    min_top: f32,
}

// ---------------------------------------------------------------- DockView

struct DockView {
    cfg: DockConfig,
    glass: Glass,
    taskbar: Rc<TaskbarHider>,
    /// Effective icon sizes (shrunk from the configured ones when the dock would overflow).
    icon_base: f32,
    icon_mag: f32,
    /// Icon sizes from config, before overflow fitting.
    cfg_icon_base: f32,
    cfg_icon_mag: f32,
    pill_h: f32,
    surface_h: f32,

    pinned: Vec<PinnedEntry>,
    unpinned_order: Vec<String>,
    slots: Vec<Slot>,
    recycle_empty: bool,

    loader: Option<Loader>,
    requested_icons: HashSet<String>,
    pending_raw: HashMap<String, Option<Icon>>,
    bitmaps: HashMap<String, Option<ID2D1Bitmap1>>,
    custom_names: HashMap<String, String>,

    menu: Option<DockMenu>,
    preview: Option<DockPreview>,
    genie: Option<GenieAnimator>,

    shell_msg: u32,
    taskbar_created_msg: u32,

    hover_x: Option<f32>,
    hover_idx: Option<usize>,
    pressed_idx: Option<usize>,
    preview_target_idx: Option<usize>,

    /// Intelligent auto-hide spring: 0.0 = fully visible, 1.0 = tucked smoothly off-screen.
    hide_spring: Spring,
    edge_revealed: bool,
    window_overlaps: bool,
    glass_visible: bool,

    last_glass_px: (i32, i32, i32, i32),
    last_glass_radius: f32,
    /// (finder open, finder fg, settings open, settings fg) at the last repaint check.
    last_kaa_sig: (bool, bool, bool, bool),
    /// Foreground window was fullscreen at the last auto-hide evaluation.
    fullscreen: bool,
}

impl DockView {
    fn new(
        cfg: DockConfig,
        glass: Glass,
        taskbar: Rc<TaskbarHider>,
        icon_base: f32,
        icon_mag: f32,
        pill_h: f32,
        surface_h: f32,
    ) -> DockView {
        let pinned: Vec<PinnedEntry> = cfg.pinned.iter().map(|s| apps::resolve_pinned(s)).collect();
        let recycle_empty = apps::recycle_bin_is_empty();
        let mut hide_spring = Spring::new(0.0);
        hide_spring.stiffness = 340.0;
        hide_spring.damping = 32.0;

        let mut v = DockView {
            cfg,
            glass,
            taskbar,
            icon_base,
            icon_mag,
            cfg_icon_base: icon_base,
            cfg_icon_mag: icon_mag,
            pill_h,
            surface_h,
            pinned,
            unpinned_order: Vec::new(),
            slots: Vec::new(),
            recycle_empty,
            loader: None,
            requested_icons: HashSet::new(),
            pending_raw: HashMap::new(),
            bitmaps: HashMap::new(),
            custom_names: HashMap::new(),
            menu: None,
            preview: None,
            genie: None,
            shell_msg: 0,
            taskbar_created_msg: taskbar::taskbar_created_msg(),
            hover_x: None,
            hover_idx: None,
            pressed_idx: None,
            preview_target_idx: None,
            hide_spring,
            edge_revealed: false,
            window_overlaps: false,
            glass_visible: true,
            last_glass_px: (0, 0, 0, 0),
            last_glass_radius: 0.0,
            last_kaa_sig: (false, false, false, false),
            fullscreen: false,
        };
        v.rebuild_slots();
        v
    }

    /// Raw pin strings currently in the dock, in order.
    fn pinned_raw(&self) -> Vec<String> {
        self.pinned.iter().map(|p| p.raw.clone()).collect()
    }

    /// Shrink the effective icon size when every slot at the configured size would not
    /// fit across the screen, so the dock never runs off the edges.
    fn refit_icons(&mut self) {
        let mon = monitor::primary();
        let surf_w = mon.width() as f32 / mon.scale.max(0.5);
        let n_icons = self.slots.iter().filter(|s| s.is_interactive()).count() as f32;
        let n_seps = self.slots.len() as f32 - n_icons;
        let gaps = self.slots.len().saturating_sub(1) as f32 * ICON_GAP;
        let available = surf_w - 24.0 - PILL_PAD_X * 2.0 - gaps - n_seps * SEP_WIDTH;
        let mut base = self.cfg_icon_base;
        if n_icons > 0.0 && n_icons * base > available {
            base = (available / n_icons).floor().clamp(20.0, self.cfg_icon_base);
        }
        let ratio = base / self.cfg_icon_base.max(1.0);
        let mag = (self.cfg_icon_mag * ratio).max(base);
        if (base - self.icon_base).abs() > 0.1 || (mag - self.icon_mag).abs() > 0.1 {
            self.icon_base = base;
            self.icon_mag = mag;
            for slot in &mut self.slots {
                if slot.is_interactive() {
                    slot.size.set(base);
                }
            }
        }
    }

    fn kaa_dot_signature(&self) -> (bool, bool, bool, bool) {
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        let finder_fg = crate::panels::finder::window_hwnd().map_or(false, |h| h == fg);
        let settings_fg = crate::panels::settings::window_hwnd().map_or(false, |h| h == fg);
        (crate::panels::finder::is_open(), finder_fg, crate::panels::settings::is_open(), settings_fg)
    }

    fn finder_replaces_explorer() -> bool {
        crate::config::finder_use_for_shortcuts()
    }

    fn settings_replaces_settings() -> bool {
        crate::config::settings_use_for_shortcuts()
    }

    /// kaa's own Finder / Settings window state for a slot that stands for it:
    /// `Some((open, foreground))`, or `None` for ordinary slots.
    fn kaa_window_state(key: &str, display_name: &str) -> Option<(bool, bool)> {
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        if is_explorer_slot(key, display_name) && Self::finder_replaces_explorer() {
            let open = crate::panels::finder::is_open();
            let is_fg = crate::panels::finder::window_hwnd().map_or(false, |h| h == fg);
            return Some((open, is_fg));
        }
        if is_settings_slot(key, display_name) && Self::settings_replaces_settings() {
            let open = crate::panels::settings::is_open();
            let is_fg = crate::panels::settings::window_hwnd().map_or(false, |h| h == fg);
            return Some((open, is_fg));
        }
        None
    }

    fn init_subsystems(&mut self, cx: &mut Ctx, shell_msg: u32) {
        self.shell_msg = shell_msg;
        self.loader = Some(Loader::new(cx.hwnd(), WM_DOCK_ICON));
        if let Ok(m) = DockMenu::create(cx.hwnd(), WM_DOCK_MENU_ACTION) {
            self.menu = Some(m);
        }
        if let Ok(p) = DockPreview::create(cx.hwnd(), WM_DOCK_PREVIEW_LEAVE) {
            self.preview = Some(p);
        }
        if let Ok(g) = GenieAnimator::create() {
            self.genie = Some(g);
        }
        self.request_missing_icons(cx.scale());
        self.refresh_window_overlap(cx);
        self.update_autohide_state(cx);
        self.sync_geometry(cx);
        cx.invalidate();
    }

    fn refresh_window_overlap(&mut self, cx: &Ctx) {
        // Sampled here (window events + the 650 ms overlap timer), not in the 70 ms cursor poll.
        self.fullscreen = apps::is_foreground_fullscreen();
        if self.cfg.auto_hide != AutoHideMode::Intelligent {
            self.window_overlaps = false;
            return;
        }
        let mon = monitor::primary();
        let (surf_w, _) = cx.size();
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let rest_pill = self.resting_pill_rect(surf_w);
        let pill_screen = RECT {
            left: ox + (rest_pill.x * s).round() as i32,
            top: oy + (rest_pill.y * s).round() as i32,
            right: ox + (rest_pill.right() * s).round() as i32,
            bottom: mon.rect.bottom,
        };
        self.window_overlaps = apps::any_window_overlaps_rect(pill_screen);
    }

    fn request_missing_icons(&mut self, scale: f32) {
        let Some(loader) = &self.loader else { return };
        let px = ((self.icon_mag * scale).ceil() as u32).clamp(64, 256);

        for slot in &self.slots {
            match &slot.kind {
                SlotKind::App { key, icon_source, .. } => {
                    if self.requested_icons.insert(key.clone()) {
                        loader.request(key, icon_source.clone(), px, true);
                    }
                }
                SlotKind::RecycleBin { .. } => {
                    if self.requested_icons.insert(KEY_RECYCLE_EMPTY.into()) {
                        loader.request(KEY_RECYCLE_EMPTY, IconSource::Stock(SIID_RECYCLER.0), px, false);
                    }
                    if self.requested_icons.insert(KEY_RECYCLE_FULL.into()) {
                        loader.request(KEY_RECYCLE_FULL, IconSource::Stock(SIID_RECYCLERFULL.0), px, false);
                    }
                }
                SlotKind::Launchpad | SlotKind::Separator => {}
            }
        }
    }

    fn rebuild_slots(&mut self) {
        let mut old_state: HashMap<String, (Spring, f32)> = HashMap::new();
        for s in &self.slots {
            if let Some(k) = s.icon_key() {
                old_state.insert(k, (s.size, s.bounce_rem));
            }
        }

        let running = apps::enumerate_apps();
        let mut matched_running = vec![false; running.len()];

        let mut new_slots: Vec<Slot> = Vec::new();
        let make_slot = |kind: SlotKind, key: Option<&str>, old: &HashMap<String, (Spring, f32)>, base: f32| -> Slot {
            let (size, bounce_rem) = key
                .and_then(|k| old.get(k).copied())
                .unwrap_or_else(|| {
                    (Spring::tracking(base), 0.0)
                });
            Slot { kind, size, bounce_rem }
        };

        // 0. Iconic macOS Launchpad / Apps launcher on the far left of the Dock
        new_slots.push(make_slot(SlotKind::Launchpad, Some(KEY_LAUNCHPAD), &old_state, self.icon_base));

        // 1. Pinned apps (imported from Windows 11 taskbar or config)
        for pin in &self.pinned {
            let mut windows = Vec::new();
            let mut is_fg = false;
            let mut aumid = pin.aumid.clone();
            let mut exe_path = pin.exe_path.clone();

            for (ri, grp) in running.iter().enumerate() {
                if !matched_running[ri] && pin.matches(grp) {
                    matched_running[ri] = true;
                    windows.extend(grp.windows.clone());
                    is_fg |= grp.is_foreground;
                    if aumid.is_none() {
                        aumid = grp.aumid.clone();
                    }
                    if exe_path.is_none() {
                        exe_path = grp.exe_path.clone();
                    }
                }
            }

            let display_name = self
                .custom_names
                .get(&pin.key)
                .cloned()
                .unwrap_or_else(|| pin.display_name.clone());

            let kind = SlotKind::App {
                key: pin.key.clone(),
                raw_pin: Some(pin.raw.clone()),
                display_name,
                aumid,
                exe_path,
                launch: pin.launch.clone(),
                icon_source: pin.icon_source.clone(),
                windows,
                is_foreground: is_fg,
                pinned: true,
            };
            new_slots.push(make_slot(kind, Some(&pin.key), &old_state, self.icon_base));
        }

        // 2. Unpinned running apps (stable ordering)
        let mut unpinned_map: HashMap<String, apps::AppGroup> = HashMap::new();
        for (ri, grp) in running.into_iter().enumerate() {
            if !matched_running[ri] {
                unpinned_map.insert(grp.key.clone(), grp);
            }
        }
        self.unpinned_order.retain(|k| unpinned_map.contains_key(k));
        for k in unpinned_map.keys() {
            if !self.unpinned_order.contains(k) {
                self.unpinned_order.push(k.clone());
            }
        }

        if !self.pinned.is_empty() && !self.unpinned_order.is_empty() {
            new_slots.push(Slot { kind: SlotKind::Separator, size: Spring::new(SEP_WIDTH), bounce_rem: 0.0 });
        }

        for k in &self.unpinned_order {
            if let Some(grp) = unpinned_map.remove(k) {
                let display_name = self
                    .custom_names
                    .get(&grp.key)
                    .cloned()
                    .unwrap_or_else(|| grp.display_name.clone());
                let launch = grp.launch_target();
                let kind = SlotKind::App {
                    key: grp.key.clone(),
                    raw_pin: None,
                    display_name,
                    aumid: grp.aumid,
                    exe_path: grp.exe_path,
                    launch,
                    icon_source: grp.icon_source,
                    windows: grp.windows,
                    is_foreground: grp.is_foreground,
                    pinned: false,
                };
                new_slots.push(make_slot(kind, Some(&grp.key), &old_state, self.icon_base));
            }
        }

        // 3. Separator + Recycle Bin
        if !new_slots.is_empty() {
            new_slots.push(Slot { kind: SlotKind::Separator, size: Spring::new(SEP_WIDTH), bounce_rem: 0.0 });
        }
        let rb_key = if self.recycle_empty { KEY_RECYCLE_EMPTY } else { KEY_RECYCLE_FULL };
        new_slots.push(make_slot(
            SlotKind::RecycleBin { empty: self.recycle_empty },
            Some(rb_key),
            &old_state,
            self.icon_base,
        ));

        self.slots = new_slots;
        self.refit_icons();
    }

    fn hide_shift_y(&self) -> f32 {
        // Slide smoothly off the bottom of the screen when auto-hidden.
        self.hide_spring.value.clamp(0.0, 1.0) * (self.pill_h + BOTTOM_MARGIN + 22.0)
    }

    /// Let clicks fall through the dock's full-width strip to whatever app is below,
    /// except over the dock itself. WM_NCHITTEST's HTTRANSPARENT only hands clicks to
    /// windows of kaa's own thread, so Terminal/Edge under the strip never got them.
    fn sync_click_through(&mut self, cx: &Ctx) {
        let hwnd = cx.hwnd();
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let (w, h) = cx.size();
        let (lx, ly) = ((pt.x - ox) as f32 / s, (pt.y - oy) as f32 / s);
        let over_dock = lx >= 0.0 && ly >= 0.0 && lx < w && ly < h && self.hit_surface(w, h, lx, ly);
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let through = ex & WS_EX_TRANSPARENT.0 != 0;
            if through == !over_dock {
                return;
            }
            let next = if over_dock { ex & !WS_EX_TRANSPARENT.0 } else { ex | WS_EX_TRANSPARENT.0 };
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize);
        }
    }

    fn is_fully_hidden(&self) -> bool {
        self.hide_spring.value > 0.96 && self.hide_spring.target > 0.5
    }

    /// Evaluate macOS-style intelligent auto-hide state.
    fn update_autohide_state(&mut self, cx: &mut Ctx) {
        // A fullscreen app (video, game, F11 browser) gets the whole screen whatever the
        // auto-hide setting; the dock still reveals from the bottom edge like macOS.
        let mode = if self.fullscreen { AutoHideMode::Always } else { self.cfg.auto_hide };
        if mode == AutoHideMode::Never {
            if self.hide_spring.target != 0.0 {
                self.hide_spring.set(0.0);
                cx.animate();
            }
            return;
        }

        let mon = monitor::primary();
        let mut cursor = POINT::default();
        let has_cursor = unsafe { GetCursorPos(&mut cursor).is_ok() };

        let menu_open = self.menu.as_ref().map(|m| m.is_visible()).unwrap_or(false);
        let preview_open = self.preview.as_ref().map(|p| p.is_visible()).unwrap_or(false);

        let (surf_w, _) = cx.size();
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let rest_pill = self.resting_pill_rect(surf_w);
        let pill_screen = RECT {
            left: ox + (rest_pill.x * s).round() as i32,
            top: oy + (rest_pill.y * s).round() as i32,
            right: ox + (rest_pill.right() * s).round() as i32,
            bottom: mon.rect.bottom,
        };

        if has_cursor {
            let at_bottom_edge = cursor.y >= mon.rect.bottom - 3
                && cursor.x >= mon.rect.left
                && cursor.x <= mon.rect.right;
            let inside_dock_zone = cursor.y >= pill_screen.top - (26.0 * s) as i32
                && cursor.x >= pill_screen.left - (28.0 * s) as i32
                && cursor.x <= pill_screen.right + (28.0 * s) as i32;

            if at_bottom_edge {
                self.edge_revealed = true;
            } else if self.edge_revealed && !inside_dock_zone && !menu_open && !preview_open && self.hover_idx.is_none()
            {
                self.edge_revealed = false;
            }
        }

        let should_hide = if menu_open || preview_open || self.hover_idx.is_some() || self.edge_revealed {
            false
        } else {
            match mode {
                AutoHideMode::Always => true,
                AutoHideMode::Intelligent => self.window_overlaps,
                AutoHideMode::Never => false,
            }
        };

        let target = if should_hide { 1.0 } else { 0.0 };
        if (self.hide_spring.target - target).abs() > 0.01 {
            self.hide_spring.set(target);
            cx.animate();
        }
    }

    fn resting_pill_rect(&self, surf_w: f32) -> Rect {
        let mut rest_total = 0.0f32;
        for (i, slot) in self.slots.iter().enumerate() {
            if i > 0 {
                rest_total += ICON_GAP;
            }
            rest_total += if slot.is_interactive() { self.icon_base } else { SEP_WIDTH };
        }
        let pill_w = (rest_total + PILL_PAD_X * 2.0).min(surf_w - 24.0);
        let pill_x = (surf_w - pill_w) / 2.0;
        let pill_y = self.surface_h - BOTTOM_MARGIN - self.pill_h;
        Rect::new(pill_x, pill_y, pill_w, self.pill_h)
    }

    /// Compute layout in surface DIPs using current spring sizes & auto-hide offset.
    fn compute_layout(&self, surf_w: f32) -> DockLayout {
        let mut rest_total = 0.0f32;
        for (i, slot) in self.slots.iter().enumerate() {
            if i > 0 {
                rest_total += ICON_GAP;
            }
            rest_total += if slot.is_interactive() { self.icon_base } else { SEP_WIDTH };
        }
        let rest_start_x = (surf_w - rest_total) / 2.0;

        let mut dyn_total = 0.0f32;
        for (i, slot) in self.slots.iter().enumerate() {
            if i > 0 {
                dyn_total += ICON_GAP;
            }
            dyn_total += if slot.is_interactive() { slot.size.value } else { SEP_WIDTH };
        }

        let shift_y = self.hide_shift_y();
        let pill_w = (dyn_total + PILL_PAD_X * 2.0).min(surf_w - 24.0);
        let pill_x = (surf_w - pill_w) / 2.0;
        let pill_y = self.surface_h - BOTTOM_MARGIN - self.pill_h + shift_y;
        let pill = Rect::new(pill_x, pill_y, pill_w, self.pill_h);

        let icon_bottom = pill.bottom() - 9.5;
        let mut x = (surf_w - dyn_total) / 2.0;
        let mut rx = rest_start_x;
        let mut min_top = pill.y;

        let mut layout_slots = Vec::with_capacity(self.slots.len());
        for (i, slot) in self.slots.iter().enumerate() {
            let rw = if slot.is_interactive() { self.icon_base } else { SEP_WIDTH };
            let w = if slot.is_interactive() { slot.size.value } else { SEP_WIDTH };
            let bounce = slot.bounce_offset();
            let (y, h) = if slot.is_interactive() {
                (icon_bottom - w - bounce, w)
            } else {
                (pill.y + (pill.h - 28.0) / 2.0, 28.0)
            };
            if y < min_top {
                min_top = y;
            }
            layout_slots.push(LayoutSlot {
                index: i,
                x,
                y,
                w,
                h,
                cx: x + w / 2.0,
                base_cx: rx + rw / 2.0,
            });
            x += w + ICON_GAP;
            rx += rw + ICON_GAP;
        }

        let show_tip = self.hover_idx.is_some()
            && self.hide_spring.value < 0.25
            && !self.menu.as_ref().map(|m| m.is_visible()).unwrap_or(false)
            && !self.preview.as_ref().map(|p| p.is_visible()).unwrap_or(false);

        let tooltip = if show_tip {
            self.hover_idx.and_then(|idx| {
                let ls = layout_slots.get(idx)?;
                let label = self.slots.get(idx)?.label()?;
                let (tw, _) = gfx::measure(label, Font::display_medium(12.0));
                let bw = (tw + 22.0).clamp(52.0, 220.0);
                let bh = 24.0;
                let bx = (ls.cx - bw / 2.0).clamp(10.0, surf_w - bw - 10.0);
                let by = (ls.y - bh - 12.0).max(2.0);
                Some((Rect::new(bx, by, bw, bh), ls.cx, label.to_string()))
            })
        } else {
            None
        };

        DockLayout { pill, slots: layout_slots, tooltip, min_top }
    }

    fn update_magnification_targets(&mut self, surf_w: f32) -> bool {
        let layout = self.compute_layout(surf_w);
        let rest_pill = self.resting_pill_rect(surf_w);
        let spread = (self.icon_base + ICON_GAP) * MAG_NEIGHBOURS;
        let mut any_moving = false;

        // Map cursor x proportionally from expanded pill space into resting pill space
        // so the magnification peak stays locked under the cursor even on far-left/right icons!
        let mapped_hx = self.hover_x.map(|hx| {
            let norm = ((hx - layout.pill.x) / layout.pill.w.max(1.0)).clamp(0.0, 1.0);
            rest_pill.x + norm * rest_pill.w
        });

        for (slot, ls) in self.slots.iter_mut().zip(layout.slots.iter()) {
            if !slot.is_interactive() {
                continue;
            }
            let target = if let Some(mhx) = mapped_hx {
                let dist = (mhx - ls.base_cx).abs();
                if dist < spread {
                    let factor = 0.5 * (1.0 + (PI * dist / spread).cos());
                    self.icon_base + (self.icon_mag - self.icon_base) * factor
                } else {
                    self.icon_base
                }
            } else {
                self.icon_base
            };
            if (slot.size.target - target).abs() > 0.05 {
                slot.size.set(target);
            }
            if !slot.size.settled() || slot.bounce_rem > 0.0 {
                any_moving = true;
            }
        }
        any_moving
    }

    fn hit_slot(&self, surf_w: f32, x: f32, y: f32) -> Option<usize> {
        if self.is_fully_hidden() {
            return None;
        }
        let layout = self.compute_layout(surf_w);
        if y < layout.min_top - 4.0 || y > layout.pill.bottom() + 6.0 {
            return None;
        }
        for ls in &layout.slots {
            if !self.slots[ls.index].is_interactive() {
                continue;
            }
            let left = ls.x - ICON_GAP / 2.0;
            let right = ls.x + ls.w + ICON_GAP / 2.0;
            if x >= left && x <= right && y >= ls.y - 4.0 && y <= layout.pill.bottom() + 4.0 {
                return Some(ls.index);
            }
        }
        None
    }

    /// Sync ONLY the inner GPU Composition visual inside the fixed Glass HWND —
    /// ZERO SetWindowPos and ZERO SetWindowRgn calls!
    fn sync_geometry(&mut self, cx: &Ctx) {
        let (surf_w, _) = cx.size();
        let s = cx.scale();
        let layout = self.compute_layout(surf_w);
        let hidden = self.is_fully_hidden();

        if hidden {
            if self.glass_visible {
                self.glass_visible = false;
                self.glass.hide();
            }
        } else {
            let vis_alpha = (1.0 - self.hide_spring.value.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            self.glass.set_opacity(vis_alpha);
            let gx = (layout.pill.x * s).round();
            let gy = (layout.pill.y * s).round();
            let gw = (layout.pill.w * s).round();
            let gh = (layout.pill.h * s).round();
            let glass_px = (gx as i32, gy as i32, gw as i32, gh as i32);
            let radius = PILL_RADIUS * s;
            if glass_px != self.last_glass_px || (radius - self.last_glass_radius).abs() > 0.01 {
                self.last_glass_px = glass_px;
                self.last_glass_radius = radius;
                self.glass.set_visual_rect_radius_px(gx, gy, gw, gh, radius);
            }
            if !self.glass_visible {
                self.glass_visible = true;
                self.glass.show();
            }
        }
    }

    fn hit_surface(&self, surf_w: f32, surf_h: f32, x: f32, y: f32) -> bool {
        if self.is_fully_hidden() {
            // Click-through while tucked away: the cursor poll reveals the dock when the
            // pointer reaches the bottom edge, so apps keep their bottom pixels clickable.
            let _ = (surf_h, x, y);
            return false;
        }
        let layout = self.compute_layout(surf_w);
        if layout.pill.contains(x, y) {
            return true;
        }
        if x >= layout.pill.x - 6.0 && x <= layout.pill.right() + 6.0 && y >= layout.min_top - 4.0 && y <= layout.pill.bottom() + 4.0 {
            return true;
        }
        false
    }

    fn genie_target_px(&self, cx: &Ctx, target: HWND) -> (i32, i32) {
        let (surf_w, _) = cx.size();
        let layout = self.compute_layout(surf_w);
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let icon_idx = self.slots.iter().position(|sl| {
            matches!(&sl.kind, SlotKind::App { windows, .. } if windows.iter().any(|w| w.hwnd == target))
        });
        icon_idx
            .and_then(|i| layout.slots.get(i))
            .map(|ls| (ox + (ls.cx * s).round() as i32, oy + ((ls.y + ls.h * 0.5) * s).round() as i32))
            .unwrap_or_else(|| (ox + (surf_w * 0.5 * s) as i32, oy + (self.surface_h * s) as i32 - 28))
    }

    fn trigger_bounce(&mut self, cx: &mut Ctx, idx: usize) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.bounce_rem = BOUNCE_DURATION;
            cx.animate();
            cx.invalidate();
        }
    }

    fn trigger_bounce_for_hwnd(&mut self, cx: &mut Ctx, hwnd: HWND) {
        for (i, slot) in self.slots.iter().enumerate() {
            if let SlotKind::App { windows, .. } = &slot.kind {
                if windows.iter().any(|w| w.hwnd == hwnd) {
                    self.trigger_bounce(cx, i);
                    return;
                }
            }
        }
    }

    fn handle_left_click(&mut self, cx: &mut Ctx, idx: usize) {
        if let Some(p) = &mut self.preview {
            p.hide();
        }
        cx.kill_timer(TIMER_PREVIEW_SHOW);

        let Some(slot) = self.slots.get(idx) else { return };
        match &slot.kind {
            SlotKind::Launchpad => {
                self.trigger_bounce(cx, idx);
                cx.post(AppEvent::ToggleSpotlight);
            }
            SlotKind::RecycleBin { .. } => {
                apps::open_recycle_bin();
                self.trigger_bounce(cx, idx);
            }
            SlotKind::App { key, display_name, windows, launch, .. } => {
                if is_explorer_slot(key, display_name) && Self::finder_replaces_explorer() {
                    if !crate::panels::finder::is_open() {
                        self.trigger_bounce(cx, idx);
                    }
                    cx.post(AppEvent::ToggleFinder);
                    cx.set_timer(TIMER_REFRESH, 120);
                    return;
                }
                if is_settings_slot(key, display_name) && Self::settings_replaces_settings() {
                    if !crate::panels::settings::is_open() {
                        self.trigger_bounce(cx, idx);
                    }
                    cx.post(AppEvent::ToggleSettings);
                    cx.set_timer(TIMER_REFRESH, 120);
                    return;
                }
                // Compute this icon's screen center for the 60 fps macOS Genie funnel target.
                let (surf_w, _) = cx.size();
                let layout = self.compute_layout(surf_w);
                let (ox, oy) = cx.screen_origin();
                let s = cx.scale();
                let (dock_x_px, dock_y_px) = layout
                    .slots
                    .get(idx)
                    .map(|ls| (ox + (ls.cx * s).round() as i32, oy + ((ls.y + ls.h * 0.5) * s).round() as i32))
                    .unwrap_or_else(|| (ox + (surf_w * 0.5 * s) as i32, oy + (self.surface_h * s) as i32 - 28));

                if windows.is_empty() {
                    let target = launch.clone();
                    apps::launch(&target);
                    self.trigger_bounce(cx, idx);
                } else if windows.len() == 1 {
                    let hwnd = windows[0].hwnd;
                    let is_min = apps::is_window_minimized(hwnd);
                    let is_fg = apps::is_window_foreground(hwnd);
                    if is_fg && !is_min {
                        if let Some(g) = &self.genie {
                            g.minimize(hwnd, dock_x_px, dock_y_px);
                        } else {
                            apps::minimize_window(hwnd);
                        }
                    } else if is_min {
                        if let Some(g) = &self.genie {
                            g.restore(hwnd, dock_x_px, dock_y_px);
                        } else {
                            apps::activate_window(hwnd);
                        }
                    } else {
                        apps::activate_window(hwnd);
                    }
                    cx.set_timer(TIMER_REFRESH, 40);
                } else {
                    let fg_pos = windows.iter().position(|w| apps::is_window_foreground(w.hwnd) && !apps::is_window_minimized(w.hwnd));
                    let next = match fg_pos {
                        Some(p) => &windows[(p + 1) % windows.len()],
                        None => &windows[0],
                    };
                    if apps::is_window_minimized(next.hwnd) {
                        if let Some(g) = &self.genie {
                            g.restore(next.hwnd, dock_x_px, dock_y_px);
                        } else {
                            apps::activate_window(next.hwnd);
                        }
                    } else {
                        apps::activate_window(next.hwnd);
                    }
                    cx.set_timer(TIMER_REFRESH, 40);
                }
            }
            SlotKind::Separator => {}
        }
    }

    fn handle_right_click(&mut self, cx: &mut Ctx, idx: usize) {
        if let Some(p) = &mut self.preview {
            p.hide();
        }
        cx.kill_timer(TIMER_PREVIEW_SHOW);

        let (surf_w, _) = cx.size();
        let layout = self.compute_layout(surf_w);
        let Some(ls) = layout.slots.get(idx) else { return };
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let anchor_x = ox + (ls.cx * s).round() as i32;
        let anchor_bottom = oy + (layout.pill.y * s).round() as i32;

        let Some(slot) = self.slots.get(idx) else { return };
        let mut rows = Vec::new();
        match &slot.kind {
            SlotKind::App { key, display_name, exe_path, windows, pinned, .. } => {
                let kaa_state = Self::kaa_window_state(key, display_name);
                // A slot standing for kaa's Finder / Settings lists no Explorer / Settings windows.
                let windows: &[AppWindow] = if kaa_state.is_some() { &[] } else { windows.as_slice() };
                let has_windows = !windows.is_empty() || kaa_state.map_or(false, |(open, _)| open);
                for w in windows.iter().take(8) {
                    let mut title = w.title.clone();
                    if title.chars().count() > 32 {
                        title = format!("{}…", title.chars().take(31).collect::<String>());
                    }
                    rows.push(MenuRow::Item {
                        label: title,
                        icon: '\u{E737}',
                        action: MenuAction::ActivateWindow(w.hwnd),
                        enabled: true,
                    });
                }
                if !windows.is_empty() {
                    rows.push(MenuRow::Separator);
                }
                rows.push(MenuRow::Item {
                    label: if *pinned { "Remove from Dock".into() } else { "Keep in Dock".into() },
                    icon: if *pinned { '\u{E77A}' } else { '\u{E718}' },
                    action: MenuAction::TogglePin(key.clone()),
                    enabled: true,
                });
                if let (Some(exe), None) = (exe_path, kaa_state) {
                    if Self::finder_replaces_explorer() {
                        rows.push(MenuRow::Item {
                            label: "Show in Finder".into(),
                            icon: '\u{E8B7}',
                            action: MenuAction::ShowInFinder(exe.clone()),
                            enabled: true,
                        });
                    } else {
                        rows.push(MenuRow::Item {
                            label: "Show in File Explorer".into(),
                            icon: '\u{E8B7}',
                            action: MenuAction::ShowInExplorer(exe.clone()),
                            enabled: true,
                        });
                    }
                }
                rows.push(MenuRow::Item {
                    label: "New Window".into(),
                    icon: '\u{E8A7}',
                    action: MenuAction::NewWindow(key.clone()),
                    enabled: true,
                });
                if has_windows {
                    rows.push(MenuRow::Separator);
                    rows.push(MenuRow::Item {
                        label: "Quit".into(),
                        icon: '\u{E711}',
                        action: MenuAction::QuitApp(key.clone()),
                        enabled: true,
                    });
                }
            }
            SlotKind::RecycleBin { empty } => {
                rows.push(MenuRow::Item {
                    label: "Open".into(),
                    icon: '\u{E8B7}',
                    action: MenuAction::OpenRecycleBin,
                    enabled: true,
                });
                rows.push(MenuRow::Item {
                    label: "Empty Recycle Bin".into(),
                    icon: '\u{E74D}',
                    action: MenuAction::EmptyRecycleBin,
                    enabled: !*empty,
                });
            }
            SlotKind::Launchpad | SlotKind::Separator => return,
        }

        if let Some(menu) = &self.menu {
            menu.show(rows, anchor_x, anchor_bottom);
            cx.invalidate();
        }
    }

    fn execute_menu_action(&mut self, cx: &mut Ctx, action: MenuAction) {
        match action {
            MenuAction::ActivateWindow(hwnd) => {
                if apps::is_window_minimized(hwnd) {
                    let (dx, dy) = self.genie_target_px(cx, hwnd);
                    if let Some(g) = &self.genie {
                        g.restore(hwnd, dx, dy);
                    } else {
                        apps::activate_window(hwnd);
                    }
                } else {
                    apps::activate_window(hwnd);
                }
                cx.set_timer(TIMER_REFRESH, 40);
            }
            MenuAction::TogglePin(key) => {
                if let Some(pos) = self.pinned.iter().position(|p| p.key == key) {
                    self.pinned.remove(pos);
                } else if let Some(slot) = self.slots.iter().find(|s| s.icon_key().as_deref() == Some(key.as_str())) {
                    if let SlotKind::App { aumid, exe_path, .. } = &slot.kind {
                        let spec = aumid
                            .as_ref()
                            .filter(|a| a.contains('!'))
                            .cloned()
                            .or_else(|| exe_path.clone())
                            .or_else(|| aumid.clone())
                            .unwrap_or_else(|| key.clone());
                        self.pinned.push(apps::resolve_pinned(&spec));
                    }
                }
                // Write through the live config (not a fresh disk load) so the next
                // Settings change, which saves the live copy, keeps these pins.
                let raw_list = self.pinned_raw();
                let saved = raw_list.clone();
                crate::config::update(move |c| c.dock.pinned = saved);
                self.cfg.pinned = raw_list;
                self.rebuild_slots();
                self.request_missing_icons(cx.scale());
                self.sync_geometry(cx);
                cx.invalidate();
            }
            MenuAction::ShowInExplorer(path) => apps::show_in_explorer(&path),
            MenuAction::ShowInFinder(path) => cx.post(AppEvent::RevealInFinder(path)),
            MenuAction::NewWindow(key) => {
                if let Some(idx) = self.slots.iter().position(|s| s.icon_key().as_deref() == Some(key.as_str())) {
                    if let SlotKind::App { key, display_name, launch, .. } = &self.slots[idx].kind {
                        if is_explorer_slot(key, display_name) && Self::finder_replaces_explorer() {
                            if crate::panels::finder::is_open() {
                                let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into());
                                cx.post(AppEvent::OpenFinder(home));
                            } else {
                                cx.post(AppEvent::ToggleFinder);
                            }
                        } else if is_settings_slot(key, display_name) && Self::settings_replaces_settings() {
                            if !crate::panels::settings::is_open() {
                                cx.post(AppEvent::ToggleSettings);
                            }
                        } else {
                            let target = launch.clone();
                            apps::launch(&target);
                        }
                        self.trigger_bounce(cx, idx);
                    }
                }
            }
            MenuAction::QuitApp(key) => {
                if let Some(slot) = self.slots.iter().find(|s| s.icon_key().as_deref() == Some(key.as_str())) {
                    if let SlotKind::App { key, display_name, windows, .. } = &slot.kind {
                        if is_explorer_slot(key, display_name) && Self::finder_replaces_explorer() {
                            cx.post(AppEvent::CloseFinder);
                        } else if is_settings_slot(key, display_name) && Self::settings_replaces_settings() {
                            cx.post(AppEvent::CloseSettings);
                        } else {
                            for w in windows {
                                apps::close_window(w.hwnd);
                            }
                        }
                    }
                }
                cx.set_timer(TIMER_REFRESH, 150);
            }
            MenuAction::OpenRecycleBin => apps::open_recycle_bin(),
            MenuAction::EmptyRecycleBin => apps::empty_recycle_bin(cx.hwnd()),
        }
    }

    /// A missed WM_MOUSELEAVE (fast exits, another window popping over the dock) can leave
    /// an icon magnified: drop hover state once the cursor is clearly off the dock.
    fn clear_stuck_hover(&mut self, cx: &mut Ctx) {
        if self.hover_idx.is_none() && self.hover_x.is_none() && self.pressed_idx.is_none() {
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt).is_err() } {
            return;
        }
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let (surf_w, surf_h) = cx.size();
        let lx = (pt.x - ox) as f32 / s;
        let ly = (pt.y - oy) as f32 / s;
        let inside = lx >= 0.0 && ly >= 0.0 && lx <= surf_w && ly <= surf_h && self.hit_surface(surf_w, surf_h, lx, ly);
        let on_preview = self.preview.as_ref().map(|p| p.is_mouse_inside()).unwrap_or(false);
        if inside || on_preview {
            return;
        }
        self.hover_x = None;
        self.hover_idx = None;
        self.pressed_idx = None;
        cx.kill_timer(TIMER_PREVIEW_SHOW);
        if self.preview.as_ref().map(|p| p.is_visible()).unwrap_or(false) {
            cx.set_timer(TIMER_PREVIEW_HIDE, 160);
        }
        if self.update_magnification_targets(surf_w) {
            cx.animate();
        }
        self.sync_geometry(cx);
        cx.invalidate();
    }

    fn show_preview_for_hovered(&mut self, cx: &Ctx) {
        let Some(idx) = self.preview_target_idx else { return };
        if self.hover_idx != Some(idx) {
            return;
        }
        if self.menu.as_ref().map(|m| m.is_visible()).unwrap_or(false) {
            return;
        }
        let Some(slot) = self.slots.get(idx) else { return };
        let SlotKind::App { key, display_name, windows, .. } = &slot.kind else { return };
        if windows.is_empty() || Self::kaa_window_state(key, display_name).is_some() {
            return;
        }

        let (surf_w, _) = cx.size();
        let layout = self.compute_layout(surf_w);
        let Some(ls) = layout.slots.get(idx) else { return };
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let anchor_x = ox + (ls.cx * s).round() as i32;
        let anchor_bottom = oy + (ls.y * s).round() as i32;

        if let Some(prev) = &mut self.preview {
            prev.show(key, windows, anchor_x, anchor_bottom);
        }
    }
}

impl View for DockView {
    fn paint(&mut self, p: &mut Painter) {
        if !self.pending_raw.is_empty() {
            // Keep decoded icon cache tight at 64 entries to minimize GPU/RAM footprint.
            if self.bitmaps.len() > 64 {
                let keep: HashSet<String> = self.slots.iter().filter_map(|s| s.icon_key()).collect();
                self.bitmaps.retain(|k, _| keep.contains(k));
                self.requested_icons.retain(|k| keep.contains(k));
            }
            let drained: Vec<(String, Option<Icon>)> = self.pending_raw.drain().collect();
            for (key, icon_opt) in drained {
                let bmp = icon_opt.and_then(|ic| gfx::bitmap_from_bgra(p.ctx, ic.width, ic.height, &ic.pixels).ok());
                self.bitmaps.insert(key, bmp);
            }
        }

        if self.is_fully_hidden() {
            return;
        }

        let vis_alpha = (1.0 - self.hide_spring.value.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let layout = self.compute_layout(p.width);

        // 1. Soft floating elevation shadow behind the Liquid Glass capsule.
        p.draw_soft_shadow(layout.pill, PILL_RADIUS, 9.0, 4.0, vis_alpha);

        // 2. Authentic iOS 26 / macOS Tahoe Crystal Liquid Glass capsule surface.
        p.draw_liquid_glass(layout.pill, PILL_RADIUS, vis_alpha, 0.22);

        // 3. Slots (app icons, faded glass dividers, Recycle Bin).
        for ls in &layout.slots {
            let slot = &self.slots[ls.index];
            match &slot.kind {
                SlotKind::Launchpad => {
                    let pressed = self.pressed_idx == Some(ls.index);
                    let inset = if pressed { ls.w * 0.06 } else { 0.0 };
                    let r = Rect::new(ls.x + inset, ls.y + inset, ls.w - inset * 2.0, ls.h - inset * 2.0);
                    draw_launchpad_icon(p, r, pressed, vis_alpha);
                }
                SlotKind::Separator => {
                    let sx = ls.cx;
                    p.line_grad(
                        sx,
                        ls.y,
                        sx,
                        ls.y + ls.h,
                        1.0,
                        &[
                            (0.0, Color::WHITE.alpha(0.0)),
                            (0.25, Color::WHITE.alpha(0.28 * vis_alpha)),
                            (0.75, Color::WHITE.alpha(0.28 * vis_alpha)),
                            (1.0, Color::WHITE.alpha(0.0)),
                        ],
                    );
                }
                SlotKind::App { key, display_name, windows, is_foreground, .. } => {
                    let pressed = self.pressed_idx == Some(ls.index);
                    let inset = if pressed { ls.w * 0.06 } else { 0.0 };
                    let r = Rect::new(ls.x + inset, ls.y + inset, ls.w - inset * 2.0, ls.h - inset * 2.0);
                    let kaa_state = Self::kaa_window_state(key, display_name);
                    if kaa_state.is_some() && is_explorer_slot(key, display_name) {
                        draw_finder_icon(p, r, pressed, vis_alpha);
                    } else if kaa_state.is_some() {
                        draw_settings_icon(p, r, pressed, vis_alpha);
                    } else {
                        draw_icon(p, self.bitmaps.get(key).and_then(|b| b.as_ref()), r, display_name, pressed, vis_alpha);
                    }

                    // Iconic macOS luminous white running dot beneath open apps. Slots that
                    // stand for kaa's Finder / Settings follow those windows instead.
                    let (running, is_foreground) = match kaa_state {
                        Some((open, fg)) => (open, fg),
                        None => (!windows.is_empty(), *is_foreground),
                    };
                    let is_foreground = &is_foreground;
                    if running {
                        let dot_y = layout.pill.bottom() - 4.3;
                        let halo_a = if *is_foreground { 0.30 } else { 0.16 };
                        let core_a = if *is_foreground { 0.96 } else { 0.72 };
                        p.fill_circle(ls.cx, dot_y, 3.8, Color::WHITE.alpha(halo_a * vis_alpha));
                        p.fill_circle(ls.cx, dot_y, 2.0, Color::WHITE.alpha(core_a * vis_alpha));
                    }
                }
                SlotKind::RecycleBin { empty } => {
                    let key = if *empty { KEY_RECYCLE_EMPTY } else { KEY_RECYCLE_FULL };
                    let pressed = self.pressed_idx == Some(ls.index);
                    let inset = if pressed { ls.w * 0.06 } else { 0.0 };
                    let r = Rect::new(ls.x + inset, ls.y + inset, ls.w - inset * 2.0, ls.h - inset * 2.0);
                    draw_icon(p, self.bitmaps.get(key).and_then(|b| b.as_ref()), r, "Recycle Bin", pressed, vis_alpha);
                }
            }
        }

        // 4. Floating macOS Liquid Glass tooltip with downward pointer caret.
        if let Some((tr, cx_tip, text)) = &layout.tooltip {
            p.draw_soft_shadow(*tr, 10.0, 5.0, 2.0, vis_alpha);
            p.fill_rrect(*tr, 10.0, Color::hexa(0x161A26, 0.86 * vis_alpha));
            p.stroke_rrect_grad(
                *tr,
                10.0,
                1.0,
                (tr.x, tr.y),
                (tr.x, tr.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.38 * vis_alpha)),
                    (1.0, Color::WHITE.alpha(0.14 * vis_alpha)),
                ],
            );
            let caret_x = cx_tip.clamp(tr.x + 12.0, tr.right() - 12.0);
            p.fill_down_caret(caret_x, tr.bottom() - 0.5, 5.5, 5.0, Color::hexa(0x161A26, 0.86 * vis_alpha));
            p.text(text, *tr, Font::display_medium(12.0), Color::WHITE.alpha(0.96 * vis_alpha), Align::Center);
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                if self.is_fully_hidden() {
                    self.edge_revealed = true;
                    self.hide_spring.set(0.0);
                    cx.animate();
                    self.sync_geometry(cx);
                    cx.invalidate();
                    return;
                }

                let (surf_w, _) = cx.size();
                let layout = self.compute_layout(surf_w);
                let in_dock_band = *x >= layout.pill.x - 6.0
                    && *x <= layout.pill.right() + 6.0
                    && *y >= layout.min_top - 6.0
                    && *y <= layout.pill.bottom() + 6.0;
                let new_hover = self.hit_slot(surf_w, *x, *y);
                let prev_hover = self.hover_idx;
                // Keep hover_x continuous across separators & gaps inside the pill so icons
                // glide smoothly like macOS instead of collapsing and re-popping!
                self.hover_x = if in_dock_band { Some(*x) } else { None };
                self.hover_idx = new_hover;
                cx.kill_timer(TIMER_PREVIEW_HIDE);

                if new_hover != prev_hover {
                    cx.kill_timer(TIMER_PREVIEW_SHOW);
                    self.preview_target_idx = new_hover;
                    if let Some(idx) = new_hover {
                        if let Some(SlotKind::App { key, display_name, windows, .. }) = self.slots.get(idx).map(|s| &s.kind) {
                            if !windows.is_empty() && Self::kaa_window_state(key, display_name).is_none() {
                                let already_open = self.preview.as_ref().map(|p| p.is_visible()).unwrap_or(false);
                                if already_open {
                                    self.show_preview_for_hovered(cx);
                                } else {
                                    cx.set_timer(TIMER_PREVIEW_SHOW, 500);
                                }
                            } else if let Some(p) = &mut self.preview {
                                p.hide();
                            }
                        } else if let Some(p) = &mut self.preview {
                            p.hide();
                        }
                    } else if let Some(p) = &mut self.preview {
                        if !p.is_mouse_inside() {
                            cx.set_timer(TIMER_PREVIEW_HIDE, 150);
                        }
                    }
                }

                if self.update_magnification_targets(surf_w) {
                    cx.animate();
                }
                self.sync_geometry(cx);
                cx.invalidate();
            }
            Event::MouseLeave => {
                let (surf_w, _) = cx.size();
                self.hover_x = None;
                self.hover_idx = None;
                self.pressed_idx = None;
                cx.kill_timer(TIMER_PREVIEW_SHOW);
                if self.preview.as_ref().map(|p| p.is_visible()).unwrap_or(false) {
                    cx.set_timer(TIMER_PREVIEW_HIDE, 160);
                }
                if self.update_magnification_targets(surf_w) {
                    cx.animate();
                }
                self.sync_geometry(cx);
                cx.invalidate();
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                let (surf_w, _) = cx.size();
                self.pressed_idx = self.hit_slot(surf_w, *x, *y);
                cx.invalidate();
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let (surf_w, _) = cx.size();
                let hit = self.hit_slot(surf_w, *x, *y);
                let pressed = self.pressed_idx.take();
                if let Some(idx) = hit {
                    if Some(idx) == pressed {
                        self.handle_left_click(cx, idx);
                    }
                }
                cx.invalidate();
            }
            Event::MouseUp { x, y, button: Button::Right } => {
                let (surf_w, _) = cx.size();
                if let Some(idx) = self.hit_slot(surf_w, *x, *y) {
                    self.handle_right_click(cx, idx);
                }
            }
            Event::Tick { dt } => {
                let mut any_moving = false;
                if !self.hide_spring.settled() {
                    self.hide_spring.step(*dt);
                    if !self.hide_spring.settled() {
                        any_moving = true;
                    }
                }
                for slot in &mut self.slots {
                    if slot.is_interactive() {
                        slot.size.step(*dt);
                        if !slot.size.settled() {
                            any_moving = true;
                        }
                    }
                    if slot.bounce_rem > 0.0 {
                        slot.bounce_rem = (slot.bounce_rem - *dt).max(0.0);
                        if slot.bounce_rem > 0.0 {
                            any_moving = true;
                        }
                    }
                }
                self.sync_geometry(cx);
                cx.invalidate();
                if !any_moving {
                    cx.stop_animating();
                }
            }
            Event::Timer(TIMER_REFRESH) | Event::Timer(TIMER_REFRESH_FOLLOWUP) => {
                let is_primary = matches!(ev, Event::Timer(TIMER_REFRESH));
                cx.kill_timer(if is_primary { TIMER_REFRESH } else { TIMER_REFRESH_FOLLOWUP });
                self.rebuild_slots();
                self.request_missing_icons(cx.scale());
                let (surf_w, _) = cx.size();
                if self.update_magnification_targets(surf_w) {
                    cx.animate();
                }
                self.refresh_window_overlap(cx);
                self.update_autohide_state(cx);
                self.sync_geometry(cx);
                cx.invalidate();
            }
            Event::Timer(TIMER_CURSOR_POLL) => {
                self.clear_stuck_hover(cx);
                self.update_autohide_state(cx);
                self.sync_click_through(cx);
            }
            Event::Timer(TIMER_OVERLAP_CHECK) => {
                if self.hover_idx.is_none() {
                    self.refresh_window_overlap(cx);
                    self.update_autohide_state(cx);
                }
            }
            Event::Timer(TIMER_TASKBAR_WATCHDOG) => {
                self.taskbar.enforce_hidden();
            }
            Event::Timer(TIMER_GENIE_PRECAP) => {
                cx.kill_timer(TIMER_GENIE_PRECAP);
                if let Some(g) = &self.genie {
                    g.expire_precapture();
                }
            }
            Event::Timer(TIMER_PREVIEW_SHOW) => {
                cx.kill_timer(TIMER_PREVIEW_SHOW);
                self.show_preview_for_hovered(cx);
                cx.invalidate();
            }
            Event::Timer(TIMER_PREVIEW_HIDE) => {
                cx.kill_timer(TIMER_PREVIEW_HIDE);
                let on_preview = self.preview.as_ref().map(|p| p.is_mouse_inside()).unwrap_or(false);
                if self.hover_idx.is_none() && !on_preview {
                    if let Some(p) = &mut self.preview {
                        p.hide();
                    }
                }
            }
            Event::Timer(TIMER_RECYCLE_BIN) => {
                let empty = apps::recycle_bin_is_empty();
                if empty != self.recycle_empty {
                    self.recycle_empty = empty;
                    for s in &mut self.slots {
                        if let SlotKind::RecycleBin { empty: e } = &mut s.kind {
                            *e = empty;
                        }
                    }
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::ClosePopups { .. }) => {
                if let Some(p) = &mut self.preview {
                    p.hide();
                }
                cx.kill_timer(TIMER_PREVIEW_SHOW);
            }
            Event::App(AppEvent::GraphicsReset) => {
                self.bitmaps.clear();
                self.requested_icons.clear();
                self.request_missing_icons(cx.scale());
                cx.invalidate();
            }
            Event::App(AppEvent::ConfigChanged) => {
                let next = crate::config::current().dock;
                self.cfg.auto_hide = next.auto_hide;
                self.cfg.hide_taskbar = next.hide_taskbar;
                self.taskbar.set_enabled(next.hide_taskbar);

                // Pins edited elsewhere (or written by us through config::update) arrive here;
                // only rebuild when the list really differs from what the dock shows.
                if next.pinned != self.pinned_raw() {
                    self.pinned = next.pinned.iter().map(|s| apps::resolve_pinned(s)).collect();
                    self.cfg.pinned = next.pinned.clone();
                    self.rebuild_slots();
                    self.request_missing_icons(cx.scale());
                }

                let new_base = next.icon_size.clamp(32.0, 64.0);
                let new_mag = next.magnified_size.max(new_base).clamp(new_base, 84.0);
                if (new_base - self.cfg_icon_base).abs() > 0.2 || (new_mag - self.cfg_icon_mag).abs() > 0.2 {
                    self.cfg_icon_base = new_base;
                    self.cfg_icon_mag = new_mag;
                    self.icon_base = new_base;
                    self.icon_mag = new_mag;
                    self.pill_h = new_base + 16.0;
                    self.surface_h = new_mag + 84.0;
                    for slot in &mut self.slots {
                        if slot.is_interactive() {
                            slot.size.set(new_base);
                        }
                    }
                    self.refit_icons();
                    let mon = monitor::primary();
                    let s = mon.scale;
                    let surf_w_px = mon.width();
                    let surf_h_px = (self.surface_h * s).round() as i32;
                    let surf_x_px = mon.rect.left;
                    let surf_y_px = mon.rect.bottom - surf_h_px;
                    self.glass.set_bounds_px(surf_x_px, surf_y_px, surf_w_px, surf_h_px);
                    cx.set_bounds_px(surf_x_px, surf_y_px, surf_w_px, surf_h_px);
                    self.last_glass_px = (0, 0, 0, 0);
                    cx.animate();
                }
                self.update_autohide_state(cx);
                self.sync_geometry(cx);
                cx.invalidate();
            }
            Event::App(AppEvent::ThemeChanged) => {
                cx.invalidate();
            }
            Event::App(AppEvent::StatusChanged) => {
                // Finder / Settings open, minimise and close post StatusChanged: repaint the
                // running dots only when their state actually changed.
                let sig = self.kaa_dot_signature();
                if sig != self.last_kaa_sig {
                    self.last_kaa_sig = sig;
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                let mon = monitor::primary();
                let s = mon.scale;
                let surf_w_px = mon.width();
                let surf_h_px = (self.surface_h * s).round() as i32;
                let surf_x_px = mon.rect.left;
                let surf_y_px = mon.rect.bottom - surf_h_px;
                self.glass.set_bounds_px(surf_x_px, surf_y_px, surf_w_px, surf_h_px);
                cx.set_bounds_px(surf_x_px, surf_y_px, surf_w_px, surf_h_px);
                // Force the clip (offset, size and corner radius for the new scale) to be re-sent.
                self.last_glass_px = (0, 0, 0, 0);
                self.last_glass_radius = 0.0;
                self.refit_icons();
                self.sync_geometry(cx);
                cx.animate();
                cx.invalidate();
            }
            Event::Resized => {
                self.sync_geometry(cx);
                cx.invalidate();
            }
            Event::Raw { msg, wparam, lparam } => {
                let m = *msg;
                if m == WM_NCHITTEST {
                    let sx = (*lparam & 0xffff) as u16 as i16 as i32;
                    let sy = ((*lparam >> 16) & 0xffff) as u16 as i16 as i32;
                    let (ox, oy) = cx.screen_origin();
                    let s = cx.scale();
                    let (surf_w, surf_h) = cx.size();
                    let lx = (sx - ox) as f32 / s;
                    let ly = (sy - oy) as f32 / s;
                    let hit = if self.hit_surface(surf_w, surf_h, lx, ly) {
                        HTCLIENT as isize
                    } else {
                        HTTRANSPARENT as isize
                    };
                    cx.result(LRESULT(hit));
                } else if m == WM_DOCK_GENIE_MIN {
                    let target = HWND(*wparam as *mut _);
                    let (dx, dy) = self.genie_target_px(cx, target);
                    if let Some(g) = &self.genie {
                        g.minimize(target, dx, dy);
                    } else {
                        apps::minimize_window(target);
                    }
                    cx.set_timer(TIMER_REFRESH, 40);
                } else if m == WM_DOCK_GENIE_PRECAP {
                    let target = HWND(*wparam as *mut _);
                    if let (Some(g), true) = (&self.genie, press_is_min_button(target)) {
                        g.precapture(target);
                        cx.set_timer(TIMER_GENIE_PRECAP, 900);
                    }
                } else if m == WM_DOCK_INIT {
                    self.init_subsystems(cx, *wparam as u32);
                } else if m == WM_DOCK_ICON {
                    if let Some(loader) = &self.loader {
                        let items = loader.drain();
                        let mut changed = false;
                        for loaded in items {
                            self.pending_raw.insert(loaded.key.clone(), loaded.icon);
                            if let Some(name) = loaded.name {
                                self.custom_names.insert(loaded.key.clone(), name.clone());
                                for slot in &mut self.slots {
                                    if let SlotKind::App { key, display_name, .. } = &mut slot.kind {
                                        if *key == loaded.key {
                                            *display_name = name.clone();
                                        }
                                    }
                                }
                            }
                            changed = true;
                        }
                        if changed {
                            cx.invalidate();
                        }
                    }
                } else if m == WM_DOCK_WINDOWS {
                    if *wparam as u32 == EVENT_SYSTEM_MINIMIZESTART && *lparam != 0 {
                        let target = HWND(*lparam as *mut _);
                        let (dx, dy) = self.genie_target_px(cx, target);
                        if let Some(g) = &self.genie {
                            g.on_external_minimize(target, dx, dy);
                        }
                    }
                    cx.set_timer(TIMER_REFRESH, 60);
                    // Follow-up pass catches UWP apps whose CoreWindow/AUMID attaches ~200ms after uncloak.
                    cx.set_timer(TIMER_REFRESH_FOLLOWUP, 320);
                } else if m == WM_DOCK_MENU_ACTION {
                    let act = self.menu.as_ref().and_then(|m| m.take_action());
                    if let Some(a) = act {
                        self.execute_menu_action(cx, a);
                    }
                } else if m == WM_DOCK_PREVIEW_LEAVE {
                    if self.hover_idx.is_none() {
                        cx.set_timer(TIMER_PREVIEW_HIDE, 140);
                    }
                } else if self.shell_msg != 0 && m == self.shell_msg {
                    let code = *wparam as u32;
                    let target = HWND(*lparam as *mut _);
                    if code == HSHELL_FLASH {
                        self.trigger_bounce_for_hwnd(cx, target);
                    } else if matches!(
                        code,
                        HSHELL_WINDOWCREATED
                            | HSHELL_WINDOWDESTROYED
                            | HSHELL_WINDOWACTIVATED
                            | HSHELL_RUDEAPPACTIVATED
                    ) {
                        cx.set_timer(TIMER_REFRESH, 60);
                    }
                } else if self.taskbar_created_msg != 0 && m == self.taskbar_created_msg {
                    self.taskbar.hide();
                }
            }
            _ => {}
        }
    }
}

fn is_explorer_slot(key: &str, display_name: &str) -> bool {
    display_name.eq_ignore_ascii_case("File Explorer")
        || display_name.eq_ignore_ascii_case("Finder")
        || key.to_ascii_lowercase().contains("explorer")
}

fn is_settings_slot(key: &str, display_name: &str) -> bool {
    let kl = key.to_ascii_lowercase();
    display_name.eq_ignore_ascii_case("Settings")
        || display_name.eq_ignore_ascii_case("System Settings")
        || kl.contains("immersivecontrolpanel")
        || kl.contains("ms-settings")
}

/// Iconic macOS System Settings brushed-metallic anodized silver gear squircle dock icon!
fn draw_settings_icon(p: &mut Painter, r: Rect, pressed: bool, vis_alpha: f32) {
    let opacity = (if pressed { 0.80 } else { 1.0 }) * vis_alpha;
    let rad = r.w * 0.23;

    // Soft ambient shadow under the icon
    let shadow_r = Rect::new(r.x + r.w * 0.14, r.bottom() - 3.5, r.w * 0.72, 5.5);
    p.fill_rrect(shadow_r, 3.0, Color::BLACK.alpha(0.30 * opacity));

    // Brushed metallic Apple aluminum squircle base
    p.fill_rrect_grad(
        r,
        rad,
        (r.x, r.y),
        (r.x, r.bottom()),
        &[
            (0.0, Color::hex(0xE6EAF2).alpha(opacity)),
            (0.45, Color::hex(0xB8C0CE).alpha(opacity)),
            (1.0, Color::hex(0x7D8596).alpha(opacity)),
        ],
    );
    p.stroke_rrect(r, rad, 0.9, Color::WHITE.alpha(0.68 * opacity));

    // Recessed dark anodized circular well
    let cx = r.cx();
    let cy = r.cy();
    let well_r = r.w * 0.37;
    p.fill_circle(cx, cy, well_r, Color::hex(0x2B303B).alpha(0.92 * opacity));
    p.stroke_circle(cx, cy, well_r, 0.9, Color::WHITE.alpha(0.26 * opacity));

    // 12 precision radial gear teeth
    let tooth_inner = r.w * 0.21;
    let tooth_outer = r.w * 0.335;
    let tooth_w = (r.w * 0.068).max(2.0);
    for i in 0..12 {
        let ang = (i as f32) * (PI * 2.0 / 12.0);
        let (s, c) = ang.sin_cos();
        let shade = if s < 0.0 { Color::hex(0xEEF2FA) } else { Color::hex(0xB7C0CE) };
        p.line(
            cx + c * tooth_inner,
            cy + s * tooth_inner,
            cx + c * tooth_outer,
            cy + s * tooth_outer,
            tooth_w,
            shade.alpha(opacity),
        );
    }

    // Outer metallic gear ring + dark recessed groove + inner machined hub
    let ring_r = r.w * 0.255;
    p.fill_circle(cx, cy, ring_r, Color::hex(0xDCE2EE).alpha(opacity));
    p.stroke_circle(cx, cy, ring_r, 1.0, Color::WHITE.alpha(0.55 * opacity));
    p.stroke_circle(cx, cy, r.w * 0.195, (r.w * 0.042).max(1.4), Color::hex(0x3B4150).alpha(0.90 * opacity));

    // Three inner radial spokes (authentic macOS gear wheel)
    let spoke_w = (r.w * 0.048).max(1.5);
    for i in 0..3 {
        let ang = (i as f32) * (PI * 2.0 / 3.0) - PI * 0.5;
        let (s, c) = ang.sin_cos();
        p.line(
            cx + c * (r.w * 0.07),
            cy + s * (r.w * 0.07),
            cx + c * (r.w * 0.21),
            cy + s * (r.w * 0.21),
            spoke_w,
            Color::hex(0xC5CDDC).alpha(opacity),
        );
    }

    // Center axle bore
    p.fill_circle(cx, cy, r.w * 0.095, Color::hex(0x282D38).alpha(opacity));
    p.stroke_circle(cx, cy, r.w * 0.095, 0.9, Color::hex(0xE8ECF4).alpha(0.85 * opacity));
}

/// Iconic macOS Finder blue/white two-tone smiling face squircle dock icon!
fn draw_finder_icon(p: &mut Painter, r: Rect, pressed: bool, vis_alpha: f32) {
    let opacity = (if pressed { 0.80 } else { 1.0 }) * vis_alpha;
    let rad = r.w * 0.23;

    let shadow_r = Rect::new(r.x + r.w * 0.14, r.bottom() - 3.5, r.w * 0.72, 5.5);
    p.fill_rrect(shadow_r, 3.0, Color::BLACK.alpha(0.30 * opacity));

    p.fill_rrect_grad(
        r,
        rad,
        (r.x, r.y),
        (r.x, r.bottom()),
        &[(0.0, Color::hex(0x36A8FF).alpha(opacity)), (1.0, Color::hex(0x0A68F0).alpha(opacity))],
    );
    if p.push_rrect_clip(r, rad) {
        let right_half = Rect::new(r.x + r.w * 0.48, r.y, r.w * 0.56, r.h);
        p.fill_rrect_grad(
            right_half,
            r.w * 0.14,
            (right_half.x, right_half.y),
            (right_half.x, right_half.bottom()),
            &[(0.0, Color::hex(0xF6F9FF).alpha(0.98 * opacity)), (1.0, Color::hex(0xD8E4F8).alpha(0.96 * opacity))],
        );
        p.pop_rrect_clip();
    }
    p.stroke_rrect(r, rad, 0.9, Color::WHITE.alpha(0.55 * opacity));

    let ink = Color::hex(0x162440).alpha(0.88 * opacity);
    let eye_y = r.y + r.h * 0.36;
    let eye_h = (r.h * 0.13).max(3.0);
    let eye_w = (r.w * 0.065).max(2.0);
    p.fill_rrect(Rect::new(r.x + r.w * 0.26, eye_y, eye_w, eye_h), eye_w / 2.0, ink);
    p.fill_rrect(Rect::new(r.x + r.w * 0.67, eye_y, eye_w, eye_h), eye_w / 2.0, ink);

    let mid_x = r.x + r.w * 0.50;
    p.line(mid_x, r.y + r.h * 0.28, mid_x - r.w * 0.04, r.y + r.h * 0.56, (r.w * 0.045).max(1.4), ink);
    p.line(mid_x - r.w * 0.04, r.y + r.h * 0.56, mid_x + r.w * 0.04, r.y + r.h * 0.56, (r.w * 0.045).max(1.4), ink);

    let sy = r.y + r.h * 0.68;
    let sw = (r.w * 0.05).max(1.6);
    p.line(r.x + r.w * 0.27, sy, r.x + r.w * 0.42, sy + r.h * 0.075, sw, ink);
    p.line(r.x + r.w * 0.42, sy + r.h * 0.075, r.x + r.w * 0.58, sy + r.h * 0.075, sw, ink);
    p.line(r.x + r.w * 0.58, sy + r.h * 0.075, r.x + r.w * 0.73, sy, sw, ink);
}

/// Crisp hand-drawn macOS Launchpad / Tahoe Apps squircle icon (3x3 vibrant Apple grid).
fn draw_launchpad_icon(p: &mut Painter, r: Rect, pressed: bool, vis_alpha: f32) {
    let opacity = (if pressed { 0.80 } else { 1.0 }) * vis_alpha;
    let rad = r.w * 0.23;

    // Soft ambient shadow under the icon
    let shadow_r = Rect::new(r.x + r.w * 0.14, r.bottom() - 3.5, r.w * 0.72, 5.5);
    p.fill_rrect(shadow_r, 3.0, Color::BLACK.alpha(0.30 * opacity));

    // Metallic Apple silver-slate frosted squircle base
    p.fill_rrect_grad(
        r,
        rad,
        (r.x, r.y),
        (r.x, r.bottom()),
        &[
            (0.0, Color::hexa(0xE8EEF8, 0.94 * opacity)),
            (0.5, Color::hexa(0xC9D3E4, 0.92 * opacity)),
            (1.0, Color::hexa(0x9BA6BC, 0.92 * opacity)),
        ],
    );
    p.stroke_rrect(r, rad, 0.9, Color::WHITE.alpha(0.65 * opacity));

    // 3x3 colorful macOS app tiles inside (iconic Launchpad mosaic!)
    const TILES: [u32; 9] = [
        0xFF5F57, 0xFF9F0A, 0xFFD60A,
        0x30D158, 0x32ADE6, 0x0A84FF,
        0x5E5CE6, 0xBF5AF2, 0xFF375F,
    ];
    let pad = r.w * 0.18;
    let gap = r.w * 0.065;
    let inner = r.w - pad * 2.0;
    let cell = (inner - gap * 2.0) / 3.0;
    let cell_r = (cell * 0.28).max(1.5);
    for idx in 0..9 {
        let col = (idx % 3) as f32;
        let row = (idx / 3) as f32;
        let tr = Rect::new(
            r.x + pad + col * (cell + gap),
            r.y + pad + row * (cell + gap),
            cell,
            cell,
        );
        p.fill_rrect(tr, cell_r, Color::hex(TILES[idx]).alpha(opacity));
    }
}

fn draw_icon(p: &mut Painter, bmp: Option<&ID2D1Bitmap1>, r: Rect, label: &str, pressed: bool, vis_alpha: f32) {
    let opacity = (if pressed { 0.80 } else { 1.0 }) * vis_alpha;
    // Soft ambient shadow under the app icon so it floats cleanly above the glass shelf.
    let shadow_r = Rect::new(r.x + r.w * 0.14, r.bottom() - 3.5, r.w * 0.72, 5.5);
    p.fill_rrect(shadow_r, 3.0, Color::BLACK.alpha(0.28 * opacity));

    if let Some(b) = bmp {
        // Rounded macOS corners are pre-baked on the worker thread (zero GPU layer switches!).
        p.image(b, r, opacity);
    } else {
        p.fill_rrect(r, r.w * 0.24, Color::hexa(0x2B3042, 0.85 * opacity));
        p.stroke_rrect(r, r.w * 0.24, 1.0, Color::WHITE.alpha(0.22 * opacity));
        let ch = label.chars().next().unwrap_or('?').to_ascii_uppercase().to_string();
        p.text(&ch, r, Font::bold((r.w * 0.42).clamp(14.0, 26.0)), Color::WHITE.alpha(opacity), Align::Center);
    }
}

/// Ask the window what is under the cursor so a press on its maximize / close button
/// (which sit right next to `_`) does not pre-capture and swallow their DWM animations.
/// Apps that draw their own caption buttons answer `HTCLIENT`/`HTCAPTION`, so only an
/// explicit max/close/help answer is rejected.
fn press_is_min_button(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HTCLOSE, HTHELP, HTMAXBUTTON, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NCHITTEST,
    };
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() {
            return true;
        }
        let lp = ((pt.y as u16 as u32) << 16 | pt.x as u16 as u32) as isize;
        let mut res = 0usize;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_NCHITTEST,
            WPARAM(0),
            LPARAM(lp),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            30,
            Some(&mut res),
        );
        if ok.0 == 0 {
            return true;
        }
        let hit = res as u32;
        !(hit == HTMAXBUTTON || hit == HTCLOSE || hit == HTHELP)
    }
}
