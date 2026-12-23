//! `%APPDATA%\kaa\config.toml`. Written with defaults (importing Windows taskbar pins) on first run.
//! Supports live in-process hot-reload via `current()` / `update(...)` + `AppEvent::ConfigChanged`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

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
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        AppearanceConfig {
            mode: ThemeMode::Auto,
            accent: AccentColor::Blue,
            glass_style: GlassAppearance::Clear,
            extra: toml::Table::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Show top-right macOS Liquid Glass notification banners (suppressing Windows' bottom-right toast).
    pub banners: bool,
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        NotificationsConfig { banners: true, extra: toml::Table::new() }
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
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
}

impl Default for FinderConfig {
    fn default() -> Self {
        FinderConfig {
            use_for_shortcuts: true,
            show_hidden: false,
            grid_view: false,
            extra: toml::Table::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsConfig {
    /// Open kaa macOS System Settings for Win+I, Dock Settings icon, and Spotlight.
    pub use_for_shortcuts: bool,
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
}

impl Default for SettingsConfig {
    fn default() -> Self {
        SettingsConfig {
            use_for_shortcuts: true,
            extra: toml::Table::new(),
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
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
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
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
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
            extra: toml::Table::new(),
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
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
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
    /// Unknown keys from `config.toml`, kept so a save never drops them.
    #[serde(flatten, default, skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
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
            extra: toml::Table::new(),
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
            extra: toml::Table::new(),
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
            extra: toml::Table::new(),
        }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("kaa")
}

fn config_path() -> PathBuf {
    dir().join("config.toml")
}

static LIVE_CONFIG: OnceLock<Mutex<Config>> = OnceLock::new();
/// Set when `config.toml` exists but could not be read or parsed. While set,
/// nothing is written back, so a typo in the file is never replaced by defaults.
static LOAD_FAILED: AtomicBool = AtomicBool::new(false);
/// Modification time of `config.toml` as of our last load or save.
static KNOWN_MTIME: Mutex<Option<SystemTime>> = Mutex::new(None);
/// Lock-free copies of hot flags read from hooks and other threads.
static FINDER_SHORTCUTS: AtomicBool = AtomicBool::new(true);
static SETTINGS_SHORTCUTS: AtomicBool = AtomicBool::new(true);

fn live_slot() -> &'static Mutex<Config> {
    LIVE_CONFIG.get_or_init(|| {
        let cfg = load_from_disk();
        sync_atomics(&cfg);
        Mutex::new(cfg)
    })
}

fn sync_atomics(cfg: &Config) {
    FINDER_SHORTCUTS.store(cfg.finder.use_for_shortcuts, Ordering::Relaxed);
    SETTINGS_SHORTCUTS.store(cfg.settings.use_for_shortcuts, Ordering::Relaxed);
}

/// Open folders in kaa Finder instead of File Explorer (lock-free).
pub fn finder_use_for_shortcuts() -> bool {
    FINDER_SHORTCUTS.load(Ordering::Relaxed)
}

/// Open kaa System Settings instead of Windows Settings (lock-free).
pub fn settings_use_for_shortcuts() -> bool {
    SETTINGS_SHORTCUTS.load(Ordering::Relaxed)
}

/// True when `config.toml` could not be parsed; saving is disabled until it is fixed.
pub fn load_failed() -> bool {
    LOAD_FAILED.load(Ordering::Relaxed)
}

fn parse_toml_bom_safe(raw: &str) -> Result<Config, toml::de::Error> {
    let clean = raw.trim_start_matches('\u{FEFF}');
    toml::from_str(clean)
}

fn file_mtime() -> Option<SystemTime> {
    std::fs::metadata(config_path()).and_then(|m| m.modified()).ok()
}

fn set_known_mtime(t: Option<SystemTime>) {
    if let Ok(mut g) = KNOWN_MTIME.lock() {
        *g = t;
    }
}

fn known_mtime() -> Option<SystemTime> {
    KNOWN_MTIME.lock().ok().and_then(|g| *g)
}

/// Read and parse `config.toml`. `None` means the file exists but is broken
/// (or unreadable): LOAD_FAILED is set and a copy goes to `config.toml.bak`.
fn try_read_disk() -> Option<Config> {
    let path = config_path();
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            LOAD_FAILED.store(false, Ordering::Relaxed);
            let cfg = Config::default();
            let _ = save_to_disk(&cfg);
            return Some(cfg);
        }
        Err(e) => {
            crate::log::error(&format!("config: cannot read {}: {e}; saving disabled", path.display()));
            LOAD_FAILED.store(true, Ordering::Relaxed);
            return None;
        }
    };
    let mtime = file_mtime();
    let parsed = String::from_utf8(bytes)
        .map_err(|e| e.to_string())
        .and_then(|s| parse_toml_bom_safe(&s).map_err(|e| e.to_string()));
    match parsed {
        Ok(cfg) => {
            LOAD_FAILED.store(false, Ordering::Relaxed);
            set_known_mtime(mtime);
            Some(cfg)
        }
        Err(e) => {
            crate::log::error(&format!(
                "config: parse error in {}: {e}; using defaults, saving disabled until fixed (copy in config.toml.bak)",
                path.display()
            ));
            let _ = std::fs::copy(&path, dir().join("config.toml.bak"));
            LOAD_FAILED.store(true, Ordering::Relaxed);
            set_known_mtime(mtime);
            None
        }
    }
}

fn load_from_disk() -> Config {
    try_read_disk().unwrap_or_default()
}

/// Atomic write (temp file + rename). Refused while the on-disk file is broken.
fn save_to_disk(cfg: &Config) -> bool {
    if LOAD_FAILED.load(Ordering::Relaxed) {
        return false;
    }
    let _ = std::fs::create_dir_all(dir());
    let path = config_path();
    let tmp = dir().join("config.toml.tmp");
    let Ok(s) = toml::to_string_pretty(cfg) else {
        return false;
    };
    if std::fs::write(&tmp, s.as_bytes()).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    // std::fs::rename is MoveFileExW(MOVEFILE_REPLACE_EXISTING) on Windows.
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    set_known_mtime(file_mtime());
    true
}

/// If `config.toml` was edited since our last load/save, pull it into `live`.
fn reload_if_changed(live: &mut Config) {
    let changed = match (file_mtime(), known_mtime()) {
        (Some(d), Some(k)) => d > k,
        (Some(_), None) => true,
        _ => false,
    };
    if changed {
        if let Some(cfg) = try_read_disk() {
            *live = cfg;
        }
    }
}

/// Load config from disk and initialize the live shared copy.
pub fn load() -> Config {
    if LIVE_CONFIG.get().is_none() {
        // First call: initialising the slot reads the file once.
        return current();
    }
    let cfg = load_from_disk();
    if let Ok(mut g) = live_slot().lock() {
        *g = cfg.clone();
    }
    sync_atomics(&cfg);
    cfg
}

/// Return a snapshot of the current live config.
pub fn current() -> Config {
    live_slot().lock().map(|g| g.clone()).unwrap_or_default()
}

/// Mutate the live config, persist cleanly (UTF-8, no BOM) to `config.toml`,
/// sync theme state, and return the updated copy. Edits made to the file by
/// hand since our last write are loaded first, so they are not overwritten.
pub fn update<F: FnOnce(&mut Config)>(f: F) -> Config {
    let next = {
        let mut g = live_slot().lock().unwrap_or_else(|e| e.into_inner());
        reload_if_changed(&mut g);
        f(&mut g);
        let next = g.clone();
        let _ = save_to_disk(&next);
        next
    };
    sync_atomics(&next);
    crate::theme::sync_from_config(&next.appearance);
    next
}

/// Mutate the live config without writing the file (e.g. while a slider is
/// dragged). Call `save_current()` afterwards to persist.
pub fn update_memory<F: FnOnce(&mut Config)>(f: F) -> Config {
    let next = {
        let mut g = live_slot().lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g);
        g.clone()
    };
    sync_atomics(&next);
    crate::theme::sync_from_config(&next.appearance);
    next
}

/// Persist the live config. False if saving is disabled (broken file) or the write failed.
pub fn save_current() -> bool {
    let g = live_slot().lock().unwrap_or_else(|e| e.into_inner());
    save_to_disk(&g)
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

    #[test]
    fn config_keeps_unknown_keys() {
        let raw = "future_key = 1\n[bar]\nclock_24h = true\nnew_bar_opt = \"x\"\n";
        let cfg = parse_toml_bom_safe(raw).expect("parse");
        assert!(cfg.extra.contains_key("future_key"));
        assert!(cfg.bar.extra.contains_key("new_bar_opt"));
        let out = toml::to_string_pretty(&cfg).expect("serialize");
        assert!(out.contains("future_key"));
        assert!(out.contains("new_bar_opt"));
    }
}
