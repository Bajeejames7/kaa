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
mod monitor;
mod panels;
mod surface;
mod sys;
mod theme;

use windows::core::{w, PCWSTR, Result};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, GetMessageW, ShowWindow, TranslateMessage, MSG, SW_SHOW,
};

fn main() -> Result<()> {
    // Safety net: if kaa ever panics, immediately restore the Windows taskbar.
    std::panic::set_hook(Box::new(|_| unsafe {
        if let Ok(tb) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            if !tb.is_invalid() {
                let _ = ShowWindow(tb, SW_SHOW);
            }
        }
    }));

    unsafe {
        let _mutex = CreateMutexW(None, true, w!("Local\\kaa-shell-singleton"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let cfg = config::load();
    gfx::init()?;
    app::init()?;

    let bar = if cfg.bar.enabled { Some(bar::create(&cfg.bar)?) } else { None };
    let dock = if cfg.dock.enabled { dock::create(&cfg.dock)? } else { None };
    panels::create()?;

    // Live status sources & standalone Win-key -> Spotlight hook.
    sys::network::watch();
    sys::media::init();
    sys::foreground::watch(|| app::post(app::AppEvent::StatusChanged));
    sys::winkey::install();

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
    Ok(())
}
