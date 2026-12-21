//! Popup panels: Control Centre and the top-left power/system menu.
//!
//! Each popup is a hidden activatable topmost Surface backed by a Glass
//! window. Setting `KAA_OPEN=cc` or `KAA_OPEN=power` opens that panel right
//! at startup (useful for automated screenshots).

mod control_center;
mod power_menu;

use windows::core::Result;

use crate::app::{self, AppEvent};
use crate::monitor;

pub fn create() -> Result<()> {
    let _cc = control_center::create()?;
    let _power = power_menu::create()?;

    if let Ok(which) = std::env::var("KAA_OPEN") {
        let mon = monitor::primary();
        let s = mon.scale;
        let bar_bottom = (30.0 * s).round() as i32;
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
            _ => {}
        }
    }

    Ok(())
}
