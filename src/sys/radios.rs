//! Wi-Fi / Bluetooth radios (Windows.Devices.Radios) and airplane mode.
//!
//! Everything WinRT runs on one MTA worker thread that owns the `Radio`
//! objects. `is_on` only reads a cache, so the bar can call it freely.
//! The cache is kept fresh by `Radio::StateChanged`, which also fires the
//! listener set with `on_change` (on a background thread).
//!
//! Airplane mode uses the shell's undocumented RadioManagementAPI
//! (`IRadioManager::Get/SetSystemRadioState`, what Quick Settings calls).
//! If that is missing, it falls back to switching every radio off/on.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

use windows::core::{IInspectable, GUID, HRESULT};
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind as WinKind, RadioState};
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows_core::{interface, IUnknown, IUnknown_Vtbl};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioKind {
    Wifi,
    Bluetooth,
}

// 0 = unknown/absent, 1 = off, 2 = on.
static WIFI: AtomicU8 = AtomicU8::new(0);
static BT: AtomicU8 = AtomicU8::new(0);
// 0 = unknown, 1 = airplane off, 2 = airplane on.
static AIRPLANE: AtomicU8 = AtomicU8::new(0);

type Listener = Box<dyn Fn() + Send>;
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

enum Cmd {
    /// Switch a radio; carries the cached value before the optimistic update
    /// so a failed switch can put it back.
    Set(RadioKind, bool, u8),
    Airplane(bool),
    Refresh,
    Poll,
}

static TX: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();

fn slot(kind: RadioKind) -> &'static AtomicU8 {
    match kind {
        RadioKind::Wifi => &WIFI,
        RadioKind::Bluetooth => &BT,
    }
}

fn decode(v: u8) -> Option<bool> {
    match v {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

fn send(cmd: Cmd) {
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<Cmd>();
        let _ = std::thread::Builder::new().name("kaa-radios".into()).spawn(move || worker(rx));
        Mutex::new(tx)
    });
    if let Ok(tx) = tx.lock() {
        let _ = tx.send(cmd);
    }
}

fn ensure_started() {
    if TX.get().is_none() {
        send(Cmd::Refresh);
    }
}

/// Cached state. None if the radio doesn't exist (or isn't known yet: the
/// first call starts the worker, which fills the cache in ~100 ms).
pub fn is_on(kind: RadioKind) -> Option<bool> {
    ensure_started();
    decode(slot(kind).load(Ordering::Relaxed))
}

/// Switch a radio on/off in the background.
pub fn set_on(kind: RadioKind, on: bool) {
    // Optimistic: the UI shows the new state at once; StateChanged confirms.
    let prev = slot(kind).load(Ordering::Relaxed);
    if prev != 0 {
        slot(kind).store(if on { 2 } else { 1 }, Ordering::Relaxed);
    }
    send(Cmd::Set(kind, on, prev));
}

/// Airplane mode (None = not known yet).
pub fn airplane() -> Option<bool> {
    ensure_started();
    decode(AIRPLANE.load(Ordering::Relaxed))
}

pub fn set_airplane(on: bool) {
    AIRPLANE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    send(Cmd::Airplane(on));
}

/// Re-read every radio (e.g. when Control Centre opens).
pub fn refresh() {
    send(Cmd::Refresh);
}

/// Called on a background thread whenever a radio or airplane mode changes.
/// Every registered listener is kept (Control Centre and Settings both listen).
pub fn on_change(f: impl Fn() + Send + 'static) {
    if let Ok(mut l) = LISTENERS.lock() {
        l.push(Box::new(f));
    }
}

fn notify() {
    if let Ok(l) = LISTENERS.lock() {
        for f in l.iter() {
            f();
        }
    }
    crate::app::post_status();
}

// ---------------------------------------------------------------- airplane

#[interface("db3afbfb-08e6-46c6-aa70-bf9a34c30ab7")]
unsafe trait IRadioManager: IUnknown {
    fn IsRMSupported(&self, state: *mut u32) -> HRESULT;
    fn GetUIRadioInstances(&self, out: *mut *mut core::ffi::c_void) -> HRESULT;
    fn GetSystemRadioState(&self, enabled: *mut i32, p2: *mut i32, reason: *mut i32) -> HRESULT;
    fn SetSystemRadioState(&self, enabled: i32) -> HRESULT;
}

const CLSID_RADIO_MANAGEMENT: GUID = GUID::from_u128(0x581333f6_28db_41be_bc7a_ff201f12f3f6);

fn read_airplane(rm: &Option<IRadioManager>) -> Option<bool> {
    let rm = rm.as_ref()?;
    let (mut en, mut p2, mut reason) = (0i32, 0i32, 0i32);
    unsafe { rm.GetSystemRadioState(&mut en, &mut p2, &mut reason).ok().ok()? };
    Some(en == 0)
}

// ---------------------------------------------------------------- worker

struct Held {
    radio: Radio,
    kind: RadioKind,
    token: i64,
}

fn map_kind(k: WinKind) -> Option<RadioKind> {
    if k == WinKind::WiFi {
        Some(RadioKind::Wifi)
    } else if k == WinKind::Bluetooth {
        Some(RadioKind::Bluetooth)
    } else {
        None
    }
}

fn store_state(kind: RadioKind, st: RadioState) {
    slot(kind).store(if st == RadioState::On { 2 } else { 1 }, Ordering::Relaxed);
}

fn load_radios(held: &mut Vec<Held>) {
    for h in held.drain(..) {
        let _ = h.radio.RemoveStateChanged(EventRegistrationToken { Value: h.token });
    }
    let Ok(list) = Radio::GetRadiosAsync().and_then(|op| op.get()) else { return };
    let mut seen = [false; 2];
    for r in list {
        let Some(kind) = r.Kind().ok().and_then(map_kind) else { continue };
        // First radio of each kind wins (laptops have one of each).
        if seen[kind as usize] {
            continue;
        }
        seen[kind as usize] = true;
        if let Ok(st) = r.State() {
            store_state(kind, st);
        }
        let handler = TypedEventHandler::<Radio, IInspectable>::new(move |sender: &Option<Radio>, _| {
            if let Some(r) = sender {
                if let Ok(st) = r.State() {
                    store_state(kind, st);
                }
            }
            // Re-read airplane mode on the worker, which then notifies.
            send(Cmd::Poll);
            Ok(())
        });
        let token = r.StateChanged(&handler).map(|t| t.Value).unwrap_or(0);
        held.push(Held { radio: r, kind, token });
    }
    for (i, s) in seen.iter().enumerate() {
        if !s {
            [&WIFI, &BT][i].store(0, Ordering::Relaxed);
        }
    }
}

/// Returns whether the radio ended up in the requested state.
fn set_radio(held: &[Held], kind: RadioKind, on: bool) -> bool {
    let Some(h) = held.iter().find(|h| h.kind == kind) else { return false };
    let want = if on { RadioState::On } else { RadioState::Off };
    let res = h.radio.SetStateAsync(want).and_then(|op| op.get());
    let ok = matches!(res, Ok(RadioAccessStatus::Allowed));
    match h.radio.State() {
        Ok(st) => {
            store_state(kind, st);
            st == want
        }
        Err(_) => ok,
    }
}

fn worker(rx: Receiver<Cmd>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let access_ok = Radio::RequestAccessAsync()
        .and_then(|op| op.get())
        .map(|s| s == RadioAccessStatus::Allowed)
        .unwrap_or(false);
    let rm: Option<IRadioManager> = unsafe { CoCreateInstance(&CLSID_RADIO_MANAGEMENT, None, CLSCTX_ALL).ok() };
    let mut held = Vec::new();
    let mut loaded = false;
    // Fallback airplane mode: which radios were on before it switched them off.
    let mut restore = [true, true];
    while let Ok(cmd) = rx.recv() {
        if !loaded {
            load_radios(&mut held);
            loaded = true;
        }
        match cmd {
            Cmd::Refresh => load_radios(&mut held),
            Cmd::Poll => {}
            Cmd::Set(kind, on, prev) => {
                let ok = access_ok && set_radio(&held, kind, on);
                if !ok {
                    // Undo the optimistic value: read the radio back, or restore the old cache.
                    match held.iter().find(|h| h.kind == kind).and_then(|h| h.radio.State().ok()) {
                        Some(st) => store_state(kind, st),
                        None => slot(kind).store(prev, Ordering::Relaxed),
                    }
                }
                if kind == RadioKind::Wifi {
                    crate::sys::network::force_refresh();
                }
            }
            Cmd::Airplane(on) => {
                let ok = rm
                    .as_ref()
                    .map(|m| unsafe { m.SetSystemRadioState(if on { 0 } else { 1 }).is_ok() })
                    .unwrap_or(false);
                if ok {
                    // The system radio state lags the call slightly; read it back after.
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                if !ok && access_ok {
                    for (i, k) in [RadioKind::Wifi, RadioKind::Bluetooth].into_iter().enumerate() {
                        if on {
                            restore[i] = decode(slot(k).load(Ordering::Relaxed)).unwrap_or(false);
                            let _ = set_radio(&held, k, false);
                        } else if restore[i] {
                            let _ = set_radio(&held, k, true);
                        }
                    }
                }
                crate::sys::network::force_refresh();
            }
        }
        let air = read_airplane(&rm).unwrap_or_else(|| {
            let w = decode(WIFI.load(Ordering::Relaxed));
            let b = decode(BT.load(Ordering::Relaxed));
            w != Some(true) && b != Some(true) && (w.is_some() || b.is_some())
        });
        AIRPLANE.store(if air { 2 } else { 1 }, Ordering::Relaxed);
        notify();
    }
}
