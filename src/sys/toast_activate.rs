//! Notification click-through, the way Windows' own Notification Centre does it.
//!
//! A toast carries a `launch` string that only its app understands (WhatsApp puts the
//! chat in it). Windows hands that string back to the app's registered *toast
//! activator*: a COM class named in the package manifest (`ToastActivatorCLSID`) or,
//! for ordinary desktop apps, in `HKCU\Software\Classes\AppUserModelId\<AUMID>`
//! (`CustomActivator`). Packaged apps without one (classic UWP) get the string as
//! launch arguments instead. Either way the app opens the exact chat/page.
//!
//! Everything here blocks (COM servers may need starting), so call it off the UI thread.

use std::collections::HashMap;
use std::sync::Mutex;

use windows::core::{interface, IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
use windows::Win32::System::Com::{
    CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::{ApplicationActivationManager, IApplicationActivationManager, AO_NONE};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

#[repr(C)]
#[allow(non_snake_case)]
struct NotificationUserInputData {
    Key: PCWSTR,
    Value: PCWSTR,
}

/// `INotificationActivationCallback` (notificationactivationcallback.h).
#[interface("53E31837-6600-4A81-9395-75CFFE746F94")]
unsafe trait INotificationActivationCallback: IUnknown {
    fn Activate(
        &self,
        app_user_model_id: PCWSTR,
        invoked_args: PCWSTR,
        data: *const NotificationUserInputData,
        count: u32,
    ) -> HRESULT;
}

/// AUMID -> activator CLSID (None = app has none). Manifests don't change while we run
/// often enough to matter; an app update just costs one stale miss until restart.
static CLSIDS: Mutex<Option<HashMap<String, Option<GUID>>>> = Mutex::new(None);

/// Open what the toast points at inside its app. `launch` is the toast's `launch`
/// attribute (may be empty). Returns false if the app can't be activated this way,
/// so the caller can fall back to just focusing the app.
pub fn activate(aumid: &str, launch: &str) -> bool {
    let aumid = aumid.trim();
    if aumid.is_empty() {
        return false;
    }
    unsafe {
        let inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let ok = activate_inner(aumid, launch);
        if inited {
            CoUninitialize();
        }
        ok
    }
}

unsafe fn activate_inner(aumid: &str, launch: &str) -> bool {
    if let Some(clsid) = activator_clsid(aumid) {
        if let Ok(cb) = CoCreateInstance::<_, INotificationActivationCallback>(&clsid, None, CLSCTX_LOCAL_SERVER) {
            // Let the app's process bring its window to the front.
            if let Ok(unk) = cb.cast::<IUnknown>() {
                let _ = CoAllowSetForegroundWindow(&unk, None);
            }
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let id = HSTRING::from(aumid);
            let args = HSTRING::from(launch);
            if cb.Activate(PCWSTR(id.as_ptr()), PCWSTR(args.as_ptr()), std::ptr::null(), 0).is_ok() {
                return true;
            }
        }
    }
    // Classic UWP: no activator, but the app reads the same string as launch arguments.
    if aumid.contains('!') && !launch.is_empty() {
        if let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(
            &ApplicationActivationManager,
            None,
            CLSCTX_LOCAL_SERVER,
        ) {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            if mgr.ActivateApplication(&HSTRING::from(aumid), &HSTRING::from(launch), AO_NONE).is_ok() {
                return true;
            }
        }
    }
    false
}

fn activator_clsid(aumid: &str) -> Option<GUID> {
    let key = aumid.to_ascii_lowercase();
    if let Some(hit) = CLSIDS.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.get(&key).copied())) {
        return hit;
    }
    let found = if aumid.contains('!') { packaged_clsid(aumid) } else { None }.or_else(|| registry_clsid(aumid));
    if let Ok(mut m) = CLSIDS.lock() {
        m.get_or_insert_with(HashMap::new).insert(key, found);
    }
    found
}

fn parse_guid(s: &str) -> Option<GUID> {
    let t = s.trim().trim_start_matches('{').trim_end_matches('}');
    let ok = t.len() == 36 && t.chars().enumerate().all(|(i, c)| {
        if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() }
    });
    ok.then(|| GUID::from(t))
}

/// Desktop apps: `HKCU\Software\Classes\AppUserModelId\<AUMID>\CustomActivator`.
fn registry_clsid(aumid: &str) -> Option<GUID> {
    let sub = HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{aumid}"));
    let name = HSTRING::from("CustomActivator");
    let mut buf = [0u16; 128];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
        .ok()
        .ok()?;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    parse_guid(&String::from_utf16_lossy(&buf[..n]))
}

/// Packaged apps: `ToastActivatorCLSID` in the installed package's AppxManifest.xml.
fn packaged_clsid(aumid: &str) -> Option<GUID> {
    let (family, app_id) = aumid.split_once('!')?;
    for dir in package_paths(family) {
        let Ok(xml) = std::fs::read_to_string(std::path::Path::new(&dir).join("AppxManifest.xml")) else {
            continue;
        };
        if let Some(g) = manifest_clsid(&xml, app_id) {
            return Some(g);
        }
    }
    None
}

/// The activator for `app_id`: inside its `<Application Id=...>` block if present,
/// otherwise the package's only one.
fn manifest_clsid(xml: &str, app_id: &str) -> Option<GUID> {
    const ATTR: &str = "ToastActivatorCLSID=\"";
    let find_in = |s: &str| -> Option<GUID> {
        let p = s.find(ATTR)? + ATTR.len();
        let end = s[p..].find('"')?;
        parse_guid(&s[p..p + end])
    };
    let needle = format!("Id=\"{app_id}\"");
    if let Some(start) = xml.find("<Application ").and_then(|_| {
        xml.match_indices("<Application ").map(|(i, _)| i).find(|&i| {
            xml[i..].find('>').map(|e| xml[i..i + e].contains(&needle)).unwrap_or(false)
        })
    }) {
        let block_end = xml[start..].find("</Application>").map(|e| start + e).unwrap_or(xml.len());
        if let Some(g) = find_in(&xml[start..block_end]) {
            return Some(g);
        }
    }
    find_in(xml)
}

/// Install folders of every package (main + resource packs) in a family.
fn package_paths(family: &str) -> Vec<String> {
    let fam = HSTRING::from(family);
    let mut count = 0u32;
    let mut buf_len = 0u32;
    unsafe {
        let r = GetPackagesByPackageFamily(PCWSTR(fam.as_ptr()), &mut count, None, &mut buf_len, PWSTR::null());
        if r != ERROR_INSUFFICIENT_BUFFER || count == 0 {
            return Vec::new();
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buf = vec![0u16; buf_len as usize];
        let r = GetPackagesByPackageFamily(
            PCWSTR(fam.as_ptr()),
            &mut count,
            Some(names.as_mut_ptr()),
            &mut buf_len,
            PWSTR(buf.as_mut_ptr()),
        );
        if r.is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for name in names.iter().take(count as usize) {
            let mut len = 0u32;
            let _ = GetPackagePathByFullName(PCWSTR(name.0), &mut len, PWSTR::null());
            if len == 0 {
                continue;
            }
            let mut path = vec![0u16; len as usize];
            if GetPackagePathByFullName(PCWSTR(name.0), &mut len, PWSTR(path.as_mut_ptr())).is_ok() {
                let n = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                out.push(String::from_utf16_lossy(&path[..n]));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_picks_application_block() {
        let xml = r#"<Package><Applications>
            <Application Id="Other"><Extensions><desktop:ToastNotificationActivation ToastActivatorCLSID="11111111-1111-1111-1111-111111111111" /></Extensions></Application>
            <Application Id="App"><Extensions><desktop:ToastNotificationActivation ToastActivatorCLSID="bebd6a5e-1b14-4a57-a195-c772d28b6d15" /></Extensions></Application>
        </Applications></Package>"#;
        assert_eq!(manifest_clsid(xml, "App"), parse_guid("bebd6a5e-1b14-4a57-a195-c772d28b6d15"));
        assert_eq!(manifest_clsid(xml, "Missing"), parse_guid("11111111-1111-1111-1111-111111111111"));
        assert_eq!(parse_guid("{not-a-guid}"), None);
    }

    #[test]
    #[ignore] // machine-specific: run with --ignored on a PC with WhatsApp installed
    fn finds_installed_whatsapp_activator() {
        let g = activator_clsid("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App");
        println!("whatsapp activator: {g:?}");
        assert!(g.is_some());
    }
}
