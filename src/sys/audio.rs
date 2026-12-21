//! Output volume (Core Audio) and the output device picker.
//!
//! Calls are in-process COM and take microseconds, so they run on the UI
//! thread. The default endpoint's `IAudioEndpointVolume` is cached and
//! re-resolved when the default device changes (`refresh`).
//!
//! Switching the default device uses the undocumented `IPolicyConfig`
//! (what the Sound control panel and every "audio switcher" use).

use std::cell::RefCell;

use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows_core::{interface, IUnknown, IUnknown_Vtbl, Interface};

#[derive(Clone, Debug, PartialEq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub default: bool,
}

struct Cache {
    id: String,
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
        if c.is_none() {
            let e = enumerator()?;
            let d = unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole).ok()? };
            let vol: IAudioEndpointVolume = unsafe { d.Activate(CLSCTX_ALL, None).ok()? };
            *c = Some(Cache { id: device_id(&d).unwrap_or_default(), vol });
        }
        f(&c.as_ref()?.vol)
    })
}

/// Drop the cached endpoint if the default device changed. Cheap; call when
/// a panel opens.
pub fn refresh() {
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
    with_vol(|v| unsafe { v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null()).ok() });
}

pub fn muted() -> bool {
    with_vol(|v| unsafe { v.GetMute().ok().map(|b| b.as_bool()) }).unwrap_or(false)
}

pub fn set_muted(m: bool) {
    with_vol(|v| unsafe { v.SetMute(m, std::ptr::null()).ok() });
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
    ok
}
