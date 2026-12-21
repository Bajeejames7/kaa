# agy status sources (`src/sys/`) summary

## What was implemented

1. **`src/sys/battery.rs`**
   - Kept `Battery` and `battery() -> Option<Battery>` unchanged.
   - Added `PowerMode` (`Efficiency`, `Balanced`, `Performance`), `BatteryDetails` (`time_remaining_secs`, `time_to_full_secs`, `power_mode`), `details() -> Option<BatteryDetails>`, `power_mode() -> PowerMode`, and `set_power_mode(PowerMode)`.
   - `time_remaining_secs` uses `GetSystemPowerStatus.BatteryLifeTime` (with a best-effort fallback from `Windows.Devices.Power.Battery.AggregateBattery().GetReport()` when Windows reports unknown).
   - `time_to_full_secs` is best-effort via `Battery::AggregateBattery().GetReport()` using `(full - remaining) * 3600 / charge_rate_mw`. Returns `None` if the battery driver does not report charge rate or capacities.
   - Power mode overlay get/set dynamically loads `PowerGetEffectiveOverlayScheme` and `PowerSetActiveOverlayScheme` from `powrprof.dll` once via `OnceLock` using the three overlay GUIDs (`961cc777-...`, `00000000-...`, `ded574b5-...`). Falls back to `Balanced` if unavailable.

2. **`src/sys/network.rs`**
   - Implemented `status() -> Network` using `Windows.Networking.Connectivity.NetworkInformation::GetInternetConnectionProfile()` + `GetNetworkConnectivityLevel()` for Ethernet vs Wi-Fi vs Disconnected and real `InternetAccess` reachability.
   - Uses Win32 WLAN API (`WlanOpenHandle`, `WlanEnumInterfaces`, `WlanQueryInterface(wlan_intf_opcode_current_connection)`) with a cached handle (re-opened automatically if WLAN AutoConfig restarts) to fetch SSID and signal quality (0..100). Falls back to `WlanConnectionProfileDetails::GetConnectedSsid()` if needed, and still detects local-only Wi-Fi when there is no internet connection profile.
   - Because live testing on Windows 11 showed `WlanQueryInterface` + WinRT NLM IPC taking ~35 to 45 ms synchronously, all WLAN/WinRT queries run on a dedicated background worker (`kaa-net`) with a cached snapshot. `status()` returns in microseconds on the UI thread and schedules a background refresh when the cache is empty or older than 4 s, posting `AppEvent::StatusChanged` whenever the snapshot changes.
   - Added `watch()` subscribing to `NetworkInformation::NetworkStatusChanged`, which triggers an immediate background refresh and marshals `AppEvent::StatusChanged` onto the UI thread.

3. **`src/sys/foreground.rs`**
   - Implemented `app_name() -> Option<String>` via `GetForegroundWindow` -> `GetWindowThreadProcessId` -> `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` -> `QueryFullProcessImageNameW`.
   - Resolves UWP apps hosted in `ApplicationFrameWindow` by enumerating child windows for `Windows.UI.Core.CoreWindow` (or a distinct-PID child window).
   - Reads `FileDescription` via `GetFileVersionInfoSizeW` / `GetFileVersionInfoW` / `VerQueryValueW` (checking `\VarFileInfo\Translation` plus standard English fallbacks), falling back to the capitalized exe stem.
   - Special cases: `explorer.exe` -> `"File Explorer"`, `Progman`/`WorkerW` -> `"Desktop"`, and `kaa_*` / `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` / `NotifyIconOverflowWindow` preserve the previous app name.
   - Caches resolved names by PID (bounded to 256 entries) so repeat polls are instant.
   - Implemented `watch(on_change)` using `SetWinEventHook(EVENT_SYSTEM_FOREGROUND, ..., WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)`.

4. **`src/sys/media.rs`**
   - Implemented `init()`, `now_playing()`, `play_pause()`, `next()`, and `previous()` backed by WinRT `GlobalSystemMediaTransportControlsSessionManager` on a dedicated MTA background thread (`kaa-media`) so the UI thread is never blocked.
   - Subscribes to `CurrentSessionChanged`, `MediaPropertiesChanged`, and `PlaybackInfoChanged`, coalescing queued events and keeping the latest snapshot in `static Mutex<Option<NowPlaying>>`.
   - Decodes album art thumbnails via `CreateStreamOverRandomAccessStream` + WIC (`IWICImagingFactory`), center-cropping non-square images to a square, scaling to 128x128 (`WICBitmapInterpolationModeHighQualityCubic`), and converting to `GUID_WICPixelFormat32bppPBGRA`.
   - Maps common `SourceAppUserModelId` values (Spotify, Edge, Chrome, Firefox, VLC, Media Player, etc.) to friendly names with a clean fallback for desktop `.exe` and packaged AUMIDs.
   - `play_pause()`, `next()`, and `previous()` enqueue non-blocking commands to the worker thread, which invokes `TryTogglePlayPauseAsync` / `TrySkipNextAsync` / `TrySkipPreviousAsync` without blocking.

5. **`Cargo.toml`**
   - Added `"Devices_Power"` and `"System_Power"` to `windows` features (kept sorted in place).

## Background-to-UI marshalling note

`app::post` reads a `thread_local!` hub `HWND`, so background WinRT callbacks cannot call it directly.

- In both `network::watch()` and `media::init()`, when called on the UI thread, each module creates a lightweight `HWND_MESSAGE` relay window (`kaa_net_relay` / `kaa_media_relay`) owned by the UI thread. Background callbacks coalesce notifications with an `AtomicBool` and call `PostMessageW(relay_hwnd, WM_APP + 0x102, 0, 0)`; the UI-thread `wndproc` then calls `crate::app::post(AppEvent::StatusChanged)`.
- If `watch()` or `init()` is ever called off the UI thread, they fall back to locating `kaa_hub` via `FindWindowExW(HWND_MESSAGE, None, w!("kaa_hub"), None)` and posting `WM_APP + 0x101` (`WM_HUB_POST`) with a boxed `AppEvent::StatusChanged`.
- **Optional core request for lead:** If `src/app.rs` stores `HUB` in an `AtomicIsize` (instead of `thread_local!`), `app::post` becomes safe to call from any thread directly and these relay windows can be removed later. Also note `bar/mod.rs` and `main.rs` should call `sys::network::watch()`, `sys::media::init()`, and `sys::foreground::watch(...)` at startup when wiring everything together.

## Best-effort / platform caveats

- **Battery time to full (`BatteryDetails.time_to_full_secs`):** Depends on the laptop ACPI/battery driver reporting a positive `ChargeRateInMilliwatts` and capacities via `Windows.Devices.Power.Battery`. Returns `None` when the hardware reports 0 or unknown.
- **Windows power mode (`PowerMode`):** Uses the undocumented `powrprof.dll` overlay APIs (`PowerGetEffectiveOverlayScheme` / `PowerSetActiveOverlayScheme`). Loaded dynamically so missing exports degrade cleanly to `PowerMode::Balanced`.
- **Wi-Fi SSID on Windows 11 24H2+:** Windows 11 24H2 enforces Location permission for `WlanQueryInterface` SSID queries in some configurations; if blocked by OS privacy settings, `ssid` may be `None` while `kind` and `signal` still work when available.
- **Media thumbnails:** Some media sources provide no thumbnail or a transient stream; decode failures degrade cleanly to `thumbnail: None` while keeping track metadata and playback controls working.
