# kaa status (2026-12-21)

Release binary: `target\release\kaa.exe` (1.02 MB).
Measured on Windows 11 (1920x1080, 125% scaling): **~22.6 MB private RAM** and **0.0% idle CPU**.

## Working

- **Top bar (`src/bar/`)**: acrylic glass bar, top appbar space reservation, four-pane logo, live foreground app title, Wi-Fi signal/Ethernet indicator, Bluetooth indicator, Windows 11 battery glyphs and percentage, Control Centre toggle, clock (clicks open Win+N notifications/calendar).
- **Live status watchers (`src/sys/`)**: event-driven foreground app name, WLAN + WinRT network status and SSID, battery level/power mode, WinRT Global System Media Transport Controls (now playing + album art).
- **Dock (`src/dock/`, `src/sys/apps.rs`, `src/sys/icons.rs`)**:
  - Bottom-centred acrylic glass pill with bottom appbar space reservation and automatic Windows taskbar hiding (restored on clean exit; re-hidden on `TaskbarCreated`).
  - Cosine-falloff hover magnification driven by springs (`48 -> 80 DIP`), click-through window region (`SetWindowRgn`), hover name tooltip, launch and `HSHELL_FLASH` bounce animations.
  - Event-driven running apps (`SetWinEventHook` + `RegisterShellHookWindow`), AUMID and UWP `CoreWindow` grouping, running indicator dots, click to launch / activate / cycle / minimise.
  - Background `IShellItemImageFactory` icon extraction (`.exe`, `.lnk`, `shell:AppsFolder\AUMID`, Recycle Bin empty/full stock icons) with lazy Direct2D bitmap upload.
  - Right-click context menu (window list, Keep in Dock / Remove from Dock rewriting `%APPDATA%\kaa\config.toml`, Show in File Explorer, New Window, Quit; Recycle Bin Open / Empty).
  - Live DWM window thumbnail previews (`DwmRegisterThumbnail`) after 500 ms hover.
- **Control Centre (`src/panels/control_center.rs`)**:
  - Acrylic popup toggled from the top bar (or `KAA_OPEN=cc`), closes on `Deactivated`, `Esc`, or opening another popup.
  - Wi-Fi and Bluetooth toggles (`Windows.Devices.Radios`) with expandable Wi-Fi network scan/connect list and paired Bluetooth device list.
  - Do Not Disturb (`IQuietHoursSettings` with registry fallback), Airplane mode (`IRadioManager` with radio fallback), and Energy Saver quick toggles.
  - Display brightness slider (WMI `WmiMonitorBrightness`) and master volume slider with mute toggle and expandable output device picker (`IPolicyConfig`).
  - Now Playing media tile with playback controls and battery footer with Settings shortcut.
- **Power menu (`src/panels/power_menu.rs`)**:
  - Acrylic menu toggled from the top-left logo (or `KAA_OPEN=power`), keyboard navigation (Up/Down/Left/Right/Enter/Esc), inline confirmation for Restart and Shut Down, About This PC, System Settings, App Store, Force Quit, Sleep, Lock Screen, Log Out, and Quit kaa.

## Known limitations / next nice-to-haves

- **Corner radius on Windows 11 acrylic**: Windows 11's DWM acrylic ignores GDI `SetWindowRgn`, so glass backdrops use native `DWMWCP_ROUND` (8 DIP corners) with matching 8 DIP Direct2D strokes.
- **External monitor brightness**: WMI brightness controls built-in laptop panels only; external DDC/CI monitors show "Unavailable".
- **Bluetooth audio connect**: clicking a paired Bluetooth device opens `ms-settings:bluetooth` because Windows has no public A2DP connect API.
- **Force-kill recovery**: quitting via the Power menu ("Quit kaa") runs `shutdown()` and restores the Windows taskbar cleanly. If `kaa.exe` is force-killed from Task Manager, re-show `Shell_TrayWnd` or restart Explorer.
- **Worktrees**: `..\kaa-dock` (`swarm/dock`) and `..\kaa-panels` (`swarm/panels`) are merged into `main` and can be removed whenever desired.
