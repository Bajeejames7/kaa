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
