//! Nearby Wi-Fi networks (Native Wifi API) and connecting to saved ones.
//! Every call blocks for a while, so call these from a worker thread.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::WiFi::*;

#[derive(Clone, Debug, PartialEq)]
pub struct WifiNetwork {
    pub ssid: String,
    /// 0..=100
    pub signal: u8,
    pub secured: bool,
    pub connected: bool,
    /// Saved profile name, if Windows knows this network.
    pub profile: Option<String>,
}

struct Client(HANDLE);

impl Client {
    fn open() -> Option<Client> {
        let mut ver = 0u32;
        let mut h = HANDLE::default();
        let r = unsafe { WlanOpenHandle(2, None, &mut ver, &mut h) };
        (r == ERROR_SUCCESS.0).then_some(Client(h))
    }

    fn interfaces(&self) -> Vec<windows::core::GUID> {
        let mut out = Vec::new();
        unsafe {
            let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
            if WlanEnumInterfaces(self.0, None, &mut list) != ERROR_SUCCESS.0 || list.is_null() {
                return out;
            }
            let n = (*list).dwNumberOfItems as usize;
            let items = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), n);
            out.extend(items.iter().map(|i| i.InterfaceGuid));
            WlanFreeMemory(list as *const _);
        }
        out
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.0, None);
        }
    }
}

fn wide_to_string(w: &[u16]) -> String {
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

fn list_on(c: &Client, guid: &windows::core::GUID, out: &mut Vec<WifiNetwork>) {
    unsafe {
        let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
        if WlanGetAvailableNetworkList(c.0, guid, 0, None, &mut list) != ERROR_SUCCESS.0 || list.is_null() {
            return;
        }
        let n = (*list).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list).Network.as_ptr(), n);
        for it in items {
            let len = (it.dot11Ssid.uSSIDLength as usize).min(32);
            let ssid = String::from_utf8_lossy(&it.dot11Ssid.ucSSID[..len]).to_string();
            if ssid.is_empty() {
                continue; // hidden network
            }
            let profile = wide_to_string(&it.strProfileName);
            let net = WifiNetwork {
                ssid,
                signal: it.wlanSignalQuality.min(100) as u8,
                secured: it.bSecurityEnabled.as_bool(),
                connected: it.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
                profile: (!profile.is_empty()).then_some(profile),
            };
            // Dedupe by SSID, keeping the most useful entry.
            if let Some(e) = out.iter_mut().find(|e| e.ssid == net.ssid) {
                e.connected |= net.connected;
                e.signal = e.signal.max(net.signal);
                if e.profile.is_none() {
                    e.profile = net.profile;
                }
            } else {
                out.push(net);
            }
        }
        WlanFreeMemory(list as *const _);
    }
}

fn sorted(mut v: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    v.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    v
}

/// Networks Windows already knows about (no scan, fast).
pub fn cached() -> Vec<WifiNetwork> {
    let Some(c) = Client::open() else { return Vec::new() };
    let mut out = Vec::new();
    for g in c.interfaces() {
        list_on(&c, &g, &mut out);
    }
    sorted(out)
}

/// Ask the adapter to rescan, wait for it (~3 s), then list.
pub fn scan() -> Vec<WifiNetwork> {
    if let Some(c) = Client::open() {
        for g in c.interfaces() {
            unsafe {
                WlanScan(c.0, &g, None, None, None);
            }
        }
        // Scan completion is a notification; a fixed wait is simpler and the
        // caller already showed the cached list.
        std::thread::sleep(std::time::Duration::from_millis(3500));
    }
    cached()
}

/// Connect using the saved profile. Returns false if it could not start.
pub fn connect(profile: &str) -> bool {
    let Some(c) = Client::open() else { return false };
    let wide: Vec<u16> = profile.encode_utf16().chain(Some(0)).collect();
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(wide.as_ptr()),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_any,
        dwFlags: 0,
    };
    let mut ok = false;
    for g in c.interfaces() {
        unsafe {
            if WlanConnect(c.0, &g, &params, None) == ERROR_SUCCESS.0 {
                ok = true;
            }
        }
    }
    ok
}
