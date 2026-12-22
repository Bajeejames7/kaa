//! Popup panels: Control Centre, Apple Power Menu, Spotlight Search,
//! Notification Center, Battery Popover, and Wi-Fi Popover.
//!
//! Each popup is a hidden activatable topmost Surface backed by an iOS 26 /
//! macOS Tahoe 26 GPU Liquid Glass window.

mod about_pc;
mod battery_popover;
mod control_center;
mod force_quit;
mod help;
mod notif_banner;
mod notifications;
mod osd_hud;
mod power_menu;
mod spotlight;
mod traffic_lights;
mod tray_popover;
mod wifi_popover;
pub mod window_lights;

use windows::core::Result;

use crate::app::{self, AppEvent};
use crate::monitor;

pub fn create(traffic_lights_enabled: bool, window_lights_enabled: bool) -> Result<()> {
    let _cc = control_center::create()?;
    let _power = power_menu::create()?;
    let _about = about_pc::create()?;
    let _help = help::create()?;
    let _force_quit = force_quit::create()?;
    let _spotlight = spotlight::create()?;
    let _notifs = notifications::create()?;
    let _banners = notif_banner::create()?;
    let _osd = osd_hud::create()?;
    let _battery = battery_popover::create()?;
    let _wifi = wifi_popover::create()?;
    let _tray = tray_popover::create()?;
    let _lights = if traffic_lights_enabled { Some(traffic_lights::create()?) } else { None };
    let _window_lights = if window_lights_enabled { Some(window_lights::create()?) } else { None };

    if let Ok(which) = std::env::var("KAA_OPEN") {
        let mon = monitor::primary();
        let s = mon.scale;
        let bar_bottom = (28.0 * s).round() as i32;
        match which.trim().to_ascii_lowercase().as_str() {
            "cc" | "control_center" | "control" => {
                app::post(AppEvent::ToggleControlCenter {
                    x: mon.rect.right - (120.0 * s).round() as i32,
                    y: bar_bottom,
                });
            }
            "power" | "menu" => {
                app::post(AppEvent::TogglePowerMenu {
                    x: mon.rect.left + (27.0 * s).round() as i32,
                    y: bar_bottom,
                });
            }
            "battery" => {
                app::post(AppEvent::ToggleBatteryPopover {
                    x: mon.rect.right - (250.0 * s).round() as i32,
                    y: bar_bottom,
                });
            }
            "wifi" => {
                app::post(AppEvent::ToggleWifiPopover {
                    x: mon.rect.right - (205.0 * s).round() as i32,
                    y: bar_bottom,
                });
            }
            "tray" => {
                app::post(AppEvent::ToggleTrayPopover {
                    x: mon.rect.right - (295.0 * s).round() as i32,
                    y: bar_bottom,
                });
            }
            "spotlight" | "search" => {
                app::post(AppEvent::ToggleSpotlight);
            }
            "notifications" | "notif" | "calendar" => {
                app::post(AppEvent::ToggleNotifications);
            }
            "about" => {
                app::post(AppEvent::ToggleAboutPc);
            }
            "help" => {
                app::post(AppEvent::ToggleHelp);
            }
            "forcequit" | "force_quit" => {
                app::post(AppEvent::ToggleForceQuit);
            }
            "osd" | "volume" => {
                app::post(AppEvent::ShowOsdVolume);
            }
            "brightness" => {
                app::post(AppEvent::ShowOsdBrightness);
            }
            _ => {}
        }
    }

    Ok(())
}
