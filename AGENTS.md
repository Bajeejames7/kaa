# AI Agent Guide for kaa

Read this file first before building, launching, or modifying anything in this repository.

## 1. Environment and Build Rules

- **OS / Shell**: Windows 11 x86_64, Windows PowerShell 5.1 (do not use `&&` or `||` chaining; use `;` and check `$LASTEXITCODE`).
- **Rust Toolchain**: `stable-x86_64-pc-windows-gnu` (no MSVC / Visual Studio Build Tools on this machine).
- **Windows Crate**: `windows = "0.58"`.
- **Do NOT add new features to `windows` in `Cargo.toml`** unless strictly required. Changing `windows` crate features forces a ~4 minute full recompile of the bindings crate on dual-core laptops. Incremental release builds take ~35 to 45 seconds when `Cargo.toml` is untouched.
- **Windows Defender `!ml` false positives**: Unsigned stripped MinGW `target\release\kaa.exe` with `WH_KEYBOARD_LL`/`WH_MOUSE_LL` hooks can be quarantined by Defender (`Trojan:Win32/Bearfoos.A!ml`). Never bypass Defender programmatically; if quarantined, tell the user to add a folder exclusion for `target\release` in Windows Security.
- **Stop `kaa` before rebuilding**: `kaa` runs two processes (the main shell + the `--guard` watchdog). Always stop both before `cargo build --release` or the linker fails with `Access is denied (os error 5)`:

```powershell
Stop-Process -Name kaa -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300
cargo build --release
```

- **Launch `kaa.exe` permanently detached**: PowerShell `Start-Process` attaches the child process to the tool runner's Job Object and kills `kaa.exe` as soon as the shell command returns. Always launch via WMI/CIM so `kaa` survives after your command exits:

```powershell
Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = "$PWD\target\release\kaa.exe" }
```

## 2. Architecture Map

| Path | Responsibility |
|---|---|
| `src/main.rs` | Singleton mutex, Per-Monitor DPI v2, panic hook, `--guard` / `--restore-taskbar` CLI, message loop |
| `src/recovery.rs` | Taskbar state capture, `--guard` watchdog process, crash/kill taskbar restore |
| `src/gfx.rs` | Shared D3D11 + Direct2D + DirectComposition + DirectWrite devices, cached `IDWriteTextFormat`, `Painter` API, `trim_memory()` |
| `src/pacer.rs` | Display-synced `DwmFlush()` VSync animation thread (`WM_KAA_FRAME`), 0% idle CPU |
| `src/surface.rs` | Borderless transparent `Surface` windows, `View` trait, `Ctx` deferred ops, lazy `1x1` hidden swapchains, GPU device-lost recovery |
| `src/glass.rs` | True GPU Liquid Glass (`Windows.UI.Composition` `HostBackdropBrush -> Saturation -> GaussianBlur` with arbitrary rounded clips) |
| `src/app.rs` | Hidden broadcast hub (`AppEvent::StatusChanged`, `DisplayChanged`, `Resumed`, `GraphicsReset`, panel toggles) |
| `src/appbar.rs` | Persistent top AppBar anchor (`kaa_appbar_anchor`) + `rescue_trapped_windows` so window controls are never trapped under the top bar |
| `src/bar/mod.rs` | 28 DIP macOS top menu bar |
| `src/dock/` | Floating dock, Windows 11 `Taskband\Favorites` pin importer, taskbar hiding (`taskbar.rs`), live previews, right-click menu, 60 fps GPU Genie (`genie.rs`) |
| `src/panels/` | Spotlight, Notification Center, Control Centre, Battery popover, Wi-Fi popover, Power menu, top-bar Traffic Lights |
| `src/widgets/` | Native Rust desktop widgets pinned at `HWND_BOTTOM` (`mod.rs` + zero-process telemetry/router client in `telemetry.rs`) |
| `src/sys/` | Non-blocking Win32/WinRT backends (apps, icons, battery, network, Wi-Fi, Bluetooth, audio, brightness, focus, media, tray peek, standalone Win-key hook) |

## 3. Hard Technical Invariants (Do Not Break)

### GPU Liquid Glass (`src/glass.rs`)
- **Required DWM opt-in**: Every Liquid Glass HWND MUST set `DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH /* 17 */, &BOOL(1), 4)` before attaching `DesktopWindowTarget`. Without it, `HostBackdropBrush` renders black/opaque.
- **Saturation clamp**: Direct2D `CLSID_D2D1Saturation` strictly requires `0.0..=2.0`. Values above `2.0` return `0x80070057` (`E_INVALIDARG`) and silently trigger fallback DWM acrylic, causing rectangular grey bars behind rounded surfaces. Keep `saturation <= 1.85`.
- **Visual tree**: Wrap the `SpriteVisual` inside a `ContainerVisual` root so `set_visual_rect_px` can animate dock capsules on the GPU with zero `SetWindowPos` calls.
- **No `SetWindowRgn` at 60 fps**: Use `WM_NCHITTEST` (`HTCLIENT` vs `HTTRANSPARENT` cast `as isize`) for click-through around the floating dock pill and desktop widget cards.

### RAM and 60 fps Performance (`src/surface.rs`, `src/dock/`, `src/widgets/`)
- **Lazy hidden swapchains**: `Surface::create` allocates a `1x1` swapchain. `WM_SHOWWINDOW` expands buffers only while visible and shrinks back to `1x1` when hidden. Do not revert to full-size upfront allocation.
- **No VSync stall on mouse move**: Keep `Present(0, 0)` with coalesced `queue_render()` in `surface.rs`. DirectComposition flip-model swapchains already sync to DWM VSync.
- **Never block the UI thread on target app windows**: Always use `ShowWindowAsync`, `InternalGetWindowText`, and background threads for `SwitchToThisWindow` / `ShellExecuteW` / `curl.exe` / HTTP polling.
- **Widget efficiency**: `DesktopWidgetsView` uses ONE shared `HWND_BOTTOM` Composition glass window and ONE Direct2D surface. Keep `is_desktop_occluded()` checks, dirty-checked telemetry updates, and minute-boundary clock timers so idle CPU stays near zero.
- **Router widget HTTP header**: Local router backend (`127.0.0.1:8790/widget.txt`) enforces `Host: 127.0.0.1:8790` (returns `403 Forbidden` without `:8790`).

### Window Management and Taskbar Safety
- **Never trap window title bars**: `src/appbar.rs` reserves the top 28 DIP via a dedicated `kaa_appbar_anchor` handling `ABN_POSCHANGED` and `TaskbarCreated`, and rescues windows whose top edge falls behind the bar. Never remove or merge the anchor into a transient window.
- **Genie restore handoff**: `src/dock/genie.rs` sets `DWMWA_TRANSITIONS_FORCEDISABLED` during Genie and overlaps the real window restore briefly behind the topmost snapshot so Windows does not play a duplicate restore zoom (double-pop).
- **Tray peek compatibility**: `src/dock/taskbar.rs` must skip hiding `Shell_TrayWnd` whenever `crate::sys::tray::peeking()` is true.
- **Minimized UWP windows**: Keep the `IsIconic` exemption in the `DWMWA_CLOAKED` filter in `src/sys/apps.rs`, otherwise minimized UWP/MSIX apps vanish from the dock.

## 4. Verification Checklist Before Committing

1. Run unit tests:
   ```powershell
   cargo test -- --nocapture
   ```
   Confirm `glass::tests::verify_all_liquid_glass_styles_use_winrt_composition` passes.
2. Build release (`cargo build --release`), launch detached via `Win32_Process.Create`, and confirm both `kaa` processes (main + guard) stay alive.
3. Check memory and CPU (`Get-Process kaa`) and visually verify screenshots of:
   - Desktop view (all 7 widgets blurred cleanly, dock centered, no grey bar behind dock).
   - Open window view (normal windows render cleanly in front of desktop widgets, window controls never clipped by top bar).
   - Any modified popup (`KAA_OPEN=cc|power|battery|wifi|spotlight|notifications` env var opens popups directly for automated visual inspection).
4. Check `git status` and commit only intended source/doc files (do not commit untracked `docs/tasks/` scratch notes). Use plain commit messages with no AI attribution or co-author trailers.
