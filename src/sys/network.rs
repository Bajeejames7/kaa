//! Network status via WLAN API (SSID + signal quality) and WinRT
//! `NetworkInformation` (Wi-Fi vs Ethernet vs disconnected, real internet
//! reachability, and background change notifications).
//!
//! All WLAN / WinRT queries run on a dedicated background worker thread
//! (`kaa-net`) with a cached WLAN handle so `status()` returns in microseconds
//! and never blocks the UI thread.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, GUID};
use windows::Foundation::EventRegistrationToken;
use windows::Networking::Connectivity::{
    NetworkConnectivityLevel, NetworkInformation, NetworkStatusChangedEventHandler,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::NetworkManagement::WiFi::{
    wlan_interface_state_connected, wlan_intf_opcode_current_connection, WlanCloseHandle,
    WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
    WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, FindWindowExW, GetWindowThreadProcessId, PostMessageW,
    RegisterClassExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSEXW,
};

use crate::app::{self, AppEvent};

const WM_HUB_POST: u32 = WM_APP + 0x101;
const WM_NET_CHANGED: u32 = WM_APP + 0x102;
const REFRESH_INTERVAL: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Network {
    pub kind: NetKind,
    /// Wi-Fi network name, if on Wi-Fi.
    pub ssid: Option<String>,
    /// 0..=100 for Wi-Fi.
    pub signal: u8,
    /// Internet reachable (not just associated).
    pub internet: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetKind {
    #[default]
    Disconnected,
    Wifi,
    Ethernet,
}

struct WlanClient(HANDLE);
impl Drop for WlanClient {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = WlanCloseHandle(self.0, None);
            }
        }
    }
}

struct WlanMem(*mut c_void);
impl Drop for WlanMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WlanFreeMemory(self.0);
            }
        }
    }
}

struct CachedNet {
    net: Network,
    updated: Instant,
}

static CACHE: Mutex<Option<CachedNet>> = Mutex::new(None);
static REFRESH_TX: OnceLock<Sender<()>> = OnceLock::new();
static REFRESH_QUEUED: AtomicBool = AtomicBool::new(false);
static WATCH_TOKEN: OnceLock<Mutex<Option<EventRegistrationToken>>> = OnceLock::new();
static RELAY_HWND: AtomicIsize = AtomicIsize::new(0);
static NOTIFY_PENDING: AtomicBool = AtomicBool::new(false);

/// Return the latest cached network status immediately (never blocks the UI
/// thread) and trigger a background refresh whenever the cache is empty or
/// older than `REFRESH_INTERVAL`.
pub fn status() -> Network {
    init_relay_hwnd();
    let (snapshot, needs_refresh) = match CACHE.lock() {
        Ok(guard) => match guard.as_ref() {
            Some(c) => (c.net.clone(), c.updated.elapsed() >= REFRESH_INTERVAL),
            None => (Network::default(), true),
        },
        Err(_) => (Network::default(), true),
    };
    if needs_refresh {
        trigger_refresh();
    }
    snapshot
}

/// Subscribe to WinRT `NetworkInformation::NetworkStatusChanged` and post
/// `AppEvent::StatusChanged` back onto the UI thread when connectivity changes.
pub fn watch() {
    let slot = WATCH_TOKEN.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = slot.lock() else {
        return;
    };
    if guard.is_some() {
        return;
    }

    init_relay_hwnd();
    trigger_refresh();

    let handler = NetworkStatusChangedEventHandler::new(|_| {
        trigger_refresh();
        Ok(())
    });
    if let Ok(token) = NetworkInformation::NetworkStatusChanged(&handler) {
        *guard = Some(token);
    }
}

fn trigger_refresh() {
    if REFRESH_QUEUED.swap(true, Ordering::AcqRel) {
        return;
    }
    let tx = REFRESH_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("kaa-net".into())
            .spawn(move || worker_main(rx));
        tx
    });
    if tx.send(()).is_err() {
        REFRESH_QUEUED.store(false, Ordering::Release);
    }
}

fn worker_main(rx: Receiver<()>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut wlan: Option<WlanClient> = None;

    while rx.recv().is_ok() {
        // Coalesce burst triggers before querying.
        while rx.try_recv().is_ok() {}
        REFRESH_QUEUED.store(false, Ordering::Release);

        let next = query_network(&mut wlan);
        let changed = match CACHE.lock() {
            Ok(mut guard) => {
                let prev = guard.as_ref().map(|c| &c.net);
                let changed = prev != Some(&next);
                *guard = Some(CachedNet { net: next, updated: Instant::now() });
                changed
            }
            Err(_) => false,
        };
        if changed {
            post_status_changed();
        }
    }
}

fn query_network(wlan: &mut Option<WlanClient>) -> Network {
    if let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() {
        let level = profile
            .GetNetworkConnectivityLevel()
            .unwrap_or(NetworkConnectivityLevel::None);
        let internet = level == NetworkConnectivityLevel::InternetAccess;
        let is_wlan = profile.IsWlanConnectionProfile().unwrap_or(false);
        let adapter = profile.NetworkAdapter().ok();
        let iana = adapter.as_ref().and_then(|a| a.IanaInterfaceType().ok());
        let adapter_id = adapter.as_ref().and_then(|a| a.NetworkAdapterId().ok());

        if is_wlan || iana == Some(71) {
            let (mut ssid, signal) = query_wlan(wlan, adapter_id);
            if ssid.is_none() {
                ssid = profile
                    .WlanConnectionProfileDetails()
                    .ok()
                    .and_then(|d| d.GetConnectedSsid().ok())
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty());
            }
            return Network { kind: NetKind::Wifi, ssid, signal, internet };
        }

        if level != NetworkConnectivityLevel::None {
            return Network { kind: NetKind::Ethernet, ssid: None, signal: 0, internet };
        }
    }

    // No internet profile (e.g. associated to a local-only Wi-Fi network without a gateway).
    if let (Some(ssid), signal) = query_wlan(wlan, None) {
        return Network { kind: NetKind::Wifi, ssid: Some(ssid), signal, internet: false };
    }

    Network::default()
}

fn query_wlan(wlan: &mut Option<WlanClient>, preferred_adapter: Option<GUID>) -> (Option<String>, u8) {
    if wlan.is_none() {
        let mut negotiated = 0u32;
        let mut handle = HANDLE::default();
        let rc = unsafe { WlanOpenHandle(2, None, &mut negotiated, &mut handle) };
        if rc != ERROR_SUCCESS.0 || handle.is_invalid() {
            return (None, 0);
        }
        *wlan = Some(WlanClient(handle));
    }

    let handle = wlan.as_ref().unwrap().0;
    let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    let rc = unsafe { WlanEnumInterfaces(handle, None, &mut list_ptr) };
    if rc != ERROR_SUCCESS.0 || list_ptr.is_null() {
        // Handle may have gone stale if WLAN AutoConfig restarted; reopen next query.
        *wlan = None;
        return (None, 0);
    }
    let _list_guard = WlanMem(list_ptr.cast());

    let infos = unsafe {
        let count = (*list_ptr).dwNumberOfItems as usize;
        std::slice::from_raw_parts((*list_ptr).InterfaceInfo.as_ptr(), count)
    };

    let mut fallback: Option<(Option<String>, u8)> = None;
    for info in infos {
        if info.isState != wlan_interface_state_connected {
            continue;
        }
        let Some(res) = query_interface_connection(handle, &info.InterfaceGuid) else {
            continue;
        };
        if preferred_adapter == Some(info.InterfaceGuid) {
            return res;
        }
        if fallback.is_none() {
            fallback = Some(res);
        }
    }

    fallback.unwrap_or((None, 0))
}

fn query_interface_connection(handle: HANDLE, guid: &GUID) -> Option<(Option<String>, u8)> {
    let mut data_size = 0u32;
    let mut data_ptr: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        WlanQueryInterface(
            handle,
            guid,
            wlan_intf_opcode_current_connection,
            None,
            &mut data_size,
            &mut data_ptr,
            None,
        )
    };
    if rc != ERROR_SUCCESS.0 || data_ptr.is_null() {
        return None;
    }
    let _data_guard = WlanMem(data_ptr);
    if (data_size as usize) < std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
        return None;
    }

    let attrs = unsafe { &*(data_ptr as *const WLAN_CONNECTION_ATTRIBUTES) };
    let dot11 = &attrs.wlanAssociationAttributes.dot11Ssid;
    let len = (dot11.uSSIDLength as usize).min(dot11.ucSSID.len());
    let ssid = if len > 0 {
        Some(String::from_utf8_lossy(&dot11.ucSSID[..len]).into_owned())
    } else {
        None
    };
    let signal = attrs.wlanAssociationAttributes.wlanSignalQuality.min(100) as u8;
    Some((ssid, signal))
}

fn init_relay_hwnd() {
    if RELAY_HWND.load(Ordering::Acquire) != 0 {
        return;
    }

    // Only create the message-only relay window on the UI thread (matching `kaa_hub`'s thread,
    // or assuming current thread if `kaa_hub` is not yet registered).
    let on_ui_thread = unsafe {
        match FindWindowExW(HWND_MESSAGE, None, w!("kaa_hub"), None) {
            Ok(hub) if !hub.0.is_null() => {
                GetWindowThreadProcessId(hub, None) == GetCurrentThreadId()
            }
            _ => true,
        }
    };
    if !on_ui_thread {
        return;
    }

    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(relay_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("kaa_net_relay"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        if let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("kaa_net_relay"),
            w!("kaa net relay"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinst,
            None,
        ) {
            RELAY_HWND.store(hwnd.0 as isize, Ordering::Release);
        }
    }
}

fn post_status_changed() {
    let relay = RELAY_HWND.load(Ordering::Acquire);
    if relay != 0 {
        if NOTIFY_PENDING.swap(true, Ordering::AcqRel) {
            return;
        }
        let hwnd = HWND(relay as *mut c_void);
        if unsafe { PostMessageW(hwnd, WM_NET_CHANGED, WPARAM(0), LPARAM(0)) }.is_err() {
            NOTIFY_PENDING.store(false, Ordering::Release);
        }
        return;
    }

    // Fallback when called off the UI thread: post directly to `kaa_hub`.
    unsafe {
        if let Ok(hub) = FindWindowExW(HWND_MESSAGE, None, w!("kaa_hub"), None) {
            if !hub.0.is_null() {
                let raw = Box::into_raw(Box::new(AppEvent::StatusChanged));
                if PostMessageW(hub, WM_HUB_POST, WPARAM(0), LPARAM(raw as isize)).is_err() {
                    drop(Box::from_raw(raw));
                }
            }
        }
    }
}

unsafe extern "system" fn relay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NET_CHANGED {
        NOTIFY_PENDING.store(false, Ordering::Release);
        app::post(AppEvent::StatusChanged);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_network_status_fast() {
        let _ = status(); // kick off background query
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if CACHE.lock().ok().and_then(|g| g.as_ref().map(|_| ())).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let populate_ms = start.elapsed();
        let t0 = Instant::now();
        let net = status();
        let elapsed = t0.elapsed();
        println!("network={net:?} (populated in {populate_ms:?}, UI-thread status() call: {elapsed:?})");
        assert!(elapsed.as_millis() < 5);
        assert!(net.signal <= 100);
    }
}
