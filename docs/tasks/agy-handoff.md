# Handoff to agy: finish kaa (dock + Control Centre), merge, run

Claude (the lead) ran out of usage and handed over to you. Read `docs/ARCHITECTURE.md`,
`docs/tasks/agy-sys.md` (your earlier task, merged) and the code before you start.

## State (2026-12-21)

- `C:\Users\James\Downloads\kaa`: branch `main`. Core, top bar and your `sys/` work are merged.
  `src/main.rs` now calls `sys::network::watch()`, `sys::media::init()` and `sys::foreground::watch(...)`.
  **This is uncommitted and the build hasn't been checked yet.** First run `cargo build`, fix any errors, and commit.
- `C:\Users\James\Downloads\kaa-dock` (branch `swarm/dock`): a Claude agent was stopped mid-way while
  building the dock. Its code is **uncommitted** in that worktree. Its brief is in the "DOCK" section below.
- `C:\Users\James\Downloads\kaa-panels` (branch `swarm/panels`): a Claude agent was stopped mid-way
  while building Control Centre and the power menu. Its code is **uncommitted** there. Its brief is in the "PANELS" section below.
- The stopped agents' work is unreviewed. Read it critically and keep only what is correct.

Build (PowerShell, in the folder you're building):
`$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"; cargo build`
(windows crate 0.58, toolchain stable-x86_64-pc-windows-gnu).

## Your job, in order

1. `main`: build, fix, then `git add -A; git commit -m "Wire live status watchers"`.
2. Dock: in `kaa-dock`, finish the dock to the DOCK spec until `cargo build` has zero errors, then commit there.
   Merge `swarm/dock` into `main` and build again.
3. Panels: same in `kaa-panels` to the PANELS spec. Commit, merge into `main`, build.
4. Test on `main`: `cargo build --release`, run `target\release\kaa.exe`, and take screenshots of the top and
   bottom of the screen (PowerShell System.Drawing CopyFromScreen). Check the bar, dock, Control Centre
   (bar click) and power menu look right. Fix problems.
   **Never trigger sleep/restart/shutdown/logout/lock.**
   If you kill kaa, its shutdown code doesn't run. Re-show the Windows taskbar:
   `FindWindow("Shell_TrayWnd")` + `ShowWindow(SW_SHOW)` and `SHAppBarMessage` `ABM_SETSTATE` = 2.
5. Push: `git push` on main. Commits must be author `Bajeejames7 <bajeejames3@outlook.com>`
   (already configured) with **no Co-Authored-By or AI attribution lines**.
6. Leave **`target\release\kaa.exe` running** for James at the end (Start-Process, detached).
   Do NOT add it to Windows startup.
7. Write a short status (what works, what's missing) to `docs/STATUS.md` and commit/push it.

## Hard rules

- No new crates. Never block the UI thread for more than ~5 ms.
- Keep RAM low (the bar was ~12 MB private) and idle CPU at ~0 (no polling animations).
- Don't touch anything outside these three folders except `%APPDATA%\kaa\config.toml`.

## DOCK spec (src/dock/**, src/sys/apps.rs, src/sys/icons.rs)

macOS-quality dock centred at the bottom of the primary monitor: a `Glass` pill (radius ~18 DIP, `theme::GLASS_TINT`)
plus a transparent icon `Surface`, tall enough for magnification. Icon 48 DIP, magnified 80 DIP, cosine falloff
over ~3 neighbours, driven by `anim::Spring`. Animate only while moving. Order: pinned apps, separator, running
unpinned apps, separator, Recycle Bin. The icon surface uses `SetWindowRgn` so transparent areas pass clicks through.
- Running apps are event-driven: `SetWinEventHook` (show/hide/destroy/foreground/minimize) plus `RegisterShellHookWindow`
  (HSHELL_FLASH makes the icon bounce). Filter: visible, unowned, not toolwindow, not cloaked, has a title, not
  kaa's own windows. Group by AUMID (`SHGetPropertyStoreForWindow`), falling back to exe path. UWP apps resolve
  through the CoreWindow child.
- Icons come from `IShellItemImageFactory` (exe, .lnk, `shell:AppsFolder\AUMID`). Convert to premultiplied BGRA,
  upload lazily with `gfx::bitmap_from_bgra`, and cache them. Delete HBITMAPs.
- Click: launch with a bounce animation if not running; otherwise activate, cycle if it has several windows,
  or minimise if it's the only one and already focused. Running dot under the icon. Name label above the hovered icon.
- Right-click menu (popup Surface + Glass): window list, Keep in Dock / Remove from Dock (rewrite `dock.pinned`
  in config.toml), Show in File Explorer, New Window, Quit (WM_CLOSE). Recycle Bin: empty/full icon,
  Open, Empty Bin.
- Hover previews: live DWM thumbnails (`DwmRegisterThumbnail`) of the app's windows after ~500 ms.
- Hide the Windows taskbar while running (Shell_TrayWnd + Shell_SecondaryTrayWnd, plus ABS_AUTOHIDE) and restore
  it in `DockHandle::shutdown()`. Re-hide on "TaskbarCreated". Reserve a bottom appbar strip.

## PANELS spec (src/panels/**, src/sys/audio.rs brightness.rs radios.rs power.rs wifi_list.rs bluetooth.rs focus.rs)

Popups are activatable topmost Surfaces with a Glass backdrop. Each toggles on its `AppEvent`, hides on
`ClosePopups` (unless named in `except`), `Deactivated` and Esc. Opening one posts `ClosePopups{except}` and
calls `cx.focus()`. Open animation: content fades and slides with a Spring.
- Control Centre (~340 DIP, right-aligned under the anchor):
  - Wi-Fi and Bluetooth rows with round toggle buttons (Windows.Devices.Radios, run async on a worker thread).
    Expandable lists: Wi-Fi networks (WlanScan / GetAvailableNetworkList; WlanConnect if a profile is saved, else
    ms-settings:network-wifi) and paired Bluetooth devices (DeviceInformation; a click opens ms-settings:bluetooth).
  - Do Not Disturb, Airplane mode and Energy saver toggles (best effort).
  - Brightness slider (WMI WmiMonitorBrightness) and volume slider with mute (IAudioEndpointVolume). The volume
    chevron lists output devices; switching uses IPolicyConfig.
  - Now Playing tile (`sys::media`) and a battery footer.
  - Post `StatusChanged` after any change.
- Power menu (~240 DIP, left-aligned): About This PC, System Settings…, App Store…, Force Quit…, Sleep,
  Restart…, Shut Down… (inline confirmation), Lock Screen, Log Out <user>, Quit kaa (`AppEvent::Quit`).
  Arrow keys + Enter navigate.
- Dev hook: env `KAA_OPEN=cc|power` opens that panel at startup, for screenshots.
