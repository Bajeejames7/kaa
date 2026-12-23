//! Shared GPU devices and the `Painter` drawing API with macOS Liquid Glass primitives.
//!
//! Everything draws in DIPs (device independent pixels). A surface's render
//! target is created at the window's DPI, so 1.0 here = 1/96 inch on screen.

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::rc::Rc;

use windows::core::{w, Interface, Result, HSTRING};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

// ---------------------------------------------------------------- basics

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    pub const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    pub const BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

    /// `0xRRGGBB`
    pub const fn hex(rgb: u32) -> Self {
        Self::hexa(rgb, 1.0)
    }
    pub const fn hexa(rgb: u32, a: f32) -> Self {
        Color {
            r: ((rgb >> 16) & 0xff) as f32 / 255.0,
            g: ((rgb >> 8) & 0xff) as f32 / 255.0,
            b: (rgb & 0xff) as f32 / 255.0,
            a,
        }
    }
    pub fn alpha(self, a: f32) -> Self {
        Color { a, ..self }
    }
    pub fn mul_alpha(self, k: f32) -> Self {
        Color { a: (self.a * k).clamp(0.0, 1.0), ..self }
    }
    pub fn lerp(self, o: Color, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Color {
            r: self.r + (o.r - self.r) * t,
            g: self.g + (o.g - self.g) * t,
            b: self.b + (o.b - self.b) * t,
            a: self.a + (o.a - self.a) * t,
        }
    }
    pub(crate) fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.r, g: self.g, b: self.b, a: self.a }
    }
    /// 0xAABBGGRR, used by the DWM accent API.
    pub fn abgr(self) -> u32 {
        let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        (c(self.a) << 24) | (c(self.b) << 16) | (c(self.g) << 8) | c(self.r)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, (self.w - 2.0 * d).max(0.0), (self.h - 2.0 * d).max(0.0))
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub(crate) fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub family: &'static str,
    pub size: f32,
    pub weight: u16,
}

impl Font {
    pub const UI: &'static str = "Segoe UI Variable Text";
    pub const DISPLAY: &'static str = "Segoe UI Variable Display";
    pub const ICONS: &'static str = "Segoe Fluent Icons";

    pub const fn ui(size: f32) -> Font {
        Font { family: Self::UI, size, weight: 400 }
    }
    pub const fn medium(size: f32) -> Font {
        Font { family: Self::UI, size, weight: 500 }
    }
    pub const fn semibold(size: f32) -> Font {
        Font { family: Self::UI, size, weight: 600 }
    }
    pub const fn bold(size: f32) -> Font {
        Font { family: Self::UI, size, weight: 700 }
    }
    pub const fn display_medium(size: f32) -> Font {
        Font { family: Self::DISPLAY, size, weight: 500 }
    }
    pub const fn display_semibold(size: f32) -> Font {
        Font { family: Self::DISPLAY, size, weight: 600 }
    }
    pub const fn icons(size: f32) -> Font {
        Font { family: Self::ICONS, size, weight: 400 }
    }
}

// ---------------------------------------------------------------- devices

pub struct Gfx {
    pub d3d: ID3D11Device,
    pub dxgi: IDXGIDevice,
    pub dxgi_factory: IDXGIFactory2,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dcomp: IDCompositionDevice,
    pub dwrite: IDWriteFactory,
}

thread_local! {
    static GFX: RefCell<Option<Rc<Gfx>>> = const { RefCell::new(None) };
    static FONTS: RefCell<HashMap<(String, u32, u16, Align), IDWriteTextFormat>> = RefCell::new(HashMap::new());
}

fn create_d3d(driver: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut dev = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )?;
    }
    dev.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
}

thread_local! {
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Bumped every time the GPU devices are recreated. Surfaces compare it with
/// the generation they were built on and rebuild their swap chain if stale.
/// Views that cache bitmaps (icons, album art) must drop them when they see
/// `AppEvent::GraphicsReset`, because bitmaps belong to the old device.
pub fn generation() -> u64 {
    GENERATION.with(|g| g.get())
}

/// True if the D3D device was removed or reset (driver update, TDR, sleep).
pub fn device_lost() -> bool {
    GFX.with(|s| match s.borrow().as_ref() {
        Some(g) => unsafe { g.d3d.GetDeviceRemovedReason().is_err() },
        None => false,
    })
}

/// Recreate every shared device after a loss. Returns false if it failed
/// (the caller retries later).
pub fn reset() -> bool {
    if init().is_err() {
        return false;
    }
    GENERATION.with(|g| g.set(g.get() + 1));
    // Text formats belong to the old DirectWrite factory.
    FONTS.with(|m| m.borrow_mut().clear());
    crate::log::info("gfx: GPU devices recreated after device loss");
    true
}

/// Create the shared devices. Call once on the UI thread before any Surface.
pub fn init() -> Result<()> {
    let d3d = create_d3d(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d(D3D_DRIVER_TYPE_WARP))?;
    let dxgi: IDXGIDevice = d3d.cast()?;
    unsafe {
        let dxgi_factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let opts = D2D1_FACTORY_OPTIONS { debugLevel: D2D1_DEBUG_LEVEL_NONE };
        let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&opts))?;
        let d2d_device = d2d_factory.CreateDevice(&dxgi)?;
        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let g = Gfx { d3d, dxgi, dxgi_factory, d2d_factory, d2d_device, dcomp, dwrite };
        GFX.with(|s| *s.borrow_mut() = Some(Rc::new(g)));
    }
    Ok(())
}

pub fn gfx() -> Rc<Gfx> {
    GFX.with(|s| s.borrow().as_ref().expect("gfx::init not called").clone())
}

/// Return `(working_set_mb, private_mb)` for the current `kaa` process.
pub fn process_memory_mb() -> (f32, f32) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut _ as *mut _,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
        .is_ok()
        {
            let mb = 1024.0 * 1024.0;
            return (pmc.WorkingSetSize as f32 / mb, pmc.PrivateUsage as f32 / mb);
        }
    }
    (0.0, 0.0)
}

/// Release temporary D3D/DXGI staging buffers and trim unused startup working-set pages.
pub fn trim_memory() {
    // Only hand DXGI's idle staging memory back to the driver, at most every
    // 10 s. Never evict the working set (SetProcessWorkingSetSize(-1, -1)):
    // that made the next paint page everything back in and visibly stutter.
    thread_local! { static LAST: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) }; }
    let now = std::time::Instant::now();
    if LAST.with(|l| l.get()).is_some_and(|t| now.duration_since(t) < std::time::Duration::from_secs(10)) {
        return;
    }
    LAST.with(|l| l.set(Some(now)));
    GFX.with(|s| {
        if let Some(g) = s.borrow().as_ref() {
            if let Ok(dxgi3) = g.dxgi.cast::<IDXGIDevice3>() {
                unsafe { dxgi3.Trim() };
            }
        }
    });
}

fn text_format(font: &Font, align: Align) -> Result<IDWriteTextFormat> {
    let key = (font.family.to_string(), font.size.to_bits(), font.weight, align);
    if let Some(f) = FONTS.with(|m| m.borrow().get(&key).cloned()) {
        return Ok(f);
    }
    let g = gfx();
    let fmt = unsafe {
        let f = g.dwrite.CreateTextFormat(
            &HSTRING::from(font.family),
            None,
            DWRITE_FONT_WEIGHT(font.weight as i32),
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font.size,
            w!("en-us"),
        )?;
        f.SetTextAlignment(match align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        })?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        f
    };
    FONTS.with(|m| {
        let mut m = m.borrow_mut();
        // Text formats are tiny but keyed by size/weight; keep cache lean.
        if m.len() >= 64 {
            m.clear();
        }
        m.insert(key, fmt.clone());
    });
    Ok(fmt)
}

/// Measure a single line of text in DIPs: (width, height).
pub fn measure(text: &str, font: Font) -> (f32, f32) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let Ok(fmt) = text_format(&font, Align::Left) else { return (0.0, 0.0) };
    unsafe {
        let Ok(layout) = gfx().dwrite.CreateTextLayout(&wide, &fmt, 10_000.0, 10_000.0) else {
            return (0.0, 0.0);
        };
        let mut m = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut m).is_ok() {
            (m.widthIncludingTrailingWhitespace, m.height)
        } else {
            (0.0, 0.0)
        }
    }
}

/// Upload premultiplied BGRA pixels (top-down, `width*4` stride) as a bitmap
/// usable by any surface's Painter.
pub fn bitmap_from_bgra(ctx: &ID2D1DeviceContext, width: u32, height: u32, pixels: &[u8]) -> Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    unsafe {
        ctx.CreateBitmap(
            D2D_SIZE_U { width, height },
            Some(pixels.as_ptr() as *const _),
            width * 4,
            &props,
        )
    }
}

/// Offscreen GPU layer the same pixel size and DPI as the painter's target, to
/// cache static content and redraw only what animates.
pub fn create_layer(p: &Painter) -> Result<ID2D1Bitmap1> {
    let (mut dx, mut dy) = (96.0f32, 96.0f32);
    unsafe { p.ctx.GetDpi(&mut dx, &mut dy) };
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: dx,
        dpiY: dy,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    let w = (p.width * p.scale).round().max(1.0) as u32;
    let h = (p.height * p.scale).round().max(1.0) as u32;
    unsafe { p.ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props) }
}

// ---------------------------------------------------------------- painter

pub struct Painter<'a> {
    pub ctx: &'a ID2D1DeviceContext,
    pub(crate) brush: &'a ID2D1SolidColorBrush,
    /// Surface size in DIPs.
    pub width: f32,
    pub height: f32,
    /// DIP -> physical pixel factor.
    pub scale: f32,
}

impl<'a> Painter<'a> {
    fn brush(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c.d2d()) };
        self.brush
    }

    fn linear_brush(&self, p0: (f32, f32), p1: (f32, f32), stops: &[(f32, Color)]) -> Option<ID2D1LinearGradientBrush> {
        let d2d_stops: Vec<D2D1_GRADIENT_STOP> =
            stops.iter().map(|(pos, c)| D2D1_GRADIENT_STOP { position: *pos, color: c.d2d() }).collect();
        unsafe {
            let coll = ID2D1RenderTarget::CreateGradientStopCollection(
                self.ctx,
                &d2d_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )
            .ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: pt(p0.0, p0.1),
                endPoint: pt(p1.0, p1.1),
            };
            self.ctx.CreateLinearGradientBrush(&props, None, &coll).ok()
        }
    }

    pub fn clear(&mut self, c: Color) {
        unsafe { self.ctx.Clear(Some(&c.d2d())) };
    }

    pub fn fill_rect(&mut self, r: Rect, c: Color) {
        unsafe { self.ctx.FillRectangle(&r.d2d(), self.brush(c)) };
    }

    pub fn fill_rect_vgrad(&mut self, r: Rect, stops: &[(f32, Color)]) {
        if let Some(b) = self.linear_brush((r.x, r.y), (r.x, r.bottom()), stops) {
            unsafe { self.ctx.FillRectangle(&r.d2d(), &b) };
        }
    }

    pub fn fill_rrect(&mut self, r: Rect, radius: f32, c: Color) {
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.FillRoundedRectangle(&rr, self.brush(c)) };
    }

    pub fn fill_rrect_grad(&mut self, r: Rect, radius: f32, p0: (f32, f32), p1: (f32, f32), stops: &[(f32, Color)]) {
        if let Some(b) = self.linear_brush(p0, p1, stops) {
            let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
            unsafe { self.ctx.FillRoundedRectangle(&rr, &b) };
        }
    }

    pub fn stroke_rrect(&mut self, r: Rect, radius: f32, width: f32, c: Color) {
        let rr = D2D1_ROUNDED_RECT { rect: r.inset(width / 2.0).d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.DrawRoundedRectangle(&rr, self.brush(c), width, None) };
    }

    pub fn stroke_rrect_grad(
        &mut self,
        r: Rect,
        radius: f32,
        width: f32,
        p0: (f32, f32),
        p1: (f32, f32),
        stops: &[(f32, Color)],
    ) {
        if let Some(b) = self.linear_brush(p0, p1, stops) {
            let rr = D2D1_ROUNDED_RECT { rect: r.inset(width / 2.0).d2d(), radiusX: radius, radiusY: radius };
            unsafe { self.ctx.DrawRoundedRectangle(&rr, &b, width, None) };
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, c: Color) {
        let e = D2D1_ELLIPSE { point: pt(cx, cy), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.FillEllipse(&e, self.brush(c)) };
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, width: f32, c: Color) {
        let e = D2D1_ELLIPSE { point: pt(cx, cy), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.DrawEllipse(&e, self.brush(c), width, None) };
    }

    /// Circular progress ring arc starting at 12 o'clock clockwise (`frac` in 0.0..=1.0).
    pub fn draw_ring(&mut self, cx: f32, cy: f32, radius: f32, width: f32, frac: f32, track: Color, fill: Color) {
        self.stroke_circle(cx, cy, radius, width, track);
        let f = frac.clamp(0.0, 1.0);
        if f <= 0.005 {
            return;
        }
        if f >= 0.995 {
            self.stroke_circle(cx, cy, radius, width, fill);
            return;
        }
        let Ok(path) = (unsafe { gfx().d2d_factory.CreatePathGeometry() }) else { return };
        let Ok(sink) = (unsafe { path.Open() }) else { return };
        let start_a = -PI * 0.5;
        let end_a = start_a + f * 2.0 * PI;
        let x0 = cx + radius * start_a.cos();
        let y0 = cy + radius * start_a.sin();
        let x1 = cx + radius * end_a.cos();
        let y1 = cy + radius * end_a.sin();
        let large = if f > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL };
        unsafe {
            sink.BeginFigure(pt(x0, y0), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: pt(x1, y1),
                size: D2D_SIZE_F { width: radius, height: radius },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: large,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            self.ctx.DrawGeometry(&path, self.brush(fill), width, None);
        }
    }

    /// Run `f` with `layer` as the drawing target (cleared first), then restore.
    pub fn draw_into(&mut self, layer: &ID2D1Bitmap1, f: impl FnOnce(&mut Painter)) {
        unsafe {
            let old: Option<ID2D1Image> = self.ctx.GetTarget().ok();
            self.ctx.SetTarget(layer);
            self.ctx.Clear(Some(&Color::TRANSPARENT.d2d()));
            f(self);
            self.ctx.SetTarget(old.as_ref());
        }
    }

    /// Blit a layer from `create_layer` 1:1 over the whole surface.
    pub fn draw_layer(&mut self, layer: &ID2D1Bitmap1) {
        let r = Rect::new(0.0, 0.0, self.width, self.height);
        unsafe {
            self.ctx.DrawBitmap(layer, Some(&r.d2d()), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
        }
    }

    /// Fill a closed polygon (e.g. a lightning bolt).
    pub fn fill_polygon(&mut self, pts: &[(f32, f32)], c: Color) {
        if pts.len() < 3 {
            return;
        }
        let Ok(path) = (unsafe { gfx().d2d_factory.CreatePathGeometry() }) else { return };
        let Ok(sink) = (unsafe { path.Open() }) else { return };
        unsafe {
            sink.BeginFigure(pt(pts[0].0, pts[0].1), D2D1_FIGURE_BEGIN_FILLED);
            for &(x, y) in &pts[1..] {
                sink.AddLine(pt(x, y));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_ok() {
                self.ctx.FillGeometry(&path, self.brush(c), None);
            }
        }
    }

    /// Fill the union of circles `(cx, cy, r)` and rectangles as ONE shape, so a
    /// translucent colour shows no darker seams where the parts overlap (clouds).
    pub fn fill_blobs(&mut self, circles: &[(f32, f32, f32)], rects: &[Rect], c: Color) {
        let Ok(path) = (unsafe { gfx().d2d_factory.CreatePathGeometry() }) else { return };
        let Ok(sink) = (unsafe { path.Open() }) else { return };
        unsafe {
            // Every figure runs clockwise; WINDING then fills their union.
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            for &(cx, cy, r) in circles {
                if r <= 0.0 {
                    continue;
                }
                let half = D2D1_ARC_SEGMENT {
                    point: pt(cx + r, cy),
                    size: D2D_SIZE_F { width: r, height: r },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                };
                sink.BeginFigure(pt(cx - r, cy), D2D1_FIGURE_BEGIN_FILLED);
                sink.AddArc(&half);
                sink.AddArc(&D2D1_ARC_SEGMENT { point: pt(cx - r, cy), ..half });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
            for r in rects {
                sink.BeginFigure(pt(r.x, r.y), D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLine(pt(r.right(), r.y));
                sink.AddLine(pt(r.right(), r.bottom()));
                sink.AddLine(pt(r.x, r.bottom()));
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
            if sink.Close().is_ok() {
                self.ctx.FillGeometry(&path, self.brush(c), None);
            }
        }
    }

    /// Crescent: the disc at (cx, cy, r) minus the disc at (cx+ox, cy+oy, cut_r).
    pub fn fill_crescent(&mut self, cx: f32, cy: f32, r: f32, ox: f32, oy: f32, cut_r: f32, c: Color) {
        let f = &gfx().d2d_factory;
        let outer = D2D1_ELLIPSE { point: pt(cx, cy), radiusX: r, radiusY: r };
        let inner = D2D1_ELLIPSE { point: pt(cx + ox, cy + oy), radiusX: cut_r, radiusY: cut_r };
        unsafe {
            let (Ok(a), Ok(b), Ok(path)) = (f.CreateEllipseGeometry(&outer), f.CreateEllipseGeometry(&inner), f.CreatePathGeometry())
            else {
                return;
            };
            let Ok(sink) = path.Open() else { return };
            if a.CombineWithGeometry(&b, D2D1_COMBINE_MODE_EXCLUDE, None, 0.1, &sink).is_ok() && sink.Close().is_ok() {
                self.ctx.FillGeometry(&path, self.brush(c), None);
            }
        }
    }

    /// Line with round caps (sun rays, raindrops).
    pub fn line_round(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        thread_local! {
            static ROUND: RefCell<Option<(u64, ID2D1StrokeStyle)>> = const { RefCell::new(None) };
        }
        let style = ROUND.with(|s| {
            let mut s = s.borrow_mut();
            // Recreate after a device reset so it always matches the live factory.
            let gen = generation();
            if s.as_ref().map(|(g, _)| *g != gen).unwrap_or(true) {
                let props = D2D1_STROKE_STYLE_PROPERTIES1 {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                    transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
                };
                *s = unsafe { gfx().d2d_factory.CreateStrokeStyle(&props, None) }
                    .ok()
                    .and_then(|st| st.cast::<ID2D1StrokeStyle>().ok())
                    .map(|st| (gen, st));
            }
            s.as_ref().map(|(_, st)| st.clone())
        });
        unsafe { self.ctx.DrawLine(pt(x0, y0), pt(x1, y1), self.brush(c), width, style.as_ref()) };
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        unsafe { self.ctx.DrawLine(pt(x0, y0), pt(x1, y1), self.brush(c), width, None) };
    }

    pub fn line_grad(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, stops: &[(f32, Color)]) {
        if let Some(b) = self.linear_brush((x0, y0), (x1, y1), stops) {
            unsafe { self.ctx.DrawLine(pt(x0, y0), pt(x1, y1), &b, width, None) };
        }
    }

    /// Single line of text, vertically centred in `r`.
    pub fn text(&mut self, s: &str, r: Rect, font: Font, c: Color, align: Align) {
        let Ok(fmt) = text_format(&font, align) else { return };
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.ctx.DrawText(
                &wide,
                &fmt,
                &r.d2d(),
                self.brush(c),
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        };
    }

    /// Crisp macOS-style text with a subtle legibility drop shadow behind it.
    pub fn text_shadow(&mut self, s: &str, r: Rect, font: Font, c: Color, align: Align) {
        let sr = Rect::new(r.x, r.y + 0.8, r.w, r.h);
        self.text(s, sr, font, Color::BLACK.alpha(0.42 * c.a), align);
        self.text(s, r, font, c, align);
    }

    /// A Segoe Fluent Icons glyph centred in `r`.
    pub fn icon(&mut self, glyph: char, r: Rect, size: f32, c: Color) {
        let mut buf = [0u8; 4];
        self.text(glyph.encode_utf8(&mut buf), r, Font::icons(size), c, Align::Center);
    }

    pub fn image(&mut self, bmp: &ID2D1Bitmap1, r: Rect, opacity: f32) {
        unsafe {
            self.ctx.DrawBitmap(
                bmp,
                Some(&r.d2d()),
                opacity,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            )
        };
    }

    pub fn image_src(&mut self, bmp: &ID2D1Bitmap1, dst: Rect, src: Rect, opacity: f32) {
        unsafe {
            self.ctx.DrawBitmap(
                bmp,
                Some(&dst.d2d()),
                opacity,
                D2D1_INTERPOLATION_MODE_LINEAR,
                Some(&src.d2d()),
                None,
            )
        };
    }

    pub fn push_clip(&mut self, r: Rect) {
        unsafe { self.ctx.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }

    pub fn pop_clip(&mut self) {
        unsafe { self.ctx.PopAxisAlignedClip() };
    }

    /// Push a rounded-rectangle anti-aliased clip layer. Pair with `pop_rrect_clip`.
    pub fn push_rrect_clip(&mut self, r: Rect, radius: f32) -> bool {
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
        let Ok(geo) = (unsafe { gfx().d2d_factory.CreateRoundedRectangleGeometry(&rr) }) else {
            return false;
        };
        let mut params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: r.d2d(),
            geometricMask: std::mem::ManuallyDrop::new(Some(geo.into())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: windows_numerics_identity(),
            opacity: 1.0,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe {
            self.ctx.PushLayer(&params, None);
            // PushLayer AddRefs the mask; release our reference or every clip leaks a geometry.
            std::mem::ManuallyDrop::drop(&mut params.geometricMask);
        }
        true
    }

    pub fn pop_rrect_clip(&mut self) {
        unsafe { self.ctx.PopLayer() };
    }

    /// Soft multi-layered ambient drop shadow under a floating glass capsule (fast 3-pass).
    pub fn draw_soft_shadow(&mut self, r: Rect, radius: f32, spread: f32, y_offset: f32, alpha: f32) {
        for (frac, a_k) in [(0.35f32, 0.22f32), (0.70, 0.13), (1.0, 0.06)] {
            let expand = spread * frac;
            let sr = Rect::new(r.x - expand, r.y + y_offset - expand * 0.3, r.w + expand * 2.0, r.h + expand * 1.35);
            self.fill_rrect(sr, radius + expand * 0.6, Color::BLACK.alpha(alpha * a_k));
        }
    }

    /// Signature iOS 26 / macOS Tahoe 26 Crystal Liquid Glass optical surface.
    /// Automatically adapts between Dark Mode & Light Mode AND respects Clear / Tinted / Opaque!
    pub fn draw_liquid_glass(&mut self, r: Rect, radius: f32, alpha: f32, tint_strength: f32) {
        let a = alpha.clamp(0.0, 1.0);
        let style = crate::theme::glass_appearance();
        if crate::theme::is_dark() {
            let boost = match style {
                crate::config::GlassAppearance::Clear => 0.0,
                crate::config::GlassAppearance::Tinted => 0.30,
                crate::config::GlassAppearance::Opaque => 0.72,
            };
            let dark = (tint_strength * 0.44 + boost).clamp(0.06, 0.94);
            let top_a = match style {
                crate::config::GlassAppearance::Opaque => 0.94,
                crate::config::GlassAppearance::Tinted => 0.38,
                crate::config::GlassAppearance::Clear => 0.22,
            };
            let top_col = if style == crate::config::GlassAppearance::Opaque {
                Color::hexa(0x1E2332, top_a * a)
            } else {
                Color::hexa(0xE8F4FF, top_a * a)
            };
            self.fill_rrect_grad(
                r,
                radius,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, top_col),
                    (0.20, Color::hexa(0x28324B, (dark + 0.05).min(0.95) * a)),
                    (0.66, Color::hexa(0x141A2A, dark * a)),
                    (1.0, Color::hexa(0x1E2842, (dark * 0.85 + 0.14).min(0.96) * a)),
                ],
            );

            // Chromatic inner optical bevel halo
            self.stroke_rrect_grad(
                r.inset(2.0),
                (radius - 2.0).max(1.0),
                2.2,
                (r.x + r.w * 0.12, r.y),
                (r.x + r.w * 0.88, r.bottom()),
                &[
                    (0.0, Color::hexa(0xC8F0FF, 0.30 * a)),
                    (0.35, Color::WHITE.alpha(0.05 * a)),
                    (0.72, Color::hexa(0xE8B8FF, 0.10 * a)),
                    (1.0, Color::hexa(0xFFD6F6, 0.24 * a)),
                ],
            );

            self.stroke_rrect(r, radius, 0.75, Color::BLACK.alpha(0.26 * a));
            self.stroke_rrect_grad(
                r.inset(0.6),
                (radius - 0.6).max(1.0),
                1.3,
                (r.x + r.w * 0.05, r.y),
                (r.x + r.w * 0.95, r.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.95 * a)),
                    (0.18, Color::hexa(0xC8F0FF, 0.56 * a)),
                    (0.48, Color::WHITE.alpha(0.20 * a)),
                    (0.80, Color::hexa(0xE0C8FF, 0.44 * a)),
                    (1.0, Color::WHITE.alpha(0.76 * a)),
                ],
            );
        } else {
            // macOS Tahoe 26 Light Mode Liquid Glass: frosty luminous pearl-white optical glass!
            let base_a = match style {
                crate::config::GlassAppearance::Clear => (0.58 + tint_strength * 0.28).clamp(0.56, 0.76),
                crate::config::GlassAppearance::Tinted => 0.82,
                crate::config::GlassAppearance::Opaque => 0.96,
            };
            self.fill_rrect_grad(
                r,
                radius,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, Color::hexa(0xFFFFFF, (base_a + 0.14).min(0.98) * a)),
                    (0.28, Color::hexa(0xF4F7FC, base_a * a)),
                    (0.76, Color::hexa(0xEAEFF8, (base_a + 0.04).min(0.96) * a)),
                    (1.0, Color::hexa(0xF2F6FF, (base_a + 0.08).min(0.97) * a)),
                ],
            );

            // Soft inner specular ring
            self.stroke_rrect_grad(
                r.inset(1.8),
                (radius - 1.8).max(1.0),
                1.8,
                (r.x + r.w * 0.1, r.y),
                (r.x + r.w * 0.9, r.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.92 * a)),
                    (0.50, Color::hexa(0xD6E8FF, 0.32 * a)),
                    (1.0, Color::WHITE.alpha(0.72 * a)),
                ],
            );

            // Crisp outer edge hairline so light glass pops over light windows & wallpapers
            self.stroke_rrect(r, radius, 0.9, Color::hexa(0x162036, 0.20 * a));
            self.stroke_rrect_grad(
                r.inset(0.7),
                (radius - 0.7).max(1.0),
                1.2,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.98 * a)),
                    (0.6, Color::WHITE.alpha(0.50 * a)),
                    (1.0, Color::WHITE.alpha(0.84 * a)),
                ],
            );
        }
    }

    /// Crystal iOS 26 Liquid Glass inner module droplet (Control Centre / Calendar / Popover tiles).
    pub fn draw_glass_card(&mut self, r: Rect, radius: f32, alpha: f32, active_tint: Option<Color>) {
        let a = alpha.clamp(0.0, 1.0);
        let dark = crate::theme::is_dark();
        if let Some(tint) = active_tint {
            let (top_a, bot_a) = if dark { (0.50, 0.32) } else { (0.28, 0.18) };
            self.fill_rrect_grad(
                r,
                radius,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, tint.lerp(Color::WHITE, if dark { 0.22 } else { 0.35 }).alpha(top_a * a)),
                    (1.0, tint.alpha(bot_a * a)),
                ],
            );
            self.stroke_rrect_grad(
                r,
                radius,
                1.1,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, tint.lerp(Color::WHITE, if dark { 0.70 } else { 0.20 }).alpha(0.82 * a)),
                    (0.5, tint.alpha(0.38 * a)),
                    (1.0, tint.lerp(Color::WHITE, 0.35).alpha(0.58 * a)),
                ],
            );
        } else if dark {
            self.fill_rrect_grad(
                r,
                radius,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.20 * a)),
                    (0.45, Color::WHITE.alpha(0.10 * a)),
                    (1.0, Color::hexa(0xD8EEFF, 0.14 * a)),
                ],
            );
            self.stroke_rrect_grad(
                r,
                radius,
                1.0,
                (r.x + r.w * 0.08, r.y),
                (r.x + r.w * 0.92, r.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.54 * a)),
                    (0.45, Color::WHITE.alpha(0.16 * a)),
                    (1.0, Color::hexa(0xE4D4FF, 0.36 * a)),
                ],
            );
        } else {
            // Light mode frosty white glass module card
            self.fill_rrect_grad(
                r,
                radius,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.74 * a)),
                    (0.55, Color::hexa(0xF6F8FC, 0.56 * a)),
                    (1.0, Color::hexa(0xEDF2FA, 0.64 * a)),
                ],
            );
            self.stroke_rrect(r, radius, 0.9, Color::hexa(0x182236, 0.11 * a));
            self.stroke_rrect_grad(
                r.inset(0.6),
                (radius - 0.6).max(1.0),
                0.9,
                (r.x, r.y),
                (r.x, r.bottom()),
                &[
                    (0.0, Color::WHITE.alpha(0.95 * a)),
                    (1.0, Color::WHITE.alpha(0.35 * a)),
                ],
            );
        }
    }

    /// Authentic iOS 26 / macOS sliding glass toggle switch.
    pub fn draw_macos_switch(&mut self, r: Rect, on: bool, alpha: f32) {
        let rad = r.h / 2.0;
        let bg = if on {
            crate::theme::accent().alpha(0.95 * alpha)
        } else if crate::theme::is_dark() {
            Color::WHITE.alpha(0.20 * alpha)
        } else {
            Color::hexa(0x182032, 0.18 * alpha)
        };
        self.fill_rrect(r, rad, bg);
        let rim = if on {
            Color::WHITE.alpha(0.36 * alpha)
        } else if crate::theme::is_dark() {
            Color::WHITE.alpha(0.24 * alpha)
        } else {
            Color::hexa(0x182032, 0.14 * alpha)
        };
        self.stroke_rrect(r, rad, 0.85, rim);

        let thumb_r = (r.h - 4.0) / 2.0;
        let tx = if on { r.right() - 2.0 - thumb_r } else { r.x + 2.0 + thumb_r };
        self.fill_circle(tx, r.cy() + 0.8, thumb_r, Color::BLACK.alpha(0.22 * alpha));
        self.fill_circle(tx, r.cy(), thumb_r, Color::WHITE.alpha(0.98 * alpha));
    }

    /// Crisp cubic-Bezier vector Apple silhouette (centred at cx, cy).
    pub fn draw_apple_logo(&mut self, cx: f32, cy: f32, size: f32, color: Color) {
        // Draw crisp legibility shadow first, then pure silhouette.
        self.draw_apple_logo_raw(cx, cy + 0.8, size, Color::BLACK.alpha(0.38 * color.a));
        self.draw_apple_logo_raw(cx, cy, size, color);
    }

    fn draw_apple_logo_raw(&mut self, cx: f32, cy: f32, size: f32, color: Color) {
        let Ok(path) = (unsafe { gfx().d2d_factory.CreatePathGeometry() }) else { return };
        let Ok(sink) = (unsafe { path.Open() }) else { return };
        // Normalized 0..1 coordinates mapped around (cx, cy).
        let s = size;
        let ox = cx - s * 0.5;
        let oy = cy - s * 0.5;
        let p = |x: f32, y: f32| pt(ox + x * s, oy + y * s);

        unsafe {
            // Main apple body (classic symmetrical silhouette with right bite).
            sink.BeginFigure(p(0.50, 0.30), D2D1_FIGURE_BEGIN_FILLED);
            // Upper-right lobe toward bite
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.62, 0.24),
                point2: p(0.79, 0.25),
                point3: p(0.87, 0.37),
            });
            // Iconic right bite inward curve
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.74, 0.44),
                point2: p(0.74, 0.62),
                point3: p(0.89, 0.69),
            });
            // Lower-right curve down to right base lobe
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.84, 0.84),
                point2: p(0.73, 0.97),
                point3: p(0.62, 0.96),
            });
            // Bottom notch between lobes
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.56, 0.95),
                point2: p(0.53, 0.92),
                point3: p(0.50, 0.92),
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.47, 0.92),
                point2: p(0.44, 0.95),
                point3: p(0.38, 0.96),
            });
            // Lower-left curve up to left side
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.25, 0.97),
                point2: p(0.11, 0.78),
                point3: p(0.11, 0.56),
            });
            // Upper-left lobe back to top dimple
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.11, 0.34),
                point2: p(0.26, 0.23),
                point3: p(0.39, 0.27),
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.44, 0.28),
                point2: p(0.47, 0.31),
                point3: p(0.50, 0.30),
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);

            // Angled leaf on top
            sink.BeginFigure(p(0.51, 0.25), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.50, 0.14),
                point2: p(0.58, 0.04),
                point3: p(0.69, 0.03),
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: p(0.70, 0.14),
                point2: p(0.62, 0.24),
                point3: p(0.51, 0.25),
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);

            let _ = sink.Close();
            self.ctx.FillGeometry(&path, self.brush(color), None);
        }
    }

    /// Authentic macOS rounded-capsule battery vector icon (23x11.5 DIP body + terminal nub).
    pub fn draw_macos_battery(&mut self, r: Rect, percent: u8, charging: bool, on_ac: bool, saver: bool, alpha: f32) {
        self.draw_macos_battery_ink(r, percent, charging, on_ac, saver, crate::theme::text(), alpha);
    }

    pub fn draw_macos_battery_ink(
        &mut self,
        r: Rect,
        percent: u8,
        charging: bool,
        on_ac: bool,
        saver: bool,
        ink: Color,
        alpha: f32,
    ) {
        let bw = 22.5;
        let bh = 11.5;
        let bx = r.cx() - (bw + 2.5) / 2.0;
        let by = r.cy() - bh / 2.0;
        let body = Rect::new(bx, by, bw, bh);

        // macOS draws the shell lighter than the charge level.
        self.stroke_rrect(body, 3.6, 1.1, ink.alpha(0.42 * alpha));

        let nub = Rect::new(body.right() + 1.2, body.cy() - 2.2, 1.8, 4.4);
        self.fill_rrect(nub, 0.9, ink.alpha(0.42 * alpha));

        let pct = (percent as f32 / 100.0).clamp(0.0, 1.0);
        let pad = 2.0;
        let max_fill_w = body.w - pad * 2.0;
        let fill_w = (max_fill_w * pct).max(2.0);
        let fill_r = Rect::new(body.x + pad, body.y + pad, fill_w, body.h - pad * 2.0);
        let fill_color = if charging || (on_ac && percent >= 99) {
            Color::hex(0x30D158).alpha(alpha)
        } else if percent <= 15 {
            Color::hex(0xFF453A).alpha(alpha)
        } else if saver {
            Color::hex(0xFFD60A).alpha(alpha)
        } else {
            ink.alpha(0.95 * alpha)
        };
        self.fill_rrect(fill_r, 1.8, fill_color);

        if charging {
            let Ok(path) = (unsafe { gfx().d2d_factory.CreatePathGeometry() }) else { return };
            let Ok(sink) = (unsafe { path.Open() }) else { return };
            let cx = body.cx();
            let cy = body.cy();
            unsafe {
                sink.BeginFigure(pt(cx + 1.2, cy - 4.2), D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLine(pt(cx - 2.6, cy + 0.5));
                sink.AddLine(pt(cx - 0.1, cy + 0.5));
                sink.AddLine(pt(cx - 1.2, cy + 4.2));
                sink.AddLine(pt(cx + 2.6, cy - 0.5));
                sink.AddLine(pt(cx + 0.1, cy - 0.5));
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                let _ = sink.Close();
                self.ctx.FillGeometry(&path, self.brush(Color::hex(0x0B0D14).alpha(0.92 * alpha)), None);
            }
        } else if on_ac && percent >= 99 {
            let cx = body.cx();
            let cy = body.cy();
            let plug_ink = Color::hex(0x0B0D14).alpha(0.88 * alpha);
            self.fill_rrect(Rect::new(cx - 1.0, cy - 2.3, 3.6, 4.6), 1.4, plug_ink);
            self.line(cx - 3.6, cy - 1.2, cx - 1.0, cy - 1.2, 1.1, plug_ink);
            self.line(cx - 3.6, cy + 1.2, cx - 1.0, cy + 1.2, 1.1, plug_ink);
            self.line(cx + 2.6, cy, cx + 4.4, cy, 1.1, plug_ink);
        }
    }

    /// Crisp vector macOS Wi-Fi concentric arcs (exact 0..3 bars + slash when disconnected + amber dot if no internet).
    pub fn draw_macos_wifi(&mut self, cx: f32, cy: f32, signal: u8, connected: bool, internet: bool, alpha: f32) {
        self.draw_macos_wifi_ink(cx, cy, signal, connected, internet, crate::theme::text(), alpha);
    }

    pub fn draw_macos_wifi_ink(
        &mut self,
        cx: f32,
        cy: f32,
        signal: u8,
        connected: bool,
        internet: bool,
        ink: Color,
        alpha: f32,
    ) {
        let base_y = cy + 4.8;
        let bars = if !connected {
            0
        } else if signal >= 67 {
            3
        } else if signal >= 34 {
            2
        } else {
            1
        };

        let dot_a = if connected { 0.96 } else { 0.32 };
        self.fill_circle(cx, base_y, 1.55, ink.alpha(dot_a * alpha));

        let radii = [4.4f32, 7.6, 10.8];
        let angle = 42.0 * PI / 180.0;
        for (i, &rad) in radii.iter().enumerate() {
            let lit = (i + 1) <= bars;
            let c = ink.alpha((if lit { 0.96 } else { 0.24 }) * alpha);
            let Ok(path) = (unsafe { gfx().d2d_factory.CreatePathGeometry() }) else { continue };
            let Ok(sink) = (unsafe { path.Open() }) else { continue };
            let x0 = cx - rad * angle.sin();
            let y0 = base_y - rad * angle.cos();
            let x1 = cx + rad * angle.sin();
            let y1 = base_y - rad * angle.cos();
            unsafe {
                sink.BeginFigure(pt(x0, y0), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: pt(x1, y1),
                    size: D2D_SIZE_F { width: rad, height: rad },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
                self.ctx.DrawGeometry(&path, self.brush(c), 1.55, None);
            }
        }

        if !connected {
            self.line(cx - 7.0, cy - 5.0, cx + 7.0, cy + 5.5, 1.4, ink.alpha(0.65 * alpha));
        } else if !internet {
            self.fill_circle(cx + 6.5, cy - 4.0, 2.5, Color::hex(0xFF9F0A).alpha(alpha));
        }
    }

    /// Crisp vector macOS Control Centre two-switch icon.
    pub fn draw_macos_cc_icon(&mut self, cx: f32, cy: f32, color: Color) {
        // Top pill: translucent outline + left knob filled
        let top = Rect::new(cx - 7.5, cy - 6.2, 15.0, 5.4);
        self.stroke_rrect(top, 2.7, 1.2, color);
        self.fill_circle(top.x + 2.8, top.cy(), 2.2, color);

        // Bottom pill: filled subtle track + right knob crisp
        let bot = Rect::new(cx - 7.5, cy + 0.8, 15.0, 5.4);
        self.fill_rrect(bot, 2.7, color.mul_alpha(0.30));
        self.stroke_rrect(bot, 2.7, 1.2, color);
        self.fill_circle(bot.right() - 2.8, bot.cy(), 2.2, color);
    }

    /// Crisp vector Spotlight magnifying glass icon.
    pub fn draw_macos_search_icon(&mut self, cx: f32, cy: f32, color: Color) {
        self.stroke_circle(cx - 1.4, cy - 1.4, 4.4, 1.45, color);
        self.line(cx + 1.8, cy + 1.8, cx + 5.2, cy + 5.2, 1.6, color);
    }

    /// Draw a sleek downward caret triangle (for macOS dock tooltips).
    pub fn fill_down_caret(&mut self, cx: f32, top_y: f32, half_w: f32, h: f32, color: Color) {
        let Ok(path) = (unsafe { gfx().d2d_factory.CreatePathGeometry() }) else { return };
        let Ok(sink) = (unsafe { path.Open() }) else { return };
        unsafe {
            sink.BeginFigure(pt(cx - half_w, top_y), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(pt(cx + half_w, top_y));
            sink.AddLine(pt(cx, top_y + h));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            self.ctx.FillGeometry(&path, self.brush(color), None);
        }
    }
}

fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

fn windows_numerics_identity() -> windows::Foundation::Numerics::Matrix3x2 {
    windows::Foundation::Numerics::Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 }
}
