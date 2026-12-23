//! Authentic macOS Tahoe 26 Liquid Glass Wi-Fi Menu Bar Popover.
//!
//! - Triggered by clicking the Wi-Fi icon in the top menu bar
//! - Header with real iOS 26 / macOS sliding glass toggle switch
//! - Live connected network with exact signal strength percentage & quality label
//! - Scanned `Other Networks` with custom vector macOS Wi-Fi signal strength arcs
//!   (exact 1/2/3 bars per network!), lock icon, click saved/open networks to join
//!   instantly, or inline macOS Liquid Glass password prompt for brand-new secured
//!   networks (`WlanSetProfile` + `WlanConnect`) without ever leaving `kaa`!

use std::sync::{Arc, Mutex};

use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_CHAR, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::gfx::{Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps;
use crate::sys::network::{self, NetKind, Network};
use crate::sys::power;
use crate::sys::radios::{self, RadioKind};
use crate::sys::wifi_list::{self, WifiNetwork};
use crate::theme;

pub const POPUP_NAME: &str = "wifi_popover";

const PANEL_W: f32 = 296.0;
const PAD: f32 = 14.0;
const POP_R: f32 = 22.0;
/// WPA passphrases are 8..=63 bytes.
const PASS_MAX_BYTES: usize = 63;

const WM_WIFI_POP_LIST: u32 = WM_APP + 0x450;
const WM_WIFI_JOIN_DONE: u32 = WM_APP + 0x451;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    ToggleSwitch,
    Network(usize),
    ShowPass,
    JoinCancel,
    JoinSubmit,
    Settings,
}

#[derive(Default)]
struct ScanState {
    nets: Vec<WifiNetwork>,
    scanning: bool,
}

struct JoinPrompt {
    ssid: String,
    password: String,
    show_password: bool,
    connecting: bool,
    error: Option<String>,
}

struct WifiPopoverView {
    glass: Glass,
    anchor: (i32, i32),
    open_spring: Spring,
    hover: Option<Hit>,
    wifi_on: Option<bool>,
    net: Network,
    scan: Arc<Mutex<ScanState>>,
    /// UI-thread snapshot of `scan`, refreshed on WM_WIFI_POP_LIST, so layout,
    /// paint and hit-testing never lock or clone the shared list.
    nets: Vec<WifiNetwork>,
    scanning: bool,
    join: Option<JoinPrompt>,
    pressed: Option<Hit>,
    last_bounds_px: (i32, i32, i32, i32),
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (PANEL_W * s).round() as i32;
    let h_px = (280.0 * s).round() as i32;
    let glass = Glass::create_liquid(GlassStyle::PANEL, POP_R * s, 0, 0, w_px, h_px)?;

    let view = WifiPopoverView {
        glass,
        anchor: (mon.rect.right - (140.0 * s).round() as i32, (28.0 * s).round() as i32),
        open_spring: Spring::bouncy(0.0),
        hover: None,
        wifi_on: radios::is_on(RadioKind::Wifi),
        net: network::status(),
        scan: Arc::new(Mutex::new(ScanState::default())),
        nets: Vec::new(),
        scanning: false,
        join: None,
        pressed: None,
        last_bounds_px: (0, 0, 0, 0),
    };

    Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: true, activatable: true, owner: Some(glass.hwnd) },
        0,
        0,
        w_px,
        h_px,
    )
}

struct Layout {
    total_h: f32,
    header: Rect,
    switch_rect: Rect,
    connected_card: Option<Rect>,
    join_card: Option<(Rect, Rect, Rect, Rect, Rect)>, // (card, input, eye, cancel, join)
    other_hdr: Rect,
    net_rows: Vec<(usize, Rect)>,
    settings_row: Rect,
}

impl WifiPopoverView {
    fn refresh_status(&mut self) {
        self.wifi_on = radios::is_on(RadioKind::Wifi);
        self.net = network::status();
    }

    fn wifi_is_on(&self) -> bool {
        self.wifi_on.unwrap_or(self.net.kind == NetKind::Wifi)
    }

    /// Copy the worker's results into the UI-thread snapshot.
    fn take_snapshot(&mut self) {
        if let Ok(g) = self.scan.lock() {
            self.nets = g.nets.clone();
            self.scanning = g.scanning;
        }
    }

    fn start_scan(&mut self, hwnd: HWND) {
        let scan = self.scan.clone();
        if let Ok(mut g) = scan.lock() {
            // One scan at a time: a second WlanScan while one runs only slows both.
            if g.scanning {
                return;
            }
            g.scanning = true;
        }
        self.scanning = true;
        let target = hwnd.0 as isize;
        std::thread::spawn(move || {
            let fast = wifi_list::cached();
            if let Ok(mut g) = scan.lock() {
                g.nets = fast;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_WIFI_POP_LIST, WPARAM(0), LPARAM(0));
            }
            let fresh = wifi_list::scan();
            if let Ok(mut g) = scan.lock() {
                g.nets = fresh;
                g.scanning = false;
            }
            unsafe {
                let _ = PostMessageW(HWND(target as *mut _), WM_WIFI_POP_LIST, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn submit_join(&mut self, cx: &mut Ctx) {
        let Some(j) = &mut self.join else { return };
        if j.connecting || j.password.len() < 8 {
            if j.password.len() < 8 {
                j.error = Some("Password must be at least 8 characters".into());
                cx.invalidate();
            }
            return;
        }
        j.connecting = true;
        j.error = None;
        let ssid = j.ssid.clone();
        let pw = j.password.clone();
        let target = cx.hwnd().0 as isize;
        std::thread::spawn(move || {
            let ok = wifi_list::connect_new(&ssid, Some(&pw));
            unsafe {
                let _ = PostMessageW(
                    HWND(target as *mut _),
                    WM_WIFI_JOIN_DONE,
                    WPARAM(if ok { 1 } else { 0 }),
                    LPARAM(0),
                );
            }
        });
        cx.invalidate();
    }

    fn other_indices(&self) -> Vec<usize> {
        self.nets
            .iter()
            .enumerate()
            .filter(|(_, n)| !n.connected)
            .map(|(i, _)| i)
            .take(6)
            .collect()
    }

    fn compute_layout(&self) -> Layout {
        let iw = PANEL_W - PAD * 2.0;
        let mut y = PAD;

        let header = Rect::new(PAD, y, iw, 26.0);
        let switch_rect = Rect::new(header.right() - 42.0, header.y + 2.0, 42.0, 22.0);
        y += 34.0;

        let connected_card = if self.net.kind == NetKind::Wifi || self.net.kind == NetKind::Ethernet {
            let r = Rect::new(PAD, y, iw, 52.0);
            y += 62.0;
            Some(r)
        } else {
            None
        };

        let join_card = if let Some(j) = &self.join {
            let jh = if j.error.is_some() { 132.0 } else { 116.0 };
            let card = Rect::new(PAD, y, iw, jh);
            let input = Rect::new(card.x + 12.0, card.y + 34.0, card.w - 24.0, 30.0);
            let eye = Rect::new(input.right() - 28.0, input.y + 2.0, 26.0, 26.0);
            let btn_y = card.bottom() - 36.0;
            let btn_w = (card.w - 32.0) / 2.0;
            let cancel = Rect::new(card.x + 12.0, btn_y, btn_w, 26.0);
            let join_btn = Rect::new(cancel.right() + 8.0, btn_y, btn_w, 26.0);
            y += jh + 10.0;
            Some((card, input, eye, cancel, join_btn))
        } else {
            None
        };

        let other_hdr = Rect::new(PAD, y, iw, 18.0);
        y += 22.0;

        let indices = self.other_indices();
        let mut net_rows = Vec::new();
        if !self.wifi_is_on() || indices.is_empty() {
            y += 30.0;
        } else {
            for idx in indices {
                net_rows.push((idx, Rect::new(PAD - 4.0, y, iw + 8.0, 32.0)));
                y += 34.0;
            }
        }

        y += 6.0;
        let settings_row = Rect::new(PAD - 4.0, y, iw + 8.0, 28.0);
        y += 28.0 + PAD - 2.0;

        Layout { total_h: y, header, switch_rect, connected_card, join_card, other_hdr, net_rows, settings_row }
    }

    fn sync_bounds(&mut self, cx: &mut Ctx) {
        let l = self.compute_layout();
        let (ax, ay) = self.anchor;
        let mon = monitor::at(ax, ay);
        let s = mon.scale;
        let w_px = (PANEL_W * s).round() as i32;
        let h_px = (l.total_h * s).round() as i32;
        let margin = (8.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;

        let x = (ax - w_px / 2).clamp(mon.rect.left + margin, mon.rect.right - w_px - margin);
        let y = (ay + gap).clamp(mon.rect.top + margin, mon.rect.bottom - h_px - margin);

        let b = (x, y, w_px, h_px);
        if b != self.last_bounds_px {
            self.last_bounds_px = b;
            self.glass.set_bounds_px(x, y, w_px, h_px);
            cx.set_bounds_px(x, y, w_px, h_px);
        }
    }

    fn open_at(&mut self, cx: &mut Ctx, ax: i32, ay: i32) {
        self.anchor = (ax, ay);
        self.hover = None;
        self.pressed = None;
        self.join = None;
        self.refresh_status();
        self.take_snapshot();
        if self.wifi_is_on() {
            self.start_scan(cx.hwnd());
        }
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        cx.post(AppEvent::ClosePopups { except: Some(POPUP_NAME) });
        self.last_bounds_px = (0, 0, 0, 0);
        self.sync_bounds(cx);
        self.glass.set_opacity(1.0);
        self.glass.show();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        self.pressed = None;
        self.join = None;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        let l = self.compute_layout();
        if l.switch_rect.contains(x, y) {
            return Some(Hit::ToggleSwitch);
        }
        if let Some((_, _, eye, cancel, join_btn)) = l.join_card {
            if eye.contains(x, y) {
                return Some(Hit::ShowPass);
            }
            if cancel.contains(x, y) {
                return Some(Hit::JoinCancel);
            }
            if join_btn.contains(x, y) {
                return Some(Hit::JoinSubmit);
            }
        }
        for (idx, r) in &l.net_rows {
            if r.contains(x, y) {
                return Some(Hit::Network(*idx));
            }
        }
        if l.settings_row.contains(x, y) {
            return Some(Hit::Settings);
        }
        None
    }
}

fn signal_quality_label(sig: u8) -> &'static str {
    if sig >= 75 {
        "Excellent"
    } else if sig >= 50 {
        "Good"
    } else if sig >= 25 {
        "Fair"
    } else {
        "Weak"
    }
}

impl View for WifiPopoverView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -8.0;
        let shift = |r: Rect| Rect::new(r.x, r.y + dy, r.w, r.h);

        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), POP_R, t, 0.36);

        let accent = theme::accent();
        let on_accent = theme::accent_ink();
        let ink = theme::text().mul_alpha(t);
        let sub_c = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let div = theme::divider().mul_alpha(t);
        let idle = theme::pill_idle().mul_alpha(t);

        let l = self.compute_layout();
        let on = self.wifi_is_on();

        // Header + sliding macOS Wi-Fi toggle switch
        let hdr = shift(l.header);
        p.text("Wi-Fi", hdr, Font::display_semibold(14.0), ink, Align::Left);
        p.draw_macos_switch(shift(l.switch_rect), on, t);

        // Connected network card
        if let Some(cr) = l.connected_card {
            let card = shift(cr);
            p.draw_glass_card(card, theme::CARD_RADIUS, t, Some(accent));
            let circ = Rect::new(card.x + 10.0, card.cy() - 15.0, 30.0, 30.0);
            p.fill_circle(circ.cx(), circ.cy(), 15.0, accent.alpha(t));
            if self.net.kind == NetKind::Ethernet {
                p.icon('\u{E839}', circ, 14.0, on_accent.alpha(t));
            } else {
                p.draw_macos_wifi_ink(circ.cx(), circ.cy(), self.net.signal, true, self.net.internet, on_accent, t);
            }
            let tx = circ.right() + 10.0;
            let tw = (card.right() - tx - 32.0).max(0.0);
            let name = match self.net.kind {
                NetKind::Wifi => self.net.ssid.clone().unwrap_or_else(|| "Connected".into()),
                NetKind::Ethernet => "Ethernet".into(),
                NetKind::Disconnected => "Disconnected".into(),
            };
            let title_r = Rect::new(tx, card.y + 8.0, tw, 18.0);
            p.push_clip(title_r);
            p.text(&name, title_r, Font::display_semibold(13.0), ink, Align::Left);
            p.pop_clip();

            let sub = if self.net.kind == NetKind::Wifi {
                if self.net.internet {
                    format!("{}  ·  {}%", signal_quality_label(self.net.signal), self.net.signal)
                } else {
                    format!("No Internet  ·  {}%", self.net.signal)
                }
            } else {
                "Connected".into()
            };
            p.text(&sub, Rect::new(tx, card.y + 27.0, tw, 15.0), Font::ui(11.0), sub_c, Align::Left);
            p.icon('\u{E73E}', Rect::new(card.right() - 28.0, card.y, 20.0, card.h), 13.0, accent.alpha(t));
        }

        // Inline macOS Wi-Fi Password Sheet for joining a new network!
        if let (Some(j), Some((cr, ir, er, canr, joinr))) = (&self.join, l.join_card) {
            let card = shift(cr);
            let input = shift(ir);
            let eye = shift(er);
            let cancel = shift(canr);
            let join_btn = shift(joinr);

            p.draw_glass_card(card, theme::CARD_RADIUS, t, Some(accent));
            let title_r = Rect::new(card.x + 12.0, card.y + 10.0, card.w - 24.0, 18.0);
            p.push_clip(title_r);
            p.text(
                &format!("Join \"{}\"", j.ssid),
                title_r,
                Font::display_semibold(12.5),
                ink,
                Align::Left,
            );
            p.pop_clip();

            // Password field
            p.fill_rrect(input, 9.0, theme::trough_fill().mul_alpha(t));
            p.stroke_rrect(input, 9.0, 1.0, accent.alpha(0.75 * t));
            let disp = if j.password.is_empty() {
                "Enter password…".to_string()
            } else if j.show_password {
                format!("{}|", j.password)
            } else {
                format!("{}|", "•".repeat(j.password.chars().count()))
            };
            let txt_c = if j.password.is_empty() { muted } else { ink };
            let text_r = Rect::new(input.x + 9.0, input.y, input.w - 38.0, input.h);
            p.push_clip(text_r);
            p.text(&disp, text_r, Font::ui(12.0), txt_c, Align::Left);
            p.pop_clip();

            let eye_c = if self.hover == Some(Hit::ShowPass) || j.show_password { ink } else { muted };
            p.icon('\u{E7B3}', eye, 12.5, eye_c);

            if let Some(err) = &j.error {
                p.text(
                    err,
                    Rect::new(card.x + 12.0, input.bottom() + 3.0, card.w - 24.0, 14.0),
                    Font::ui(10.0),
                    theme::APPLE_RED.alpha(t),
                    Align::Left,
                );
            }

            let can_bg = if self.hover == Some(Hit::JoinCancel) { theme::hover_fill().mul_alpha(t) } else { idle };
            p.fill_rrect(cancel, 8.0, can_bg);
            p.text("Cancel", cancel, Font::display_medium(11.5), ink, Align::Center);

            let can_join = !j.connecting && j.password.len() >= 8;
            let join_bg = if can_join {
                if self.hover == Some(Hit::JoinSubmit) { accent.lerp(Color::WHITE, 0.12).alpha(t) } else { accent.alpha(t) }
            } else {
                accent.alpha(0.35 * t)
            };
            p.fill_rrect(join_btn, 8.0, join_bg);
            let lbl = if j.connecting { "Joining…" } else { "Join" };
            p.text(lbl, join_btn, Font::display_semibold(11.5), on_accent.alpha(t), Align::Center);
        }

        // Other Networks header
        p.text("Other Networks", shift(l.other_hdr), Font::display_semibold(11.5), muted, Align::Left);

        let nets = &self.nets;
        let scanning = self.scanning;

        if !on {
            p.text(
                "Wi-Fi is turned off",
                shift(Rect::new(PAD, l.other_hdr.bottom() + 4.0, w - PAD * 2.0, 26.0)),
                Font::ui(12.0),
                dim,
                Align::Left,
            );
        } else if l.net_rows.is_empty() {
            let msg = if scanning { "Searching for networks…" } else { "No other networks found" };
            p.text(
                msg,
                shift(Rect::new(PAD, l.other_hdr.bottom() + 4.0, w - PAD * 2.0, 26.0)),
                Font::ui(12.0),
                dim,
                Align::Left,
            );
        } else {
            for (idx, rr) in &l.net_rows {
                let Some(net) = nets.get(*idx) else { continue };
                let r = shift(*rr);
                let hovered = self.hover == Some(Hit::Network(*idx));
                if hovered {
                    p.fill_rrect(r, 9.0, accent.alpha(0.86 * t));
                }
                p.fill_circle(r.x + 17.0, r.cy(), 12.0, if hovered { on_accent.alpha(0.22 * t) } else { idle });
                p.draw_macos_wifi_ink(r.x + 17.0, r.cy(), net.signal, true, true, if hovered { on_accent } else { theme::text() }, t);

                let nr = Rect::new(r.x + 36.0, r.y, (r.w - 86.0).max(0.0), r.h);
                p.push_clip(nr);
                p.text(&net.ssid, nr, Font::display_medium(12.5), if hovered { on_accent.alpha(t) } else { ink }, Align::Left);
                p.pop_clip();

                let pct_txt = format!("{}%", net.signal);
                p.text(&pct_txt, Rect::new(r.right() - 52.0, r.y, 28.0, r.h), Font::ui(10.5), if hovered { on_accent.alpha(0.88 * t) } else { dim }, Align::Right);
                if net.secured {
                    p.icon('\u{E72E}', Rect::new(r.right() - 22.0, r.y, 18.0, r.h), 10.5, if hovered { on_accent.alpha(0.85 * t) } else { muted });
                }
            }
        }

        // Settings footer
        let sr = shift(l.settings_row);
        p.line(PAD, sr.y - 5.0, w - PAD, sr.y - 5.0, 0.8, div);
        let s_hov = self.hover == Some(Hit::Settings);
        if s_hov {
            p.fill_rrect(sr, 8.0, accent.alpha(0.86 * t));
        }
        p.text("Wi-Fi Settings…", Rect::new(sr.x + 10.0, sr.y, sr.w - 20.0, sr.h), Font::display_medium(12.5), if s_hov { on_accent.alpha(t) } else { ink }, Align::Left);
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleWifiPopover { x, y }) => {
                if cx.is_visible() {
                    self.close(cx);
                } else {
                    self.open_at(cx, *x, *y);
                }
            }
            Event::App(AppEvent::ClosePopups { except }) => {
                if *except != Some(POPUP_NAME) && cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::App(AppEvent::StatusChanged) => {
                if cx.is_visible() {
                    self.refresh_status();
                    self.sync_bounds(cx);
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
            Event::MouseDown { x, y, button: Button::Left } => {
                self.pressed = self.hit_test(*x, *y);
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                let Some(pressed) = self.pressed.take() else { return };
                let Some(hit) = self.hit_test(*x, *y) else { return };
                if hit != pressed {
                    return;
                }
                match hit {
                    Hit::ToggleSwitch => {
                        let next = !self.wifi_is_on();
                        self.wifi_on = Some(next);
                        radios::set_on(RadioKind::Wifi, next);
                        if next {
                            self.start_scan(cx.hwnd());
                        } else {
                            // Off: drop the join sheet and the stale connection until
                            // the network layer reports again.
                            self.join = None;
                            self.net = Network::default();
                            self.nets.clear();
                        }
                        network::force_refresh();
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::ShowPass => {
                        if let Some(j) = &mut self.join {
                            j.show_password = !j.show_password;
                            cx.invalidate();
                        }
                    }
                    Hit::JoinCancel => {
                        self.join = None;
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                    Hit::JoinSubmit => {
                        self.submit_join(cx);
                    }
                    Hit::Network(idx) => {
                        let net = self.nets.get(idx).cloned();
                        if let Some(net) = net {
                            if let Some(profile) = net.profile {
                                let target = cx.hwnd().0 as isize;
                                std::thread::spawn(move || {
                                    let _ = wifi_list::connect(&profile);
                                    unsafe {
                                        let _ = PostMessageW(HWND(target as *mut _), WM_WIFI_POP_LIST, WPARAM(1), LPARAM(0));
                                    }
                                });
                            } else if !net.secured {
                                // Open network: join directly in 1 click!
                                let ssid = net.ssid.clone();
                                let target = cx.hwnd().0 as isize;
                                std::thread::spawn(move || {
                                    let _ = wifi_list::connect_new(&ssid, None);
                                    unsafe {
                                        let _ = PostMessageW(HWND(target as *mut _), WM_WIFI_POP_LIST, WPARAM(1), LPARAM(0));
                                    }
                                });
                            } else {
                                // New password-protected network: show inline macOS Password Sheet!
                                self.join = Some(JoinPrompt {
                                    ssid: net.ssid,
                                    password: String::new(),
                                    show_password: false,
                                    connecting: false,
                                    error: None,
                                });
                                cx.focus();
                                self.sync_bounds(cx);
                                cx.invalidate();
                            }
                        }
                    }
                    Hit::Settings => {
                        self.close(cx);
                        power::open("ms-settings:network-wifi");
                    }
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
                let m = *msg;
                if m == WM_KEYDOWN {
                    let vk = *wparam as u16;
                    if vk == VK_ESCAPE.0 {
                        if self.join.is_some() {
                            self.join = None;
                            self.sync_bounds(cx);
                            cx.invalidate();
                        } else {
                            self.close(cx);
                        }
                    } else if vk == VK_RETURN.0 && self.join.is_some() {
                        self.submit_join(cx);
                    } else if vk == VK_BACK.0 {
                        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                        if let Some(j) = &mut self.join {
                            if !j.connecting {
                                // Ctrl+Backspace clears the whole (single-word) passphrase.
                                if ctrl {
                                    j.password.clear();
                                } else {
                                    j.password.pop();
                                }
                                j.error = None;
                                cx.invalidate();
                            }
                        }
                    } else if vk == b'V' as u16 && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 {
                        let hwnd = cx.hwnd();
                        if let Some(j) = &mut self.join {
                            if !j.connecting {
                                if let Some(clip) = apps::clipboard_get_text(hwnd) {
                                    for ch in clip.chars().filter(|c| !c.is_control()) {
                                        if j.password.len() + ch.len_utf8() > PASS_MAX_BYTES {
                                            break;
                                        }
                                        j.password.push(ch);
                                    }
                                    j.error = None;
                                    cx.invalidate();
                                }
                            }
                        }
                    }
                } else if m == WM_CHAR {
                    if let Some(j) = &mut self.join {
                        if !j.connecting {
                            if let Some(ch) = char::from_u32(*wparam as u32) {
                                // Ctrl+V / Ctrl+Backspace arrive as control chars: ignored here.
                                if !ch.is_control() && j.password.len() + ch.len_utf8() <= PASS_MAX_BYTES {
                                    j.password.push(ch);
                                    j.error = None;
                                    cx.invalidate();
                                }
                            }
                        }
                    }
                } else if m == WM_WIFI_POP_LIST {
                    self.take_snapshot();
                    self.refresh_status();
                    if *wparam != 0 {
                        cx.post(AppEvent::StatusChanged);
                    }
                    if cx.is_visible() {
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                } else if m == WM_WIFI_JOIN_DONE {
                    let ok = *wparam != 0;
                    if ok {
                        self.join = None;
                        self.refresh_status();
                        self.start_scan(cx.hwnd());
                        cx.post(AppEvent::StatusChanged);
                    } else if let Some(j) = &mut self.join {
                        j.connecting = false;
                        j.error = Some("Could not join. Check the password.".into());
                    }
                    if cx.is_visible() {
                        self.sync_bounds(cx);
                        cx.invalidate();
                    }
                }
            }
            Event::App(AppEvent::ThemeChanged) => {
                if cx.is_visible() {
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.close(cx);
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
