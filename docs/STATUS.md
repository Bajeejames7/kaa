# kaa status (2026-12-21)

Native Rust macOS Tahoe 26 / iOS 26 Liquid Glass shell overlay for Windows 11.

## Working

- **GPU Crystal Liquid Glass engine (`src/glass.rs`, `src/gfx.rs`)**:
  - Real `Windows.UI.Composition` `HostBackdropBrush` -> `Saturation (2.0x)` -> `GaussianBlur` clipped to anti-aliased `CompositionRoundedRectangleGeometry` (arbitrary 16-24 DIP capsule radii, bypassing Win11's 8 DIP `DWMWCP_ROUND` limit).
  - Double-bevel specular rim catchlights, luminous optical lens fill, zero per-frame `PushLayer` overhead, coalesced `Present(0, 0)` swapchains, and pre-baked anti-aliased 22% macOS rounded app icon corners.
- **Top menu bar (`src/bar/mod.rs`)**:
  - 28 DIP crystal Liquid Glass bar, vector Apple logo (Power/System menu), normalised active app title (`Terminal`, `Finder`, `Microsoft Edge`, etc.) + `Go` / `Window` / `Help` anchors.
  - Vector macOS Battery capsule (charging bolt / 100% AC plug silhouette) + percentage, vector 4-level Wi-Fi strength arcs (disconnected slash + no-internet amber dot), Spotlight Search icon, vector Control Centre two-switch icon, and Date & Time.
- **Dock (`src/dock/mod.rs`, `src/dock/taskbar.rs`, `src/sys/apps.rs`)**:
  - Imports the user's real pinned Windows 11 taskbar apps in exact order from `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband\Favorites` (both `.lnk` shortcuts and UWP/MSIX AUMIDs).
  - Intelligent macOS auto-hide (no wasted full-width empty side strips when windows are maximised; stays visible on desktop with Rainmeter widgets; springs up on bottom-edge hover).
  - Permanent Windows taskbar hiding (`ABS_AUTOHIDE` + `SW_HIDE` + `EVENT_OBJECT_SHOW` hook + watchdog; cleanly restored on exit and panic).
  - Zero-lag GPU-offset rounded backdrop animation (`set_visual_rect_px`) + `WM_NCHITTEST` click-through (no per-frame `SetWindowPos` or `SetWindowRgn`), spring magnification (`40 -> 64 DIP`), glowing white running dots, Liquid Glass hover tooltip with caret, live DWM window previews, right-click menu, and Recycle Bin.
- **macOS Popovers & Drawers (`src/panels/`)**:
  - **Spotlight Search + Quick Apps Grid** (`spotlight.rs`, `sys/winkey.rs`): opens on standalone `Win` key tap (suppressing Windows Start Menu while preserving all `Win+<key>` shortcuts), `Alt+Space`, or bar Search icon; shows 4x2 Quick Apps Grid when empty and instant search across `shell:AppsFolder` + Start Menu apps, live math calculator (Enter copies result), system actions, user files/folders, and web search.
  - **Notification Center + Calendar** (`notifications.rs`): opens from the top-bar Clock; interactive monthly calendar (Today in Apple Red) + live Windows notifications via WinRT `UserNotificationListener` with Clear All & individual dismiss.
  - **Battery Popover** (`battery_popover.rs`): live power source, time remaining / time until full, luminous charge gauge, interactive Energy Mode selector (`Low Power Mode`, `Automatic`, `High Power`), and Battery Settings link.
  - **Wi-Fi Popover** (`wifi_popover.rs`): sliding iOS toggle switch, connected network with exact signal strength % & quality, live `Other Networks` scan with per-network vector signal arcs & lock icons, click to connect, and Wi-Fi Settings link.
  - **Control Centre** (`control_center.rs`): Bento grid with Wi-Fi + Bluetooth + expandable lists, Focus / Airplane / Energy Saver glass tiles, thick 24 DIP Apple Liquid Glass pill sliders for Display brightness & Sound volume (+ audio output picker), Now Playing media card, and battery footer.
  - **Apple System / Power Menu** (`power_menu.rs`): About This PC, System Settings, App Store, Force Quit, Sleep, Restart/Shut Down (inline confirmation), Lock Screen, Log Out, and Quit kaa.
