//! Apple iOS 26 / macOS Tahoe 26 Crystal Liquid Glass palette & geometry constants.

use crate::gfx::Color;

// Apple Display-P3-inspired electric vibrant system colours
pub const APPLE_BLUE: Color = Color::hex(0x1490FF);
pub const APPLE_GREEN: Color = Color::hex(0x2CE660);
pub const APPLE_ORANGE: Color = Color::hex(0xFFA814);
pub const APPLE_PURPLE: Color = Color::hex(0xD066FF);
pub const APPLE_RED: Color = Color::hex(0xFF4B40);
pub const APPLE_YELLOW: Color = Color::hex(0xFFE01F);
pub const APPLE_TEAL: Color = Color::hex(0x40E2FF);

// Crisp luminous neutrals for crystal Liquid Glass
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
