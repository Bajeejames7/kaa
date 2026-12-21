//! STUB — panels agent implements with Windows.Devices.Radios (Wi-Fi + Bluetooth on/off).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioKind {
    Wifi,
    Bluetooth,
}

/// None if the radio doesn't exist.
pub fn is_on(_kind: RadioKind) -> Option<bool> {
    None
}
pub fn set_on(_kind: RadioKind, _on: bool) {}
