#![windows_subsystem = "windows"]
//! kaa — a tiny macOS-style shell for Windows 11.

mod anim;
mod app;
mod appbar;
mod bar;
mod config;
mod dock;
mod gfx;
mod glass;
mod log;
mod monitor;
mod pacer;
mod panels;
mod recovery;
mod surface;
mod sys;
mod theme;
mod widgets;

use windows::core::{w, Result};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, TranslateMessage, MSG};

fn main() -> Result<()> {
    // Helper modes: `--restore-taskbar`, `--guard <pid> <state>`.
    if recovery::handle_cli() {
        return Ok(());
    }

    unsafe {
        let _mutex = CreateMutexW(None, true, w!("Local\\kaa-shell-singleton"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    log::info(concat!("kaa ", env!("CARGO_PKG_VERSION"), " starting"));
    // Remember the taskbar's original state so a crash or kill can put it back.
    let taskbar_state = recovery::taskbar_state();
    std::panic::set_hook(Box::new(move |info| {
        log::error(&format!("panic: {info}"));
        recovery::restore_taskbar(taskbar_state);
    }));
    recovery::spawn_guard(taskbar_state);

    let cfg = config::load();
    gfx::init()?;
    app::init()?;

    let _widgets = if cfg.widgets.enabled {
        match widgets::create(&cfg.widgets) {
            Ok(w) => Some(w),
            Err(e) => {
                log::error(&format!("widgets init failed: {e}"));
                None
            }
        }
    } else {
        None
    };
    let bar = if cfg.bar.enabled { Some(bar::create(&cfg.bar)?) } else { None };
    let dock = if cfg.dock.enabled { dock::create(&cfg.dock)? } else { None };
    panels::create(cfg.bar.traffic_lights, cfg.bar.window_lights)?;

    // Live status sources & standalone Win-key -> Spotlight hook.
    sys::network::watch();
    sys::media::init();
    sys::foreground::watch(|| app::post(app::AppEvent::StatusChanged));
    sys::winkey::install();

    // Trim one-time startup pages & DXGI staging buffers once the UI settles.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(4));
        gfx::trim_memory();
    });

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    sys::winkey::uninstall();

    if let Some(d) = &dock {
        d.shutdown();
    }
    if let Some(b) = &bar {
        b.shutdown();
    }
    log::info("kaa exited cleanly");
    Ok(())
}
