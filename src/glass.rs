//! True GPU Liquid Glass backdrop using `Windows.UI.Composition`
//! (`HostBackdropBrush` -> `Saturation` -> `GaussianBlur`, clipped to an
//! anti-aliased `CompositionRoundedRectangleGeometry` of arbitrary radius).
//!
//! This bypasses Windows 11's 8 px `DWMWCP_ROUND` acrylic limitation so the
//! dock, Control Centre, and menus get authentic macOS Tahoe 26 super-rounded
//! refractive glass capsules (12-22 DIP corners) at 0% idle CPU.
//!
//! Falls back automatically to Win32 DWM acrylic if WinRT Composition fails.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{implement, s, w, GUID, HSTRING, Interface, PCWSTR, Result};
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl};
use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBrush, CompositionEffectBrush, CompositionEffectSourceParameter, CompositionGeometricClip,
    CompositionRoundedRectangleGeometry, Compositor, ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::{CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::Color;

/// Preset Liquid Glass optical parameters.
#[derive(Clone, Copy, Debug)]
pub struct GlassStyle {
    /// Gaussian blur standard deviation in px (higher = frostier).
    pub blur: f32,
    /// Colour vibrancy boost (1.0 = neutral, 1.85 = Apple Liquid Glass vibrancy).
    pub saturation: f32,
    /// Fallback acrylic tint when WinRT Composition is unavailable.
    pub fallback_tint: Color,
}

impl GlassStyle {
    pub const BAR: GlassStyle = GlassStyle {
        blur: 13.0,
        saturation: 1.92,
        fallback_tint: Color::hexa(0x161B26, 0.20),
    };
    pub const DOCK: GlassStyle = GlassStyle {
        blur: 15.0,
        saturation: 1.98,
        fallback_tint: Color::hexa(0x1E2534, 0.20),
    };
    pub const PANEL: GlassStyle = GlassStyle {
        blur: 16.5,
        saturation: 1.98,
        fallback_tint: Color::hexa(0x181E2B, 0.26),
    };
    pub const MENU: GlassStyle = GlassStyle {
        blur: 15.0,
        saturation: 1.95,
        fallback_tint: Color::hexa(0x181E2B, 0.26),
    };
}

// ---------------------------------------------------------------- Custom D2D1 Composition effects

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct SaturationEffect {
    saturation: f32,
    source: IGraphicsEffectSource,
}

#[allow(non_snake_case)]
impl IGraphicsEffect_Impl for SaturationEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(HSTRING::from("Saturation"))
    }
    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectSource_Impl for SaturationEffect_Impl {}

#[allow(non_snake_case)]
impl IGraphicsEffectD2D1Interop_Impl for SaturationEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1Saturation)
    }
    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        Err(windows::core::Error::from(E_INVALIDARG))
    }
    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(1)
    }
    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        if index == 0 {
            PropertyValue::CreateSingle(self.saturation)?.cast()
        } else {
            Err(windows::core::Error::from(E_INVALIDARG))
        }
    }
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(windows::core::Error::from(E_INVALIDARG))
        }
    }
    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct GaussianBlurEffect {
    blur_amount: f32,
    source: IGraphicsEffectSource,
}

#[allow(non_snake_case)]
impl IGraphicsEffect_Impl for GaussianBlurEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(HSTRING::from("Blur"))
    }
    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectSource_Impl for GaussianBlurEffect_Impl {}

#[allow(non_snake_case)]
impl IGraphicsEffectD2D1Interop_Impl for GaussianBlurEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }
    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        Err(windows::core::Error::from(E_INVALIDARG))
    }
    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(3)
    }
    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        match index {
            // D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION
            0 => PropertyValue::CreateSingle(self.blur_amount)?.cast(),
            // D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION = BALANCED (1)
            1 => PropertyValue::CreateUInt32(1)?.cast(),
            // D2D1_GAUSSIANBLUR_PROP_BORDER_MODE = HARD (1) for crisp glass edges
            2 => PropertyValue::CreateUInt32(1)?.cast(),
            _ => Err(windows::core::Error::from(E_INVALIDARG)),
        }
    }
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(windows::core::Error::from(E_INVALIDARG))
        }
    }
    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

// ---------------------------------------------------------------- Thread-local Compositor state

struct CompEngine {
    _dq: DispatcherQueueController,
    compositor: Compositor,
    /// Shared GPU backdrop effect brush keyed by `(blur_bits, sat_bits)` so all
    /// popups reuse 1 single Direct2D shader graph instead of compiling ~18 copies!
    brushes: HashMap<(u32, u32), CompositionEffectBrush>,
}

struct CompBackdrop {
    _target: DesktopWindowTarget,
    _root: ContainerVisual,
    visual: SpriteVisual,
    brush: CompositionBrush,
    is_desktop_cards: bool,
    clip_geo: Option<CompositionRoundedRectangleGeometry>,
    _clip: Option<CompositionGeometricClip>,
    /// Desktop cards only: one sprite per card, updated in place on layout changes.
    cards: Vec<CardVisual>,
}

struct CardVisual {
    visual: SpriteVisual,
    geo: Option<CompositionRoundedRectangleGeometry>,
    _clip: Option<CompositionGeometricClip>,
}

/// Create one rounded glass card sprite and add it to `children`.
fn make_card(
    comp: &Compositor,
    brush: &CompositionBrush,
    children: &windows::UI::Composition::VisualCollection,
    card: (f32, f32, f32, f32, f32),
) -> Result<CardVisual> {
    let vis = comp.CreateSpriteVisual()?;
    let mut cv = CardVisual { visual: vis, geo: None, _clip: None };
    set_card(comp, &mut cv, card)?;
    cv.visual.SetBrush(brush)?;
    children.InsertAtTop(&cv.visual)?;
    Ok(cv)
}

/// Move / resize / re-round an existing card sprite.
fn set_card(comp: &Compositor, cv: &mut CardVisual, (cx, cy, cw, ch, rad): (f32, f32, f32, f32, f32)) -> Result<()> {
    let sz = Vector2 { X: cw.max(1.0), Y: ch.max(1.0) };
    cv.visual.SetOffset(Vector3 { X: cx, Y: cy, Z: 0.0 })?;
    cv.visual.SetSize(sz)?;
    if rad > 0.5 {
        match &cv.geo {
            Some(geo) => {
                geo.SetSize(sz)?;
                geo.SetCornerRadius(Vector2 { X: rad, Y: rad })?;
            }
            None => {
                let geo = comp.CreateRoundedRectangleGeometry()?;
                geo.SetSize(sz)?;
                geo.SetCornerRadius(Vector2 { X: rad, Y: rad })?;
                let gc = comp.CreateGeometricClipWithGeometry(&geo)?;
                cv.visual.SetClip(&gc)?;
                cv.geo = Some(geo);
                cv._clip = Some(gc);
            }
        }
    } else if cv.geo.is_some() {
        cv.visual.SetClip(None)?;
        cv.geo = None;
        cv._clip = None;
    }
    Ok(())
}

thread_local! {
    static ENGINE: RefCell<Option<Option<CompEngine>>> = const { RefCell::new(None) };
    static BACKDROPS: RefCell<HashMap<isize, CompBackdrop>> = RefCell::new(HashMap::new());
}

fn compositor() -> Option<Compositor> {
    ENGINE.with(|cell| {
        let mut opt = cell.borrow_mut();
        if opt.is_none() {
            let init = (|| -> Result<CompEngine> {
                let dq = unsafe {
                    CreateDispatcherQueueController(DispatcherQueueOptions {
                        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                        threadType: DQTYPE_THREAD_CURRENT,
                        apartmentType: DQTAT_COM_NONE,
                    })?
                };
                let compositor = Compositor::new()?;
                Ok(CompEngine { _dq: dq, compositor, brushes: HashMap::new() })
            })()
            .ok();
            *opt = Some(init);
        }
        opt.as_ref().and_then(|e| e.as_ref()).map(|e| e.compositor.clone())
    })
}

fn shared_effect_brush(style: GlassStyle) -> Result<(Compositor, CompositionBrush)> {
    let blur = style.blur.clamp(0.0, 100.0);
    let sat = style.saturation.clamp(0.0, 2.0);
    let key = (blur.to_bits(), sat.to_bits());
    let _ = compositor();
    ENGINE.with(|cell| {
        let mut opt = cell.borrow_mut();
        let Some(Some(eng)) = opt.as_mut() else {
            return Err(windows::core::Error::from(E_FAIL));
        };
        if let Some(existing) = eng.brushes.get(&key) {
            return Ok((eng.compositor.clone(), existing.cast()?));
        }
        let comp = &eng.compositor;
        let source_param: IGraphicsEffectSource =
            CompositionEffectSourceParameter::Create(&HSTRING::from("backdrop"))?.cast()?;
        let sat_effect: IGraphicsEffectSource = SaturationEffect { saturation: sat, source: source_param }.into();
        let blur_effect: IGraphicsEffect = GaussianBlurEffect { blur_amount: blur, source: sat_effect }.into();
        let factory = comp.CreateEffectFactory(&blur_effect)?;
        let effect_brush = factory.CreateBrush()?;
        let host_backdrop = comp.CreateHostBackdropBrush()?;
        effect_brush.SetSourceParameter(&HSTRING::from("backdrop"), &host_backdrop)?;
        let brush: CompositionBrush = effect_brush.cast()?;
        eng.brushes.insert(key, effect_brush);
        Ok((comp.clone(), brush))
    })
}

fn attach_liquid_backdrop(hwnd: HWND, style: GlassStyle, radius: f32, w: i32, h: i32) -> Result<()> {
    let (comp, brush) = shared_effect_brush(style)?;
    let interop: ICompositorDesktopInterop = comp.cast()?;
    let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };

    let root = comp.CreateContainerVisual()?;
    let sz = Vector2 { X: w.max(1) as f32, Y: h.max(1) as f32 };
    root.SetSize(sz)?;

    let visual = comp.CreateSpriteVisual()?;
    visual.SetSize(sz)?;
    // Brush stays detached while hidden so DWM allocates 0 KB of blur surface for hidden popups!
    // Attached automatically in `Glass::show()` and detached again in `Glass::hide()`.

    let (clip_geo, clip) = if radius > 0.5 {
        let geo = comp.CreateRoundedRectangleGeometry()?;
        geo.SetSize(sz)?;
        geo.SetCornerRadius(Vector2 { X: radius, Y: radius })?;
        let gc = comp.CreateGeometricClipWithGeometry(&geo)?;
        visual.SetClip(&gc)?;
        (Some(geo), Some(gc))
    } else {
        (None, None)
    };

    root.Children()?.InsertAtTop(&visual)?;
    target.SetRoot(&root)?;

    BACKDROPS.with(|map| {
        map.borrow_mut().insert(
            hwnd.0 as isize,
            CompBackdrop {
                _target: target,
                _root: root,
                visual,
                brush,
                is_desktop_cards: false,
                clip_geo,
                _clip: clip,
                cards: Vec::new(),
            },
        );
    });
    Ok(())
}

fn attach_desktop_cards_backdrop(
    hwnd: HWND,
    style: GlassStyle,
    w: i32,
    h: i32,
    cards_px: &[(f32, f32, f32, f32, f32)],
) -> Result<()> {
    let (comp, effect_brush) = shared_effect_brush(style)?;
    let interop: ICompositorDesktopInterop = comp.cast()?;
    let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };

    let root = comp.CreateContainerVisual()?;
    root.SetSize(Vector2 { X: w.max(1) as f32, Y: h.max(1) as f32 })?;

    let children = root.Children()?;
    let mut cards = Vec::with_capacity(cards_px.len());
    for &card in cards_px {
        cards.push(make_card(&comp, &effect_brush, &children, card)?);
    }

    target.SetRoot(&root)?;
    // `visual` is unused for desktop cards (they animate via `cards` / the root).
    let visual = comp.CreateSpriteVisual()?;
    BACKDROPS.with(|map| {
        map.borrow_mut().insert(
            hwnd.0 as isize,
            CompBackdrop {
                _target: target,
                _root: root,
                visual,
                brush: effect_brush,
                is_desktop_cards: true,
                clip_geo: None,
                _clip: None,
                cards,
            },
        );
    });
    Ok(())
}

// ---------------------------------------------------------------- Legacy DWM fallback

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    gradient: u32,
    animation: u32,
}

#[repr(C)]
struct CompositionData {
    attrib: u32,
    data: *mut core::ffi::c_void,
    size: usize,
}

type SetWca = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
const WCA_ACCENT_POLICY: u32 = 19;

fn apply_dwm_fallback(hwnd: HWND, tint: Color, radius: i32) {
    unsafe {
        // user32 is always loaded; GetModuleHandleW takes no reference to leak.
        if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
            if let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) {
                let f: SetWca = std::mem::transmute(f);
                let mut policy = AccentPolicy {
                    state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
                    flags: 2,
                    gradient: tint.abgr(),
                    animation: 0,
                };
                let mut data = CompositionData {
                    attrib: WCA_ACCENT_POLICY,
                    data: &mut policy as *mut _ as *mut _,
                    size: std::mem::size_of::<AccentPolicy>(),
                };
                let _ = f(hwnd, &mut data);
            }
        }
        let pref = if radius > 0 { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        );
        let border = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const _,
            std::mem::size_of_val(&border) as u32,
        );
    }
}

// ---------------------------------------------------------------- Public Glass handle

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glass {
    pub hwnd: HWND,
}

const CLASS: PCWSTR = w!("kaa_glass");

impl Glass {
    /// Convenience wrapper using default panel Liquid Glass style.
    pub fn create(tint: Color, radius: i32, x: i32, y: i32, w: i32, h: i32) -> Result<Glass> {
        let style = GlassStyle { fallback_tint: tint, ..GlassStyle::PANEL };
        Self::create_liquid(style, radius as f32, x, y, w, h)
    }

    /// Create a true GPU-composited Liquid Glass backdrop window clipped to
    /// `radius` physical pixels (0.0 = square edges). Topmost (for menus/popups).
    pub fn create_liquid(style: GlassStyle, radius_px: f32, x: i32, y: i32, w: i32, h: i32) -> Result<Glass> {
        Self::create_liquid_ex(style, radius_px, x, y, w, h, true)
    }

    /// Create a normal Z-order (non-topmost) GPU Liquid Glass backdrop window
    /// for persistent app windows like macOS System Settings and Finder.
    pub fn create_liquid_window(style: GlassStyle, radius_px: f32, x: i32, y: i32, w: i32, h: i32) -> Result<Glass> {
        Self::create_liquid_ex(style, radius_px, x, y, w, h, false)
    }

    fn create_liquid_ex(
        style: GlassStyle,
        radius_px: f32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        topmost: bool,
    ) -> Result<Glass> {
        unsafe {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(glass_proc),
                    hInstance: GetModuleHandleW(None).unwrap().into(),
                    lpszClassName: CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            });
            let mut ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            if topmost {
                ex |= WS_EX_TOPMOST;
            }
            let hwnd = CreateWindowExW(
                ex,
                CLASS,
                w!("kaa glass"),
                WS_POPUP,
                x,
                y,
                w.max(1),
                h.max(1),
                None,
                None,
                GetModuleHandleW(None)?,
                None,
            )?;
            // Opt in to DWM HostBackdropBrush sampling (DWMWA_USE_HOSTBACKDROPBRUSH = 17)
            // so Windows actually feeds live pixels behind this window into our blur graph!
            let use_host_backdrop = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                &use_host_backdrop as *const _ as *const _,
                std::mem::size_of_val(&use_host_backdrop) as u32,
            );
            if attach_liquid_backdrop(hwnd, style, radius_px, w, h).is_err() {
                // Remove NOREDIRECTIONBITMAP fallback path if WinRT composition isn't supported.
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & !WS_EX_NOREDIRECTIONBITMAP.0;
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
                apply_dwm_fallback(hwnd, style.fallback_tint, radius_px.round() as i32);
            }
            Ok(Glass { hwnd })
        }
    }

    /// Create a desktop-layer (non-topmost, HWND_BOTTOM) GPU Liquid Glass window
    /// hosting multiple rounded glass card regions sharing ONE single Composition
    /// HostBackdrop blur effect brush (0% idle CPU, minimal GPU RAM!).
    pub fn create_desktop_cards(
        style: GlassStyle,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        cards_px: &[(f32, f32, f32, f32, f32)], // (local_x, local_y, w, h, radius)
    ) -> Result<Glass> {
        unsafe {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(glass_proc),
                    hInstance: GetModuleHandleW(None).unwrap().into(),
                    lpszClassName: CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            });
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS,
                w!("kaa desktop glass"),
                WS_POPUP,
                x,
                y,
                w.max(1),
                h.max(1),
                None,
                None,
                GetModuleHandleW(None)?,
                None,
            )?;
            let use_host_backdrop = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                &use_host_backdrop as *const _ as *const _,
                std::mem::size_of_val(&use_host_backdrop) as u32,
            );
            let _ = SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = attach_desktop_cards_backdrop(hwnd, style, w, h, cards_px);
            Ok(Glass { hwnd })
        }
    }

    /// Update desktop card glass visuals after display/DPI/layout changes.
    /// The DesktopWindowTarget and existing sprites are kept and updated in
    /// place, so the blur never flashes or re-samples from scratch.
    pub fn update_desktop_cards(
        &self,
        style: GlassStyle,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        cards_px: &[(f32, f32, f32, f32, f32)],
    ) {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let mut r = RECT::default();
            let same = GetWindowRect(self.hwnd, &mut r).is_ok()
                && r.left == x
                && r.top == y
                && r.right - r.left == w
                && r.bottom - r.top == h;
            if !same {
                let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW);
            }
        }
        let updated = BACKDROPS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(b) = map.get_mut(&(self.hwnd.0 as isize)) else { return false };
            if !b.is_desktop_cards {
                return false;
            }
            let Some(comp) = compositor() else { return false };
            let r = (|| -> Result<()> {
                b._root.SetSize(Vector2 { X: w as f32, Y: h as f32 })?;
                let children = b._root.Children()?;
                // Drop surplus cards.
                while b.cards.len() > cards_px.len() {
                    if let Some(cv) = b.cards.pop() {
                        let _ = children.Remove(&cv.visual);
                    }
                }
                for (i, &card) in cards_px.iter().enumerate() {
                    if let Some(cv) = b.cards.get_mut(i) {
                        set_card(&comp, cv, card)?;
                    } else {
                        b.cards.push(make_card(&comp, &b.brush, &children, card)?);
                    }
                }
                Ok(())
            })();
            r.is_ok()
        });
        if !updated {
            // First attach, or the in-place update failed: rebuild from scratch.
            BACKDROPS.with(|map| {
                map.borrow_mut().remove(&(self.hwnd.0 as isize));
            });
            let _ = attach_desktop_cards_backdrop(self.hwnd, style, w, h, cards_px);
        }
    }

    /// True if `hwnd` is a desktop-layer (HWND_BOTTOM pinned) card glass.
    pub fn is_desktop_glass(hwnd: HWND) -> bool {
        BACKDROPS.with(|map| map.borrow().get(&(hwnd.0 as isize)).map(|b| b.is_desktop_cards).unwrap_or(false))
    }

    pub fn set_bounds_px(&self, x: i32, y: i32, w: i32, h: i32) {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        BACKDROPS.with(|map| {
            if let Some(b) = map.borrow().get(&(self.hwnd.0 as isize)) {
                let sz = Vector2 { X: w as f32, Y: h as f32 };
                let _ = b._root.SetSize(sz);
                let _ = b.visual.SetSize(sz);
                if let Some(geo) = &b.clip_geo {
                    let _ = geo.SetSize(sz);
                }
            }
        });
    }

    /// Move and resize the inner GPU Composition rounded visual inside a fixed-size
    /// Glass HWND — ZERO Win32 `SetWindowPos` calls, silky 60 fps dock animations.
    pub fn set_visual_rect_px(&self, local_x: f32, local_y: f32, w: f32, h: f32) {
        let sz = Vector2 { X: w.max(1.0), Y: h.max(1.0) };
        BACKDROPS.with(|map| {
            if let Some(b) = map.borrow().get(&(self.hwnd.0 as isize)) {
                let _ = b.visual.SetOffset(Vector3 { X: local_x, Y: local_y, Z: 0.0 });
                let _ = b.visual.SetSize(sz);
                if let Some(geo) = &b.clip_geo {
                    let _ = geo.SetSize(sz);
                }
            }
        });
    }

    /// Move, resize, AND morph the corner radius of the inner GPU Composition visual
    /// at 60 fps (used by the Dynamic Island Live Activity pill!).
    pub fn set_visual_rect_radius_px(&self, local_x: f32, local_y: f32, w: f32, h: f32, radius_px: f32) {
        let sz = Vector2 { X: w.max(1.0), Y: h.max(1.0) };
        let r = radius_px.max(0.0);
        BACKDROPS.with(|map| {
            if let Some(b) = map.borrow().get(&(self.hwnd.0 as isize)) {
                let _ = b.visual.SetOffset(Vector3 { X: local_x, Y: local_y, Z: 0.0 });
                let _ = b.visual.SetSize(sz);
                if let Some(geo) = &b.clip_geo {
                    let _ = geo.SetSize(sz);
                    let _ = geo.SetCornerRadius(Vector2 { X: r, Y: r });
                }
            }
        });
    }

    pub fn set_opacity(&self, opacity: f32) {
        let a = opacity.clamp(0.0, 1.0);
        BACKDROPS.with(|map| {
            if let Some(b) = map.borrow().get(&(self.hwnd.0 as isize)) {
                if b.is_desktop_cards {
                    let _ = b._root.SetOpacity(a);
                } else {
                    let _ = b.visual.SetOpacity(a);
                }
            }
        });
    }

    pub fn show(&self) {
        BACKDROPS.with(|map| {
            if let Some(b) = map.borrow().get(&(self.hwnd.0 as isize)) {
                if !b.is_desktop_cards {
                    let _ = b.visual.SetBrush(&b.brush);
                }
            }
        });
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// Bring a non-topmost glass window (and its owned surface) to the top of normal windows.
    /// Put this backdrop and its content surface back at the top of the "always on top"
    /// band. A flag set once at creation can end up under other topmost windows
    /// (browsers in full screen, overlays), so floating HUDs call this when they show.
    pub fn raise_topmost(&self, content: HWND) {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            if !content.is_invalid() {
                let _ = SetWindowPos(content, HWND_TOPMOST, 0, 0, 0, 0, flags);
            }
        }
    }

    pub fn raise(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    pub fn hide(&self) {
        BACKDROPS.with(|map| {
            if let Some(b) = map.borrow().get(&(self.hwnd.0 as isize)) {
                if !b.is_desktop_cards {
                    let _ = b.visual.SetBrush(None);
                }
            }
        });
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

unsafe extern "system" fn glass_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_WINDOWPOSCHANGING && lp.0 != 0 {
        let is_desktop = BACKDROPS.with(|map| {
            map.borrow().get(&(hwnd.0 as isize)).map(|b| b.is_desktop_cards).unwrap_or(false)
        });
        if is_desktop {
            let wpos = &mut *(lp.0 as *mut WINDOWPOS);
            if wpos.flags.0 & SWP_NOZORDER.0 == 0 {
                // Desktop-layer glass always stays pinned at HWND_BOTTOM behind normal windows.
                wpos.hwndInsertAfter = HWND_BOTTOM;
            }
        }
    }
    if msg == WM_NCDESTROY {
        BACKDROPS.with(|map| {
            map.borrow_mut().remove(&(hwnd.0 as isize));
        });
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

    #[test]
    fn verify_all_liquid_glass_styles_use_winrt_composition() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        for (name, style, rad) in [
            ("BAR", GlassStyle::BAR, 0.0),
            ("DOCK", GlassStyle::DOCK, 22.0),
            ("PANEL", GlassStyle::PANEL, 24.0),
            ("MENU", GlassStyle::MENU, 16.0),
        ] {
            let g = Glass::create_liquid(style, rad, 100, 100, 400, 80).unwrap();
            let ok = BACKDROPS.with(|m| m.borrow().contains_key(&(g.hwnd.0 as isize)));
            assert!(ok, "{name} fell back instead of using WinRT Composition!");
        }
    }
}
