# kaa

Native Rust macOS Tahoe 26 / iOS 26 Crystal Liquid Glass shell overlay for Windows 11.

Built directly on Direct2D, DirectComposition, and `Windows.UI.Composition` (`HostBackdropBrush -> Saturation -> GaussianBlur`). Zero WebView2, zero Electron, zero runtime. Runs the full top menu bar, dock with 60 fps Genie animations, Spotlight, Notification Center, Control Centre, popovers, and 7 native desktop widgets in under 40 MB private RAM.

*kaa* is Swahili for crab: like a hermit crab, it lives cleanly on top of Windows.

## What Is Included

- **Top Menu Bar (`src/bar/`)**: 28 DIP Liquid Glass bar with Apple menu, active app name, configurable macOS traffic-light window controls, tray peek (`^`), battery capsule, 4-level Wi-Fi strength arcs, Spotlight icon, Control Centre icon, and minute-synced Date & Time.
- **Floating Dock (`src/dock/`)**: Imports real pinned Windows 11 taskbar apps in exact order, intelligent macOS auto-hide (no wasted side strips), smooth hover magnification, live DWM window previews, 60 fps 36-slice GPU Genie minimize/restore, and Recycle Bin.
- **Native Desktop Widgets (`src/widgets/`)**: Greeting pill, Hero lock-screen clock, live weather (`wttr.in`), interactive monthly calendar, live MikroTik router monitor (`127.0.0.1:8790`), Movie Night mode toggle, System Activity Rings (CPU, RAM, Disk, Battery), and Quick Access folders.
- **macOS Drawers & Popovers (`src/panels/`)**: Two-pane Spotlight Search + Quick Apps Grid, Notification Center + Calendar (WinRT `UserNotificationListener`), Control Centre, Battery popover, Wi-Fi popover, and Apple System / Power menu.

## Quick Start (Humans)

### 1. Prerequisites

- Windows 11 (x86_64) with **Transparency effects** enabled (`Settings > Personalization > Colors > Transparency effects`).
- Rust toolchain (`stable-x86_64-pc-windows-gnu`):

```powershell
winget install Rustlang.Rustup
rustup default stable-x86_64-pc-windows-gnu
```

### 2. Build and Run

```powershell
cargo build --release
.\target\release\kaa.exe
```

If an older `kaa` instance is already running, stop it first before rebuilding so the linker can overwrite `kaa.exe`:

```powershell
Stop-Process -Name kaa -Force -ErrorAction SilentlyContinue
cargo build --release
Start-Process .\target\release\kaa.exe
```

### 3. Start Automatically With Windows

Create a shortcut in your Windows Startup folder (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\kaa.lnk`):

```powershell
$startup = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup"
$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut("$startup\kaa.lnk")
$lnk.TargetPath = "$PWD\target\release\kaa.exe"
$lnk.WorkingDirectory = "$PWD"
$lnk.Save()
```

To undo auto-start, delete `kaa.lnk` from `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup`.

### 4. Crash Recovery and Taskbar Fallback

- On launch, `kaa` spawns a tiny watchdog process (`kaa --guard <pid> <state>`, ~2 MB RAM, 0% CPU).
- If `kaa` crashes, panics, or is killed from Task Manager, the guard immediately restores your default Windows taskbar (`Shell_TrayWnd`) and original auto-hide setting.
- Manual fallback at any time:

```powershell
.\target\release\kaa.exe --restore-taskbar
```

- Display changes, DPI changes, sleep/wake, and GPU driver resets recover automatically.

#### Windows Defender False Positive Note

Because `kaa.exe` is an unsigned local MinGW-compiled Rust binary that uses low-level keyboard/mouse hooks (for standalone `Win` key Spotlight and desktop-tap popup dismiss) and hides the Windows taskbar, Microsoft Defender's machine-learning classifier (`!ml`, e.g. `Trojan:Win32/Bearfoos.A!ml`) may occasionally quarantine `target\release\kaa.exe`. If that happens, add a folder exclusion for `target\release` in **Windows Security > Virus & threat protection > Manage settings > Exclusions**, then rebuild with `cargo build --release`.

### 5. Shortcuts and Configuration

- **Standalone `Win` key tap** or **`Alt+Space`**: opens Spotlight Search (all `Win+<key>` Windows shortcuts continue working normally).
- Config file: `%APPDATA%\kaa\config.toml` (auto-created on first run):

```toml
[bar]
enabled = true
height = 28.0
blur = true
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
```

### 6. Optional: In-Titlebar Traffic Lights via Windhawk

`kaa`'s built-in top-bar traffic lights control every window (including Edge, Terminal, Office, and UWP apps). If you also want macOS circles inside standard Win32 title bars:

1. Open Windhawk -> **Settings > Advanced settings > More advanced settings > Process inclusion list** and add `dwm.exe`.
2. Install **Caption Buttons Customizer** from Windhawk Explore.
3. Enable **Move caption buttons to the left**, set **Button order** to `Close, minimize, maximize (macOS)`, and **Caption button style** to `macOS style (circles)`.
4. Optionally set `traffic_lights = false` under `[bar]` in `%APPDATA%\kaa\config.toml`.

## For AI Coding Agents

Read [AGENTS.md](AGENTS.md) before making any changes. It covers build constraints, detached launching on Windows, GPU Liquid Glass invariants, taskbar safety, and testing workflow.

## Further Docs

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): rendering pipeline, messaging hub, and module map
- [docs/STATUS.md](docs/STATUS.md): current feature and optimization status
