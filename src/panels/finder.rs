//! Native Rust macOS Tahoe 26 Crystal Liquid Glass **Finder**!
//!
//! Lightweight, zero-WebView2 macOS file browser built directly into `kaa`:
//! - Lazy `1×1` hidden swapchain + detached GPU glass brush when closed (~0 KB idle RAM!)
//! - Clears directory cache & trims working set automatically on close
//! - Translucent sidebar with Favorites (Home, Desktop, Documents, Downloads, Pictures,
//!   Music, Videos, Projects, Trash) & live Windows Drives with free space
//! - Toolbar with macOS traffic lights (Close + Expand), Back/Forward/Up navigation,
//!   List & Icon Grid view modes, Quick Look inspector toggle, New Folder, Instant Search
//! - Double-click to open folders or launch files, clickable macOS bottom Path Bar,
//!   Quick Look metadata pane (Open, Terminal, Copy Path, Explorer ↗, Move to Trash)

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::core::{w, HSTRING, PCWSTR, Result};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetLogicalDrives};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT,
    VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::{
    SHFileOperationW, ShellExecuteW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SW_SHOWNORMAL, WM_CHAR, WM_KEYDOWN};

use crate::anim::Spring;
use crate::app::AppEvent;
use crate::config;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::{apps, power};
use crate::theme;

pub const POPUP_NAME: &str = "finder";

const COMPACT_W: f32 = 860.0;
const COMPACT_H: f32 = 560.0;
const EXPAND_W: f32 = 1040.0;
const EXPAND_H: f32 = 660.0;
const WIN_R: f32 = 26.0;
const SIDEBAR_W: f32 = 194.0;
const TOOLBAR_H: f32 = 48.0;
const STATUS_H: f32 = 28.0;
const INSPECTOR_W: f32 = 212.0;
const LIST_HDR_H: f32 = 26.0;
const LIST_ROW_H: f32 = 30.0;
const MAX_ENTRIES: usize = 500;

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

#[derive(Clone)]
struct SidebarItem {
    label: String,
    icon: char,
    color: u32,
    path: PathBuf,
    is_shell_uri: bool,
    sub: String,
}

#[derive(Clone)]
struct FileItem {
    name: String,
    name_lower: String,
    path: PathBuf,
    is_dir: bool,
    size: u64,
    modified_secs: u64,
    kind: String,
    ext: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Hit {
    CloseDot,
    ExpandDot,
    NavBack,
    NavForward,
    NavUp,
    ViewList,
    ViewGrid,
    ToggleInspector,
    NewFolder,
    OpenExplorer,
    SearchBox,
    ClearSearch,
    SortName,
    SidebarFav(usize),
    SidebarDrive(usize),
    FileRow(usize),
    Crumb(usize),
    ActOpen,
    ActTerminal,
    ActCopyPath,
    ActReveal,
    ActTrash,
}

struct FinderView {
    glass: Glass,
    open_spring: Spring,
    expanded_win: bool,
    grid_view: bool,
    show_hidden: bool,
    show_inspector: bool,
    sort_asc: bool,

    current_dir: PathBuf,
    history: Vec<PathBuf>,
    history_idx: usize,

    favorites: Vec<SidebarItem>,
    drives: Vec<SidebarItem>,
    entries: Vec<FileItem>,
    filtered: Vec<usize>,
    free_space_str: String,

    search: String,
    search_focused: bool,
    selected: Option<usize>, // index into `filtered`
    scroll_y: f32,
    hover: Option<Hit>,
    win_drag: Option<(i32, i32, i32, i32)>,
    last_click: Option<(usize, Instant)>,
    status_flash: Option<(String, Instant)>,
}

pub fn create() -> Result<Surface> {
    let mon = monitor::primary();
    let s = mon.scale;
    let w_px = (COMPACT_W * s).round() as i32;
    let h_px = (COMPACT_H * s).round() as i32;
    let x = mon.rect.left + (mon.width() - w_px) / 2;
    let y = mon.rect.top + (mon.height() - h_px) / 2;

    let glass = Glass::create_liquid_window(GlassStyle::PANEL, WIN_R * s, x, y, w_px, h_px)?;
    let cfg = config::current().finder;
    let home = default_home();

    let view = FinderView {
        glass,
        open_spring: Spring::bouncy(0.0),
        expanded_win: false,
        grid_view: cfg.grid_view,
        show_hidden: cfg.show_hidden,
        show_inspector: true,
        sort_asc: true,
        current_dir: home.clone(),
        history: vec![home],
        history_idx: 0,
        favorites: Vec::new(),
        drives: Vec::new(),
        entries: Vec::new(),
        filtered: Vec::new(),
        free_space_str: String::new(),
        search: String::new(),
        search_focused: false,
        selected: None,
        scroll_y: 0.0,
        hover: None,
        win_drag: None,
        last_click: None,
        status_flash: None,
    };

    Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: false, activatable: true, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )
}

fn default_home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\"))
}

fn smart_user_folder(name: &str) -> PathBuf {
    let home = default_home();
    let od = home.join("OneDrive").join(name);
    if od.exists() { od } else { home.join(name) }
}

fn build_favorites() -> Vec<SidebarItem> {
    let home = default_home();
    let mut favs = vec![
        SidebarItem { label: "Home".into(), icon: '\u{E80F}', color: 0x1490FF, path: home.clone(), is_shell_uri: false, sub: String::new() },
        SidebarItem { label: "Desktop".into(), icon: '\u{E7F4}', color: 0x32ADE6, path: smart_user_folder("Desktop"), is_shell_uri: false, sub: String::new() },
        SidebarItem { label: "Downloads".into(), icon: '\u{E896}', color: 0x30D158, path: home.join("Downloads"), is_shell_uri: false, sub: String::new() },
        SidebarItem { label: "Documents".into(), icon: '\u{E8A5}', color: 0x5E5CE6, path: smart_user_folder("Documents"), is_shell_uri: false, sub: String::new() },
        SidebarItem { label: "Pictures".into(), icon: '\u{EB9F}', color: 0xFF9F0A, path: smart_user_folder("Pictures"), is_shell_uri: false, sub: String::new() },
        SidebarItem { label: "Music".into(), icon: '\u{EC4F}', color: 0xFF375F, path: home.join("Music"), is_shell_uri: false, sub: String::new() },
        SidebarItem { label: "Videos".into(), icon: '\u{E714}', color: 0xBF5AF2, path: home.join("Videos"), is_shell_uri: false, sub: String::new() },
    ];
    let proj = home.join("Projects");
    if proj.exists() {
        favs.push(SidebarItem { label: "Projects".into(), icon: '\u{E943}', color: 0x40E2FF, path: proj, is_shell_uri: false, sub: String::new() });
    }
    favs.push(SidebarItem {
        label: "Recycle Bin".into(),
        icon: '\u{E74D}',
        color: 0xFF4B40,
        path: PathBuf::from("shell:RecycleBinFolder"),
        is_shell_uri: true,
        sub: String::new(),
    });
    favs
}

fn build_drives() -> Vec<SidebarItem> {
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if (mask & (1 << i)) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root_str = format!("{letter}:\\");
        let wide = HSTRING::from(&root_str);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(&wide, Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() };
        let sub = if ok && total > 0 {
            let gb = 1024.0 * 1024.0 * 1024.0;
            format!("{:.0} GB free", free as f64 / gb)
        } else {
            String::new()
        };
        let label = if letter == 'C' { "Local Disk (C:)".into() } else { format!("Drive ({letter}:)") };
        out.push(SidebarItem {
            label,
            icon: '\u{EDA2}',
            color: if letter == 'C' { 0x8E8E93 } else { 0xFF9F0A },
            path: PathBuf::from(root_str),
            is_shell_uri: false,
            sub,
        });
    }
    out
}

fn free_space_for(path: &Path) -> String {
    let root = path
        .to_string_lossy()
        .chars()
        .take(3)
        .collect::<String>();
    let wide = HSTRING::from(&root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(&wide, Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() } && total > 0 {
        let gb = 1024.0 * 1024.0 * 1024.0;
        format!("{:.1} GB available", free as f64 / gb)
    } else {
        String::new()
    }
}

fn file_kind_and_style(is_dir: bool, ext: &str) -> (&'static str, char, u32) {
    if is_dir {
        return ("Folder", '\u{E8B7}', 0x1E87F0);
    }
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" => ("Image", '\u{EB9F}', 0xBF5AF2),
        "mp4" | "mkv" | "mov" | "avi" | "webm" => ("Video", '\u{E714}', 0xFF375F),
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" => ("Audio", '\u{EC4F}', 0xFF4B40),
        "pdf" => ("PDF Document", '\u{EA90}', 0xFF453A),
        "doc" | "docx" | "rtf" | "odt" => ("Document", '\u{E8A5}', 0x1490FF),
        "xls" | "xlsx" | "csv" => ("Spreadsheet", '\u{E9F9}', 0x30D158),
        "ppt" | "pptx" => ("Presentation", '\u{E8A1}', 0xFF9F0A),
        "zip" | "rar" | "7z" | "tar" | "gz" => ("Archive", '\u{F012}', 0xFFD60A),
        "rs" | "py" | "js" | "ts" | "tsx" | "html" | "css" | "json" | "toml" | "yaml" | "yml" | "c" | "cpp" | "h" | "ps1" | "sh" | "md" => {
            ("Source Code", '\u{E943}', 0x32ADE6)
        }
        "exe" | "msi" | "lnk" | "bat" | "cmd" => ("Application", '\u{E756}', 0x2CE660),
        "apk" => ("Android Package", '\u{E8EA}', 0x30D158),
        "txt" | "log" | "ini" => ("Plain Text", '\u{E8A5}', 0x8E8E93),
        _ => ("File", '\u{E7C3}', 0x8E8E93),
    }
}

fn fmt_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn fmt_rel_date(epoch_secs: u64) -> String {
    if epoch_secs == 0 {
        return "—".into();
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(epoch_secs);
    let diff = now.saturating_sub(epoch_secs);
    if diff < 60 {
        "Just now".into()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else if diff < 86_400 * 7 {
        format!("{}d ago", diff / 86_400)
    } else {
        let days = epoch_secs / 86_400;
        let (y, m, d) = civil_from_days(days as i64);
        const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        format!("{} {}, {}", MON[(m as usize).saturating_sub(1).min(11)], d, y)
    }
}

/// Howard Hinnant's civil-from-days algorithm (zero external crate needed).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn copy_text_to_clipboard(text: &str) {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::core::s;
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        type GlobalAllocFn = unsafe extern "system" fn(u32, usize) -> isize;
        type GlobalLockFn = unsafe extern "system" fn(isize) -> *mut u8;
        type GlobalUnlockFn = unsafe extern "system" fn(isize) -> i32;
        type OpenClipFn = unsafe extern "system" fn(HWND) -> i32;
        type EmptyClipFn = unsafe extern "system" fn() -> i32;
        type SetClipFn = unsafe extern "system" fn(u32, isize) -> isize;
        type CloseClipFn = unsafe extern "system" fn() -> i32;

        let Ok(k32) = GetModuleHandleW(w!("kernel32.dll")) else { return };
        let Ok(u32_mod) = GetModuleHandleW(w!("user32.dll")) else { return };
        let (Some(ga), Some(gl), Some(gu)) = (
            GetProcAddress(k32, s!("GlobalAlloc")),
            GetProcAddress(k32, s!("GlobalLock")),
            GetProcAddress(k32, s!("GlobalUnlock")),
        ) else { return };
        let (Some(oc), Some(ec), Some(sc), Some(cc)) = (
            GetProcAddress(u32_mod, s!("OpenClipboard")),
            GetProcAddress(u32_mod, s!("EmptyClipboard")),
            GetProcAddress(u32_mod, s!("SetClipboardData")),
            GetProcAddress(u32_mod, s!("CloseClipboard")),
        ) else { return };

        let global_alloc: GlobalAllocFn = std::mem::transmute(ga);
        let global_lock: GlobalLockFn = std::mem::transmute(gl);
        let global_unlock: GlobalUnlockFn = std::mem::transmute(gu);
        let open_clip: OpenClipFn = std::mem::transmute(oc);
        let empty_clip: EmptyClipFn = std::mem::transmute(ec);
        let set_clip: SetClipFn = std::mem::transmute(sc);
        let close_clip: CloseClipFn = std::mem::transmute(cc);

        if open_clip(HWND::default()) == 0 {
            return;
        }
        let _ = empty_clip();
        let hmem = global_alloc(0x0002, bytes); // GMEM_MOVEABLE
        if hmem != 0 {
            let ptr = global_lock(hmem);
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr, bytes);
                let _ = global_unlock(hmem);
                let _ = set_clip(13, hmem); // CF_UNICODETEXT
            }
        }
        let _ = close_clip();
    }
}

fn move_to_recycle_bin(path: &Path) -> bool {
    let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide.push(0);
    wide.push(0); // double-null terminated required by SHFileOperationW
    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT).0 as u16,
        fAnyOperationsAborted: false.into(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    unsafe { SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() }
}

fn draw_macos_folder(p: &mut Painter, r: Rect, alpha: f32) {
    let tab_w = r.w * 0.42;
    let tab_h = r.h * 0.16;
    let body_y = r.y + r.h * 0.18;
    let body_h = r.h * 0.72;
    let rad = (r.w * 0.14).max(2.5);

    p.fill_rrect(
        Rect::new(r.x + r.w * 0.04, r.y + r.h * 0.10, tab_w, tab_h + rad),
        rad * 0.8,
        Color::hex(0x3AA0F5).alpha(alpha),
    );
    let body = Rect::new(r.x + r.w * 0.04, body_y, r.w * 0.92, body_h);
    p.fill_rrect_grad(
        body,
        rad,
        (body.x, body.y),
        (body.x, body.bottom()),
        &[(0.0, Color::hex(0x64C7FF).alpha(alpha)), (1.0, Color::hex(0x1E87F0).alpha(alpha))],
    );
    p.stroke_rrect(body, rad, 0.85, Color::WHITE.alpha(0.32 * alpha));
}

fn draw_file_icon(p: &mut Painter, item: &FileItem, r: Rect, alpha: f32) {
    if item.is_dir {
        draw_macos_folder(p, r, alpha);
        return;
    }
    let (_, glyph, hex) = file_kind_and_style(false, &item.ext);
    let col = Color::hex(hex);
    let rad = (r.w * 0.22).max(4.0);
    p.fill_rrect_grad(
        r,
        rad,
        (r.x, r.y),
        (r.x, r.bottom()),
        &[(0.0, col.lerp(Color::WHITE, 0.22).alpha(0.92 * alpha)), (1.0, col.alpha(0.90 * alpha))],
    );
    p.stroke_rrect(r, rad, 0.8, Color::WHITE.alpha(0.30 * alpha));
    p.icon(glyph, r, (r.w * 0.50).clamp(11.0, 34.0), Color::WHITE.alpha(alpha));
}

impl FinderView {
    fn win_size(&self) -> (f32, f32) {
        if self.expanded_win { (EXPAND_W, EXPAND_H) } else { (COMPACT_W, COMPACT_H) }
    }

    fn main_area(&self, w: f32, h: f32) -> Rect {
        let insp = if self.show_inspector { INSPECTOR_W } else { 0.0 };
        Rect::new(SIDEBAR_W, TOOLBAR_H, (w - SIDEBAR_W - insp).max(160.0), (h - TOOLBAR_H - STATUS_H).max(120.0))
    }

    fn inspector_area(&self, w: f32, h: f32) -> Rect {
        Rect::new(w - INSPECTOR_W, TOOLBAR_H, INSPECTOR_W, (h - TOOLBAR_H - STATUS_H).max(120.0))
    }

    fn load_dir(&mut self, dir: PathBuf, push_history: bool) {
        let target = if dir.exists() && dir.is_dir() { dir } else { default_home() };
        self.current_dir = target.clone();
        if push_history {
            if self.history.get(self.history_idx) != Some(&target) {
                self.history.truncate(self.history_idx + 1);
                self.history.push(target.clone());
                if self.history.len() > 24 {
                    self.history.remove(0);
                }
                self.history_idx = self.history.len().saturating_sub(1);
            }
        }
        self.search.clear();
        self.search_focused = false;
        self.scroll_y = 0.0;
        self.selected = None;
        self.entries.clear();

        if let Ok(rd) = std::fs::read_dir(&target) {
            for entry in rd.flatten().take(MAX_ENTRIES) {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                let Ok(meta) = entry.metadata() else { continue };
                let attrs = meta.file_attributes();
                if !self.show_hidden
                    && ((attrs & FILE_ATTRIBUTE_HIDDEN) != 0
                        || (attrs & FILE_ATTRIBUTE_SYSTEM) != 0
                        || name.starts_with('.'))
                {
                    continue;
                }
                let is_dir = meta.is_dir();
                let ext = if is_dir {
                    String::new()
                } else {
                    path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase()
                };
                let (kind, _, _) = file_kind_and_style(is_dir, &ext);
                let modified_secs = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                self.entries.push(FileItem {
                    name_lower: name.to_ascii_lowercase(),
                    name,
                    path,
                    is_dir,
                    size: if is_dir { 0 } else { meta.len() },
                    modified_secs,
                    kind: kind.to_string(),
                    ext,
                });
            }
        }
        self.free_space_str = free_space_for(&target);
        self.sort_and_filter();
    }

    fn sort_and_filter(&mut self) {
        let asc = self.sort_asc;
        self.entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                if asc {
                    a.name_lower.cmp(&b.name_lower)
                } else {
                    b.name_lower.cmp(&a.name_lower)
                }
            })
        });
        let q = self.search.trim().to_ascii_lowercase();
        self.filtered = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| q.is_empty() || e.name_lower.contains(&q) || e.kind.to_ascii_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();
        if let Some(sel) = self.selected {
            if sel >= self.filtered.len() {
                self.selected = self.filtered.len().checked_sub(1);
            }
        }
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll());
    }

    fn grid_cols(&self, main_w: f32) -> usize {
        ((main_w - 20.0) / 112.0).floor().clamp(3.0, 7.0) as usize
    }

    fn content_height(&self) -> f32 {
        let (w, h) = self.win_size();
        let main = self.main_area(w, h);
        if self.grid_view {
            let cols = self.grid_cols(main.w);
            let rows = (self.filtered.len() + cols - 1) / cols;
            (rows as f32) * 104.0 + 16.0
        } else {
            self.filtered.len() as f32 * LIST_ROW_H + 8.0
        }
    }

    fn viewport_height(&self) -> f32 {
        let (w, h) = self.win_size();
        let main = self.main_area(w, h);
        if self.grid_view { main.h } else { (main.h - LIST_HDR_H).max(40.0) }
    }

    fn max_scroll(&self) -> f32 {
        (self.content_height() - self.viewport_height()).max(0.0)
    }

    fn breadcrumbs(&self) -> Vec<(String, PathBuf)> {
        let mut out = Vec::new();
        let mut acc = PathBuf::new();
        for comp in self.current_dir.components() {
            acc.push(comp.as_os_str());
            let raw = comp.as_os_str().to_string_lossy().to_string();
            let clean = raw.trim_end_matches('\\');
            if !clean.is_empty() {
                out.push((clean.to_string(), acc.clone()));
            }
        }
        out
    }

    fn open_at(&mut self, cx: &mut Ctx, path: Option<PathBuf>) {
        let already_visible = cx.is_visible();
        let cfg = config::current().finder;
        self.grid_view = cfg.grid_view;
        self.show_hidden = cfg.show_hidden;
        if !already_visible || path.is_some() {
            self.favorites = build_favorites();
            self.drives = build_drives();
            let dir = path.unwrap_or_else(|| {
                if self.current_dir.exists() { self.current_dir.clone() } else { default_home() }
            });
            self.load_dir(dir, true);
        }

        self.hover = None;
        self.win_drag = None;
        self.last_click = None;
        if already_visible {
            self.glass.raise();
            cx.focus();
            cx.invalidate();
            return;
        }

        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);

        self.sync_window_bounds(cx);
        self.glass.set_opacity(1.0);
        self.glass.show();
        self.glass.raise();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
    }

    fn sync_window_bounds(&self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let s = mon.scale;
        let (ww, wh) = self.win_size();
        let w_px = (ww * s).round() as i32;
        let h_px = (wh * s).round() as i32;
        let x = mon.rect.left + (mon.width() - w_px) / 2;
        let y = mon.rect.top + (mon.height() - h_px) / 2;
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.hover = None;
        if self.win_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.search_focused = false;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
        // Drop entries & sidebar lists when closed so Finder uses ~0 KB RAM while hidden!
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.filtered.clear();
        self.filtered.shrink_to_fit();
    }

    fn selected_item(&self) -> Option<&FileItem> {
        let fidx = self.selected?;
        let eidx = *self.filtered.get(fidx)?;
        self.entries.get(eidx)
    }

    fn activate_filtered(&mut self, cx: &mut Ctx, fidx: usize) {
        let Some(&eidx) = self.filtered.get(fidx) else { return };
        let Some(item) = self.entries.get(eidx).cloned() else { return };
        if item.is_dir {
            self.load_dir(item.path, true);
            cx.invalidate();
        } else {
            let p = item.path.to_string_lossy().into_owned();
            std::thread::spawn(move || unsafe {
                let h = HSTRING::from(p);
                let _ = ShellExecuteW(None, w!("open"), &h, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            });
            self.close(cx);
        }
    }

    fn create_new_folder(&mut self, cx: &mut Ctx) {
        let mut name = "New Folder".to_string();
        let mut candidate = self.current_dir.join(&name);
        let mut n = 2u32;
        while candidate.exists() && n < 100 {
            name = format!("New Folder ({n})");
            candidate = self.current_dir.join(&name);
            n += 1;
        }
        if std::fs::create_dir(&candidate).is_ok() {
            let dir = self.current_dir.clone();
            self.load_dir(dir, false);
            if let Some(pos) = self.filtered.iter().position(|&ei| self.entries[ei].path == candidate) {
                self.selected = Some(pos);
            }
            self.status_flash = Some((format!("Created {name}"), Instant::now()));
            cx.invalidate();
        }
    }

    fn hit_rects(&self, w: f32, h: f32) -> Vec<(Hit, Rect)> {
        let mut out = Vec::new();

        // Traffic lights
        out.push((Hit::CloseDot, Rect::new(14.0, 14.0, 16.0, 16.0)));
        out.push((Hit::ExpandDot, Rect::new(54.0, 14.0, 16.0, 16.0)));

        // Toolbar buttons
        let nav_x = SIDEBAR_W + 12.0;
        out.push((Hit::NavBack, Rect::new(nav_x, 10.0, 28.0, 28.0)));
        out.push((Hit::NavForward, Rect::new(nav_x + 30.0, 10.0, 28.0, 28.0)));
        out.push((Hit::NavUp, Rect::new(nav_x + 62.0, 10.0, 28.0, 28.0)));

        // Right toolbar controls
        let search_w = 162.0;
        let search_r = Rect::new(w - search_w - 14.0, 11.0, search_w, 26.0);
        if !self.search.is_empty() {
            out.push((Hit::ClearSearch, Rect::new(search_r.right() - 22.0, search_r.y, 22.0, search_r.h)));
        }
        out.push((Hit::SearchBox, search_r));

        let exp_r = Rect::new(search_r.x - 34.0, 11.0, 28.0, 26.0);
        let newf_r = Rect::new(exp_r.x - 32.0, 11.0, 28.0, 26.0);
        let insp_r = Rect::new(newf_r.x - 32.0, 11.0, 28.0, 26.0);
        let grid_r = Rect::new(insp_r.x - 34.0, 11.0, 28.0, 26.0);
        let list_r = Rect::new(grid_r.x - 28.0, 11.0, 28.0, 26.0);
        out.push((Hit::OpenExplorer, exp_r));
        out.push((Hit::NewFolder, newf_r));
        out.push((Hit::ToggleInspector, insp_r));
        out.push((Hit::ViewGrid, grid_r));
        out.push((Hit::ViewList, list_r));

        // Sidebar Favorites + Drives
        let mut sy = TOOLBAR_H + 22.0;
        for i in 0..self.favorites.len() {
            out.push((Hit::SidebarFav(i), Rect::new(10.0, sy, SIDEBAR_W - 20.0, 28.0)));
            sy += 30.0;
        }
        sy += 24.0;
        for i in 0..self.drives.len() {
            if sy + 30.0 <= h - 10.0 {
                out.push((Hit::SidebarDrive(i), Rect::new(10.0, sy, SIDEBAR_W - 20.0, 32.0)));
            }
            sy += 34.0;
        }

        // Main file area
        let main = self.main_area(w, h);
        if self.grid_view {
            let cols = self.grid_cols(main.w);
            let cell_w = (main.w - 20.0) / cols as f32;
            let cell_h = 104.0;
            for fidx in 0..self.filtered.len() {
                let col = (fidx % cols) as f32;
                let row = (fidx / cols) as f32;
                let y = main.y + 8.0 + row * cell_h - self.scroll_y;
                if y + cell_h < main.y || y > main.bottom() {
                    continue;
                }
                let r = Rect::new(main.x + 10.0 + col * cell_w + 4.0, y, cell_w - 8.0, cell_h - 6.0);
                out.push((Hit::FileRow(fidx), r));
            }
        } else {
            out.push((Hit::SortName, Rect::new(main.x + 8.0, main.y, main.w - 16.0, LIST_HDR_H)));
            let list_top = main.y + LIST_HDR_H;
            let first = (self.scroll_y / LIST_ROW_H).floor().max(0.0) as usize;
            let visible = ((main.h / LIST_ROW_H).ceil() as usize) + 2;
            for fidx in first..(first + visible).min(self.filtered.len()) {
                let y = list_top + fidx as f32 * LIST_ROW_H - self.scroll_y;
                if y + LIST_ROW_H < list_top || y > main.bottom() {
                    continue;
                }
                out.push((Hit::FileRow(fidx), Rect::new(main.x + 8.0, y, main.w - 16.0, LIST_ROW_H - 2.0)));
            }
        }

        // Right Quick Look Inspector action buttons
        if self.show_inspector && self.selected_item().is_some() {
            let insp = self.inspector_area(w, h);
            let bx = insp.x + 14.0;
            let bw = insp.w - 28.0;
            let mut by = insp.bottom() - 166.0;
            for hit in [Hit::ActOpen, Hit::ActTerminal, Hit::ActCopyPath, Hit::ActReveal, Hit::ActTrash] {
                out.push((hit, Rect::new(bx, by, bw, 28.0)));
                by += 32.0;
            }
        }

        // Bottom path breadcrumbs
        let crumbs = self.breadcrumbs();
        let mut cx_b = SIDEBAR_W + 12.0;
        let by = h - STATUS_H;
        for (i, (lbl, _)) in crumbs.iter().enumerate() {
            let (tw, _) = gfx::measure(lbl, Font::display_medium(11.0));
            let bw = tw + 12.0;
            if cx_b + bw < w - 180.0 {
                out.push((Hit::Crumb(i), Rect::new(cx_b, by + 3.0, bw, STATUS_H - 6.0)));
            }
            cx_b += bw + 12.0;
        }

        out
    }

    fn hit_test(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Hit> {
        for (hit, r) in self.hit_rects(w, h) {
            if r.contains(x, y) {
                return Some(hit);
            }
        }
        None
    }
}

impl View for FinderView {
    fn paint(&mut self, p: &mut Painter) {
        let (w, h) = (p.width, p.height);
        let t = self.open_spring.value.clamp(0.0, 1.0);
        let dy = (1.0 - t) * -10.0;

        let dark = theme::is_dark();
        let accent = theme::accent();
        let ink = theme::text().mul_alpha(t);
        let sub = theme::subtext().mul_alpha(t);
        let dim = theme::subtext_dim().mul_alpha(t);
        let muted = theme::muted().mul_alpha(t);
        let div_c = theme::divider().mul_alpha(t);
        let idle = theme::pill_idle().mul_alpha(t);
        let hov_c = theme::hover_fill().mul_alpha(t);

        // Main Liquid Glass Finder window
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), WIN_R, t, 0.40);

        // Left sidebar frosted tint + top toolbar hairline + bottom status hairline
        let sb_bg = if dark { Color::BLACK.alpha(0.18 * t) } else { Color::WHITE.alpha(0.32 * t) };
        if p.push_rrect_clip(Rect::new(0.0, 0.0, w, h), WIN_R) {
            p.fill_rect(Rect::new(0.0, 0.0, SIDEBAR_W, h), sb_bg);
            p.pop_rrect_clip();
        }
        p.line(SIDEBAR_W, 8.0, SIDEBAR_W, h - 8.0, 0.85, div_c);
        p.line(SIDEBAR_W, TOOLBAR_H + dy, w - 8.0, TOOLBAR_H + dy, 0.8, div_c);
        p.line(SIDEBAR_W, h - STATUS_H + dy, w - 8.0, h - STATUS_H + dy, 0.8, div_c);

        // Top-left macOS Traffic Lights (Red Close + Green Expand)
        let cy = 22.0 + dy;
        p.fill_circle(22.0, cy, 6.0, Color::hex(0xFF5F57).alpha(t));
        p.stroke_circle(22.0, cy, 5.7, 0.75, Color::hex(0xE0443E).alpha(0.85 * t));
        if self.hover == Some(Hit::CloseDot) {
            p.line(19.4, cy - 2.6, 24.6, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
            p.line(24.6, cy - 2.6, 19.4, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
        }
        p.fill_circle(42.0, cy, 6.0, idle);
        p.fill_circle(62.0, cy, 6.0, Color::hex(0x28C840).alpha(t));
        p.stroke_circle(62.0, cy, 5.7, 0.75, Color::hex(0x1AAB29).alpha(0.85 * t));
        if self.hover == Some(Hit::ExpandDot) {
            p.line(59.2, cy, 64.8, cy, 1.3, Color::hex(0x004D0F).alpha(t));
            p.line(62.0, cy - 2.8, 62.0, cy + 2.8, 1.3, Color::hex(0x004D0F).alpha(t));
        }

        // Toolbar: Back / Forward / Up + Folder Title
        let nav_x = SIDEBAR_W + 12.0;
        let can_back = self.history_idx > 0;
        let can_fwd = self.history_idx + 1 < self.history.len();
        let can_up = self.current_dir.parent().is_some();
        for (hit, r, glyph, enabled) in [
            (Hit::NavBack, Rect::new(nav_x, 10.0 + dy, 28.0, 28.0), '\u{E76B}', can_back),
            (Hit::NavForward, Rect::new(nav_x + 30.0, 10.0 + dy, 28.0, 28.0), '\u{E76C}', can_fwd),
            (Hit::NavUp, Rect::new(nav_x + 62.0, 10.0 + dy, 28.0, 28.0), '\u{E74A}', can_up),
        ] {
            if enabled && self.hover == Some(hit) {
                p.fill_rrect(r, 8.0, hov_c);
            }
            p.icon(glyph, r, 11.5, if enabled { ink } else { muted.mul_alpha(0.45) });
        }

        let dir_title = self
            .current_dir
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.current_dir.to_string_lossy().into_owned());
        let search_w = 162.0;
        let search_r = Rect::new(w - search_w - 14.0, 11.0 + dy, search_w, 26.0);
        let exp_r = Rect::new(search_r.x - 34.0, 11.0 + dy, 28.0, 26.0);
        let newf_r = Rect::new(exp_r.x - 32.0, 11.0 + dy, 28.0, 26.0);
        let insp_r = Rect::new(newf_r.x - 32.0, 11.0 + dy, 28.0, 26.0);
        let grid_r = Rect::new(insp_r.x - 34.0, 11.0 + dy, 28.0, 26.0);
        let list_r = Rect::new(grid_r.x - 28.0, 11.0 + dy, 28.0, 26.0);

        let title_x = nav_x + 98.0;
        let title_r = Rect::new(title_x, 10.0 + dy, (list_r.x - title_x - 10.0).max(40.0), 28.0);
        p.push_clip(title_r);
        p.text(&dir_title, title_r, Font::display_semibold(15.0), ink, Align::Left);
        p.pop_clip();

        // Segmented List / Grid toggle
        let seg_bg = Rect::new(list_r.x, list_r.y, 56.0, 26.0);
        p.fill_rrect(seg_bg, 8.0, idle);
        for (hit, r, glyph, active) in [
            (Hit::ViewList, list_r, '\u{E8FD}', !self.grid_view),
            (Hit::ViewGrid, grid_r, '\u{F0E2}', self.grid_view),
        ] {
            if active {
                p.fill_rrect(r.inset(1.5), 6.5, accent.alpha(0.90 * t));
            } else if self.hover == Some(hit) {
                p.fill_rrect(r.inset(1.5), 6.5, hov_c);
            }
            p.icon(glyph, r, 12.0, if active { Color::WHITE.alpha(t) } else { sub });
        }

        // Inspector, New Folder, Open in Windows Explorer buttons
        for (hit, r, glyph, active) in [
            (Hit::ToggleInspector, insp_r, '\u{E7B3}', self.show_inspector),
            (Hit::NewFolder, newf_r, '\u{E8F4}', false),
            (Hit::OpenExplorer, exp_r, '\u{E8A7}', false),
        ] {
            if active {
                p.fill_rrect(r, 8.0, accent.alpha(0.24 * t));
                p.stroke_rrect(r, 8.0, 0.75, accent.alpha(0.55 * t));
            } else if self.hover == Some(hit) {
                p.fill_rrect(r, 8.0, hov_c);
            } else {
                p.fill_rrect(r, 8.0, idle);
            }
            p.icon(glyph, r, 12.5, if active { accent.alpha(t) } else { sub });
        }

        // Instant Search Box
        p.fill_rrect(search_r, 13.0, theme::trough_fill().mul_alpha(t));
        p.stroke_rrect(
            search_r,
            13.0,
            if self.search_focused { 1.2 } else { 0.8 },
            if self.search_focused { accent.alpha(0.85 * t) } else { theme::trough_border().mul_alpha(t) },
        );
        p.draw_macos_search_icon(search_r.x + 14.0, search_r.cy(), muted);
        let st_r = Rect::new(search_r.x + 26.0, search_r.y, search_r.w - 46.0, search_r.h);
        p.push_clip(st_r);
        if self.search.is_empty() {
            p.text("Filter folder…", st_r, Font::ui(11.5), muted, Align::Left);
        } else {
            let disp = if self.search_focused { format!("{}|", self.search) } else { self.search.clone() };
            p.text(&disp, st_r, Font::ui(11.5), ink, Align::Left);
        }
        p.pop_clip();
        if !self.search.is_empty() {
            p.icon('\u{E711}', Rect::new(search_r.right() - 22.0, search_r.y, 20.0, search_r.h), 9.0, muted);
        }

        // -------------------------------------------------------- Left Sidebar
        p.text("FAVORITES", Rect::new(16.0, TOOLBAR_H + 4.0 + dy, 120.0, 16.0), Font::display_semibold(9.5), muted, Align::Left);
        let mut sy = TOOLBAR_H + 22.0 + dy;
        for (i, fav) in self.favorites.iter().enumerate() {
            let r = Rect::new(10.0, sy, SIDEBAR_W - 20.0, 28.0);
            let active = !fav.is_shell_uri && self.current_dir == fav.path;
            let hov = self.hover == Some(Hit::SidebarFav(i));
            if active {
                p.fill_rrect(r, 8.0, accent.alpha(0.86 * t));
            } else if hov {
                p.fill_rrect(r, 8.0, hov_c);
            }
            p.icon(
                fav.icon,
                Rect::new(r.x + 6.0, r.y, 20.0, r.h),
                13.0,
                if active { Color::WHITE.alpha(t) } else { Color::hex(fav.color).alpha(t) },
            );
            p.text(
                &fav.label,
                Rect::new(r.x + 30.0, r.y, r.w - 36.0, r.h),
                if active { Font::display_semibold(12.0) } else { Font::display_medium(12.0) },
                if active { Color::WHITE.alpha(t) } else { ink },
                Align::Left,
            );
            sy += 30.0;
        }

        sy += 8.0;
        p.text("LOCATIONS", Rect::new(16.0, sy, 120.0, 16.0), Font::display_semibold(9.5), muted, Align::Left);
        sy += 16.0;
        for (i, drv) in self.drives.iter().enumerate() {
            if sy + 30.0 > h - 8.0 {
                break;
            }
            let r = Rect::new(10.0, sy, SIDEBAR_W - 20.0, 32.0);
            let active = self.current_dir == drv.path;
            let hov = self.hover == Some(Hit::SidebarDrive(i));
            if active {
                p.fill_rrect(r, 8.0, accent.alpha(0.86 * t));
            } else if hov {
                p.fill_rrect(r, 8.0, hov_c);
            }
            p.icon(drv.icon, Rect::new(r.x + 6.0, r.y, 20.0, r.h), 13.0, if active { Color::WHITE.alpha(t) } else { sub });
            p.text(&drv.label, Rect::new(r.x + 30.0, r.y + 2.0, r.w - 36.0, 15.0), Font::display_medium(11.5), if active { Color::WHITE.alpha(t) } else { ink }, Align::Left);
            if !drv.sub.is_empty() {
                p.text(&drv.sub, Rect::new(r.x + 30.0, r.y + 16.0, r.w - 36.0, 13.0), Font::ui(9.5), if active { Color::WHITE.alpha(0.82 * t) } else { muted }, Align::Left);
            }
            sy += 34.0;
        }

        // -------------------------------------------------------- Main File Pane
        let main = self.main_area(w, h);
        let main_s = Rect::new(main.x, main.y + dy, main.w, main.h);

        if self.filtered.is_empty() {
            let msg = if self.search.is_empty() { "This folder is empty" } else { "No matching items" };
            p.text(msg, main_s, Font::display_medium(13.5), muted, Align::Center);
        } else if self.grid_view {
            p.push_clip(main_s);
            let cols = self.grid_cols(main.w);
            let cell_w = (main.w - 20.0) / cols as f32;
            let cell_h = 104.0;
            for (fidx, &eidx) in self.filtered.iter().enumerate() {
                let col = (fidx % cols) as f32;
                let row = (fidx / cols) as f32;
                let y = main_s.y + 8.0 + row * cell_h - self.scroll_y;
                if y + cell_h < main_s.y || y > main_s.bottom() {
                    continue;
                }
                let r = Rect::new(main_s.x + 10.0 + col * cell_w + 4.0, y, cell_w - 8.0, cell_h - 6.0);
                let sel = self.selected == Some(fidx);
                let hov = self.hover == Some(Hit::FileRow(fidx));
                if sel {
                    p.fill_rrect(r, 12.0, accent.alpha(0.26 * t));
                    p.stroke_rrect(r, 12.0, 1.1, accent.alpha(0.75 * t));
                } else if hov {
                    p.fill_rrect(r, 12.0, hov_c);
                }
                let item = &self.entries[eidx];
                let ic_r = Rect::new(r.cx() - 25.0, r.y + 10.0, 50.0, 48.0);
                draw_file_icon(p, item, ic_r, t);

                let lbl_r = Rect::new(r.x + 4.0, ic_r.bottom() + 6.0, r.w - 8.0, 22.0);
                if sel {
                    p.fill_rrect(Rect::new(lbl_r.x + 2.0, lbl_r.y + 1.0, lbl_r.w - 4.0, 20.0), 6.0, accent.alpha(0.92 * t));
                }
                p.push_clip(lbl_r);
                p.text(&item.name, lbl_r, Font::display_medium(11.0), if sel { Color::WHITE.alpha(t) } else { ink }, Align::Center);
                p.pop_clip();
            }
            p.pop_clip();
        } else {
            // List View Header
            let hdr = Rect::new(main_s.x, main_s.y, main_s.w, LIST_HDR_H);
            p.line(hdr.x + 8.0, hdr.bottom(), hdr.right() - 8.0, hdr.bottom(), 0.75, div_c);
            let arrow = if self.sort_asc { "Name ▴" } else { "Name ▾" };
            let date_w = 88.0;
            let size_w = 70.0;
            let kind_w = 96.0;
            let show_kind = main.w >= 460.0;
            let right_cols = date_w + size_w + if show_kind { kind_w } else { 0.0 };
            let name_w = (main.w - 48.0 - right_cols).max(120.0);

            p.text(arrow, Rect::new(hdr.x + 40.0, hdr.y, name_w, hdr.h), Font::display_semibold(10.5), muted, Align::Left);
            let mut cx_col = hdr.x + 40.0 + name_w;
            p.text("Modified", Rect::new(cx_col, hdr.y, date_w, hdr.h), Font::display_semibold(10.5), muted, Align::Right);
            cx_col += date_w;
            p.text("Size", Rect::new(cx_col, hdr.y, size_w, hdr.h), Font::display_semibold(10.5), muted, Align::Right);
            cx_col += size_w;
            if show_kind {
                p.text("Kind", Rect::new(cx_col + 10.0, hdr.y, kind_w - 16.0, hdr.h), Font::display_semibold(10.5), muted, Align::Left);
            }

            let list_vp = Rect::new(main_s.x, main_s.y + LIST_HDR_H, main_s.w, (main_s.h - LIST_HDR_H).max(0.0));
            p.push_clip(list_vp);
            let first = (self.scroll_y / LIST_ROW_H).floor().max(0.0) as usize;
            let visible = ((list_vp.h / LIST_ROW_H).ceil() as usize) + 2;
            for fidx in first..(first + visible).min(self.filtered.len()) {
                let y = list_vp.y + fidx as f32 * LIST_ROW_H - self.scroll_y;
                let r = Rect::new(main_s.x + 8.0, y, main_s.w - 16.0, LIST_ROW_H - 2.0);
                let sel = self.selected == Some(fidx);
                let hov = self.hover == Some(Hit::FileRow(fidx));
                if sel {
                    p.fill_rrect(r, 8.0, accent.alpha(0.88 * t));
                } else if hov {
                    p.fill_rrect(r, 8.0, hov_c);
                } else if fidx % 2 == 1 {
                    let stripe = if dark { Color::WHITE.alpha(0.025 * t) } else { Color::hexa(0x141C2E, 0.025 * t) };
                    p.fill_rrect(r, 6.0, stripe);
                }

                let item = &self.entries[self.filtered[fidx]];
                let ic_r = Rect::new(r.x + 6.0, r.cy() - 9.5, 20.0, 19.0);
                draw_file_icon(p, item, ic_r, t);

                let fg = if sel { Color::WHITE.alpha(t) } else { ink };
                let fg_dim = if sel { Color::WHITE.alpha(0.82 * t) } else { dim };

                let nr = Rect::new(r.x + 32.0, r.y, name_w, r.h);
                p.push_clip(nr);
                p.text(&item.name, nr, Font::display_medium(12.0), fg, Align::Left);
                p.pop_clip();

                let mut col_x = r.x + 32.0 + name_w;
                p.text(&fmt_rel_date(item.modified_secs), Rect::new(col_x, r.y, date_w, r.h), Font::ui(11.0), fg_dim, Align::Right);
                col_x += date_w;
                let sz_str = if item.is_dir { "—".into() } else { fmt_size(item.size) };
                p.text(&sz_str, Rect::new(col_x, r.y, size_w, r.h), Font::ui(11.0), fg_dim, Align::Right);
                col_x += size_w;
                if show_kind {
                    let kr = Rect::new(col_x + 10.0, r.y, kind_w - 16.0, r.h);
                    p.push_clip(kr);
                    p.text(&item.kind, kr, Font::ui(11.0), fg_dim, Align::Left);
                    p.pop_clip();
                }
            }
            p.pop_clip();
        }

        // Scrollbar thumb
        let max_s = self.max_scroll();
        if max_s > 1.0 {
            let vp_h = self.viewport_height();
            let top = if self.grid_view { main_s.y + 4.0 } else { main_s.y + LIST_HDR_H + 4.0 };
            let track_h = (vp_h - 8.0).max(20.0);
            let thumb_h = ((vp_h / self.content_height()) * track_h).clamp(24.0, track_h);
            let thumb_y = top + (self.scroll_y / max_s) * (track_h - thumb_h);
            p.fill_rrect(Rect::new(main_s.right() - 6.0, thumb_y, 3.5, thumb_h), 1.8, muted);
        }

        // -------------------------------------------------------- Right Quick Look Inspector Pane
        if self.show_inspector {
            let insp = self.inspector_area(w, h);
            let insp_s = Rect::new(insp.x, insp.y + dy, insp.w, insp.h);
            p.line(insp_s.x, insp_s.y + 6.0, insp_s.x, insp_s.bottom() - 6.0, 0.8, div_c);

            if let Some(item) = self.selected_item().cloned() {
                let ic = Rect::new(insp_s.cx() - 36.0, insp_s.y + 22.0, 72.0, 68.0);
                draw_file_icon(p, &item, ic, t);

                let nr = Rect::new(insp_s.x + 12.0, ic.bottom() + 12.0, insp_s.w - 24.0, 20.0);
                p.push_clip(nr);
                p.text(&item.name, nr, Font::display_semibold(13.0), ink, Align::Center);
                p.pop_clip();
                p.text(&item.kind, Rect::new(insp_s.x + 12.0, nr.bottom() + 2.0, insp_s.w - 24.0, 16.0), Font::ui(11.0), dim, Align::Center);

                let div_y = nr.bottom() + 26.0;
                p.line(insp_s.x + 14.0, div_y, insp_s.right() - 14.0, div_y, 0.75, div_c);

                let sz_val = if item.is_dir {
                    let cnt = std::fs::read_dir(&item.path).map(|rd| rd.take(100).count()).unwrap_or(0);
                    if cnt >= 100 { "100+ items".into() } else { format!("{cnt} items") }
                } else {
                    fmt_size(item.size)
                };
                let mut my = div_y + 10.0;
                for (k, v) in [("Size", sz_val.as_str()), ("Modified", &fmt_rel_date(item.modified_secs))] {
                    p.text(k, Rect::new(insp_s.x + 14.0, my, 62.0, 18.0), Font::ui(11.0), muted, Align::Left);
                    p.text(v, Rect::new(insp_s.x + 76.0, my, insp_s.w - 90.0, 18.0), Font::display_medium(11.0), sub, Align::Right);
                    my += 22.0;
                }

                // Action buttons
                let bx = insp_s.x + 14.0;
                let bw = insp_s.w - 28.0;
                let mut by = insp_s.bottom() - 166.0;
                for (hit, icon, label, danger) in [
                    (Hit::ActOpen, '\u{E8E5}', if item.is_dir { "Open Folder" } else { "Open File" }, false),
                    (Hit::ActTerminal, '\u{E756}', "Open in Terminal", false),
                    (Hit::ActCopyPath, '\u{E8C8}', "Copy Path", false),
                    (Hit::ActReveal, '\u{E8A7}', "Reveal in Explorer", false),
                    (Hit::ActTrash, '\u{E74D}', "Move to Trash", true),
                ] {
                    let br = Rect::new(bx, by, bw, 28.0);
                    let hov = self.hover == Some(hit);
                    let bg = if hov {
                        if danger { theme::APPLE_RED.alpha(0.84 * t) } else { accent.alpha(0.86 * t) }
                    } else {
                        idle
                    };
                    p.fill_rrect(br, 8.0, bg);
                    let ic_c = if hov { Color::WHITE.alpha(t) } else if danger { theme::APPLE_RED.alpha(t) } else { accent.alpha(t) };
                    let tx_c = if hov { Color::WHITE.alpha(t) } else if danger { theme::APPLE_RED.alpha(t) } else { ink };
                    p.icon(icon, Rect::new(br.x + 8.0, br.y, 18.0, br.h), 12.0, ic_c);
                    p.text(label, Rect::new(br.x + 30.0, br.y, br.w - 38.0, br.h), Font::display_medium(11.5), tx_c, Align::Left);
                    by += 32.0;
                }
            } else {
                p.icon('\u{E8B7}', Rect::new(insp_s.cx() - 24.0, insp_s.cy() - 44.0, 48.0, 48.0), 32.0, muted);
                p.text("Select an item", Rect::new(insp_s.x + 12.0, insp_s.cy() + 6.0, insp_s.w - 24.0, 18.0), Font::display_medium(12.0), dim, Align::Center);
                p.text("to inspect or act on it", Rect::new(insp_s.x + 12.0, insp_s.cy() + 24.0, insp_s.w - 24.0, 16.0), Font::ui(10.5), muted, Align::Center);
            }
        }

        // -------------------------------------------------------- Bottom macOS Path & Status Bar
        let by = h - STATUS_H + dy;
        let crumbs = self.breadcrumbs();
        let mut cx_b = SIDEBAR_W + 12.0;
        for (i, (lbl, _)) in crumbs.iter().enumerate() {
            let (tw, _) = gfx::measure(lbl, Font::display_medium(11.0));
            let bw = tw + 12.0;
            if cx_b + bw < w - 180.0 {
                let cr = Rect::new(cx_b, by + 3.0, bw, STATUS_H - 6.0);
                if self.hover == Some(Hit::Crumb(i)) {
                    p.fill_rrect(cr, 6.0, hov_c);
                }
                p.text(lbl, cr, Font::display_medium(11.0), if i + 1 == crumbs.len() { ink } else { dim }, Align::Center);
                if i + 1 < crumbs.len() {
                    p.text("›", Rect::new(cr.right(), by, 12.0, STATUS_H), Font::ui(11.0), muted, Align::Center);
                }
            }
            cx_b += bw + 12.0;
        }

        let status_txt = if let Some((msg, when)) = &self.status_flash {
            if when.elapsed().as_secs() < 3 {
                msg.clone()
            } else if self.free_space_str.is_empty() {
                format!("{} items", self.filtered.len())
            } else {
                format!("{} items  ·  {}", self.filtered.len(), self.free_space_str)
            }
        } else if self.free_space_str.is_empty() {
            format!("{} items", self.filtered.len())
        } else {
            format!("{} items  ·  {}", self.filtered.len(), self.free_space_str)
        };
        p.text(&status_txt, Rect::new(w - 220.0, by, 206.0, STATUS_H), Font::ui(10.5), muted, Align::Right);
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleFinder) => {
                self.open_at(cx, None);
            }
            Event::App(AppEvent::OpenFinder(path)) => {
                self.open_at(cx, Some(PathBuf::from(path)));
            }
            Event::App(AppEvent::ThemeChanged) | Event::App(AppEvent::ConfigChanged) => {
                let cfg = config::current().finder;
                let reload = cfg.show_hidden != self.show_hidden;
                self.show_hidden = cfg.show_hidden;
                self.grid_view = cfg.grid_view;
                if cx.is_visible() {
                    if reload {
                        let d = self.current_dir.clone();
                        self.load_dir(d, false);
                    }
                    cx.invalidate();
                }
            }
            Event::Deactivated => {
                if self.win_drag.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }
            Event::MouseMove { x, y } => {
                if let Some((sx, sy, wx, wy)) = self.win_drag {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt).is_ok() } {
                        let nx = wx + (pt.x - sx);
                        let ny = wy + (pt.y - sy);
                        let (dw, dh) = cx.size();
                        let s = cx.scale();
                        let w_px = (dw * s).round() as i32;
                        let h_px = (dh * s).round() as i32;
                        self.glass.set_bounds_px(nx, ny, w_px, h_px);
                        cx.set_bounds_px(nx, ny, w_px, h_px);
                    }
                    return;
                }
                let (w, h) = cx.size();
                let hit = self.hit_test(w, h, *x, *y);
                if hit != self.hover {
                    self.hover = hit;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.win_drag.is_none() && self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => {
                let (w, h) = cx.size();
                if *y < TOOLBAR_H && self.hit_test(w, h, *x, *y).is_none() {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt).is_ok() } {
                        let (ox, oy) = cx.screen_origin();
                        self.win_drag = Some((pt.x, pt.y, ox, oy));
                        unsafe {
                            let _ = SetCapture(cx.hwnd());
                        }
                    }
                }
            }
            Event::Wheel { delta, .. } => {
                let step = if self.grid_view { 68.0 } else { LIST_ROW_H * 2.5 };
                self.scroll_y = (self.scroll_y - delta * step).clamp(0.0, self.max_scroll());
                cx.invalidate();
            }
            Event::MouseUp { x, y, button: Button::Left } => {
                if self.win_drag.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return;
                }
                let (w, h) = cx.size();
                let hit = self.hit_test(w, h, *x, *y);
                self.search_focused = matches!(hit, Some(Hit::SearchBox));
                let Some(hit) = hit else {
                    cx.invalidate();
                    return;
                };
                match hit {
                    Hit::CloseDot => self.close(cx),
                    Hit::ExpandDot => {
                        self.expanded_win = !self.expanded_win;
                        self.sync_window_bounds(cx);
                        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll());
                        cx.invalidate();
                    }
                    Hit::NavBack => {
                        if self.history_idx > 0 {
                            self.history_idx -= 1;
                            let d = self.history[self.history_idx].clone();
                            self.load_dir(d, false);
                            cx.invalidate();
                        }
                    }
                    Hit::NavForward => {
                        if self.history_idx + 1 < self.history.len() {
                            self.history_idx += 1;
                            let d = self.history[self.history_idx].clone();
                            self.load_dir(d, false);
                            cx.invalidate();
                        }
                    }
                    Hit::NavUp => {
                        if let Some(parent) = self.current_dir.parent().map(|p| p.to_path_buf()) {
                            self.load_dir(parent, true);
                            cx.invalidate();
                        }
                    }
                    Hit::ViewList => {
                        self.grid_view = false;
                        self.scroll_y = 0.0;
                        let _ = config::update(|c| c.finder.grid_view = false);
                        cx.invalidate();
                    }
                    Hit::ViewGrid => {
                        self.grid_view = true;
                        self.scroll_y = 0.0;
                        let _ = config::update(|c| c.finder.grid_view = true);
                        cx.invalidate();
                    }
                    Hit::ToggleInspector => {
                        self.show_inspector = !self.show_inspector;
                        cx.invalidate();
                    }
                    Hit::NewFolder => self.create_new_folder(cx),
                    Hit::OpenExplorer => {
                        let p = self.current_dir.to_string_lossy().into_owned();
                        self.close(cx);
                        power::open(&p);
                    }
                    Hit::SearchBox => cx.invalidate(),
                    Hit::ClearSearch => {
                        self.search.clear();
                        self.sort_and_filter();
                        cx.invalidate();
                    }
                    Hit::SortName => {
                        self.sort_asc = !self.sort_asc;
                        self.sort_and_filter();
                        cx.invalidate();
                    }
                    Hit::SidebarFav(i) => {
                        if let Some(fav) = self.favorites.get(i).cloned() {
                            if fav.is_shell_uri {
                                let uri = fav.path.to_string_lossy().into_owned();
                                self.close(cx);
                                power::open(&uri);
                            } else {
                                self.load_dir(fav.path, true);
                                cx.invalidate();
                            }
                        }
                    }
                    Hit::SidebarDrive(i) => {
                        if let Some(drv) = self.drives.get(i).cloned() {
                            self.load_dir(drv.path, true);
                            cx.invalidate();
                        }
                    }
                    Hit::FileRow(fidx) => {
                        let now = Instant::now();
                        let is_double = self
                            .last_click
                            .map(|(prev, t)| prev == fidx && now.duration_since(t).as_millis() < 420)
                            .unwrap_or(false);
                        self.selected = Some(fidx);
                        if is_double {
                            self.last_click = None;
                            self.activate_filtered(cx, fidx);
                        } else {
                            self.last_click = Some((fidx, now));
                            cx.invalidate();
                        }
                    }
                    Hit::Crumb(i) => {
                        let crumbs = self.breadcrumbs();
                        if let Some((_, path)) = crumbs.get(i) {
                            self.load_dir(path.clone(), true);
                            cx.invalidate();
                        }
                    }
                    Hit::ActOpen => {
                        if let Some(sel) = self.selected {
                            self.activate_filtered(cx, sel);
                        }
                    }
                    Hit::ActTerminal => {
                        let dir = self
                            .selected_item()
                            .map(|it| if it.is_dir { it.path.clone() } else { self.current_dir.clone() })
                            .unwrap_or_else(|| self.current_dir.clone());
                        let ds = dir.to_string_lossy().into_owned();
                        self.close(cx);
                        std::thread::spawn(move || unsafe {
                            let args = HSTRING::from(format!("-d \"{ds}\""));
                            let _ = ShellExecuteW(None, w!("open"), w!("wt.exe"), &args, PCWSTR::null(), SW_SHOWNORMAL);
                        });
                    }
                    Hit::ActCopyPath => {
                        if let Some(it) = self.selected_item() {
                            let s = it.path.to_string_lossy().into_owned();
                            copy_text_to_clipboard(&s);
                            self.status_flash = Some(("Copied path to clipboard".into(), Instant::now()));
                            cx.invalidate();
                        }
                    }
                    Hit::ActReveal => {
                        if let Some(it) = self.selected_item().cloned() {
                            let p = it.path.to_string_lossy().into_owned();
                            self.close(cx);
                            apps::show_in_explorer(&p);
                        }
                    }
                    Hit::ActTrash => {
                        if let Some(it) = self.selected_item().cloned() {
                            if move_to_recycle_bin(&it.path) {
                                let d = self.current_dir.clone();
                                self.load_dir(d, false);
                                self.status_flash = Some((format!("Moved {} to Recycle Bin", it.name), Instant::now()));
                                cx.invalidate();
                            }
                        }
                    }
                }
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_CHAR => {
                let ch = *wparam as u32;
                if self.search_focused {
                    if let Some(c) = char::from_u32(ch) {
                        if !c.is_control() && self.search.len() < 48 {
                            self.search.push(c);
                            self.sort_and_filter();
                            cx.invalidate();
                        }
                    }
                } else if let Some(c) = char::from_u32(ch) {
                    if c.is_ascii_alphanumeric() {
                        // Type-to-filter just like macOS Finder!
                        self.search_focused = true;
                        self.search.push(c);
                        self.sort_and_filter();
                        cx.invalidate();
                    }
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_KEYDOWN => {
                let vk = *wparam as u16;
                let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16) & 0x8000 != 0 };
                if vk == VK_ESCAPE.0 {
                    if !self.search.is_empty() {
                        self.search.clear();
                        self.search_focused = false;
                        self.sort_and_filter();
                        cx.invalidate();
                    }
                } else if vk == VK_BACK.0 {
                    if self.search_focused && !self.search.is_empty() {
                        self.search.pop();
                        self.sort_and_filter();
                        cx.invalidate();
                    } else if let Some(parent) = self.current_dir.parent().map(|p| p.to_path_buf()) {
                        self.load_dir(parent, true);
                        cx.invalidate();
                    }
                } else if alt && vk == VK_LEFT.0 && self.history_idx > 0 {
                    self.history_idx -= 1;
                    let d = self.history[self.history_idx].clone();
                    self.load_dir(d, false);
                    cx.invalidate();
                } else if alt && vk == VK_RIGHT.0 && self.history_idx + 1 < self.history.len() {
                    self.history_idx += 1;
                    let d = self.history[self.history_idx].clone();
                    self.load_dir(d, false);
                    cx.invalidate();
                } else if vk == VK_SPACE.0 && !self.search_focused {
                    self.show_inspector = !self.show_inspector;
                    cx.invalidate();
                } else if vk == VK_DOWN.0 && !self.filtered.is_empty() {
                    let next = match self.selected {
                        Some(s) => (s + 1).min(self.filtered.len() - 1),
                        None => 0,
                    };
                    self.selected = Some(next);
                    if !self.grid_view {
                        let y_bot = (next + 1) as f32 * LIST_ROW_H;
                        let vp = self.viewport_height();
                        if y_bot > self.scroll_y + vp {
                            self.scroll_y = (y_bot - vp).clamp(0.0, self.max_scroll());
                        }
                    }
                    cx.invalidate();
                } else if vk == VK_UP.0 && !self.filtered.is_empty() {
                    let next = match self.selected {
                        Some(s) => s.saturating_sub(1),
                        None => 0,
                    };
                    self.selected = Some(next);
                    if !self.grid_view {
                        let y_top = next as f32 * LIST_ROW_H;
                        if y_top < self.scroll_y {
                            self.scroll_y = y_top.clamp(0.0, self.max_scroll());
                        }
                    }
                    cx.invalidate();
                } else if vk == VK_RETURN.0 {
                    if let Some(sel) = self.selected {
                        self.activate_filtered(cx, sel);
                    }
                }
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }
}
