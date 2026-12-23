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
    let cfg = config::load();
    // Remember the taskbar's original state so a crash or kill can put it back.
    // Only needed when kaa actually hides the taskbar.
    let taskbar_state = recovery::taskbar_state();
    let guards_taskbar = cfg.dock.enabled && cfg.dock.hide_taskbar;
    std::panic::set_hook(Box::new(move |info| {
        log::error(&format!("panic: {info}"));
        // Harmless when kaa never hid the taskbar, and covers a hide turned on live.
        recovery::restore_taskbar(taskbar_state);
    }));
    if guards_taskbar {
        recovery::spawn_guard(taskbar_state);
    }

    theme::sync_from_config(&cfg.appearance);
    gfx::init()?;
    app::init()?;

    let _widgets = match widgets::create(&cfg.widgets) {
        Ok(w) => Some(w),
        Err(e) => {
            log::error(&format!("widgets init failed: {e}"));
            None
        }
    };
    let bar = if cfg.bar.enabled { Some(bar::create(&cfg.bar)?) } else { None };
    let dock = if cfg.dock.enabled { dock::create(&cfg.dock)? } else { None };
    panels::create(cfg.bar.traffic_lights, cfg.bar.window_lights)?;

    // Live status sources & standalone Win-key -> Spotlight hook.
    sys::network::watch();
    sys::audio::watch();
    sys::media::init();
    sys::focus::refresh(app::post_status);
    sys::foreground::watch(app::post_status);
    sys::winkey::install();

    unsafe {
        let mut msg = MSG::default();
        // GetMessageW returns -1 on error; `as_bool()` would treat that as a message.
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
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
    recovery::disarm_guard();
    log::info("kaa exited cleanly");
    Ok(())
}
