//! Paired Bluetooth devices (Classic + LE) and whether they're connected.
//! Blocking WinRT queries: call `paired()` from a worker thread.
//!
//! Connecting audio devices programmatically isn't reliable on Windows
//! (there is no public "connect A2DP" call), so clicking a device opens
//! Settings > Bluetooth instead.

use std::collections::HashSet;

use windows::core::HSTRING;
use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtKind {
    Audio,
    Keyboard,
    Mouse,
    Phone,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BtDevice {
    pub name: String,
    pub connected: bool,
    pub kind: BtKind,
}

fn guess_kind(name: &str) -> BtKind {
    let n = name.to_lowercase();
    let has = |ws: &[&str]| ws.iter().any(|w| n.contains(w));
    if has(&[
        "bud", "pod", "head", "ear", "phone 1", "jbl", "sony wh", "sony wf", "speaker", "soundcore", "bose", "beats",
        "audio", "sound",
    ]) {
        BtKind::Audio
    } else if has(&["keyboard", "keys"]) {
        BtKind::Keyboard
    } else if has(&["mouse", "mx ", "trackpad"]) {
        BtKind::Mouse
    } else if has(&["iphone", "galaxy", "pixel", "phone", "redmi", "tecno", "infinix", "itel", "oppo", "android"]) {
        BtKind::Phone
    } else {
        BtKind::Other
    }
}

fn query_names(selector: windows::core::Result<HSTRING>) -> Vec<String> {
    let Ok(sel) = selector else { return Vec::new() };
    let Ok(list) = DeviceInformation::FindAllAsyncAqsFilter(&sel).and_then(|op| op.get()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in list {
        if let Ok(n) = d.Name() {
            let s = n.to_string();
            if !s.is_empty() {
                out.push(s);
            }
        }
    }
    out
}

/// Paired devices, connected ones first.
pub fn paired() -> Vec<BtDevice> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut connected_set: HashSet<String> = HashSet::new();
    for name in query_names(BluetoothDevice::GetDeviceSelectorFromConnectionStatus(
        BluetoothConnectionStatus::Connected,
    )) {
        connected_set.insert(name);
    }
    for name in query_names(BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(
        BluetoothConnectionStatus::Connected,
    )) {
        connected_set.insert(name);
    }

    let mut out: Vec<BtDevice> = Vec::new();
    for sel in [
        BluetoothDevice::GetDeviceSelectorFromPairingState(true),
        BluetoothLEDevice::GetDeviceSelectorFromPairingState(true),
    ] {
        for name in query_names(sel) {
            let connected = connected_set.contains(&name);
            if let Some(e) = out.iter_mut().find(|e| e.name == name) {
                e.connected |= connected;
            } else {
                out.push(BtDevice { kind: guess_kind(&name), name, connected });
            }
        }
    }
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}
