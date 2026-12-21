//! Hover live DWM window thumbnail previews above dock icons.
//!
//! DWM thumbnails are registered onto the `Glass` backdrop window so DWM
//! composites live window content directly, while the owned transparent
//! `Surface` draws card chrome, titles, hover frames, and handles clicks.

use std::cell::RefCell;
use std::rc::Rc;

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, PostMessageW};

use crate::app::AppEvent;
use crate::gfx::{Align, Font, Painter, Rect};
use crate::glass::Glass;
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, AppWindow};
use crate::theme;

const CARD_W: f32 = 196.0;
const CARD_H: f32 = 136.0;
const TITLE_H: f32 = 24.0;
const PAD: f32 = 10.0;
const GAP: f32 = 10.0;
const MAX_CARDS: usize = 5;

struct Card {
    hwnd: HWND,
    title: String,
    card_rect: Rect,
    thumb_rect: Rect,
    thumb_handle: isize,
}

struct PreviewState {
    cards: Vec<Card>,
    hover_card: Option<usize>,
    mouse_inside: bool,
    dock_hwnd: HWND,
    leave_msg: u32,
}

impl PreviewState {
    fn clear_thumbs(&mut self) {
        for c in &mut self.cards {
            if c.thumb_handle != 0 {
                unsafe {
                    let _ = DwmUnregisterThumbnail(c.thumb_handle);
                }
                c.thumb_handle = 0;
            }
        }
        self.cards.clear();
        self.hover_card = None;
    }
}

pub struct DockPreview {
    glass: Glass,
    surface: Surface,
    state: Rc<RefCell<PreviewState>>,
    pub app_key: Option<String>,
}

impl DockPreview {
    pub fn create(dock_hwnd: HWND, leave_msg: u32) -> Result<DockPreview> {
        let mon = monitor::primary();
        let radius_px = (12.0 * mon.scale).round() as i32;
        let glass = Glass::create(theme::GLASS_TINT, radius_px, 0, 0, 200, 140)?;
        let state = Rc::new(RefCell::new(PreviewState {
            cards: Vec::new(),
            hover_card: None,
            mouse_inside: false,
            dock_hwnd,
            leave_msg,
        }));
        let view = PreviewView { glass, state: state.clone() };
        let surface = Surface::create(
            Box::new(view),
            SurfaceOpts { topmost: true, activatable: false, owner: Some(glass.hwnd) },
            0,
            0,
            200,
            140,
        )?;
        Ok(DockPreview { glass, surface, state, app_key: None })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.surface.hwnd).as_bool() }
    }

    pub fn is_mouse_inside(&self) -> bool {
        self.state.borrow().mouse_inside
    }

    pub fn hide(&mut self) {
        self.app_key = None;
        self.state.borrow_mut().clear_thumbs();
        self.state.borrow_mut().mouse_inside = false;
        self.surface.hide();
        self.glass.hide();
    }

    pub fn show(&mut self, app_key: &str, windows: &[AppWindow], anchor_x_px: i32, anchor_bottom_px: i32) {
        if windows.is_empty() {
            self.hide();
            return;
        }
        let mon = monitor::at(anchor_x_px, anchor_bottom_px);
        let s = mon.scale;
        let count = windows.len().min(MAX_CARDS);

        let total_w = PAD * 2.0 + count as f32 * CARD_W + (count.saturating_sub(1)) as f32 * GAP;
        let total_h = PAD * 2.0 + CARD_H;

        let w_px = (total_w * s).round() as i32;
        let h_px = (total_h * s).round() as i32;
        let margin = (10.0 * s).round() as i32;
        let x = (anchor_x_px - w_px / 2).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (anchor_bottom_px - h_px - margin).max(mon.rect.top + margin);

        // Unregister old thumbnails before resizing & registering new ones.
        {
            let mut st = self.state.borrow_mut();
            st.clear_thumbs();
        }

        self.glass.set_bounds_px(x, y, w_px, h_px);
        self.surface.set_bounds_px(x, y, w_px, h_px);
        self.glass.show();
        self.surface.show(false);

        let mut cards = Vec::with_capacity(count);
        for (i, win) in windows.iter().take(count).enumerate() {
            let cx = PAD + i as f32 * (CARD_W + GAP);
            let card_rect = Rect::new(cx, PAD, CARD_W, CARD_H);
            let thumb_rect = Rect::new(cx + 6.0, PAD + TITLE_H + 4.0, CARD_W - 12.0, CARD_H - TITLE_H - 10.0);

            let thumb_handle = register_thumb(self.glass.hwnd, win.hwnd, thumb_rect, s);
            cards.push(Card {
                hwnd: win.hwnd,
                title: win.title.clone(),
                card_rect,
                thumb_rect,
                thumb_handle,
            });
        }

        self.state.borrow_mut().cards = cards;
        self.app_key = Some(app_key.to_string());
        self.surface.redraw();
    }
}

impl Drop for DockPreview {
    fn drop(&mut self) {
        self.state.borrow_mut().clear_thumbs();
    }
}

fn register_thumb(dest: HWND, src: HWND, box_dip: Rect, scale: f32) -> isize {
    unsafe {
        let Ok(thumb) = DwmRegisterThumbnail(dest, src) else {
            return 0;
        };
        let mut dst = RECT {
            left: (box_dip.x * scale).round() as i32,
            top: (box_dip.y * scale).round() as i32,
            right: (box_dip.right() * scale).round() as i32,
            bottom: (box_dip.bottom() * scale).round() as i32,
        };
        if let Ok(sz) = DwmQueryThumbnailSourceSize(thumb) {
            if sz.cx > 0 && sz.cy > 0 {
                let bw = (dst.right - dst.left) as f32;
                let bh = (dst.bottom - dst.top) as f32;
                let fit = (bw / sz.cx as f32).min(bh / sz.cy as f32);
                let tw = (sz.cx as f32 * fit).round() as i32;
                let th = (sz.cy as f32 * fit).round() as i32;
                let ox = dst.left + ((bw as i32 - tw) / 2).max(0);
                let oy = dst.top + ((bh as i32 - th) / 2).max(0);
                dst = RECT { left: ox, top: oy, right: ox + tw, bottom: oy + th };
            }
        }
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: dst,
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
            ..Default::default()
        };
        if DwmUpdateThumbnailProperties(thumb, &props).is_err() {
            let _ = DwmUnregisterThumbnail(thumb);
            return 0;
        }
        thumb
    }
}

struct PreviewView {
    glass: Glass,
    state: Rc<RefCell<PreviewState>>,
}

impl View for PreviewView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        p.stroke_rrect(Rect::new(0.0, 0.0, w, h), 12.0, 1.0, theme::EDGE.alpha(0.14));

        let st = self.state.borrow();
        for (i, card) in st.cards.iter().enumerate() {
            let hovered = st.hover_card == Some(i);
            // Draw border around card, leaving thumbnail interior transparent so DWM thumbnail shows through.
            let border = if hovered { theme::ACCENT.alpha(0.85) } else { theme::TEXT.alpha(0.10) };
            let bw = if hovered { 1.5 } else { 1.0 };
            p.stroke_rrect(card.card_rect, 8.0, bw, border);

            // Title bar strip.
            let title_r = Rect::new(card.card_rect.x + 8.0, card.card_rect.y + 2.0, card.card_rect.w - 16.0, TITLE_H);
            p.push_clip(title_r);
            p.text(&card.title, title_r, Font::medium(11.5), theme::TEXT, Align::Left);
            p.pop_clip();

            // Fallback body if thumbnail wasn't available (e.g. minimized window).
            if card.thumb_handle == 0 {
                p.fill_rrect(card.thumb_rect, 6.0, theme::SURFACE0.alpha(0.75));
                p.text("Minimised", card.thumb_rect, Font::ui(11.5), theme::SUBTEXT0, Align::Center);
            }
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::MouseMove { x, y } => {
                let mut st = self.state.borrow_mut();
                st.mouse_inside = true;
                let h = st.cards.iter().position(|c| c.card_rect.contains(*x, *y));
                if h != st.hover_card {
                    st.hover_card = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                let (dock_hwnd, leave_msg) = {
                    let mut st = self.state.borrow_mut();
                    st.mouse_inside = false;
                    st.hover_card = None;
                    (st.dock_hwnd, st.leave_msg)
                };
                cx.invalidate();
                unsafe {
                    let _ = PostMessageW(dock_hwnd, leave_msg, WPARAM(0), LPARAM(0));
                }
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let target = {
                    let st = self.state.borrow();
                    st.cards.iter().find(|c| c.card_rect.contains(*x, *y)).map(|c| c.hwnd)
                };
                if let Some(hwnd) = target {
                    self.state.borrow_mut().clear_thumbs();
                    self.state.borrow_mut().mouse_inside = false;
                    self.glass.hide();
                    cx.hide();
                    apps::activate_window(hwnd);
                }
            }
            Event::App(AppEvent::ClosePopups { .. }) => {
                if cx.is_visible() {
                    self.state.borrow_mut().clear_thumbs();
                    self.state.borrow_mut().mouse_inside = false;
                    self.glass.hide();
                    cx.hide();
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
