//! System status and controls. Each submodule is plain functions, cheap
//! enough to call from the UI thread every few seconds. Anything slow must
//! cache internally.
//!
//! Ownership while the swarm builds it:
//! - battery.rs, network.rs, foreground.rs, media.rs -> agy
//! - audio.rs, brightness.rs, radios.rs, power.rs -> panels agent
//! - apps.rs (window list, icons, launching)  -> dock agent

pub mod appearance;
pub mod apps;
pub mod icons;
pub mod audio;
pub mod battery;
pub mod bluetooth;
pub mod brightness;
pub mod focus;
pub mod foreground;
pub mod tray;
pub mod media;
pub mod network;
pub mod power;
pub mod radios;
pub mod toast_activate;
pub mod wifi_list;
pub mod winkey;
