//! Authentic Apple **Liquid Glass Dynamic Island / Live Activity Music Pill**!
//!
//! Floats sleekly at the top center of the screen inside the macOS Tahoe menu bar:
//! - **Compact Pill (`224 × 24 DIP`)**: super-rounded GPU Crystal Liquid Glass capsule
//!   showing rounded mini album art, song title, and a live 4-bar Apple Music waveform
//!   equalizer tinted with the dominant vibrant color extracted from the album artwork!
//! - **Expanded Live Activity Card (`360 × 150 DIP`)**: hover or click to spring smoothly
//!   out with Apple spring physics (`Spring::apple(0.32, 0.80)`) and GPU corner-radius
//!   morphing (`12 -> 28 DIP`, zero `SetWindowPos` lag!):
//!   * Large 68×68 rounded album art with luminous color-matched aura
//!   * Song title, artist, source app pill badge (Apple Music, Spotify, Edge, etc.)
//!   * Live 5-bar album-colored waveform equalizer
//!   * Liquid Glass media transport controls (Previous, circular Play/Pause, Next, Mute)
//! - Automatically hides when nothing is playing (0% idle CPU, 1×1 hidden swapchain)
//!   or during fullscreen videos/games; `KAA_OPEN=island` forces an interactive preview.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use windows::core::Result;
use windows::Win32::Foundation::{COLORREF, LRESULT, POINT};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongPtrW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, GWL_EXSTYLE, HTCLIENT,
    HTTRANSPARENT, LWA_ALPHA, WM_NCHITTEST, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::config;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps;
use crate::sys::audio;
use crate::sys::media::{self, NowPlaying};
use crate::theme;

const SURF_W: f32 = 380.0;
const SURF_H: f32 = 172.0;

const COMPACT_W: f32 = 224.0;
const COMPACT_H: f32 = 24.0;
const COMPACT_R: f32 = 12.0;
const COMPACT_Y: f32 = 2.0;

const EXPAND_W: f32 = 360.0;
const EXPAND_H: f32 = 152.0;
const EXPAND_R: f32 = 28.0;
const EXPAND_Y: f32 = 6.0;

const TIMER_COLLAPSE: usize = 91;
const TIMER_FULLSCREEN: usize = 92;
const TIMER_CLICK_POLL: usize = 93;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Body,
    Prev,
    PlayPause,
    Next,
    Mute,
}

struct IslandView {
    glass: Glass,
    enabled: bool,
    force_demo: bool,
    visible: bool,
    expanded: bool,
    pinned_open: bool,

    expand_spring: Spring,
    appear_spring: Spring,
    wave_phase: f32,

    now_playing: Option<NowPlaying>,
    /// Last media shown, kept so the pill can fade out after playback ends.
    last_media: Option<NowPlaying>,
    art_sig: Option<u64>,
    art_bmp: Option<ID2D1Bitmap1>,
    art_dirty: bool,
    art_accent: Color,

    hover: Option<Hit>,
    pressed: Option<Hit>,
    last_visual_px: (i32, i32, i32, i32, i32),
    last_opacity: f32,
    /// Set when a click collapsed the card; hover may not re-expand it until
    /// the cursor has left the pill.
    suppress_hover_expand: bool,
    /// TIMER_FULLSCREEN is armed (only while there is media to show).
    fs_timer: bool,
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (SURF_W * s).round() as i32;
    let h_px = (SURF_H * s).round() as i32;
    let x_px = mon.rect.left + (mon.width() - w_px) / 2;
    let y_px = mon.rect.top;

    let glass = Glass::create_liquid(GlassStyle::PANEL, COMPACT_R * s, x_px, y_px, w_px, h_px)?;
    let cfg = config::current();
    let kaa_open = std::env::var("KAA_OPEN").unwrap_or_default().trim().to_ascii_lowercase();
    let force_compact = kaa_open == "island_compact";
    let force_demo = force_compact || matches!(kaa_open.as_str(), "island" | "pill" | "music");
    let start_expanded = force_demo && !force_compact;

    let mut view = IslandView {
        glass,
        enabled: cfg.bar.dynamic_island,
        force_demo,
        visible: force_demo,
        expanded: start_expanded,
        pinned_open: start_expanded,
        expand_spring: Spring::apple(if start_expanded { 1.0 } else { 0.0 }, 0.34, 0.80),
        appear_spring: Spring::apple(if force_demo { 1.0 } else { 0.0 }, 0.30, 0.84),
        wave_phase: 0.0,
        now_playing: media::now_playing(),
        last_media: None,
        art_sig: None,
        art_bmp: None,
        art_dirty: true,
        art_accent: theme::APPLE_PINK,
        hover: None,
        pressed: None,
        last_visual_px: (0, 0, 0, 0, 0),
        last_opacity: -1.0,
        suppress_hover_expand: false,
        fs_timer: false,
    };
    view.refresh_art_sig();
    if view.art_sig.is_none() {
        view.art_accent = theme::accent();
    }
    let arm_fs_timer = view.force_demo || view.now_playing.is_some();
    view.fs_timer = arm_fs_timer;

    let glass_hwnd = glass.hwnd;
    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: false, owner: Some(glass_hwnd) },
        x_px,
        y_px,
        w_px,
        h_px,
    )?;

    if arm_fs_timer {
        unsafe {
            SetTimer(surface.hwnd, TIMER_FULLSCREEN, 600, None);
        }
    }
    // The surface is far bigger than the pill (room to expand). HTTRANSPARENT only hands
    // clicks to kaa's own windows, so it swallowed clicks on Terminal/Edge title bars
    // around the pill. Layered + WS_EX_TRANSPARENT is truly click-through; the poll
    // clears it only while the cursor is over the pill.
    unsafe {
        let ex = GetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE) as u32 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
        SetWindowLongPtrW(surface.hwnd, GWL_EXSTYLE, ex as isize);
        let _ = SetLayeredWindowAttributes(surface.hwnd, COLORREF(0), 255, LWA_ALPHA);
        SetTimer(surface.hwnd, TIMER_CLICK_POLL, 70, None);
        // The glass backdrop behind it is just as big and never needs clicks.
        let gex = GetWindowLongPtrW(glass_hwnd, GWL_EXSTYLE) as u32 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
        SetWindowLongPtrW(glass_hwnd, GWL_EXSTYLE, gex as isize);
        let _ = SetLayeredWindowAttributes(glass_hwnd, COLORREF(0), 255, LWA_ALPHA);
    }

    if force_demo {
        glass.show();
        surface.show(false);
    }
    Ok(surface)
}

/// Extract a vibrant dominant accent color from premultiplied BGRA album art pixels.
fn extract_art_accent(pixels: &[u8]) -> Color {
    let mut best_score = 0.0f32;
    let mut best = theme::APPLE_PINK;
    let step = (pixels.len() / 4 / 192).max(1) * 4;
    let mut i = 0;
    while i + 3 < pixels.len() {
        let b = pixels[i] as f32 / 255.0;
        let g = pixels[i + 1] as f32 / 255.0;
        let r = pixels[i + 2] as f32 / 255.0;
        let a = pixels[i + 3] as f32 / 255.0;
        if a > 0.5 {
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let sat = if max_c > 0.01 { (max_c - min_c) / max_c } else { 0.0 };
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            let luma_w = 1.0 - ((luma - 0.52).abs() * 1.6).min(1.0);
            let score = sat * sat * (0.4 + 0.6 * luma_w);
            if score > best_score && sat > 0.22 {
                best_score = score;
                best = Color { r: (r * 1.15).min(1.0), g: (g * 1.15).min(1.0), b: (b * 1.15).min(1.0), a: 1.0 };
            }
        }
        i += step;
    }
    best
}

impl IslandView {
    fn refresh_art_sig(&mut self) {
        // Hash the actual pixels: two tracks with same-size art must still swap the bitmap.
        let new_sig = self.now_playing.as_ref().and_then(|n| {
            n.thumbnail.as_ref().map(|(w, h, px)| {
                let mut hs = DefaultHasher::new();
                n.title.hash(&mut hs);
                n.artist.hash(&mut hs);
                w.hash(&mut hs);
                h.hash(&mut hs);
                px.hash(&mut hs);
                hs.finish()
            })
        });
        if new_sig != self.art_sig {
            self.art_sig = new_sig;
            self.art_dirty = true;
            if let Some((_, _, px)) = self.now_playing.as_ref().and_then(|n| n.thumbnail.as_ref()) {
                self.art_accent = extract_art_accent(px);
            } else {
                self.art_accent = theme::accent();
            }
        }
    }

    /// Re-read media and remember it for the fade-out.
    fn update_media(&mut self) {
        self.now_playing = media::now_playing();
        if self.now_playing.is_some() {
            self.last_media = self.now_playing.clone();
        }
        self.refresh_art_sig();
    }

    /// Arm the fullscreen poll only while there is something to show.
    fn sync_fs_timer(&mut self, cx: &mut Ctx) {
        let want = self.enabled && (self.force_demo || self.now_playing.is_some());
        if want && !self.fs_timer {
            cx.set_timer(TIMER_FULLSCREEN, 600);
            self.fs_timer = true;
        } else if !want && self.fs_timer {
            cx.kill_timer(TIMER_FULLSCREEN);
            self.fs_timer = false;
        }
    }

    fn effective_media(&self) -> Option<NowPlaying> {
        if let Some(np) = &self.now_playing {
            return Some(np.clone());
        }
        if self.force_demo {
            return Some(NowPlaying {
                title: "Liquid Glass".into(),
                artist: "Now Playing Preview".into(),
                app: "Apple Music".into(),
                playing: true,
                thumbnail: None,
            });
        }
        None
    }

    fn should_be_visible(&self) -> bool {
        if !self.enabled {
            return false;
        }
        // Cheap media check first; the fullscreen probe touches other windows.
        if self.now_playing.is_none() && !self.force_demo {
            return false;
        }
        if apps::is_foreground_fullscreen() && !self.force_demo {
            return false;
        }
        true
    }


    /// Clickable only while the cursor is over the pill itself; everywhere else in the
    /// surface clicks fall through to whatever window is underneath.
    fn sync_click_through(&mut self, cx: &Ctx) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let (lx, ly) = ((pt.x - ox) as f32 / s, (pt.y - oy) as f32 / s);
        let over = self.visible && self.current_pill_rect().0.contains(lx, ly);
        let hwnd = cx.hwnd();
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let through = ex & WS_EX_TRANSPARENT.0 != 0;
            if through != over {
                return;
            }
            let next = if over { ex & !WS_EX_TRANSPARENT.0 } else { ex | WS_EX_TRANSPARENT.0 };
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize);
        }
    }

    fn current_pill_rect(&self) -> (Rect, f32) {
        let e = self.expand_spring.value.clamp(0.0, 1.0);
        let a = self.appear_spring.value.clamp(0.0, 1.0);
        let w = COMPACT_W + (EXPAND_W - COMPACT_W) * e;
        let h = COMPACT_H + (EXPAND_H - COMPACT_H) * e;
        let rad = COMPACT_R + (EXPAND_R - COMPACT_R) * e;
        let y_base = COMPACT_Y + (EXPAND_Y - COMPACT_Y) * e;
        let y = y_base - (1.0 - a) * 26.0;
        let x = (SURF_W - w) / 2.0;
        (Rect::new(x, y, w, h), rad)
    }

    fn sync_glass_visual(&mut self, scale: f32) {
        let (r, rad) = self.current_pill_rect();
        let key = (
            (r.x * scale).round() as i32,
            (r.y * scale).round() as i32,
            (r.w * scale).round() as i32,
            (r.h * scale).round() as i32,
            (rad * scale).round() as i32,
        );
        if key != self.last_visual_px {
            self.last_visual_px = key;
            self.glass.set_visual_rect_radius_px(
                r.x * scale,
                r.y * scale,
                r.w * scale,
                r.h * scale,
                rad * scale,
            );
        }
        let op = self.appear_spring.value.clamp(0.0, 1.0);
        if (op - self.last_opacity).abs() > 0.004 {
            self.last_opacity = op;
            self.glass.set_opacity(op);
        }
    }

    /// Volume changed from the island: refresh indicators and show the OSD.
    fn announce_volume(&self, cx: &mut Ctx) {
        cx.post(AppEvent::StatusChanged);
        cx.post(AppEvent::ShowOsdVolume);
    }

    fn control_rects(&self, card: Rect) -> (Rect, Rect, Rect, Rect) {
        let btn_y = card.bottom() - 46.0;
        let play = Rect::new(card.cx() - 20.0, btn_y - 2.0, 40.0, 40.0);
        let prev = Rect::new(play.x - 46.0, btn_y + 3.0, 32.0, 32.0);
        let next = Rect::new(play.right() + 14.0, btn_y + 3.0, 32.0, 32.0);
        let mute = Rect::new(card.x + 18.0, btn_y + 4.0, 30.0, 30.0);
        (prev, play, next, mute)
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        let (r, _) = self.current_pill_rect();
        if !r.contains(x, y) {
            return None;
        }
        if self.expand_spring.value > 0.65 {
            let (prev, play, next, mute) = self.control_rects(r);
            if prev.contains(x, y) {
                return Some(Hit::Prev);
            }
            if play.contains(x, y) {
                return Some(Hit::PlayPause);
            }
            if next.contains(x, y) {
                return Some(Hit::Next);
            }
            if mute.contains(x, y) {
                return Some(Hit::Mute);
            }
        }
        Some(Hit::Body)
    }

    fn sync_visibility(&mut self, cx: &mut Ctx) {
        let want = self.should_be_visible();
        if want && !self.visible {
            self.visible = true;
            self.appear_spring.snap(0.0);
            self.appear_spring.set(1.0);
            self.last_opacity = -1.0;
            self.sync_glass_visual(cx.scale());
            self.glass.show();
            cx.show(false);
            self.glass.raise_topmost(cx.hwnd());
            cx.animate();
            cx.invalidate();
        } else if !want && self.visible {
            self.expanded = false;
            self.pinned_open = false;
            self.expand_spring.set(0.0);
            self.appear_spring.set(0.0);
            cx.animate();
        } else if want && self.visible {
            if self.effective_media().map(|m| m.playing).unwrap_or(false) {
                cx.animate();
            }
            cx.invalidate();
        }
    }

    fn relayout(&mut self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let s = mon.scale;
        let w_px = (SURF_W * s).round() as i32;
        let h_px = (SURF_H * s).round() as i32;
        let x_px = mon.rect.left + (mon.width() - w_px) / 2;
        let y_px = mon.rect.top;
        self.glass.set_bounds_px(x_px, y_px, w_px, h_px);
        cx.set_bounds_px(x_px, y_px, w_px, h_px);
        self.last_visual_px = (0, 0, 0, 0, 0);
        self.sync_glass_visual(s);
        cx.invalidate();
    }
}

/// Draw animated Apple Music waveform bars tinted with album accent color.
fn draw_waveform(p: &mut Painter, r: Rect, bars: usize, playing: bool, phase: f32, color: Color, alpha: f32) {
    let gap = 2.4;
    let bw = ((r.w - gap * (bars as f32 - 1.0)) / bars as f32).clamp(2.0, 3.6);
    let total_w = bars as f32 * bw + (bars as f32 - 1.0) * gap;
    let start_x = r.cx() - total_w / 2.0;
    for i in 0..bars {
        let f = i as f32;
        let h_frac = if playing {
            let s1 = (phase * (3.6 + f * 0.7) + f * 1.4).sin() * 0.5 + 0.5;
            let s2 = (phase * (5.2 - f * 0.45) + f * 2.1).cos() * 0.5 + 0.5;
            (0.24 + 0.76 * (s1 * 0.6 + s2 * 0.4)).clamp(0.22, 1.0)
        } else {
            0.22
        };
        let bh = (r.h * h_frac).max(bw);
        let bx = start_x + f * (bw + gap);
        let by = r.cy() - bh / 2.0;
        let c = color.lerp(Color::WHITE, if i % 2 == 0 { 0.16 } else { 0.0 }).alpha(alpha);
        p.fill_rrect(Rect::new(bx, by, bw, bh), bw / 2.0, c);
    }
}

impl View for IslandView {
    fn paint(&mut self, p: &mut Painter) {
        if self.art_dirty {
            self.art_dirty = false;
            self.art_bmp = self.now_playing.as_ref().and_then(|np| {
                np.thumbnail
                    .as_ref()
                    .and_then(|(w, h, px)| gfx::bitmap_from_bgra(p.ctx, *w, *h, px).ok())
            });
        }

        // Keep the glass in step with the springs even when nothing is drawn.
        self.sync_glass_visual(p.scale);

        // While fading out after playback stopped, keep drawing the last track.
        let Some(np) = self.effective_media().or_else(|| self.last_media.clone()) else {
            return;
        };

        let appear = self.appear_spring.value.clamp(0.0, 1.0);
        if appear <= 0.01 {
            return;
        }
        let e = self.expand_spring.value.clamp(0.0, 1.0);
        let (card, rad) = self.current_pill_rect();

        let dark = theme::is_dark();
        let ink = theme::text().mul_alpha(appear);
        let dim = theme::subtext_dim().mul_alpha(appear);
        let accent = self.art_accent;

        // Ambient soft drop shadow beneath floating Dynamic Island
        p.draw_soft_shadow(card, rad, 4.0 + e * 10.0, 2.0 + e * 6.0, appear * (0.28 + e * 0.34));

        // Crystal Liquid Glass capsule shell
        p.draw_liquid_glass(card, rad, appear, 0.38 + e * 0.10);

        // Subtle luminous album-color tint aura inside the glass capsule
        if p.push_rrect_clip(card, rad) {
            p.fill_rrect_grad(
                card,
                rad,
                (card.x, card.y),
                (card.right(), card.bottom()),
                &[
                    (0.0, accent.alpha((0.18 + e * 0.08) * appear)),
                    (0.55, Color::TRANSPARENT),
                    (1.0, accent.lerp(Color::WHITE, 0.3).alpha(0.08 * appear)),
                ],
            );
            p.pop_rrect_clip();
        }

        // ---------------- Compact Pill Content (fades out as e -> 0.5)
        let compact_a = ((1.0 - e * 2.2).clamp(0.0, 1.0)) * appear;
        if compact_a > 0.02 {
            let art = Rect::new(card.x + 4.0, card.cy() - 8.5, 17.0, 17.0);
            if let Some(bmp) = &self.art_bmp {
                if p.push_rrect_clip(art, 5.0) {
                    p.image(bmp, art, compact_a);
                    p.pop_rrect_clip();
                }
            } else {
                p.fill_rrect_grad(
                    art,
                    5.0,
                    (art.x, art.y),
                    (art.right(), art.bottom()),
                    &[(0.0, accent.lerp(Color::WHITE, 0.2).alpha(compact_a)), (1.0, accent.alpha(compact_a))],
                );
                p.icon('\u{E8D6}', art, 9.5, Color::WHITE.alpha(compact_a));
            }

            let wave_r = Rect::new(card.right() - 28.0, card.cy() - 6.0, 20.0, 12.0);
            draw_waveform(p, wave_r, 4, np.playing, self.wave_phase, accent, compact_a);

            let title = if np.title.is_empty() { "Now Playing" } else { np.title.as_str() };
            let tr = Rect::new(art.right() + 7.0, card.y, (wave_r.x - art.right() - 12.0).max(0.0), card.h);
            p.push_clip(tr);
            p.text(title, tr, Font::display_semibold(11.5), ink.mul_alpha(compact_a), Align::Left);
            p.pop_clip();
        }

        // ---------------- Expanded Live Activity Card (fades in as e -> 1.0)
        let exp_a = ((e - 0.35) / 0.65).clamp(0.0, 1.0) * appear;
        if exp_a > 0.02 {
            let art = Rect::new(card.x + 16.0, card.y + 16.0, 68.0, 68.0);
            // Soft colored glow behind artwork
            p.fill_rrect(art.inset(-2.0), 16.0, accent.alpha(0.28 * exp_a));
            if let Some(bmp) = &self.art_bmp {
                if p.push_rrect_clip(art, 14.0) {
                    p.image(bmp, art, exp_a);
                    p.pop_rrect_clip();
                }
                p.stroke_rrect(art, 14.0, 0.9, Color::WHITE.alpha(0.32 * exp_a));
            } else {
                p.fill_rrect_grad(
                    art,
                    14.0,
                    (art.x, art.y),
                    (art.right(), art.bottom()),
                    &[(0.0, accent.lerp(Color::WHITE, 0.25).alpha(exp_a)), (1.0, accent.alpha(exp_a))],
                );
                p.stroke_rrect(art, 14.0, 1.0, Color::WHITE.alpha(0.40 * exp_a));
                p.icon('\u{E8D6}', art, 28.0, Color::WHITE.alpha(exp_a));
            }

            // 5-bar live equalizer in top right
            let wave_r = Rect::new(card.right() - 48.0, card.y + 22.0, 30.0, 20.0);
            draw_waveform(p, wave_r, 5, np.playing, self.wave_phase, accent, exp_a);

            // Title + Artist + App pill
            let tx = art.right() + 14.0;
            let tw = (wave_r.x - tx - 10.0).max(0.0);
            let title_r = Rect::new(tx, card.y + 17.0, tw, 22.0);
            p.push_clip(title_r);
            let title = if np.title.is_empty() { "Now Playing" } else { np.title.as_str() };
            p.text(title, title_r, Font::display_semibold(14.5), ink.mul_alpha(exp_a), Align::Left);
            p.pop_clip();

            let artist = if !np.artist.is_empty() { np.artist.as_str() } else { "Unknown Artist" };
            let art_r = Rect::new(tx, card.y + 39.0, tw, 18.0);
            p.push_clip(art_r);
            p.text(artist, art_r, Font::ui(12.0), dim.mul_alpha(exp_a), Align::Left);
            p.pop_clip();

            // Source app badge
            let app_lbl = if np.app.is_empty() { "Media" } else { np.app.as_str() };
            let (aw, _) = gfx::measure(app_lbl, Font::display_medium(10.0));
            let badge = Rect::new(tx, card.y + 62.0, (aw + 16.0).min(tw), 18.0);
            p.fill_rrect(badge, 9.0, accent.alpha((if dark { 0.28 } else { 0.18 }) * exp_a));
            p.stroke_rrect(badge, 9.0, 0.7, accent.alpha(0.45 * exp_a));
            p.push_clip(badge);
            p.text(
                app_lbl,
                badge,
                Font::display_medium(10.0),
                if dark { Color::WHITE.alpha(0.92 * exp_a) } else { accent.lerp(Color::BLACK, 0.25).alpha(exp_a) },
                Align::Center,
            );
            p.pop_clip();

            // Subtle glass hairline divider
            let div_y = card.y + 94.0;
            p.line(card.x + 16.0, div_y, card.right() - 16.0, div_y, 0.75, theme::divider().mul_alpha(exp_a));

            // Media Transport Controls
            let (prev_r, play_r, next_r, mute_r) = self.control_rects(card);
            let muted = audio::muted();
            let hov_c = theme::hover_fill().mul_alpha(exp_a);
            let idle_c = theme::pill_idle().mul_alpha(exp_a);

            // Mute button on left
            if self.hover == Some(Hit::Mute) {
                p.fill_circle(mute_r.cx(), mute_r.cy(), 14.0, hov_c);
            }
            p.icon(
                if muted { '\u{E74F}' } else { '\u{E995}' },
                mute_r,
                13.0,
                if muted { theme::APPLE_RED.alpha(exp_a) } else { dim.mul_alpha(exp_a) },
            );

            // Prev / Next glass buttons
            for (r, hit, glyph) in [(prev_r, Hit::Prev, '\u{E892}'), (next_r, Hit::Next, '\u{E893}')] {
                let bg = if self.pressed == Some(hit) {
                    hov_c
                } else if self.hover == Some(hit) {
                    idle_c
                } else {
                    Color::TRANSPARENT
                };
                if bg.a > 0.01 {
                    p.fill_circle(r.cx(), r.cy(), 16.0, bg);
                }
                p.icon(glyph, r, 15.0, ink.mul_alpha(exp_a));
            }

            // Center circular luminous Play / Pause button
            let play_bg = if self.pressed == Some(Hit::PlayPause) {
                accent.alpha(0.95 * exp_a)
            } else if self.hover == Some(Hit::PlayPause) {
                accent.lerp(Color::WHITE, 0.15).alpha(0.96 * exp_a)
            } else {
                if dark { Color::WHITE.alpha(0.92 * exp_a) } else { accent.alpha(0.94 * exp_a) }
            };
            p.fill_circle(play_r.cx(), play_r.cy(), 19.5, play_bg);
            // Ink by the button's luminance: dark glyph on bright fills (white, yellow art).
            let lum = 0.2126 * play_bg.r + 0.7152 * play_bg.g + 0.0722 * play_bg.b;
            let play_ic = if lum > 0.62 { Color::hex(0x141824).alpha(exp_a) } else { Color::WHITE.alpha(exp_a) };
            p.icon(if np.playing { '\u{E769}' } else { '\u{E768}' }, play_r, 15.5, play_ic);

            // Live status indicator on bottom right
            let st_txt = if np.playing { "Live" } else { "Paused" };
            p.text(
                st_txt,
                Rect::new(card.right() - 68.0, mute_r.y, 52.0, mute_r.h),
                Font::display_medium(10.5),
                if np.playing { accent.alpha(exp_a) } else { dim.mul_alpha(exp_a) },
                Align::Right,
            );
        }
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::StatusChanged) | Event::App(AppEvent::Resumed) => {
                self.update_media();
                self.sync_fs_timer(cx);
                self.sync_visibility(cx);
            }
            Event::App(AppEvent::ConfigChanged) => {
                let cfg = config::current();
                self.enabled = cfg.bar.dynamic_island;
                self.sync_fs_timer(cx);
                self.sync_visibility(cx);
            }
            Event::App(AppEvent::ThemeChanged) => {
                // Without album art the tint follows the system accent.
                if self.art_sig.is_none() {
                    self.art_accent = theme::accent();
                }
                if self.visible {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                self.relayout(cx);
            }
            Event::App(AppEvent::GraphicsReset) => {
                self.art_bmp = None;
                self.art_dirty = true;
                if self.visible {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::ClosePopups { .. }) => {
                if self.expanded && !self.force_demo {
                    self.expanded = false;
                    self.pinned_open = false;
                    self.expand_spring.set(0.0);
                    cx.animate();
                }
            }
            Event::Timer(TIMER_FULLSCREEN) => {
                self.sync_visibility(cx);
                if self.visible {
                    // Stay above browsers and other windows that went topmost later.
                    self.glass.raise_topmost(cx.hwnd());
                }
            }
            Event::Timer(TIMER_CLICK_POLL) => self.sync_click_through(cx),
            Event::Timer(TIMER_COLLAPSE) => {
                cx.kill_timer(TIMER_COLLAPSE);
                if self.hover.is_none() && !self.pinned_open {
                    self.expanded = false;
                    self.expand_spring.set(0.0);
                    cx.animate();
                }
            }
            Event::MouseMove { x, y } => {
                let h = self.hit_test(*x, *y);
                if h.is_some() {
                    cx.kill_timer(TIMER_COLLAPSE);
                    if !self.expanded && !self.suppress_hover_expand {
                        self.expanded = true;
                        self.expand_spring.set(1.0);
                        cx.animate();
                    }
                }
                if h != self.hover {
                    self.hover = h;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                self.hover = None;
                self.pressed = None;
                self.suppress_hover_expand = false;
                if self.expanded && !self.pinned_open {
                    cx.set_timer(TIMER_COLLAPSE, 320);
                }
                cx.invalidate();
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                self.pressed = self.hit_test(*x, *y);
                cx.invalidate();
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let hit = self.hit_test(*x, *y);
                let prev_press = self.pressed.take();
                if hit.is_some() && hit == prev_press {
                    match hit.unwrap() {
                        Hit::Prev => media::previous(),
                        Hit::PlayPause => media::play_pause(),
                        Hit::Next => media::next(),
                        Hit::Mute => {
                            audio::refresh();
                            let m = !audio::muted();
                            audio::set_muted(m);
                            self.announce_volume(cx);
                        }
                        Hit::Body => {
                            self.pinned_open = !self.pinned_open;
                            self.expanded = self.pinned_open;
                            // The cursor is still over the pill: don't let hover pop it
                            // straight back open after a click collapsed it.
                            self.suppress_hover_expand = !self.expanded;
                            self.expand_spring.set(if self.expanded { 1.0 } else { 0.0 });
                            cx.animate();
                        }
                    }
                }
                cx.invalidate();
            }
            Event::Wheel { delta, .. } => {
                // Scroll wheel directly over the Dynamic Island pill adjusts system volume.
                audio::refresh();
                let Some(cur) = audio::volume() else { return };
                let next = (cur + delta * 0.05).clamp(0.0, 1.0);
                // Only scrolling up unmutes; scrolling down while muted stays muted.
                if *delta > 0.0 && audio::muted() && next > 0.01 {
                    audio::set_muted(false);
                }
                audio::set_volume(next);
                self.announce_volume(cx);
                cx.invalidate();
            }
            Event::Tick { dt } => {
                let playing = self.effective_media().map(|m| m.playing).unwrap_or(false);
                if playing {
                    self.wave_phase = (self.wave_phase + *dt) % 62.83;
                }
                self.expand_spring.step(*dt);
                self.appear_spring.step(*dt);

                if !self.should_be_visible() && self.appear_spring.value <= 0.02 {
                    self.visible = false;
                    self.last_media = None;
                    self.glass.hide();
                    cx.hide();
                    cx.stop_animating();
                    return;
                }

                cx.invalidate();
                if self.expand_spring.settled() && self.appear_spring.settled() && !playing {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, lparam, .. } if *msg == WM_NCHITTEST => {
                let sx = (*lparam & 0xffff) as u16 as i16 as i32;
                let sy = ((*lparam >> 16) & 0xffff) as u16 as i16 as i32;
                let (ox, oy) = cx.screen_origin();
                let s = cx.scale();
                let lx = (sx - ox) as f32 / s;
                let ly = (sy - oy) as f32 / s;
                let (r, _) = self.current_pill_rect();
                let hit = if self.visible && r.contains(lx, ly) {
                    HTCLIENT as isize
                } else {
                    HTTRANSPARENT as isize
                };
                cx.result(LRESULT(hit));
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
