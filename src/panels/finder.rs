//! Native Rust macOS Tahoe 26 Crystal Liquid Glass **Finder**!
//!
//! Lightweight, zero-WebView2 macOS file browser built directly into `kaa`:
//! - Lazy `1×1` hidden swapchain + detached GPU glass brush when closed (~0 KB idle RAM!)
//! - Clears directory cache & trims working set automatically on close
//! - Translucent sidebar with Favorites (Home, Desktop, Documents, Downloads, Pictures,
//!   Music, Videos, Projects, pinned folders, Recycle Bin), Cloud storage (OneDrive,
//!   Google Drive, Dropbox, iCloud Drive, any Cloud Files provider) and Locations
//!   (local, USB, network and optical drives with volume labels and free space)
//! - Toolbar with macOS traffic lights, Back/Forward/Up navigation, List & Icon views,
//!   Quick Look inspector toggle, New Folder, Instant Search
//! - Click / Ctrl+click / Shift+click / rubber-band selection, double-click to open,
//!   right-click context menus, inline rename (F2), real Windows clipboard file
//!   copy/cut/paste (interoperates with File Explorer), undoable shell file operations
//!   on worker threads with the standard Windows progress and conflict dialogs

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::core::{w, HSTRING, PCWSTR, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyState, VK_A, VK_BACK, VK_C, VK_CONTROL, VK_D, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
    VK_F, VK_F2, VK_F5, VK_HOME, VK_LBUTTON, VK_LEFT, VK_MENU, VK_N, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
    VK_V, VK_X,
};
use windows::Win32::UI::Shell::{
    SHFileOperationW, ShellExecuteW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_RENAMEONCOLLISION, FOF_SILENT,
    FOF_WANTNUKEWARNING, FO_COPY, FO_DELETE, FO_MOVE, FO_RENAME, SHFILEOPSTRUCTW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    LoadCursorW, SetCursor, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, WM_SETCURSOR,
    GetCursorPos, GetForegroundWindow, PostMessageW, SW_SHOWNORMAL, WM_APP, WM_CHAR, WM_KEYDOWN, WM_SYSKEYDOWN,
};

use super::finder_dnd::{self, WM_FINDER_DND};
use super::finder_menu::{FinderMenu, MenuItem, MenuRow, WM_FINDER_MENU_PICK};
use super::finder_places::{self, Place, PlaceKind};
use crate::anim::Spring;
use crate::app::AppEvent;
use crate::config;
use crate::gfx::{self, Align, Color, Font, Painter, Rect};
use crate::glass::{Glass, GlassStyle};
use crate::monitor;
use crate::surface::{Button, Ctx, Event, Surface, SurfaceOpts, View};
use crate::sys::apps::{self, KnownFolder};
use crate::sys::power;
use crate::theme;

pub const POPUP_NAME: &str = "finder";

const COMPACT_W: f32 = 860.0;
const COMPACT_H: f32 = 560.0;
/// Smallest size edge-resizing allows.
const MIN_W: f32 = 640.0;
const MIN_H: f32 = 400.0;
/// Width of the invisible grab band along each window edge.
const RESIZE_BAND: f32 = 6.0;
/// Resize edge bits.
const EDGE_L: u8 = 1;
const EDGE_R: u8 = 2;
const EDGE_T: u8 = 4;
const EDGE_B: u8 = 8;
const WIN_R: f32 = 26.0;
const SIDEBAR_W: f32 = 194.0;
const TOOLBAR_H: f32 = 48.0;
const STATUS_H: f32 = 28.0;
const INSPECTOR_W: f32 = 212.0;
const LIST_HDR_H: f32 = 26.0;
const LIST_ROW_H: f32 = 30.0;
/// Entries kept per folder, counted after the hidden-file filter.
const MAX_ENTRIES: usize = 3000;
const GRID_CELL_H: f32 = 104.0;
const TIMER_FLASH: usize = 61;
const TIMER_BAND: usize = 62;
const TIMER_DND_REFRESH: usize = 63;
const FLASH_MS: u32 = 3000;
/// Posted by file-operation workers: lparam = Box<OpDone>.
const WM_FINDER_OP_DONE: u32 = WM_APP + 0x433;
/// Posted by the sidebar scanner: lparam = Box<(Vec<Place>, Vec<Place>)>.
const WM_FINDER_PLACES: u32 = WM_APP + 0x434;
/// Posted by the free-space worker: lparam = Box<(PathBuf, String)>.
const WM_FINDER_FREE: u32 = WM_APP + 0x435;
/// Posted by the folder-listing worker: lparam = Box<Listing>.
const WM_FINDER_LIST: u32 = WM_APP + 0x438;
/// Posted by the folder item-count worker: lparam = Box<(PathBuf, String)>.
const WM_FINDER_META: u32 = WM_APP + 0x439;
/// Shows "Loading…" only when a listing takes longer than this.
const TIMER_LOADING: usize = 64;
const LOADING_DELAY_MS: u32 = 200;
const WM_DEVICECHANGE: u32 = 0x0219;

/// Characters Windows does not allow in file names.
const BAD_NAME_CHARS: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

/// Context menu command ids.
mod cmd {
    pub const OPEN: u32 = 1;
    pub const OPEN_WITH: u32 = 2;
    pub const TERMINAL: u32 = 3;
    pub const INFO: u32 = 4;
    pub const EXPLORER: u32 = 5;
    pub const RENAME: u32 = 6;
    pub const DUPLICATE: u32 = 7;
    pub const ZIP: u32 = 8;
    pub const PIN: u32 = 9;
    pub const UNPIN: u32 = 10;
    pub const COPY: u32 = 11;
    pub const CUT: u32 = 12;
    pub const COPY_PATH: u32 = 13;
    pub const TRASH: u32 = 14;
    pub const NEW_FOLDER: u32 = 20;
    pub const NEW_FILE: u32 = 21;
    pub const PASTE: u32 = 22;
    pub const SORT_NAME: u32 = 23;
    pub const SORT_DATE: u32 = 24;
    pub const SORT_SIZE: u32 = 25;
    pub const SORT_KIND: u32 = 26;
    pub const VIEW_LIST: u32 = 27;
    pub const VIEW_ICONS: u32 = 28;
    pub const HIDDEN: u32 = 29;
    pub const REFRESH: u32 = 30;
    pub const EJECT: u32 = 31;
    pub const EMPTY_BIN: u32 = 32;
}

// ---------------------------------------------------------------- window state (lock-free, any thread)

static WIN_OPEN: AtomicBool = AtomicBool::new(false);
static WIN_VISIBLE: AtomicBool = AtomicBool::new(false);
static WIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Finder is open (shown or minimised).
pub fn is_open() -> bool {
    WIN_OPEN.load(Ordering::Relaxed)
}

/// Finder is on screen (open and not minimised).
pub fn is_visible() -> bool {
    WIN_VISIBLE.load(Ordering::Relaxed)
}

/// The Finder surface window, once created.
pub fn window_hwnd() -> Option<HWND> {
    let h = WIN_HWND.load(Ordering::Relaxed);
    (h != 0).then(|| HWND(h as *mut _))
}

fn set_window_state(open: bool, visible: bool) {
    let changed = WIN_OPEN.swap(open, Ordering::Relaxed) != open;
    let changed = (WIN_VISIBLE.swap(visible, Ordering::Relaxed) != visible) || changed;
    if changed {
        crate::app::post_status();
    }
}

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SideKind {
    Builtin,
    Pinned,
    Cloud,
    Drive(PlaceKind),
}

#[derive(Clone)]
struct SidebarItem {
    label: String,
    icon: char,
    color: u32,
    path: PathBuf,
    is_shell_uri: bool,
    sub: String,
    kind: SideKind,
}

impl SidebarItem {
    fn fav(label: &str, icon: char, color: u32, path: PathBuf) -> SidebarItem {
        SidebarItem { label: label.into(), icon, color, path, is_shell_uri: false, sub: String::new(), kind: SideKind::Builtin }
    }

    fn from_place(p: Place) -> SidebarItem {
        let kind = if p.kind == PlaceKind::Cloud { SideKind::Cloud } else { SideKind::Drive(p.kind) };
        SidebarItem { label: p.label, icon: p.icon, color: p.color, path: p.path, is_shell_uri: false, sub: p.sub, kind }
    }
}

/// What to do once the pending folder listing arrives.
#[derive(Default)]
struct AfterLoad {
    select: Vec<PathBuf>,
    lead: Option<PathBuf>,
    /// Scroll the lead item into view.
    reveal: bool,
    scroll: Option<f32>,
    /// Select this filtered index (clamped) instead of `select`.
    select_index: Option<usize>,
    /// Start renaming the selected item.
    rename: bool,
}

/// A folder listed on a worker thread.
struct Listing {
    gen: u64,
    requested: PathBuf,
    /// The folder actually listed (home if `requested` is gone).
    dir: PathBuf,
    entries: Vec<FileItem>,
    error: Option<String>,
}

/// List `dir` (any thread). `include` is always listed, even if hidden or past the cap.
fn list_dir(gen: u64, dir: PathBuf, show_hidden: bool, include: Option<&Path>) -> Listing {
    let target = if dir.is_dir() { dir.clone() } else { default_home() };
    let mut entries = Vec::new();
    let mut error = None;
    let mut included = include.is_none();
    match std::fs::read_dir(&target) {
        Ok(rd) => {
            for entry in rd.flatten() {
                let path = entry.path();
                let is_include = include.map(|i| paths_equal(i, &path)).unwrap_or(false);
                if entries.len() >= MAX_ENTRIES && !is_include {
                    if included {
                        break;
                    }
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let Ok(meta) = entry.metadata() else { continue };
                let attrs = meta.file_attributes();
                if !show_hidden
                    && !is_include
                    && ((attrs & FILE_ATTRIBUTE_HIDDEN) != 0
                        || (attrs & FILE_ATTRIBUTE_SYSTEM) != 0
                        || name.starts_with('.'))
                {
                    continue;
                }
                if is_include {
                    included = true;
                }
                entries.push(file_item(path, name, &meta));
            }
        }
        Err(e) => {
            error = Some(if e.kind() == std::io::ErrorKind::PermissionDenied {
                "Access denied".into()
            } else {
                "This folder can't be opened".into()
            });
        }
    }
    if let (false, Some(inc)) = (included, include) {
        if let Ok(meta) = std::fs::metadata(inc) {
            let name = inc.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            entries.push(file_item(inc.to_path_buf(), name, &meta));
        }
    }
    Listing { gen, requested: dir, dir: target, entries, error }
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
    sel: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortKey {
    Name,
    Date,
    Size,
    Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Hit {
    CloseDot,
    MinDot,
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
    SortCol(SortKey),
    SidebarFav(usize),
    SidebarCloud(usize),
    SidebarDrive(usize),
    FileRow(usize),
    /// Empty space in the file pane (clears the selection, starts a rubber band).
    Empty,
    Crumb(usize),
    ActOpen,
    ActTerminal,
    ActCopyPath,
    ActReveal,
    ActTrash,
}

/// Rubber-band selection. Coordinates are window DIPs with y in content space (+ scroll).
struct Band {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    /// Selection before the drag (Ctrl+drag adds to it), indexed like `entries`.
    base: Option<Vec<bool>>,
    moved: bool,
}

/// Inline rename box state.
struct Rename {
    path: PathBuf,
    text: Vec<char>,
    caret: usize,
    /// Selected char range (start, end).
    sel: Option<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpKind {
    Trash,
    Delete,
    Copy,
    Move,
    Rename,
    Duplicate,
    Zip,
}

/// Result of a worker file operation.
struct OpDone {
    kind: OpKind,
    ok: bool,
    label: String,
    select: Vec<PathBuf>,
    clear_clipboard: bool,
}

/// What a context menu was opened on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MenuCtx {
    Items,
    Background,
    Sidebar(Hit),
}

enum SideRow {
    Header(&'static str),
    Item(Hit),
}

struct FinderView {
    glass: Glass,
    open_spring: Spring,
    /// Window size in DIPs (changed by edge resizing and the green button).
    win_w: f32,
    win_h: f32,
    /// Bounds in px before the green button filled the screen; Some while zoomed.
    zoom_restore: Option<(i32, i32, i32, i32)>,
    /// Edge resize in progress: (edges, cursor x, cursor y, start bounds px).
    resize: Option<(u8, i32, i32, (i32, i32, i32, i32))>,
    /// Last press on empty title-bar space, for double-click to zoom.
    last_title_down: Option<Instant>,
    grid_view: bool,
    show_hidden: bool,
    show_inspector: bool,
    sort_key: SortKey,
    sort_asc: bool,

    current_dir: PathBuf,
    history: Vec<PathBuf>,
    history_idx: usize,

    favorites: Vec<SidebarItem>,
    clouds: Vec<SidebarItem>,
    drives: Vec<SidebarItem>,
    side_scroll: f32,
    places_loading: bool,
    places_dirty: bool,
    entries: Vec<FileItem>,
    filtered: Vec<usize>,
    free_space_str: String,

    search: String,
    search_focused: bool,
    /// Lead (focused) item, index into `filtered`. Selected items carry `FileItem::sel`.
    selected: Option<usize>,
    /// Shift+click range anchor, index into `filtered`.
    anchor: Option<usize>,
    scroll_y: f32,
    hover: Option<Hit>,
    win_drag: Option<(i32, i32, i32, i32)>,
    /// Last left press on an item: (filtered index, time, x, y) for double-click detection.
    last_down: Option<(usize, Instant, f32, f32)>,
    /// The current press is the second click of a double-click.
    pending_double: bool,
    /// Plain click on an item of a multi-selection: collapse to it on release.
    defer_select: Option<usize>,
    band: Option<Band>,
    rename: Option<Rename>,
    status_flash: Option<(String, Instant)>,

    /// Hidden by the yellow dot; state (folder, selection, scroll) is kept.
    minimized: bool,
    /// Hit under the pointer at MouseDown; MouseUp acts only on the same hit.
    pressed: Option<Hit>,
    /// Same rule for the right button (context menus).
    pressed_right: Option<Hit>,
    /// Why the current folder could not be listed ("Access denied").
    load_error: Option<String>,
    /// Cached item count of the selected folder: (path, label). Never computed in paint.
    sel_meta: Option<(PathBuf, String)>,
    /// File operations still running on workers.
    ops_running: u32,
    /// A Recycle Bin / delete worker is running (one at a time).
    trash_running: bool,
    /// Press point on a selected item; moving past it starts a drag out.
    drag_from_pt: Option<(f32, f32)>,
    /// Folder row or sidebar place highlighted as the drop target.
    drop_hover: Option<Hit>,
    /// A folder listing is running on a worker; results with an older `load_gen` are dropped.
    loading: bool,
    load_gen: u64,
    loading_since: Option<Instant>,
    loading_timer_set: bool,
    /// Selection/scroll to apply when the pending listing arrives.
    after_load: AfterLoad,

    menu: Option<FinderMenu>,
    menu_ctx: MenuCtx,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CrumbSlot {
    Crumb(usize),
    /// "…" standing in for hidden crumbs; clicking goes to the deepest hidden one.
    Ellipsis(usize),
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
        win_w: COMPACT_W,
        win_h: COMPACT_H,
        zoom_restore: None,
        resize: None,
        last_title_down: None,
        grid_view: cfg.grid_view,
        show_hidden: cfg.show_hidden,
        show_inspector: true,
        sort_key: SortKey::Name,
        sort_asc: true,
        current_dir: home.clone(),
        history: vec![home],
        history_idx: 0,
        favorites: Vec::new(),
        clouds: Vec::new(),
        drives: Vec::new(),
        side_scroll: 0.0,
        places_loading: false,
        places_dirty: false,
        entries: Vec::new(),
        filtered: Vec::new(),
        free_space_str: String::new(),
        search: String::new(),
        search_focused: false,
        selected: None,
        anchor: None,
        scroll_y: 0.0,
        hover: None,
        win_drag: None,
        last_down: None,
        pending_double: false,
        defer_select: None,
        band: None,
        rename: None,
        status_flash: None,
        minimized: false,
        pressed: None,
        pressed_right: None,
        load_error: None,
        sel_meta: None,
        ops_running: 0,
        trash_running: false,
        drag_from_pt: None,
        drop_hover: None,
        loading: false,
        load_gen: 0,
        loading_since: None,
        loading_timer_set: false,
        after_load: AfterLoad::default(),
        menu: None,
        menu_ctx: MenuCtx::Background,
    };

    let surface = Surface::create(
        Box::new(view),
        SurfaceOpts { topmost: false, activatable: true, owner: Some(glass.hwnd) },
        x,
        y,
        w_px,
        h_px,
    )?;
    WIN_HWND.store(surface.hwnd.0 as isize, Ordering::Relaxed);
    finder_dnd::register(surface.hwnd);
    Ok(surface)
}

fn default_home() -> PathBuf {
    apps::known_folder(KnownFolder::Home)
}

// ---------------------------------------------------------------- sidebar pins

fn pins_path() -> PathBuf {
    config::dir().join("finder_sidebar.txt")
}

fn load_pins() -> Vec<PathBuf> {
    std::fs::read_to_string(pins_path())
        .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default()
}

fn save_pins(pins: &[PathBuf]) -> bool {
    let body: String = pins.iter().map(|p| format!("{}\n", p.to_string_lossy())).collect();
    let _ = std::fs::create_dir_all(config::dir());
    std::fs::write(pins_path(), body).is_ok()
}

fn build_favorites() -> Vec<SidebarItem> {
    let home = default_home();
    let kf = apps::known_folder;
    let mut favs = vec![
        SidebarItem::fav("Home", '\u{E80F}', 0x1490FF, home.clone()),
        SidebarItem::fav("Desktop", '\u{E7F4}', 0x32ADE6, kf(KnownFolder::Desktop)),
        SidebarItem::fav("Downloads", '\u{E896}', 0x30D158, kf(KnownFolder::Downloads)),
        SidebarItem::fav("Documents", '\u{E8A5}', 0x5E5CE6, kf(KnownFolder::Documents)),
        SidebarItem::fav("Pictures", '\u{EB9F}', 0xFF9F0A, kf(KnownFolder::Pictures)),
        SidebarItem::fav("Music", '\u{EC4F}', 0xFF375F, kf(KnownFolder::Music)),
        SidebarItem::fav("Videos", '\u{E714}', 0xBF5AF2, kf(KnownFolder::Videos)),
    ];
    let proj = home.join("Projects");
    if proj.exists() {
        favs.push(SidebarItem::fav("Projects", '\u{E943}', 0x40E2FF, proj));
    }
    for pin in load_pins() {
        if favs.iter().any(|f| paths_equal(&f.path, &pin)) {
            continue;
        }
        let label = pin.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| pin.to_string_lossy().into_owned());
        favs.push(SidebarItem {
            label,
            icon: '\u{E8B7}',
            color: 0x1E87F0,
            path: pin,
            is_shell_uri: false,
            sub: String::new(),
            kind: SideKind::Pinned,
        });
    }
    favs.push(SidebarItem {
        label: "Recycle Bin".into(),
        icon: '\u{E74D}',
        color: 0xFF4B40,
        path: PathBuf::from("shell:RecycleBinFolder"),
        is_shell_uri: true,
        sub: String::new(),
        kind: SideKind::Builtin,
    });
    favs
}

fn free_space_for(path: &Path) -> String {
    let root = path.to_string_lossy().chars().take(3).collect::<String>();
    let wide = HSTRING::from(&root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(&wide, Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() } && total > 0 {
        let gb = 1024.0 * 1024.0 * 1024.0;
        format!("{:.1} GB available", avail as f64 / gb)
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

// ---------------------------------------------------------------- worker plumbing

/// Post a boxed value to a window; frees it if the post fails.
fn post_box<T: Send + 'static>(hwnd: isize, msg: u32, val: T) {
    let raw = Box::into_raw(Box::new(val));
    unsafe {
        if PostMessageW(HWND(hwnd as *mut _), msg, WPARAM(0), LPARAM(raw as isize)).is_err() {
            drop(Box::from_raw(raw));
        }
    }
}

/// Take ownership of a value posted with `post_box`.
fn take_box<T>(lparam: isize) -> Option<Box<T>> {
    (lparam != 0).then(|| unsafe { Box::from_raw(lparam as *mut T) })
}

fn double_null(paths: &[PathBuf]) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut out = Vec::new();
    for p in paths {
        out.extend(p.as_os_str().encode_wide());
        out.push(0);
    }
    out.push(0);
    if paths.is_empty() {
        out.push(0);
    }
    out
}

/// SHFileOperationW on the calling (worker) thread. Windows shows its own
/// progress, conflict and confirmation dialogs owned by `owner`.
fn shell_file_op(owner: HWND, func: u32, from: &[PathBuf], to: Option<&Path>, flags: u16) -> bool {
    let _com = apps::ComGuard::sta();
    let wfrom = double_null(from);
    let wto = to.map(|t| double_null(&[t.to_path_buf()]));
    let mut op = SHFILEOPSTRUCTW {
        hwnd: owner,
        wFunc: func,
        pFrom: PCWSTR(wfrom.as_ptr()),
        pTo: wto.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null()),
        fFlags: flags,
        fAnyOperationsAborted: false.into(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    unsafe { SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() }
}

/// Command-line quoting for a directory: a trailing backslash would escape the closing quote.
fn quote_dir(dir: &str) -> String {
    if dir.ends_with('\\') {
        format!("\"{dir}\\\"")
    } else {
        format!("\"{dir}\"")
    }
}

/// Windows Terminal in `dir`, falling back to cmd.exe when wt.exe is missing.
fn open_terminal(dir: String) {
    let _ = std::thread::Builder::new().name("kaa-terminal".into()).spawn(move || unsafe {
        let _com = apps::ComGuard::sta();
        let args = HSTRING::from(format!("-d {}", quote_dir(&dir)));
        let wdir = HSTRING::from(dir.as_str());
        let r = ShellExecuteW(None, w!("open"), w!("wt.exe"), &args, &wdir, SW_SHOWNORMAL);
        if (r.0 as isize) <= 32 {
            let _ = ShellExecuteW(None, w!("open"), w!("cmd.exe"), PCWSTR::null(), &wdir, SW_SHOWNORMAL);
        }
    });
}

/// `base`, or `base (2)`, `base (3)`... (before the extension) that does not exist in `dir`.
fn unique_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let make = |n: u32| {
        let s = if n <= 1 { stem.to_string() } else { format!("{stem} ({n})") };
        if ext.is_empty() { s } else { format!("{s}.{ext}") }
    };
    let mut n = 1u32;
    loop {
        let candidate = dir.join(make(n));
        if !candidate.exists() || n > 500 {
            return candidate;
        }
        n += 1;
    }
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

fn clip_y(r: Rect, top: f32, bottom: f32) -> Option<Rect> {
    let y0 = r.y.max(top);
    let y1 = r.bottom().min(bottom);
    (y1 > y0).then(|| Rect::new(r.x, y0, r.w, y1 - y0))
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// List view column widths: (name, date, size, kind, show_kind).
fn list_cols(main_w: f32) -> (f32, f32, f32, f32, bool) {
    let date_w = 88.0;
    let size_w = 70.0;
    let kind_w = 96.0;
    let show_kind = main_w >= 460.0;
    let right_cols = date_w + size_w + if show_kind { kind_w } else { 0.0 };
    let name_w = (main_w - 48.0 - right_cols).max(120.0);
    (name_w, date_w, size_w, kind_w, show_kind)
}

fn key_down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

impl FinderView {
    /// Window corner radius: square while the green button has it filling the screen.
    fn corner_r(&self) -> f32 {
        if self.zoom_restore.is_some() { 0.0 } else { WIN_R }
    }

    fn win_size(&self) -> (f32, f32) {
        (self.win_w, self.win_h)
    }

    /// Which window edges (EDGE_* bits) are under a point, in DIPs.
    fn edge_at(&self, w: f32, h: f32, x: f32, y: f32) -> u8 {
        let mut e = 0;
        if x < RESIZE_BAND {
            e |= EDGE_L;
        } else if x > w - RESIZE_BAND {
            e |= EDGE_R;
        }
        if y < RESIZE_BAND * 0.6 {
            e |= EDGE_T; // thinner at the top so the title bar still drags
        } else if y > h - RESIZE_BAND {
            e |= EDGE_B;
        }
        // Widen the corners so they are easy to grab.
        if e & (EDGE_L | EDGE_R) != 0 && e & (EDGE_T | EDGE_B) == 0 {
            if y < 14.0 {
                e |= EDGE_T;
            } else if y > h - 14.0 {
                e |= EDGE_B;
            }
        } else if e & (EDGE_T | EDGE_B) != 0 && e & (EDGE_L | EDGE_R) == 0 {
            if x < 14.0 {
                e |= EDGE_L;
            } else if x > w - 14.0 {
                e |= EDGE_R;
            }
        }
        e
    }

    fn set_edge_cursor(edges: u8) {
        let id = match edges {
            EDGE_L | EDGE_R => IDC_SIZEWE,
            EDGE_T | EDGE_B => IDC_SIZENS,
            e if e == EDGE_L | EDGE_T || e == EDGE_R | EDGE_B => IDC_SIZENWSE,
            _ => IDC_SIZENESW,
        };
        unsafe {
            if let Ok(c) = LoadCursorW(None, id) {
                SetCursor(c);
            }
        }
    }

    /// Move the window to `(x, y, w, h)` px and adopt that size.
    fn apply_bounds_px(&mut self, cx: &mut Ctx, b: (i32, i32, i32, i32)) {
        let s = cx.scale();
        self.glass.set_bounds_px(b.0, b.1, b.2, b.3);
        // Square corners while filling the screen, rounded otherwise.
        self.glass.set_visual_rect_radius_px(0.0, 0.0, b.2 as f32, b.3 as f32, self.corner_r() * s);
        cx.set_bounds_px(b.0, b.1, b.2, b.3);
        self.win_w = b.2 as f32 / s;
        self.win_h = b.3 as f32 / s;
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll());
        self.side_scroll = self.side_scroll.min(self.sidebar_max_scroll(self.win_h));
        cx.invalidate();
    }

    fn current_bounds_px(&self, cx: &Ctx) -> (i32, i32, i32, i32) {
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        ((ox), (oy), (self.win_w * s).round() as i32, (self.win_h * s).round() as i32)
    }

    /// Follow the cursor during an edge resize.
    fn update_resize(&mut self, cx: &mut Ctx) {
        let Some((edges, sx, sy, (x, y, w, h))) = self.resize else { return };
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let (dx, dy) = (pt.x - sx, pt.y - sy);
        let s = cx.scale();
        let mon = monitor::at(x + w / 2, y + 10);
        let (min_w, min_h) = ((MIN_W * s).round() as i32, (MIN_H * s).round() as i32);
        let (mut nx, mut ny, mut nw, mut nh) = (x, y, w, h);
        if edges & EDGE_L != 0 {
            nx = (x + dx).min(x + w - min_w).max(mon.work.left);
            nw = x + w - nx;
        } else if edges & EDGE_R != 0 {
            nw = (w + dx).max(min_w).min(mon.work.right - x);
        }
        if edges & EDGE_T != 0 {
            ny = (y + dy).min(y + h - min_h).max(mon.work.top);
            nh = y + h - ny;
        } else if edges & EDGE_B != 0 {
            nh = (h + dy).max(min_h).min(mon.work.bottom - y);
        }
        if (nx, ny, nw, nh) != self.current_bounds_px(cx) {
            self.zoom_restore = None;
            self.apply_bounds_px(cx, (nx, ny, nw.max(min_w), nh.max(min_h)));
        }
    }

    fn main_area(&self, w: f32, h: f32) -> Rect {
        let insp = if self.show_inspector { INSPECTOR_W } else { 0.0 };
        Rect::new(SIDEBAR_W, TOOLBAR_H, (w - SIDEBAR_W - insp).max(160.0), (h - TOOLBAR_H - STATUS_H).max(120.0))
    }

    fn inspector_area(&self, w: f32, h: f32) -> Rect {
        Rect::new(w - INSPECTOR_W, TOOLBAR_H, INSPECTOR_W, (h - TOOLBAR_H - STATUS_H).max(120.0))
    }

    /// The part of the file pane that scrolls (below the list header in List view).
    fn viewport_rect(&self, w: f32, h: f32) -> Rect {
        let main = self.main_area(w, h);
        if self.grid_view {
            main
        } else {
            Rect::new(main.x, main.y + LIST_HDR_H, main.w, (main.h - LIST_HDR_H).max(0.0))
        }
    }

    /// Item rect in window DIPs (unclipped, scrolled).
    fn item_rect(&self, main: Rect, fidx: usize) -> Rect {
        if self.grid_view {
            let cols = self.grid_cols(main.w);
            let cell_w = (main.w - 20.0) / cols as f32;
            let col = (fidx % cols) as f32;
            let row = (fidx / cols) as f32;
            let y = main.y + 8.0 + row * GRID_CELL_H - self.scroll_y;
            Rect::new(main.x + 10.0 + col * cell_w + 4.0, y, cell_w - 8.0, GRID_CELL_H - 6.0)
        } else {
            let y = main.y + LIST_HDR_H + fidx as f32 * LIST_ROW_H - self.scroll_y;
            Rect::new(main.x + 8.0, y, main.w - 16.0, LIST_ROW_H - 2.0)
        }
    }

    /// Range of filtered indices that can be on screen.
    fn visible_range(&self, main: Rect) -> std::ops::Range<usize> {
        let n = self.filtered.len();
        if self.grid_view {
            let cols = self.grid_cols(main.w);
            let first_row = ((self.scroll_y - 8.0) / GRID_CELL_H).floor().max(0.0) as usize;
            let rows = (main.h / GRID_CELL_H).ceil() as usize + 2;
            (first_row * cols).min(n)..((first_row + rows) * cols).min(n)
        } else {
            let first = (self.scroll_y / LIST_ROW_H).floor().max(0.0) as usize;
            let visible = ((main.h / LIST_ROW_H).ceil() as usize) + 2;
            first.min(n)..(first + visible).min(n)
        }
    }

    fn load_dir(&mut self, dir: PathBuf, push_history: bool) {
        self.load_dir_with(dir, push_history, None);
    }

    /// Navigate to `dir` and list it on a worker (slow cloud, network and huge folders
    /// never freeze the UI). `include` is always listed, even if hidden, so it can be revealed.
    fn load_dir_with(&mut self, dir: PathBuf, push_history: bool, include: Option<&Path>) {
        let target = dir;
        let root_changed = !paths_equal(&drive_root(&self.current_dir), &drive_root(&target));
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
        self.anchor = None;
        self.last_down = None;
        self.pending_double = false;
        self.defer_select = None;
        self.band = None;
        self.rename = None;
        self.entries.clear();
        self.load_error = None;
        self.after_load = AfterLoad::default();
        if root_changed {
            self.free_space_str.clear();
        }
        self.sort_and_filter();
        self.start_listing(include.map(|p| p.to_path_buf()));
    }

    /// List `current_dir` on a worker; `apply_listing` takes the result.
    fn start_listing(&mut self, include: Option<PathBuf>) {
        self.load_gen = self.load_gen.wrapping_add(1);
        let gen = self.load_gen;
        let dir = self.current_dir.clone();
        let show_hidden = self.show_hidden;
        self.loading = true;
        self.loading_since = Some(Instant::now());
        if let Some(hwnd) = window_hwnd() {
            let raw = hwnd.0 as isize;
            let (d, inc) = (dir.clone(), include.clone());
            let spawned = std::thread::Builder::new().name("kaa-finder-list".into()).spawn(move || {
                let l = list_dir(gen, d, show_hidden, inc.as_deref());
                post_box(raw, WM_FINDER_LIST, l);
            });
            if spawned.is_ok() {
                return;
            }
        }
        // No window yet or no thread: list inline.
        let l = list_dir(gen, dir, show_hidden, include.as_deref());
        self.apply_listing(l);
    }

    /// Take a worker's listing. Returns true when the caller should start a rename.
    fn apply_listing(&mut self, l: Listing) -> bool {
        if l.gen != self.load_gen {
            return false; // superseded by a newer navigation or refresh
        }
        self.loading = false;
        self.loading_since = None;
        if !paths_equal(&l.dir, &self.current_dir) {
            // The folder is gone; we listed home instead.
            if let Some(h) = self.history.get_mut(self.history_idx) {
                if paths_equal(h, &l.requested) {
                    *h = l.dir.clone();
                }
            }
            self.current_dir = l.dir;
            self.free_space_str.clear();
        }
        // Indices into the old list are meaningless now.
        self.selected = None;
        self.anchor = None;
        self.last_down = None;
        self.pending_double = false;
        self.defer_select = None;
        self.rename = None;
        self.entries = l.entries;
        self.load_error = l.error;
        self.request_free_space();
        self.sort_and_filter();

        let after = std::mem::take(&mut self.after_load);
        if let Some(s) = after.scroll {
            self.scroll_y = s.clamp(0.0, self.max_scroll());
        } else {
            self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll());
        }
        if let Some(i) = after.select_index {
            if !self.filtered.is_empty() {
                self.select_only(i.min(self.filtered.len() - 1));
                self.ensure_selected_visible();
            }
        } else if !after.select.is_empty() {
            let lead = after.lead.clone().or_else(|| after.select.first().cloned());
            self.select_paths(&after.select, lead.as_deref(), after.reveal);
        }
        after.rename && self.selected.is_some()
    }

    /// Free space of the current drive, queried on a worker (network drives can stall).
    fn request_free_space(&self) {
        let Some(hwnd) = window_hwnd() else { return };
        let raw = hwnd.0 as isize;
        let dir = self.current_dir.clone();
        let _ = std::thread::Builder::new().name("kaa-finder-free".into()).spawn(move || {
            let s = free_space_for(&dir);
            post_box(raw, WM_FINDER_FREE, (dir, s));
        });
    }

    /// Rescan cloud roots and drives on a worker.
    fn request_places(&mut self) {
        if self.places_loading {
            self.places_dirty = true;
            return;
        }
        let Some(hwnd) = window_hwnd() else { return };
        let raw = hwnd.0 as isize;
        self.places_loading = true;
        self.places_dirty = false;
        let spawned = std::thread::Builder::new().name("kaa-finder-places".into()).spawn(move || {
            let r = finder_places::scan();
            post_box(raw, WM_FINDER_PLACES, r);
        });
        if spawned.is_err() {
            self.places_loading = false;
        }
    }

    /// Reload the current folder, keeping the selection and scroll position.
    fn refresh(&mut self) {
        let keep = self.selected_paths();
        let lead = self.lead_item().map(|it| it.path.clone());
        let scroll = self.scroll_y;
        // The old list stays on screen until the new one arrives. A listing already
        // pending keeps its own plan (e.g. a reveal), since the old list is stale.
        if !self.loading {
            self.after_load = AfterLoad { select: keep, lead, scroll: Some(scroll), ..Default::default() };
        }
        self.start_listing(None);
    }

    /// Select every listed item whose path is in `paths`; `lead` becomes the focused one.
    fn select_paths(&mut self, paths: &[PathBuf], lead: Option<&Path>, reveal: bool) {
        if paths.is_empty() {
            return;
        }
        for e in &mut self.entries {
            e.sel = paths.iter().any(|p| paths_equal(p, &e.path));
        }
        let lead_pos = lead
            .and_then(|l| self.filtered.iter().position(|&ei| paths_equal(&self.entries[ei].path, l)))
            .or_else(|| self.filtered.iter().position(|&ei| self.entries[ei].sel));
        self.selected = lead_pos;
        self.anchor = lead_pos;
        if reveal {
            self.ensure_selected_visible();
        }
    }

    fn sort_and_filter(&mut self) {
        let lead_path = self.selected.and_then(|f| self.filtered.get(f)).map(|&e| self.entries[e].path.clone());
        let anchor_path = self.anchor.and_then(|f| self.filtered.get(f)).map(|&e| self.entries[e].path.clone());
        let asc = self.sort_asc;
        let key = self.sort_key;
        self.entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let o = match key {
                    SortKey::Name => a.name_lower.cmp(&b.name_lower),
                    SortKey::Date => a.modified_secs.cmp(&b.modified_secs),
                    SortKey::Size => a.size.cmp(&b.size),
                    SortKey::Kind => a.kind.cmp(&b.kind).then_with(|| a.ext.cmp(&b.ext)),
                };
                let o = o.then_with(|| a.name_lower.cmp(&b.name_lower));
                if asc { o } else { o.reverse() }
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
        if !q.is_empty() {
            // Hidden by the filter: no longer selected.
            let mut visible = vec![false; self.entries.len()];
            for &i in &self.filtered {
                visible[i] = true;
            }
            for (i, e) in self.entries.iter_mut().enumerate() {
                if !visible[i] {
                    e.sel = false;
                }
            }
        }
        let find = |p: &Option<PathBuf>, v: &FinderView| {
            p.as_ref().and_then(|p| v.filtered.iter().position(|&e| &v.entries[e].path == p))
        };
        self.selected = find(&lead_path, self);
        self.anchor = find(&anchor_path, self);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll());
    }

    fn set_sort(&mut self, key: SortKey, toggle_same: bool) {
        if self.sort_key == key {
            if toggle_same {
                self.sort_asc = !self.sort_asc;
            }
        } else {
            self.sort_key = key;
            // Newest / largest first, like Finder.
            self.sort_asc = matches!(key, SortKey::Name | SortKey::Kind);
        }
        self.sort_and_filter();
        self.ensure_selected_visible();
    }

    fn set_grid(&mut self, grid: bool) {
        if self.grid_view == grid {
            return;
        }
        self.grid_view = grid;
        self.scroll_y = 0.0;
        self.ensure_selected_visible();
        let _ = config::update(|c| c.finder.grid_view = grid);
    }

    // ------------------------------------------------------------ selection

    fn is_sel(&self, fidx: usize) -> bool {
        self.filtered.get(fidx).map(|&e| self.entries[e].sel).unwrap_or(false)
    }

    fn set_sel(&mut self, fidx: usize, on: bool) {
        if let Some(&e) = self.filtered.get(fidx) {
            self.entries[e].sel = on;
        }
    }

    fn clear_sel(&mut self) {
        for e in &mut self.entries {
            e.sel = false;
        }
        self.selected = None;
        self.anchor = None;
    }

    fn select_only(&mut self, fidx: usize) {
        for e in &mut self.entries {
            e.sel = false;
        }
        self.set_sel(fidx, true);
        self.selected = Some(fidx);
        self.anchor = Some(fidx);
    }

    fn toggle_sel(&mut self, fidx: usize) {
        let on = !self.is_sel(fidx);
        self.set_sel(fidx, on);
        self.anchor = Some(fidx);
        if on {
            self.selected = Some(fidx);
        } else if self.selected == Some(fidx) {
            self.selected = (0..self.filtered.len()).find(|&i| self.is_sel(i));
        }
    }

    /// Select `a..=b`. `additive` keeps the current selection (Ctrl+Shift).
    fn select_range(&mut self, a: usize, b: usize, additive: bool) {
        if !additive {
            for e in &mut self.entries {
                e.sel = false;
            }
        }
        let (lo, hi) = (a.min(b), a.max(b));
        for i in lo..=hi.min(self.filtered.len().saturating_sub(1)) {
            self.set_sel(i, true);
        }
        self.selected = Some(b);
        self.anchor = Some(a);
    }

    fn select_all(&mut self) {
        for &e in &self.filtered {
            self.entries[e].sel = true;
        }
        if self.selected.is_none() && !self.filtered.is_empty() {
            self.selected = Some(0);
            self.anchor = Some(0);
        }
    }

    fn sel_count(&self) -> usize {
        self.filtered.iter().filter(|&&e| self.entries[e].sel).count()
    }

    fn selected_items(&self) -> Vec<FileItem> {
        self.filtered.iter().filter(|&&e| self.entries[e].sel).map(|&e| self.entries[e].clone()).collect()
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.filtered.iter().filter(|&&e| self.entries[e].sel).map(|&e| self.entries[e].path.clone()).collect()
    }

    /// The focused selected item, or the first selected one.
    fn lead_item(&self) -> Option<&FileItem> {
        if let Some(f) = self.selected {
            if let Some(&e) = self.filtered.get(f) {
                if self.entries[e].sel {
                    return Some(&self.entries[e]);
                }
            }
        }
        self.filtered.iter().map(|&e| &self.entries[e]).find(|e| e.sel)
    }

    /// The selected item when exactly one is selected.
    fn selected_item(&self) -> Option<&FileItem> {
        if self.sel_count() == 1 { self.lead_item() } else { None }
    }

    fn grid_cols(&self, main_w: f32) -> usize {
        ((main_w - 20.0) / 112.0).floor().clamp(3.0, 7.0) as usize
    }

    fn cur_grid_cols(&self) -> usize {
        let (w, h) = self.win_size();
        self.grid_cols(self.main_area(w, h).w)
    }

    fn content_height(&self) -> f32 {
        if self.grid_view {
            let cols = self.cur_grid_cols();
            let rows = (self.filtered.len() + cols - 1) / cols;
            (rows as f32) * GRID_CELL_H + 16.0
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

    fn ensure_selected_visible(&mut self) {
        let Some(sel) = self.selected else { return };
        let (top, bottom) = if self.grid_view {
            let row = sel / self.cur_grid_cols().max(1);
            let y = 8.0 + row as f32 * GRID_CELL_H;
            (y, y + GRID_CELL_H)
        } else {
            let y = sel as f32 * LIST_ROW_H;
            (y, y + LIST_ROW_H)
        };
        let vp = self.viewport_height();
        if top < self.scroll_y {
            self.scroll_y = top - if self.grid_view { 8.0 } else { 0.0 };
        } else if bottom > self.scroll_y + vp {
            self.scroll_y = bottom - vp;
        }
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll());
    }

    /// Move the focus by `delta` items (clamped). Shift extends the selection from the anchor.
    fn move_selection(&mut self, delta: isize, extend: bool) {
        let n = self.filtered.len();
        if n == 0 {
            return;
        }
        let next = match self.selected {
            Some(s) => (s as isize + delta).clamp(0, n as isize - 1) as usize,
            None => {
                if delta < 0 { n - 1 } else { 0 }
            }
        };
        self.select_to(next, extend);
    }

    fn select_to(&mut self, fidx: usize, extend: bool) {
        if extend {
            let a = self.anchor.or(self.selected).unwrap_or(fidx);
            self.select_range(a, fidx, false);
        } else {
            self.select_only(fidx);
        }
        self.ensure_selected_visible();
    }

    fn page_items(&self) -> isize {
        if self.grid_view {
            let cols = self.cur_grid_cols();
            ((self.viewport_height() / GRID_CELL_H).floor().max(1.0) as usize * cols) as isize
        } else {
            (self.viewport_height() / LIST_ROW_H).floor().max(1.0) as isize
        }
    }

    fn breadcrumbs(&self) -> Vec<(String, PathBuf)> {
        use std::path::Component;
        let mut out = Vec::new();
        let mut acc = PathBuf::new();
        for comp in self.current_dir.components() {
            match comp {
                Component::Prefix(pre) => {
                    // Store "C:\" (not the drive-relative "C:") so clicking the root works.
                    let raw = pre.as_os_str().to_string_lossy().to_string();
                    acc = PathBuf::from(format!("{raw}\\"));
                    out.push((raw.trim_end_matches('\\').to_string(), acc.clone()));
                }
                Component::RootDir => {
                    if out.is_empty() {
                        acc.push("\\");
                        out.push(("\\".into(), acc.clone()));
                    }
                }
                other => {
                    acc.push(other.as_os_str());
                    let raw = other.as_os_str().to_string_lossy().to_string();
                    if !raw.is_empty() {
                        out.push((raw, acc.clone()));
                    }
                }
            }
        }
        out
    }

    /// Bottom path bar layout. When the crumbs don't fit, the first crumb, a "…" and
    /// as many trailing crumbs as fit are shown.
    fn crumb_layout(&self, w: f32, h: f32) -> Vec<(CrumbSlot, String, Rect)> {
        let crumbs = self.breadcrumbs();
        let font = Font::display_medium(11.0);
        let x0 = SIDEBAR_W + 12.0;
        let max_x = w - 230.0;
        let by = h - STATUS_H;
        let widths: Vec<f32> = crumbs.iter().map(|(l, _)| gfx::measure(l, font).0 + 12.0).collect();
        let total: f32 = widths.iter().map(|bw| bw + 12.0).sum();
        let mut out = Vec::new();
        let place = |slot: CrumbSlot, label: String, bw: f32, x: &mut f32, out: &mut Vec<(CrumbSlot, String, Rect)>| {
            out.push((slot, label, Rect::new(*x, by + 3.0, bw, STATUS_H - 6.0)));
            *x += bw + 12.0;
        };
        let mut x = x0;
        if x0 + total <= max_x || crumbs.len() <= 2 {
            for (i, (l, _)) in crumbs.iter().enumerate() {
                let bw = widths[i].min((max_x - x).max(24.0));
                if x >= max_x {
                    break;
                }
                place(CrumbSlot::Crumb(i), l.clone(), bw, &mut x, &mut out);
            }
            return out;
        }
        let ell_w = 24.0;
        let mut budget = max_x - x0 - (widths[0] + 12.0) - (ell_w + 12.0);
        let mut first_tail = crumbs.len();
        while first_tail > 1 && budget >= widths[first_tail - 1] + 12.0 {
            budget -= widths[first_tail - 1] + 12.0;
            first_tail -= 1;
        }
        if first_tail == crumbs.len() {
            first_tail = crumbs.len() - 1; // always show the current folder
        }
        place(CrumbSlot::Crumb(0), crumbs[0].0.clone(), widths[0], &mut x, &mut out);
        if first_tail > 1 {
            place(CrumbSlot::Ellipsis(first_tail - 1), "…".into(), ell_w, &mut x, &mut out);
        }
        for i in first_tail..crumbs.len() {
            let bw = widths[i].min((max_x - x).max(24.0));
            place(CrumbSlot::Crumb(i), crumbs[i].0.clone(), bw, &mut x, &mut out);
        }
        out
    }

    // ------------------------------------------------------------ sidebar layout

    fn sidebar_item(&self, hit: &Hit) -> Option<&SidebarItem> {
        match hit {
            Hit::SidebarFav(i) => self.favorites.get(*i),
            Hit::SidebarCloud(i) => self.clouds.get(*i),
            Hit::SidebarDrive(i) => self.drives.get(*i),
            _ => None,
        }
    }

    /// Sidebar rows in unscrolled window DIPs.
    fn sidebar_layout(&self) -> Vec<(SideRow, Rect)> {
        let mut out = Vec::new();
        let x = 10.0;
        let rw = SIDEBAR_W - 20.0;
        out.push((SideRow::Header("FAVORITES"), Rect::new(16.0, TOOLBAR_H + 4.0, 120.0, 16.0)));
        let mut y = TOOLBAR_H + 22.0;
        for i in 0..self.favorites.len() {
            out.push((SideRow::Item(Hit::SidebarFav(i)), Rect::new(x, y, rw, 28.0)));
            y += 30.0;
        }
        if !self.clouds.is_empty() {
            y += 8.0;
            out.push((SideRow::Header("CLOUD"), Rect::new(16.0, y, 120.0, 16.0)));
            y += 16.0;
            for i in 0..self.clouds.len() {
                out.push((SideRow::Item(Hit::SidebarCloud(i)), Rect::new(x, y, rw, 28.0)));
                y += 30.0;
            }
        }
        y += 8.0;
        out.push((SideRow::Header("LOCATIONS"), Rect::new(16.0, y, 120.0, 16.0)));
        y += 16.0;
        for (i, d) in self.drives.iter().enumerate() {
            let rh = if d.sub.is_empty() { 28.0 } else { 32.0 };
            out.push((SideRow::Item(Hit::SidebarDrive(i)), Rect::new(x, y, rw, rh)));
            y += rh + 2.0;
        }
        out
    }

    fn sidebar_max_scroll(&self, h: f32) -> f32 {
        let bottom = self.sidebar_layout().last().map(|(_, r)| r.bottom()).unwrap_or(0.0) + 10.0;
        (bottom - h).max(0.0)
    }
}

fn drive_root(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().chars().take(3).collect::<String>())
}

impl FinderView {
    fn show_window(&mut self, cx: &mut Ctx) {
        self.open_spring.snap(0.0);
        self.open_spring.set(1.0);
        self.glass.set_opacity(1.0);
        self.glass.show();
        self.glass.raise();
        cx.show(true);
        cx.focus();
        cx.animate();
        cx.invalidate();
        self.minimized = false;
        set_window_state(true, true);
    }

    fn open_at(&mut self, cx: &mut Ctx, path: Option<PathBuf>) {
        let already_visible = cx.is_visible();
        let was_minimized = self.minimized;
        let cfg = config::current().finder;
        self.grid_view = cfg.grid_view;
        if cfg.show_hidden != self.show_hidden {
            self.show_hidden = cfg.show_hidden;
            if was_minimized && path.is_none() {
                self.refresh();
            }
        }
        if path.is_some() || (!already_visible && !was_minimized) {
            self.favorites = build_favorites();
            self.request_places();
            let dir = path.unwrap_or_else(|| {
                if self.current_dir.is_dir() { self.current_dir.clone() } else { default_home() }
            });
            self.load_dir(dir, true);
        }

        self.hover = None;
        self.pressed = None;
        self.pressed_right = None;
        self.win_drag = None;
        if already_visible {
            self.raise(cx);
            return;
        }
        if !was_minimized {
            self.sync_window_bounds(cx);
        } else {
            self.clamp_to_work_area(cx);
        }
        self.show_window(cx);
    }

    fn raise(&mut self, cx: &mut Ctx) {
        self.glass.raise();
        cx.focus();
        cx.invalidate();
    }

    /// Select `target` inside its parent folder, opening/raising Finder as needed.
    fn reveal(&mut self, cx: &mut Ctx, target: PathBuf) {
        let Some(parent) = target.parent().map(|p| p.to_path_buf()).filter(|p| p.is_dir()) else {
            self.open_at(cx, Some(target));
            return;
        };
        self.open_at(cx, Some(parent.clone()));
        if !paths_equal(&self.current_dir, &parent) {
            return;
        }
        // open_at listed the folder without forcing the target in; list it again with it.
        self.load_dir_with(parent, false, Some(&target));
        self.show_inspector = true;
        self.after_load = AfterLoad { select: vec![target], reveal: true, ..Default::default() };
        cx.invalidate();
    }

    /// Route an `OpenFinder(path)` request: folders open, files are revealed,
    /// shortcuts to folders open their target.
    fn open_path(&mut self, cx: &mut Ctx, raw: &str) {
        let trimmed = raw.trim().trim_matches('"');
        if trimmed.is_empty() {
            self.open_at(cx, None);
            return;
        }
        let expanded = expand_user_path(trimmed);
        let path = PathBuf::from(&expanded);
        if path.is_dir() {
            self.open_at(cx, Some(path));
            return;
        }
        if path.is_file() {
            if expanded.to_ascii_lowercase().ends_with(".lnk") {
                if let Some(t) = apps::resolve_lnk_target(&expanded) {
                    let tp = PathBuf::from(&t);
                    if tp.is_dir() {
                        self.open_at(cx, Some(tp));
                        return;
                    }
                }
            }
            self.reveal(cx, path);
            return;
        }
        self.open_at(cx, None);
    }

    /// Drop transient pointer state (drags, bands, presses).
    fn reset_pointer(&mut self, cx: &mut Ctx) {
        if self.win_drag.take().is_some() || self.band.take().is_some() {
            cx.capture(false);
        }
        cx.kill_timer(TIMER_BAND);
        self.hover = None;
        self.pressed = None;
        self.pressed_right = None;
        self.defer_select = None;
        self.pending_double = false;
    }

    fn hide_menu(&self) {
        if let Some(m) = &self.menu {
            m.hide();
        }
    }

    fn minimize(&mut self, cx: &mut Ctx) {
        if !cx.is_visible() {
            return;
        }
        self.reset_pointer(cx);
        self.hide_menu();
        self.commit_rename(cx);
        self.search_focused = false;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
        self.minimized = true;
        set_window_state(true, false);
    }

    /// Win+E / dock / Spotlight: minimised -> restore, focused -> minimise,
    /// visible -> raise, closed -> open.
    fn toggle(&mut self, cx: &mut Ctx) {
        if self.minimized {
            self.open_at(cx, None);
        } else if cx.is_visible() {
            let fg = unsafe { GetForegroundWindow() };
            if fg == cx.hwnd() || fg == self.glass.hwnd {
                self.minimize(cx);
            } else {
                self.raise(cx);
            }
        } else {
            self.open_at(cx, None);
        }
    }

    fn sync_window_bounds(&self, cx: &mut Ctx) {
        let mon = monitor::primary();
        let s = mon.scale;
        let (ww, wh) = self.win_size();
        let w_px = (ww * s).round() as i32;
        let h_px = (wh * s).round() as i32;
        let x = mon.rect.left + (mon.width() - w_px) / 2;
        let y = (mon.rect.top + (mon.height() - h_px) / 2).max(mon.work.top);
        self.glass.set_bounds_px(x, y, w_px, h_px);
        cx.set_bounds_px(x, y, w_px, h_px);
    }

    /// Keep the title bar below the menu bar and the window on a monitor.
    fn clamp_to_work_area(&self, cx: &mut Ctx) {
        let (ox, oy) = cx.screen_origin();
        let s = cx.scale();
        let (dw, dh) = self.win_size();
        let w_px = (dw * s).round() as i32;
        let h_px = (dh * s).round() as i32;
        let mon = monitor::at(ox + w_px / 2, oy + 10);
        let nx = ox.clamp(mon.work.left - w_px + 120, (mon.work.right - 120).max(mon.work.left));
        let ny = oy.clamp(mon.work.top, (mon.work.bottom - 60).max(mon.work.top));
        if (nx, ny) != (ox, oy) {
            self.glass.set_bounds_px(nx, ny, w_px, h_px);
            cx.set_bounds_px(nx, ny, w_px, h_px);
        }
    }

    fn close(&mut self, cx: &mut Ctx) {
        self.reset_pointer(cx);
        self.hide_menu();
        self.commit_rename(cx);
        self.rename = None;
        self.search_focused = false;
        self.minimized = false;
        self.glass.hide();
        cx.hide();
        cx.stop_animating();
        cx.kill_timer(TIMER_FLASH);
        self.status_flash = None;
        // Drop entries when closed so Finder uses ~0 KB RAM while hidden.
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.filtered.clear();
        self.filtered.shrink_to_fit();
        self.selected = None;
        self.anchor = None;
        self.sel_meta = None;
        set_window_state(false, false);
    }

    fn flash(&mut self, cx: &mut Ctx, msg: String) {
        self.status_flash = Some((msg, Instant::now()));
        cx.set_timer(TIMER_FLASH, FLASH_MS);
        cx.invalidate();
    }

    /// Recompute the cached folder item count when the selection changed.
    fn refresh_sel_meta(&mut self) {
        let Some(item) = self.selected_item() else {
            self.sel_meta = None;
            return;
        };
        if !item.is_dir {
            self.sel_meta = None;
            return;
        }
        if self.sel_meta.as_ref().map(|(p, _)| p == &item.path).unwrap_or(false) {
            return;
        }
        let path = item.path.clone();
        // Counted on a worker: cloud and network folders can be slow to open.
        self.sel_meta = Some((path.clone(), "…".to_string()));
        let Some(hwnd) = window_hwnd() else { return };
        let raw = hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("kaa-finder-count".into()).spawn(move || {
            let label = match std::fs::read_dir(&path) {
                Ok(rd) => {
                    let cnt = rd.take(100).count();
                    if cnt >= 100 { "100+ items".to_string() } else { format!("{cnt} items") }
                }
                Err(_) => "—".to_string(),
            };
            post_box(raw, WM_FINDER_META, (path, label));
        });
    }

    /// Open one item: folders navigate, folder shortcuts follow, files launch.
    fn open_item(&mut self, cx: &mut Ctx, item: &FileItem) -> bool {
        if item.is_dir {
            self.load_dir(item.path.clone(), true);
            cx.invalidate();
            return true;
        }
        let p = item.path.to_string_lossy().into_owned();
        if item.ext == "lnk" {
            if let Some(t) = apps::resolve_lnk_target(&p) {
                let tp = PathBuf::from(&t);
                if tp.is_dir() {
                    self.load_dir(tp, true);
                    cx.invalidate();
                    return true;
                }
                if apps::is_explorer_spec(&t) {
                    return false; // a File Explorer shortcut inside Finder: already here
                }
            }
        }
        power::open(&p);
        false
    }

    fn activate_filtered(&mut self, cx: &mut Ctx, fidx: usize) {
        let Some(&eidx) = self.filtered.get(fidx) else { return };
        let Some(item) = self.entries.get(eidx).cloned() else { return };
        self.open_item(cx, &item);
    }

    /// Open the selection: files launch with their default app; a lone folder is entered.
    fn open_selection(&mut self, cx: &mut Ctx) {
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let files: Vec<&FileItem> = items.iter().filter(|i| !i.is_dir).collect();
        if files.is_empty() {
            let first = items[0].clone();
            self.open_item(cx, &first);
            return;
        }
        let mut navigated = false;
        for f in files.iter().take(16) {
            let f = (*f).clone();
            navigated |= self.open_item(cx, &f);
            if navigated {
                break;
            }
        }
        if !navigated && files.len() > 1 {
            self.flash(cx, format!("Opening {} items", files.len().min(16)));
        }
    }

    // ------------------------------------------------------------ file operations

    fn spawn_op(
        &mut self,
        cx: &mut Ctx,
        kind: OpKind,
        func: u32,
        from: Vec<PathBuf>,
        to: Option<PathBuf>,
        flags: u16,
        label: String,
        select: Vec<PathBuf>,
        clear_clipboard: bool,
    ) {
        if from.is_empty() {
            return;
        }
        let owner = cx.hwnd().0 as isize;
        let spawned = std::thread::Builder::new().name("kaa-finder-op".into()).spawn(move || {
            let ok = shell_file_op(HWND(owner as *mut _), func, &from, to.as_deref(), flags);
            post_box(owner, WM_FINDER_OP_DONE, OpDone { kind, ok, label, select, clear_clipboard });
        });
        if spawned.is_ok() {
            self.ops_running += 1;
        } else {
            if matches!(kind, OpKind::Trash | OpKind::Delete) {
                self.trash_running = false;
            }
            self.flash(cx, "Couldn't start the file operation".into());
        }
    }

    fn items_label(items: &[PathBuf]) -> String {
        match items {
            [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "item".into()),
            many => format!("{} items", many.len()),
        }
    }

    fn trash_selected(&mut self, cx: &mut Ctx, permanent: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() || self.trash_running {
            return;
        }
        self.trash_running = true;
        let label = Self::items_label(&paths);
        if permanent {
            // No FOF_NOCONFIRMATION: Windows asks before deleting for good.
            self.flash(cx, format!("Deleting {label}…"));
            self.spawn_op(cx, OpKind::Delete, FO_DELETE, paths, None, 0, label, Vec::new(), false);
        } else {
            self.flash(cx, format!("Moving {label} to Recycle Bin…"));
            let flags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING).0 as u16;
            self.spawn_op(cx, OpKind::Trash, FO_DELETE, paths, None, flags, label, Vec::new(), false);
        }
    }

    fn copy_selection(&mut self, cx: &mut Ctx, cut: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let label = Self::items_label(&paths);
        let ok = apps::clipboard_set_files(self.glass.hwnd, &paths, cut);
        let msg = match (ok, cut) {
            (false, _) => "Clipboard is busy".to_string(),
            (true, true) => format!("Cut {label}: paste to move"),
            (true, false) => format!("Copied {label}"),
        };
        self.flash(cx, msg);
    }

    fn copy_paths_as_text(&mut self, cx: &mut Ctx, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let text = if paths.len() == 1 {
            paths[0].to_string_lossy().into_owned()
        } else {
            paths.iter().map(|p| format!("\"{}\"", p.to_string_lossy())).collect::<Vec<_>>().join("\r\n")
        };
        let ok = apps::clipboard_set_text(self.glass.hwnd, &text);
        self.flash(cx, if ok { "Copied path to clipboard".into() } else { "Clipboard is busy".into() });
    }

    /// Paste clipboard files into `dest` (copy, or move when they were cut).
    fn paste_into(&mut self, cx: &mut Ctx, dest: PathBuf) {
        let Some((files, cut)) = apps::clipboard_get_files(self.glass.hwnd) else {
            self.flash(cx, "Nothing to paste".into());
            return;
        };
        let same_dir = files.iter().all(|f| f.parent().map(|p| paths_equal(p, &dest)).unwrap_or(false));
        let label = Self::items_label(&files);
        let select: Vec<PathBuf> = files.iter().filter_map(|f| f.file_name().map(|n| dest.join(n))).collect();
        if cut {
            if same_dir {
                return; // moving into the folder it is already in
            }
            self.flash(cx, format!("Moving {label}…"));
            let flags = FOF_ALLOWUNDO.0 as u16;
            self.spawn_op(cx, OpKind::Move, FO_MOVE, files, Some(dest), flags, label, select, true);
        } else {
            let mut flags = FOF_ALLOWUNDO.0 as u16;
            let select = if same_dir {
                flags |= FOF_RENAMEONCOLLISION.0 as u16; // "name - Copy", like Explorer
                Vec::new()
            } else {
                select
            };
            self.flash(cx, format!("Copying {label}…"));
            self.spawn_op(cx, OpKind::Copy, FO_COPY, files, Some(dest), flags, label, select, false);
        }
    }

    fn duplicate_selection(&mut self, cx: &mut Ctx) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let label = Self::items_label(&paths);
        let dest = self.current_dir.clone();
        let flags = (FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION).0 as u16;
        self.spawn_op(cx, OpKind::Duplicate, FO_COPY, paths, Some(dest), flags, label, Vec::new(), false);
    }

    /// Zip the selection next to it with the built-in tar.exe (bsdtar), on a worker.
    fn compress_selection(&mut self, cx: &mut Ctx) {
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let dir = self.current_dir.clone();
        let stem = if items.len() == 1 {
            let it = &items[0];
            if it.is_dir { it.name.clone() } else { it.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| it.name.clone()) }
        } else {
            "Archive".to_string()
        };
        let zip = unique_name(&dir, &stem, "zip");
        let names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        let owner = cx.hwnd().0 as isize;
        let label = zip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tar = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("tar.exe"));
        self.flash(cx, format!("Compressing to {label}…"));
        let spawned = std::thread::Builder::new().name("kaa-finder-zip".into()).spawn(move || {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new(tar);
            c.arg("-a").arg("-c").arg("-f").arg(&zip).arg("-C").arg(&dir);
            for n in &names {
                // A leading '-' or '@' would be read as an option.
                if n.starts_with('-') || n.starts_with('@') { c.arg(format!(".\\{n}")) } else { c.arg(n) };
            }
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            let ok = c.status().map(|s| s.success()).unwrap_or(false) && zip.exists();
            if !ok {
                let _ = std::fs::remove_file(&zip);
            }
            post_box(owner, WM_FINDER_OP_DONE, OpDone { kind: OpKind::Zip, ok, label, select: vec![zip], clear_clipboard: false });
        });
        if spawned.is_ok() {
            self.ops_running += 1;
        }
    }

    fn on_op_done(&mut self, cx: &mut Ctx, done: OpDone) {
        self.ops_running = self.ops_running.saturating_sub(1);
        if matches!(done.kind, OpKind::Trash | OpKind::Delete) {
            self.trash_running = false;
        }
        if done.ok && done.clear_clipboard {
            apps::clipboard_clear(self.glass.hwnd);
        }
        if !(cx.is_visible() || self.minimized) {
            return;
        }
        let OpDone { kind, ok, label, select, .. } = done;
        let sel_before = self.selected;
        let was_loading = self.loading;
        self.refresh();
        if !was_loading {
            if ok && !select.is_empty() {
                self.after_load.lead = select.first().cloned();
                self.after_load.select = select;
                self.after_load.reveal = true;
            } else if matches!(kind, OpKind::Trash | OpKind::Delete) && ok {
                if let Some(s) = sel_before {
                    self.after_load.select.clear();
                    self.after_load.select_index = Some(s);
                }
            }
        }
        let msg = match (kind, ok) {
            (OpKind::Trash, true) => format!("Moved {label} to Recycle Bin"),
            (OpKind::Trash, false) => format!("Couldn't move {label} to Recycle Bin"),
            (OpKind::Delete, true) => format!("Deleted {label}"),
            (OpKind::Delete, false) => "Delete cancelled".into(),
            (OpKind::Copy, true) => format!("Copied {label}"),
            (OpKind::Copy, false) => "Copy cancelled or failed".into(),
            (OpKind::Move, true) => format!("Moved {label}"),
            (OpKind::Move, false) => "Move cancelled or failed".into(),
            (OpKind::Rename, true) => format!("Renamed to {label}"),
            (OpKind::Rename, false) => "Couldn't rename".into(),
            (OpKind::Duplicate, true) => format!("Duplicated {label}"),
            (OpKind::Duplicate, false) => "Duplicate cancelled or failed".into(),
            (OpKind::Zip, true) => format!("Created {label}"),
            (OpKind::Zip, false) => "Couldn't create the ZIP file".into(),
        };
        self.flash(cx, msg);
    }

    fn create_new_folder(&mut self, cx: &mut Ctx) {
        let candidate = unique_name(&self.current_dir, "New Folder", "");
        match std::fs::create_dir(&candidate) {
            Ok(()) => {
                let dir = self.current_dir.clone();
                self.load_dir(dir, false);
                self.after_load = AfterLoad { select: vec![candidate], reveal: true, rename: true, ..Default::default() };
                cx.invalidate();
            }
            Err(e) => {
                let why = if e.kind() == std::io::ErrorKind::PermissionDenied { "Access denied" } else { "Couldn't create folder" };
                self.flash(cx, why.into());
            }
        }
    }

    fn create_new_text_file(&mut self, cx: &mut Ctx) {
        let candidate = unique_name(&self.current_dir, "New Text Document", "txt");
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(_) => {
                let dir = self.current_dir.clone();
                self.load_dir(dir, false);
                self.after_load = AfterLoad { select: vec![candidate], reveal: true, rename: true, ..Default::default() };
                cx.invalidate();
            }
            Err(e) => {
                let why = if e.kind() == std::io::ErrorKind::PermissionDenied { "Access denied" } else { "Couldn't create file" };
                self.flash(cx, why.into());
            }
        }
    }

    fn pin_to_sidebar(&mut self, cx: &mut Ctx, path: PathBuf) {
        let mut pins = load_pins();
        if pins.iter().any(|p| paths_equal(p, &path)) || self.favorites.iter().any(|f| paths_equal(&f.path, &path)) {
            return;
        }
        pins.push(path);
        if save_pins(&pins) {
            self.favorites = build_favorites();
            self.flash(cx, "Added to sidebar".into());
        }
    }

    fn unpin_from_sidebar(&mut self, cx: &mut Ctx, path: &Path) {
        let mut pins = load_pins();
        let before = pins.len();
        pins.retain(|p| !paths_equal(p, path));
        if pins.len() != before && save_pins(&pins) {
            self.favorites = build_favorites();
            self.side_scroll = self.side_scroll.min(self.sidebar_max_scroll(self.win_size().1));
            cx.invalidate();
        }
    }

    fn is_pinned(&self, path: &Path) -> bool {
        self.favorites.iter().any(|f| f.kind == SideKind::Pinned && paths_equal(&f.path, path))
    }

    // ------------------------------------------------------------ inline rename

    fn start_rename(&mut self, cx: &mut Ctx) {
        let Some(item) = self.selected_item().cloned() else { return };
        let text: Vec<char> = item.name.chars().collect();
        let stem_end = if item.is_dir {
            text.len()
        } else {
            match text.iter().rposition(|&c| c == '.') {
                Some(p) if p > 0 => p,
                _ => text.len(),
            }
        };
        self.search_focused = false;
        self.rename = Some(Rename { path: item.path.clone(), caret: stem_end, sel: Some((0, stem_end)), text });
        self.ensure_selected_visible();
        cx.invalidate();
    }

    fn rename_fidx(&self) -> Option<usize> {
        let r = self.rename.as_ref()?;
        self.filtered.iter().position(|&e| self.entries[e].path == r.path)
    }

    /// Where the rename box is drawn (window DIPs, scrolled).
    fn rename_rect(&self, w: f32, h: f32) -> Option<Rect> {
        let fidx = self.rename_fidx()?;
        let main = self.main_area(w, h);
        let r = self.item_rect(main, fidx);
        Some(if self.grid_view {
            Rect::new(r.x - 2.0, r.y + 62.0, r.w + 4.0, 24.0)
        } else {
            let (name_w, ..) = list_cols(main.w);
            Rect::new(r.x + 29.0, r.y + 2.0, name_w + 4.0, r.h - 4.0)
        })
    }

    fn cancel_rename(&mut self, cx: &mut Ctx) {
        if self.rename.take().is_some() {
            cx.invalidate();
        }
    }

    fn commit_rename(&mut self, cx: &mut Ctx) {
        let Some(r) = self.rename.take() else { return };
        cx.invalidate();
        let new_name: String = r.text.iter().collect::<String>().trim().trim_end_matches('.').to_string();
        let old_name = r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if new_name.is_empty() || new_name == old_name {
            return;
        }
        if new_name.contains(BAD_NAME_CHARS) {
            self.flash(cx, "A name can't contain \\ / : * ? \" < > |".into());
            return;
        }
        let Some(parent) = r.path.parent() else { return };
        let target = parent.join(&new_name);
        if !new_name.eq_ignore_ascii_case(&old_name) && target.exists() {
            self.flash(cx, format!("\"{new_name}\" already exists"));
            return;
        }
        let flags = FOF_ALLOWUNDO.0 as u16;
        self.spawn_op(cx, OpKind::Rename, FO_RENAME, vec![r.path.clone()], Some(target.clone()), flags, new_name, vec![target], false);
    }

    fn rename_delete_sel(r: &mut Rename) -> bool {
        if let Some((a, b)) = r.sel.take() {
            let (a, b) = (a.min(b), a.max(b).min(r.text.len()));
            if a < b {
                r.text.drain(a..b);
                r.caret = a;
                return true;
            }
        }
        false
    }

    fn rename_insert(&mut self, cx: &mut Ctx, s: &str) {
        let mut rejected = false;
        if let Some(r) = self.rename.as_mut() {
            Self::rename_delete_sel(r);
            for c in s.chars() {
                if c.is_control() {
                    continue;
                }
                if BAD_NAME_CHARS.contains(&c) {
                    rejected = true;
                    continue;
                }
                if r.text.len() >= 240 {
                    break;
                }
                r.text.insert(r.caret, c);
                r.caret += 1;
            }
        }
        if rejected {
            self.flash(cx, "A name can't contain \\ / : * ? \" < > |".into());
        }
        cx.invalidate();
    }

    /// Keys while the rename box is open. Returns true when consumed.
    fn rename_key(&mut self, cx: &mut Ctx, vk: u16) -> bool {
        if self.rename.is_none() {
            return false;
        }
        let ctrl = key_down(VK_CONTROL.0);
        if vk == VK_ESCAPE.0 {
            self.cancel_rename(cx);
            return true;
        }
        if vk == VK_RETURN.0 {
            self.commit_rename(cx);
            return true;
        }
        if ctrl && vk == VK_V.0 {
            if let Some(t) = apps::clipboard_get_text(self.glass.hwnd) {
                let line = t.lines().next().unwrap_or("").to_string();
                self.rename_insert(cx, &line);
            }
            return true;
        }
        let Some(r) = self.rename.as_mut() else { return false };
        let n = r.text.len();
        if ctrl && vk == VK_A.0 {
            r.sel = Some((0, n));
            r.caret = n;
        } else if ctrl && vk == VK_C.0 {
            let s: String = match r.sel {
                Some((a, b)) if a != b => r.text[a.min(b)..a.max(b)].iter().collect(),
                _ => r.text.iter().collect(),
            };
            let _ = apps::clipboard_set_text(self.glass.hwnd, &s);
        } else if vk == VK_LEFT.0 {
            r.caret = match r.sel.take() {
                Some((a, b)) if a != b => a.min(b),
                _ => r.caret.saturating_sub(1),
            };
        } else if vk == VK_RIGHT.0 {
            r.caret = match r.sel.take() {
                Some((a, b)) if a != b => a.max(b),
                _ => (r.caret + 1).min(n),
            };
        } else if vk == VK_HOME.0 {
            r.sel = None;
            r.caret = 0;
        } else if vk == VK_END.0 {
            r.sel = None;
            r.caret = n;
        } else if vk == VK_BACK.0 {
            if !Self::rename_delete_sel(r) && r.caret > 0 {
                r.caret -= 1;
                r.text.remove(r.caret);
            }
        } else if vk == VK_DELETE.0 {
            if !Self::rename_delete_sel(r) && r.caret < n {
                r.text.remove(r.caret);
            }
        } else {
            // Swallow everything else (Delete must not trash, arrows must not move the selection).
            return true;
        }
        cx.invalidate();
        true
    }
}

impl FinderView {
    // ------------------------------------------------------------ context menus

    fn ensure_menu(&mut self, cx: &mut Ctx) -> bool {
        if self.menu.is_none() {
            self.menu = FinderMenu::create(cx.hwnd()).ok();
        }
        self.menu.is_some()
    }

    fn show_menu(&mut self, cx: &mut Ctx, ctx: MenuCtx, rows: Vec<MenuRow>) {
        if rows.is_empty() || !self.ensure_menu(cx) {
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        self.menu_ctx = ctx;
        self.hover = None;
        cx.invalidate();
        if let Some(m) = &self.menu {
            m.show(rows, pt.x, pt.y);
        }
    }

    fn item_menu_rows(&self) -> Vec<MenuRow> {
        let items = self.selected_items();
        let n = items.len();
        if n == 0 {
            return Vec::new();
        }
        let single = (n == 1).then(|| items[0].clone());
        let single_dir = single.as_ref().filter(|i| i.is_dir);
        let single_file = single.as_ref().filter(|i| !i.is_dir);
        let it = |id, icon, label: &str| MenuRow::Item(MenuItem::new(id, icon, label));
        let mut rows = vec![MenuRow::Item(MenuItem::new(cmd::OPEN, '\u{E8E5}', "Open").hint("Enter"))];
        if single_file.is_some() {
            rows.push(it(cmd::OPEN_WITH, '\u{E7AC}', "Open With…"));
        }
        if single_dir.is_some() {
            rows.push(it(cmd::TERMINAL, '\u{E756}', "Open in Terminal"));
        }
        rows.push(MenuRow::Separator);
        rows.push(MenuRow::Item(MenuItem::new(cmd::INFO, '\u{E946}', "Get Info").hint("Alt+Enter")));
        rows.push(it(cmd::EXPLORER, '\u{E8A7}', "Show in Explorer"));
        rows.push(MenuRow::Separator);
        if single.is_some() {
            rows.push(MenuRow::Item(MenuItem::new(cmd::RENAME, '\u{E8AC}', "Rename").hint("F2")));
        }
        rows.push(MenuRow::Item(MenuItem::new(cmd::DUPLICATE, '\u{E8C8}', "Duplicate").hint("Ctrl+D")));
        let zip_label = match &single {
            Some(i) => format!("Compress \u{201C}{}\u{201D}", truncate(&i.name, 28)),
            None => format!("Compress {n} Items"),
        };
        rows.push(it(cmd::ZIP, '\u{F012}', &zip_label));
        if let Some(d) = single_dir {
            if self.is_pinned(&d.path) {
                rows.push(it(cmd::UNPIN, '\u{E77A}', "Remove from Sidebar"));
            } else if !self.favorites.iter().any(|f| paths_equal(&f.path, &d.path)) {
                rows.push(it(cmd::PIN, '\u{E718}', "Add to Sidebar"));
            }
        }
        rows.push(MenuRow::Separator);
        rows.push(MenuRow::Item(MenuItem::new(cmd::COPY, '\u{E8C8}', "Copy").hint("Ctrl+C")));
        rows.push(MenuRow::Item(MenuItem::new(cmd::CUT, '\u{E8C6}', "Cut").hint("Ctrl+X")));
        rows.push(it(cmd::COPY_PATH, '\u{E71B}', if n == 1 { "Copy as Path" } else { "Copy as Paths" }));
        rows.push(MenuRow::Separator);
        rows.push(MenuRow::Item(MenuItem::new(cmd::TRASH, '\u{E74D}', "Move to Trash").hint("Del").danger()));
        rows
    }

    fn background_menu_rows(&self) -> Vec<MenuRow> {
        let can_paste = apps::clipboard_has_files();
        let sort = |id, key, label: &str| MenuRow::Item(MenuItem::new(id, '\0', label).checked(self.sort_key == key));
        vec![
            MenuRow::Item(MenuItem::new(cmd::NEW_FOLDER, '\u{E8F4}', "New Folder").hint("Ctrl+Shift+N")),
            MenuRow::Item(MenuItem::new(cmd::NEW_FILE, '\u{E8A5}', "New Text File")),
            MenuRow::Separator,
            MenuRow::Item(MenuItem::new(cmd::PASTE, '\u{E77F}', "Paste").hint("Ctrl+V").enabled(can_paste)),
            MenuRow::Separator,
            sort(cmd::SORT_NAME, SortKey::Name, "Sort by Name"),
            sort(cmd::SORT_DATE, SortKey::Date, "Sort by Date Modified"),
            sort(cmd::SORT_SIZE, SortKey::Size, "Sort by Size"),
            sort(cmd::SORT_KIND, SortKey::Kind, "Sort by Kind"),
            MenuRow::Separator,
            MenuRow::Item(MenuItem::new(cmd::VIEW_LIST, '\0', "View as List").checked(!self.grid_view)),
            MenuRow::Item(MenuItem::new(cmd::VIEW_ICONS, '\0', "View as Icons").checked(self.grid_view)),
            MenuRow::Item(MenuItem::new(cmd::HIDDEN, '\0', "Show Hidden Files").checked(self.show_hidden)),
            MenuRow::Separator,
            MenuRow::Item(MenuItem::new(cmd::TERMINAL, '\u{E756}', "Open in Terminal")),
            MenuRow::Item(MenuItem::new(cmd::EXPLORER, '\u{E8A7}', "Show in Explorer")),
            MenuRow::Item(MenuItem::new(cmd::INFO, '\u{E946}', "Get Info")),
            MenuRow::Item(MenuItem::new(cmd::REFRESH, '\u{E72C}', "Refresh").hint("F5")),
        ]
    }

    fn sidebar_menu_rows(&self, hit: &Hit) -> Vec<MenuRow> {
        let Some(item) = self.sidebar_item(hit) else { return Vec::new() };
        let it = |id, icon, label: &str| MenuRow::Item(MenuItem::new(id, icon, label));
        if item.is_shell_uri {
            let empty = apps::recycle_bin_is_empty();
            return vec![
                it(cmd::OPEN, '\u{E8E5}', "Open"),
                MenuRow::Separator,
                MenuRow::Item(MenuItem::new(cmd::EMPTY_BIN, '\u{E74D}', "Empty Recycle Bin").enabled(!empty).danger()),
            ];
        }
        let mut rows = vec![
            it(cmd::OPEN, '\u{E8E5}', "Open"),
            it(cmd::TERMINAL, '\u{E756}', "Open in Terminal"),
            it(cmd::EXPLORER, '\u{E8A7}', "Show in Explorer"),
            it(cmd::INFO, '\u{E946}', "Get Info"),
        ];
        if apps::clipboard_has_files() {
            rows.push(it(cmd::PASTE, '\u{E77F}', "Paste Here"));
        }
        if matches!(item.kind, SideKind::Drive(PlaceKind::Removable) | SideKind::Drive(PlaceKind::Optical)) {
            rows.push(MenuRow::Separator);
            rows.push(it(cmd::EJECT, '\u{E74A}', "Eject"));
        }
        if item.kind == SideKind::Pinned {
            rows.push(MenuRow::Separator);
            rows.push(it(cmd::UNPIN, '\u{E77A}', "Remove from Sidebar"));
        }
        rows
    }

    /// The folder a menu command acts on when it is not about the selection.
    fn menu_folder(&self) -> Option<SidebarItem> {
        match &self.menu_ctx {
            MenuCtx::Sidebar(hit) => self.sidebar_item(hit).cloned(),
            _ => None,
        }
    }

    fn run_cmd(&mut self, cx: &mut Ctx, id: u32) {
        let owner = cx.hwnd();
        let ctx = self.menu_ctx.clone();
        let side = self.menu_folder();
        // Path a folder-level command targets: the sidebar item, or the current folder.
        let folder = side.as_ref().map(|s| s.path.clone()).unwrap_or_else(|| self.current_dir.clone());
        let on_items = ctx == MenuCtx::Items;
        match id {
            cmd::OPEN => match &side {
                Some(s) if s.is_shell_uri => power::open(&s.path.to_string_lossy()),
                Some(s) => {
                    self.load_dir(s.path.clone(), true);
                    cx.invalidate();
                }
                None => self.open_selection(cx),
            },
            cmd::OPEN_WITH => {
                if let Some(it) = self.selected_item() {
                    apps::shell_verb(owner, &it.path.to_string_lossy(), "openas");
                }
            }
            cmd::TERMINAL => {
                let dir = if on_items {
                    self.selected_item().filter(|i| i.is_dir).map(|i| i.path.clone()).unwrap_or_else(|| self.current_dir.clone())
                } else {
                    folder
                };
                open_terminal(dir.to_string_lossy().into_owned());
            }
            cmd::INFO => {
                let target = if on_items { self.lead_item().map(|i| i.path.clone()) } else { Some(folder) };
                if let Some(p) = target {
                    apps::shell_verb(owner, &p.to_string_lossy(), "properties");
                }
            }
            cmd::EXPLORER => {
                if on_items {
                    if let Some(it) = self.lead_item() {
                        apps::show_in_explorer(&it.path.to_string_lossy());
                    }
                } else {
                    apps::open_folder_in_explorer(&folder.to_string_lossy());
                }
            }
            cmd::RENAME => self.start_rename(cx),
            cmd::DUPLICATE => self.duplicate_selection(cx),
            cmd::ZIP => self.compress_selection(cx),
            cmd::PIN => {
                if let Some(it) = self.selected_item().filter(|i| i.is_dir) {
                    let p = it.path.clone();
                    self.pin_to_sidebar(cx, p);
                }
            }
            cmd::UNPIN => {
                let p = match &side {
                    Some(s) => Some(s.path.clone()),
                    None => self.selected_item().map(|i| i.path.clone()),
                };
                if let Some(p) = p {
                    self.unpin_from_sidebar(cx, &p);
                }
            }
            cmd::COPY => self.copy_selection(cx, false),
            cmd::CUT => self.copy_selection(cx, true),
            cmd::COPY_PATH => {
                let paths = self.selected_paths();
                self.copy_paths_as_text(cx, &paths);
            }
            cmd::TRASH => self.trash_selected(cx, false),
            cmd::NEW_FOLDER => self.create_new_folder(cx),
            cmd::NEW_FILE => self.create_new_text_file(cx),
            cmd::PASTE => self.paste_into(cx, folder),
            cmd::SORT_NAME => self.set_sort(SortKey::Name, false),
            cmd::SORT_DATE => self.set_sort(SortKey::Date, false),
            cmd::SORT_SIZE => self.set_sort(SortKey::Size, false),
            cmd::SORT_KIND => self.set_sort(SortKey::Kind, false),
            cmd::VIEW_LIST => self.set_grid(false),
            cmd::VIEW_ICONS => self.set_grid(true),
            cmd::HIDDEN => {
                let on = !self.show_hidden;
                self.show_hidden = on;
                let _ = config::update(|c| c.finder.show_hidden = on);
                self.refresh();
            }
            cmd::REFRESH => {
                self.request_places();
                self.refresh();
                self.flash(cx, "Refreshed".into());
            }
            cmd::EJECT => {
                if let Some(s) = &side {
                    apps::shell_verb(owner, &s.path.to_string_lossy(), "eject");
                    self.flash(cx, format!("Ejecting {}…", s.label));
                    if paths_equal(&drive_root(&self.current_dir), &s.path) {
                        self.load_dir(default_home(), true);
                    }
                }
            }
            cmd::EMPTY_BIN => apps::empty_recycle_bin(owner),
            _ => {}
        }
        cx.invalidate();
    }

    // ------------------------------------------------------------ hit testing

    fn hit_rects(&self, w: f32, h: f32) -> Vec<(Hit, Rect)> {
        let mut out = Vec::new();

        // Traffic lights
        out.push((Hit::CloseDot, Rect::new(14.0, 14.0, 16.0, 16.0)));
        out.push((Hit::MinDot, Rect::new(34.0, 14.0, 16.0, 16.0)));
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

        // Sidebar (scrolled, clipped below the toolbar)
        let (side_top, side_bottom) = (TOOLBAR_H, h - 6.0);
        for (row, r) in self.sidebar_layout() {
            if let SideRow::Item(hit) = row {
                let r = Rect::new(r.x, r.y - self.side_scroll, r.w, r.h);
                if let Some(r) = clip_y(r, side_top, side_bottom) {
                    out.push((hit, r));
                }
            }
        }

        // Main file area (item hit rects clipped to the visible viewport)
        let main = self.main_area(w, h);
        let vp = self.viewport_rect(w, h);
        if !self.grid_view {
            let (name_w, date_w, size_w, kind_w, show_kind) = list_cols(main.w);
            let x0 = main.x + 8.0;
            out.push((Hit::SortCol(SortKey::Name), Rect::new(x0, main.y, 32.0 + name_w, LIST_HDR_H)));
            let mut cx_col = x0 + 32.0 + name_w;
            out.push((Hit::SortCol(SortKey::Date), Rect::new(cx_col, main.y, date_w, LIST_HDR_H)));
            cx_col += date_w;
            out.push((Hit::SortCol(SortKey::Size), Rect::new(cx_col, main.y, size_w, LIST_HDR_H)));
            cx_col += size_w;
            if show_kind {
                out.push((Hit::SortCol(SortKey::Kind), Rect::new(cx_col, main.y, kind_w, LIST_HDR_H)));
            }
        }
        if self.load_error.is_none() {
            for fidx in self.visible_range(main) {
                if let Some(r) = clip_y(self.item_rect(main, fidx), vp.y, vp.bottom()) {
                    out.push((Hit::FileRow(fidx), r));
                }
            }
        }

        // Right Quick Look Inspector action buttons
        if self.show_inspector && self.sel_count() > 0 {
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
        for (slot, _, r) in self.crumb_layout(w, h) {
            let i = match slot {
                CrumbSlot::Crumb(i) | CrumbSlot::Ellipsis(i) => i,
            };
            out.push((Hit::Crumb(i), r));
        }

        // Anything else inside the file pane is empty space.
        out.push((Hit::Empty, vp));
        out
    }

    fn hit_test(&self, w: f32, h: f32, x: f32, y: f32) -> Option<Hit> {
        self.hit_rects(w, h).into_iter().find(|(_, r)| r.contains(x, y)).map(|(hit, _)| hit)
    }

    fn go_back(&mut self) -> bool {
        if self.history_idx > 0 {
            self.history_idx -= 1;
            let d = self.history[self.history_idx].clone();
            self.load_dir(d, false);
            true
        } else {
            false
        }
    }

    fn go_forward(&mut self) -> bool {
        if self.history_idx + 1 < self.history.len() {
            self.history_idx += 1;
            let d = self.history[self.history_idx].clone();
            self.load_dir(d, false);
            true
        } else {
            false
        }
    }

    fn go_up(&mut self) -> bool {
        let here = self.current_dir.clone();
        if let Some(parent) = here.parent().map(|p| p.to_path_buf()) {
            self.load_dir(parent, true);
            // Select the folder we came from, like macOS.
            self.after_load = AfterLoad { select: vec![here], reveal: true, ..Default::default() };
            true
        } else {
            false
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    let sa = a.to_string_lossy();
    let sb = b.to_string_lossy();
    sa.trim_end_matches('\\').eq_ignore_ascii_case(sb.trim_end_matches('\\'))
}

/// Expand `%VARS%` and a leading `~` in a user-supplied path.
fn expand_user_path(raw: &str) -> String {
    let mut s = raw.to_string();
    if s == "~" || s.starts_with("~\\") || s.starts_with("~/") {
        s = format!("{}{}", default_home().to_string_lossy(), &s[1..]);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            match std::env::var(name) {
                Ok(v) if !name.is_empty() => out.push_str(&v),
                _ => {
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn file_item(path: PathBuf, name: String, meta: &std::fs::Metadata) -> FileItem {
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
    FileItem {
        name_lower: name.to_ascii_lowercase(),
        name,
        path,
        is_dir,
        size: if is_dir { 0 } else { meta.len() },
        modified_secs,
        kind: kind.to_string(),
        ext,
        sel: false,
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
        // Text/icons drawn on a solid accent fill (dark on bright accents like Yellow).
        let on_acc = theme::accent_ink().alpha(t);

        // Main Liquid Glass Finder window
        p.draw_liquid_glass(Rect::new(0.0, 0.0, w, h), self.corner_r(), t, 0.40);

        // Left sidebar frosted tint + top toolbar hairline + bottom status hairline
        let sb_bg = if dark { Color::BLACK.alpha(0.18 * t) } else { Color::WHITE.alpha(0.32 * t) };
        if p.push_rrect_clip(Rect::new(0.0, 0.0, w, h), self.corner_r()) {
            p.fill_rect(Rect::new(0.0, 0.0, SIDEBAR_W, h), sb_bg);
            p.pop_rrect_clip();
        }
        p.line(SIDEBAR_W, 8.0, SIDEBAR_W, h - 8.0, 0.85, div_c);
        p.line(SIDEBAR_W, TOOLBAR_H + dy, w - 8.0, TOOLBAR_H + dy, 0.8, div_c);
        p.line(SIDEBAR_W, h - STATUS_H + dy, w - 8.0, h - STATUS_H + dy, 0.8, div_c);

        // Top-left macOS Traffic Lights
        let cy = 22.0 + dy;
        p.fill_circle(22.0, cy, 6.0, Color::hex(0xFF5F57).alpha(t));
        p.stroke_circle(22.0, cy, 5.7, 0.75, Color::hex(0xE0443E).alpha(0.85 * t));
        if self.hover == Some(Hit::CloseDot) {
            p.line(19.4, cy - 2.6, 24.6, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
            p.line(24.6, cy - 2.6, 19.4, cy + 2.6, 1.35, Color::hex(0x4D0000).alpha(t));
        }
        p.fill_circle(42.0, cy, 6.0, Color::hex(0xFEBC2E).alpha(t));
        p.stroke_circle(42.0, cy, 5.7, 0.75, Color::hex(0xDEA123).alpha(0.85 * t));
        if self.hover == Some(Hit::MinDot) {
            p.line(39.2, cy, 44.8, cy, 1.3, Color::hex(0x5A3A00).alpha(t));
        }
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
            p.icon(glyph, r, 12.0, if active { on_acc } else { sub });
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
        let side_clip = Rect::new(0.0, TOOLBAR_H, SIDEBAR_W, (h - TOOLBAR_H - 6.0).max(0.0));
        p.push_clip(side_clip);
        let menu_hit = match &self.menu_ctx {
            MenuCtx::Sidebar(hit) if self.menu.as_ref().map(|m| m.is_visible()).unwrap_or(false) => Some(hit.clone()),
            _ => None,
        };
        for (row, r) in self.sidebar_layout() {
            let r = Rect::new(r.x, r.y - self.side_scroll + dy, r.w, r.h);
            if r.bottom() < side_clip.y || r.y > side_clip.bottom() {
                continue;
            }
            let hit = match row {
                SideRow::Header(label) => {
                    p.text(label, r, Font::display_semibold(9.5), muted, Align::Left);
                    continue;
                }
                SideRow::Item(hit) => hit,
            };
            let Some(item) = self.sidebar_item(&hit) else { continue };
            let active = !item.is_shell_uri && paths_equal(&self.current_dir, &item.path);
            let hov = self.hover.as_ref() == Some(&hit) || menu_hit.as_ref() == Some(&hit);
            if active {
                p.fill_rrect(r, 8.0, accent.alpha(0.86 * t));
            } else if hov {
                p.fill_rrect(r, 8.0, hov_c);
            }
            if menu_hit.as_ref() == Some(&hit) {
                p.stroke_rrect(r.inset(0.5), 8.0, 1.2, accent.alpha(0.9 * t));
            }
            let icon_c = if active {
                on_acc
            } else if matches!(item.kind, SideKind::Drive(PlaceKind::Fixed)) {
                sub
            } else {
                Color::hex(item.color).alpha(t)
            };
            p.icon(item.icon, Rect::new(r.x + 6.0, r.y, 20.0, r.h), 13.0, icon_c);
            let lbl_c = if active { on_acc } else { ink };
            let text_w = r.w - 36.0;
            if item.sub.is_empty() {
                let tr = Rect::new(r.x + 30.0, r.y, text_w, r.h);
                p.push_clip(tr);
                p.text(&item.label, tr, if active { Font::display_semibold(12.0) } else { Font::display_medium(12.0) }, lbl_c, Align::Left);
                p.pop_clip();
            } else {
                let tr = Rect::new(r.x + 30.0, r.y + 2.0, text_w, 15.0);
                p.push_clip(tr);
                p.text(&item.label, tr, Font::display_medium(11.5), lbl_c, Align::Left);
                p.pop_clip();
                let sr = Rect::new(r.x + 30.0, r.y + 16.0, text_w, 13.0);
                p.text(&item.sub, sr, Font::ui(9.5), if active { on_acc.mul_alpha(0.82) } else { muted }, Align::Left);
            }
        }
        p.pop_clip();

        // -------------------------------------------------------- Main File Pane
        let main = self.main_area(w, h);
        let main_s = Rect::new(main.x, main.y + dy, main.w, main.h);
        let rename_fidx = self.rename_fidx();

        if let Some(err) = &self.load_error {
            p.icon('\u{E72E}', Rect::new(main_s.cx() - 20.0, main_s.cy() - 46.0, 40.0, 40.0), 24.0, muted);
            p.text(err, Rect::new(main_s.x, main_s.cy() - 4.0, main_s.w, 22.0), Font::display_medium(13.5), dim, Align::Center);
        } else if self.loading && self.entries.is_empty() {
            // Quiet for the first moment so fast folders don't flash a message.
            let slow = self.loading_since.map(|t| t.elapsed().as_millis() >= LOADING_DELAY_MS as u128).unwrap_or(false);
            if slow {
                p.text("Loading…", main_s, Font::display_medium(13.5), muted, Align::Center);
            }
        } else if self.filtered.is_empty() {
            let msg = if self.search.is_empty() { "This folder is empty" } else { "No matching items" };
            p.text(msg, main_s, Font::display_medium(13.5), muted, Align::Center);
        } else if self.grid_view {
            p.push_clip(main_s);
            for fidx in self.visible_range(main) {
                let eidx = self.filtered[fidx];
                let r0 = self.item_rect(main, fidx);
                let r = Rect::new(r0.x, r0.y + dy, r0.w, r0.h);
                let item = &self.entries[eidx];
                let sel = item.sel;
                let hov = self.hover == Some(Hit::FileRow(fidx));
                if sel {
                    p.fill_rrect(r, 12.0, accent.alpha(0.26 * t));
                    p.stroke_rrect(r, 12.0, 1.1, accent.alpha(0.75 * t));
                } else if hov {
                    p.fill_rrect(r, 12.0, hov_c);
                }
                let ic_r = Rect::new(r.cx() - 25.0, r.y + 10.0, 50.0, 48.0);
                draw_file_icon(p, item, ic_r, t);

                if rename_fidx == Some(fidx) {
                    continue; // drawn by the rename box
                }
                let lbl_r = Rect::new(r.x + 4.0, ic_r.bottom() + 6.0, r.w - 8.0, 22.0);
                if sel {
                    p.fill_rrect(Rect::new(lbl_r.x + 2.0, lbl_r.y + 1.0, lbl_r.w - 4.0, 20.0), 6.0, accent.alpha(0.92 * t));
                }
                p.push_clip(lbl_r);
                p.text(&item.name, lbl_r, Font::display_medium(11.0), if sel { on_acc } else { ink }, Align::Center);
                p.pop_clip();
            }
            p.pop_clip();
        } else {
            // List View Header (click a column to sort, again to reverse)
            let hdr = Rect::new(main_s.x, main_s.y, main_s.w, LIST_HDR_H);
            p.line(hdr.x + 8.0, hdr.bottom(), hdr.right() - 8.0, hdr.bottom(), 0.75, div_c);
            let (name_w, date_w, size_w, kind_w, show_kind) = list_cols(main.w);
            let arrow = if self.sort_asc { " ▴" } else { " ▾" };
            let col_label = |key: SortKey, base: &str| if self.sort_key == key { format!("{base}{arrow}") } else { base.to_string() };
            let col_c = |key: SortKey| if self.sort_key == key { sub } else { muted };
            let hdr_hover = |key: SortKey, r: Rect, p: &mut Painter| {
                if self.hover == Some(Hit::SortCol(key)) {
                    p.fill_rrect(r.inset(2.0), 6.0, hov_c);
                }
            };
            let x0 = hdr.x + 8.0;
            let name_r = Rect::new(x0, hdr.y, 32.0 + name_w, hdr.h);
            hdr_hover(SortKey::Name, name_r, p);
            p.text(&col_label(SortKey::Name, "Name"), Rect::new(hdr.x + 40.0, hdr.y, name_w, hdr.h), Font::display_semibold(10.5), col_c(SortKey::Name), Align::Left);
            let mut cx_col = x0 + 32.0 + name_w;
            let date_r = Rect::new(cx_col, hdr.y, date_w, hdr.h);
            hdr_hover(SortKey::Date, date_r, p);
            p.text(&col_label(SortKey::Date, "Modified"), date_r, Font::display_semibold(10.5), col_c(SortKey::Date), Align::Right);
            cx_col += date_w;
            let size_r = Rect::new(cx_col, hdr.y, size_w, hdr.h);
            hdr_hover(SortKey::Size, size_r, p);
            p.text(&col_label(SortKey::Size, "Size"), size_r, Font::display_semibold(10.5), col_c(SortKey::Size), Align::Right);
            cx_col += size_w;
            if show_kind {
                let kind_r = Rect::new(cx_col, hdr.y, kind_w, hdr.h);
                hdr_hover(SortKey::Kind, kind_r, p);
                p.text(&col_label(SortKey::Kind, "Kind"), Rect::new(cx_col + 10.0, hdr.y, kind_w - 16.0, hdr.h), Font::display_semibold(10.5), col_c(SortKey::Kind), Align::Left);
            }

            let list_vp = Rect::new(main_s.x, main_s.y + LIST_HDR_H, main_s.w, (main_s.h - LIST_HDR_H).max(0.0));
            p.push_clip(list_vp);
            for fidx in self.visible_range(main) {
                let r0 = self.item_rect(main, fidx);
                let r = Rect::new(r0.x, r0.y + dy, r0.w, r0.h);
                let item = &self.entries[self.filtered[fidx]];
                let sel = item.sel;
                let hov = self.hover == Some(Hit::FileRow(fidx));
                if sel {
                    // Adjacent selected rows merge into one block, like Finder.
                    p.fill_rrect(r, 8.0, accent.alpha(0.88 * t));
                    if self.is_sel(fidx + 1) {
                        p.fill_rect(Rect::new(r.x, r.bottom() - 8.0, r.w, 10.0), accent.alpha(0.88 * t));
                    }
                } else if hov {
                    p.fill_rrect(r, 8.0, hov_c);
                } else if fidx % 2 == 1 {
                    let stripe = if dark { Color::WHITE.alpha(0.025 * t) } else { Color::hexa(0x141C2E, 0.025 * t) };
                    p.fill_rrect(r, 6.0, stripe);
                }

                let ic_r = Rect::new(r.x + 6.0, r.cy() - 9.5, 20.0, 19.0);
                draw_file_icon(p, item, ic_r, t);

                let fg = if sel { on_acc } else { ink };
                let fg_dim = if sel { on_acc.mul_alpha(0.82) } else { dim };

                if rename_fidx != Some(fidx) {
                    let nr = Rect::new(r.x + 32.0, r.y, name_w, r.h);
                    p.push_clip(nr);
                    p.text(&item.name, nr, Font::display_medium(12.0), fg, Align::Left);
                    p.pop_clip();
                }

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

        // Inline rename box
        if let (Some(r), Some(rb)) = (&self.rename, self.rename_rect(w, h)) {
            let vp = self.viewport_rect(w, h);
            if rb.bottom() > vp.y && rb.y < vp.bottom() {
                let rb = Rect::new(rb.x, rb.y + dy, rb.w, rb.h);
                let font = if self.grid_view { Font::display_medium(11.0) } else { Font::display_medium(12.0) };
                let bg = if dark { Color::hex(0x1C2130).alpha(0.98 * t) } else { Color::WHITE.alpha(0.98 * t) };
                let txt_c = if dark { Color::WHITE.alpha(t) } else { Color::hex(0x141824).alpha(t) };
                p.fill_rrect(rb, 5.0, bg);
                p.stroke_rrect(rb, 5.0, 1.6, accent.alpha(0.95 * t));
                let tr = Rect::new(rb.x + 5.0, rb.y, rb.w - 10.0, rb.h);
                let s: String = r.text.iter().collect();
                let prefix = |n: usize| -> f32 { gfx::measure(&r.text[..n.min(r.text.len())].iter().collect::<String>(), font).0 };
                let caret_x = prefix(r.caret);
                // Keep the caret in view for long names.
                let shift = (caret_x - (tr.w - 4.0)).max(0.0);
                p.push_clip(tr);
                if let Some((a, b)) = r.sel {
                    let (a, b) = (a.min(b), a.max(b));
                    if a != b {
                        let x0 = tr.x + prefix(a) - shift;
                        let x1 = tr.x + prefix(b) - shift;
                        p.fill_rect(Rect::new(x0, rb.y + 3.0, x1 - x0, rb.h - 6.0), accent.alpha(0.38 * t));
                    }
                }
                p.text(&s, Rect::new(tr.x - shift, tr.y, tr.w + shift + 400.0, tr.h), font, txt_c, Align::Left);
                let cxp = tr.x + caret_x - shift;
                p.line(cxp, rb.y + 4.0, cxp, rb.bottom() - 4.0, 1.2, txt_c);
                p.pop_clip();
            }
        }

        // Drop target under a drag from another window (or from Finder itself)
        if let Some(dh) = self.drop_hover.clone() {
            if let Some((_, r)) = self.hit_rects(w, h).into_iter().find(|(hh, _)| *hh == dh) {
                let clip = if matches!(dh, Hit::FileRow(_)) { Some(self.viewport_rect(w, h)) } else { None };
                if let Some(c) = clip {
                    p.push_clip(c);
                }
                p.fill_rrect(r, 8.0, accent.alpha(0.20 * t));
                p.stroke_rrect(r.inset(0.5), 8.0, 2.0, accent.alpha(0.95 * t));
                if clip.is_some() {
                    p.pop_clip();
                }
            }
        }

        // Rubber band
        if let Some(b) = &self.band {
            if b.moved {
                let vp = self.viewport_rect(w, h);
                let (x0, x1) = (b.x0.min(b.x1), b.x0.max(b.x1));
                let (y0, y1) = (b.y0.min(b.y1) - self.scroll_y, b.y0.max(b.y1) - self.scroll_y);
                let br = Rect::new(x0, y0.max(vp.y), x1 - x0, (y1.min(vp.bottom()) - y0.max(vp.y)).max(0.0));
                p.push_clip(vp);
                p.fill_rect(br, accent.alpha(0.16 * t));
                p.stroke_rrect(br, 1.0, 1.0, accent.alpha(0.75 * t));
                p.pop_clip();
            }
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
        let n_sel = self.sel_count();
        if self.show_inspector {
            let insp = self.inspector_area(w, h);
            let insp_s = Rect::new(insp.x, insp.y + dy, insp.w, insp.h);
            p.line(insp_s.x, insp_s.y + 6.0, insp_s.x, insp_s.bottom() - 6.0, 0.8, div_c);

            let single = self.selected_item().cloned();
            if n_sel > 0 {
                let ic = Rect::new(insp_s.cx() - 36.0, insp_s.y + 22.0, 72.0, 68.0);
                let (title, kind_line) = match &single {
                    Some(item) => {
                        draw_file_icon(p, item, ic, t);
                        (item.name.clone(), item.kind.clone())
                    }
                    None => {
                        // A small stack of the first selected items.
                        let items = self.selected_items();
                        for (k, it) in items.iter().take(3).enumerate().rev() {
                            let off = k as f32 * 7.0;
                            draw_file_icon(p, it, Rect::new(ic.x + 10.0 - off, ic.y + 8.0 - off * 0.6, 52.0, 50.0), t * (1.0 - k as f32 * 0.18));
                        }
                        let total: u64 = items.iter().filter(|i| !i.is_dir).map(|i| i.size).sum();
                        let dirs = items.iter().filter(|i| i.is_dir).count();
                        let kind = if dirs == 0 {
                            fmt_size(total)
                        } else if dirs == items.len() {
                            format!("{dirs} folders")
                        } else {
                            format!("{} files, {} folders", items.len() - dirs, dirs)
                        };
                        (format!("{n_sel} items"), kind)
                    }
                };

                let nr = Rect::new(insp_s.x + 12.0, ic.bottom() + 12.0, insp_s.w - 24.0, 20.0);
                p.push_clip(nr);
                p.text(&title, nr, Font::display_semibold(13.0), ink, Align::Center);
                p.pop_clip();
                p.text(&kind_line, Rect::new(insp_s.x + 12.0, nr.bottom() + 2.0, insp_s.w - 24.0, 16.0), Font::ui(11.0), dim, Align::Center);

                let div_y = nr.bottom() + 26.0;
                p.line(insp_s.x + 14.0, div_y, insp_s.right() - 14.0, div_y, 0.75, div_c);

                if let Some(item) = &single {
                    let sz_val = if item.is_dir {
                        match &self.sel_meta {
                            Some((p, label)) if p == &item.path => label.clone(),
                            _ => "—".to_string(),
                        }
                    } else {
                        fmt_size(item.size)
                    };
                    let mut my = div_y + 10.0;
                    for (k, v) in [("Size", sz_val.as_str()), ("Modified", &fmt_rel_date(item.modified_secs))] {
                        p.text(k, Rect::new(insp_s.x + 14.0, my, 62.0, 18.0), Font::ui(11.0), muted, Align::Left);
                        p.text(v, Rect::new(insp_s.x + 76.0, my, insp_s.w - 90.0, 18.0), Font::display_medium(11.0), sub, Align::Right);
                        my += 22.0;
                    }
                }

                // Action buttons
                let bx = insp_s.x + 14.0;
                let bw = insp_s.w - 28.0;
                let mut by = insp_s.bottom() - 166.0;
                let open_label = match &single {
                    Some(i) if i.is_dir => "Open Folder",
                    Some(_) => "Open File",
                    None => "Open Items",
                };
                for (hit, icon, label, danger) in [
                    (Hit::ActOpen, '\u{E8E5}', open_label, false),
                    (Hit::ActTerminal, '\u{E756}', "Open in Terminal", false),
                    (Hit::ActCopyPath, '\u{E8C8}', if n_sel > 1 { "Copy Paths" } else { "Copy Path" }, false),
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
                    let ink_on = if danger { Color::WHITE.alpha(t) } else { on_acc };
                    let ic_c = if hov { ink_on } else if danger { theme::APPLE_RED.alpha(t) } else { accent.alpha(t) };
                    let tx_c = if hov { ink_on } else if danger { theme::APPLE_RED.alpha(t) } else { ink };
                    p.icon(icon, Rect::new(br.x + 8.0, br.y, 18.0, br.h), 12.0, ic_c);
                    p.text(label, Rect::new(br.x + 30.0, br.y, br.w - 38.0, br.h), Font::display_medium(11.5), tx_c, Align::Left);
                    by += 32.0;
                }
            } else {
                p.icon('\u{E8B7}', Rect::new(insp_s.cx() - 24.0, insp_s.cy() - 44.0, 48.0, 48.0), 32.0, muted);
                p.text("Select an item", Rect::new(insp_s.x + 12.0, insp_s.cy() + 6.0, insp_s.w - 24.0, 18.0), Font::display_medium(12.0), dim, Align::Center);
                p.text("Right-click for more actions", Rect::new(insp_s.x + 12.0, insp_s.cy() + 24.0, insp_s.w - 24.0, 16.0), Font::ui(10.5), muted, Align::Center);
            }
        }

        // -------------------------------------------------------- Bottom macOS Path & Status Bar
        let by = h - STATUS_H + dy;
        let layout = self.crumb_layout(w, h);
        let n_slots = layout.len();
        for (k, (slot, lbl, r)) in layout.iter().enumerate() {
            let cr = Rect::new(r.x, r.y + dy, r.w, r.h);
            let idx = match slot {
                CrumbSlot::Crumb(i) | CrumbSlot::Ellipsis(i) => *i,
            };
            if self.hover == Some(Hit::Crumb(idx)) {
                p.fill_rrect(cr, 6.0, hov_c);
            }
            let last = k + 1 == n_slots;
            p.push_clip(cr);
            p.text(lbl, cr, Font::display_medium(11.0), if last { ink } else { dim }, Align::Center);
            p.pop_clip();
            if !last {
                p.text("›", Rect::new(cr.right(), by, 12.0, STATUS_H), Font::ui(11.0), muted, Align::Center);
            }
        }

        let flash = self.status_flash.as_ref().filter(|(_, when)| when.elapsed().as_secs() < 3).map(|(m, _)| m.clone());
        let status_txt = flash.unwrap_or_else(|| {
            let count = if n_sel > 0 {
                format!("{} of {} selected", n_sel, self.filtered.len())
            } else {
                format!("{} items", self.filtered.len())
            };
            if self.free_space_str.is_empty() { count } else { format!("{count}  ·  {}", self.free_space_str) }
        });
        p.text(&status_txt, Rect::new(w - 220.0, by, 206.0, STATUS_H), Font::ui(10.5), muted, Align::Right);
    }

    fn event(&mut self, cx: &mut Ctx, ev: &Event) {
        self.handle_event(cx, ev);
        if cx.is_visible() {
            self.refresh_sel_meta();
        }
        if self.loading && !self.loading_timer_set {
            self.loading_timer_set = true;
            cx.set_timer(TIMER_LOADING, LOADING_DELAY_MS);
        }
    }
}

impl FinderView {
    fn handle_event(&mut self, cx: &mut Ctx, ev: &Event) {
        match ev {
            Event::App(AppEvent::ToggleFinder) => self.toggle(cx),
            Event::App(AppEvent::OpenFinder(path)) => self.open_path(cx, path),
            Event::App(AppEvent::RevealInFinder(path)) => {
                let pb = PathBuf::from(expand_user_path(path.trim().trim_matches('"')));
                if pb.exists() {
                    self.reveal(cx, pb);
                } else {
                    self.open_at(cx, None);
                }
            }
            Event::App(AppEvent::CloseFinder) => {
                if cx.is_visible() || self.minimized {
                    self.close(cx);
                }
            }
            Event::App(AppEvent::ToggleExpandFinder) => {
                if cx.is_visible() {
                    self.toggle_expand(cx);
                }
            }
            Event::App(AppEvent::ThemeChanged) | Event::App(AppEvent::ConfigChanged) => {
                let cfg = config::current().finder;
                let reload = cfg.show_hidden != self.show_hidden;
                self.show_hidden = cfg.show_hidden;
                self.grid_view = cfg.grid_view;
                if cx.is_visible() {
                    if reload {
                        self.refresh();
                    }
                    cx.invalidate();
                }
            }
            Event::App(AppEvent::DisplayChanged) => {
                if cx.is_visible() {
                    self.clamp_to_work_area(cx);
                    self.request_places();
                    cx.invalidate();
                }
            }
            Event::Deactivated => {
                if self.win_drag.take().is_some() | self.band.take().is_some() | self.resize.take().is_some() {
                    cx.capture(false);
                    cx.kill_timer(TIMER_BAND);
                }
                self.pressed = None;
                self.pressed_right = None;
                self.defer_select = None;
                self.commit_rename(cx);
                cx.invalidate();
            }
            Event::Timer(TIMER_DND_REFRESH) => {
                cx.kill_timer(TIMER_DND_REFRESH);
                self.refresh();
                cx.invalidate();
            }
            Event::Timer(TIMER_FLASH) => {
                cx.kill_timer(TIMER_FLASH);
                self.status_flash = None;
                cx.invalidate();
            }
            Event::Timer(TIMER_BAND) => {
                if self.band.is_none() {
                    cx.kill_timer(TIMER_BAND);
                    return;
                }
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    let (ox, oy) = cx.screen_origin();
                    let s = cx.scale();
                    let (x, y) = ((pt.x - ox) as f32 / s, (pt.y - oy) as f32 / s);
                    self.update_band(cx, x, y);
                }
            }
            Event::MouseMove { x, y } => {
                if let Some((edges, ..)) = self.resize {
                    if !key_down(VK_LBUTTON.0) {
                        self.resize = None; // the button-up was lost
                        cx.capture(false);
                    } else {
                        Self::set_edge_cursor(edges);
                        self.update_resize(cx);
                    }
                    return;
                }
                if let Some((sx, sy, wx, wy)) = self.win_drag {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt).is_ok() } {
                        if (pt.x, pt.y) != (sx, sy) && self.zoom_restore.take().is_some() {
                            // Moved away from the filled position: rounded again, green zooms again.
                            let (dw, dh) = cx.size();
                            let s = cx.scale();
                            self.glass.set_visual_rect_radius_px(0.0, 0.0, dw * s, dh * s, WIN_R * s);
                            cx.invalidate();
                        }
                        let nx = wx + (pt.x - sx);
                        let mon = monitor::at(pt.x, pt.y);
                        // Never let the title bar slide under the menu bar.
                        let ny = (wy + (pt.y - sy)).max(mon.work.top);
                        let (dw, dh) = cx.size();
                        let s = cx.scale();
                        let w_px = (dw * s).round() as i32;
                        let h_px = (dh * s).round() as i32;
                        self.glass.set_bounds_px(nx, ny, w_px, h_px);
                        cx.set_bounds_px(nx, ny, w_px, h_px);
                    }
                    return;
                }
                if self.band.is_some() {
                    self.update_band(cx, *x, *y);
                    return;
                }
                if let Some((sx, sy)) = self.drag_from_pt {
                    if !key_down(VK_LBUTTON.0) {
                        self.drag_from_pt = None;
                    } else if (x - sx).abs() > 5.0 || (y - sy).abs() > 5.0 {
                        self.drag_from_pt = None;
                        let paths = self.selected_paths();
                        if !paths.is_empty() {
                            self.pressed = None;
                            self.defer_select = None;
                            self.last_down = None;
                            finder_dnd::start_drag(paths, self.current_dir.clone());
                            return;
                        }
                    }
                }
                let (w, h) = cx.size();
                let hit = self.hit_test(w, h, *x, *y);
                if hit != self.hover {
                    self.hover = hit;
                    cx.invalidate();
                }
            }
            Event::MouseLeave => {
                if self.win_drag.is_none() && self.band.is_none() && self.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            Event::MouseDown { x, y, button: Button::Left } => self.on_left_down(cx, *x, *y),
            Event::MouseUp { x, y, button: Button::Left } => self.on_left_up(cx, *x, *y),
            Event::MouseDown { x, y, button: Button::Right } => {
                let (w, h) = cx.size();
                if let Some(rb) = self.rename_rect(w, h) {
                    if !rb.contains(*x, *y) {
                        self.commit_rename(cx);
                    }
                }
                let hit = self.hit_test(w, h, *x, *y);
                if let Some(Hit::FileRow(f)) = hit {
                    // Right-click on an unselected item selects just it; on a selected one keeps the selection.
                    if !self.is_sel(f) {
                        self.select_only(f);
                    } else {
                        self.selected = Some(f);
                    }
                    cx.invalidate();
                }
                self.pressed_right = hit;
            }
            Event::MouseUp { x, y, button: Button::Right } => {
                let (w, h) = cx.size();
                let hit = self.hit_test(w, h, *x, *y);
                let pressed = self.pressed_right.take();
                if hit.is_none() || pressed != hit {
                    return;
                }
                match hit {
                    Some(Hit::FileRow(_)) => {
                        let rows = self.item_menu_rows();
                        self.show_menu(cx, MenuCtx::Items, rows);
                    }
                    Some(Hit::Empty) => {
                        if self.load_error.is_none() {
                            self.clear_sel();
                            let rows = self.background_menu_rows();
                            self.show_menu(cx, MenuCtx::Background, rows);
                        }
                    }
                    Some(h @ (Hit::SidebarFav(_) | Hit::SidebarCloud(_) | Hit::SidebarDrive(_))) => {
                        let rows = self.sidebar_menu_rows(&h);
                        self.show_menu(cx, MenuCtx::Sidebar(h), rows);
                    }
                    _ => {}
                }
            }
            Event::Wheel { x, delta, .. } => {
                if *x < SIDEBAR_W {
                    let (_, h) = cx.size();
                    let next = (self.side_scroll - delta * 60.0).clamp(0.0, self.sidebar_max_scroll(h));
                    if (next - self.side_scroll).abs() > 0.1 {
                        self.side_scroll = next;
                        self.hover = None;
                        cx.invalidate();
                    }
                    return;
                }
                let step = if self.grid_view { 68.0 } else { LIST_ROW_H * 2.5 };
                let next = (self.scroll_y - delta * step).clamp(0.0, self.max_scroll());
                if (next - self.scroll_y).abs() > 0.1 {
                    self.scroll_y = next;
                    // Rows moved under the pointer: drop the stale hover until the next move.
                    if matches!(self.hover, Some(Hit::FileRow(_))) {
                        self.hover = None;
                    }
                    cx.invalidate();
                }
            }
            Event::Tick { dt } => {
                self.open_spring.step(*dt);
                cx.invalidate();
                if self.open_spring.settled() {
                    cx.stop_animating();
                }
            }
            Event::Raw { msg, lparam, .. } if *msg == WM_FINDER_OP_DONE => {
                if let Some(done) = take_box::<OpDone>(*lparam) {
                    self.on_op_done(cx, *done);
                }
            }
            Event::Raw { msg, lparam, .. } if *msg == WM_FINDER_PLACES => {
                self.places_loading = false;
                if let Some(places) = take_box::<(Vec<Place>, Vec<Place>)>(*lparam) {
                    let (clouds, drives) = *places;
                    self.clouds = clouds.into_iter().map(SidebarItem::from_place).collect();
                    self.drives = drives.into_iter().map(SidebarItem::from_place).collect();
                    let (_, h) = cx.size();
                    self.side_scroll = self.side_scroll.min(self.sidebar_max_scroll(h));
                    if matches!(self.hover, Some(Hit::SidebarCloud(_) | Hit::SidebarDrive(_))) {
                        self.hover = None;
                    }
                    cx.invalidate();
                }
                if self.places_dirty && cx.is_visible() {
                    self.request_places();
                }
            }
            Event::Raw { msg, lparam, .. } if *msg == WM_SETCURSOR => {
                // Resize arrows along the edges (HTCLIENT = 1 in the low word).
                if (*lparam & 0xffff) == 1 {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt).is_ok() } {
                        let (ox, oy) = cx.screen_origin();
                        let s = cx.scale();
                        let (w, h) = cx.size();
                        let edges = self.resize.map(|r| r.0).unwrap_or_else(|| {
                            self.edge_at(w, h, (pt.x - ox) as f32 / s, (pt.y - oy) as f32 / s)
                        });
                        if edges != 0 {
                            Self::set_edge_cursor(edges);
                            cx.result(LRESULT(1));
                        }
                    }
                }
            }
            Event::Raw { msg, lparam, .. } if *msg == WM_FINDER_LIST => {
                if let Some(b) = take_box::<Listing>(*lparam) {
                    if self.apply_listing(*b) {
                        self.start_rename(cx);
                    }
                    cx.invalidate();
                }
            }
            Event::Raw { msg, lparam, .. } if *msg == WM_FINDER_META => {
                if let Some(b) = take_box::<(PathBuf, String)>(*lparam) {
                    let (path, label) = *b;
                    if let Some((p, l)) = self.sel_meta.as_mut() {
                        if *p == path {
                            *l = label;
                            cx.invalidate();
                        }
                    }
                }
            }
            Event::Timer(TIMER_LOADING) => {
                cx.kill_timer(TIMER_LOADING);
                self.loading_timer_set = false;
                cx.invalidate(); // paint shows "Loading…" if still waiting
            }
            Event::Raw { msg, lparam, .. } if *msg == WM_FINDER_FREE => {
                if let Some(b) = take_box::<(PathBuf, String)>(*lparam) {
                    let (dir, s) = *b;
                    if paths_equal(&dir, &self.current_dir) && self.free_space_str != s {
                        self.free_space_str = s;
                        cx.invalidate();
                    }
                }
            }
            Event::Raw { msg, .. } if *msg == WM_FINDER_MENU_PICK => {
                // The menu closed (picked, Escape, or clicked away).
                let (choice, refocus) = self.menu.as_ref().map(|m| m.take_result()).unwrap_or((None, false));
                if refocus && cx.is_visible() {
                    cx.focus();
                }
                if let Some(id) = choice {
                    self.run_cmd(cx, id);
                }
                cx.invalidate();
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_DEVICECHANGE => {
                // DBT_DEVICEARRIVAL / DBT_DEVICEREMOVECOMPLETE: a USB stick or volume came or went.
                if (*wparam == 0x8000 || *wparam == 0x8004) && cx.is_visible() {
                    self.request_places();
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_CHAR => {
                let ch = *wparam as u32;
                if self.rename.is_some() {
                    if let Some(c) = char::from_u32(ch) {
                        if !c.is_control() {
                            self.rename_insert(cx, &c.to_string());
                        }
                    }
                    return;
                }
                if key_down(VK_CONTROL.0) && !key_down(VK_MENU.0) {
                    return; // Ctrl+letter shortcuts, but let AltGr characters through
                }
                if self.search_focused {
                    if let Some(c) = char::from_u32(ch) {
                        if !c.is_control() && self.search.chars().count() < 48 {
                            self.search.push(c);
                            self.clear_sel();
                            self.sort_and_filter();
                            cx.invalidate();
                        }
                    }
                } else if let Some(c) = char::from_u32(ch) {
                    if c.is_ascii_alphanumeric() {
                        // Type-to-filter just like macOS Finder!
                        self.search_focused = true;
                        self.search.push(c);
                        self.clear_sel();
                        self.sort_and_filter();
                        cx.invalidate();
                    }
                }
            }
            Event::Raw { msg, wparam, .. } if *msg == WM_SYSKEYDOWN => {
                // Alt+Left / Alt+Right / Alt+Up / Alt+Enter arrive as WM_SYSKEYDOWN.
                let vk = *wparam as u16;
                let handled = if self.rename.is_some() {
                    false
                } else if vk == VK_LEFT.0 {
                    self.go_back();
                    true
                } else if vk == VK_RIGHT.0 {
                    self.go_forward();
                    true
                } else if vk == VK_UP.0 {
                    self.go_up();
                    true
                } else if vk == VK_RETURN.0 {
                    let target = self.lead_item().map(|i| i.path.clone()).unwrap_or_else(|| self.current_dir.clone());
                    apps::shell_verb(cx.hwnd(), &target.to_string_lossy(), "properties");
                    true
                } else {
                    false
                };
                if handled {
                    cx.invalidate();
                    cx.result(LRESULT(0));
                }
            }
            Event::Raw { msg, wparam, lparam } if *msg == WM_KEYDOWN => {
                // Bit 30: the key was already down (auto-repeat).
                let repeat = (*lparam >> 30) & 1 == 1;
                self.handle_key(cx, *wparam as u16, repeat);
            }
            Event::Raw { msg, wparam, lparam } if *msg == WM_FINDER_DND => {
                self.on_dnd(cx, *wparam, *lparam);
                cx.result(LRESULT(0));
            }
            Event::Resized => cx.invalidate(),
            _ => {}
        }
    }

    /// Drag and drop notifications from `finder_dnd` (see there).
    fn on_dnd(&mut self, cx: &mut Ctx, code: usize, lparam: isize) {
        match code {
            finder_dnd::DND_HOVER => {
                let (sx, sy) = finder_dnd::unpack_pt(lparam);
                let (ox, oy) = cx.screen_origin();
                let s = cx.scale();
                let (x, y) = ((sx - ox) as f32 / s, (sy - oy) as f32 / s);
                let (w, h) = cx.size();
                let hit = self.hit_test(w, h, x, y);
                // A folder row or a sidebar place takes the drop; anything else drops into the open folder.
                let (target, hl) = match &hit {
                    Some(Hit::FileRow(f)) => {
                        let item = self.filtered.get(*f).and_then(|e| self.entries.get(*e));
                        match item {
                            Some(it) if it.is_dir => (Some(it.path.clone()), hit.clone()),
                            _ => (Some(self.current_dir.clone()), None),
                        }
                    }
                    Some(h2 @ (Hit::SidebarFav(_) | Hit::SidebarCloud(_) | Hit::SidebarDrive(_))) => {
                        match self.sidebar_item(h2) {
                            Some(it) if !it.is_shell_uri && PathBuf::from(&it.path).is_dir() => {
                                (Some(PathBuf::from(&it.path)), hit.clone())
                            }
                            _ => (None, None),
                        }
                    }
                    _ => (Some(self.current_dir.clone()), None),
                };
                finder_dnd::set_target(target);
                if hl != self.drop_hover {
                    self.drop_hover = hl;
                    cx.invalidate();
                }
            }
            finder_dnd::DND_LEAVE => {
                finder_dnd::set_target(None);
                if self.drop_hover.take().is_some() {
                    cx.invalidate();
                }
            }
            finder_dnd::DND_DROPPED => {
                self.drop_hover = None;
                // The shell may copy in the background; look again once it has had time.
                self.refresh();
                cx.set_timer(TIMER_DND_REFRESH, 900);
                cx.invalidate();
            }
            _ => {
                // Our own outgoing drag ended (the mouse-up went to the drag loop).
                self.pressed = None;
                self.defer_select = None;
                self.drag_from_pt = None;
                self.refresh();
                cx.set_timer(TIMER_DND_REFRESH, 900);
                cx.invalidate();
            }
        }
    }

    fn on_left_down(&mut self, cx: &mut Ctx, x: f32, y: f32) {
        let (w, h) = cx.size();
        let edges = self.edge_at(w, h, x, y);
        if edges != 0 {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt).is_ok() } {
                self.commit_rename(cx);
                self.pressed = None;
                self.resize = Some((edges, pt.x, pt.y, self.current_bounds_px(cx)));
                Self::set_edge_cursor(edges);
                cx.capture(true);
                return;
            }
        }
        if let Some(rb) = self.rename_rect(w, h) {
            if rb.contains(x, y) {
                self.pressed = None;
                return; // clicks inside the rename box keep editing
            }
            self.commit_rename(cx);
        }
        let hit = self.hit_test(w, h, x, y);
        self.pressed = hit.clone();
        self.pending_double = false;
        self.defer_select = None;
        match hit {
            None if y < TOOLBAR_H => {
                // Double-click on empty title-bar space zooms, like macOS.
                let dbl_ms = unsafe { GetDoubleClickTime() }.clamp(200, 900) as u128;
                if self.last_title_down.take().map(|t| t.elapsed().as_millis() <= dbl_ms).unwrap_or(false) {
                    self.pressed = None;
                    self.toggle_expand(cx);
                    return;
                }
                self.last_title_down = Some(Instant::now());
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt).is_ok() } {
                    let (ox, oy) = cx.screen_origin();
                    self.win_drag = Some((pt.x, pt.y, ox, oy));
                    cx.capture(true);
                }
            }
            Some(Hit::FileRow(f)) => {
                let ctrl = key_down(VK_CONTROL.0);
                let shift = key_down(VK_SHIFT.0);
                let now = Instant::now();
                let dbl_ms = unsafe { GetDoubleClickTime() }.clamp(200, 900) as u128;
                let is_double = !ctrl
                    && !shift
                    && self
                        .last_down
                        .map(|(prev, t, px, py)| {
                            prev == f && now.duration_since(t).as_millis() <= dbl_ms && (px - x).abs() < 6.0 && (py - y).abs() < 6.0
                        })
                        .unwrap_or(false);
                if shift {
                    let a = self.anchor.or(self.selected).unwrap_or(f);
                    self.select_range(a, f, ctrl);
                } else if ctrl {
                    self.toggle_sel(f);
                } else if self.is_sel(f) && self.sel_count() > 1 && !is_double {
                    // Keep the group until release, so a click collapses it but a double-click opens it.
                    self.selected = Some(f);
                    self.defer_select = Some(f);
                } else {
                    self.select_only(f);
                }
                self.pending_double = is_double;
                self.last_down = if is_double { None } else { Some((f, now, x, y)) };
                // Moving far enough with the button held drags the selection out.
                self.drag_from_pt = if is_double || shift || !self.is_sel(f) { None } else { Some((x, y)) };
                self.search_focused = false;
                cx.invalidate();
            }
            Some(Hit::Empty) => {
                let ctrl = key_down(VK_CONTROL.0);
                let base = if ctrl { Some(self.entries.iter().map(|e| e.sel).collect()) } else { None };
                if !ctrl {
                    self.clear_sel();
                }
                self.band = Some(Band { x0: x, y0: y + self.scroll_y, x1: x, y1: y + self.scroll_y, base, moved: false });
                self.last_down = None;
                cx.capture(true);
                cx.invalidate();
            }
            _ => {}
        }
    }

    fn on_left_up(&mut self, cx: &mut Ctx, x: f32, y: f32) {
        if self.resize.take().is_some() {
            cx.capture(false);
            self.pressed = None;
            return;
        }
        if self.win_drag.take().is_some() {
            cx.capture(false);
            self.pressed = None;
            return;
        }
        if self.band.take().is_some() {
            cx.capture(false);
            cx.kill_timer(TIMER_BAND);
            self.pressed = None;
            let (w, h) = cx.size();
            self.hover = self.hit_test(w, h, x, y);
            cx.invalidate();
            return;
        }
        let (w, h) = cx.size();
        let hit = self.hit_test(w, h, x, y);
        let pressed = self.pressed.take();
        let defer = self.defer_select.take();
        let double = std::mem::take(&mut self.pending_double);
        self.search_focused = matches!(hit, Some(Hit::SearchBox) | Some(Hit::ClearSearch));
        let Some(hit) = hit else {
            cx.invalidate();
            return;
        };
        if pressed.as_ref() != Some(&hit) {
            // Pressed on one control and released on another: do nothing.
            cx.invalidate();
            return;
        }
        if let Hit::FileRow(f) = hit {
            if double {
                if self.sel_count() > 1 {
                    self.open_selection(cx);
                } else {
                    self.activate_filtered(cx, f);
                }
            } else if defer == Some(f) {
                self.select_only(f);
            }
            cx.invalidate();
            return;
        }
        self.on_click(cx, hit);
    }

    /// Extend the rubber band to the pointer, auto-scrolling past the viewport edges.
    fn update_band(&mut self, cx: &mut Ctx, x: f32, y: f32) {
        let (w, h) = cx.size();
        let main = self.main_area(w, h);
        let vp = self.viewport_rect(w, h);
        let mut scrolled = false;
        if y < vp.y || y > vp.bottom() {
            let d = if y < vp.y { -(vp.y - y).min(40.0) } else { (y - vp.bottom()).min(40.0) };
            let next = (self.scroll_y + d * 0.6).clamp(0.0, self.max_scroll());
            scrolled = (next - self.scroll_y).abs() > 0.1;
            self.scroll_y = next;
            cx.set_timer(TIMER_BAND, 30);
        } else {
            cx.kill_timer(TIMER_BAND);
        }
        let Some(b) = self.band.as_mut() else { return };
        let nx = x.clamp(vp.x, vp.right());
        let ny = y.clamp(vp.y, vp.bottom()) + self.scroll_y;
        if (nx - b.x1).abs() < 0.01 && (ny - b.y1).abs() < 0.01 && !scrolled {
            return;
        }
        b.x1 = nx;
        b.y1 = ny;
        if !b.moved && ((b.x1 - b.x0).abs() > 3.0 || (b.y1 - b.y0).abs() > 3.0) {
            b.moved = true;
        }
        if !b.moved {
            return;
        }
        // Band rect in window coordinates (content y -> window y).
        let band_r = Rect::new(
            b.x0.min(b.x1),
            b.y0.min(b.y1) - self.scroll_y,
            (b.x1 - b.x0).abs(),
            (b.y1 - b.y0).abs(),
        );
        let base = b.base.clone();
        let mut first_hit = None;
        for fidx in 0..self.filtered.len() {
            let e = self.filtered[fidx];
            let inside = rects_intersect(self.item_rect(main, fidx), band_r);
            let was = base.as_ref().and_then(|v| v.get(e).copied()).unwrap_or(false);
            // Ctrl+drag toggles items under the band against the earlier selection.
            let on = if base.is_some() { was ^ inside } else { inside };
            self.entries[e].sel = on;
            if inside && first_hit.is_none() {
                first_hit = Some(fidx);
            }
        }
        if let Some(f) = first_hit {
            self.selected = Some(f);
            self.anchor = Some(f);
        }
        cx.invalidate();
    }

    /// Green button / title double-click: fill the screen between the menu bar and the
    /// bottom of the work area, or go back to the size and place it had before.
    fn toggle_expand(&mut self, cx: &mut Ctx) {
        if let Some(prev) = self.zoom_restore.take() {
            self.apply_bounds_px(cx, prev);
        } else {
            let cur = self.current_bounds_px(cx);
            let mon = monitor::at(cur.0 + cur.2 / 2, cur.1 + 10);
            let wa = mon.work;
            self.zoom_restore = Some(cur);
            self.apply_bounds_px(cx, (wa.left, wa.top, wa.right - wa.left, wa.bottom - wa.top));
        }
        self.ensure_selected_visible();
        cx.invalidate();
    }

    fn handle_key(&mut self, cx: &mut Ctx, vk: u16, repeat: bool) {
        let ctrl = key_down(VK_CONTROL.0);
        let shift = key_down(VK_SHIFT.0);
        // Holding a key must not trash, paste, duplicate or open over and over.
        if repeat
            && ([VK_DELETE.0, VK_RETURN.0, VK_F2.0, VK_F5.0, VK_ESCAPE.0].contains(&vk)
                || (ctrl && [VK_C.0, VK_X.0, VK_V.0, VK_D.0, VK_N.0].contains(&vk)))
        {
            return;
        }
        if self.rename_key(cx, vk) {
            return;
        }

        if vk == VK_ESCAPE.0 {
            // Escape chain: clear search, leave the search box, clear selection.
            if !self.search.is_empty() {
                self.search.clear();
                self.sort_and_filter();
            } else if self.search_focused {
                self.search_focused = false;
            } else if self.sel_count() > 0 {
                self.clear_sel();
            }
            cx.invalidate();
            return;
        }
        if ctrl && vk == VK_F.0 {
            self.search_focused = true;
            cx.invalidate();
            return;
        }
        if ctrl && shift && vk == VK_N.0 {
            self.create_new_folder(cx);
            return;
        }
        if vk == VK_F5.0 {
            self.request_places();
            self.refresh();
            self.flash(cx, "Refreshed".into());
            return;
        }
        if !self.search_focused {
            if ctrl && vk == VK_A.0 {
                self.select_all();
                cx.invalidate();
                return;
            }
            if ctrl && vk == VK_C.0 {
                self.copy_selection(cx, false);
                return;
            }
            if ctrl && vk == VK_X.0 {
                self.copy_selection(cx, true);
                return;
            }
            if ctrl && vk == VK_V.0 {
                let d = self.current_dir.clone();
                self.paste_into(cx, d);
                return;
            }
            if ctrl && vk == VK_D.0 {
                self.duplicate_selection(cx);
                return;
            }
            if vk == VK_F2.0 {
                self.start_rename(cx);
                return;
            }
        }
        if vk == VK_BACK.0 {
            // While searching, Backspace only edits the search text.
            if self.search_focused || !self.search.is_empty() {
                if self.search.pop().is_some() {
                    self.sort_and_filter();
                }
            } else {
                self.go_up();
            }
            cx.invalidate();
            return;
        }
        if vk == VK_DELETE.0 && !self.search_focused {
            self.trash_selected(cx, shift);
            return;
        }
        if vk == VK_SPACE.0 && !self.search_focused {
            self.show_inspector = !self.show_inspector;
            self.ensure_selected_visible();
            cx.invalidate();
            return;
        }
        if vk == VK_RETURN.0 {
            if self.sel_count() > 0 {
                self.open_selection(cx);
            } else if self.search_focused && self.filtered.len() == 1 {
                self.activate_filtered(cx, 0);
            }
            cx.invalidate();
            return;
        }
        if ctrl && vk == VK_UP.0 {
            self.go_up();
            cx.invalidate();
            return;
        }
        if ctrl && vk == VK_DOWN.0 {
            if self.sel_count() > 0 {
                self.open_selection(cx);
            }
            return;
        }

        let cols = if self.grid_view { self.cur_grid_cols() as isize } else { 1 };
        let n = self.filtered.len();
        if n == 0 {
            return;
        }
        let moved = if vk == VK_DOWN.0 {
            self.move_selection(cols, shift);
            true
        } else if vk == VK_UP.0 {
            self.move_selection(-cols, shift);
            true
        } else if self.grid_view && vk == VK_RIGHT.0 {
            self.move_selection(1, shift);
            true
        } else if self.grid_view && vk == VK_LEFT.0 {
            self.move_selection(-1, shift);
            true
        } else if vk == VK_HOME.0 && !self.search_focused {
            self.select_to(0, shift);
            true
        } else if vk == VK_END.0 && !self.search_focused {
            self.select_to(n - 1, shift);
            true
        } else if vk == VK_NEXT.0 {
            let pg = self.page_items();
            self.move_selection(pg, shift);
            true
        } else if vk == VK_PRIOR.0 {
            let pg = self.page_items();
            self.move_selection(-pg, shift);
            true
        } else {
            false
        };
        if moved {
            cx.invalidate();
        }
    }

    fn on_click(&mut self, cx: &mut Ctx, hit: Hit) {
        match hit {
            Hit::CloseDot => self.close(cx),
            Hit::MinDot => self.minimize(cx),
            Hit::ExpandDot => self.toggle_expand(cx),
            Hit::NavBack => {
                if self.go_back() {
                    cx.invalidate();
                }
            }
            Hit::NavForward => {
                if self.go_forward() {
                    cx.invalidate();
                }
            }
            Hit::NavUp => {
                if self.go_up() {
                    cx.invalidate();
                }
            }
            Hit::ViewList => {
                self.set_grid(false);
                cx.invalidate();
            }
            Hit::ViewGrid => {
                self.set_grid(true);
                cx.invalidate();
            }
            Hit::ToggleInspector => {
                self.show_inspector = !self.show_inspector;
                self.ensure_selected_visible();
                cx.invalidate();
            }
            Hit::NewFolder => self.create_new_folder(cx),
            Hit::OpenExplorer => {
                // Explicit escape hatch to Windows File Explorer.
                let p = self.current_dir.to_string_lossy().into_owned();
                self.minimize(cx);
                apps::open_folder_in_explorer(&p);
            }
            Hit::SearchBox => cx.invalidate(),
            Hit::ClearSearch => {
                self.search.clear();
                self.sort_and_filter();
                cx.invalidate();
            }
            Hit::SortCol(key) => {
                self.set_sort(key, true);
                cx.invalidate();
            }
            Hit::SidebarFav(_) | Hit::SidebarCloud(_) | Hit::SidebarDrive(_) => {
                if let Some(item) = self.sidebar_item(&hit).cloned() {
                    if item.is_shell_uri {
                        power::open(&item.path.to_string_lossy());
                    } else if item.path.is_dir() {
                        self.load_dir(item.path, true);
                        cx.invalidate();
                    } else {
                        self.flash(cx, format!("{} is not available", item.label));
                        self.request_places();
                    }
                }
            }
            Hit::FileRow(_) | Hit::Empty => cx.invalidate(),
            Hit::Crumb(i) => {
                let crumbs = self.breadcrumbs();
                if let Some((_, path)) = crumbs.get(i) {
                    if !paths_equal(path, &self.current_dir) {
                        self.load_dir(path.clone(), true);
                    }
                    cx.invalidate();
                }
            }
            Hit::ActOpen => self.open_selection(cx),
            Hit::ActTerminal => {
                let dir = self
                    .selected_item()
                    .map(|it| if it.is_dir { it.path.clone() } else { self.current_dir.clone() })
                    .unwrap_or_else(|| self.current_dir.clone());
                open_terminal(dir.to_string_lossy().into_owned());
            }
            Hit::ActCopyPath => {
                let paths = self.selected_paths();
                self.copy_paths_as_text(cx, &paths);
            }
            Hit::ActReveal => {
                // Explicit escape hatch: select the item in Windows File Explorer.
                if let Some(it) = self.lead_item().cloned() {
                    let p = it.path.to_string_lossy().into_owned();
                    self.minimize(cx);
                    apps::show_in_explorer(&p);
                }
            }
            Hit::ActTrash => self.trash_selected(cx, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_names_skip_existing() {
        let dir = std::env::temp_dir().join(format!("kaa-finder-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = unique_name(&dir, "New Folder", "");
        assert_eq!(a.file_name().unwrap(), "New Folder");
        std::fs::create_dir_all(&a).unwrap();
        let b = unique_name(&dir, "New Folder", "");
        assert_eq!(b.file_name().unwrap(), "New Folder (2)");
        let c = unique_name(&dir, "Notes", "txt");
        assert_eq!(c.file_name().unwrap(), "Notes.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn double_null_lists() {
        let v = double_null(&[PathBuf::from("a"), PathBuf::from("b")]);
        assert_eq!(v, vec![b'a' as u16, 0, b'b' as u16, 0, 0]);
        assert_eq!(double_null(&[]), vec![0, 0]);
    }

    #[test]
    fn rects_overlap() {
        assert!(rects_intersect(Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(5.0, 5.0, 10.0, 10.0)));
        assert!(!rects_intersect(Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(11.0, 0.0, 5.0, 5.0)));
    }
}
