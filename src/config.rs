//! `%APPDATA%\kaa\config.toml`. Written with defaults (importing Windows taskbar pins) on first run.
//! Supports live in-process hot-reload via `current()` / `update(...)` + `AppEvent::ConfigChanged`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow Windows 11 Dark / Light Mode automatically.
    Auto,
    Dark,
    Light,
}

impl Default for ThemeMode {
    fn default() -> Self {
        ThemeMode::Auto
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccentColor {
    Blue,
    Purple,
    Pink,
    Red,
    Orange,
    Yellow,
    Green,
    Graphite,
}

impl Default for AccentColor {
    fn default() -> Self {
        AccentColor::Blue
    }
}

impl AccentColor {
    pub const ALL: [AccentColor; 8] = [
        AccentColor::Blue,
        AccentColor::Purple,
        AccentColor::Pink,
        AccentColor::Red,
        AccentColor::Orange,
        AccentColor::Yellow,
        AccentColor::Green,
        AccentColor::Graphite,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AccentColor::Blue => "Blue",
            AccentColor::Purple => "Purple",
            AccentColor::Pink => "Pink",
            AccentColor::Red => "Red",
            AccentColor::Orange => "Orange",
            AccentColor::Yellow => "Yellow",
            AccentColor::Green => "Green",
            AccentColor::Graphite => "Graphite",
        }
    }

    pub fn hex_rgb(self) -> u32 {
        match self {
            AccentColor::Blue => 0x1490FF,
            AccentColor::Purple => 0xBF5AF2,
            AccentColor::Pink => 0xFF375F,
            AccentColor::Red => 0xFF4B40,
            AccentColor::Orange => 0xFF9F0A,
            AccentColor::Yellow => 0xFFD60A,
            AccentColor::Green => 0x2CE660,
            AccentColor::Graphite => 0x8E8E93,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlassAppearance {
    /// macOS Tahoe 26 Clear Liquid Glass (maximum refraction & transparency).
    Clear,
    /// macOS Tahoe 26 Tinted Liquid Glass (higher legibility & subtle frosted body).
    Tinted,
    /// Reduce Transparency (nearly solid surfaces for maximum readability).
    Opaque,
}

impl Default for GlassAppearance {
    fn default() -> Self {
        GlassAppearance::Clear
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub mode: ThemeMode,
    pub accent: AccentColor,
    pub glass_style: GlassAppearance,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        AppearanceConfig {
            mode: ThemeMode::Auto,
            accent: AccentColor::Blue,
            glass_style: GlassAppearance::Clear,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Show top-right macOS Liquid Glass notification banners (suppressing Windows' bottom-right toast).
    pub banners: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        NotificationsConfig { banners: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FinderConfig {
    /// Open folders from Go menu, Desktop Shortcuts, and Spotlight in kaa Finder.
    pub use_for_shortcuts: bool,
    /// Show hidden files/folders (dotfiles & Windows FILE_ATTRIBUTE_HIDDEN).
    pub show_hidden: bool,
    /// Default view mode: true = Icon Grid, false = List View.
    pub grid_view: bool,
}

impl Default for FinderConfig {
    fn default() -> Self {
        FinderConfig {
            use_for_shortcuts: true,
            show_hidden: false,
            grid_view: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsConfig {
    /// Open kaa macOS System Settings for Win+I, Dock Settings icon, and Spotlight.
    pub use_for_shortcuts: bool,
}

impl Default for SettingsConfig {
    fn default() -> Self {
        SettingsConfig {
            use_for_shortcuts: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub appearance: AppearanceConfig,
    pub bar: BarConfig,
    pub dock: DockConfig,
    pub widgets: WidgetsConfig,
    pub notifications: NotificationsConfig,
    pub finder: FinderConfig,
    pub settings: SettingsConfig,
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
    /// Show battery percentage text beside the macOS battery capsule.
    pub show_battery_percent: bool,
    /// Show the macOS Liquid Glass Dynamic Island music pill in the top center.
    pub dynamic_island: bool,
    /// Show macOS traffic-light window controls in the top menu bar.
    pub traffic_lights: bool,
    /// Cover open windows' own `_ □ ✕` buttons with macOS traffic lights.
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
            appearance: AppearanceConfig::default(),
            bar: BarConfig::default(),
            dock: DockConfig::default(),
            widgets: WidgetsConfig::default(),
            notifications: NotificationsConfig::default(),
            finder: FinderConfig::default(),
            settings: SettingsConfig::default(),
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
            show_battery_percent: true,
            dynamic_island: true,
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

static LIVE_CONFIG: OnceLock<Mutex<Config>> = OnceLock::new();

fn live_slot() -> &'static Mutex<Config> {
    LIVE_CONFIG.get_or_init(|| Mutex::new(load_from_disk()))
}

fn parse_toml_bom_safe(raw: &str) -> Result<Config, toml::de::Error> {
    let clean = raw.trim_start_matches('\u{FEFF}');
    toml::from_str(clean)
}

fn load_from_disk() -> Config {
    let path = dir().join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(s) => parse_toml_bom_safe(&s).unwrap_or_default(),
        Err(_) => {
            let cfg = Config::default();
            let _ = save_to_disk(&cfg);
            cfg
        }
    }
}

fn save_to_disk(cfg: &Config) -> bool {
    let _ = std::fs::create_dir_all(dir());
    let path = dir().join("config.toml");
    if let Ok(s) = toml::to_string_pretty(cfg) {
        std::fs::write(&path, s.as_bytes()).is_ok()
    } else {
        false
    }
}

/// Load config from disk and initialize the live shared copy.
pub fn load() -> Config {
    let cfg = load_from_disk();
    if let Ok(mut g) = live_slot().lock() {
        *g = cfg.clone();
    }
    cfg
}

/// Return a snapshot of the current live config.
pub fn current() -> Config {
    live_slot().lock().map(|g| g.clone()).unwrap_or_default()
}

/// Mutate the live config, persist cleanly (UTF-8, no BOM) to `config.toml`,
/// sync theme state, and return the updated copy.
pub fn update<F: FnOnce(&mut Config)>(f: F) -> Config {
    let next = {
        let mut g = live_slot().lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g);
        g.clone()
    };
    let _ = save_to_disk(&next);
    crate::theme::sync_from_config(&next.appearance);
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_handles_utf8_bom_and_defaults() {
        let with_bom = "\u{FEFF}[bar]\nclock_24h = true\nwindow_lights = true\n";
        let cfg = parse_toml_bom_safe(with_bom).expect("BOM-prefixed config should parse");
        assert!(cfg.bar.clock_24h);
        assert!(cfg.bar.window_lights);
        assert!(cfg.bar.show_battery_percent);
        assert_eq!(cfg.appearance.mode, ThemeMode::Auto);
        assert_eq!(cfg.appearance.accent, AccentColor::Blue);
        assert_eq!(cfg.appearance.glass_style, GlassAppearance::Clear);
        assert!(cfg.notifications.banners);
    }
}
