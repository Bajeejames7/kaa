//! Shared GPU devices and the `Painter` drawing API.
//!
//! Everything draws in DIPs (device independent pixels). A surface's render
//! target is created at the window's DPI, so 1.0 here = 1/96 inch on screen.

use std::cell::RefCell;
use std::collections::HashMap;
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };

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
    Ok(dev.unwrap())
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
    FONTS.with(|m| m.borrow_mut().insert(key, fmt.clone()));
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

    pub fn clear(&mut self, c: Color) {
        unsafe { self.ctx.Clear(Some(&c.d2d())) };
    }

    pub fn fill_rect(&mut self, r: Rect, c: Color) {
        unsafe { self.ctx.FillRectangle(&r.d2d(), self.brush(c)) };
    }

    pub fn fill_rrect(&mut self, r: Rect, radius: f32, c: Color) {
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.FillRoundedRectangle(&rr, self.brush(c)) };
    }

    pub fn stroke_rrect(&mut self, r: Rect, radius: f32, width: f32, c: Color) {
        let rr = D2D1_ROUNDED_RECT { rect: r.inset(width / 2.0).d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.DrawRoundedRectangle(&rr, self.brush(c), width, None) };
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, c: Color) {
        let e = D2D1_ELLIPSE {
            point: windows_numerics_point(cx, cy),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.ctx.FillEllipse(&e, self.brush(c)) };
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        unsafe {
            self.ctx.DrawLine(windows_numerics_point(x0, y0), windows_numerics_point(x1, y1), self.brush(c), width, None)
        };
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

    pub fn push_clip(&mut self, r: Rect) {
        unsafe { self.ctx.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }

    pub fn pop_clip(&mut self) {
        unsafe { self.ctx.PopAxisAlignedClip() };
    }
}

fn windows_numerics_point(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}
