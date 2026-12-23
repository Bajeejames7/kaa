//! Popup panels: Control Centre, Apple Power Menu, System Settings, Dynamic Island
//! music pill, Go & Window menus, Spotlight Search, Notification Center, Battery,
//! Wi-Fi, and Tray popovers.
//!
//! Each popup is a hidden activatable topmost Surface backed by an iOS 26 /
//! macOS Tahoe 26 GPU Liquid Glass window.

mod about_pc;
mod bar_menus;
mod battery_popover;
mod control_center;
pub(crate) mod finder;
mod finder_dnd;
mod finder_menu;
mod finder_places;
mod force_quit;
mod help;
mod island;
mod notif_banner;
mod notifications;
mod osd_hud;
mod power_menu;
pub(crate) mod settings;
mod spotlight;
mod traffic_lights;
mod tray_popover;
mod wifi_popover;
pub mod window_lights;

use windows::core::Result;

use crate::app::{self, AppEvent};
use crate::monitor;

pub use osd_hud::{note_volume_key, osd_ready, restore_win11_osd};

pub fn create(traffic_lights_enabled: bool, window_lights_enabled: bool) -> Result<()> {
    let _cc = control_center::create()?;
    let _power = power_menu::create()?;
    let _go = bar_menus::create_go()?;
    let _win = bar_menus::create_window()?;
    let _settings = settings::create()?;
    let _finder = finder::create()?;
    let _island = island::create()?;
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
    let _lights = traffic_lights::create(traffic_lights_enabled)?;
    let _window_lights = window_lights::create(window_lights_enabled)?;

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
            "go" => {
                app::post(AppEvent::ToggleGoMenu {
                    x: mon.rect.left + (140.0 * s).round() as i32,
                    y: bar_bottom,
                });
            }
            "window" => {
                app::post(AppEvent::ToggleWindowMenu {
                    x: mon.rect.left + (185.0 * s).round() as i32,
                    y: bar_bottom,
                });
            }
            "settings" | "prefs" => {
                app::post(AppEvent::ToggleSettings);
            }
            "settings_dock" => {
                app::post(AppEvent::ToggleSettingsTab(1));
            }
            "settings_wallpaper" => {
                app::post(AppEvent::ToggleSettingsTab(7));
            }
            "settings_general" => {
                app::post(AppEvent::ToggleSettingsTab(8));
            }
            "settings_battery" => {
                app::post(AppEvent::ToggleSettingsTab(9));
            }
            "settings_input" => {
                app::post(AppEvent::ToggleSettingsTab(10));
            }
            "settings_privacy" => {
                app::post(AppEvent::ToggleSettingsTab(11));
            }
            "finder" | "files" => {
                app::post(AppEvent::ToggleFinder);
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
