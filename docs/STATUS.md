# kaa status (2026-12-21)

Native Rust macOS Tahoe 26 / iOS 26 Liquid Glass shell overlay for Windows 11.

## Working

- **GPU Crystal Liquid Glass engine (`src/glass.rs`, `src/gfx.rs`, `src/surface.rs`, `src/pacer.rs`)**:
  - Real `Windows.UI.Composition` `HostBackdropBrush` -> `Saturation (1.92 to 1.98)` -> `GaussianBlur (13 to 16.5 px)` with `DWMWA_USE_HOSTBACKDROPBRUSH` and `ContainerVisual` clipped to anti-aliased `CompositionRoundedRectangleGeometry`.
  - Display-synced `DwmFlush()` VSync animation pacer (`src/pacer.rs`) with Apple response/damping spring physics (`Spring::apple`, `Spring::tracking`).
  - Ultra-lean RAM architecture: lazy `1x1` hidden swapchains, tight `736x624` desktop widget bounding box (vs full-screen `1920x1052`), `<=720px` downscaled Genie snapshots (capped at 4 with dead-HWND pruning), 64-entry icon/font cache caps, and automatic `IDXGIDevice3::Trim()` + Win32 working-set trimming.
  - Prismatic iOS 26 chromatic specular rim catchlights, luminous optical lens fill, Display-P3-inspired vivid Apple accent colors, and pre-baked anti-aliased 22% macOS rounded app icon corners.
- **Native Rust Liquid Glass Desktop Widgets (`src/widgets/mod.rs`, `src/widgets/telemetry.rs`)**:
  - Replaces Rainmeter inside `kaa` using ONE shared desktop-pinned (`HWND_BOTTOM`) Composition glass layer and ONE Direct2D surface (~36 MB private total for all of `kaa` + widgets, replacing ~21 MB private / 70 MB WS / high-CPU Rainmeter).
  - Authentic macOS Tahoe 26 / iOS 26 desktop widget grid (24 DIP Apple squircle corners, Small 164x164, Medium 344x152, Large 356x396) stacked cleanly in two left-aligned columns so the entire right side stays open for Control Centre, Notification Center, Battery, and Wi-Fi popovers: Apple Weather, Apple Analog Clock, Apple Calendar, Apple Batteries & System Rings, Apple Focus / Movie Night toggle, Apple Network Monitor, and Apple Shortcuts 2x4 Finder folder tiles.
  - Change-detected timers synced to minute boundaries, and zero polling/repaints when a maximised window occludes the desktop.
- **Top menu bar (`src/bar/mod.rs`, `src/panels/traffic_lights.rs`, `src/appbar.rs`)**:
  - 28 DIP crystal Liquid Glass bar with persistent top AppBar anchor (`kaa_appbar_anchor`) and window rescue so window controls are never hidden behind the bar.
  - Vector Apple logo (Power/System menu), active app name + `Go` / `Window` / `Help` anchors, configurable macOS traffic-light window controls (`bar.traffic_lights` in `config.toml`), tray peek (`^`), vector macOS Battery capsule, vector 4-level Wi-Fi strength arcs, Spotlight Search icon, vector Control Centre icon, and minute-synced Date & Time.
- **Dock & 60 fps macOS Genie Effect (`src/dock/mod.rs`, `src/dock/genie.rs`, `src/dock/taskbar.rs`, `src/sys/apps.rs`)**:
  - Imports real pinned Windows 11 taskbar apps in exact order from `Taskband\Favorites` (`.lnk` shortcuts and UWP/MSIX AUMIDs).
  - Intelligent macOS auto-hide (no wasted empty strips to the sides of the dock), permanent `Shell_TrayWnd` hiding with guard process and panic restore.
  - Zero-lag GPU-offset rounded backdrop animation (`set_visual_rect_px`), `WM_NCHITTEST` click-through, leftmost macOS Launchpad / Apps launcher icon (opens Spotlight / Quick Apps Grid), smooth continuous dock magnification (`40 to 56 DIP`), live DWM window previews, right-click menu, and Recycle Bin.
  - 60 fps 36-slice GPU macOS Genie minimize & restore funnel with DWM transition suppression and seamless handoff overlap (single pop-out, zero double-pop, 1x1 idle swapchain).
  - Genie also plays for a window's own `_` titlebar button: a `WH_MOUSE_LL` press over the caption pre-captures the window and suppresses DWM's shrink, `WM_NCHITTEST` skips max/close presses, and `EVENT_SYSTEM_MINIMIZESTART` starts the funnel (precapture expires after ~0.9 s if no minimize follows).
  - `Win+Down` on a normal (unsnapped, unmaximized) window plays Genie too (`src/sys/winkey.rs` swallows the key and chords Explorer so Start stays shut); maximized and snapped windows keep Windows' own restore / re-snap.
  - Prototype `bar.window_lights` (off by default, `src/panels/window_lights.rs`): every open captioned window (up to 12) gets a no-activate overlay stacked directly above it (inserted after the window that precedes it in z-order), covering its own `_ □ ✕` strip (`DWMWA_CAPTION_BUTTON_BOUNDS`, 138x32 DIP fallback) in its sampled title bar colour with red / yellow / green orbs (close, Genie minimize, zoom); inactive windows show grey orbs that light up on hover. A hidden controller rescans on foreground/show/hide/minimize/cloak events and per-process `EVENT_OBJECT_LOCATIONCHANGE` hooks move overlays, including mid-drag. Snap Layouts hover on the zoom button is lost.
- **macOS Popovers & Drawers (`src/panels/`)**:
  - **Spotlight Search + Quick Apps Grid** (`spotlight.rs`, `sys/winkey.rs`): standalone `Win` key tap (preserving all `Win+<key>` shortcuts) or `Alt+Space` -> 4x2 Quick Apps Grid when empty; two-pane grouped Spotlight + Quick Look folder/app preview + live math calculator when typing.
  - **Notification Center + Live macOS Notification Banners** (`notifications.rs`, `notif_banner.rs`): interactive monthly calendar + universal real-time Windows 11 toast interception (`FindFirstChangeNotificationW` on `wpndatabase.db` + `winsqlite3.dll`, suppressing Windows' bottom-right `New notification` `CoreWindow` while `kaa` runs and sliding in top-right Liquid Glass banners for every app, respecting Focus / Do Not Disturb).
  - **Battery Popover**, **Wi-Fi Popover** (with inline macOS password sheet using `WlanSetProfile` + `WlanConnect` to join brand-new Wi-Fi networks directly inside `kaa`), **Control Centre** (with expandable Personal Hotspot drawer showing SSID, password, and live connected clients via `GetTetheringClients()`), **About This PC** (`about_pc.rs` native macOS Liquid Glass hardware dialog), and **Apple System / Power Menu**.
