//! Apple iOS 26 / macOS Tahoe 26 Crystal Liquid Glass palette, adaptive Light/Dark
//! theme engine, user accent color, and geometry constants.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::config::{AccentColor, AppearanceConfig, GlassAppearance, ThemeMode};
use crate::gfx::Color;

// Apple Display-P3-inspired electric vibrant system colours
pub const APPLE_BLUE: Color = Color::hex(0x1490FF);
pub const APPLE_GREEN: Color = Color::hex(0x2CE660);
pub const APPLE_ORANGE: Color = Color::hex(0xFFA814);
pub const APPLE_PURPLE: Color = Color::hex(0xD066FF);
pub const APPLE_RED: Color = Color::hex(0xFF4B40);
pub const APPLE_YELLOW: Color = Color::hex(0xFFE01F);
pub const APPLE_TEAL: Color = Color::hex(0x40E2FF);
pub const APPLE_PINK: Color = Color::hex(0xFF375F);

// Crisp luminous neutrals (legacy constants kept for backwards compatibility)
pub const CRUST: Color = Color::hex(0x0B0D14);
pub const MANTLE: Color = Color::hex(0x131620);
pub const BASE: Color = Color::hex(0x1A1D28);
pub const SURFACE0: Color = Color::hex(0x2A2E3D);
pub const SURFACE1: Color = Color::hex(0x3B4054);
pub const SURFACE2: Color = Color::hex(0x4E546B);
pub const OVERLAY0: Color = Color::hexa(0xFFFFFF, 0.46);
pub const OVERLAY1: Color = Color::hexa(0xFFFFFF, 0.62);
pub const SUBTEXT0: Color = Color::hexa(0xFFFFFF, 0.74);
pub const SUBTEXT1: Color = Color::hexa(0xFFFFFF, 0.88);
pub const TEXT: Color = Color::hex(0xFFFFFF);

pub const LAVENDER: Color = Color::hex(0xA5B8FF);
pub const BLUE: Color = APPLE_BLUE;
pub const SAPPHIRE: Color = APPLE_TEAL;
pub const TEAL: Color = APPLE_TEAL;
pub const GREEN: Color = APPLE_GREEN;
pub const YELLOW: Color = APPLE_YELLOW;
pub const PEACH: Color = APPLE_ORANGE;
pub const RED: Color = APPLE_RED;
pub const MAUVE: Color = APPLE_PURPLE;

pub const ACCENT: Color = APPLE_BLUE;

/// Fallback DWM acrylic tint if WinRT Composition isn't available.
pub const GLASS_TINT: Color = Color::hexa(0x1C2230, 0.28);
/// Hover highlight on Liquid Glass surfaces.
pub const HOVER: Color = Color::hexa(0xFFFFFF, 0.18);
/// Subtle separator / edge hairline.
pub const EDGE: Color = Color::hexa(0xFFFFFF, 0.24);

/// Corner radii (DIP) — iOS 26 / macOS Tahoe 26 ultra-rounded pill geometry.
pub const DOCK_RADIUS: f32 = 22.0;
pub const PANEL_RADIUS: f32 = 24.0;
pub const CARD_RADIUS: f32 = 16.0;
pub const MENU_RADIUS: f32 = 16.0;

// ---------------------------------------------------------------- Live adaptive theme state

static IS_DARK: AtomicBool = AtomicBool::new(true);
static ACCENT_IDX: AtomicU8 = AtomicU8::new(0);
static GLASS_STYLE: AtomicU8 = AtomicU8::new(0); // 0 = Clear, 1 = Tinted, 2 = Opaque

/// Sync runtime theme atomics from `AppearanceConfig` (and Windows registry if `Auto`).
pub fn sync_from_config(cfg: &AppearanceConfig) {
    let dark = match cfg.mode {
        ThemeMode::Auto => crate::sys::appearance::is_windows_dark(),
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
    };
    IS_DARK.store(dark, Ordering::Relaxed);

    let a_idx = AccentColor::ALL.iter().position(|&c| c == cfg.accent).unwrap_or(0) as u8;
    ACCENT_IDX.store(a_idx, Ordering::Relaxed);

    let g_idx = match cfg.glass_style {
        GlassAppearance::Clear => 0,
        GlassAppearance::Tinted => 1,
        GlassAppearance::Opaque => 2,
    };
    GLASS_STYLE.store(g_idx, Ordering::Relaxed);
}

/// Directly set the effective dark/light flag (used during instant toggle).
pub fn set_dark_now(dark: bool) {
    IS_DARK.store(dark, Ordering::Relaxed);
}

#[inline]
pub fn is_dark() -> bool {
    IS_DARK.load(Ordering::Relaxed)
}

#[inline]
pub fn is_light() -> bool {
    !is_dark()
}

#[inline]
pub fn accent_enum() -> AccentColor {
    let idx = ACCENT_IDX.load(Ordering::Relaxed) as usize;
    AccentColor::ALL.get(idx).copied().unwrap_or(AccentColor::Blue)
}

#[inline]
pub fn accent() -> Color {
    Color::hex(accent_enum().hex_rgb())
}

/// Ink to draw on top of an accent-filled pill/selection: dark on bright
/// accents (Yellow, Green, Orange) so labels stay readable, else white.
#[inline]
pub fn accent_ink() -> Color {
    let c = accent();
    let lum = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    if lum > 0.6 { Color::hex(0x141824) } else { Color::WHITE }
}

#[inline]
pub fn glass_appearance() -> GlassAppearance {
    match GLASS_STYLE.load(Ordering::Relaxed) {
        1 => GlassAppearance::Tinted,
        2 => GlassAppearance::Opaque,
        _ => GlassAppearance::Clear,
    }
}

// ---------------------------------------------------------------- Adaptive semantic palette

/// Primary foreground ink on Liquid Glass panels (white in Dark, crisp charcoal in Light).
#[inline]
pub fn text() -> Color {
    if is_dark() { Color::WHITE } else { Color::hex(0x141824) }
}

/// Secondary readable label ink.
#[inline]
pub fn subtext() -> Color {
    if is_dark() { Color::hexa(0xFFFFFF, 0.86) } else { Color::hexa(0x1C2233, 0.80) }
}

/// Tertiary subtitle / metadata ink.
#[inline]
pub fn subtext_dim() -> Color {
    if is_dark() { Color::hexa(0xFFFFFF, 0.72) } else { Color::hexa(0x283044, 0.66) }
}

/// Muted hint / placeholder ink.
#[inline]
pub fn muted() -> Color {
    if is_dark() { Color::hexa(0xFFFFFF, 0.54) } else { Color::hexa(0x2D354A, 0.52) }
}

/// Hairline separator between rows or sections.
#[inline]
pub fn divider() -> Color {
    if is_dark() { Color::hexa(0xFFFFFF, 0.12) } else { Color::hexa(0x141C2E, 0.12) }
}

/// Hover highlight fill on rows/buttons inside a Liquid Glass panel.
#[inline]
pub fn hover_fill() -> Color {
    if is_dark() { Color::hexa(0xFFFFFF, 0.15) } else { Color::hexa(0x141C2E, 0.09) }
}

/// Idle circular/pill button fill (e.g. inactive Wi-Fi/BT circle or icon button).
#[inline]
pub fn pill_idle() -> Color {
    if is_dark() { Color::hexa(0xFFFFFF, 0.14) } else { Color::hexa(0x141C2E, 0.10) }
}

/// Subtle recessed input / track trough fill.
#[inline]
pub fn trough_fill() -> Color {
    if is_dark() { Color::BLACK.alpha(0.32) } else { Color::hexa(0x1A2236, 0.14) }
}

/// Subtle recessed border.
#[inline]
pub fn trough_border() -> Color {
    if is_dark() { Color::WHITE.alpha(0.16) } else { Color::hexa(0x1A2236, 0.18) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_dark_and_light_palette_contrast() {
        set_dark_now(true);
        assert!(is_dark());
        assert!(text().r > 0.9);
        set_dark_now(false);
        assert!(is_light());
        assert!(text().r < 0.2);
        set_dark_now(true);
    }
}
