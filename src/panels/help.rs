//! Authentic macOS Tahoe 26 Crystal Liquid Glass "About kaa & How to Use" window.
//!
//! Opened by clicking "Help" in the top menu bar (or via `KAA_OPEN=help`).

use windows::core::Result;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::config;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::power;
use crate::theme;

pub const POPUP_NAME: &str = "help";

const WIN_W: f32 = 520.0;
const WIN_H: f32 = 548.0;
const WIN_R: f32 = 26.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    CloseDot,
    OpenConfig,
    OpenGithub,
    OpenSettings,
}

struct HelpView {
    glass: Glass,
    open_spring: Spring,
    hover: Option<Hit>,
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (WIN_W * s).round() as i32;
    let h_px = (WIN_H * s).round() as i32;
    let x = mon.rect.left + (mon.width() - w_px) / 2;
    let y = mon.rect.top + (mon.height() - h_px) / 2;

    let glass = Glass::create_liquid(GlassStyle::PANEL, WIN_R * s, x, y, w_px, h_px)?;
    let view = HelpView {
        glass,
        open_spring: Spring::bouncy(0.0),
        hover: None,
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

impl HelpView {
    fn close_dot_rect(&self) -> Rect {
        Rect::new(14.0, 14.0, 16.0, 16.0)
    }

    fn action_rects(&self) -> (Rect, Rect, Rect) {
        let y = WIN_H - 64.0;
        let h = 30.0;
        let gap = 10.0;
        let pad = 22.0;
        let w = (WIN_W - pad * 2.0 - gap * 2.0) / 3.0;
        (
            Rect::new(pad, y, w, h),
            Rect::new(pad + w + gap, y, w, h),
            Rect::new(pad + (w + gap) * 2.0, y, w, h),
        )
    }

    fn open(&mut self, cx: &mut Ctx) {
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
        let (cfg_r, gh_r, set_r) = self.action_rects();
        if cfg_r.contains(x, y) {
            return Some(Hit::OpenConfig);
        }
        if gh_r.contains(x, y) {
            return Some(Hit::OpenGithub);
        }
        if set_r.contains(x, y) {
            return Some(Hit::OpenSettings);
        }
        None
    }
}

struct GuideCard {
    icon: char,
    color: u32,
    title: &'static str,
    line1: &'static str,
    line2: &'static str,
}

const GUIDE_CARDS: [GuideCard; 6] = [
    GuideCard {
        icon: '\u{E721}',
        color: 0x0A84FF,
        title: "Spotlight Search",
        line1: "Tap Win key or press Alt + Space",
        line2: "Search apps & files (Win+key works)",
    },
    GuideCard {
        icon: '\u{E700}',
        color: 0x5E5CE6,
        title: "Top Menu Bar",
        line1: "Apple: Power, About PC, Force Quit",
        line2: "Go: Explorer · Window: Snap Layouts",
    },
    GuideCard {
        icon: '\u{E737}',
        color: 0x30D158,
        title: "Dock & Genie",
        line1: "Auto-hides; hover bottom to reveal",
        line2: "Right-click icons · 60 fps minimize",
    },
    GuideCard {
        icon: '\u{E713}',
        color: 0xFF9F0A,
        title: "Quick Popovers",
        line1: "Click Battery, Wi-Fi, Control Centre",
        line2: "Clock: Notifications · ^: Tray apps",
    },
    GuideCard {
        icon: '\u{E70F}',
        color: 0xBF5AF2,
        title: "Customize kaa",
        line1: "Edit %APPDATA%\\kaa\\config.toml",
        line2: "Bar, dock, weather, shortcuts & pins",
    },
    GuideCard {
        icon: '\u{E72E}',
        color: 0xFF453A,
        title: "Taskbar Safety",
        line1: "Auto-restored on exit or crash",
        line2: "Fallback: kaa.exe --restore-taskbar",
    },
];

impl View for HelpView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -10.0;

        // Crystal Liquid Glass shell
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), WIN_R, t, 0.34);

        // Top-left macOS traffic lights + title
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

        p.text(
            "kaa Help",
            Rect::new(0.0, 12.0 + dy, w, 20.0),
            Font::display_semibold(12.5),
            Color::WHITE.alpha(0.75 * t),
            Align::Center,
        );

        // -------------------------------------------------------- About kaa Hero Card
        let hero = Rect::new(22.0, 44.0 + dy, w - 44.0, 102.0);
        p.fill_rrect(hero, 18.0, Color::WHITE.alpha(0.09 * t));
        p.stroke_rrect(hero, 18.0, 0.85, Color::WHITE.alpha(0.20 * t));

        // Glossy kaa app badge
        let badge = Rect::new(hero.x + 16.0, hero.y + 18.0, 64.0, 64.0);
        p.fill_rrect_grad(
            badge,
            16.0,
            (badge.x, badge.y),
            (badge.right(), badge.bottom()),
            &[
                (0.0, Color::hex(0x1490FF).alpha(0.95 * t)),
                (0.55, Color::hex(0x7B5CFF).alpha(0.95 * t)),
                (1.0, Color::hex(0xFF5FA2).alpha(0.95 * t)),
            ],
        );
        p.stroke_rrect(badge, 16.0, 1.1, Color::WHITE.alpha(0.45 * t));
        p.text_shadow("kaa", badge, Font::display_semibold(22.0), Color::WHITE.alpha(t), Align::Center);

        let tx = badge.right() + 16.0;
        let tw = hero.right() - tx - 14.0;
        p.text_shadow(
            "kaa",
            Rect::new(tx, hero.y + 14.0, 56.0, 26.0),
            Font::display_semibold(21.0),
            Color::WHITE.alpha(t),
            Align::Left,
        );

        let ver_pill = Rect::new(tx + 44.0, hero.y + 18.0, 52.0, 19.0);
        p.fill_rrect(ver_pill, 9.5, theme::APPLE_BLUE.alpha(0.28 * t));
        p.stroke_rrect(ver_pill, 9.5, 0.75, theme::APPLE_BLUE.alpha(0.65 * t));
        p.text(
            concat!("v", env!("CARGO_PKG_VERSION")),
            ver_pill,
            Font::display_semibold(10.5),
            Color::WHITE.alpha(0.95 * t),
            Align::Center,
        );

        p.text(
            "Native Rust macOS Liquid Glass shell for Windows 11",
            Rect::new(tx, hero.y + 42.0, tw, 18.0),
            Font::display_medium(12.5),
            Color::WHITE.alpha(0.94 * t),
            Align::Left,
        );
        p.text(
            "Direct2D + DirectComposition · Zero WebView2 · Under 40 MB RAM",
            Rect::new(tx, hero.y + 62.0, tw, 16.0),
            Font::ui(11.0),
            theme::SUBTEXT0.alpha(t),
            Align::Left,
        );
        p.text(
            "\"kaa\" means crab in Swahili — lives cleanly on top of Windows.",
            Rect::new(tx, hero.y + 79.0, tw, 15.0),
            Font::ui(10.5),
            theme::OVERLAY1.alpha(t),
            Align::Left,
        );

        // -------------------------------------------------------- How to Use Section
        p.text(
            "HOW TO USE",
            Rect::new(26.0, 160.0 + dy, 200.0, 16.0),
            Font::display_semibold(10.5),
            Color::WHITE.alpha(0.55 * t),
            Align::Left,
        );

        let pad = 22.0;
        let gap_x = 12.0;
        let gap_y = 12.0;
        let card_w = (w - pad * 2.0 - gap_x) / 2.0;
        let card_h = 84.0;
        let start_y = 182.0 + dy;

        for (i, item) in GUIDE_CARDS.iter().enumerate() {
            let col = (i % 2) as f32;
            let row = (i / 2) as f32;
            let r = Rect::new(pad + col * (card_w + gap_x), start_y + row * (card_h + gap_y), card_w, card_h);
            let accent = Color::hex(item.color);

            p.fill_rrect(r, 15.0, Color::WHITE.alpha(0.075 * t));
            p.stroke_rrect(r, 15.0, 0.8, Color::WHITE.alpha(0.16 * t));

            let ic = Rect::new(r.x + 12.0, r.y + 12.0, 26.0, 26.0);
            p.fill_rrect_grad(
                ic,
                8.0,
                (ic.x, ic.y),
                (ic.x, ic.bottom()),
                &[(0.0, accent.lerp(Color::WHITE, 0.22).alpha(t)), (1.0, accent.alpha(t))],
            );
            p.icon(item.icon, ic, 13.5, Color::WHITE.alpha(t));

            p.text(
                item.title,
                Rect::new(ic.right() + 10.0, r.y + 15.0, r.w - 56.0, 20.0),
                Font::display_semibold(13.0),
                Color::WHITE.alpha(0.96 * t),
                Align::Left,
            );

            let l1_r = Rect::new(r.x + 12.0, r.y + 44.0, r.w - 24.0, 16.0);
            p.push_clip(l1_r);
            p.text(item.line1, l1_r, Font::ui(11.0), Color::WHITE.alpha(0.86 * t), Align::Left);
            p.pop_clip();

            let l2_r = Rect::new(r.x + 12.0, r.y + 61.0, r.w - 24.0, 15.0);
            p.push_clip(l2_r);
            p.text(item.line2, l2_r, Font::ui(10.5), theme::SUBTEXT0.alpha(t), Align::Left);
            p.pop_clip();
        }

        // -------------------------------------------------------- Action Buttons
        let (cfg_r, gh_r, set_r) = self.action_rects();
        for (rect, hit, icon, label) in [
            (cfg_r, Hit::OpenConfig, '\u{E70F}', "Open Config"),
            (gh_r, Hit::OpenGithub, '\u{E774}', "GitHub Repo"),
            (set_r, Hit::OpenSettings, '\u{E713}', "Win Settings"),
        ] {
            let b = Rect::new(rect.x, rect.y + dy, rect.w, rect.h);
            let hov = self.hover == Some(hit);
            p.fill_rrect(b, 10.0, Color::WHITE.alpha((if hov { 0.24 } else { 0.13 }) * t));
            p.stroke_rrect(b, 10.0, 0.85, Color::WHITE.alpha((if hov { 0.42 } else { 0.22 }) * t));
            p.icon(icon, Rect::new(b.x + 14.0, b.y, 18.0, b.h), 12.5, Color::WHITE.alpha(0.92 * t));
            p.text(
                label,
                Rect::new(b.x + 28.0, b.y, b.w - 34.0, b.h),
                Font::display_medium(12.0),
                Color::WHITE.alpha(t),
                Align::Center,
            );
        }

        // Footer
        p.text(
            "MIT License · github.com/Bajeejames7/kaa · Press Esc to close",
            Rect::new(16.0, h - 24.0 + dy, w - 32.0, 14.0),
            Font::ui(10.0),
            theme::OVERLAY0.alpha(t),
            Align::Center,
        );
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleHelp) => {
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
            Event::MouseUp { x, y, button: Button::Left } => {
                match self.hit_test(*x, *y) {
                    Some(Hit::CloseDot) => self.close(cx),
                    Some(Hit::OpenConfig) => {
                        self.close(cx);
                        let path = config::dir().join("config.toml");
                        power::open(&path.to_string_lossy());
                    }
                    Some(Hit::OpenGithub) => {
                        self.close(cx);
                        power::open("https://github.com/Bajeejames7/kaa");
                    }
                    Some(Hit::OpenSettings) => {
                        self.close(cx);
                        power::open("ms-settings:");
                    }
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
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN => {
                if *wparam as u16 == VK_ESCAPE.0 {
                    self.close(cx);
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
