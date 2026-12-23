//! High quality app icons and display names, loaded on a background thread.
//!
//! Shell icon extraction can take tens of milliseconds per item, so the dock
//! never does it on the UI thread: it `request`s an icon, and the worker posts
//! `notify_msg` to the dock window when results are ready to `drain`.
//! Pixels are premultiplied BGRA, top-down, ready for `gfx::bitmap_from_bgra`.

use std::sync::mpsc::{channel, Receiver, Sender};

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SHGetStockIconInfo,
    SHGSI_ICONLOCATION, SHSTOCKICONID, SHSTOCKICONINFO, SIGDN_NORMALDISPLAY, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, PostMessageW, HICON, ICONINFO};

/// Where an icon comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IconSource {
    /// Any shell parsing name: an .exe, a .lnk, a folder, "shell:..." paths.
    Parse(String),
    /// A packaged or registered app, via `shell:AppsFolder\<AUMID>`;
    /// `fallback` (usually the exe) is used if the AUMID doesn't resolve.
    Aumid { aumid: String, fallback: Option<String> },
    /// A shell stock icon (SIID_*), e.g. the Recycle Bin.
    Stock(i32),
}

pub struct Icon {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA, top-down, `width * 4` stride.
    pub pixels: Vec<u8>,
}

pub struct Loaded {
    pub key: String,
    pub icon: Option<Icon>,
    /// A friendly display name, when `want_name` was set.
    pub name: Option<String>,
}

struct Req {
    key: String,
    src: IconSource,
    px: u32,
    want_name: bool,
}

pub struct Loader {
    tx: Sender<Req>,
    rx: Receiver<Loaded>,
}

impl Loader {
    /// Start the worker. It posts `notify_msg` to `notify` after each result.
    pub fn new(notify: HWND, notify_msg: u32) -> Loader {
        let (tx, req_rx) = channel::<Req>();
        let (res_tx, rx) = channel::<Loaded>();
        let target = notify.0 as isize;
        let spawned = std::thread::Builder::new()
            .name("kaa-icons".into())
            .spawn(move || {
                let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
                while let Ok(r) = req_rx.recv() {
                    let icon = load_icon(&r.src, r.px);
                    let name = if r.want_name { display_name(&r.src) } else { None };
                    if res_tx.send(Loaded { key: r.key, icon, name }).is_err() {
                        break;
                    }
                    unsafe {
                        let _ = PostMessageW(HWND(target as *mut _), notify_msg, WPARAM(0), LPARAM(0));
                    }
                }
                if com_ok {
                    unsafe { CoUninitialize() };
                }
            });
        if let Err(e) = spawned {
            // Without a worker, requests are simply dropped and icons fall back to glyphs.
            crate::log::info(&format!("icon loader thread failed to start: {e}"));
        }
        Loader { tx, rx }
    }

    pub fn request(&self, key: &str, src: IconSource, px: u32, want_name: bool) {
        let _ = self.tx.send(Req { key: key.to_string(), src, px, want_name });
    }

    /// Everything finished since the last call.
    pub fn drain(&self) -> Vec<Loaded> {
        self.rx.try_iter().collect()
    }
}

// ---------------------------------------------------------------- icons

fn load_icon(src: &IconSource, px: u32) -> Option<Icon> {
    match src {
        IconSource::Parse(p) => icon_for_parsing_name(p, px),
        IconSource::Aumid { aumid, fallback } => icon_for_parsing_name(&format!("shell:AppsFolder\\{aumid}"), px)
            .or_else(|| fallback.as_deref().and_then(|f| icon_for_parsing_name(f, px))),
        IconSource::Stock(id) => icon_for_stock(*id, px),
    }
}

fn icon_for_parsing_name(name: &str, px: u32) -> Option<Icon> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(name), None).ok()?;
        let size = SIZE { cx: px as i32, cy: px as i32 };
        let hbm = f
            .GetImage(size, SIIGBF_RESIZETOFIT | SIIGBF_ICONONLY)
            .or_else(|_| f.GetImage(size, SIIGBF_RESIZETOFIT))
            .ok()?;
        let icon = pixels_from_hbitmap(hbm);
        let _ = DeleteObject(hbm);
        icon
    }
}

fn icon_for_stock(id: i32, px: u32) -> Option<Icon> {
    unsafe {
        let mut info = SHSTOCKICONINFO { cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        SHGetStockIconInfo(SHSTOCKICONID(id), SHGSI_ICONLOCATION, &mut info).ok()?;
        let mut large = HICON::default();
        let hr = SHDefExtractIconW(PCWSTR(info.szPath.as_ptr()), info.iIcon, 0, Some(&mut large), None, px & 0xffff);
        if hr.is_err() || large.is_invalid() {
            return None;
        }
        let mut ii = ICONINFO::default();
        let out = if GetIconInfo(large, &mut ii).is_ok() {
            let icon = pixels_from_hbitmap(ii.hbmColor);
            let _ = DeleteObject(ii.hbmColor);
            let _ = DeleteObject(ii.hbmMask);
            icon
        } else {
            None
        };
        let _ = DestroyIcon(large);
        out
    }
}

/// Read a bitmap as top-down 32bpp BGRA and make sure it is premultiplied.
unsafe fn pixels_from_hbitmap(hbm: HBITMAP) -> Option<Icon> {
    if hbm.is_invalid() {
        return None;
    }
    let mut bm = BITMAP::default();
    if GetObjectW(hbm, std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth.max(0) as u32, bm.bmHeight.unsigned_abs());
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let lines = GetDIBits(dc, hbm, 0, h, Some(px.as_mut_ptr() as *mut _), &mut bmi, DIB_RGB_COLORS);
    let _ = DeleteDC(dc);
    if lines == 0 {
        return None;
    }
    let any_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    if !any_alpha {
        // Old-style icon without an alpha channel: fully opaque.
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
    } else if px.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
        // Straight alpha (icon colour bitmaps): premultiply.
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
    // Pre-bake smooth anti-aliased macOS 22% rounded corners once on the worker thread
    // so rendering dock icons needs ZERO per-frame Direct2D clip layers!
    apply_macos_rounded_corners(&mut px, w, h);
    Some(Icon { width: w, height: h, pixels: px })
}

fn apply_macos_rounded_corners(px: &mut [u8], w: u32, h: u32) {
    let wf = w as f32;
    let hf = h as f32;
    let r = wf.min(hf) * 0.22;
    if r < 2.0 {
        return;
    }
    let half_w = wf * 0.5;
    let half_h = hf * 0.5;
    let bx = half_w - r;
    let by = half_h - r;
    for y in 0..h {
        let dy = (y as f32 + 0.5 - half_h).abs() - by;
        if dy <= -1.0 {
            continue;
        }
        let row = (y * w * 4) as usize;
        for x in 0..w {
            let dx = (x as f32 + 0.5 - half_w).abs() - bx;
            if dx <= -1.0 {
                continue;
            }
            let dist = (dx.max(0.0).hypot(dy.max(0.0))) - r;
            if dist <= -0.75 {
                continue;
            }
            let idx = row + (x * 4) as usize;
            if dist >= 0.75 {
                px[idx] = 0;
                px[idx + 1] = 0;
                px[idx + 2] = 0;
                px[idx + 3] = 0;
            } else {
                let cov = (0.5 - dist / 1.5).clamp(0.0, 1.0);
                for c in &mut px[idx..idx + 4] {
                    *c = (*c as f32 * cov).round() as u8;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- names

fn display_name(src: &IconSource) -> Option<String> {
    match src {
        IconSource::Aumid { aumid, fallback } => shell_display_name(&format!("shell:AppsFolder\\{aumid}"))
            .or_else(|| fallback.as_deref().and_then(exe_or_file_name)),
        IconSource::Parse(p) => exe_or_file_name(p),
        IconSource::Stock(_) => None,
    }
}

fn exe_or_file_name(path: &str) -> Option<String> {
    if path.to_ascii_lowercase().ends_with(".exe") {
        file_description(path).or_else(|| file_stem(path))
    } else {
        shell_display_name(path).or_else(|| file_stem(path))
    }
}

pub fn file_stem(path: &str) -> Option<String> {
    std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned())
}

fn shell_display_name(parse: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(parse), None).ok()?;
        let p: PWSTR = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty())
    }
}

/// The FileDescription from an exe's version resource ("Microsoft Edge").
pub fn file_description(path: &str) -> Option<String> {
    unsafe {
        let wpath = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&wpath, None);
        if size == 0 {
            return None;
        }
        // u32 storage keeps the block 4-byte aligned for the u16 reads below.
        let mut buf = vec![0u32; (size as usize + 3) / 4];
        let base = buf.as_ptr() as usize;
        let end = base + size as usize;
        GetFileVersionInfoW(&wpath, 0, size, buf.as_mut_ptr() as *mut _).ok()?;
        // A pointer from VerQueryValueW is only trusted if it lies inside `buf`.
        let in_bounds = |p: *mut core::ffi::c_void, bytes: usize| -> bool {
            let a = p as usize;
            !p.is_null() && a >= base && a % 2 == 0 && a.checked_add(bytes).map(|e| e <= end).unwrap_or(false)
        };
        let mut langs: Vec<String> = Vec::new();
        let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(buf.as_ptr() as *const _, &HSTRING::from("\\VarFileInfo\\Translation"), &mut p, &mut len)
            .as_bool()
            && len >= 4
            && in_bounds(p, len as usize)
        {
            let pairs = std::slice::from_raw_parts(p as *const u16, (len / 2) as usize);
            for c in pairs.chunks_exact(2) {
                langs.push(format!("{:04x}{:04x}", c[0], c[1]));
            }
        }
        langs.push("040904b0".into());
        langs.push("040904e4".into());
        for l in langs {
            let q = HSTRING::from(format!("\\StringFileInfo\\{l}\\FileDescription"));
            let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut len = 0u32;
            if VerQueryValueW(buf.as_ptr() as *const _, &q, &mut p, &mut len).as_bool()
                && len > 1
                && in_bounds(p, len as usize * 2)
            {
                let s = std::slice::from_raw_parts(p as *const u16, len as usize);
                let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                let s = String::from_utf16_lossy(&s[..end]).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
        None
    }
}

