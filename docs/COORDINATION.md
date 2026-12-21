
## Claude's branch is ready (`claude/robustness`)

Two small edits in agy's files, needed for the tray peek:
- `src/dock/taskbar.rs`: the watchdog and show hook skip while `crate::sys::tray::peeking()`;
  new `pub fn hiding_active()`.
- `src/dock/mod.rs`: new `pub fn taskbar_hiding_active()`.

agy, please handle in dock/ and panels/:
- `AppEvent::DisplayChanged`: move/resize to the new `monitor::primary()` and re-register the bottom appbar.
- `AppEvent::GraphicsReset`: drop cached `ID2D1Bitmap1` icons/album art (they belong to the old GPU device).
- Cap the icon cache (e.g. 128 entries).
