//! A `Surface` is a borderless, per-pixel transparent window drawn with
//! Direct2D into a DirectComposition swap chain. All behaviour lives in a
//! `View`; the surface turns Win32 messages into `Event`s for it.
//!
//! Rules for views:
//! - Draw in DIPs. Mouse coordinates in events are DIPs, relative to the surface.
//! - Window changes (show/hide/move/timers) go through `Ctx`; they are applied
//!   after `event()` returns, so a view never re-enters itself.
//! - Talk to other components with `cx.post(AppEvent)`.
//! - Nothing redraws unless you call `cx.invalidate()`. Idle = zero CPU.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, AppEvent, WM_KAA_APP};
use crate::gfx::{self, Color, Painter};

const ANIM_TIMER: usize = 0xA11;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Tracks the currently visible activatable popup (`Control Centre`, `Notification Center`,
/// `Battery`, `Wi-Fi`, `Power Menu`, `Spotlight`) so clicking anywhere on the desktop,
/// wallpaper, widgets, or another app closes it immediately.
static ACTIVE_POPUP: AtomicIsize = AtomicIsize::new(0);

fn install_popup_click_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let _ = SetWindowsHookExW(WH_MOUSE_LL, Some(popup_mouse_proc), None, 0);
    });
}

unsafe extern "system" fn popup_mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
        let info = &*(lp.0 as *const MSLLHOOKSTRUCT);
        let pt = info.pt;

        // Pre-capture windows on left mouse-down over the native `_` minimize button area
        // so Genie plays seamlessly even when minimising via a window's own titlebar button.
        if wp.0 as u32 == WM_LBUTTONDOWN {
            let under = WindowFromPoint(pt);
            if !under.is_invalid() {
                let root = GetAncestor(under, GA_ROOT);
                if !root.is_invalid() && IsWindowVisible(root).as_bool() && !IsIconic(root).as_bool() {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(root, Some(&mut pid));
                    if pid != std::process::id() {
                        let mut wr = RECT::default();
                        if GetWindowRect(root, &mut wr).is_ok() {
                            let mon = crate::monitor::at(pt.x, pt.y);
                            let s = mon.scale;
                            let from_right = (wr.right - pt.x) as f32 / s;
                            let from_top = (pt.y - wr.top) as f32 / s;
                            if (62.0..=178.0).contains(&from_right) && (-4.0..=58.0).contains(&from_top) {
                                crate::dock::genie_precapture(root);
                            }
                        }
                    }
                }
            }
        }

        let raw = ACTIVE_POPUP.load(Ordering::Acquire);
        if raw != 0 {
            let popup = HWND(raw as *mut _);
            if IsWindowVisible(popup).as_bool() {
                let mut pr = RECT::default();
                let in_popup = GetWindowRect(popup, &mut pr).is_ok()
                    && pt.x >= pr.left
                    && pt.x <= pr.right
                    && pt.y >= pr.top
                    && pt.y <= pr.bottom;
                let mon = crate::monitor::at(pt.x, pt.y);
                let bar_bottom = mon.rect.top + (30.0 * mon.scale).round() as i32;
                let in_top_bar = pt.y >= mon.rect.top && pt.y <= bar_bottom;
                if !in_popup && !in_top_bar {
                    app::post(AppEvent::ClosePopups { except: None });
                }
            } else {
                let _ = ACTIVE_POPUP.compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// Coordinates are DIPs relative to the surface.
    MouseMove { x: f32, y: f32 },
    MouseLeave,
    MouseDown { x: f32, y: f32, button: Button },
    MouseUp { x: f32, y: f32, button: Button },
    /// `delta` is in notches (+1 = one notch away from the user).
    Wheel { x: f32, y: f32, delta: f32 },
    /// Animation frame, only while `cx.animate()` is active. `dt` in seconds.
    Tick { dt: f32 },
    /// A timer started with `cx.set_timer(id, ms)`.
    Timer(usize),
    /// Broadcast from `app::post`.
    App(AppEvent),
    /// The window lost activation (popups usually hide on this).
    Deactivated,
    /// Size or DPI changed. Read `cx.size()` / `cx.scale()`.
    Resized,
    /// Any other message. Return a value through `cx.result(...)` to consume it.
    Raw { msg: u32, wparam: usize, lparam: isize },
}

pub trait View {
    fn paint(&mut self, p: &mut Painter);
    fn event(&mut self, _cx: &mut Ctx, _ev: &Event) {}
}

enum Op {
    Show { activate: bool },
    Hide,
    Bounds { x: i32, y: i32, w: i32, h: i32 },
    SetTimer(usize, u32),
    KillTimer(usize),
    Animate(bool),
    Post(AppEvent),
    Foreground,
    Capture(bool),
}

pub struct Ctx {
    hwnd: HWND,
    scale: f32,
    size_px: (i32, i32),
    visible: bool,
    redraw: bool,
    ops: Vec<Op>,
    result: Option<LRESULT>,
}

impl Ctx {
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
    /// DIP -> physical pixel factor for this window's monitor.
    pub fn scale(&self) -> f32 {
        self.scale
    }
    /// Current size in DIPs.
    pub fn size(&self) -> (f32, f32) {
        (self.size_px.0 as f32 / self.scale, self.size_px.1 as f32 / self.scale)
    }
    pub fn is_visible(&self) -> bool {
        self.visible
    }
    /// Screen position (physical px) of the window's top-left corner.
    pub fn screen_origin(&self) -> (i32, i32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        (r.left, r.top)
    }
    pub fn invalidate(&mut self) {
        self.redraw = true;
    }
    pub fn show(&mut self, activate: bool) {
        self.ops.push(Op::Show { activate });
        self.visible = true;
    }
    pub fn hide(&mut self) {
        self.ops.push(Op::Hide);
        self.visible = false;
    }
    /// Move/resize, in physical screen pixels.
    pub fn set_bounds_px(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.ops.push(Op::Bounds { x, y, w, h });
    }
    pub fn set_timer(&mut self, id: usize, ms: u32) {
        assert_ne!(id, ANIM_TIMER);
        self.ops.push(Op::SetTimer(id, ms));
    }
    pub fn kill_timer(&mut self, id: usize) {
        self.ops.push(Op::KillTimer(id));
    }
    /// Start display-synced `Event::Tick`s (see `pacer`). Call `stop_animating` when settled.
    pub fn animate(&mut self) {
        self.ops.push(Op::Animate(true));
    }
    pub fn stop_animating(&mut self) {
        self.ops.push(Op::Animate(false));
    }
    pub fn post(&mut self, ev: AppEvent) {
        self.ops.push(Op::Post(ev));
    }
    /// Bring the window to the foreground (popups, so they get Deactivated later).
    pub fn focus(&mut self) {
        self.ops.push(Op::Foreground);
    }
    /// Capture the mouse (sliders, drags) so MouseMove/MouseUp keep arriving
    /// even when the pointer leaves the window. Release with `capture(false)`.
    pub fn capture(&mut self, on: bool) {
        self.ops.push(Op::Capture(on));
    }
    /// Consume a `Raw` message with this return value.
    pub fn result(&mut self, r: LRESULT) {
        self.result = Some(r);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SurfaceOpts {
    pub topmost: bool,
    /// Popups that take focus (and get `Deactivated`). Bars/docks: false.
    pub activatable: bool,
    /// Keep above this window (z-order owner), e.g. its Glass backdrop.
    pub owner: Option<HWND>,
}

impl Default for SurfaceOpts {
    fn default() -> Self {
        SurfaceOpts { topmost: true, activatable: false, owner: None }
    }
}

struct Inner {
    view: Box<dyn View>,
    hwnd: HWND,
    swap: IDXGISwapChain1,
    ctx: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    _target: Option<IDCompositionTarget>,
    _visual: Option<IDCompositionVisual>,
    /// `gfx::generation()` these GPU objects were built on.
    gen: u64,
    w: i32,
    h: i32,
    /// Actual allocated swapchain buffer size (1x1 while hidden to save RAM/VRAM).
    swap_w: i32,
    swap_h: i32,
    scale: f32,
    tracking: bool,
    animating: bool,
    paint_queued: bool,
    last_tick: Instant,
}

/// A handle to a surface window. Cheap to copy; the window owns its View.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    pub hwnd: HWND,
}

impl Surface {
    /// Create a hidden surface at the given physical-pixel bounds.
    pub fn create(view: Box<dyn View>, opts: SurfaceOpts, x: i32, y: i32, w: i32, h: i32) -> Result<Surface> {
        register_class();
        let mut ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW;
        if opts.topmost {
            ex |= WS_EX_TOPMOST;
        }
        if !opts.activatable {
            ex |= WS_EX_NOACTIVATE;
        }
        let (w, h) = (w.max(1), h.max(1));
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                CLASS,
                w!("kaa"),
                WS_POPUP,
                x,
                y,
                w,
                h,
                opts.owner.unwrap_or_default(),
                None,
                GetModuleHandleW(None)?,
                None,
            )?
        };
        let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        // Start with a 1x1 swap chain until shown: hidden popups cost ~0 KB of GPU/RAM.
        let gpu = Gpu::build(hwnd, 1, 1)?;
        unsafe {
            let inner = Box::new(Inner {
                view,
                hwnd,
                swap: gpu.swap,
                ctx: gpu.ctx,
                brush: gpu.brush,
                _target: Some(gpu.target),
                _visual: Some(gpu.visual),
                gen: gfx::generation(),
                w,
                h,
                swap_w: 1,
                swap_h: 1,
                scale,
                tracking: false,
                animating: false,
                paint_queued: false,
                last_tick: Instant::now(),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(inner) as isize);
        }
        if opts.activatable {
            install_popup_click_hook();
        }
        app::subscribe(hwnd);
        Ok(Surface { hwnd })
    }

    pub fn show(&self, activate: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
        }
    }
    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
    pub fn set_bounds_px(&self, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
    /// Deliver an AppEvent to this surface's view synchronously.
    pub fn send(&self, ev: &AppEvent) {
        unsafe {
            SendMessageW(self.hwnd, WM_KAA_APP, WPARAM(0), LPARAM(ev as *const AppEvent as isize));
        }
    }
    pub fn redraw(&self) {
        unsafe {
            // wparam 1 = forced repaint (not a coalesced queue_render).
            let _ = PostMessageW(self.hwnd, WM_APP + 7, WPARAM(1), LPARAM(0));
        }
    }
}

struct Gpu {
    swap: IDXGISwapChain1,
    ctx: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    target: IDCompositionTarget,
    visual: IDCompositionVisual,
}

impl Gpu {
    fn build(hwnd: HWND, w: i32, h: i32) -> Result<Gpu> {
        let g = gfx::gfx();
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w.max(1) as u32,
                Height: h.max(1) as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: FALSE,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap = g.dxgi_factory.CreateSwapChainForComposition(&g.d3d, &desc, None)?;
            let ctx = g.d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = ctx.CreateSolidColorBrush(&Color::TRANSPARENT.d2d(), None)?;
            let target = g.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = g.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            g.dcomp.Commit()?;
            Ok(Gpu { swap, ctx, brush, target, visual })
        }
    }
}

/// Recover from a lost GPU device: recreate the shared devices once, tell
/// every view (so they drop cached bitmaps) and repaint everything.
fn recover_device() {
    thread_local! { static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    if BUSY.with(|b| b.replace(true)) {
        return;
    }
    if gfx::device_lost() && gfx::reset() {
        app::post(AppEvent::GraphicsReset);
        app::redraw_all();
    }
    BUSY.with(|b| b.set(false));
}

const CLASS: PCWSTR = w!("kaa_surface");

fn register_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

impl Inner {
    /// Rebuild this window's swap chain etc. on the current GPU device.
    fn rebuild_gpu(&mut self) -> bool {
        let (bw, bh) = if unsafe { IsWindowVisible(self.hwnd).as_bool() } { (self.w, self.h) } else { (1, 1) };
        self.rebuild_gpu_sized(bw, bh)
    }

    fn rebuild_gpu_sized(&mut self, bw: i32, bh: i32) -> bool {
        let (bw, bh) = (bw.max(1), bh.max(1));
        // Drop the old DirectComposition target first: only one per hwnd.
        unsafe { self.ctx.SetTarget(None) };
        self._visual = None;
        self._target = None;
        match Gpu::build(self.hwnd, bw, bh) {
            Ok(g) => {
                self.swap = g.swap;
                self.ctx = g.ctx;
                self.brush = g.brush;
                self._target = Some(g.target);
                self._visual = Some(g.visual);
                self.gen = gfx::generation();
                self.swap_w = bw;
                self.swap_h = bh;
                true
            }
            Err(e) => {
                crate::log::error(&format!("surface: GPU rebuild failed: {e}"));
                false
            }
        }
    }

    fn ensure_swap_size(&mut self, w: i32, h: i32) {
        let (w, h) = (w.max(1), h.max(1));
        if w == self.swap_w && h == self.swap_h {
            return;
        }
        unsafe {
            self.ctx.SetTarget(None);
            if self.swap.ResizeBuffers(2, w as u32, h as u32, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)).is_ok() {
                self.swap_w = w;
                self.swap_h = h;
                return;
            }
        }
        // Resize failed: either the GPU device is gone (recover everything) or
        // this swap chain is broken (rebuild just this surface at the new size).
        if gfx::device_lost() {
            recover_device();
        } else {
            self.rebuild_gpu_sized(w, h);
        }
    }

    fn render(&mut self) {
        self.paint_queued = false;
        if !unsafe { IsWindowVisible(self.hwnd).as_bool() } {
            return;
        }
        self.render_inner();
    }

    /// Paint and present now. Does not check visibility, so it can pre-paint a
    /// window that is just about to be shown (WM_SHOWWINDOW).
    fn render_inner(&mut self) {
        self.paint_queued = false;
        if self.gen != gfx::generation() && !self.rebuild_gpu_sized(self.w, self.h) {
            return;
        }
        self.ensure_swap_size(self.w, self.h);
        if self.gen != gfx::generation() {
            // ensure_swap_size triggered a device reset; that path repaints everything.
            return;
        }
        unsafe {
            let Ok(surface) = self.swap.GetBuffer::<IDXGISurface>(0) else {
                if gfx::device_lost() {
                    recover_device();
                }
                return;
            };
            let dpi = 96.0 * self.scale;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let Ok(bmp) = self.ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props)) else {
                drop(surface);
                if gfx::device_lost() {
                    recover_device();
                } else {
                    self.rebuild_gpu_sized(self.w, self.h);
                }
                return;
            };
            self.ctx.SetTarget(&bmp);
            self.ctx.BeginDraw();
            self.ctx.Clear(Some(&Color::TRANSPARENT.d2d()));
            {
                let mut p = Painter {
                    ctx: &self.ctx,
                    brush: &self.brush,
                    width: self.w as f32 / self.scale,
                    height: self.h as f32 / self.scale,
                    scale: self.scale,
                };
                self.view.paint(&mut p);
            }
            let drawn = self.ctx.EndDraw(None, None);
            self.ctx.SetTarget(None);
            if let Err(e) = drawn {
                if gfx::device_lost() {
                    recover_device();
                    return;
                }
                if e.code() == D2DERR_RECREATE_TARGET {
                    // This context's target is unusable: rebuild it and paint again.
                    drop(bmp);
                    drop(surface);
                    if self.rebuild_gpu_sized(self.w, self.h) {
                        self.queue_render();
                    }
                    return;
                }
            }
            // Present(0, 0): DWM DirectComposition already synchronises flip-model swapchains
            // to VSync; SyncInterval=1 stalls the UI thread for 16 ms on mouse events.
            if self.swap.Present(0, DXGI_PRESENT(0)).is_err() && gfx::device_lost() {
                recover_device();
            }
        }
    }

    fn queue_render(&mut self) {
        if !self.paint_queued {
            self.paint_queued = true;
            unsafe {
                let _ = PostMessageW(self.hwnd, WM_APP + 7, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn resize(&mut self, w: i32, h: i32) {
        let (w, h) = (w.max(1), h.max(1));
        if w == self.w && h == self.h {
            return;
        }
        self.w = w;
        self.h = h;
        if unsafe { IsWindowVisible(self.hwnd).as_bool() } {
            self.ensure_swap_size(w, h);
        }
    }

    fn dispatch(&mut self, ev: Event) -> Option<LRESULT> {
        let mut cx = Ctx {
            hwnd: self.hwnd,
            scale: self.scale,
            size_px: (self.w, self.h),
            visible: unsafe { IsWindowVisible(self.hwnd).as_bool() },
            redraw: false,
            ops: Vec::new(),
            result: None,
        };
        let is_mouse_move = matches!(ev, Event::MouseMove { .. });
        let is_tick = matches!(ev, Event::Tick { .. });
        self.view.event(&mut cx, &ev);
        if cx.redraw {
            if is_tick {
                self.render();
            } else if is_mouse_move {
                // Coalesce rapid mouse move bursts into a single paint (or let active animation tick paint).
                if !self.animating {
                    self.queue_render();
                }
            } else {
                self.queue_render();
            }
        }
        let res = cx.result;
        let hwnd = self.hwnd;
        let ops = std::mem::take(&mut cx.ops);
        // Apply ops last: they can send messages back into this window.
        let mut anim = None;
        for op in &ops {
            if let Op::Animate(on) = op {
                anim = Some(*on);
            }
        }
        if let Some(on) = anim {
            if on && !self.animating {
                self.animating = true;
                self.last_tick = Instant::now();
                crate::pacer::start(hwnd);
            } else if !on && self.animating {
                self.animating = false;
                crate::pacer::stop(hwnd);
            }
        }
        apply_ops(hwnd, ops);
        res
    }
}

/// Keep a non-topmost surface's glass backdrop (its owner) directly below it.
unsafe fn sync_owned_glass_zorder(hwnd: HWND) {
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOPMOST.0 == 0 && IsWindowVisible(hwnd).as_bool() {
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if owner.is_invalid() || !IsWindowVisible(owner).as_bool() {
                return;
            }
            // Desktop widget glass is pinned to HWND_BOTTOM by the widgets
            // module and its own window proc; moving it here only ping-pongs.
            if crate::glass::Glass::is_desktop_glass(owner) {
                return;
            }
            // Already directly below: nothing to do.
            if GetWindow(hwnd, GW_HWNDNEXT).ok() == Some(owner) {
                return;
            }
            let _ = SetWindowPos(owner, hwnd, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW);
        }
    }
}

fn apply_ops(hwnd: HWND, ops: Vec<Op>) {
    for op in ops {
        unsafe {
            match op {
                Op::Show { activate } => {
                    let _ = ShowWindow(hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
                    sync_owned_glass_zorder(hwnd);
                }
                Op::Hide => {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                Op::Bounds { x, y, w, h } => {
                    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                Op::SetTimer(id, ms) => {
                    SetTimer(hwnd, id, ms, None);
                }
                Op::KillTimer(id) => {
                    let _ = KillTimer(hwnd, id);
                }
                Op::Animate(_) => {}
                Op::Post(ev) => app::post(ev),
                Op::Foreground => {
                    // SetForegroundWindow alone is often refused (foreground lock);
                    // SwitchToThisWindow + BringWindowToTop make it stick.
                    SwitchToThisWindow(hwnd, true);
                    let _ = BringWindowToTop(hwnd);
                    let _ = SetForegroundWindow(hwnd);
                    sync_owned_glass_zorder(hwnd);
                }
                Op::Capture(on) => {
                    if on {
                        let _ = SetCapture(hwnd);
                    } else if GetCapture() == hwnd {
                        let _ = ReleaseCapture();
                    }
                }
            }
        }
    }
}

fn lparam_xy(lp: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lp.0 & 0xffff) as u16 as i16 as f32;
    let y = ((lp.0 >> 16) & 0xffff) as u16 as i16 as f32;
    (x / scale, y / scale)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Inner;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        app::unsubscribe(hwnd);
        crate::pacer::stop(hwnd);
        drop(Box::from_raw(ptr));
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let inner = &mut *ptr;
    let s = inner.scale;
    let ev = match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            inner.render();
            return LRESULT(0);
        }
        m if m == WM_APP + 7 => {
            // Coalesced repaints: skip a stale posted message whose paint already
            // ran (e.g. during a Tick). wparam 1 or a sent message always paints.
            if wp.0 == 0 && !inner.paint_queued && !InSendMessage().as_bool() {
                return LRESULT(0);
            }
            inner.render();
            return LRESULT(0);
        }
        WM_WINDOWPOSCHANGED => {
            if lp.0 != 0 {
                let wpos = &*(lp.0 as *const WINDOWPOS);
                if (wpos.flags.0 & SWP_NOZORDER.0) == 0 {
                    sync_owned_glass_zorder(hwnd);
                }
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_SHOWWINDOW => {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let is_activatable = ex & WS_EX_NOACTIVATE.0 == 0;
            let is_popup = is_activatable && ex & WS_EX_TOPMOST.0 != 0;
            if wp.0 != 0 {
                if is_popup {
                    ACTIVE_POPUP.store(hwnd.0 as isize, Ordering::Release);
                }
                // About to become visible: allocate the full swapchain and paint
                // synchronously so the first composed frame already has content.
                inner.ensure_swap_size(inner.w, inner.h);
                inner.render_inner();
            } else {
                if is_popup {
                    let _ = ACTIVE_POPUP.compare_exchange(hwnd.0 as isize, 0, Ordering::AcqRel, Ordering::Acquire);
                }
                // Explicitly hidden (lp == 0, not an owner minimize): release the
                // swapchain buffers down to 1x1 (~0 KB). gfx::trim_memory is a
                // throttled DXGI Trim only, no working-set eviction.
                if lp.0 == 0 {
                    inner.ensure_swap_size(1, 1);
                    if is_activatable {
                        gfx::trim_memory();
                    }
                }
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            let w = (lp.0 & 0xffff) as i32;
            let h = ((lp.0 >> 16) & 0xffff) as i32;
            inner.resize(w, h);
            Event::Resized
        }
        WM_DPICHANGED => {
            inner.scale = GetDpiForWindow(hwnd) as f32 / 96.0;
            Event::Resized
        }
        WM_MOUSEMOVE => {
            if !inner.tracking {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
                inner.tracking = true;
            }
            let (x, y) = lparam_xy(lp, s);
            Event::MouseMove { x, y }
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            Event::MouseLeave
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (x, y) = lparam_xy(lp, s);
            let button = match msg {
                WM_LBUTTONDOWN => Button::Left,
                WM_RBUTTONDOWN => Button::Right,
                _ => Button::Middle,
            };
            Event::MouseDown { x, y, button }
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = lparam_xy(lp, s);
            let button = match msg {
                WM_LBUTTONUP => Button::Left,
                WM_RBUTTONUP => Button::Right,
                _ => Button::Middle,
            };
            Event::MouseUp { x, y, button }
        }
        WM_MOUSEWHEEL => {
            // Wheel coordinates are screen-relative.
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let sx = (lp.0 & 0xffff) as u16 as i16 as i32 - r.left;
            let sy = ((lp.0 >> 16) & 0xffff) as u16 as i16 as i32 - r.top;
            let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16 as f32 / WHEEL_DELTA as f32;
            Event::Wheel { x: sx as f32 / s, y: sy as f32 / s, delta }
        }
        crate::pacer::WM_KAA_FRAME => {
            crate::pacer::frame_done(hwnd);
            if !inner.animating {
                return LRESULT(0);
            }
            let now = Instant::now();
            let dt = (now - inner.last_tick).as_secs_f32().min(0.05);
            inner.last_tick = now;
            Event::Tick { dt }
        }
        WM_TIMER if wp.0 == ANIM_TIMER => {
            let now = Instant::now();
            let dt = (now - inner.last_tick).as_secs_f32().min(0.05);
            inner.last_tick = now;
            Event::Tick { dt }
        }
        WM_TIMER => Event::Timer(wp.0),
        WM_ACTIVATE => {
            if (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                Event::Deactivated
            } else {
                Event::Raw { msg, wparam: wp.0, lparam: lp.0 }
            }
        }
        m if m == WM_KAA_APP => {
            let ev = &*(lp.0 as *const AppEvent);
            Event::App(ev.clone())
        }
        WM_MOUSEACTIVATE => {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if ex & WS_EX_NOACTIVATE.0 != 0 {
                return LRESULT(MA_NOACTIVATE as isize);
            }
            Event::Raw { msg, wparam: wp.0, lparam: lp.0 }
        }
        _ => Event::Raw { msg, wparam: wp.0, lparam: lp.0 },
    };
    let is_raw = matches!(ev, Event::Raw { .. });
    let res = inner.dispatch(ev);
    match res {
        Some(r) => r,
        None if is_raw || msg == WM_SIZE || msg == WM_ACTIVATE => DefWindowProcW(hwnd, msg, wp, lp),
        None => LRESULT(0),
    }
}
