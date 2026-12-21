//! Catppuccin Mocha, to match James's Rainmeter widgets.

use crate::gfx::Color;

pub const CRUST: Color = Color::hex(0x11111b);
pub const MANTLE: Color = Color::hex(0x181825);
pub const BASE: Color = Color::hex(0x1e1e2e);
pub const SURFACE0: Color = Color::hex(0x313244);
pub const SURFACE1: Color = Color::hex(0x45475a);
pub const SURFACE2: Color = Color::hex(0x585b70);
pub const OVERLAY0: Color = Color::hex(0x6c7086);
pub const OVERLAY1: Color = Color::hex(0x7f849c);
pub const SUBTEXT0: Color = Color::hex(0xa6adc8);
pub const SUBTEXT1: Color = Color::hex(0xbac2de);
pub const TEXT: Color = Color::hex(0xcdd6f4);
pub const LAVENDER: Color = Color::hex(0xb4befe);
pub const BLUE: Color = Color::hex(0x89b4fa);
pub const SAPPHIRE: Color = Color::hex(0x74c7ec);
pub const TEAL: Color = Color::hex(0x94e2d5);
pub const GREEN: Color = Color::hex(0xa6e3a1);
pub const YELLOW: Color = Color::hex(0xf9e2af);
pub const PEACH: Color = Color::hex(0xfab387);
pub const RED: Color = Color::hex(0xf38ba8);
pub const MAUVE: Color = Color::hex(0xcba6f7);

/// Tint laid over acrylic blur for bar/dock/popups.
pub const GLASS_TINT: Color = Color::hexa(0x1e1e2e, 0.55);
/// Hover highlight for bar items / buttons.
pub const HOVER: Color = Color::hexa(0xcdd6f4, 0.12);
/// Thin edge drawn around glass panels for definition.
pub const EDGE: Color = Color::hexa(0xcdd6f4, 0.10);

pub const ACCENT: Color = BLUE;

/// Popup panel corner radius (DIP), matching Win11 DWM DWMWCP_ROUND.
pub const PANEL_RADIUS: f32 = 8.0;
