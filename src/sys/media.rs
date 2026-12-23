//! Now Playing via WinRT `GlobalSystemMediaTransportControlsSessionManager`.
//!
//! All WinRT async operations and WIC thumbnail decoding run on a dedicated
//! background MTA worker thread so the UI thread is never blocked. Updates are
//! cached in `SNAPSHOT` and broadcast as `AppEvent::StatusChanged` through
//! the thread-safe `app::post_status()`.

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

use windows::core::Interface;
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as MediaSession,
    GlobalSystemMediaTransportControlsSessionManager as MediaManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IStream, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::WinRT::CreateStreamOverRandomAccessStream;

use crate::app;

const THUMB_SIZE: u32 = 128;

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

enum MediaCmd {
    SessionChanged,
    RefreshProps,
    RefreshPlayback,
    PlayPause,
    Next,
    Previous,
}

static SNAPSHOT: Mutex<Option<NowPlaying>> = Mutex::new(None);
static CMD_TX: OnceLock<Sender<MediaCmd>> = OnceLock::new();

/// Call once at startup. Never blocks the calling thread.
pub fn init() {
    CMD_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let worker_tx = tx.clone();
        let _ = std::thread::Builder::new()
            .name("kaa-media".into())
            .spawn(move || worker_main(worker_tx, rx));
        tx
    });
}

/// Latest cached snapshot; None when nothing is playing.
pub fn now_playing() -> Option<NowPlaying> {
    SNAPSHOT.lock().ok().and_then(|g| g.clone())
}

pub fn play_pause() {
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(MediaCmd::PlayPause);
    }
}

pub fn next() {
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(MediaCmd::Next);
    }
}

pub fn previous() {
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(MediaCmd::Previous);
    }
}

struct ActiveSession {
    session: MediaSession,
    props_token: Option<EventRegistrationToken>,
    playback_token: Option<EventRegistrationToken>,
}

impl ActiveSession {
    fn attach(session: MediaSession, tx: &Sender<MediaCmd>) -> Self {
        let tx_props = tx.clone();
        let props_handler = TypedEventHandler::new(move |_, _| {
            let _ = tx_props.send(MediaCmd::RefreshProps);
            Ok(())
        });
        let props_token = session.MediaPropertiesChanged(&props_handler).ok();

        let tx_pb = tx.clone();
        let pb_handler = TypedEventHandler::new(move |_, _| {
            let _ = tx_pb.send(MediaCmd::RefreshPlayback);
            Ok(())
        });
        let playback_token = session.PlaybackInfoChanged(&pb_handler).ok();

        Self { session, props_token, playback_token }
    }

    fn detach(self) {
        if let Some(tok) = self.props_token {
            let _ = self.session.RemoveMediaPropertiesChanged(tok);
        }
        if let Some(tok) = self.playback_token {
            let _ = self.session.RemovePlaybackInfoChanged(tok);
        }
    }
}

fn worker_main(tx: Sender<MediaCmd>, rx: Receiver<MediaCmd>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let wic: Option<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };

    // The media service can be slow to come up right after sign-in.
    let mut manager = None;
    for attempt in 0..5 {
        if let Ok(m) = MediaManager::RequestAsync().and_then(|op| op.get()) {
            manager = Some(m);
            break;
        }
        if attempt < 4 {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
    let Some(manager) = manager else {
        return;
    };

    let tx_sess = tx.clone();
    let sess_handler = TypedEventHandler::new(move |_, _| {
        let _ = tx_sess.send(MediaCmd::SessionChanged);
        Ok(())
    });
    let _manager_token = manager.CurrentSessionChanged(&sess_handler).ok();

    let mut active: Option<ActiveSession> = None;
    rebind_session(&manager, &mut active, &tx, wic.as_ref());

    while let Ok(first_cmd) = rx.recv() {
        let mut session_changed = false;
        let mut refresh_props = false;
        let mut refresh_playback = false;
        let mut actions = Vec::new();

        let mut handle_cmd = |cmd: MediaCmd| match cmd {
            MediaCmd::SessionChanged => session_changed = true,
            MediaCmd::RefreshProps => refresh_props = true,
            MediaCmd::RefreshPlayback => refresh_playback = true,
            MediaCmd::PlayPause | MediaCmd::Next | MediaCmd::Previous => actions.push(cmd),
        };

        handle_cmd(first_cmd);
        while let Ok(next_cmd) = rx.try_recv() {
            handle_cmd(next_cmd);
        }

        if session_changed {
            rebind_session(&manager, &mut active, &tx, wic.as_ref());
        } else if refresh_props {
            if let Some(a) = &active {
                refresh_full(&a.session, wic.as_ref());
            } else {
                update_snapshot(None);
            }
        } else if refresh_playback {
            if let Some(a) = &active {
                refresh_playback_only(&a.session, wic.as_ref());
            } else {
                update_snapshot(None);
            }
        }

        if let Some(a) = &active {
            for act in actions {
                match act {
                    // Wait for each command so a quick burst is applied in order.
                    MediaCmd::PlayPause => {
                        let _ = a.session.TryTogglePlayPauseAsync().and_then(|op| op.get());
                    }
                    MediaCmd::Next => {
                        let _ = a.session.TrySkipNextAsync().and_then(|op| op.get());
                    }
                    MediaCmd::Previous => {
                        let _ = a.session.TrySkipPreviousAsync().and_then(|op| op.get());
                    }
                    _ => {}
                }
            }
        }
    }
}

fn rebind_session(
    manager: &MediaManager,
    active: &mut Option<ActiveSession>,
    tx: &Sender<MediaCmd>,
    wic: Option<&IWICImagingFactory>,
) {
    if let Some(prev) = active.take() {
        prev.detach();
    }
    match manager.GetCurrentSession() {
        Ok(session) => {
            let bound = ActiveSession::attach(session, tx);
            refresh_full(&bound.session, wic);
            *active = Some(bound);
        }
        Err(_) => {
            update_snapshot(None);
        }
    }
}

fn refresh_playback_only(session: &MediaSession, wic: Option<&IWICImagingFactory>) {
    let status = session
        .GetPlaybackInfo()
        .ok()
        .and_then(|p| p.PlaybackStatus().ok());

    if status == Some(PlaybackStatus::Closed) || status == Some(PlaybackStatus::Stopped) {
        update_snapshot(None);
        return;
    }

    let playing = status == Some(PlaybackStatus::Playing);
    let has_existing = SNAPSHOT.lock().ok().map(|g| g.is_some()).unwrap_or(false);
    if !has_existing {
        refresh_full(session, wic);
        return;
    }

    let mut changed = false;
    if let Ok(mut guard) = SNAPSHOT.lock() {
        if let Some(np) = guard.as_mut() {
            if np.playing != playing {
                np.playing = playing;
                changed = true;
            }
        }
    }
    if changed {
        post_status_changed();
    }
}

fn refresh_full(session: &MediaSession, wic: Option<&IWICImagingFactory>) {
    let status = session
        .GetPlaybackInfo()
        .ok()
        .and_then(|p| p.PlaybackStatus().ok());

    if status == Some(PlaybackStatus::Closed) || status == Some(PlaybackStatus::Stopped) {
        update_snapshot(None);
        return;
    }

    let playing = status == Some(PlaybackStatus::Playing);
    let props = match session.TryGetMediaPropertiesAsync().and_then(|op| op.get()) {
        Ok(p) => p,
        Err(_) => {
            update_snapshot(None);
            return;
        }
    };

    let title = props.Title().map(|s| s.to_string()).unwrap_or_default().trim().to_string();
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default().trim().to_string();
    let app = session
        .SourceAppUserModelId()
        .map(|s| friendly_app_name(&s.to_string()))
        .unwrap_or_default();

    if title.is_empty() && artist.is_empty() && !playing {
        update_snapshot(None);
        return;
    }

    let thumbnail = props
        .Thumbnail()
        .ok()
        .and_then(|thumb_ref| wic.and_then(|f| decode_thumbnail(f, &thumb_ref)));

    update_snapshot(Some(NowPlaying { title, artist, app, playing, thumbnail }));
}

fn update_snapshot(next: Option<NowPlaying>) {
    let changed = if let Ok(mut guard) = SNAPSHOT.lock() {
        if *guard != next {
            *guard = next;
            true
        } else {
            false
        }
    } else {
        false
    };
    if changed {
        post_status_changed();
    }
}

fn decode_thumbnail(
    factory: &IWICImagingFactory,
    thumb_ref: &IRandomAccessStreamReference,
) -> Option<(u32, u32, Vec<u8>)> {
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let com_stream: IStream = unsafe { CreateStreamOverRandomAccessStream(&stream).ok()? };

    unsafe {
        let decoder = factory
            .CreateDecoderFromStream(&com_stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }

        // Center-crop rectangular artwork (e.g. 16:9 YouTube) to a square before scaling.
        let source: IWICBitmapSource = if w != h {
            let side = w.min(h);
            let rect = WICRect {
                X: ((w - side) / 2) as i32,
                Y: ((h - side) / 2) as i32,
                Width: side as i32,
                Height: side as i32,
            };
            let clipper = factory.CreateBitmapClipper().ok()?;
            clipper.Initialize(&frame, &rect).ok()?;
            clipper.cast().ok()?
        } else {
            frame.cast().ok()?
        };

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&source, THUMB_SIZE, THUMB_SIZE, WICBitmapInterpolationModeHighQualityCubic)
            .ok()?;

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = THUMB_SIZE * 4;
        let mut pixels = vec![0u8; (stride * THUMB_SIZE) as usize];
        converter.CopyPixels(std::ptr::null(), stride, &mut pixels).ok()?;
        Some((THUMB_SIZE, THUMB_SIZE, pixels))
    }
}

fn friendly_app_name(aumid: &str) -> String {
    let trimmed = aumid.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let lower = trimmed.to_ascii_lowercase();
    const KNOWN: &[(&str, &str)] = &[
        ("spotify", "Spotify"),
        ("msedge", "Microsoft Edge"),
        ("chrome", "Google Chrome"),
        ("firefox", "Firefox"),
        ("brave", "Brave"),
        ("opera", "Opera"),
        ("vivaldi", "Vivaldi"),
        ("applemusic", "Apple Music"),
        ("zunemusic", "Media Player"),
        ("windowsmediaplayer", "Media Player"),
        ("wmplayer", "Windows Media Player"),
        ("vlc", "VLC"),
        ("foobar2000", "foobar2000"),
        ("musicbee", "MusicBee"),
        ("tidal", "TIDAL"),
        ("deezer", "Deezer"),
        ("soundcloud", "SoundCloud"),
        ("youtubemusic", "YouTube Music"),
        ("netflix", "Netflix"),
        ("primevideo", "Prime Video"),
        ("disney", "Disney+"),
        ("whatsapp", "WhatsApp"),
        ("telegram", "Telegram"),
        ("discord", "Discord"),
        ("potplayer", "PotPlayer"),
        ("mpv", "mpv"),
    ];
    for &(needle, label) in KNOWN {
        if lower.contains(needle) {
            return label.to_string();
        }
    }

    // Handle desktop exe paths / filenames (e.g. "MyPlayer.exe" or "C:\...\MyPlayer.exe").
    if lower.ends_with(".exe") {
        if let Some(stem) = Path::new(trimmed).file_stem().and_then(|s| s.to_str()) {
            return capitalize_first(stem);
        }
    }

    // Handle packaged AUMIDs: "Publisher.AppName_hash!AppId"
    let base = trimmed.split('!').next().unwrap_or(trimmed);
    let pkg = base.split('_').next().unwrap_or(base);
    let last_seg = pkg.rsplit('.').next().unwrap_or(pkg);
    capitalize_first(last_seg)
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn post_status_changed() {
    app::post_status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn friendly_aumid_mapping() {
        assert_eq!(friendly_app_name("Spotify.exe"), "Spotify");
        assert_eq!(friendly_app_name("MSEdge"), "Microsoft Edge");
        assert_eq!(friendly_app_name("chrome.exe"), "Google Chrome");
        assert_eq!(
            friendly_app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
            "Media Player"
        );
        assert_eq!(friendly_app_name("C:\\Tools\\customplayer.exe"), "Customplayer");
    }

    #[test]
    fn init_is_non_blocking() {
        let t0 = Instant::now();
        init();
        let init_elapsed = t0.elapsed();
        std::thread::sleep(std::time::Duration::from_millis(250));
        let snap = now_playing();
        println!(
            "media init took {init_elapsed:?}, snapshot={:?}",
            snap.as_ref().map(|s| (&s.app, &s.title, &s.artist, s.playing, s.thumbnail.as_ref().map(|t| (t.0, t.1, t.2.len()))))
        );
        assert!(init_elapsed.as_millis() < 50);
    }
}
