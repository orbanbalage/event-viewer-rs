//! The Win32 front end. All window code runs on the UI thread; it only reads the engine's caches.

use crate::dialog::{self, WM_APP_REFRESH};
use crate::dialogs::{self, FilterInput, FilterResult, LogPropsResult, PropertiesSource};
use crate::settings::{Settings, builtin_views_dir, views_dir};
use crate::timefmt::local_date_time;
use evcore::classic::{
    ClassicBackend, ClassicViewer, classic_viewer_status, launch_classic_viewer,
};
use evcore::customview::{CustomView, administrative_events, new_file_name};
use evcore::eventxml;
use evcore::filter::query_list;
use evcore::modern::{LogProperties, ModernBackend};
use evcore::summary::{LevelSummary, Summary};
use evcore::task::EventTask;
use evcore::{
    Backend, Column, Engine, ExportFormat, Level, LogId, LogNode, Notice, RowData, Sort,
    ViewFilter, ViewSpec,
};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DeleteObject, HBRUSH, HFONT, InvalidateRect, ScreenToClient,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    SystemParametersInfoForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, SetFocus, VK_C, VK_ESCAPE, VK_F, VK_F3, VK_F5, VK_O,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

const WM_APP_NOTICE: u32 = WM_APP + 1;
/// Results from the app's own background threads (log properties, clearing, ...).
const WM_APP_UI: u32 = WM_APP + 2;
/// Leave the overview for the event the user picked there.
const WM_APP_OPEN_KIND: u32 = WM_APP + 3;
/// Resource ID of the app icon in app.rc (MAKEINTRESOURCE(1)).
const APP_ICON_ID: usize = 1;

/// `--smoke-test`: open the default log, wait for rows to appear, close, and exit 0 (or 2 if no rows appeared).
/// CI runs this to catch crashes at launch and at exit.
static SMOKE_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ROWS_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const SMOKE_TIMER: usize = 1;
/// Checks every few seconds whether the open log has new events.
const NEW_EVENTS_TIMER: usize = 2;
const NEW_EVENTS_INTERVAL_MS: u32 = 5_000;
/// How many new events F5 looks through to find the selected one again.
const RESELECT_NEW_EVENTS: u64 = 2_000;
/// Process start, for `--timing`.
static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static TIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Command line: `[--log NAME] [--file PATH] [--timing] [--smoke-test]`.
fn arg_value(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

/// With `--timing`, records how long after launch the first rows were ready, in
/// `%TEMP%\event-viewer-rs-timing.txt` (and on stderr).
fn report_first_rows(log: &str) {
    if !TIMING.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let ms = START
        .get()
        .map(|s| s.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let line = format!("event-viewer-rs log={log} first_rows_ms={ms:.1}\n");
    eprint!("{line}");
    let _ = std::fs::write(
        std::env::temp_dir().join("event-viewer-rs-timing.txt"),
        line,
    );
}

const ID_TREE: usize = 100;
const ID_LIST: usize = 101;
const ID_DETAIL: usize = 102;
const ID_STATUS: usize = 103;
const ID_OVERVIEW: usize = 104;

const IDM_EXIT: u16 = 1001;
const IDM_REFRESH: u16 = 1002;
const IDM_CLASSIC_VIEWER: u16 = 1003;
const IDM_USE_CLASSIC: u16 = 1004;
const IDM_ELEVATE: u16 = 1006;
const IDM_ABOUT: u16 = 1007;
const IDM_OPEN_SAVED: u16 = 1010;
const IDM_SAVE_ALL: u16 = 1011;
const IDM_SAVE_FILTERED: u16 = 1012;
const IDM_IMPORT_VIEW: u16 = 1013;
const IDM_FILTER: u16 = 1020;
const IDM_CLEAR_FILTER: u16 = 1021;
const IDM_FIND: u16 = 1022;
const IDM_FIND_NEXT: u16 = 1023;
const IDM_STOP: u16 = 1024;
const IDM_PROPERTIES: u16 = 1025;
const IDM_COPY: u16 = 1026;
const IDM_COPY_XML: u16 = 1027;
const IDM_ATTACH_TASK: u16 = 1028;
const IDM_CREATE_VIEW: u16 = 1030;
const IDM_EDIT_VIEW: u16 = 1031;
const IDM_DELETE_VIEW: u16 = 1032;
const IDM_EXPORT_VIEW: u16 = 1033;
const IDM_CLEAR_LOG: u16 = 1040;
const IDM_LOG_PROPERTIES: u16 = 1041;
const IDM_COLUMNS: u16 = 1050;
const IDM_ALL_LOGS: u16 = 1051;
const IDM_DETAIL_GENERAL: u16 = 1052;
const IDM_DETAIL_FRIENDLY: u16 = 1053;
const IDM_DETAIL_XML: u16 = 1054;

/// What a tree item opens.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Log(LogId),
    /// A custom view, by index into `App::views`.
    View(usize),
    AdminEvents,
    /// Event counts by level, on the top item of the tree.
    Overview,
}

/// A custom view and the file it lives in.
struct ViewFile {
    path: PathBuf,
    view: CustomView,
}

/// Results from the app's own background threads.
enum UiEvent {
    LogProperties(Result<LogProperties, evcore::Error>),
    /// A log management step finished: (dialog title, result text). Reopens the log on success.
    Done(&'static str, Result<String, evcore::Error>),
    AdminChannels(Vec<String>),
    /// Counts for the Overview page, with the number of the request they answer. `None` if it was cancelled.
    Summary(u64, Result<Option<Summary>, evcore::Error>),
}

/// Which event was selected before a refresh. Refreshing puts new events in front, so its position moves by as many
/// as there are; the newest event known before shows how many.
struct Reselect {
    position: u64,
    event: EventKey,
    newest: EventKey,
}

/// An event's log and record ID.
type EventKey = (String, u64);

/// UI state. Accessed through shared borrows only, so window procedures may re-enter safely
/// (common controls send notifications synchronously from inside our own `SendMessage` calls).
struct App {
    hwnd: HWND,
    tree: HWND,
    list: HWND,
    detail: HWND,
    status: HWND,
    menu: HMENU,
    engine: Engine,
    queue: Arc<Mutex<VecDeque<Notice>>>,
    ui_queue: Arc<Mutex<VecDeque<UiEvent>>>,
    /// Tree item lParam - 1 -> what it opens.
    targets: RefCell<Vec<Target>>,
    /// The tree item of each of `targets`.
    tree_items: RefCell<Vec<HTREEITEM>>,
    overview: Overview,
    current: RefCell<Option<LogId>>,
    current_target: RefCell<Option<Target>>,
    generation: Cell<u64>,
    backend_name: Cell<&'static str>,
    /// Selected event, by position.
    selected: Cell<Option<u64>>,
    /// After F5: the event to select again once its row is back.
    reselect: RefCell<Option<Reselect>>,
    use_classic: Cell<bool>,
    settings: RefCell<Settings>,
    /// Columns as inserted in the list (subitem i shows `columns[i]`).
    columns: RefCell<Vec<Column>>,
    spec: RefCell<ViewSpec>,
    /// Scratch buffer for `LVN_GETDISPINFO` text.
    cell_text: RefCell<Vec<u16>>,
    /// The log opened at launch; selected in the tree once the tree arrives.
    startup: RefCell<Option<Target>>,
    /// What to select after the tree is rebuilt.
    select_after: RefCell<Option<Target>>,
    /// The log tree as the engine listed it.
    tree_data: RefCell<Option<LogNode>>,
    views: RefCell<Vec<ViewFile>>,
    admin_channels: RefCell<Option<Vec<String>>>,
    pending_admin: Cell<bool>,
    /// XML of the last event whose details were loaded: (position, xml or error).
    details: RefCell<Option<(u64, Result<String, String>)>>,
    details_requested: Cell<Option<u64>>,
    /// Last Find text and direction.
    find: RefCell<(String, bool)>,
    searching: Cell<bool>,
    /// "Listing logs…" is in the status bar until the tree arrives.
    listing: Cell<bool>,
    props_open: Cell<bool>,
    /// DPI of the monitor the window is on (96 = 100%).
    scale: Cell<i32>,
    font: Cell<Option<HFONT>>,
    /// Pane sizes as fractions of the window: tree width, and list height within the right side.
    tree_frac: Cell<f64>,
    list_frac: Cell<f64>,
    /// Where the splitter gaps are, in client pixels (x of the vertical one, y of the horizontal one).
    split_x: Cell<i32>,
    split_y: Cell<i32>,
    split_gap: Cell<i32>,
    dragging: Cell<Drag>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    None,
    Tree,
    List,
}

thread_local! {
    static APP: OnceCell<App> = const { OnceCell::new() };
}

fn with_app<R>(f: impl FnOnce(&App) -> R) -> Option<R> {
    APP.with(|a| a.get().map(f))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn backends(use_classic: bool, all_logs: bool) -> Vec<Arc<dyn Backend>> {
    let modern: Arc<dyn Backend> = Arc::new(ModernBackend::with_all_logs(all_logs));
    if use_classic {
        vec![Arc::new(ClassicBackend::new()), modern]
    } else {
        vec![modern]
    }
}

pub fn run() {
    START.get_or_init(std::time::Instant::now);
    install_panic_hook();
    TIMING.store(
        std::env::args().any(|a| a == "--timing"),
        std::sync::atomic::Ordering::SeqCst,
    );
    let startup = match arg_value("--file") {
        Some(f) => LogId::File(f),
        None => LogId::Channel(arg_value("--log").unwrap_or_else(|| "Application".into())),
    };
    let smoke = std::env::args().any(|a| a == "--smoke-test");
    SMOKE_TEST.store(smoke, std::sync::atomic::Ordering::SeqCst);
    // SAFETY: Win32 setup and message loop on the UI thread. Every struct passed by pointer is a local that
    // outlives its call, class and title strings are static `w!` literals, and the window procedure catches panics
    // before they can unwind into Windows.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES
                | ICC_TREEVIEW_CLASSES
                | ICC_BAR_CLASSES
                | ICC_DATE_CLASSES
                | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let instance: HINSTANCE = GetModuleHandleW(PCWSTR::null())
            .expect("module handle")
            .into();
        let class = w!("EventViewerRsMain");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // The icon compiled in from app.rc; fall back to the stock one if the resource is missing. Windows
            // picks the small (title bar) size from the same resource because hIconSm is left null.
            hIcon: LoadIconW(
                Some(instance),
                PCWSTR(std::ptr::without_provenance(APP_ICON_ID)),
            )
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as usize as *mut _),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let menu = build_menu();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Event Viewer (event-viewer-rs)"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            800,
            None,
            Some(menu),
            Some(instance),
            None,
        )
        .expect("main window");

        create_children(hwnd, instance, menu);
        let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);

        if smoke {
            SetTimer(Some(hwnd), SMOKE_TIMER, 15_000, None);
        }
        let ctrl = FVIRTKEY | FCONTROL;
        let accel = CreateAcceleratorTableW(&[
            ACCEL {
                fVirt: FVIRTKEY,
                key: VK_F5.0,
                cmd: IDM_REFRESH,
            },
            ACCEL {
                fVirt: ctrl,
                key: VK_F.0,
                cmd: IDM_FIND,
            },
            ACCEL {
                fVirt: FVIRTKEY,
                key: VK_F3.0,
                cmd: IDM_FIND_NEXT,
            },
            ACCEL {
                fVirt: ctrl,
                key: VK_C.0,
                cmd: IDM_COPY,
            },
            ACCEL {
                fVirt: ctrl | FSHIFT,
                key: VK_C.0,
                cmd: IDM_COPY_XML,
            },
            ACCEL {
                fVirt: ctrl,
                key: VK_O.0,
                cmd: IDM_OPEN_SAVED,
            },
            ACCEL {
                fVirt: FVIRTKEY,
                key: VK_ESCAPE.0,
                cmd: IDM_STOP,
            },
        ])
        .ok();

        with_app(|a| {
            let target = Target::Log(startup.clone());
            *a.startup.borrow_mut() = Some(target.clone());
            if let LogId::File(f) = &startup {
                remember_saved_log(a, f);
            }
            a.engine.enumerate();
            load_views(a);
            start_admin_channels(a);
            // Open the first log straight away, in parallel with listing logs (which can take a second or two).
            open_target(a, target);
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if let Some(accel) = accel
                && TranslateAcceleratorW(hwnd, accel, &msg) != 0
            {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Exit without joining workers: one may be inside a slow Event Log call, and the process is ending anyway.
        if SMOKE_TEST.load(std::sync::atomic::Ordering::SeqCst) {
            let ok = ROWS_SHOWN.load(std::sync::atomic::Ordering::SeqCst);
            eprintln!("smoke test: rows shown = {ok}");
            std::process::exit(if ok { 0 } else { 2 });
        }
        std::process::exit(0);
    }
}

unsafe fn build_menu() -> HMENU {
    // SAFETY: the menus are created here and only handed back to user32; every string is a static `w!` literal.
    unsafe {
        let item = |menu: HMENU, id: u16, text: PCWSTR| {
            let _ = AppendMenuW(menu, MF_STRING, id as usize, text);
        };
        let sep = |menu: HMENU| {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        };
        let bar = CreateMenu().expect("menu");
        let file = CreatePopupMenu().expect("menu");
        item(file, IDM_OPEN_SAVED, w!("&Open Saved Log...\tCtrl+O"));
        item(file, IDM_SAVE_ALL, w!("&Save All Events As..."));
        item(file, IDM_SAVE_FILTERED, w!("Save &Filtered Events As..."));
        sep(file);
        item(file, IDM_IMPORT_VIEW, w!("&Import Custom View..."));
        sep(file);
        item(file, IDM_ELEVATE, w!("Restart as &administrator"));
        sep(file);
        item(file, IDM_EXIT, w!("E&xit"));
        let action = CreatePopupMenu().expect("menu");
        item(action, IDM_REFRESH, w!("&Refresh\tF5"));
        sep(action);
        item(action, IDM_FILTER, w!("&Filter Current Log..."));
        item(action, IDM_CLEAR_FILTER, w!("C&lear Filter"));
        item(action, IDM_FIND, w!("F&ind...\tCtrl+F"));
        item(action, IDM_FIND_NEXT, w!("Find &Next\tF3"));
        item(action, IDM_STOP, w!("S&top Search or Save\tEsc"));
        sep(action);
        item(action, IDM_PROPERTIES, w!("&Event Properties\tEnter"));
        item(action, IDM_COPY, w!("&Copy Details as Text\tCtrl+C"));
        item(action, IDM_COPY_XML, w!("Copy as &XML\tCtrl+Shift+C"));
        item(action, IDM_ATTACH_TASK, w!("Attach Tas&k To This Event..."));
        sep(action);
        item(action, IDM_CREATE_VIEW, w!("Create Custom &View..."));
        item(action, IDM_EDIT_VIEW, w!("E&dit Custom View..."));
        item(action, IDM_DELETE_VIEW, w!("Delete C&ustom View"));
        item(action, IDM_EXPORT_VIEW, w!("Export Cu&stom View..."));
        sep(action);
        item(action, IDM_CLEAR_LOG, w!("Clear L&og..."));
        item(action, IDM_LOG_PROPERTIES, w!("Log &Properties"));
        sep(action);
        item(
            action,
            IDM_CLASSIC_VIEWER,
            w!("Open in Cl&assic Event Viewer"),
        );
        let view = CreatePopupMenu().expect("menu");
        item(view, IDM_COLUMNS, w!("Add/Remove &Columns..."));
        item(view, IDM_ALL_LOGS, w!("Show &Analytic and Debug Logs"));
        sep(view);
        item(view, IDM_DETAIL_GENERAL, w!("Detail pane: &General"));
        item(view, IDM_DETAIL_FRIENDLY, w!("Detail pane: &Friendly View"));
        item(view, IDM_DETAIL_XML, w!("Detail pane: &XML View"));
        sep(view);
        item(
            view,
            IDM_USE_CLASSIC,
            w!("Use the c&lassic reader for classic logs"),
        );
        let help = CreatePopupMenu().expect("menu");
        item(help, IDM_ABOUT, w!("&About"));
        let _ = AppendMenuW(bar, MF_POPUP, file.0 as usize, w!("&File"));
        let _ = AppendMenuW(bar, MF_POPUP, action.0 as usize, w!("&Action"));
        let _ = AppendMenuW(bar, MF_POPUP, view.0 as usize, w!("&View"));
        let _ = AppendMenuW(bar, MF_POPUP, help.0 as usize, w!("&Help"));
        bar
    }
}

/// The message font Windows uses at this DPI.
fn ui_font(dpi: i32) -> Option<HFONT> {
    // SAFETY: `ncm` is a NONCLIENTMETRICSW with `cbSize` set, and its size is passed, as SPI_GETNONCLIENTMETRICS
    // requires.
    unsafe {
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            ncm.cbSize,
            Some(std::ptr::from_mut(&mut ncm).cast()),
            0,
            dpi as u32,
        )
        .ok()?;
        let font = CreateFontIndirectW(&ncm.lfMessageFont);
        (!font.is_invalid()).then_some(font)
    }
}

/// Sizes everything that does not follow the window by itself for `dpi`: font, status bar parts, splitter gap.
fn apply_scale(a: &App, dpi: i32) {
    a.scale.set(dpi);
    a.split_gap.set(5 * dpi / 96);
    if let Some(font) = ui_font(dpi) {
        for h in [a.tree, a.list, a.detail, a.status]
            .into_iter()
            .chain(a.overview.list.get())
        {
            send(h, WM_SETFONT, font.0 as usize, 1);
        }
        if let Some(old) = a.font.replace(Some(font)) {
            // SAFETY: `old` was created by `ui_font`, and every control that used it has just been given `font`.
            unsafe {
                let _ = DeleteObject(old.into());
            }
        }
    }
    let parts = [200 * dpi / 96, 420 * dpi / 96, -1];
    send(a.status, SB_SETPARTS, parts.len(), parts.as_ptr() as isize);
    // Tab stops are in dialog units, which depend on the font.
    dialog::set_label_column(a.detail);
}

/// The window moved to a monitor with another scaling, or the scaling of its monitor changed.
fn dpi_changed(a: &App, dpi: i32) {
    // Reads the widths at the old scale, so this comes first.
    remember_columns(a);
    apply_scale(a, dpi);
    for (i, c) in a.columns.borrow().iter().enumerate() {
        let width = a.settings.borrow().width(*c) * dpi / 96;
        send(a.list, LVM_SETCOLUMNWIDTH, i, width as isize);
    }
    size_overview_columns(a);
}

unsafe fn create_children(hwnd: HWND, instance: HINSTANCE, menu: HMENU) {
    // SAFETY: `hwnd` and `instance` are live (created by `run`). Every pointer sent in an LPARAM (status parts)
    // points to a local that outlives the synchronous SendMessageW. The engine callback only calls PostMessageW,
    // which may be called from any thread and fails harmlessly on a destroyed window.
    unsafe {
        let child = |class: PCWSTR, style: u32, ex: u32, id: usize| {
            CreateWindowExW(
                WINDOW_EX_STYLE(ex),
                class,
                PCWSTR::null(),
                WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(instance),
                None,
            )
            .expect("child window")
        };
        let tree = child(
            WC_TREEVIEWW,
            TVS_HASLINES | TVS_HASBUTTONS | TVS_LINESATROOT | TVS_SHOWSELALWAYS,
            WS_EX_CLIENTEDGE.0,
            ID_TREE,
        );
        let list = child(
            WC_LISTVIEWW,
            LVS_REPORT | LVS_OWNERDATA | LVS_SINGLESEL | LVS_SHOWSELALWAYS,
            WS_EX_CLIENTEDGE.0,
            ID_LIST,
        );
        let detail = child(
            w!("EDIT"),
            (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32 | WS_VSCROLL.0,
            WS_EX_CLIENTEDGE.0,
            ID_DETAIL,
        );
        let status = child(STATUSCLASSNAMEW, SBARS_SIZEGRIP, 0, ID_STATUS);

        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP;
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex as isize)),
        );
        let scale = GetDpiForWindow(hwnd).max(96) as i32;
        let queue: Arc<Mutex<VecDeque<Notice>>> = Arc::default();
        let q = queue.clone();
        let target = hwnd.0 as isize;
        let settings = Settings::load();
        let engine = Engine::new(backends(false, settings.all_logs), move |notice| {
            let mut q = q.lock().unwrap_or_else(|e| e.into_inner());
            let was_empty = q.is_empty();
            q.push_back(notice);
            drop(q);
            if was_empty {
                let _ = PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_NOTICE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
        engine.set_time_format(Arc::new(local_date_time));

        let app = App {
            hwnd,
            tree,
            list,
            detail,
            status,
            menu,
            engine,
            queue,
            ui_queue: Arc::default(),
            targets: RefCell::default(),
            tree_items: RefCell::default(),
            overview: Overview::default(),
            current: RefCell::default(),
            current_target: RefCell::default(),
            generation: Cell::new(0),
            backend_name: Cell::new(""),
            selected: Cell::new(None),
            reselect: RefCell::new(None),
            use_classic: Cell::new(false),
            columns: RefCell::new(Vec::new()),
            settings: RefCell::new(settings),
            spec: RefCell::default(),
            cell_text: RefCell::new(Vec::with_capacity(512)),
            startup: RefCell::default(),
            select_after: RefCell::default(),
            tree_data: RefCell::default(),
            views: RefCell::default(),
            admin_channels: RefCell::default(),
            pending_admin: Cell::new(false),
            details: RefCell::default(),
            details_requested: Cell::new(None),
            find: RefCell::new((String::new(), true)),
            searching: Cell::new(false),
            listing: Cell::new(false),
            props_open: Cell::new(false),
            scale: Cell::new(scale),
            font: Cell::new(None),
            tree_frac: Cell::new(0.22),
            list_frac: Cell::new(0.6),
            split_x: Cell::new(0),
            split_y: Cell::new(0),
            split_gap: Cell::new(0),
            dragging: Cell::new(Drag::None),
        };
        APP.with(|a| {
            let _ = a.set(app);
        });
        with_app(|a| {
            apply_scale(a, scale);
            rebuild_columns(a);
            update_menu_checks(a);
        });
        SetTimer(Some(hwnd), NEW_EVENTS_TIMER, NEW_EVENTS_INTERVAL_MS, None);
        layout(hwnd);
    }
}

fn layout(hwnd: HWND) {
    // SAFETY: the HWNDs belong to the live App, and `rc`/`sb` are locals that outlive the calls.
    with_app(|a| unsafe {
        SendMessageW(a.status, WM_SIZE, None, None);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let mut sb = RECT::default();
        let _ = GetWindowRect(a.status, &mut sb);
        let sb_h = sb.bottom - sb.top;
        let w = rc.right;
        let h = (rc.bottom - sb_h).max(0);
        let gap = a.split_gap.get();
        let min = 60 * gap / 5;
        let tree_w = ((w as f64 * a.tree_frac.get()) as i32)
            .clamp(min.min(w), (w - gap - min).max(min.min(w)));
        let right_x = tree_w + gap;
        let right_w = (w - right_x).max(0);
        let list_h = ((h as f64 * a.list_frac.get()) as i32)
            .clamp(min.min(h), (h - gap - min).max(min.min(h)));
        a.split_x.set(tree_w);
        a.split_y.set(list_h);
        let _ = MoveWindow(a.tree, 0, 0, tree_w, h, true);
        if let Some(overview) = a.overview.list.get() {
            let _ = MoveWindow(overview, right_x, 0, right_w, h, true);
        }
        let _ = MoveWindow(a.list, right_x, 0, right_w, list_h, true);
        let _ = MoveWindow(
            a.detail,
            right_x,
            list_h + gap,
            right_w,
            (h - list_h - gap).max(0),
            true,
        );
    });
}

fn set_status(a: &App, part: usize, text: &str) {
    let t = wide(text);
    // SAFETY: `t` is NUL-terminated and outlives the synchronous SendMessageW; the status bar copies the text.
    unsafe {
        SendMessageW(
            a.status,
            SB_SETTEXTW,
            Some(WPARAM(part)),
            Some(LPARAM(t.as_ptr() as isize)),
        );
    }
}

fn set_detail(a: &App, text: &str) {
    let t = wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
    // SAFETY: `t` is NUL-terminated and outlives the call; the edit control copies the text.
    unsafe {
        let _ = SetWindowTextW(a.detail, PCWSTR(t.as_ptr()));
    }
}

fn set_item_count(a: &App, count: u64, keep_scroll: bool) {
    let flags = if keep_scroll {
        LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL
    } else {
        0
    };
    let count = count.min(i32::MAX as u64) as usize;
    // SAFETY: integer arguments only, sent to the App's own list view.
    unsafe {
        SendMessageW(
            a.list,
            LVM_SETITEMCOUNT,
            Some(WPARAM(count)),
            Some(LPARAM(flags as isize)),
        );
    }
}

fn redraw_items(a: &App, first: u64, last: u64) {
    // SAFETY: integer arguments only, sent to the App's own list view.
    unsafe {
        SendMessageW(
            a.list,
            LVM_REDRAWITEMS,
            Some(WPARAM(first as usize)),
            Some(LPARAM(last as isize)),
        );
    }
}

fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize {
    // SAFETY: callers pass only integer arguments, or pointers to locals that outlive this synchronous call.
    unsafe { SendMessageW(h, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

// ---------------------------------------------------------------------------------------------------------------
// Columns and sorting

/// Recreates the list's columns from the settings.
fn rebuild_columns(a: &App) {
    while send(a.list, LVM_DELETECOLUMN, 0, 0) != 0 {}
    let cols = a.settings.borrow().columns.clone();
    for (i, c) in cols.iter().enumerate() {
        let mut text = wide(c.title());
        let width = a.settings.borrow().width(*c) * a.scale.get() / 96;
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM,
            cx: width,
            pszText: PWSTR(text.as_mut_ptr()),
            iSubItem: i as i32,
            ..Default::default()
        };
        send(
            a.list,
            LVM_INSERTCOLUMNW,
            i,
            std::ptr::from_ref(&col) as isize,
        );
    }
    *a.columns.borrow_mut() = cols;
    update_sort_arrows(a);
    // SAFETY: the list view is live.
    unsafe {
        let _ = InvalidateRect(Some(a.list), None, true);
    }
}

/// Saves column widths and the order the user dragged them into.
fn remember_columns(a: &App) {
    let cols = a.columns.borrow().clone();
    if cols.is_empty() {
        return;
    }
    let mut order = vec![0i32; cols.len()];
    send(
        a.list,
        LVM_GETCOLUMNORDERARRAY,
        cols.len(),
        order.as_mut_ptr() as isize,
    );
    let mut s = a.settings.borrow_mut();
    for (i, c) in cols.iter().enumerate() {
        let w = send(a.list, LVM_GETCOLUMNWIDTH, i, 0) as i32;
        if w > 0 {
            // Rounded, so moving between monitors does not shrink the columns bit by bit.
            let scale = a.scale.get();
            s.widths.insert(c.key(), (w * 96 + scale / 2) / scale);
        }
    }
    let ordered: Vec<Column> = order
        .iter()
        .filter_map(|&i| cols.get(i as usize).copied())
        .collect();
    if ordered.len() == cols.len() {
        s.columns = ordered;
    }
}

fn update_sort_arrows(a: &App) {
    let header = HWND(send(a.list, LVM_GETHEADER, 0, 0) as *mut _);
    let sort = a.spec.borrow().sort;
    for (i, c) in a.columns.borrow().iter().enumerate() {
        let mut item = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        if send(
            header,
            HDM_GETITEMW,
            i,
            std::ptr::from_mut(&mut item) as isize,
        ) == 0
        {
            continue;
        }
        let mut fmt = item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
        if *c == sort.column {
            fmt |= if sort.ascending {
                HDF_SORTUP.0
            } else {
                HDF_SORTDOWN.0
            };
        }
        item.fmt = HEADER_CONTROL_FORMAT_FLAGS(fmt);
        send(header, HDM_SETITEMW, i, std::ptr::from_ref(&item) as isize);
    }
}

fn on_column_click(a: &App, subitem: i32) {
    if a.current.borrow().is_none() {
        return;
    }
    let Some(column) = a.columns.borrow().get(subitem as usize).copied() else {
        return;
    };
    let mut spec = a.spec.borrow().clone();
    spec.sort = if spec.sort.column == column {
        Sort {
            column,
            ascending: !spec.sort.ascending,
        }
    } else {
        Sort {
            column,
            // Dates start newest first, everything else A to Z.
            ascending: column != Column::DateTime,
        }
    };
    set_spec(a, spec);
}

/// Applies a new filter and sort; the list updates when the engine reports `ViewReady`.
fn set_spec(a: &App, spec: ViewSpec) {
    *a.spec.borrow_mut() = spec.clone();
    update_sort_arrows(a);
    a.engine.set_view(spec);
}

// ---------------------------------------------------------------------------------------------------------------
// Status bar and list helpers

fn count_label(count: u64, complete: bool) -> String {
    let s = thousands(count);
    if complete {
        format!("{s} events")
    } else {
        format!("{s}+ events (loading)")
    }
}

fn thousands(n: u64) -> String {
    let n = n.to_string();
    let mut s = String::new();
    for (i, c) in n.chars().enumerate() {
        if i > 0 && (n.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    s
}

fn update_count(a: &App) {
    let (count, complete) = a.engine.count();
    let rows = a.engine.rows();
    let text = if a.spec.borrow().filter.is_none() {
        count_label(rows.max(count), complete)
    } else {
        format!(
            "Filtered: {} of {} events",
            thousands(rows),
            thousands(count)
        )
    };
    set_status(a, 0, &text);
}

fn log_name(a: &App) -> String {
    a.current
        .borrow()
        .as_ref()
        .map(|l| l.to_string())
        .unwrap_or_default()
}

fn select_row(a: &App, row: u64) {
    let item = LVITEMW {
        stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        ..Default::default()
    };
    send(a.list, LVM_ENSUREVISIBLE, row as usize, 0);
    send(
        a.list,
        LVM_SETITEMSTATE,
        row as usize,
        std::ptr::from_ref(&item) as isize,
    );
}

fn invalidate_list(a: &App) {
    // SAFETY: the list view is live.
    unsafe {
        let _ = InvalidateRect(Some(a.list), None, false);
    }
}

/// Redraws the rows that show positions `first..=last`.
fn redraw_positions(a: &App, first: u64, last: u64) {
    match a.engine.rows_for_positions(first, last) {
        Some((r0, r1)) => redraw_items(a, r0, r1),
        None => invalidate_list(a),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Opening logs

fn open_log(a: &App, log: LogId) {
    let generation = a.engine.open(log.clone());
    show_nothing(a, generation);
    set_status(a, 2, &format!("Opening {log}…"));
    *a.current.borrow_mut() = Some(log);
}

/// Closes the open log, for a tree item that is only a folder.
fn close_log(a: &App) {
    hide_overview(a);
    a.pending_admin.set(false);
    *a.current_target.borrow_mut() = None;
    show_nothing(a, a.engine.close());
    *a.current.borrow_mut() = None;
    set_status(a, 2, "Select a log to see its events.");
}

/// Empties the list, the detail pane and the status bar for a new engine generation.
fn show_nothing(a: &App, generation: u64) {
    a.generation.set(generation);
    a.selected.set(None);
    *a.reselect.borrow_mut() = None;
    *a.details.borrow_mut() = None;
    a.details_requested.set(None);
    a.searching.set(false);
    a.spec.borrow_mut().filter = ViewFilter::None;
    set_item_count(a, 0, false);
    set_detail(a, "");
    set_status(a, 0, "");
    set_status(a, 1, "");
}

fn open_target(a: &App, target: Target) {
    *a.current_target.borrow_mut() = Some(target.clone());
    a.pending_admin.set(false);
    if target != Target::Overview {
        hide_overview(a);
    }
    match target {
        Target::Overview => show_overview(a),
        Target::Log(log) => open_log(a, log),
        Target::View(i) => {
            let log = a.views.borrow().get(i).map(|v| LogId::Query {
                name: v.view.name.clone(),
                xml: v.view.query.clone(),
            });
            if let Some(log) = log {
                open_log(a, log);
            }
        }
        Target::AdminEvents => {
            let channels = a.admin_channels.borrow().clone();
            match channels {
                Some(c) => {
                    let v = administrative_events(&c);
                    open_log(
                        a,
                        LogId::Query {
                            name: v.name,
                            xml: v.query,
                        },
                    );
                }
                None => {
                    a.pending_admin.set(true);
                    set_item_count(a, 0, false);
                    set_status(a, 2, "Listing administrative logs…");
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Overview: event counts by level, shown in place of the event list for the top item of the tree

/// Its list exists only while the page is shown.
#[derive(Default)]
struct Overview {
    list: Cell<Option<HWND>>,
    summary: RefCell<Option<Summary>>,
    /// Levels whose events are listed below them.
    expanded: RefCell<Vec<Level>>,
    /// The kind of event whose log WM_APP_OPEN_KIND opens.
    open_next: RefCell<Option<evcore::summary::Kind>>,
    /// The number of the latest request; older ones stop.
    request: Arc<std::sync::atomic::AtomicU64>,
}

const OVERVIEW_COLUMNS: [(&str, i32); 7] = [
    ("Event Type", 150),
    ("Event ID", 80),
    ("Source", 260),
    ("Log", 220),
    ("Last hour", 90),
    ("24 hours", 90),
    ("7 days", 90),
];
/// The columns from here on are numbers, aligned right.
const OVERVIEW_NUMBERS: usize = 4;

/// A line of the overview: a level, or one kind of event below it.
#[derive(Clone)]
enum OverviewRow {
    Level(LevelSummary),
    Event(evcore::summary::Kind),
}

fn overview_row(a: &App, row: usize) -> Option<OverviewRow> {
    let summary = a.overview.summary.borrow();
    let expanded = a.overview.expanded.borrow();
    let mut left = row;
    for l in &summary.as_ref()?.levels {
        if left == 0 {
            return Some(OverviewRow::Level(LevelSummary {
                kinds: l.kinds.first().cloned().into_iter().collect(),
                ..*l
            }));
        }
        left -= 1;
        if expanded.contains(&l.level) {
            if let Some(k) = l.kinds.get(left) {
                return Some(OverviewRow::Event(k.clone()));
            }
            left -= l.kinds.len();
        }
    }
    None
}

fn overview_rows(a: &App) -> usize {
    let expanded = a.overview.expanded.borrow();
    a.overview.summary.borrow().as_ref().map_or(0, |s| {
        s.levels
            .iter()
            .map(|l| {
                1 + if expanded.contains(&l.level) {
                    l.kinds.len()
                } else {
                    0
                }
            })
            .sum()
    })
}

fn overview_text(a: &App, row: usize, subitem: i32) -> String {
    let Some(row) = overview_row(a, row) else {
        return String::new();
    };
    let counts = match &row {
        OverviewRow::Level(l) => l.counts,
        OverviewRow::Event(k) => k.counts,
    };
    match (subitem, row) {
        (0, OverviewRow::Level(l)) => {
            let mark = if l.kinds.is_empty() {
                "    "
            } else if a.overview.expanded.borrow().contains(&l.level) {
                "\u{2212} "
            } else {
                "+ "
            };
            format!("{mark}{}", l.level.label())
        }
        (1, OverviewRow::Event(k)) => k.event_id.to_string(),
        (2, OverviewRow::Event(k)) => k.provider,
        (3, OverviewRow::Event(k)) => k.channel,
        (4, _) => thousands(counts.hour),
        (5, _) => thousands(counts.day),
        (6, _) => thousands(counts.week),
        _ => String::new(),
    }
}

fn size_overview_columns(a: &App) {
    if let Some(list) = a.overview.list.get() {
        for (i, (_, width)) in OVERVIEW_COLUMNS.iter().enumerate() {
            let width = width * a.scale.get() / 96;
            send(list, LVM_SETCOLUMNWIDTH, i, width as isize);
        }
    }
}

fn show_overview(a: &App) {
    show_nothing(a, a.engine.close());
    *a.current.borrow_mut() = None;
    if a.overview.list.get().is_none() {
        // SAFETY: `a.hwnd` is the live main window; the class name is a static literal and the title is null.
        let list = unsafe {
            CreateWindowExW(
                WS_EX_CLIENTEDGE,
                WC_LISTVIEWW,
                PCWSTR::null(),
                WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_SINGLESEL | LVS_SHOWSELALWAYS)
                    | WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP,
                0,
                0,
                0,
                0,
                Some(a.hwnd),
                Some(HMENU(std::ptr::without_provenance_mut(ID_OVERVIEW))),
                None,
                None,
            )
        };
        let Ok(list) = list else { return };
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);
        if let Some(font) = a.font.get() {
            send(list, WM_SETFONT, font.0 as usize, 0);
        }
        for (i, (title, _)) in OVERVIEW_COLUMNS.iter().enumerate() {
            let mut text = wide(title);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_SUBITEM | LVCF_FMT,
                fmt: if i >= OVERVIEW_NUMBERS {
                    LVCFMT_RIGHT
                } else {
                    LVCFMT_LEFT
                },
                pszText: PWSTR(text.as_mut_ptr()),
                iSubItem: i as i32,
                ..Default::default()
            };
            send(
                list,
                LVM_INSERTCOLUMNW,
                i,
                std::ptr::from_ref(&col) as isize,
            );
        }
        a.overview.list.set(Some(list));
        size_overview_columns(a);
        show_event_panes(a, false);
        layout(a.hwnd);
    }
    // The last counts stay up while new ones are made.
    refresh_overview_rows(a);
    set_status(
        a,
        2,
        "Counting the administrative events of the last 7 days…",
    );
    let latest = a.overview.request.clone();
    let request = latest.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let channels = a.admin_channels.borrow().clone();
    run_in_background(a, move || {
        let channels = channels.unwrap_or_else(evcore::modern::admin_channels);
        let cancelled = || latest.load(std::sync::atomic::Ordering::SeqCst) != request;
        let now = evcore::engine::now_filetime();
        UiEvent::Summary(
            request,
            evcore::modern::summarize(&channels, now, &cancelled),
        )
    });
}

fn show_event_panes(a: &App, show: bool) {
    for h in [a.list, a.detail] {
        // SAFETY: both controls live as long as the App.
        unsafe {
            let _ = ShowWindow(h, if show { SW_SHOWNA } else { SW_HIDE });
        }
    }
}

fn hide_overview(a: &App) {
    let Some(list) = a.overview.list.take() else {
        return;
    };
    // Stops the count if it is still running.
    a.overview
        .request
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // SAFETY: `list` was created by `show_overview` and is destroyed only here.
    unsafe {
        let _ = DestroyWindow(list);
    }
    show_event_panes(a, true);
    layout(a.hwnd);
}

fn overview_ready(a: &App, request: u64, result: Result<Option<Summary>, evcore::Error>) {
    let latest = a.overview.request.load(std::sync::atomic::Ordering::SeqCst);
    if request != latest || a.overview.list.get().is_none() {
        return;
    }
    match result {
        Ok(Some(summary)) => {
            let hint = match summary.unreadable.as_slice() {
                [] => "Administrative events of the last 7 days. Double-click a level or an event to see more."
                    .to_string(),
                [one] => format!("Not counted: {one}, which may need administrator rights."),
                many => format!(
                    "Not counted: {} and {} more logs, which may need administrator rights.",
                    many[0],
                    many.len() - 1
                ),
            };
            let total: u64 = summary.levels.iter().map(|l| l.counts.week).sum();
            *a.overview.summary.borrow_mut() = Some(summary);
            refresh_overview_rows(a);
            set_status(a, 0, &count_label(total, true));
            set_status(a, 2, &hint);
        }
        Ok(None) => {}
        Err(e) => set_status(a, 2, &e.message),
    }
}

fn refresh_overview_rows(a: &App) {
    if let Some(list) = a.overview.list.get() {
        send(
            list,
            LVM_SETITEMCOUNT,
            overview_rows(a),
            LVSICF_NOSCROLL as isize,
        );
        // SAFETY: `list` is live until `hide_overview`.
        unsafe {
            let _ = InvalidateRect(Some(list), None, true);
        }
    }
}

/// Double-click or Enter: a level opens or closes, an event opens its log with a filter on that event.
fn activate_overview_row(a: &App, row: usize) {
    match overview_row(a, row) {
        Some(OverviewRow::Level(l)) => {
            {
                let mut expanded = a.overview.expanded.borrow_mut();
                match expanded.iter().position(|x| *x == l.level) {
                    Some(i) => {
                        expanded.remove(i);
                    }
                    None => expanded.push(l.level),
                }
            }
            refresh_overview_rows(a);
        }
        Some(OverviewRow::Event(k)) => {
            // Not from inside the list's own notification: opening the log destroys the list.
            *a.overview.open_next.borrow_mut() = Some(k);
            // SAFETY: posting to our own live window; no pointers are involved.
            unsafe {
                let _ = PostMessageW(Some(a.hwnd), WM_APP_OPEN_KIND, WPARAM(0), LPARAM(0));
            }
        }
        None => {}
    }
}

fn open_kind(a: &App) {
    let Some(kind) = a.overview.open_next.borrow_mut().take() else {
        return;
    };
    let target = Target::Log(LogId::Channel(kind.channel.clone()));
    open_target(a, target.clone());
    set_spec(
        a,
        ViewSpec {
            filter: ViewFilter::Fields(kind.filter()),
            ..Default::default()
        },
    );
    let index = a
        .targets
        .borrow()
        .iter()
        .position(|t| same_target(t, &target));
    let item = index.and_then(|i| a.tree_items.borrow().get(i).copied());
    if let Some(item) = item {
        send(a.tree, TVM_SELECTITEM, TVGN_CARET as usize, item.0);
    }
    // SAFETY: the list lives as long as the App.
    unsafe {
        let _ = SetFocus(Some(a.list));
    }
}

fn event_key(a: &App, pos: u64) -> Option<EventKey> {
    a.engine.with_row(pos, |r| (r.channel.clone(), r.record_id))
}

/// Selects the event that was selected before F5, as soon as its row is known.
fn try_reselect(a: &App) {
    let moved = match a.reselect.borrow().as_ref() {
        Some(r) => (0..a.engine.count().0.min(RESELECT_NEW_EVENTS))
            .map_while(|p| event_key(a, p).map(|k| (p, k)))
            .find(|(_, k)| *k == r.newest)
            .map(|(new_events, _)| (r.position + new_events, r.event.clone())),
        None => return,
    };
    // Not there yet; the next page or count brings us back here.
    let Some((pos, event)) = moved else { return };
    let Some(key) = event_key(a, pos) else { return };
    let row = (key == event).then(|| a.engine.row_of(pos)).flatten();
    // The first page can arrive before `Opened`, while the list still has no rows to select.
    if row.is_some_and(|r| r >= send(a.list, LVM_GETITEMCOUNT, 0, 0) as u64) {
        return;
    }
    *a.reselect.borrow_mut() = None;
    if let Some(row) = row {
        select_row(a, row);
    }
}

/// Reopens the current log (F5), keeping the filter, the sort and the selected event.
fn reopen(a: &App) {
    let target = a.current_target.borrow().clone();
    let spec = a.spec.borrow().clone();
    let reselect = a.selected.get().and_then(|position| {
        Some(Reselect {
            position,
            event: event_key(a, position)?,
            newest: event_key(a, 0)?,
        })
    });
    if let Some(t) = target {
        let overview = t == Target::Overview;
        open_target(a, t);
        if overview {
            return;
        }
        *a.reselect.borrow_mut() = reselect;
        if spec != ViewSpec::default() {
            set_spec(a, spec);
        }
    }
}

/// The paths a filter on the current log applies to, for its generated XML.
fn current_paths(a: &App) -> Vec<String> {
    match a.current.borrow().as_ref() {
        Some(LogId::Channel(c)) => vec![c.clone()],
        Some(LogId::File(f)) => vec![format!("file://{f}")],
        Some(LogId::Query { xml, .. }) => CustomView {
            name: String::new(),
            description: String::new(),
            query: xml.clone(),
        }
        .paths(),
        None => Vec::new(),
    }
}

fn current_channel(a: &App) -> Option<String> {
    match a.current.borrow().as_ref() {
        Some(LogId::Channel(c)) => Some(c.clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Cells and the detail pane

/// Text for one list cell. Missing data shows a placeholder and is fetched in the background.
fn cell_text(a: &App, row: u64, subitem: i32) -> String {
    let Some(column) = a.columns.borrow().get(subitem as usize).copied() else {
        return String::new();
    };
    let Some(pos) = a.engine.position(row) else {
        return String::new();
    };
    if column.needs_format() {
        if column == Column::User && a.engine.with_row(pos, |r| r.user_sid.is_none()) == Some(true)
        {
            return "N/A".into();
        }
        return match a.engine.formatted(pos) {
            Some(f) => column.formatted_text(&f).unwrap_or("").to_string(),
            None => {
                let _ = a.engine.with_row(pos, |_| ());
                "…".into()
            }
        };
    }
    let log = log_name(a);
    a.engine
        .with_row(pos, |r| column.plain_text(r, &log, &local_date_time))
        .unwrap_or_else(|| {
            if subitem == 0 {
                "Loading…".into()
            } else {
                String::new()
            }
        })
}

fn general_text(a: &App, row: &RowData, f: Option<&evcore::Formatted>) -> String {
    let log = if row.channel.is_empty() {
        log_name(a)
    } else {
        row.channel.clone()
    };
    let (message, task, user, opcode, keywords) = match f {
        Some(f) => (
            f.message.as_str(),
            f.task_category.as_str(),
            f.user.as_str(),
            f.opcode.as_str(),
            f.keywords.as_str(),
        ),
        None => ("Loading the description…", "…", "", "…", "…"),
    };
    format!(
        "{message}\r\n\r\n\
         Log Name:\t{log}\r\n\
         Source:\t{}\r\n\
         Logged:\t{}\r\n\
         Event ID:\t{}\r\n\
         Task Category:\t{task}\r\n\
         Level:\t{}\r\n\
         Keywords:\t{keywords}\r\n\
         User:\t{}\r\n\
         Computer:\t{}\r\n\
         OpCode:\t{opcode}\r\n\
         Process ID:\t{}\r\n\
         Thread ID:\t{}\r\n\
         Record ID:\t{}",
        row.provider,
        local_date_time(row.time_created),
        row.event_id,
        row.level.label(),
        if !user.is_empty() {
            user
        } else {
            row.user_sid.as_deref().unwrap_or("N/A")
        },
        row.computer,
        row.process_id,
        row.thread_id,
        row.record_id,
    )
}

/// The selected event's text: 0 = General, 1 = Friendly view, 2 = XML. Queues whatever is missing.
fn event_text(a: &App, mode: u8) -> String {
    let Some(pos) = a.selected.get() else {
        return String::new();
    };
    if mode == 0 {
        let row = a.engine.with_row(pos, |r| r.clone());
        return match row {
            Some(row) => {
                let f = a.engine.formatted(pos);
                general_text(a, &row, f.as_deref())
            }
            None => "Loading…".into(),
        };
    }
    if let Some((p, xml)) = a.details.borrow().as_ref()
        && *p == pos
    {
        return match xml {
            Ok(x) if mode == 1 => eventxml::friendly(x),
            Ok(x) => eventxml::pretty(x),
            Err(e) => e.clone(),
        };
    }
    if a.details_requested.get() != Some(pos) {
        a.details_requested.set(Some(pos));
        a.engine.request_details(pos);
    }
    "Loading…".into()
}

/// Shows the selected event in the detail pane (and the Event Properties window, if open).
fn show_selected(a: &App) {
    let mode = a.settings.borrow().detail_mode;
    set_detail(a, &event_text(a, mode));
    refresh_properties(a);
}

fn refresh_properties(a: &App) {
    if a.props_open.get()
        && let Some(dlg) = dialog::top()
    {
        send(dlg, WM_APP_REFRESH, 0, 0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Engine notices

fn handle_notices(a: &App) {
    let notices: Vec<Notice> = a
        .queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    let current = a.generation.get();
    for n in notices {
        match n {
            Notice::Tree(Ok(tree)) => {
                *a.tree_data.borrow_mut() = Some(tree);
                populate_tree(a);
                if a.listing.replace(false) {
                    set_status(a, 2, &log_name(a));
                }
            }
            Notice::Tree(Err(e)) => {
                a.listing.set(false);
                set_status(a, 2, &format!("Could not list logs: {e}"));
            }
            Notice::Opened {
                generation,
                backend,
                ..
            } if generation == current => {
                a.backend_name.set(backend);
                set_status(a, 1, &format!("Reader: {backend}"));
                set_status(a, 2, &log_name(a));
                set_item_count(a, a.engine.rows(), false);
                update_count(a);
                try_reselect(a);
            }
            Notice::OpenFailed { generation, error } if generation == current => {
                set_status(a, 2, &error.message);
                let hint = if error.is_access_denied() {
                    "\r\n\r\nUse File > Restart as administrator to read this log."
                } else {
                    ""
                };
                set_detail(a, &format!("{}{hint}", error.message));
            }
            Notice::PageReady {
                generation,
                first,
                len,
            } if generation == current && len > 0 => {
                redraw_positions(a, first, first + len as u64 - 1);
                if first == 0 {
                    report_first_rows(&log_name(a));
                }
                try_reselect(a);
                if first == 0
                    && SMOKE_TEST.load(std::sync::atomic::Ordering::SeqCst)
                    && !ROWS_SHOWN.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    // Close 2 s after rows appear (the 15 s timer is only a timeout).
                    // SAFETY: `a.hwnd` is the live main window; no pointers are involved.
                    unsafe {
                        SetTimer(Some(a.hwnd), SMOKE_TIMER, 2_000, None);
                    }
                    // Exercise selection and the detail pane too.
                    select_row(a, 0);
                }
                if a.selected
                    .get()
                    .is_some_and(|s| s >= first && s < first + len as u64)
                {
                    show_selected(a);
                }
            }
            Notice::PageFailed {
                generation, error, ..
            } if generation == current => {
                set_status(a, 2, &error.message);
            }
            Notice::CountChanged { generation, .. } if generation == current => {
                set_item_count(a, a.engine.rows(), true);
                update_count(a);
                try_reselect(a);
                if SMOKE_TEST.load(std::sync::atomic::Ordering::SeqCst)
                    && a.engine.rows() > 0
                    && !ROWS_SHOWN.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    // SAFETY: `a.hwnd` is the live main window; no pointers are involved.
                    unsafe {
                        SetTimer(Some(a.hwnd), SMOKE_TIMER, 2_000, None);
                    }
                }
            }
            Notice::Formatted { generation, index } if generation == current => {
                redraw_positions(a, index, index);
                if a.selected.get() == Some(index) {
                    show_selected(a);
                }
            }
            Notice::Details {
                generation,
                index,
                xml,
            } if generation == current => {
                *a.details.borrow_mut() = Some((index, xml.map_err(|e| e.message)));
                if a.selected.get() == Some(index) {
                    show_selected(a);
                }
            }
            Notice::NewEvents { generation, count } if generation == current => {
                let (known, _) = a.engine.count();
                let new = count.saturating_sub(known);
                if new > 0 {
                    let what = if new == 1 {
                        "1 new event".to_string()
                    } else {
                        format!("{new} new events")
                    };
                    set_status(a, 2, &format!("{what}. Press F5 to show them."));
                }
            }
            Notice::IndexProgress {
                generation,
                done,
                total,
            } if generation == current => {
                let progress = match total {
                    Some(t) if t > 0 => format!("{}%", (done * 100 / t).min(99)),
                    _ => thousands(done),
                };
                set_status(
                    a,
                    1,
                    &format!("Reader: {} · indexing {progress}", a.backend_name.get()),
                );
            }
            Notice::IndexReady {
                generation,
                len,
                capped,
            } if generation == current => {
                set_status(
                    a,
                    1,
                    &format!(
                        "Reader: {} · indexed {}",
                        a.backend_name.get(),
                        thousands(len)
                    ),
                );
                if capped {
                    set_status(
                        a,
                        2,
                        "This log is very large: filters and sorts cover its newest 5,000,000 events.",
                    );
                }
            }
            Notice::IndexFailed { generation, error } if generation == current => {
                set_status(
                    a,
                    1,
                    &format!("Reader: {} · no index", a.backend_name.get()),
                );
                set_status(
                    a,
                    2,
                    &format!("Filtering and sorting are unavailable: {error}"),
                );
            }
            Notice::ViewReady {
                generation,
                len,
                pending,
            } if generation == current => {
                set_item_count(a, len, false);
                invalidate_list(a);
                update_count(a);
                if pending {
                    set_status(
                        a,
                        2,
                        "Waiting for the index to finish before filtering or sorting…",
                    );
                } else {
                    set_status(a, 2, &log_name(a));
                    try_reselect(a);
                    // Keep the same event selected, at its new row.
                    match a.selected.get().and_then(|p| a.engine.row_of(p)) {
                        Some(row) => select_row(a, row),
                        None => {
                            send(a.list, LVM_ENSUREVISIBLE, 0, 0);
                        }
                    }
                }
            }
            Notice::ViewFailed { generation, error } if generation == current => {
                set_status(a, 2, &error.message);
                dialogs::warn(a.hwnd, &error.message, "Filter");
            }
            Notice::FindProgress {
                generation,
                searched,
            } if generation == current && a.searching.get() => {
                set_status(
                    a,
                    2,
                    &format!(
                        "Searching… {} events checked. Esc stops.",
                        thousands(searched)
                    ),
                );
            }
            Notice::Found {
                generation,
                row,
                wrapped,
                field,
            } if generation == current && a.searching.get() => {
                a.searching.set(false);
                match row {
                    Some(r) => {
                        select_row(a, r);
                        let note = if wrapped {
                            " The search went past the end and started over."
                        } else {
                            ""
                        };
                        set_status(
                            a,
                            2,
                            &format!("Found in {field}.{note} F3 finds the next one."),
                        );
                    }
                    None => {
                        let text = a.find.borrow().0.clone();
                        set_status(a, 2, &format!("No events contain \"{text}\"."));
                    }
                }
            }
            Notice::Copied { generation, text } if generation == current => match text {
                Ok(t) => {
                    if set_clipboard(a.hwnd, &t) {
                        set_status(a, 2, "Copied to the clipboard.");
                    } else {
                        set_status(a, 2, "Could not open the clipboard.");
                    }
                }
                Err(e) => set_status(a, 2, &e.message),
            },
            Notice::ExportProgress { done, total } => {
                let pct = (done * 100).checked_div(total).unwrap_or(0);
                set_status(a, 2, &format!("Saving… {pct}%. Esc stops."));
            }
            Notice::ExportDone { result } => match result {
                Ok(path) => set_status(a, 2, &format!("Saved to {path}")),
                Err(e) => {
                    set_status(a, 2, &e.message);
                    dialogs::warn(a.hwnd, &e.message, "Save Events");
                }
            },
            _ => {} // a reply for a log the user has left
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The tree

fn populate_tree(a: &App) {
    a.targets.borrow_mut().clear();
    a.tree_items.borrow_mut().clear();
    send(a.tree, TVM_DELETEITEM, 0, TVI_ROOT.0);
    let want = a
        .select_after
        .borrow_mut()
        .take()
        .or_else(|| a.current_target.borrow().clone());
    let mut found = None;
    let root = insert_item(
        a,
        "Event Viewer (Local)",
        Some(Target::Overview),
        TVI_ROOT,
        &want,
        &mut found,
    );
    let custom = insert_item(a, "Custom Views", None, root, &want, &mut found);
    insert_item(
        a,
        "Administrative Events",
        Some(Target::AdminEvents),
        custom,
        &want,
        &mut found,
    );
    let names: Vec<String> = a
        .views
        .borrow()
        .iter()
        .map(|v| v.view.name.clone())
        .collect();
    for (i, name) in names.iter().enumerate() {
        insert_item(a, name, Some(Target::View(i)), custom, &want, &mut found);
    }
    let data = a.tree_data.borrow().clone();
    if let Some(data) = data {
        for c in &data.children {
            insert_node(a, c, root, &want, &mut found);
        }
    }
    let saved = a.settings.borrow().saved_logs.clone();
    if !saved.is_empty() {
        let folder = insert_item(a, "Saved Logs", None, root, &want, &mut found);
        for path in saved {
            let label = std::path::Path::new(&path)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone());
            insert_item(
                a,
                &label,
                Some(Target::Log(LogId::File(path))),
                folder,
                &want,
                &mut found,
            );
        }
        expand(a, folder);
    }
    expand(a, root);
    expand(a, custom);
    // Select what was open. Selecting the already open log doesn't reopen it.
    if let Some(item) = found {
        send(a.tree, TVM_SELECTITEM, TVGN_CARET as usize, item.0);
    }
}

fn expand(a: &App, item: HTREEITEM) {
    send(a.tree, TVM_EXPAND, TVE_EXPAND.0 as usize, item.0);
}

fn same_target(a: &Target, b: &Target) -> bool {
    match (a, b) {
        (Target::Log(x), Target::Log(y)) => x.name().eq_ignore_ascii_case(y.name()),
        _ => a == b,
    }
}

fn insert_item(
    a: &App,
    label: &str,
    target: Option<Target>,
    parent: HTREEITEM,
    want: &Option<Target>,
    found: &mut Option<HTREEITEM>,
) -> HTREEITEM {
    let mut text = wide(label);
    let param = match &target {
        Some(t) => {
            let mut targets = a.targets.borrow_mut();
            targets.push(t.clone());
            targets.len() as isize // 1-based; 0 means folder
        }
        None => 0,
    };
    let insert = TVINSERTSTRUCTW {
        hParent: parent,
        hInsertAfter: TVI_LAST,
        Anonymous: TVINSERTSTRUCTW_0 {
            item: TVITEMW {
                mask: TVIF_TEXT | TVIF_PARAM,
                pszText: PWSTR(text.as_mut_ptr()),
                lParam: LPARAM(param),
                ..Default::default()
            },
        },
    };
    let item = HTREEITEM(send(
        a.tree,
        TVM_INSERTITEMW,
        0,
        std::ptr::from_ref(&insert) as isize,
    ));
    if target.is_some() {
        a.tree_items.borrow_mut().push(item);
    }
    if found.is_none()
        && let (Some(t), Some(w)) = (&target, want)
        && same_target(t, w)
    {
        *found = Some(item);
    }
    item
}

fn insert_node(
    a: &App,
    node: &LogNode,
    parent: HTREEITEM,
    want: &Option<Target>,
    found: &mut Option<HTREEITEM>,
) {
    let label = if node.log.is_some() && !node.enabled {
        format!("{} (disabled)", node.label)
    } else {
        node.label.clone()
    };
    let item = insert_item(
        a,
        &label,
        node.log.clone().map(Target::Log),
        parent,
        want,
        found,
    );
    for c in &node.children {
        insert_node(a, c, item, want, found);
    }
    if node.label == "Windows Logs" {
        expand(a, item);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Custom views and saved logs

fn load_views(a: &App) {
    let mut views = Vec::new();
    for dir in [views_dir(), builtin_views_dir()] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if !path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("xml"))
            {
                continue;
            }
            if let Some(view) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| CustomView::parse(&t))
            {
                views.push(ViewFile { path, view });
            }
        }
    }
    views.sort_by_key(|v| v.view.name.to_lowercase());
    *a.views.borrow_mut() = views;
}

/// Lists Admin channels in the background, for Administrative Events.
fn start_admin_channels(a: &App) {
    run_in_background(a, || {
        UiEvent::AdminChannels(evcore::modern::admin_channels())
    });
}

fn run_in_background(a: &App, job: impl FnOnce() -> UiEvent + Send + 'static) {
    let queue = a.ui_queue.clone();
    let target = a.hwnd.0 as isize;
    let _ = std::thread::Builder::new()
        .name("evapp-task".into())
        .spawn(move || {
            let event = job();
            queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(event);
            // SAFETY: posting to a window from another thread is allowed; it fails harmlessly once the window is gone.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_UI,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
}

fn remember_saved_log(a: &App, path: &str) {
    let mut s = a.settings.borrow_mut();
    if !s.saved_logs.iter().any(|p| p.eq_ignore_ascii_case(path)) {
        s.saved_logs.push(path.to_string());
        s.save();
    }
}

fn current_view_index(a: &App) -> Option<usize> {
    match a.current_target.borrow().as_ref() {
        Some(Target::View(i)) => Some(*i),
        _ => None,
    }
}

/// Saves a view to `path` (or a new file in our folder), reloads the list and selects it.
fn save_view(a: &App, view: CustomView, path: Option<PathBuf>) {
    let path = path.unwrap_or_else(|| {
        let dir = views_dir();
        let _ = std::fs::create_dir_all(&dir);
        let taken: Vec<String> = std::fs::read_dir(&dir)
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        dir.join(new_file_name(&taken))
    });
    if let Err(e) = std::fs::write(&path, view.to_xml()) {
        dialogs::warn(
            a.hwnd,
            &format!("Could not save the view to {}: {e}", path.display()),
            "Custom View",
        );
        return;
    }
    load_views(a);
    let index = a.views.borrow().iter().position(|v| v.path == path);
    if let Some(i) = index {
        *a.select_after.borrow_mut() = Some(Target::View(i));
        // Force a reopen even if the same view was open.
        *a.current_target.borrow_mut() = None;
        *a.current.borrow_mut() = None;
    }
    populate_tree(a);
}

fn create_or_edit_view(a: &App, edit: Option<usize>) {
    let existing = edit.and_then(|i| {
        a.views
            .borrow()
            .get(i)
            .map(|v| (v.path.clone(), v.view.clone()))
    });
    let (filter, manual) = match (&existing, a.spec.borrow().filter.clone()) {
        // Back in the boxes if they can show the whole query, otherwise as XML.
        (Some((_, v)), _) => match evcore::Filter::from_query_list(&v.query, &v.paths()) {
            Some(f) => (f, None),
            None => (evcore::Filter::default(), Some(v.query.clone())),
        },
        (None, ViewFilter::Fields(f)) => (f, None),
        (None, ViewFilter::Query(q)) => (evcore::Filter::default(), Some(q)),
        (None, ViewFilter::None) => (evcore::Filter::default(), None),
    };
    let view_fields = match &existing {
        Some((_, v)) => (v.name.clone(), v.description.clone(), v.paths().join(",")),
        None => (String::new(), String::new(), current_paths(a).join(",")),
    };
    let input = FilterInput {
        filter,
        manual,
        paths: current_paths(a),
        sources: a.engine.sources(),
        view: Some(view_fields),
        names: names_lookup(),
    };
    let Some(out) = dialogs::filter(a.hwnd, input) else {
        return;
    };
    let Some((name, description, logs)) = out.view else {
        return;
    };
    let query = match out.result {
        FilterResult::Query(q) if q.trim_start().starts_with('<') => q,
        FilterResult::Query(q) => query_list(&logs, &q, None),
        FilterResult::Fields(f) => f.query_list(&logs, &a.engine.names(&f)),
    };
    save_view(
        a,
        CustomView {
            name,
            description,
            query,
        },
        existing.map(|(p, _)| p),
    );
}

// ---------------------------------------------------------------------------------------------------------------
// File dialogs and the clipboard

/// Shows an Open or Save dialog. `filter` uses `|` between entries. Returns the path and the chosen filter (1-based).
fn file_dialog(
    owner: HWND,
    save: bool,
    title: &str,
    filter: &str,
    default_ext: &str,
    initial: &str,
) -> Option<(String, u32)> {
    let mut buf = vec![0u16; 2048];
    for (i, c) in initial.encode_utf16().take(buf.len() - 1).enumerate() {
        buf[i] = c;
    }
    let filter: Vec<u16> = filter
        .encode_utf16()
        .map(|c| if c == '|' as u16 { 0 } else { c })
        .chain([0, 0])
        .collect();
    let title = wide(title);
    let ext = wide(default_ext);
    let mut flags = OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    flags |= if save {
        OFN_OVERWRITEPROMPT
    } else {
        OFN_FILEMUSTEXIST
    };
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        // Without a default extension the dialog leaves the typed name alone.
        lpstrDefExt: if default_ext.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(ext.as_ptr())
        },
        Flags: flags,
        ..Default::default()
    };
    // SAFETY: every pointer in `ofn` points to a local buffer that outlives the modal call, and `nMaxFile` is the
    // file buffer's length in characters.
    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        }
    };
    if !ok.as_bool() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some((String::from_utf16_lossy(&buf[..end]), ofn.nFilterIndex))
}

fn set_clipboard(owner: HWND, text: &str) -> bool {
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the clipboard is opened and closed here. The global block is allocated with room for `w`, locked
    // while `w` is copied into it, and handed to the clipboard, which then owns it.
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = false;
        if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
            let p = GlobalLock(mem).cast::<u16>();
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                let _ = GlobalUnlock(mem);
                const CF_UNICODETEXT: u32 = 13;
                ok = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).is_ok();
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Commands

fn move_selection(a: &App, delta: i32) {
    let rows = a.engine.rows();
    if rows == 0 {
        return;
    }
    let row = a
        .selected
        .get()
        .and_then(|p| a.engine.row_of(p))
        .unwrap_or(0);
    let next = (row as i64 + delta as i64).clamp(0, rows as i64 - 1) as u64;
    select_row(a, next);
}

/// Whether the list has an event above (-1) or below (+1) the selected one.
fn can_move_selection(a: &App, delta: i32) -> bool {
    a.selected
        .get()
        .and_then(|p| a.engine.row_of(p))
        .and_then(|row| row.checked_add_signed(delta as i64))
        .is_some_and(|row| row < a.engine.rows())
}

fn show_properties(a: &App) {
    if a.selected.get().is_none() || a.props_open.get() {
        return;
    }
    a.props_open.set(true);
    let source = PropertiesSource {
        text: Box::new(|mode| with_app(|a| event_text(a, mode)).unwrap_or_default()),
        step: Box::new(|d| {
            with_app(|a| move_selection(a, d));
        }),
        can_step: Box::new(|d| with_app(|a| can_move_selection(a, d)).unwrap_or(false)),
        copy: Box::new(|xml| {
            with_app(|a| copy_selected(a, xml));
        }),
    };
    dialogs::properties(a.hwnd, 0, source);
    a.props_open.set(false);
}

fn copy_selected(a: &App, as_xml: bool) {
    // SAFETY: no arguments.
    let focus = unsafe { GetFocus() };
    if focus == a.detail {
        // Copy the selected text of the detail pane, as an edit control does.
        send(a.detail, WM_COPY, 0, 0);
        return;
    }
    if let Some(pos) = a.selected.get() {
        set_status(a, 2, "Copying…");
        a.engine.copy(pos, as_xml);
    }
}

fn attach_task(a: &App) {
    let row = a
        .selected
        .get()
        .and_then(|p| a.engine.with_row(p, |r| r.clone()));
    let Some(row) = row else { return };
    let channel = if row.channel.is_empty() {
        log_name(a)
    } else {
        row.channel
    };
    let task = EventTask {
        name: format!("{channel}_{}_{}", row.provider, row.event_id).replace(['/', '\\', ':'], "-"),
        channel,
        provider: row.provider,
        event_id: row.event_id,
        ..Default::default()
    };
    let browse = |owner| {
        file_dialog(
            owner,
            false,
            "Choose a Program",
            "Programs (*.exe;*.bat;*.cmd;*.com)|*.exe;*.bat;*.cmd;*.com|All Files (*.*)|*.*",
            "",
            "",
        )
        .map(|(path, _)| path)
    };
    let Some(task) = dialogs::attach_task(a.hwnd, task, browse) else {
        return;
    };
    set_status(a, 2, "Creating the task…");
    run_in_background(a, move || {
        UiEvent::Done(
            "Attach Task",
            evcore::task::create(&task).map(|()| {
                format!(
                    "Created the task \"{}\". Find it in Task Scheduler under {}.",
                    task.name.trim(),
                    evcore::task::TASK_FOLDER
                )
            }),
        )
    });
}

/// The SIDs and task numbers for the names typed in the filter boxes, from the open log and Windows.
fn names_lookup() -> std::rc::Rc<dyn Fn(&evcore::Filter) -> evcore::filter::Names> {
    std::rc::Rc::new(|f| with_app(|a| a.engine.names(f)).unwrap_or_default())
}

fn filter_current_log(a: &App) {
    if a.current.borrow().is_none() {
        return;
    }
    let (filter, manual) = match a.spec.borrow().filter.clone() {
        ViewFilter::Fields(f) => (f, None),
        ViewFilter::Query(q) => (evcore::Filter::default(), Some(q)),
        ViewFilter::None => (evcore::Filter::default(), None),
    };
    let input = FilterInput {
        filter,
        manual,
        paths: current_paths(a),
        sources: a.engine.sources(),
        view: None,
        names: names_lookup(),
    };
    let Some(out) = dialogs::filter(a.hwnd, input) else {
        return;
    };
    let filter = match out.result {
        FilterResult::Fields(f) if f.is_empty() => ViewFilter::None,
        FilterResult::Fields(f) => ViewFilter::Fields(f),
        FilterResult::Query(q) => ViewFilter::Query(q),
    };
    let mut spec = a.spec.borrow().clone();
    spec.filter = filter;
    set_spec(a, spec);
}

fn find(a: &App, ask: bool) {
    let (text, down) = a.find.borrow().clone();
    let (text, down) = if ask || text.is_empty() {
        match dialogs::find(a.hwnd, &text, down) {
            Some(x) => x,
            None => return,
        }
    } else {
        (text, down)
    };
    *a.find.borrow_mut() = (text.clone(), down);
    let from = a.selected.get().and_then(|p| a.engine.row_of(p));
    a.searching.set(true);
    set_status(a, 2, &format!("Searching for \"{text}\"… Esc stops."));
    a.engine.find(&text, from, down);
}

/// The file and format to save as: a known extension in the typed name decides, otherwise the chosen type
/// (1-based) does, and its extension is added.
fn export_target(typed: &str, index: u32) -> (String, ExportFormat) {
    const TYPES: [(&str, ExportFormat); 4] = [
        (".evtx", ExportFormat::Evtx),
        (".xml", ExportFormat::Xml),
        (".txt", ExportFormat::Txt),
        (".csv", ExportFormat::Csv),
    ];
    let lower = typed.to_ascii_lowercase();
    if let Some((_, format)) = TYPES.iter().find(|(ext, _)| lower.ends_with(ext)) {
        return (typed.to_string(), *format);
    }
    let (ext, format) = TYPES[(index.max(1) as usize - 1).min(TYPES.len() - 1)];
    (format!("{typed}{ext}"), format)
}

fn save_events(a: &App, filtered: bool) {
    if a.current.borrow().is_none() {
        return;
    }
    let filtered = filtered && !a.spec.borrow().filter.is_none();
    let name = log_name(a)
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) { '-' } else { c })
        .collect::<String>();
    let (path, format) = loop {
        let Some((typed, index)) = file_dialog(
            a.hwnd,
            true,
            if filtered {
                "Save Filtered Events As"
            } else {
                "Save All Events As"
            },
            "Event Files (*.evtx)|*.evtx|XML (*.xml)|*.xml|Text (Tab delimited) (*.txt)|*.txt|CSV (Comma delimited) (*.csv)|*.csv",
            "",
            &name,
        ) else {
            return;
        };
        let (path, format) = export_target(&typed, index);
        // The dialog asks before replacing the name as typed; the added extension can lead to another file.
        if path == typed
            || !std::path::Path::new(&path).exists()
            || dialog::message(
                a.hwnd,
                &format!("{path} already exists.\nDo you want to replace it?"),
                "Save Events",
                MB_YESNO | MB_ICONWARNING,
            ) == IDYES
        {
            break (path, format);
        }
    };
    set_status(a, 2, "Saving…");
    a.engine.export(path, format, filtered);
}

fn open_saved_log(a: &App) {
    let Some((path, _)) = file_dialog(
        a.hwnd,
        false,
        "Open Saved Log",
        "Event Logs (*.evtx;*.evt;*.etl)|*.evtx;*.evt;*.etl|All Files (*.*)|*.*",
        "evtx",
        "",
    ) else {
        return;
    };
    remember_saved_log(a, &path);
    *a.select_after.borrow_mut() = Some(Target::Log(LogId::File(path)));
    populate_tree(a);
}

fn clear_log(a: &App) {
    let Some(channel) = current_channel(a) else {
        dialogs::warn(
            a.hwnd,
            "Only logs on this computer can be cleared.",
            "Clear Log",
        );
        return;
    };
    let answer = dialog::message(
        a.hwnd,
        &format!("Do you want to save \"{channel}\" before clearing it?"),
        "Clear Log",
        MB_YESNOCANCEL | MB_ICONQUESTION,
    );
    let backup = match answer {
        IDYES => match file_dialog(
            a.hwnd,
            true,
            "Save Log Before Clearing",
            "Event Files (*.evtx)|*.evtx",
            "evtx",
            &channel.replace('/', "-"),
        ) {
            Some((p, _)) => Some(p),
            None => return,
        },
        IDNO => None,
        _ => return,
    };
    set_status(a, 2, &format!("Clearing {channel}…"));
    run_in_background(a, move || {
        UiEvent::Done(
            "Clear Log",
            evcore::modern::clear_log(&channel, backup.as_deref())
                .map(|()| format!("Cleared {channel}.")),
        )
    });
}

fn log_properties(a: &App) {
    let Some(channel) = current_channel(a) else {
        dialogs::warn(
            a.hwnd,
            "Log Properties are available for the logs on this computer, not for saved logs or custom views.",
            "Log Properties",
        );
        return;
    };
    set_status(a, 2, "Reading log properties…");
    run_in_background(a, move || {
        UiEvent::LogProperties(evcore::modern::log_properties(&channel))
    });
}

fn handle_ui_events(a: &App) {
    let events: Vec<UiEvent> = a
        .ui_queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    for e in events {
        match e {
            UiEvent::AdminChannels(c) => {
                *a.admin_channels.borrow_mut() = Some(c);
                if a.pending_admin.get() {
                    open_target(a, Target::AdminEvents);
                }
            }
            UiEvent::Summary(request, result) => overview_ready(a, request, result),
            UiEvent::LogProperties(Err(e)) => {
                set_status(a, 2, &e.message);
                dialogs::warn(a.hwnd, &e.message, "Log Properties");
            }
            UiEvent::LogProperties(Ok(p)) => {
                set_status(a, 2, &log_name(a));
                let channel = p.name.clone();
                match dialogs::log_properties(a.hwnd, p) {
                    Some(LogPropsResult::Save {
                        enabled,
                        max_size,
                        retention,
                    }) => run_in_background(a, move || {
                        UiEvent::Done(
                            "Log Properties",
                            evcore::modern::save_log_properties(
                                &channel, enabled, max_size, retention,
                            )
                            .map(|()| format!("Saved the settings of {channel}.")),
                        )
                    }),
                    Some(LogPropsResult::Clear) => clear_log(a),
                    None => {}
                }
            }
            UiEvent::Done(title, Ok(text)) => {
                set_status(a, 2, &text);
                if title == "Clear Log" {
                    reopen(a);
                }
            }
            UiEvent::Done(title, Err(e)) => {
                set_status(a, 2, &e.message);
                let hint = if e.is_access_denied() {
                    "\n\nThis needs administrator rights: use File > Restart as administrator."
                } else {
                    ""
                };
                dialogs::warn(a.hwnd, &format!("{}{hint}", e.message), title);
            }
        }
    }
}

fn update_menu_checks(a: &App) {
    let s = a.settings.borrow();
    toggle_menu(a, IDM_ALL_LOGS, s.all_logs);
    toggle_menu(a, IDM_USE_CLASSIC, a.use_classic.get());
    for (i, id) in [IDM_DETAIL_GENERAL, IDM_DETAIL_FRIENDLY, IDM_DETAIL_XML]
        .into_iter()
        .enumerate()
    {
        toggle_menu(a, id, s.detail_mode == i as u8);
    }
}

fn toggle_menu(a: &App, id: u16, on: bool) {
    // SAFETY: `a.menu` is the App's live menu; integer arguments only.
    unsafe {
        CheckMenuItem(
            a.menu,
            id as u32,
            (MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }).0,
        );
    }
}

/// Greys out commands that don't apply to what's open.
fn update_menu_state(a: &App) {
    let open = a.current.borrow().is_some();
    let channel = current_channel(a).is_some();
    // A saved log gets no new events, so nothing could start a task.
    let file = matches!(*a.current.borrow(), Some(LogId::File(_)));
    let view = current_view_index(a).is_some();
    let selected = a.selected.get().is_some();
    let filtered = !a.spec.borrow().filter.is_none();
    let set = |id: u16, on: bool| {
        // SAFETY: `a.menu` is the App's live menu; integer arguments only.
        unsafe {
            let _ = EnableMenuItem(
                a.menu,
                id as u32,
                MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED },
            );
        }
    };
    set(IDM_REFRESH, open || a.overview.list.get().is_some());
    set(IDM_SAVE_ALL, open);
    set(IDM_SAVE_FILTERED, filtered);
    set(IDM_FILTER, open);
    set(IDM_CLEAR_FILTER, filtered);
    set(IDM_FIND, open);
    set(IDM_FIND_NEXT, open);
    set(IDM_PROPERTIES, selected);
    set(IDM_COPY, selected);
    set(IDM_COPY_XML, selected);
    set(IDM_ATTACH_TASK, selected && !file);
    set(IDM_EDIT_VIEW, view);
    set(IDM_DELETE_VIEW, view);
    set(IDM_EXPORT_VIEW, view);
    set(IDM_CLEAR_LOG, channel);
    set(IDM_LOG_PROPERTIES, channel);
}

fn context_menu(a: &App) {
    // SAFETY: the popup menu is created, shown modally and destroyed here; strings are static literals.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |id: u16, text: PCWSTR| {
            let _ = AppendMenuW(menu, MF_STRING, id as usize, text);
        };
        item(IDM_PROPERTIES, w!("Event &Properties"));
        item(IDM_COPY, w!("&Copy Details as Text"));
        item(IDM_COPY_XML, w!("Copy as &XML"));
        item(IDM_ATTACH_TASK, w!("Attach Tas&k To This Event..."));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(IDM_FILTER, w!("&Filter Current Log..."));
        item(IDM_FIND, w!("F&ind..."));
        item(IDM_CREATE_VIEW, w!("Create Custom &View..."));
        item(IDM_SAVE_ALL, w!("&Save All Events As..."));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, None, a.hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

/// # Safety
/// `lparam` must be the LPARAM of a WM_NOTIFY message sent to the main window, so it points to a live NMHDR
/// (and to the larger struct its `code` implies).
unsafe fn on_notify(lparam: LPARAM) -> Option<LRESULT> {
    // SAFETY: the caller guarantees `lparam` is the NMHDR pointer of a WM_NOTIFY message.
    let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
    // SAFETY: each cast follows a check of `hwndFrom` (one of our lists or the tree) and `code`, so `lparam` points to the
    // struct that notification carries (NMLVDISPINFOW, NMLVCACHEHINT, NMLISTVIEW or NMTREEVIEWW). For
    // LVN_GETDISPINFOW at most `cchTextMax` UTF-16 units, NUL included, are copied into `pszText`, which the list
    // view sized to `cchTextMax`.
    with_app(|a| unsafe {
        if hdr.hwndFrom == a.list {
            match hdr.code {
                LVN_GETDISPINFOW => {
                    let info = &mut *(lparam.0 as *mut NMLVDISPINFOW);
                    if (info.item.mask & LVIF_TEXT).0 != 0 && info.item.cchTextMax > 0 {
                        let text = cell_text(a, info.item.iItem as u64, info.item.iSubItem);
                        let mut buf = a.cell_text.borrow_mut();
                        buf.clear();
                        buf.extend(text.encode_utf16().take(info.item.cchTextMax as usize - 1));
                        buf.push(0);
                        std::ptr::copy_nonoverlapping(buf.as_ptr(), info.item.pszText.0, buf.len());
                    }
                    return Some(LRESULT(0));
                }
                LVN_ODCACHEHINT => {
                    let hint = &*(lparam.0 as *const NMLVCACHEHINT);
                    a.engine
                        .hint(hint.iFrom.max(0) as u64, hint.iTo.max(0) as u64);
                    return Some(LRESULT(0));
                }
                LVN_ITEMCHANGED => {
                    let nm = &*(lparam.0 as *const NMLISTVIEW);
                    let now = nm.uNewState & LVIS_SELECTED.0 != 0;
                    let before = nm.uOldState & LVIS_SELECTED.0 != 0;
                    if now && !before && nm.iItem >= 0 {
                        a.selected.set(a.engine.position(nm.iItem as u64));
                        *a.reselect.borrow_mut() = None; // the user has picked one meanwhile
                        show_selected(a);
                    }
                    return Some(LRESULT(0));
                }
                LVN_COLUMNCLICK => {
                    let nm = &*(lparam.0 as *const NMLISTVIEW);
                    on_column_click(a, nm.iSubItem);
                    return Some(LRESULT(0));
                }
                NM_DBLCLK | NM_RETURN => {
                    show_properties(a);
                    return Some(LRESULT(0));
                }
                NM_RCLICK => {
                    update_menu_state(a);
                    context_menu(a);
                    return Some(LRESULT(0));
                }
                _ => {}
            }
        } else if Some(hdr.hwndFrom) == a.overview.list.get() {
            match hdr.code {
                LVN_GETDISPINFOW => {
                    let info = &mut *(lparam.0 as *mut NMLVDISPINFOW);
                    if (info.item.mask & LVIF_TEXT).0 != 0 && info.item.cchTextMax > 0 {
                        let text = overview_text(a, info.item.iItem as usize, info.item.iSubItem);
                        let mut buf = a.cell_text.borrow_mut();
                        buf.clear();
                        buf.extend(text.encode_utf16().take(info.item.cchTextMax as usize - 1));
                        buf.push(0);
                        std::ptr::copy_nonoverlapping(buf.as_ptr(), info.item.pszText.0, buf.len());
                    }
                    return Some(LRESULT(0));
                }
                NM_DBLCLK | NM_RETURN => {
                    let row = send(
                        hdr.hwndFrom,
                        LVM_GETNEXTITEM,
                        usize::MAX,
                        LVNI_SELECTED as isize,
                    );
                    if let Ok(row) = usize::try_from(row) {
                        activate_overview_row(a, row);
                    }
                    return Some(LRESULT(0));
                }
                _ => {}
            }
        } else if hdr.hwndFrom == a.tree && hdr.code == TVN_SELCHANGEDW {
            let nm = &*(lparam.0 as *const NMTREEVIEWW);
            let index = nm.itemNew.lParam.0;
            // Only when the user picks a folder; rebuilding the tree moves the selection too.
            let by_user = nm.action == TVC_BYMOUSE || nm.action == TVC_BYKEYBOARD;
            if index == 0 && by_user && a.current_target.borrow().is_some() {
                close_log(a);
            }
            if index > 0 {
                let target = a.targets.borrow().get(index as usize - 1).cloned();
                // Compare in its own statement so the borrow ends before open_target borrows mutably.
                let already_open = target.is_some() && *a.current_target.borrow() == target;
                // The tree selects its first item by itself when it gets the focus with nothing selected.
                let unasked = target == Some(Target::Overview) && !by_user;
                if let (Some(t), false) = (target, already_open || unasked) {
                    open_target(a, t);
                }
            }
            return Some(LRESULT(0));
        }
        None
    })
    .flatten()
}

fn on_command(id: u16) {
    with_app(|a| match id {
        // SAFETY: `a.hwnd` is the live main window.
        IDM_EXIT => unsafe {
            let _ = DestroyWindow(a.hwnd);
        },
        IDM_REFRESH => reopen(a),
        IDM_OPEN_SAVED => open_saved_log(a),
        IDM_SAVE_ALL => save_events(a, false),
        IDM_SAVE_FILTERED => save_events(a, true),
        IDM_FILTER => filter_current_log(a),
        IDM_CLEAR_FILTER => {
            let mut spec = a.spec.borrow().clone();
            spec.filter = ViewFilter::None;
            set_spec(a, spec);
        }
        IDM_FIND => find(a, true),
        IDM_FIND_NEXT => find(a, false),
        IDM_STOP => {
            if a.searching.replace(false) {
                a.engine.cancel_find();
                set_status(a, 2, "Search stopped.");
            }
            a.engine.cancel_export();
        }
        IDM_PROPERTIES => show_properties(a),
        IDM_COPY => copy_selected(a, false),
        IDM_COPY_XML => copy_selected(a, true),
        IDM_ATTACH_TASK => attach_task(a),
        IDM_CREATE_VIEW => create_or_edit_view(a, None),
        IDM_EDIT_VIEW => {
            if let Some(i) = current_view_index(a) {
                create_or_edit_view(a, Some(i));
            }
        }
        IDM_DELETE_VIEW => {
            let Some(i) = current_view_index(a) else {
                return;
            };
            let Some((path, name)) = a
                .views
                .borrow()
                .get(i)
                .map(|v| (v.path.clone(), v.view.name.clone()))
            else {
                return;
            };
            if dialog::message(
                a.hwnd,
                &format!("Delete the custom view \"{name}\"?"),
                "Delete Custom View",
                MB_YESNO | MB_ICONQUESTION,
            ) != IDYES
            {
                return;
            }
            if let Err(e) = std::fs::remove_file(&path) {
                dialogs::warn(
                    a.hwnd,
                    &format!("Could not delete {}: {e}", path.display()),
                    "Delete Custom View",
                );
                return;
            }
            load_views(a);
            *a.select_after.borrow_mut() = Some(Target::AdminEvents);
            *a.current_target.borrow_mut() = None;
            populate_tree(a);
        }
        IDM_EXPORT_VIEW => {
            let Some(view) =
                current_view_index(a).and_then(|i| a.views.borrow().get(i).map(|v| v.view.clone()))
            else {
                return;
            };
            if let Some((path, _)) = file_dialog(
                a.hwnd,
                true,
                "Export Custom View",
                "Custom View (*.xml)|*.xml",
                "xml",
                &view.name,
            ) && let Err(e) = std::fs::write(&path, view.to_xml())
            {
                dialogs::warn(
                    a.hwnd,
                    &format!("Could not save {path}: {e}"),
                    "Export Custom View",
                );
            }
        }
        IDM_IMPORT_VIEW => {
            let Some((path, _)) = file_dialog(
                a.hwnd,
                false,
                "Import Custom View",
                "Custom View (*.xml)|*.xml",
                "xml",
                "",
            ) else {
                return;
            };
            match std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| CustomView::parse(&t))
            {
                Some(v) => save_view(a, v, None),
                None => dialogs::warn(
                    a.hwnd,
                    "That file isn't a custom view saved by Event Viewer.",
                    "Import Custom View",
                ),
            }
        }
        IDM_CLEAR_LOG => clear_log(a),
        IDM_LOG_PROPERTIES => log_properties(a),
        IDM_COLUMNS => {
            remember_columns(a);
            let current = a.settings.borrow().columns.clone();
            if let Some(cols) = dialogs::columns(a.hwnd, &current) {
                a.settings.borrow_mut().columns = cols;
                a.settings.borrow().save();
                rebuild_columns(a);
            }
        }
        IDM_ALL_LOGS => {
            let all = !a.settings.borrow().all_logs;
            a.settings.borrow_mut().all_logs = all;
            a.settings.borrow().save();
            a.engine.set_backends(backends(a.use_classic.get(), all));
            a.engine.enumerate();
            a.listing.set(true);
            set_status(a, 2, "Listing logs…");
            update_menu_checks(a);
        }
        IDM_DETAIL_GENERAL | IDM_DETAIL_FRIENDLY | IDM_DETAIL_XML => {
            a.settings.borrow_mut().detail_mode = (id - IDM_DETAIL_GENERAL) as u8;
            a.settings.borrow().save();
            update_menu_checks(a);
            show_selected(a);
        }
        IDM_USE_CLASSIC => {
            a.use_classic.set(!a.use_classic.get());
            update_menu_checks(a);
            a.engine
                .set_backends(backends(a.use_classic.get(), a.settings.borrow().all_logs));
            reopen(a);
        }
        IDM_CLASSIC_VIEWER => open_classic_viewer(),
        // SAFETY: `exe` is NUL-terminated and outlives ShellExecuteW; the other strings are static or null.
        IDM_ELEVATE => unsafe {
            if let Ok(exe) = std::env::current_exe() {
                let exe = wide(&exe.to_string_lossy());
                let r = ShellExecuteW(
                    Some(a.hwnd),
                    w!("runas"),
                    PCWSTR(exe.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
                if r.0 as isize > 32 {
                    let _ = DestroyWindow(a.hwnd);
                }
            }
        },
        IDM_ABOUT => {
            dialog::message(
                a.hwnd,
                &format!(
                    "event-viewer-rs {}\n\nA fast, non-blocking replacement for the Windows Event Viewer.",
                    env!("CARGO_PKG_VERSION")
                ),
                "About",
                MB_OK | MB_ICONINFORMATION,
            );
        }
        _ => {}
    });
}

fn open_classic_viewer() {
    std::thread::spawn(|| {
        let message = match classic_viewer_status() {
            ClassicViewer::NotInstalled => Some(
                "The Classic Event Viewer (els.dll) is not on this computer.".to_string(),
            ),
            ClassicViewer::NotRegistered => Some(
                "The Classic Event Viewer (els.dll) is on this computer but not registered.\n\n\
                 To enable it, run this in an administrator Command Prompt:\n\n    regsvr32 els.dll\n\n\
                 Then choose this command again."
                    .to_string(),
            ),
            ClassicViewer::Registered { console: Some(c) } => match launch_classic_viewer(Some(&c)) {
                Ok(()) => None,
                Err(e) => Some(format!("Could not start MMC: {e}")),
            },
            ClassicViewer::Registered { console: None } => match launch_classic_viewer(None) {
                Ok(()) => Some(
                    "MMC is starting. Press Ctrl+M, add \"Classic Event Viewer\", then save the console as\n\
                     %APPDATA%\\event-viewer-rs\\ClassicEventViewer.msc\n\nNext time this command opens it directly."
                        .to_string(),
                ),
                Err(e) => Some(format!("Could not start MMC: {e}")),
            },
        };
        if let Some(m) = message {
            let text = wide(&m);
            // SAFETY: `text` is NUL-terminated and outlives the modal MessageBoxW.
            unsafe {
                MessageBoxW(
                    None,
                    PCWSTR(text.as_ptr()),
                    w!("Classic Event Viewer"),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A panic must not unwind into Windows (that aborts the process with 0xC0000409). Catch it here; the panic
    // hook has already logged and reported it.
    // SAFETY: Windows only calls `wndproc` with the arguments of a real message for `hwnd`, which is what
    // `handle_message` requires.
    match std::panic::catch_unwind(|| unsafe { handle_message(hwnd, msg, wparam, lparam) }) {
        Ok(r) => r,
        // SAFETY: the message is passed on unchanged to the default window procedure.
        Err(_) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// # Safety
/// The arguments must be those of a real message for `hwnd`, as Windows passes them to the window procedure.
unsafe fn handle_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            layout(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = ((wparam.0 & 0xFFFF) as i32).max(96);
            with_app(|a| dpi_changed(a, dpi));
            // SAFETY: for WM_DPICHANGED, `lparam` points to the RECT Windows suggests for the window, valid during
            // the call.
            if let Some(rc) = unsafe { (lparam.0 as *const RECT).as_ref() } {
                // SAFETY: `hwnd` is the live window receiving this message.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            // No WM_SIZE comes when the size stays the same.
            layout(hwnd);
            LRESULT(0)
        }
        // SAFETY: this is a WM_NOTIFY message, so `lparam` is its NMHDR, as `on_notify` requires.
        WM_NOTIFY => unsafe { on_notify(lparam) }
            // SAFETY: the message is passed on unchanged to the default window procedure.
            .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }),
        WM_COMMAND => {
            on_command((wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }
        WM_APP_NOTICE => {
            with_app(handle_notices);
            LRESULT(0)
        }
        WM_APP_UI => {
            with_app(handle_ui_events);
            LRESULT(0)
        }
        WM_APP_OPEN_KIND => {
            with_app(open_kind);
            LRESULT(0)
        }
        WM_INITMENUPOPUP => {
            with_app(update_menu_state);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == NEW_EVENTS_TIMER => {
            with_app(|a| a.engine.check_for_new_events());
            LRESULT(0)
        }
        WM_SETCURSOR
            if HWND(wparam.0 as *mut _) == hwnd && (lparam.0 & 0xFFFF) as u32 == HTCLIENT =>
        {
            let mut pt = POINT::default();
            // SAFETY: `pt` is a local that outlives the calls, and `hwnd` is the window this message is for.
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            match with_app(|a| splitter_at(a, pt.x, pt.y)).unwrap_or(Drag::None) {
                // SAFETY: the message is passed on unchanged to the default window procedure.
                Drag::None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
                d => {
                    set_split_cursor(d);
                    LRESULT(1)
                }
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse_xy(lparam);
            with_app(|a| {
                let d = splitter_at(a, x, y);
                if d != Drag::None {
                    a.dragging.set(d);
                    set_split_cursor(d);
                    // SAFETY: `hwnd` is the live window receiving this message.
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_xy(lparam);
            let moved = with_app(|a| {
                let mut rc = RECT::default();
                // SAFETY: `rc` is a local that outlives the call, and `hwnd` is live.
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                }
                match a.dragging.get() {
                    Drag::Tree if rc.right > 0 => {
                        a.tree_frac.set(x as f64 / rc.right as f64);
                        true
                    }
                    Drag::List => {
                        let mut sb = RECT::default();
                        // SAFETY: `sb` is a local that outlives the call, and the status bar is live.
                        unsafe {
                            let _ = GetWindowRect(a.status, &mut sb);
                        }
                        let h = rc.bottom - (sb.bottom - sb.top);
                        if h > 0 {
                            a.list_frac.set(y as f64 / h as f64);
                        }
                        h > 0
                    }
                    _ => false,
                }
            })
            .unwrap_or(false);
            if moved {
                layout(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: no arguments; this releases our own mouse capture.
            unsafe {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_app(|a| a.dragging.set(Drag::None));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SMOKE_TIMER => {
            // SAFETY: `hwnd` is the live window receiving this message.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            with_app(|a| {
                remember_columns(a);
                a.settings.borrow().save();
            });
            // SAFETY: no arguments; this ends the message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: the message is passed on unchanged to the default window procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Client coordinates from a mouse message (signed, so they work with multiple monitors and capture).
fn mouse_xy(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as u16 as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
    )
}

/// Which splitter gap, if any, is at this client point.
fn splitter_at(a: &App, x: i32, y: i32) -> Drag {
    let gap = a.split_gap.get();
    let (sx, sy) = (a.split_x.get(), a.split_y.get());
    if (sx..sx + gap).contains(&x) {
        Drag::Tree
    } else if x >= sx + gap && (sy..sy + gap).contains(&y) && a.overview.list.get().is_none() {
        Drag::List
    } else {
        Drag::None
    }
}

fn set_split_cursor(d: Drag) {
    let id = if d == Drag::Tree {
        IDC_SIZEWE
    } else {
        IDC_SIZENS
    };
    // SAFETY: system cursors are loaded with no module, and SetCursor does not take ownership of the handle.
    unsafe {
        if let Ok(c) = LoadCursorW(None, id) {
            SetCursor(Some(c));
        }
    }
}

/// Path of the crash log: `%TEMP%\event-viewer-rs-crash.log`.
fn crash_log_path() -> std::path::PathBuf {
    std::env::temp_dir().join("event-viewer-rs-crash.log")
}

/// Writes every panic (with a backtrace) to the crash log, and tells the user once, since a GUI app has no console.
fn install_panic_hook() {
    static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let report = format!(
            "event-viewer-rs {} panicked on thread '{thread}':\n{info}\n\nBacktrace:\n{backtrace}\n\n",
            env!("CARGO_PKG_VERSION")
        );
        let path = crash_log_path();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            use std::io::Write;
            let _ = f.write_all(report.as_bytes());
        }
        eprintln!("{report}");
        if !SHOWN.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let text = wide(&format!(
                "Something went wrong: {info}\n\nDetails were saved to:\n{}\n\nPlease send that file.",
                path.display()
            ));
            // SAFETY: `text` is NUL-terminated and outlives the modal MessageBoxW.
            unsafe {
                MessageBoxW(
                    None,
                    PCWSTR(text.as_ptr()),
                    w!("event-viewer-rs"),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }));
}
