//! Output volume (Core Audio) and the output device picker.
//!
//! Calls are in-process COM and take microseconds, so they run on the UI
//! thread. The default endpoint's `IAudioEndpointVolume` is cached and
//! re-resolved when the default device changes (`refresh`).
//!
//! Switching the default device uses the undocumented `IPolicyConfig`
//! (what the Sound control panel and every "audio switcher" use).
//!
//! `watch()` starts one MTA thread that subscribes to endpoint volume/mute
//! changes (`IAudioEndpointVolumeCallback`) and default device changes
//! (`IMMNotificationClient`). Every change, including the hardware volume and
//! mute keys, is broadcast as `StatusChanged` once Windows has applied it, and
//! changes made outside kaa also raise the volume OSD.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;

use windows::core::{implement, GUID, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows_core::{interface, IUnknown, IUnknown_Vtbl, Interface};

/// Event context kaa passes to every volume/mute change it makes, so the
/// change callback can tell kaa's own changes from keys and other apps.
pub const KAA_AUDIO_CONTEXT: GUID = GUID::from_u128(0x6b61615f_6175_6469_6f5f_636f6e746578);

/// Bumped whenever the default render endpoint may have changed; the UI
/// thread's cached `IAudioEndpointVolume` is dropped when it is stale.
static DEVICE_GEN: AtomicU64 = AtomicU64::new(0);
static WATCHING: AtomicBool = AtomicBool::new(false);
static WATCH_STARTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub default: bool,
}

struct Cache {
    id: String,
    gen: u64,
    vol: IAudioEndpointVolume,
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

fn enumerator() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}

fn device_id(d: &IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn default_id() -> Option<String> {
    let e = enumerator()?;
    let d = unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole).ok()? };
    device_id(&d)
}

fn with_vol<R>(f: impl FnOnce(&IAudioEndpointVolume) -> Option<R>) -> Option<R> {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let gen = DEVICE_GEN.load(Ordering::Acquire);
        if c.as_ref().map(|x| x.gen != gen).unwrap_or(false) {
            *c = None;
        }
        if c.is_none() {
            let e = enumerator()?;
            let d = unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole).ok()? };
            let vol: IAudioEndpointVolume = unsafe { d.Activate(CLSCTX_ALL, None).ok()? };
            *c = Some(Cache { id: device_id(&d).unwrap_or_default(), gen, vol });
        }
        f(&c.as_ref()?.vol)
    })
}

/// Drop the cached endpoint if the default device changed. Cheap; call when
/// a panel opens.
pub fn refresh() {
    if is_watching() {
        // The device watcher bumps DEVICE_GEN on every default change.
        return;
    }
    let id = default_id();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().map(|x| Some(&x.id) != id.as_ref()).unwrap_or(false) {
            *c = None;
        }
    });
}

/// 0.0..=1.0, None when there is no output device.
pub fn volume() -> Option<f32> {
    with_vol(|v| unsafe { v.GetMasterVolumeLevelScalar().ok() })
}

pub fn set_volume(level: f32) {
    with_vol(|v| unsafe { v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), &KAA_AUDIO_CONTEXT).ok() });
}

pub fn muted() -> bool {
    with_vol(|v| unsafe { v.GetMute().ok().map(|b| b.as_bool()) }).unwrap_or(false)
}

pub fn set_muted(m: bool) {
    with_vol(|v| unsafe { v.SetMute(m, &KAA_AUDIO_CONTEXT).ok() });
}

/// Active output devices, default first-marked.
pub fn devices() -> Vec<AudioDevice> {
    let mut out = Vec::new();
    let Some(e) = enumerator() else { return out };
    let def = default_id();
    unsafe {
        let Ok(col) = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return out };
        let n = col.GetCount().unwrap_or(0);
        for i in 0..n {
            let Ok(d) = col.Item(i) else { continue };
            let Some(id) = device_id(&d) else { continue };
            let name = d
                .OpenPropertyStore(STGM_READ)
                .and_then(|ps| ps.GetValue(&PKEY_DEVICE_FRIENDLY_NAME))
                .map(|v| v.to_string())
                .unwrap_or_default();
            let default = def.as_deref() == Some(id.as_str());
            out.push(AudioDevice { id, name: if name.is_empty() { "Speakers".into() } else { name }, default });
        }
    }
    out
}

#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, fmt: *mut *mut core::ffi::c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, fmt: *mut *mut core::ffi::c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, a: *mut core::ffi::c_void, b: *mut core::ffi::c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, a: *mut i64, b: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, a: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut core::ffi::c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *mut core::ffi::c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, v: *mut core::ffi::c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, v: *mut core::ffi::c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}

const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Make `id` the default output for apps and media. Returns success.
pub fn set_default(id: &str) -> bool {
    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    let ok = unsafe {
        let Ok(pc) = CoCreateInstance::<_, IUnknown>(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL) else { return false };
        let Ok(pc) = pc.cast::<IPolicyConfig>() else { return false };
        let a = pc.SetDefaultEndpoint(PCWSTR(wide.as_ptr()), eConsole);
        let b = pc.SetDefaultEndpoint(PCWSTR(wide.as_ptr()), eMultimedia);
        a.is_ok() && b.is_ok()
    };
    CACHE.with(|c| *c.borrow_mut() = None);
    if ok {
        DEVICE_GEN.fetch_add(1, Ordering::AcqRel);
    }
    ok
}

// ---------------------------------------------------------------- change notifications

/// True once the notification watcher is registered: volume, mute and default
/// device changes then arrive as `StatusChanged` without polling.
pub fn is_watching() -> bool {
    WATCHING.load(Ordering::Acquire)
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback;

#[allow(non_snake_case)]
impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        let ours = !pnotify.is_null() && unsafe { (*pnotify).guidEventContext } == KAA_AUDIO_CONTEXT;
        crate::app::post_status();
        if !ours {
            crate::app::post_osd_volume();
        }
        Ok(())
    }
}

/// Wakes the watcher thread to rebind the volume callback. Registration calls
/// are not allowed inside `IMMNotificationClient` callbacks, so they only signal.
#[implement(IMMNotificationClient)]
struct DeviceClient {
    tx: Mutex<Sender<()>>,
}

impl DeviceClient {
    fn kick(&self) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(());
        }
    }
}

#[allow(non_snake_case)]
impl IMMNotificationClient_Impl for DeviceClient_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        self.kick();
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.kick();
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.kick();
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _id: &PCWSTR) -> windows::core::Result<()> {
        if flow == eRender && (role == eConsole || role == eMultimedia) {
            DEVICE_GEN.fetch_add(1, Ordering::AcqRel);
            self.kick();
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Start the audio change watcher (idempotent). Objects live for the process.
pub fn watch() {
    if WATCH_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("kaa-audio".into())
        .stack_size(128 * 1024)
        .spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let Ok(e) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
                WATCH_STARTED.store(false, Ordering::Release);
                return;
            };
            let (tx, rx) = channel::<()>();
            let client: IMMNotificationClient = DeviceClient { tx: Mutex::new(tx) }.into();
            if e.RegisterEndpointNotificationCallback(&client).is_err() {
                WATCH_STARTED.store(false, Ordering::Release);
                return;
            }
            let cb: IAudioEndpointVolumeCallback = VolumeCallback.into();
            let mut bound: Option<(String, IAudioEndpointVolume)> = None;

            let rebind = |bound: &mut Option<(String, IAudioEndpointVolume)>| {
                let dev = e.GetDefaultAudioEndpoint(eRender, eConsole).ok();
                let id = dev.as_ref().and_then(device_id);
                if bound.is_some() && bound.as_ref().map(|b| Some(&b.0)) == Some(id.as_ref()) {
                    return false;
                }
                if let Some((_, old)) = bound.take() {
                    let _ = old.UnregisterControlChangeNotify(&cb);
                }
                if let (Some(d), Some(id)) = (dev, id) {
                    if let Ok(v) = d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        if v.RegisterControlChangeNotify(&cb).is_ok() {
                            *bound = Some((id, v));
                        }
                    }
                }
                true
            };

            rebind(&mut bound);
            DEVICE_GEN.fetch_add(1, Ordering::AcqRel);
            WATCHING.store(true, Ordering::Release);

            while rx.recv().is_ok() {
                // Default changes arrive once per role; settle and coalesce them.
                std::thread::sleep(std::time::Duration::from_millis(120));
                while rx.try_recv().is_ok() {}
                if rebind(&mut bound) {
                    DEVICE_GEN.fetch_add(1, Ordering::AcqRel);
                    crate::app::post_status();
                }
            }
            // Unreachable in practice: the client keeps the sender alive.
            WATCHING.store(false, Ordering::Release);
            let _ = e.UnregisterEndpointNotificationCallback(&client);
        });
    if spawned.is_err() {
        WATCH_STARTED.store(false, Ordering::Release);
    }
}
