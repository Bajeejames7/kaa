//! Drag and drop between Finder and other windows, through the Windows shell.
//!
//! - Dragging out: the selection becomes a shell data object (the same one File
//!   Explorer makes), started with `SHDoDragDrop`, so drops into Explorer, the
//!   desktop, mail, chat or browser upload boxes work and show the usual image.
//! - Dropping in: Finder registers an OLE drop target that forwards to the
//!   shell's own drop target of the folder under the pointer (a folder row, a
//!   sidebar place, or the open folder). The shell then decides copy or move,
//!   shows progress and conflict dialogs, and accepts virtual files from mail
//!   or browsers exactly as Explorer does.
//!
//! The drag loop runs from a private message-only window, never from inside the
//! Finder surface's own window procedure, so Finder can keep painting and
//! handling messages while a drag is in progress.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::core::{implement, w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, POINTL, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IDataObject, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY,
    DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_SFUIObject, CLSID_DragDropHelper, IDropTargetHelper, IShellItem, IShellItemArray,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, PostMessageW, RegisterClassW, SendMessageW, HWND_MESSAGE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WNDCLASSW,
};

/// Sent to the Finder window. wParam: `DND_HOVER` / `DND_LEAVE` / `DND_DROPPED` /
/// `DND_DRAG_DONE`; lParam: packed screen point for `DND_HOVER`.
pub const WM_FINDER_DND: u32 = WM_APP + 0x440;
pub const DND_LEAVE: usize = 0;
pub const DND_HOVER: usize = 1;
pub const DND_DROPPED: usize = 2;
pub const DND_DRAG_DONE: usize = 3;

const WM_RUN_DRAG: u32 = WM_APP + 0x441;

static HELPER: AtomicIsize = AtomicIsize::new(0);
static FINDER: AtomicIsize = AtomicIsize::new(0);
/// Paths waiting for the helper window to start the drag.
static PENDING: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);
/// Folder the current outgoing drag came from (a drop back into it does nothing).
static DRAG_FROM: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Where a drop at the last hover point lands, filled in by Finder on `DND_HOVER`.
static TARGET: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Finder answers a `DND_HOVER` by calling this with the folder under the pointer.
pub fn set_target(dir: Option<PathBuf>) {
    if let Ok(mut g) = TARGET.lock() {
        *g = dir;
    }
}

fn pack_pt(x: i32, y: i32) -> LPARAM {
    LPARAM(((x as u16 as u32) | ((y as u16 as u32) << 16)) as i32 as isize)
}

/// Unpack a `DND_HOVER` point (screen pixels).
pub fn unpack_pt(lp: isize) -> (i32, i32) {
    ((lp & 0xffff) as u16 as i16 as i32, ((lp >> 16) & 0xffff) as u16 as i16 as i32)
}

/// Make the Finder window accept drops. Call once, on the UI thread, after creating it.
pub fn register(finder: HWND) {
    unsafe {
        // Needed for RegisterDragDrop; harmless when COM is already initialised.
        let _ = OleInitialize(None);
        FINDER.store(finder.0 as isize, Ordering::Relaxed);
        ensure_helper();
        let target: IDropTarget = FinderDropTarget { state: RefCell::new(DropState::default()) }.into();
        let _ = RevokeDragDrop(finder);
        if let Err(e) = RegisterDragDrop(finder, &target) {
            crate::log::info(&format!("finder: RegisterDragDrop failed: {e}"));
        }
    }
}

/// Start dragging `paths` out of Finder. Returns at once; the drag runs from the
/// helper window's message.
pub fn start_drag(paths: Vec<PathBuf>, from_dir: PathBuf) {
    if paths.is_empty() {
        return;
    }
    let helper = HELPER.load(Ordering::Relaxed);
    if helper == 0 {
        return;
    }
    if let Ok(mut g) = PENDING.lock() {
        *g = Some(paths);
    }
    if let Ok(mut g) = DRAG_FROM.lock() {
        *g = Some(from_dir);
    }
    unsafe {
        let _ = PostMessageW(HWND(helper as *mut _), WM_RUN_DRAG, WPARAM(0), LPARAM(0));
    }
}

fn ensure_helper() {
    if HELPER.load(Ordering::Relaxed) != 0 {
        return;
    }
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let class = w!("kaa_finder_dnd");
        let wc = WNDCLASSW { lpfnWndProc: Some(helper_proc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        if let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinst,
            None,
        ) {
            HELPER.store(h.0 as isize, Ordering::Relaxed);
        }
    }
}

unsafe extern "system" fn helper_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_RUN_DRAG {
        let paths = PENDING.lock().ok().and_then(|mut g| g.take());
        if let Some(paths) = paths {
            run_drag(&paths);
        }
        if let Ok(mut g) = DRAG_FROM.lock() {
            *g = None;
        }
        let finder = FINDER.load(Ordering::Relaxed);
        if finder != 0 {
            SendMessageW(HWND(finder as *mut _), WM_FINDER_DND, WPARAM(DND_DRAG_DONE), LPARAM(0));
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Shell data object for the files, as File Explorer would make it.
fn data_object(paths: &[PathBuf]) -> Option<IDataObject> {
    unsafe {
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        for p in paths {
            let h = HSTRING::from(p.as_os_str());
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(&h, None, &mut pidl, 0, None).is_ok() && !pidl.is_null() {
                pidls.push(pidl);
            }
        }
        let result = if pidls.is_empty() {
            None
        } else {
            let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const ITEMIDLIST).collect();
            SHCreateShellItemArrayFromIDLists(&consts)
                .ok()
                .and_then(|arr: IShellItemArray| arr.BindToHandler::<_, IDataObject>(None, &BHID_DataObject).ok())
        };
        for p in pidls {
            CoTaskMemFree(Some(p as *const _));
        }
        result
    }
}

fn run_drag(paths: &[PathBuf]) {
    let Some(data) = data_object(paths) else { return };
    let finder = FINDER.load(Ordering::Relaxed);
    unsafe {
        // SHDoDragDrop supplies the drop source and Explorer's drag image.
        let _ = SHDoDragDrop(
            HWND(finder as *mut _),
            &data,
            None,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
        );
    }
}

// ---------------------------------------------------------------- drop target

#[derive(Default)]
struct DropState {
    data: Option<IDataObject>,
    /// Folder currently targeted and the shell's drop target for it.
    folder: Option<(PathBuf, IDropTarget)>,
    helper: Option<IDropTargetHelper>,
}

#[implement(IDropTarget)]
struct FinderDropTarget {
    state: RefCell<DropState>,
}

fn finder_hwnd() -> HWND {
    HWND(FINDER.load(Ordering::Relaxed) as *mut _)
}

fn same_dir(a: &PathBuf, b: &PathBuf) -> bool {
    a.as_os_str().to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.as_os_str().to_string_lossy().trim_end_matches('\\'))
}

fn shell_drop_target(dir: &PathBuf) -> Option<IDropTarget> {
    unsafe {
        let h = HSTRING::from(dir.as_os_str());
        let item: IShellItem = SHCreateItemFromParsingName(&h, None).ok()?;
        item.BindToHandler::<_, IDropTarget>(None, &BHID_SFUIObject).ok()
    }
}

impl FinderDropTarget {
    /// Ask Finder which folder is under `pt`, switching shell targets as needed,
    /// and let that target set the effect.
    fn retarget(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let mut st = self.state.borrow_mut();
        unsafe {
            SendMessageW(finder_hwnd(), WM_FINDER_DND, WPARAM(DND_HOVER), pack_pt(pt.x, pt.y));
        }
        let want = TARGET.lock().ok().and_then(|g| g.clone());
        // A drag that started in this very folder and is dropped back into it is a no-op.
        let from_here = match (&want, DRAG_FROM.lock().ok().and_then(|g| g.clone())) {
            (Some(w), Some(f)) => same_dir(w, &f),
            _ => false,
        };
        let changed = match (&st.folder, &want) {
            (Some((cur, _)), Some(w)) => !same_dir(cur, w),
            (None, None) => false,
            _ => true,
        };
        if changed {
            if let Some((_, old)) = st.folder.take() {
                unsafe {
                    let _ = old.DragLeave();
                }
            }
            if let (Some(dir), Some(data)) = (want.clone(), st.data.clone()) {
                if !from_here {
                    if let Some(dt) = shell_drop_target(&dir) {
                        let mut e = unsafe { *effect };
                        unsafe {
                            let _ = dt.DragEnter(&data, keys, *pt, &mut e);
                        }
                        st.folder = Some((dir, dt));
                    }
                }
            }
        }
        unsafe {
            match &st.folder {
                Some((_, dt)) if !from_here => {
                    let _ = dt.DragOver(keys, *pt, effect);
                }
                _ => *effect = DROPEFFECT_NONE,
            }
        }
        Ok(())
    }
}

impl IDropTarget_Impl for FinderDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        {
            let mut st = self.state.borrow_mut();
            st.data = pdataobj.cloned();
            st.folder = None;
            if st.helper.is_none() {
                st.helper = unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
            }
        }
        self.retarget(grfkeystate, pt, pdweffect)?;
        let st = self.state.borrow();
        if let (Some(h), Some(d)) = (&st.helper, &st.data) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = h.DragEnter(finder_hwnd(), d, &p, *pdweffect);
            }
        }
        Ok(())
    }

    fn DragOver(&self, grfkeystate: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> Result<()> {
        self.retarget(grfkeystate, pt, pdweffect)?;
        let st = self.state.borrow();
        if let Some(h) = &st.helper {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = h.DragOver(&p, *pdweffect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        let mut st = self.state.borrow_mut();
        if let Some((_, dt)) = st.folder.take() {
            unsafe {
                let _ = dt.DragLeave();
            }
        }
        if let Some(h) = &st.helper {
            unsafe {
                let _ = h.DragLeave();
            }
        }
        st.data = None;
        drop(st);
        unsafe {
            SendMessageW(finder_hwnd(), WM_FINDER_DND, WPARAM(DND_LEAVE), LPARAM(0));
        }
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.retarget(grfkeystate, pt, pdweffect)?;
        let (folder, helper) = {
            let mut st = self.state.borrow_mut();
            (st.folder.take(), st.helper.clone())
        };
        let p = POINT { x: pt.x, y: pt.y };
        unsafe {
            if let (Some(h), Some(d)) = (&helper, pdataobj) {
                let _ = h.Drop(d, &p, *pdweffect);
            }
            match (folder, pdataobj) {
                (Some((_, dt)), Some(d)) => {
                    let _ = dt.Drop(d, grfkeystate, *pt, pdweffect);
                }
                _ => *pdweffect = DROPEFFECT_NONE,
            }
            self.state.borrow_mut().data = None;
            SendMessageW(finder_hwnd(), WM_FINDER_DND, WPARAM(DND_DROPPED), LPARAM(0));
        }
        Ok(())
    }
}
