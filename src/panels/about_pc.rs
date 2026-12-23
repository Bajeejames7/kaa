//! Authentic macOS Tahoe 26 Crystal Liquid Glass "About This PC" dialog.
//!
//! Replaces jumping straight into Windows Settings when clicking "About This PC"
//! in the Apple menu. Reads all live hardware specs directly via Win32 Registry,
//! DXGI, GlobalMemoryStatusEx, and GetDiskFreeSpaceExW (zero child processes!).

use windows::core::{w, PCWSTR, Result};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::power;
use crate::theme;

use super::settings::{clamp_to_work, WinDrag};

pub const POPUP_NAME: &str = "about_pc";

const WIN_W: f32 = 316.0;
const WIN_H: f32 = 436.0;
const WIN_R: f32 = 26.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    CloseDot,
    MoreInfo,
}

#[derive(Clone, Debug)]
struct HardwareSpecs {
    host_name: String,
    model: String,
    chip: String,
    graphics: String,
    memory: String,
    storage: String,
    display: String,
    os_ver: String,
}

struct AboutPcView {
    glass: Glass,
    open_spring: Spring,
    specs: HardwareSpecs,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    win_drag: Option<WinDrag>,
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
    let view = AboutPcView {
        glass,
        open_spring: Spring::bouncy(0.0),
        specs: query_specs(),
        hover: None,
        pressed: None,
        win_drag: None,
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

fn reg_str(subkey: PCWSTR, value: PCWSTR) -> Option<String> {
    unsafe {
        let mut buf = [0u16; 256];
        let mut bytes = (buf.len() * 2) as u32;
        let r = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        );
        if r.is_ok() && bytes >= 2 {
            let chars = (bytes as usize / 2).saturating_sub(1);
            let s = String::from_utf16_lossy(&buf[..chars]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn clean_cpu_name(raw: &str) -> String {
    raw.replace("(R)", "")
        .replace("(TM)", "")
        .replace("CPU ", "")
        .split('@')
        .next()
        .unwrap_or(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn query_specs() -> HardwareSpecs {
    let host_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into());

    let mfg = reg_str(w!("HARDWARE\\DESCRIPTION\\System\\BIOS"), w!("SystemManufacturer")).unwrap_or_default();
    let family = reg_str(w!("HARDWARE\\DESCRIPTION\\System\\BIOS"), w!("SystemFamily"))
        .or_else(|| reg_str(w!("HARDWARE\\DESCRIPTION\\System\\BIOS"), w!("SystemProductName")))
        .unwrap_or_default();
    let model = match (mfg.as_str(), family.as_str()) {
        ("", "") => "Personal Computer".into(),
        ("", f) => f.to_string(),
        (m, "") => m.to_string(),
        (m, f) if f.to_ascii_lowercase().contains(&m.to_ascii_lowercase()) => f.to_string(),
        (m, f) => format!("{m} {f}"),
    };

    let chip = reg_str(
        w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
        w!("ProcessorNameString"),
    )
    .map(|s| clean_cpu_name(&s))
    .unwrap_or_else(|| "x86_64 Processor".into());

    let graphics = (|| -> Option<String> {
        let g = gfx::gfx();
        let adapter: IDXGIAdapter = unsafe { g.dxgi.GetAdapter().ok()? };
        let desc = unsafe { adapter.GetDesc().ok()? };
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let s = String::from_utf16_lossy(&desc.Description[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    })()
    .unwrap_or_else(|| "Direct3D GPU".into());

    let memory = unsafe {
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if GlobalMemoryStatusEx(&mut m).is_ok() && m.ullTotalPhys > 0 {
            let gb = (m.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0)).round() as u64;
            format!("{gb} GB")
        } else {
            "—".into()
        }
    };

    let storage = unsafe {
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        if GetDiskFreeSpaceExW(w!("C:\\"), Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() && total > 0 {
            let gb = 1024.0 * 1024.0 * 1024.0;
            let free_gb = free as f64 / gb;
            let tot_gb = total as f64 / gb;
            format!("{free_gb:.0} GB free of {tot_gb:.0} GB")
        } else {
            "—".into()
        }
    };

    let mon = monitor::primary();
    let display = format!("{} × {}", mon.width(), mon.height());

    let disp_ver = reg_str(w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"), w!("DisplayVersion"))
        .unwrap_or_else(|| "11".into());
    let build = reg_str(w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"), w!("CurrentBuildNumber"))
        .unwrap_or_default();
    let os_ver = if build.is_empty() {
        format!("Windows 11 {disp_ver}")
    } else {
        format!("Windows 11 {disp_ver} ({build})")
    };

    HardwareSpecs { host_name, model, chip, graphics, memory, storage, display, os_ver }
}

impl AboutPcView {
    fn close_dot_rect(&self) -> Rect {
        Rect::new(14.0, 14.0, 16.0, 16.0)
    }

    fn more_info_rect(&self) -> Rect {
        Rect::new((WIN_W - 116.0) / 2.0, WIN_H - 54.0, 116.0, 28.0)
    }

    fn raise(&mut self, cx: &mut Ctx) {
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

    fn open(&mut self, cx: &mut Ctx) {
        self.specs = query_specs();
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
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.pressed = None;
        if self.win_drag.take().is_some() {
            WinDrag::end();
        }
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        if self.close_dot_rect().contains(x, y) {
            return Some(Hit::CloseDot);
        }
        if self.more_info_rect().contains(x, y) {
            return Some(Hit::MoreInfo);
        }
        None
    }
}

impl View for AboutPcView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -10.0;

        // Crystal iOS 26 / macOS Tahoe Liquid Glass dialog shell
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), WIN_R, t, 0.34);

        // Authentic macOS About window top-left traffic lights (Red Close active, Yellow/Green dimmed)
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

        // Sleek MacBook / Laptop hero illustration
        let lid = Rect::new((w - 118.0) / 2.0, 42.0 + dy, 118.0, 74.0);
        p.fill_rrect(lid, 10.0, Color::hexa(0x161B26, 0.92 * t));
        let lid_edge = if theme::is_dark() { Color::WHITE.alpha(0.50 * t) } else { Color::hexa(0x141824, 0.45 * t) };
        p.stroke_rrect(lid, 10.0, 1.4, lid_edge);
        let screen = lid.inset(5.0);
        p.fill_rrect_grad(
            screen,
            6.0,
            (screen.x, screen.y),
            (screen.right(), screen.bottom()),
            &[
                (0.0, Color::hex(0x1490FF).alpha(0.95 * t)),
                (0.55, Color::hex(0x7B5CFF).alpha(0.95 * t)),
                (1.0, Color::hex(0xFF5FA2).alpha(0.95 * t)),
            ],
        );
        // Subtle glowing Apple silhouette on screen center
        p.draw_apple_logo(screen.cx(), screen.cy(), 22.0, Color::WHITE.alpha(0.92 * t));
        // Metallic laptop base lip
        let base = Rect::new((w - 144.0) / 2.0, lid.bottom() + 2.0, 144.0, 6.0);
        p.fill_rrect_grad(
            base,
            3.0,
            (base.x, base.y),
            (base.right(), base.y),
            &[
                (0.0, Color::hexa(0x9BA6BC, 0.90 * t)),
                (0.5, Color::hexa(0xE8EEF8, 0.95 * t)),
                (1.0, Color::hexa(0x9BA6BC, 0.90 * t)),
            ],
        );

        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);

        // Device Title + Model Subtitle
        p.text(
            &self.specs.host_name,
            Rect::new(16.0, 134.0 + dy, w - 32.0, 26.0),
            Font::display_semibold(21.0),
            ink,
            Align::Center,
        );
        p.text(
            &self.specs.model,
            Rect::new(16.0, 161.0 + dy, w - 32.0, 18.0),
            Font::ui(12.0),
            dim,
            Align::Center,
        );

        // Authentic macOS 2-column centered hardware spec table
        let rows: [(&str, &str); 7] = [
            ("Chip", &self.specs.chip),
            ("Graphics", &self.specs.graphics),
            ("Memory", &self.specs.memory),
            ("Storage", &self.specs.storage),
            ("Display", &self.specs.display),
            ("macOS / OS", &self.specs.os_ver),
            ("Shell", concat!("kaa ", env!("CARGO_PKG_VERSION"), " · Liquid Glass")),
        ];

        let mut ry = 194.0 + dy;
        let split_x = 114.0;
        for (lbl, val) in rows {
            p.text(
                lbl,
                Rect::new(14.0, ry, split_x - 20.0, 22.0),
                Font::display_semibold(11.5),
                ink,
                Align::Right,
            );
            let vr = Rect::new(split_x + 4.0, ry, w - split_x - 18.0, 22.0);
            p.push_clip(vr);
            p.text(val, vr, Font::ui(11.5), sub, Align::Left);
            p.pop_clip();
            ry += 24.0;
        }

        // Authentic macOS "More Info…" pill button
        let btn = self.more_info_rect();
        let btn = Rect::new(btn.x, btn.y + dy, btn.w, btn.h);
        let hov = self.hover == Some(Hit::MoreInfo) || self.pressed == Some(Hit::MoreInfo);
        p.fill_rrect(btn, 9.0, if hov { theme::hover_fill().mul_alpha(t) } else { theme::pill_idle().mul_alpha(t) });
        p.stroke_rrect(btn, 9.0, 0.85, theme::divider().mul_alpha(t));
        p.text("More Info…", btn, Font::display_medium(12.0), ink, Align::Center);

        p.text(
            "Native Rust · Direct2D + DirectComposition",
            Rect::new(12.0, h - 22.0 + dy, w - 24.0, 14.0),
            Font::ui(9.5),
            muted,
            Align::Center,
        );
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleAboutPc) => {
                // Like macOS: choosing About again brings the open window forward.
                if cx.is_visible() {
                    self.raise(cx);
                } else {
                    self.open(cx);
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
                    Some(Hit::MoreInfo) => power::open("ms-settings:about"),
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
