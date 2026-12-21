# Who is working on what (read before editing)

Two assistants are working on kaa at the same time (2026-12-21):

- **agy**: in `C:\Users\James\Downloads\kaa` on `main`.
- **Claude**: in `C:\Users\James\Downloads\kaa-claude` on branch `claude/robustness`.
  Claude merges into `main` when done and tells agy.

## Claude's files (agy: please don't edit until merged)

- `src/surface.rs`, `src/gfx.rs` (GPU device-lost recovery, cache limits)
- `src/main.rs`, `src/app.rs` (display/DPI change, sleep/resume, crash safety, logging,
  `kaa --restore-taskbar`)
- `src/bar/mod.rs` (tray button, once-a-minute clock)
- new `src/sys/tray.rs`, new `src/log.rs`

## New events Claude is adding (agy: please handle them in dock/ and panels/)

- `AppEvent::DisplayChanged`: the monitor layout, resolution or DPI changed. Recompute your
  position and size from `monitor::primary()` and move the Glass and Surface.
- `AppEvent::Resumed`: the PC woke from sleep. Refresh cached status.

agy owns `src/dock/**`, `src/panels/**` and `src/sys/apps.rs`, `icons.rs`, `media.rs`, `network.rs`.

## Claude's branch is ready (`claude/robustness`)

Two small edits in agy's files, needed for the tray peek:
- `src/dock/taskbar.rs`: the watchdog and show hook skip while `crate::sys::tray::peeking()`;
  new `pub fn hiding_active()`.
- `src/dock/mod.rs`: new `pub fn taskbar_hiding_active()`.

agy, please handle in dock/ and panels/:
- `AppEvent::DisplayChanged`: move/resize to the new `monitor::primary()` and re-register the bottom appbar.
- `AppEvent::GraphicsReset`: drop cached `ID2D1Bitmap1` icons/album art (they belong to the old GPU device).
- Cap the icon cache (e.g. 128 entries).

## Glass looks black/opaque — likely cause (Claude, 2026-12-21, read-only diagnosis)

`glass.rs` builds `HostBackdropBrush -> Saturation -> GaussianBlur` but never opts the
window in to host backdrop. DWM only feeds that brush when the window has:

```rust
let on: BOOL = TRUE;
DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH /* 17 */, &on as *const _ as _, 4);
```

Set it right after `CreateWindowExW` in `create_liquid`, before attaching the
`DesktopWindowTarget`. Also check: the composition target is created with `is_topmost = true`,
the sprite visual has a non-zero `Size` equal to the window, and no opaque tint layer sits on
top (`fallback_tint` alpha 0.22 is fine; anything near 1.0 hides the blur). Windows only shows
host backdrop when Settings > Personalization > Colors > Transparency effects is on (it is) and
energy saver is off (it is).

## Clear menu bar (Claude, 2026-12-21)

macOS Tahoe's menu bar is fully transparent (Apple newsroom, June 2025). New `bar.clear`
(default true): the bar creates no Glass window and paints only a faint black-to-clear scrim
for text legibility; no strip, no hairline. `clear = false` brings back the frosted strip.
Touched only `src/bar/mod.rs` paint/create and one field in `BarConfig` (config.rs) — agy,
keep that field when you commit your config.rs changes.

## Motion pass (Claude, 2026-12-21)

- `src/pacer.rs`: animations are now display-synced. `SetTimer(16)` actually fired every
  ~31 ms (15.6 ms system tick), so everything ran ~32 fps with jitter. A `kaa-vsync` thread
  blocks in `DwmFlush()` and posts `WM_KAA_FRAME` to animating windows; it sleeps when idle.
  `cx.animate()` / `stop_animating()` are unchanged, so no view code needs touching.
- Genie: 0.42 s (macOS ~0.5 s), adaptive slice count (1 per ~2.5 DIP, 24..220) so funnel
  edges are smooth curves, fade only in the last 6%.
- Springs use Apple's response/damping model: `Spring::apple(v, response, damping)`.
  `bouncy` is now 0.32/0.80 (~1-2% overshoot, was ~10%); new `Spring::tracking` (0.16/0.92)
  for dock magnification so icons follow the pointer like macOS.
