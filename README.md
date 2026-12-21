# kaa

[![Windows 11](https://img.shields.io/badge/Windows-11%20x86__64-0078D6?logo=windows11&logoColor=white)](https://github.com/Bajeejames7/kaa/releases)
[![Rust](https://img.shields.io/badge/Rust-Native%20Direct2D%20%2B%20DirectComposition-orange?logo=rust)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![CI](https://github.com/Bajeejames7/kaa/actions/workflows/ci.yml/badge.svg)](https://github.com/Bajeejames7/kaa/actions/workflows/ci.yml)

**Native Rust macOS Tahoe 26 / iOS 26 Crystal Liquid Glass shell overlay for Windows 11.**

Built directly on Direct2D, DirectComposition, and `Windows.UI.Composition` (`HostBackdropBrush -> Saturation -> GaussianBlur`). Zero WebView2, zero Electron, zero external runtime. Runs the full top menu bar, floating dock with 60 fps Genie animations, Spotlight Search, Notification Center, Control Centre, popovers, OSD HUD, and 7 native desktop widgets in **under 40 MB RAM** (compared to 500 to 750 MB for WebView2/Electron desktop shells).

*kaa* is Swahili for crab: like a hermit crab, it lives cleanly on top of Windows.

![kaa desktop shell on Windows 11](assets/screenshots/desktop.png)

## Features

- **Top Menu Bar (`src/bar/`)**: 28 DIP macOS Tahoe transparent menu bar with Apple menu, active app name, configurable macOS traffic-light window controls, Go / Window / Help menus, native Background Apps popover (`^`), battery capsule, 4-level Wi-Fi strength arcs, Spotlight icon, Control Centre icon, and minute-synced Date & Time. Automatically hides for fullscreen apps and reveals on top-edge hover.
- **Floating Dock (`src/dock/`)**: Imports real pinned Windows 11 taskbar apps in exact order, intelligent macOS auto-hide (no wasted side strips), smooth GPU hover magnification, Launchpad/Apps drawer, live DWM window previews, right-click window actions, 60 fps adaptive-slice GPU Genie minimize/restore, and Recycle Bin.
- **Native Desktop Widgets (`src/widgets/`)**: 7 Liquid Glass desktop cards pinned cleanly behind app windows:
  - Live Weather (`wttr.in`, automatic IP location or custom city)
  - Analog Clock & interactive Monthly Calendar
  - System Activity Rings (CPU, RAM, Disk, Power with OLED halos)
  - Do Not Disturb (Windows Focus Assist) toggle, or optional custom Focus script
  - Network & System Connectivity card (Wi-Fi SSID, signal meter, quick switcher, or optional local router monitor)
  - 2x4 Explorer Shortcuts grid (configurable in `config.toml`)
- **macOS Popovers, Search & Dialogs (`src/panels/`)**:
  - Two-pane **Spotlight Search** + Quick Apps Grid (tap standalone `Win` key or press `Alt+Space`)
  - **Control Centre** with Wi-Fi, Bluetooth, Personal Hotspot drawer, Focus, Volume, Brightness, and Media Now Playing
  - **Notification Center** + live top-right Liquid Glass notification banners with click-to-open support
  - Dedicated **Battery**, **Wi-Fi** (with inline password join sheet), and **Background Apps** popovers
  - **About This PC**, **Force Quit Applications**, **Volume & Brightness OSD HUD**, and built-in **kaa Help** (`Help` in the top bar)

<p align="center">
  <img src="assets/screenshots/help.png" alt="kaa Help and How to Use modal" width="520" />
</p>

## Quick Start

### Option A: Download Prebuilt Binary

1. Download the latest `kaa-v*-windows-x86_64.zip` from [GitHub Releases](https://github.com/Bajeejames7/kaa/releases).
2. Extract it to a folder of your choice and double-click `kaa.exe`.
3. Click **Help** in the top menu bar anytime for the built-in quick guide and shortcuts.

### Option B: Build From Source

#### Prerequisites

- Windows 11 (x86_64) with **Transparency effects** enabled (`Settings > Personalization > Colors > Transparency effects`).
- Rust toolchain (MSVC or GNU):

```powershell
winget install Rustlang.Rustup
```

#### Build and Run

```powershell
git clone https://github.com/Bajeejames7/kaa.git
cd kaa
cargo build --release
.\target\release\kaa.exe
```

If an older `kaa` instance is already running, stop it before rebuilding so the linker can overwrite `kaa.exe`:

```powershell
Stop-Process -Name kaa -Force -ErrorAction SilentlyContinue
cargo build --release
Start-Process .\target\release\kaa.exe
```

## Start Automatically With Windows

Create a shortcut in your Windows Startup folder (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\kaa.lnk`):

```powershell
$startup = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup"
$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut("$startup\kaa.lnk")
$lnk.TargetPath = "$PWD\target\release\kaa.exe"
$lnk.WorkingDirectory = "$PWD"
$lnk.Save()
```

To disable auto-start, delete `kaa.lnk` from `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup`.

## Crash Recovery and Taskbar Safety

- On launch, `kaa` spawns a tiny watchdog process (`kaa --guard <pid> <state>`, ~2 MB RAM, 0% CPU).
- If `kaa` exits, crashes, or is terminated from Task Manager, the guard immediately restores your default Windows taskbar (`Shell_TrayWnd`) and original auto-hide setting.
- Manual fallback at any time:

```powershell
.\target\release\kaa.exe --restore-taskbar
```

- Display changes, DPI changes, sleep/wake, and GPU driver resets recover automatically.

### Windows Defender Note

Because `kaa.exe` is an unsigned Rust binary that uses low-level keyboard/mouse hooks (for standalone `Win` key Spotlight and desktop click-outside dismiss) and hides the Windows taskbar, Windows Defender's ML heuristic may flag local unsigned builds. Prebuilt releases from GitHub Actions use MSVC to minimize false positives; if Defender flags a local build, add an exclusion for your `kaa` folder in **Windows Security > Virus & threat protection > Manage settings > Exclusions**.

## Shortcuts and Configuration

- **Standalone `Win` key tap** or **`Alt+Space`**: opens Spotlight Search (all `Win+<key>` Windows shortcuts keep working normally).
- **Top Menu Bar `Help`**: opens the built-in **About kaa & How to Use** window.
- Config file: `%APPDATA%\kaa\config.toml` (auto-created on first run):

```toml
[bar]
enabled = true
height = 28.0
blur = true
clear = true
clock_24h = false
show_seconds = false
traffic_lights = true

[dock]
enabled = true
icon_size = 40.0
magnified_size = 56.0
hide_taskbar = true
auto_hide = "intelligent" # "intelligent" | "always" | "never"

[widgets]
enabled = true
# Optional overrides (all work out of the box when omitted):
# greeting_name = "Alex"
# clock_label = "NYC"
# weather_location = "New York"
# router_widget_url = "http://127.0.0.1:8790"
#
# [[widgets.shortcuts]]
# label = "Projects"
# path = 'C:\Users\You\Projects'
# color = "0A84FF"
```

## Architecture and Docs

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): rendering pipeline, messaging hub, and module map
- [docs/STATUS.md](docs/STATUS.md): feature and optimization status
- [AGENTS.md](AGENTS.md): build constraints, Liquid Glass invariants, and verification workflow

## License

MIT License. See [LICENSE](LICENSE).
