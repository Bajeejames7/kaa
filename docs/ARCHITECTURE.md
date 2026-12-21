# kaa architecture

kaa is a native Windows 11 shell overlay: a macOS-style **top bar**, **dock** and
**Control Centre**. No webview, no runtime, one small exe.

Targets: under 40 MB RAM, ~0% CPU when idle, 60 fps while animating.

## Rendering

- `gfx.rs`: one shared D3D11 device, Direct2D device, DirectComposition device and
  DirectWrite factory. `Painter` is the drawing API (rects, rounded rects, circles,
  text, Segoe Fluent Icons glyphs, bitmaps). Everything is in **DIPs**.
- `surface.rs`: a `Surface` is a borderless, per-pixel transparent window drawn
  into a DirectComposition swap chain. All behaviour lives in a `View`:
  `paint(&mut Painter)` and `event(&mut Ctx, &Event)`.
  - Nothing redraws unless the view calls `cx.invalidate()`.
  - `cx.animate()` gives ~60 fps `Event::Tick { dt }` until `cx.stop_animating()`.
  - Window changes (show/hide/bounds/timers) are queued on `Ctx` and applied
    after `event()` returns.
- `glass.rs`: `Glass` is an empty window that DWM fills with acrylic blur. Put
  one behind a Surface (pass `glass.hwnd` as `SurfaceOpts.owner`). DWM does the blur, so it costs nothing per frame.
- `anim.rs`: `Spring` (critically damped and bouncy presets).
- `theme.rs`: Catppuccin Mocha colours.

## Messaging

`app.rs` is a hidden hub window. Components never call each other: they
`cx.post(AppEvent::...)` and the hub broadcasts it to every surface as
`Event::App(..)`. Popup anchors are physical screen px (`x` = centre of the
clicked bar item, `y` = bar bottom).

## Modules and owners (swarm build)

| Area | Files | Owner |
|---|---|---|
| Core, bar, integration | `main.rs gfx.rs surface.rs glass.rs anim.rs app.rs appbar.rs monitor.rs config.rs theme.rs bar/` | Claude (lead) |
| Status sources | `sys/battery.rs sys/network.rs sys/foreground.rs sys/media.rs` | agy |
| Control Centre + power menu | `panels/` `sys/audio.rs sys/brightness.rs sys/radios.rs sys/power.rs sys/wifi_list.rs sys/bluetooth.rs sys/focus.rs` | panels agent |
| Dock | `dock/` `sys/apps.rs sys/icons.rs` | dock agent |

Only touch your own files. If you need a core change (new `Painter` helper, new
`AppEvent`), write it in `docs/requests/<area>.md` and the lead will add it.

## Conventions

- `windows` crate **0.58** (HWND wraps `*mut c_void`; most calls return `Result`).
- Toolchain: `stable-x86_64-pc-windows-gnu`. Build with `cargo build`.
- No new crates without a reason in your request file. Keep it small.
- Slow system calls (WinRT async, WMI, scanning) must not block the UI thread
  for more than a few ms: cache, and refresh on a timer or a background thread
  that posts results back (`app::post(AppEvent::StatusChanged)`).
- Glyphs: Segoe Fluent Icons (`Font::ICONS`), always present on Windows 11.
