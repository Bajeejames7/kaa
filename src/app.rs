//! The message hub. Components never call each other: they `post` an
//! `AppEvent`, and the hub broadcasts it to every surface as `Event::App`.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Sent to surfaces with `lparam = *const AppEvent`.
pub const WM_KAA_APP: u32 = WM_APP + 0x100;
const WM_HUB_POST: u32 = WM_APP + 0x101;
/// Any thread may call [`post_status`] (or `PostMessageW(hub, WM_HUB_STATUS, 0, 0)`)
/// to broadcast `AppEvent::StatusChanged` on the UI thread. Bursts are coalesced.
pub const WM_HUB_STATUS: u32 = WM_APP + 0x102;
/// Coalesced `AppEvent::ShowOsdVolume` broadcast, see [`post_osd_volume`].
const WM_HUB_OSD_VOLUME: u32 = WM_APP + 0x104;

/// Anchors are physical screen pixels: `x` = horizontal centre of the item
/// that was clicked, `y` = bottom edge of the bar. Popups place themselves
/// just below it (clamped to the monitor).
#[derive(Clone, Debug, PartialEq)]
pub enum AppEvent {
    ToggleControlCenter { x: i32, y: i32 },
    TogglePowerMenu { x: i32, y: i32 },
    ToggleBatteryPopover { x: i32, y: i32 },
    ToggleWifiPopover { x: i32, y: i32 },
    ToggleTrayPopover { x: i32, y: i32 },
    ToggleGoMenu { x: i32, y: i32 },
    ToggleWindowMenu { x: i32, y: i32 },
    ToggleSpotlight,
    ToggleNotifications,
    ToggleAboutPc,
    ToggleHelp,
    ToggleSettings,
    ToggleSettingsTab(u8),
    ToggleFinder,
    /// Open a folder in kaa Finder, or (for a file path) open its parent with the file selected.
    OpenFinder(String),
    /// Open the parent folder of this path in kaa Finder and select the item.
    RevealInFinder(String),
    CloseFinder,
    ToggleExpandFinder,
    CloseSettings,
    ToggleExpandSettings,
    ToggleForceQuit,
    ShowOsdVolume,
    /// A hardware volume key kaa took over from Windows (so Windows' own flyout never
    /// appears): 0 = up, 1 = down, 2 = mute.
    VolumeKey(u8),
    ShowOsdBrightness,
    /// Hide every popup except the one named (e.g. "control_center").
    ClosePopups { except: Option<&'static str> },
    /// Something changed that bars/indicators may want to refresh now
    /// (volume, brightness, radio state...).
    StatusChanged,
    /// Live config updated in System Settings — re-read `config::current()` and apply.
    ConfigChanged,
    /// Dark / Light mode, Accent colour, or Liquid Glass style changed — repaint all surfaces.
    ThemeChanged,
    /// Monitor layout, resolution or scaling changed, or Explorer restarted.
    /// Re-read `monitor::primary()` and move/resize yourself. (Debounced.)
    DisplayChanged,
    /// The PC woke from sleep/hibernate. Refresh anything cached.
    Resumed,
    /// The GPU device was recreated. Drop every cached `ID2D1Bitmap1`
    /// (icons, album art) and recreate them lazily; surfaces repaint by themselves.
    GraphicsReset,
    Quit,
}

/// The hub's HWND as an integer, so any thread can post to it. 0 = not created yet.
static HUB: AtomicIsize = AtomicIsize::new(0);
/// A `ShowOsdVolume` broadcast is already queued.
static OSD_PENDING: AtomicBool = AtomicBool::new(false);

fn hub() -> Option<HWND> {
    match HUB.load(Ordering::Acquire) {
        0 => None,
        h => Some(HWND(h as *mut _)),
    }
}

thread_local! {
    static SUBS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

pub fn init() -> Result<()> {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(hub_proc),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: w!("kaa_hub"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("kaa_hub"),
            w!("kaa hub"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            GetModuleHandleW(None)?,
            None,
        )?;
        HUB.store(hwnd.0 as isize, Ordering::Release);
    }
    create_system_listener()?;
    Ok(())
}

/// Ask every visible surface to repaint (after a GPU reset). Hidden surfaces
/// render when they are shown again.
pub fn redraw_all() {
    let subs = SUBS.with(|s| s.borrow().clone());
    for h in subs {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                let _ = PostMessageW(h, WM_APP + 7, WPARAM(1), LPARAM(0));
            }
        }
    }
}

/// Broadcast `AppEvent::StatusChanged` on the UI thread. Safe from any thread;
/// bursts are coalesced into one broadcast.
pub fn post_status() {
    if let Some(h) = hub() {
        unsafe {
            let _ = PostMessageW(h, WM_HUB_STATUS, WPARAM(0), LPARAM(0));
        }
    }
}

/// Broadcast `AppEvent::ShowOsdVolume` on the UI thread. Safe from any thread;
/// while one broadcast is queued further calls are dropped.
pub fn post_osd_volume() {
    let Some(h) = hub() else { return };
    if OSD_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    unsafe {
        if PostMessageW(h, WM_HUB_OSD_VOLUME, WPARAM(0), LPARAM(0)).is_err() {
            OSD_PENDING.store(false, Ordering::Release);
        }
    }
}

// ---------------------------------------------------------------- system broadcasts
//
// Message-only windows never receive broadcasts (WM_DISPLAYCHANGE,
// WM_POWERBROADCAST, WM_SETTINGCHANGE, "TaskbarCreated"), so a hidden
// top-level window listens and turns them into AppEvents.

const TIMER_DISPLAY_DEBOUNCE: usize = 1;
const SPI_SETLOGICALDPIOVERRIDE: usize = 0x009F;
const PBT_APMPOWERSTATUSCHANGE: usize = 0x000A;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_POWERSETTINGCHANGE: usize = 0x8013;

thread_local! {
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Debounced: several display messages usually arrive together.
pub fn notify_display_changed() {
    let h = SYS.with(|s| *s.borrow());
    if !h.is_invalid() {
        unsafe {
            SetTimer(h, TIMER_DISPLAY_DEBOUNCE, 400, None);
        }
    }
}

thread_local! {
    static SYS: RefCell<HWND> = RefCell::new(HWND::default());
}

fn create_system_listener() -> Result<()> {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(sys_proc),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: w!("kaa_sys"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("kaa_sys"),
            w!("kaa system listener"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            GetModuleHandleW(None)?,
            None,
        )?;
        SYS.with(|s| *s.borrow_mut() = hwnd);
        TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(w!("TaskbarCreated"))));
    }
    Ok(())
}

unsafe extern "system" fn sys_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let taskbar_created = TASKBAR_CREATED.with(|t| t.get());
    match msg {
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            notify_display_changed();
            return LRESULT(0);
        }
        WM_SETTINGCHANGE if wp.0 == SPI_SETLOGICALDPIOVERRIDE => {
            notify_display_changed();
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => {
            if lp.0 != 0 {
                let ptr = lp.0 as *const u16;
                let mut len = 0usize;
                while len < 64 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                if s.eq_ignore_ascii_case("ImmersiveColorSet") {
                    // Windows sends this for many reasons (accent, contrast,
                    // even focus assist); only repaint when dark/light flipped.
                    let was_dark = crate::theme::is_dark();
                    let cfg = crate::config::current();
                    crate::theme::sync_from_config(&cfg.appearance);
                    if crate::theme::is_dark() != was_dark {
                        post(AppEvent::ThemeChanged);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_DISPLAY_DEBOUNCE => {
            let _ = KillTimer(hwnd, TIMER_DISPLAY_DEBOUNCE);
            crate::log::info("display changed: re-laying out");
            post(AppEvent::DisplayChanged);
            return LRESULT(0);
        }
        WM_POWERBROADCAST => {
            match wp.0 {
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    crate::log::info("resumed from sleep");
                    post(AppEvent::Resumed);
                    post(AppEvent::StatusChanged);
                    // Displays often reconnect after resume.
                    notify_display_changed();
                    // Some drivers reset the GPU across sleep.
                    if crate::gfx::device_lost() && crate::gfx::reset() {
                        post(AppEvent::GraphicsReset);
                        redraw_all();
                    }
                }
                PBT_APMPOWERSTATUSCHANGE | PBT_POWERSETTINGCHANGE => post_status(),
                _ => {}
            }
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            if wp.0 != 0 {
                crate::log::info("session ending");
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        m if m != 0 && m == taskbar_created => {
            // Explorer restarted: app bars must be registered again.
            crate::log::info("Explorer restarted (TaskbarCreated)");
            notify_display_changed();
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Queue an event for broadcast. Safe to call from any thread; the broadcast
/// always runs on the UI thread. Dropped if the hub does not exist yet.
pub fn post(ev: AppEvent) {
    let Some(hub) = hub() else { return };
    let raw = Box::into_raw(Box::new(ev));
    unsafe {
        if PostMessageW(hub, WM_HUB_POST, WPARAM(0), LPARAM(raw as isize)).is_err() {
            drop(Box::from_raw(raw));
        }
    }
}

pub(crate) fn subscribe(hwnd: HWND) {
    SUBS.with(|s| s.borrow_mut().push(hwnd));
}

pub(crate) fn unsubscribe(hwnd: HWND) {
    SUBS.with(|s| s.borrow_mut().retain(|h| *h != hwnd));
}

unsafe extern "system" fn hub_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_HUB_STATUS {
        // Coalesce bursts from WinRT event threads.
        let mut m = MSG::default();
        while PeekMessageW(&mut m, hwnd, WM_HUB_STATUS, WM_HUB_STATUS, PM_REMOVE).as_bool() {}
        let ev = AppEvent::StatusChanged;
        let subs = SUBS.with(|s| s.borrow().clone());
        for h in subs {
            SendMessageW(h, WM_KAA_APP, WPARAM(0), LPARAM(&ev as *const AppEvent as isize));
        }
        return LRESULT(0);
    }
    if msg == WM_HUB_OSD_VOLUME {
        OSD_PENDING.store(false, Ordering::Release);
        let ev = AppEvent::ShowOsdVolume;
        let subs = SUBS.with(|s| s.borrow().clone());
        for h in subs {
            SendMessageW(h, WM_KAA_APP, WPARAM(0), LPARAM(&ev as *const AppEvent as isize));
        }
        return LRESULT(0);
    }
    if msg == WM_HUB_POST {
        let ev = *Box::from_raw(lp.0 as *mut AppEvent);
        if ev == AppEvent::Quit {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        let subs = SUBS.with(|s| s.borrow().clone());
        for h in subs {
            SendMessageW(h, WM_KAA_APP, WPARAM(0), LPARAM(&ev as *const AppEvent as isize));
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
