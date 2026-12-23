//! Nearby Wi-Fi networks (Native Wifi API) and connecting to saved ones.
//! Every call blocks for a while, so call these from a worker thread.

use std::ffi::c_void;
use std::time::{Duration, Instant};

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
    /// Advertises WPA3-Personal (SAE) only, so a new profile must use SAE.
    pub wpa3: bool,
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
                wpa3: it.dot11DefaultAuthAlgorithm == DOT11_AUTH_ALGO_WPA3_SAE,
            };
            // Dedupe by SSID, keeping the most useful entry.
            if let Some(e) = out.iter_mut().find(|e| e.ssid == net.ssid) {
                e.connected |= net.connected;
                e.signal = e.signal.max(net.signal);
                // Any WPA2-capable entry means a WPA2 profile works (transition mode).
                e.wpa3 &= net.wpa3;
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

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// SSID the interface is currently associated with, if any.
fn associated_ssid(c: &Client, guid: &windows::core::GUID) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        let mut data: *mut c_void = std::ptr::null_mut();
        let rc = WlanQueryInterface(c.0, guid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None);
        if rc != ERROR_SUCCESS.0 || data.is_null() {
            return None;
        }
        let mut out = None;
        if size as usize >= std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
            let attrs = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
            if attrs.isState == wlan_interface_state_connected {
                let d = &attrs.wlanAssociationAttributes.dot11Ssid;
                let len = (d.uSSIDLength as usize).min(d.ucSSID.len());
                out = Some(String::from_utf8_lossy(&d.ucSSID[..len]).into_owned());
            }
        }
        WlanFreeMemory(data as *const _);
        out
    }
}

/// Create a Windows WLAN profile for a brand-new Wi-Fi network (WPA2/WPA3-Personal or Open),
/// connect, and wait until the adapter really associates. On failure (wrong password,
/// out of range) the new profile is deleted again and `false` is returned.
pub fn connect_new(ssid: &str, password: Option<&str>) -> bool {
    let Some(c) = Client::open() else { return false };
    let guids = c.interfaces();
    // Pick WPA3-Personal (SAE) only when the network advertises nothing else.
    let wpa3 = {
        let mut seen = Vec::new();
        for g in &guids {
            list_on(&c, g, &mut seen);
        }
        seen.iter().find(|n| n.ssid == ssid).map(|n| n.wpa3).unwrap_or(false)
    };
    let ssid_xml = escape_xml(ssid);
    let security_xml = match password {
        Some(pw) if !pw.is_empty() => {
            let auth = if wpa3 { "WPA3SAE" } else { "WPA2PSK" };
            format!(
                "<authEncryption><authentication>{auth}</authentication><encryption>AES</encryption><useOneX>false</useOneX></authEncryption>\
                 <sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
                escape_xml(pw)
            )
        }
        _ => "<authEncryption><authentication>open</authentication><encryption>none</encryption><useOneX>false</useOneX></authEncryption>".into(),
    };
    let xml = format!(
        r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
  <name>{ssid_xml}</name>
  <SSIDConfig><SSID><name>{ssid_xml}</name></SSID></SSIDConfig>
  <connectionType>ESS</connectionType>
  <connectionMode>auto</connectionMode>
  <MSM><security>{security_xml}</security></MSM>
</WLANProfile>"#
    );
    let xml_wide: Vec<u16> = xml.encode_utf16().chain(Some(0)).collect();
    let mut saved_on = Vec::new();
    for g in &guids {
        let mut reason = 0u32;
        unsafe {
            let r = WlanSetProfile(
                c.0,
                g,
                0,
                PCWSTR(xml_wide.as_ptr()),
                PCWSTR::null(),
                true,
                None,
                &mut reason,
            );
            if r == ERROR_SUCCESS.0 {
                saved_on.push(*g);
            }
        }
    }
    if saved_on.is_empty() {
        return false;
    }

    let started = connect(ssid);
    if started {
        // WlanConnect only means "request accepted". Poll for a real association.
        let deadline = Instant::now() + Duration::from_millis(6500);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(400));
            if saved_on.iter().any(|g| associated_ssid(&c, g).as_deref() == Some(ssid)) {
                return true;
            }
        }
    }

    // Failed: remove the profile so Windows does not keep retrying a bad password.
    let name: Vec<u16> = ssid.encode_utf16().chain(Some(0)).collect();
    for g in &saved_on {
        unsafe {
            let _ = WlanDeleteProfile(c.0, g, PCWSTR(name.as_ptr()), None);
        }
    }
    false
}
