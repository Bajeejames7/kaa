//! STUB — agy implements with WinRT GlobalSystemMediaTransportControlsSessionManager.
//! Must never block the UI thread: keep a cached snapshot updated from WinRT
//! events (or a background thread) and `app::post(AppEvent::StatusChanged)`
//! when it changes.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    /// Source app friendly name, e.g. "Spotify", "Microsoft Edge".
    pub app: String,
    pub playing: bool,
    /// Album art as premultiplied BGRA, top-down: (width, height, pixels).
    pub thumbnail: Option<(u32, u32, Vec<u8>)>,
}

/// Call once at startup (UI thread).
pub fn init() {}

/// Latest cached snapshot; None when nothing is playing.
pub fn now_playing() -> Option<NowPlaying> {
    None
}
pub fn play_pause() {}
pub fn next() {}
pub fn previous() {}
