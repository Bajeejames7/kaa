//! `%APPDATA%\kaa\config.toml`. Written with defaults (importing Windows taskbar pins) on first run.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub bar: BarConfig,
    pub dock: DockConfig,
    pub widgets: WidgetsConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortcutItem {
    pub label: String,
    pub path: String,
    /// Optional 6-digit hex color (e.g. "0A84FF").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Optional Segoe Fluent Icons glyph hex codepoint (e.g. "E7F4").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

impl Default for ShortcutItem {
    fn default() -> Self {
        ShortcutItem { label: "Folder".into(), path: "explorer.exe".into(), color: None, icon: None }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetsConfig {
    /// Native Rust iOS 26 / macOS Tahoe Liquid Glass desktop widgets.
    pub enabled: bool,
    /// Name shown in the weather greeting strip (empty = Windows account name).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub greeting_name: String,
    /// Short 3-5 char label on the analog clock dial (empty = derived from city or "LOCAL").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub clock_label: String,
    /// City or "lat,lon" for wttr.in weather (empty = automatic IP location).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub weather_location: String,
    /// Optional external location file (`Lat=`, `Lon=`, `Place=`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub weather_location_file: String,
    /// Optional local router monitor base URL (e.g. "http://127.0.0.1:8790").
    /// When empty, the Network widget displays live Windows Wi-Fi / Ethernet status.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub router_widget_url: String,
    /// Optional helper script to start the local router monitor backend when offline.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub router_backend_script: String,
    /// Optional custom script for the Focus widget toggle.
    /// When empty, toggles Windows 11 Do Not Disturb (Focus Assist) directly.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub movie_night_script: String,
    /// Optional state file path for the custom Focus/Movie Night toggle.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub movie_night_state_file: String,
    /// Up to 8 quick-access folder shortcuts (empty = default Windows user folders).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shortcuts: Vec<ShortcutItem>,
}

impl Default for WidgetsConfig {
    fn default() -> Self {
        WidgetsConfig {
            enabled: true,
            greeting_name: String::new(),
            clock_label: String::new(),
            weather_location: String::new(),
            weather_location_file: String::new(),
            router_widget_url: String::new(),
            router_backend_script: String::new(),
            movie_night_script: String::new(),
            movie_night_state_file: String::new(),
            shortcuts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    pub enabled: bool,
    /// DIP (28 DIP matches macOS menu bar).
    pub height: f32,
    pub blur: bool,
    /// macOS Tahoe style: no bar background at all, text sits on the wallpaper.
    /// Set false to get the frosted glass strip back.
    pub clear: bool,
    pub clock_24h: bool,
    pub show_seconds: bool,
    /// Show macOS traffic-light window controls in the top menu bar.
    pub traffic_lights: bool,
    /// Prototype: cover the focused window's own `_ □ ✕` buttons with macOS traffic lights.
    pub window_lights: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoHideMode {
    /// Visible on desktop; smoothly hides when a window overlaps the dock, reveals on bottom-edge hover.
    Intelligent,
    /// Always hides until cursor touches the bottom edge of the screen.
    Always,
    /// Always visible, floating over windows without reserving full-width side strips.
    Never,
}

impl Default for AutoHideMode {
    fn default() -> Self {
        AutoHideMode::Intelligent
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DockConfig {
    pub enabled: bool,
    /// Resting icon size, DIP.
    pub icon_size: f32,
    /// Peak icon size under the cursor, DIP. Set equal to icon_size to disable.
    pub magnified_size: f32,
    /// Hide the Windows taskbar while kaa runs (restored on exit).
    pub hide_taskbar: bool,
    /// macOS-style auto-hide behaviour (no wasted empty strips to the sides of the dock).
    pub auto_hide: AutoHideMode,
    /// Apps pinned to the dock: .exe paths, .lnk shortcuts or AUMIDs
    /// (e.g. "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App").
    pub pinned: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            bar: BarConfig::default(),
            dock: DockConfig::default(),
            widgets: WidgetsConfig::default(),
        }
    }
}

impl Default for BarConfig {
    fn default() -> Self {
        BarConfig {
            enabled: true,
            height: 28.0,
            blur: true,
            clear: true,
            clock_24h: false,
            show_seconds: false,
            traffic_lights: true,
            window_lights: false,
        }
    }
}

fn fallback_pins() -> Vec<String> {
    vec![
        "explorer.exe".into(),
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe".into(),
        "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".into(),
        "ms-settings:".into(),
    ]
}

impl Default for DockConfig {
    fn default() -> Self {
        let imported = crate::sys::apps::import_windows_taskbar_pins();
        DockConfig {
            enabled: true,
            icon_size: 40.0,
            magnified_size: 56.0,
            hide_taskbar: true,
            auto_hide: AutoHideMode::Intelligent,
            pinned: if imported.is_empty() { fallback_pins() } else { imported },
        }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("kaa")
}

pub fn load() -> Config {
    let path = dir().join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(s) => toml::from_str(&s).unwrap_or_default(),
        Err(_) => {
            let cfg = Config::default();
            let _ = std::fs::create_dir_all(dir());
            if let Ok(s) = toml::to_string_pretty(&cfg) {
                let _ = std::fs::write(&path, s);
            }
            cfg
        }
    }
}
