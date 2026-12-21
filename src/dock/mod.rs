//! macOS-style bottom dock: acrylic Glass pill, magnified icons with spring
//! physics, bounce on launch/flash, live DWM hover previews, right-click menu,
//! Recycle Bin, bottom appbar and Windows taskbar hiding.

mod menu;
mod preview;
mod taskbar;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;
use std::rc::Rc;

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, SetWindowRgn, RGN_OR};
use windows::Win32::UI::Shell::{SIID_RECYCLER, SIID_RECYCLERFULL};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SetTimer, HSHELL_WINDOWACTIVATED, HSHELL_WINDOWCREATED, HSHELL_WINDOWDESTROYED, WM_APP,
};

const HSHELL_RUDEAPPACTIVATED: u32 = 0x8004;
const HSHELL_FLASH: u32 = 0x8006;

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::config::DockConfig;
use crate::gfx::{self, Align, Font, Painter, Rect};
use crate::glass::Glass;
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, AppWindow, LaunchTarget, PinnedEntry, WindowWatcher};
use crate::sys::icons::{Icon, IconSource, Loader};
use crate::theme;

use self::menu::{DockMenu, MenuAction, MenuRow};
use self::preview::DockPreview;
use self::taskbar::TaskbarHider;

const WM_DOCK_ICON: u32 = WM_APP + 0x250;
const WM_DOCK_WINDOWS: u32 = WM_APP + 0x251;
const WM_DOCK_MENU_ACTION: u32 = WM_APP + 0x252;
const WM_DOCK_PREVIEW_LEAVE: u32 = WM_APP + 0x253;

const TIMER_REFRESH: usize = 10;
const TIMER_PREVIEW_SHOW: usize = 11;
const TIMER_PREVIEW_HIDE: usize = 12;
const TIMER_RECYCLE_BIN: usize = 13;

const PILL_RADIUS: f32 = 18.0;
const PILL_PAD_X: f32 = 12.0;
const ICON_GAP: f32 = 6.0;
const SEP_WIDTH: f32 = 14.0;
const BOTTOM_MARGIN: f32 = 6.0;
const MAG_NEIGHBOURS: f32 = 3.0;
const BOUNCE_DURATION: f32 = 0.90;

const KEY_RECYCLE_EMPTY: &str = "__recycle_empty__";
const KEY_RECYCLE_FULL: &str = "__recycle_full__";

pub struct DockHandle {
    pub surface: Surface,
    pub glass: Glass,
    appbar_hwnd: HWND,
    taskbar: Rc<TaskbarHider>,
    watcher: Rc<RefCell<Option<WindowWatcher>>>,
}

impl DockHandle {
    /// Called on exit: unhook watchers, remove appbar, and restore the Windows taskbar.
    pub fn shutdown(&self) {
        if let Some(mut w) = self.watcher.borrow_mut().take() {
            w.stop();
        }
        taskbar::unregister_appbar(self.appbar_hwnd);
        self.taskbar.restore();
    }
}

pub fn create(cfg: &DockConfig) -> Result<Option<DockHandle>> {
    let mon = monitor::primary();
    let s = mon.scale;

    let icon_base = cfg.icon_size.clamp(32.0, 72.0);
    let icon_mag = cfg.magnified_size.max(icon_base).clamp(icon_base, 112.0);
    let pill_h = icon_base + 18.0;
    let surface_h = icon_mag + 84.0;

    let surf_w_px = mon.width();
    let surf_h_px = (surface_h * s).round() as i32;
    let surf_x_px = mon.rect.left;
    let surf_y_px = mon.rect.bottom - surf_h_px;

    let pill_radius_px = (PILL_RADIUS * s).round() as i32;
    let init_pill_w_px = (260.0 * s).round() as i32;
    let init_pill_h_px = (pill_h * s).round() as i32;
    let init_pill_x_px = mon.rect.left + (mon.width() - init_pill_w_px) / 2;
    let init_pill_y_px = mon.rect.bottom - ((pill_h + BOTTOM_MARGIN) * s).round() as i32;

    let glass = Glass::create(theme::GLASS_TINT, pill_radius_px, init_pill_x_px, init_pill_y_px, init_pill_w_px, init_pill_h_px)?;
    let taskbar_hider = Rc::new(TaskbarHider::new(cfg.hide_taskbar));
    let watcher_slot: Rc<RefCell<Option<WindowWatcher>>> = Rc::new(RefCell::new(None));

    // Reserve a bottom appbar strip matching the resting dock height + bottom margin.
    let appbar_h_px = ((pill_h + BOTTOM_MARGIN * 2.0) * s).round() as i32;
    taskbar::register_bottom_appbar(glass.hwnd, mon.rect, appbar_h_px);

    let view = DockView::new(cfg.clone(), glass, taskbar_hider.clone(), icon_base, icon_mag, pill_h, surface_h);
    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: false, owner: Some(glass.hwnd) },
        surf_x_px,
        surf_y_px,
        surf_w_px,
        surf_h_px,
    )?;

    // Start background icon loader, window watcher, context menu, and hover preview bound to `surface.hwnd`.
    let watcher = WindowWatcher::start(surface.hwnd, WM_DOCK_WINDOWS);
    let shell_msg = watcher.shell_msg;
    *watcher_slot.borrow_mut() = Some(watcher);

    unsafe {
        // Hand the initialized subsystems to DockView via a startup message.
        let _ = PostMessageW(surface.hwnd, WM_DOCK_INIT, WPARAM(shell_msg as usize), LPARAM(0));
        SetTimer(surface.hwnd, TIMER_RECYCLE_BIN, 8000, None);
    }

    glass.show();
    surface.show(false);

    Ok(Some(DockHandle {
        surface,
        glass,
        appbar_hwnd: glass.hwnd,
        taskbar: taskbar_hider,
        watcher: watcher_slot,
    }))
}

const WM_DOCK_INIT: u32 = WM_APP + 0x254;

// ---------------------------------------------------------------- dock items & layout

#[derive(Clone)]
enum SlotKind {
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
            SlotKind::App { key, .. } => Some(key.clone()),
            SlotKind::RecycleBin { empty } => Some(if *empty { KEY_RECYCLE_EMPTY } else { KEY_RECYCLE_FULL }.into()),
            SlotKind::Separator => None,
        }
    }

    fn label(&self) -> Option<&str> {
        match &self.kind {
            SlotKind::App { display_name, .. } => Some(display_name.as_str()),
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
        phase.sin().abs() * 18.0 * decay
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
    tooltip: Option<(Rect, String)>,
    min_top: f32,
}

// ---------------------------------------------------------------- DockView

struct DockView {
    cfg: DockConfig,
    glass: Glass,
    taskbar: Rc<TaskbarHider>,
    icon_base: f32,
    icon_mag: f32,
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

    shell_msg: u32,
    taskbar_created_msg: u32,

    hover_x: Option<f32>,
    hover_idx: Option<usize>,
    pressed_idx: Option<usize>,
    preview_target_idx: Option<usize>,

    last_glass_px: (i32, i32, i32, i32),
    last_rgn_px: (i32, i32, i32, i32, i32, i32, i32, i32),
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
        let mut v = DockView {
            cfg,
            glass,
            taskbar,
            icon_base,
            icon_mag,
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
            shell_msg: 0,
            taskbar_created_msg: taskbar::taskbar_created_msg(),
            hover_x: None,
            hover_idx: None,
            pressed_idx: None,
            preview_target_idx: None,
            last_glass_px: (0, 0, 0, 0),
            last_rgn_px: (0, 0, 0, 0, 0, 0, 0, 0),
        };
        v.rebuild_slots();
        v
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
        self.request_missing_icons(cx.scale());
        self.sync_geometry(cx);
        cx.invalidate();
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
                SlotKind::Separator => {}
            }
        }
    }

    fn rebuild_slots(&mut self) {
        // Preserve existing spring & bounce state by key so animations don't glitch on window updates.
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
                .unwrap_or_else(|| (Spring::new(base), 0.0));
            Slot { kind, size, bounce_rem }
        };

        // 1. Pinned apps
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
        // Retain still-running keys in their existing order, then append newly opened apps.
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
    }

    /// Compute the layout in surface DIPs using current spring sizes.
    fn compute_layout(&self, surf_w: f32) -> DockLayout {
        // First compute resting centres (so magnification falloff doesn't oscillate as icons shift).
        let mut rest_total = 0.0f32;
        for (i, slot) in self.slots.iter().enumerate() {
            if i > 0 {
                rest_total += ICON_GAP;
            }
            rest_total += if slot.is_interactive() { self.icon_base } else { SEP_WIDTH };
        }
        let rest_start_x = (surf_w - rest_total) / 2.0;

        // Current dynamic total width.
        let mut dyn_total = 0.0f32;
        for (i, slot) in self.slots.iter().enumerate() {
            if i > 0 {
                dyn_total += ICON_GAP;
            }
            dyn_total += if slot.is_interactive() { slot.size.value } else { SEP_WIDTH };
        }

        let pill_w = (dyn_total + PILL_PAD_X * 2.0).min(surf_w - 16.0);
        let pill_x = (surf_w - pill_w) / 2.0;
        let pill_y = self.surface_h - BOTTOM_MARGIN - self.pill_h;
        let pill = Rect::new(pill_x, pill_y, pill_w, self.pill_h);

        let icon_bottom = pill.bottom() - 11.0;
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
                (pill.y + (pill.h - 32.0) / 2.0, 32.0)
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

        // Hover tooltip above the hovered icon (hidden when preview or menu is open).
        let show_tip = self.hover_idx.is_some()
            && !self.menu.as_ref().map(|m| m.is_visible()).unwrap_or(false)
            && !self.preview.as_ref().map(|p| p.is_visible()).unwrap_or(false);

        let tooltip = if show_tip {
            self.hover_idx.and_then(|idx| {
                let ls = layout_slots.get(idx)?;
                let label = self.slots.get(idx)?.label()?;
                let (tw, _) = gfx::measure(label, Font::medium(12.0));
                let bw = (tw + 20.0).clamp(48.0, 220.0);
                let bh = 24.0;
                let bx = (ls.cx - bw / 2.0).clamp(8.0, surf_w - bw - 8.0);
                let by = (ls.y - bh - 10.0).max(2.0);
                Some((Rect::new(bx, by, bw, bh), label.to_string()))
            })
        } else {
            None
        };

        DockLayout { pill, slots: layout_slots, tooltip, min_top }
    }

    fn update_magnification_targets(&mut self, surf_w: f32) -> bool {
        let layout = self.compute_layout(surf_w);
        let spread = (self.icon_base + ICON_GAP) * MAG_NEIGHBOURS;
        let mut any_moving = false;

        for (slot, ls) in self.slots.iter_mut().zip(layout.slots.iter()) {
            if !slot.is_interactive() {
                continue;
            }
            let target = if let Some(hx) = self.hover_x {
                let dist = (hx - ls.base_cx).abs();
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
        let layout = self.compute_layout(surf_w);
        if y < layout.min_top - 4.0 || y > layout.pill.bottom() + 4.0 {
            return None;
        }
        for ls in &layout.slots {
            if !self.slots[ls.index].is_interactive() {
                continue;
            }
            let left = ls.x - ICON_GAP / 2.0;
            let right = ls.x + ls.w + ICON_GAP / 2.0;
            if x >= left && x <= right && y >= ls.y - 4.0 && y <= layout.pill.bottom() {
                return Some(ls.index);
            }
        }
        None
    }

    /// Sync the Glass pill bounds and the Surface's click-through window region.
    fn sync_geometry(&mut self, cx: &Ctx) {
        let (surf_w, _) = cx.size();
        let s = cx.scale();
        let (ox, oy) = cx.screen_origin();
        let layout = self.compute_layout(surf_w);

        // 1. Update Glass pill window bounds.
        let gx = ox + (layout.pill.x * s).round() as i32;
        let gy = oy + (layout.pill.y * s).round() as i32;
        let gw = (layout.pill.w * s).round() as i32;
        let gh = (layout.pill.h * s).round() as i32;
        let glass_px = (gx, gy, gw, gh);
        if glass_px != self.last_glass_px {
            self.last_glass_px = glass_px;
            self.glass.set_bounds_px(gx, gy, gw, gh);
        }

        // 2. Update Surface window region so transparent areas pass clicks through.
        let r_left = ((layout.pill.x - 2.0).max(0.0) * s).floor() as i32;
        let r_right = ((layout.pill.right() + 2.0) * s).ceil() as i32;
        let r_top = ((layout.min_top - 4.0).max(0.0) * s).floor() as i32;
        let r_bottom = ((layout.pill.bottom() + 2.0) * s).ceil() as i32;
        let (t_l, t_t, t_r, t_b) = if let Some((tr, _)) = &layout.tooltip {
            (
                ((tr.x - 2.0).max(0.0) * s).floor() as i32,
                ((tr.y - 2.0).max(0.0) * s).floor() as i32,
                ((tr.right() + 2.0) * s).ceil() as i32,
                ((tr.bottom() + 2.0) * s).ceil() as i32,
            )
        } else {
            (0, 0, 0, 0)
        };
        let rgn_key = (r_left, r_top, r_right, r_bottom, t_l, t_t, t_r, t_b);
        if rgn_key != self.last_rgn_px {
            self.last_rgn_px = rgn_key;
            unsafe {
                let rad = (PILL_RADIUS * s).round() as i32 * 2;
                let pill_l = (layout.pill.x * s).floor() as i32;
                let pill_t = (layout.pill.y * s).floor() as i32;
                let pill_r = (layout.pill.right() * s).ceil() as i32;
                let pill_b = (layout.pill.bottom() * s).ceil() as i32;
                let rgn = CreateRoundRectRgn(pill_l, pill_t, pill_r + 1, pill_b + 1, rad, rad);

                if r_top < pill_t {
                    let icons_rgn = CreateRectRgn(r_left, r_top, r_right + 1, pill_t + 8);
                    let _ = CombineRgn(rgn, rgn, icons_rgn, RGN_OR);
                    let _ = DeleteObject(icons_rgn);
                }
                if t_r > t_l && t_b > t_t {
                    let tip_rgn = CreateRectRgn(t_l, t_t, t_r + 1, t_b + 1);
                    let _ = CombineRgn(rgn, rgn, tip_rgn, RGN_OR);
                    let _ = DeleteObject(tip_rgn);
                }
                // SetWindowRgn takes ownership of `rgn`.
                SetWindowRgn(cx.hwnd(), rgn, true);
            }
        }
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
            SlotKind::RecycleBin { .. } => {
                apps::open_recycle_bin();
                self.trigger_bounce(cx, idx);
            }
            SlotKind::App { windows, launch, .. } => {
                if windows.is_empty() {
                    let target = launch.clone();
                    apps::launch(&target);
                    self.trigger_bounce(cx, idx);
                } else if windows.len() == 1 {
                    let w = &windows[0];
                    if w.is_foreground && !w.is_minimized {
                        apps::minimize_window(w.hwnd);
                    } else {
                        apps::activate_window(w.hwnd);
                    }
                } else {
                    // Cycle through windows if one is already foreground; else activate the first.
                    let fg_pos = windows.iter().position(|w| w.is_foreground);
                    let next = match fg_pos {
                        Some(p) => &windows[(p + 1) % windows.len()],
                        None => &windows[0],
                    };
                    apps::activate_window(next.hwnd);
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
            SlotKind::App { key, exe_path, windows, pinned, .. } => {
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
                if let Some(exe) = exe_path {
                    rows.push(MenuRow::Item {
                        label: "Show in File Explorer".into(),
                        icon: '\u{E8B7}',
                        action: MenuAction::ShowInExplorer(exe.clone()),
                        enabled: true,
                    });
                }
                rows.push(MenuRow::Item {
                    label: "New Window".into(),
                    icon: '\u{E8A7}',
                    action: MenuAction::NewWindow(key.clone()),
                    enabled: true,
                });
                if !windows.is_empty() {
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
            SlotKind::Separator => return,
        }

        if let Some(menu) = &self.menu {
            menu.show(rows, anchor_x, anchor_bottom);
            cx.invalidate();
        }
    }

    fn execute_menu_action(&mut self, cx: &mut Ctx, action: MenuAction) {
        match action {
            MenuAction::ActivateWindow(hwnd) => apps::activate_window(hwnd),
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
                let raw_list: Vec<String> = self.pinned.iter().map(|p| p.raw.clone()).collect();
                apps::save_pinned(&raw_list);
                self.rebuild_slots();
                self.request_missing_icons(cx.scale());
                self.sync_geometry(cx);
                cx.invalidate();
            }
            MenuAction::ShowInExplorer(path) => apps::show_in_explorer(&path),
            MenuAction::NewWindow(key) => {
                if let Some(idx) = self.slots.iter().position(|s| s.icon_key().as_deref() == Some(key.as_str())) {
                    if let SlotKind::App { launch, .. } = &self.slots[idx].kind {
                        let target = launch.clone();
                        apps::launch(&target);
                        self.trigger_bounce(cx, idx);
                    }
                }
            }
            MenuAction::QuitApp(key) => {
                if let Some(slot) = self.slots.iter().find(|s| s.icon_key().as_deref() == Some(key.as_str())) {
                    if let SlotKind::App { windows, .. } = &slot.kind {
                        for w in windows {
                            apps::close_window(w.hwnd);
                        }
                    }
                }
            }
            MenuAction::OpenRecycleBin => apps::open_recycle_bin(),
            MenuAction::EmptyRecycleBin => apps::empty_recycle_bin(cx.hwnd()),
        }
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
        let SlotKind::App { key, windows, .. } = &slot.kind else { return };
        if windows.is_empty() {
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
        // Lazily upload any newly decoded icons on the D2D device context.
        if !self.pending_raw.is_empty() {
            let drained: Vec<(String, Option<Icon>)> = self.pending_raw.drain().collect();
            for (key, icon_opt) in drained {
                let bmp = icon_opt.and_then(|ic| gfx::bitmap_from_bgra(p.ctx, ic.width, ic.height, &ic.pixels).ok());
                self.bitmaps.insert(key, bmp);
            }
        }

        let layout = self.compute_layout(p.width);

        // Glass pill border & subtle top specular highlight.
        p.stroke_rrect(layout.pill, PILL_RADIUS, 1.0, theme::TEXT.alpha(0.14));

        for ls in &layout.slots {
            let slot = &self.slots[ls.index];
            match &slot.kind {
                SlotKind::Separator => {
                    let sx = ls.cx;
                    p.line(sx, ls.y, sx, ls.y + ls.h, 1.2, theme::TEXT.alpha(0.18));
                }
                SlotKind::App { key, display_name, windows, is_foreground, .. } => {
                    let pressed = self.pressed_idx == Some(ls.index);
                    let inset = if pressed { ls.w * 0.06 } else { 0.0 };
                    let r = Rect::new(ls.x + inset, ls.y + inset, ls.w - inset * 2.0, ls.h - inset * 2.0);
                    draw_icon(p, self.bitmaps.get(key).and_then(|b| b.as_ref()), r, display_name, pressed);

                    // Running dot beneath icon.
                    if !windows.is_empty() {
                        let dot_y = layout.pill.bottom() - 5.5;
                        let dot_c = if *is_foreground { theme::ACCENT } else { theme::TEXT.alpha(0.65) };
                        let dot_r = if *is_foreground { 2.6 } else { 2.0 };
                        p.fill_circle(ls.cx, dot_y, dot_r, dot_c);
                    }
                }
                SlotKind::RecycleBin { empty } => {
                    let key = if *empty { KEY_RECYCLE_EMPTY } else { KEY_RECYCLE_FULL };
                    let pressed = self.pressed_idx == Some(ls.index);
                    let inset = if pressed { ls.w * 0.06 } else { 0.0 };
                    let r = Rect::new(ls.x + inset, ls.y + inset, ls.w - inset * 2.0, ls.h - inset * 2.0);
                    draw_icon(p, self.bitmaps.get(key).and_then(|b| b.as_ref()), r, "Recycle Bin", pressed);
                }
            }
        }

        // Hover tooltip pill above the hovered icon.
        if let Some((tr, text)) = &layout.tooltip {
            p.fill_rrect(*tr, 7.0, theme::CRUST.alpha(0.92));
            p.stroke_rrect(*tr, 7.0, 1.0, theme::TEXT.alpha(0.14));
            p.text(text, *tr, Font::medium(12.0), theme::TEXT, Align::Center);
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                let (surf_w, _) = cx.size();
                let new_hover = self.hit_slot(surf_w, *x, *y);
                let prev_hover = self.hover_idx;
                self.hover_x = if new_hover.is_some() { Some(*x) } else { None };
                self.hover_idx = new_hover;
                cx.kill_timer(TIMER_PREVIEW_HIDE);

                if new_hover != prev_hover {
                    cx.kill_timer(TIMER_PREVIEW_SHOW);
                    self.preview_target_idx = new_hover;
                    if let Some(idx) = new_hover {
                        if let Some(SlotKind::App { windows, .. }) = self.slots.get(idx).map(|s| &s.kind) {
                            if !windows.is_empty() {
                                // If preview is already visible for another app, switch right away; else wait 500 ms.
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
            Event::Timer(TIMER_REFRESH) => {
                cx.kill_timer(TIMER_REFRESH);
                self.rebuild_slots();
                self.request_missing_icons(cx.scale());
                let (surf_w, _) = cx.size();
                if self.update_magnification_targets(surf_w) {
                    cx.animate();
                }
                self.sync_geometry(cx);
                cx.invalidate();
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
            Event::Resized => {
                self.sync_geometry(cx);
                cx.invalidate();
            }
            Event::Raw { msg, wparam, lparam } => {
                let m = *msg;
                if m == WM_DOCK_INIT {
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
                    cx.set_timer(TIMER_REFRESH, 60);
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

fn draw_icon(p: &mut Painter, bmp: Option<&ID2D1Bitmap1>, r: Rect, label: &str, pressed: bool) {
    let opacity = if pressed { 0.80 } else { 1.0 };
    if let Some(b) = bmp {
        p.image(b, r, opacity);
    } else {
        // Clean rounded placeholder while loading or if an app has no icon.
        p.fill_rrect(r, r.w * 0.22, theme::SURFACE1.alpha(0.85 * opacity));
        p.stroke_rrect(r, r.w * 0.22, 1.0, theme::TEXT.alpha(0.14));
        let ch = label.chars().next().unwrap_or('?').to_ascii_uppercase().to_string();
        p.text(&ch, r, Font::bold((r.w * 0.42).clamp(14.0, 30.0)), theme::TEXT.alpha(opacity), Align::Center);
    }
}
