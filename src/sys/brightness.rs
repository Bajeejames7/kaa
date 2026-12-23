//! Built-in panel brightness through WMI (root\wmi WmiMonitorBrightness).
//!
//! WMI calls take 10-100 ms, so a worker thread owns the (cached) WMI
//! connection. `brightness()` reads a cache; `set_brightness` hands the
//! latest value to the worker, which drops stale ones (natural throttling).
//! External monitors (DDC/CI) are not supported: `brightness()` is None.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

use windows::core::{w, BSTR, VARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Wmi::*;

/// -2 = not probed yet, -1 = unsupported, else 0..=100.
static LEVEL: AtomicI32 = AtomicI32::new(-2);

enum Cmd {
    Read,
    Set(u8),
}

static TX: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();
type Listener = Box<dyn Fn() + Send>;
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

fn send(cmd: Cmd) {
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<Cmd>();
        let _ = std::thread::Builder::new().name("kaa-brightness".into()).spawn(move || worker(rx));
        Mutex::new(tx)
    });
    if let Ok(tx) = tx.lock() {
        let _ = tx.send(cmd);
    }
}

/// 0.0..=1.0, None if the display has no software brightness (or it has not
/// been read yet: the first call starts a background read).
pub fn brightness() -> Option<f32> {
    let v = LEVEL.load(Ordering::Relaxed);
    if v == -2 && TX.get().is_none() {
        send(Cmd::Read);
    }
    (v >= 0).then(|| v as f32 / 100.0)
}

/// True once probing finished and found no WMI brightness.
pub fn unsupported() -> bool {
    LEVEL.load(Ordering::Relaxed) == -1
}

pub fn set_brightness(v: f32) {
    let pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
    if LEVEL.load(Ordering::Relaxed) >= 0 {
        LEVEL.store(pct as i32, Ordering::Relaxed);
    }
    send(Cmd::Set(pct));
}

/// Re-read in the background (e.g. Fn keys changed it); the listener fires.
pub fn refresh() {
    send(Cmd::Read);
}

/// Called on the worker thread after a read finds a new level. Every
/// registered listener is kept (Control Centre and Settings both listen).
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

struct Wmi {
    svc: IWbemServices,
    path: BSTR,
    params: IWbemClassObject,
}

fn connect() -> Option<IWbemServices> {
    unsafe {
        let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let svc = loc
            .ConnectServer(&BSTR::from("ROOT\\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
            .ok()?;
        CoSetProxyBlanket(
            &svc,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
        .ok()?;
        Some(svc)
    }
}

fn first(svc: &IWbemServices, query: &str) -> Option<IWbemClassObject> {
    unsafe {
        let en = svc
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(query),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .ok()?;
        let mut objs = [None];
        let mut n = 0u32;
        let _ = en.Next(WBEM_INFINITE, &mut objs, &mut n);
        if n == 0 {
            return None;
        }
        objs[0].take()
    }
}

fn read(svc: &IWbemServices) -> Option<i32> {
    let obj = first(svc, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")?;
    let mut v = VARIANT::default();
    unsafe { obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None).ok()? };
    u32::try_from(&v).ok().map(|x| x.min(100) as i32)
}

fn setup_methods(svc: IWbemServices) -> Option<Wmi> {
    unsafe {
        let inst = first(&svc, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE")?;
        let mut pv = VARIANT::default();
        inst.Get(w!("__PATH"), 0, &mut pv, None, None).ok()?;
        let path = BSTR::try_from(&pv).ok()?;
        let mut class = None;
        svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)
            .ok()?;
        let class = class?;
        let mut in_sig = None;
        class.GetMethod(w!("WmiSetBrightness"), 0, &mut in_sig, std::ptr::null_mut()).ok()?;
        let params = in_sig?.SpawnInstance(0).ok()?;
        Some(Wmi { svc, path, params })
    }
}

fn apply(wmi: &Wmi, pct: u8) {
    unsafe {
        let b = VARIANT::from(pct);
        let t = VARIANT::from(0i32);
        let _ = wmi.params.Put(w!("Brightness"), 0, &b, 0);
        let _ = wmi.params.Put(w!("Timeout"), 0, &t, 0);
        let _ = wmi.svc.ExecMethod(
            &wmi.path,
            &BSTR::from("WmiSetBrightness"),
            WBEM_GENERIC_FLAG_TYPE(0),
            None,
            &wmi.params,
            None,
            None,
        );
    }
}

fn worker(rx: Receiver<Cmd>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let svc = connect();
    let level = svc.as_ref().and_then(read);
    LEVEL.store(level.unwrap_or(-1), Ordering::Relaxed);
    notify();
    // Keep a read handle even if the set methods cannot be prepared.
    let svc_read = match (&svc, level) {
        (Some(svc), Some(_)) => Some(svc.clone()),
        _ => None,
    };
    let wmi = match (svc, level) {
        (Some(svc), Some(_)) => setup_methods(svc),
        _ => None,
    };
    while let Ok(cmd) = rx.recv() {
        // Coalesce: only the newest pending Set matters.
        let (mut set, mut read_now) = (None, false);
        for c in std::iter::once(cmd).chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            match c {
                Cmd::Set(p) => set = Some(p),
                Cmd::Read => read_now = true,
            }
        }
        if let (Some(pct), Some(w)) = (set, &wmi) {
            apply(w, pct);
            LEVEL.store(pct as i32, Ordering::Relaxed);
        }
        if read_now && set.is_none() {
            if let Some(v) = svc_read.as_ref().and_then(read) {
                if LEVEL.swap(v, Ordering::Relaxed) != v {
                    notify();
                }
            }
        }
    }
}
