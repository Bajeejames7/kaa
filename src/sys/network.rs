//! STUB — agy implements (WLAN API: connected SSID + signal; ethernet detection).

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

pub fn status() -> Network {
    Network::default()
}
