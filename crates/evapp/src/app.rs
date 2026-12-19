//! The Win32 front end. All window code runs on the UI thread; it only reads the engine's caches.

use crate::timefmt::local_date_time;
use evcore::classic::{
    ClassicBackend, ClassicViewer, classic_viewer_status, launch_classic_viewer,
};
use evcore::modern::ModernBackend;
use evcore::{Backend, Engine, LogId, LogNode, Notice, RowData};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, HBRUSH, HFONT, InvalidateRect, ScreenToClient,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_F5};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

const WM_APP_NOTICE: u32 = WM_APP + 1;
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
/// Process start, for `--timing`.
static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static TIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Command line: `[--log NAME] [--timing] [--smoke-test]`.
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

const IDM_EXIT: u16 = 1001;
const IDM_REFRESH: u16 = 1002;
const IDM_CLASSIC_VIEWER: u16 = 1003;
const IDM_USE_CLASSIC: u16 = 1004;
const IDM_SHOW_XML: u16 = 1005;
const IDM_ELEVATE: u16 = 1006;
const IDM_ABOUT: u16 = 1007;

const COLUMNS: &[(&str, i32)] = &[
    ("Level", 110),
    ("Date and Time", 170),
    ("Source", 220),
    ("Event ID", 80),
    ("Task Category", 160),
];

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
    /// Tree item lParam -> log.
    logs: RefCell<Vec<LogId>>,
    current: RefCell<Option<LogId>>,
    generation: Cell<u64>,
    selected: Cell<Option<u64>>,
    use_classic: Cell<bool>,
    show_xml: Cell<bool>,
    /// Scratch buffer for `LVN_GETDISPINFO` text.
    cell_text: RefCell<Vec<u16>>,
    /// The log opened at launch; selected in the tree once the tree arrives.
    startup: RefCell<String>,
    /// Event count of the open log, once known. Sorting needs it to map list rows to log positions.
    count: Cell<Option<u64>>,
    /// Date column sorted oldest first (the default, like the built-in viewer, is newest first).
    oldest_first: Cell<bool>,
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

fn backends(use_classic: bool) -> Vec<Arc<dyn Backend>> {
    let modern: Arc<dyn Backend> = Arc::new(ModernBackend::new());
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
    let startup_log = arg_value("--log").unwrap_or_else(|| "Application".into());
    let smoke = std::env::args().any(|a| a == "--smoke-test");
    SMOKE_TEST.store(smoke, std::sync::atomic::Ordering::SeqCst);
    // SAFETY: Win32 setup and message loop on the UI thread. Every struct passed by pointer is a local that
    // outlives its call, class and title strings are static `w!` literals, and the window procedure catches panics
    // before they can unwind into Windows.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_TREEVIEW_CLASSES | ICC_BAR_CLASSES,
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
        let accel = CreateAcceleratorTableW(&[ACCEL {
            fVirt: FVIRTKEY,
            key: VK_F5.0,
            cmd: IDM_REFRESH,
        }])
        .ok();

        with_app(|a| {
            *a.startup.borrow_mut() = startup_log.clone();
            a.engine.enumerate();
            // Open the first log straight away, in parallel with listing logs (which can take a second or two).
            open_log(a, LogId::Channel(startup_log.clone()));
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
        let bar = CreateMenu().expect("menu");
        let file = CreatePopupMenu().expect("menu");
        let _ = AppendMenuW(
            file,
            MF_STRING,
            IDM_ELEVATE as usize,
            w!("Restart as &administrator"),
        );
        let _ = AppendMenuW(file, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(file, MF_STRING, IDM_EXIT as usize, w!("E&xit"));
        let action = CreatePopupMenu().expect("menu");
        let _ = AppendMenuW(action, MF_STRING, IDM_REFRESH as usize, w!("&Refresh\tF5"));
        let _ = AppendMenuW(
            action,
            MF_STRING,
            IDM_CLASSIC_VIEWER as usize,
            w!("Open in &Classic Event Viewer"),
        );
        let view = CreatePopupMenu().expect("menu");
        let _ = AppendMenuW(
            view,
            MF_STRING,
            IDM_SHOW_XML as usize,
            w!("Show event &XML in the detail pane"),
        );
        let _ = AppendMenuW(
            view,
            MF_STRING,
            IDM_USE_CLASSIC as usize,
            w!("Use the c&lassic reader for classic logs"),
        );
        let help = CreatePopupMenu().expect("menu");
        let _ = AppendMenuW(help, MF_STRING, IDM_ABOUT as usize, w!("&About"));
        let _ = AppendMenuW(bar, MF_POPUP, file.0 as usize, w!("&File"));
        let _ = AppendMenuW(bar, MF_POPUP, action.0 as usize, w!("&Action"));
        let _ = AppendMenuW(bar, MF_POPUP, view.0 as usize, w!("&View"));
        let _ = AppendMenuW(bar, MF_POPUP, help.0 as usize, w!("&Help"));
        bar
    }
}

unsafe fn ui_font() -> Option<HFONT> {
    // SAFETY: `ncm` is a NONCLIENTMETRICSW with `cbSize` set, and its size is passed, as SPI_GETNONCLIENTMETRICS
    // requires.
    unsafe {
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(std::ptr::from_mut(&mut ncm).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
        Some(CreateFontIndirectW(&ncm.lfMessageFont))
    }
}

unsafe fn create_children(hwnd: HWND, instance: HINSTANCE, menu: HMENU) {
    // SAFETY: `hwnd` and `instance` are live (created by `run`). Every pointer sent in an LPARAM (column text,
    // LVCOLUMNW, status parts) points to a local that outlives the synchronous SendMessageW. The engine callback
    // only calls PostMessageW, which may be called from any thread and fails harmlessly on a destroyed window.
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

        if let Some(font) = ui_font() {
            for h in [tree, list, detail, status] {
                SendMessageW(
                    h,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }

        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex as isize)),
        );
        let scale = GetDpiForWindow(hwnd).max(96) as i32;
        for (i, (name, width)) in COLUMNS.iter().enumerate() {
            let mut text = wide(name);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: width * scale / 96,
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(i)),
                Some(LPARAM(std::ptr::from_ref(&col) as isize)),
            );
        }
        let parts = [200 * scale / 96, 360 * scale / 96, -1];
        SendMessageW(
            status,
            SB_SETPARTS,
            Some(WPARAM(parts.len())),
            Some(LPARAM(parts.as_ptr() as isize)),
        );

        let queue: Arc<Mutex<VecDeque<Notice>>> = Arc::default();
        let q = queue.clone();
        let target = hwnd.0 as isize;
        let engine = Engine::new(backends(false), move |notice| {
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

        let app = App {
            hwnd,
            tree,
            list,
            detail,
            status,
            menu,
            engine,
            queue,
            logs: RefCell::default(),
            current: RefCell::default(),
            generation: Cell::new(0),
            selected: Cell::new(None),
            use_classic: Cell::new(false),
            show_xml: Cell::new(false),
            cell_text: RefCell::new(Vec::with_capacity(512)),
            startup: RefCell::default(),
            count: Cell::new(None),
            oldest_first: Cell::new(false),
            tree_frac: Cell::new(0.22),
            list_frac: Cell::new(0.6),
            split_x: Cell::new(0),
            split_y: Cell::new(0),
            split_gap: Cell::new(5 * scale / 96),
            dragging: Cell::new(Drag::None),
        };
        APP.with(|a| {
            let _ = a.set(app);
        });
        with_app(update_sort_arrow);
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

/// Whether list rows are shown oldest first. Only for logs with a known count (streamed logs stay newest first).
fn reversed(a: &App) -> Option<u64> {
    a.count.get().filter(|_| a.oldest_first.get())
}

/// Maps a list row to a log position (0 = newest) and back; the mapping is its own inverse.
fn flip(a: &App, index: u64) -> u64 {
    match reversed(a) {
        Some(count) => count.saturating_sub(1).saturating_sub(index),
        None => index,
    }
}

/// Maps a range of log positions to the range of list rows that show them.
fn flip_range(a: &App, first: u64, last: u64) -> (u64, u64) {
    let (x, y) = (flip(a, first), flip(a, last));
    (x.min(y), x.max(y))
}

fn update_sort_arrow(a: &App) {
    // SAFETY: `item` outlives both synchronous SendMessageW calls, which only read or write it during the call.
    unsafe {
        let header = HWND(SendMessageW(a.list, LVM_GETHEADER, None, None).0 as *mut _);
        let mut item = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        if SendMessageW(
            header,
            HDM_GETITEMW,
            Some(WPARAM(1)),
            Some(LPARAM(std::ptr::from_mut(&mut item) as isize)),
        )
        .0 == 0
        {
            return;
        }
        let arrow = if a.oldest_first.get() {
            HDF_SORTUP
        } else {
            HDF_SORTDOWN
        };
        item.fmt =
            HEADER_CONTROL_FORMAT_FLAGS((item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0)) | arrow.0);
        SendMessageW(
            header,
            HDM_SETITEMW,
            Some(WPARAM(1)),
            Some(LPARAM(std::ptr::from_ref(&item) as isize)),
        );
    }
}

fn on_column_click(a: &App, column: i32) {
    if column != 1 {
        set_status(
            a,
            2,
            "Sorting by this column is not supported yet. Click Date and Time to reverse the order.",
        );
        return;
    }
    if a.count.get().is_none() {
        set_status(
            a,
            2,
            "This log is still loading, so it can only be shown newest first.",
        );
        return;
    }
    a.oldest_first.set(!a.oldest_first.get());
    update_sort_arrow(a);
    // Keep the same event selected, at its new row.
    let selected = a.selected.get();
    // SAFETY: the list view is live, and `item` outlives the synchronous SendMessageW.
    unsafe {
        let _ = InvalidateRect(Some(a.list), None, true);
        if let Some(pos) = selected {
            let row = flip(a, pos) as usize;
            SendMessageW(
                a.list,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(row)),
                Some(LPARAM(0)),
            );
            let item = LVITEMW {
                stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                ..Default::default()
            };
            SendMessageW(
                a.list,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(std::ptr::from_ref(&item) as isize)),
            );
        } else {
            SendMessageW(a.list, LVM_ENSUREVISIBLE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }
}

fn count_label(count: u64, complete: bool) -> String {
    let n = count.to_string();
    // Thousands separators, like the built-in viewer.
    let mut s = String::new();
    for (i, c) in n.chars().enumerate() {
        if i > 0 && (n.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    if complete {
        format!("{s} events")
    } else {
        format!("{s}+ events (loading)")
    }
}

fn open_log(a: &App, log: LogId) {
    let generation = a.engine.open(log.clone());
    a.generation.set(generation);
    a.selected.set(None);
    a.count.set(None);
    *a.current.borrow_mut() = Some(log.clone());
    set_item_count(a, 0, false);
    set_detail(a, "");
    set_status(a, 0, "");
    set_status(a, 2, &format!("Opening {log}…"));
}

fn reopen(a: &App) {
    let log = a.current.borrow().clone();
    if let Some(log) = log {
        open_log(a, log);
    }
}

/// Text for one list cell. Missing data shows a placeholder and is fetched in the background.
fn cell_text(a: &App, row: u64, column: i32) -> String {
    let index = flip(a, row);
    if column == 4 {
        return match a.engine.formatted(index) {
            Some(f) => f.task_category.clone(),
            None => "…".into(),
        };
    }
    a.engine
        .with_row(index, |r| match column {
            0 => r.level.label(),
            1 => local_date_time(r.time_created),
            2 => r.provider.clone(),
            3 => r.event_id.to_string(),
            _ => String::new(),
        })
        .unwrap_or_else(|| {
            if column == 0 {
                "Loading…".into()
            } else {
                String::new()
            }
        })
}

fn general_text(a: &App, row: &RowData, message: &str, task: &str, user: &str) -> String {
    let log = a
        .current
        .borrow()
        .as_ref()
        .map(|l| l.to_string())
        .unwrap_or_default();
    format!(
        "{message}\r\n\r\n\
         Log Name:\t{log}\r\n\
         Source:\t\t{}\r\n\
         Logged:\t\t{}\r\n\
         Event ID:\t\t{}\r\n\
         Task Category:\t{task}\r\n\
         Level:\t\t{}\r\n\
         Keywords:\t0x{:X}\r\n\
         User:\t\t{}\r\n\
         Computer:\t{}\r\n\
         Record ID:\t{}",
        row.provider,
        local_date_time(row.time_created),
        row.event_id,
        row.level.label(),
        row.keywords,
        if !user.is_empty() {
            user
        } else {
            row.user_sid.as_deref().unwrap_or("N/A")
        },
        row.computer,
        row.record_id,
    )
}

/// Shows the selected event in the detail pane, or queues what's missing.
fn show_selected(a: &App) {
    let Some(index) = a.selected.get() else {
        set_detail(a, "");
        return;
    };
    if a.show_xml.get() {
        set_detail(a, "Loading…");
        a.engine.request_details(index);
        return;
    }
    let row = a.engine.with_row(index, |r| r.clone());
    match (row, a.engine.formatted(index)) {
        (Some(row), Some(f)) => set_detail(
            a,
            &general_text(a, &row, &f.message, &f.task_category, &f.user),
        ),
        (Some(row), None) => set_detail(
            a,
            &general_text(a, &row, "Loading the description…", "…", ""),
        ),
        (None, _) => set_detail(a, "Loading…"),
    }
}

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
            Notice::Tree(Ok(tree)) => populate_tree(a, &tree),
            Notice::Tree(Err(e)) => set_status(a, 2, &format!("Could not list logs: {e}")),
            Notice::Opened {
                generation,
                count,
                backend,
            } if generation == current => {
                let log = a
                    .current
                    .borrow()
                    .as_ref()
                    .map(|l| l.to_string())
                    .unwrap_or_default();
                set_status(a, 1, &format!("Reader: {backend}"));
                set_status(a, 2, &log);
                match count {
                    Some(c) => {
                        a.count.set(Some(c));
                        set_item_count(a, c, false);
                        set_status(a, 0, &count_label(c, true));
                    }
                    None => set_status(a, 0, &count_label(0, false)),
                }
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
                let (r0, r1) = flip_range(a, first, first + len as u64 - 1);
                redraw_items(a, r0, r1);
                if first == 0 {
                    let log = a
                        .current
                        .borrow()
                        .as_ref()
                        .map(|l| l.to_string())
                        .unwrap_or_default();
                    report_first_rows(&log);
                }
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
                    let item = LVITEMW {
                        stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                        state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                        ..Default::default()
                    };
                    // SAFETY: the list view is live, and `item` outlives the synchronous SendMessageW.
                    unsafe {
                        SendMessageW(
                            a.list,
                            LVM_SETITEMSTATE,
                            Some(WPARAM(0)),
                            Some(LPARAM(std::ptr::from_ref(&item) as isize)),
                        );
                    }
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
            Notice::CountChanged {
                generation,
                count,
                complete,
            } if generation == current => {
                set_item_count(a, count, true);
                set_status(a, 0, &count_label(count, complete));
            }
            Notice::Formatted { generation, index } if generation == current => {
                let row = flip(a, index);
                redraw_items(a, row, row);
                if a.selected.get() == Some(index) && !a.show_xml.get() {
                    show_selected(a);
                }
            }
            Notice::Details {
                generation,
                index,
                xml,
            } if generation == current && a.selected.get() == Some(index) && a.show_xml.get() => {
                match xml {
                    Ok(x) => set_detail(a, &x),
                    Err(e) => set_detail(a, &e.message),
                }
            }
            Notice::NewEvents { generation, count } if generation == current => {
                let known = a.count.get().unwrap_or(count);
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
            _ => {} // a reply for a log the user has left
        }
    }
}

fn populate_tree(a: &App, root: &LogNode) {
    a.logs.borrow_mut().clear();
    // SAFETY: integer and handle arguments only, sent to the App's own tree view.
    unsafe {
        SendMessageW(a.tree, TVM_DELETEITEM, None, Some(LPARAM(TVI_ROOT.0)));
    }
    let mut first_log = None;
    insert_node(a, root, TVI_ROOT, 0, &mut first_log);
    // Select the log opened at launch. It is already open, so selecting it doesn't reopen it.
    if let Some(item) = first_log {
        // SAFETY: integer and handle arguments only, sent to the App's own tree view.
        unsafe {
            SendMessageW(
                a.tree,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(item.0)),
            );
        }
    }
}

fn insert_node(
    a: &App,
    node: &LogNode,
    parent: HTREEITEM,
    depth: usize,
    first_log: &mut Option<HTREEITEM>,
) {
    let label = if node.log.is_some() && !node.enabled {
        format!("{} (disabled)", node.label)
    } else {
        node.label.clone()
    };
    let mut text = wide(&label);
    let param = match &node.log {
        Some(log) => {
            let mut logs = a.logs.borrow_mut();
            logs.push(log.clone());
            logs.len() as isize // 1-based; 0 means folder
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
    // SAFETY: `insert` and the `text` it points to outlive the synchronous SendMessageW; the tree view copies the
    // text.
    let item = unsafe {
        SendMessageW(
            a.tree,
            TVM_INSERTITEMW,
            None,
            Some(LPARAM(std::ptr::from_ref(&insert) as isize)),
        )
    };
    let item = HTREEITEM(item.0);
    if first_log.is_none()
        && node
            .log
            .as_ref()
            .is_some_and(|l| l.name().eq_ignore_ascii_case(&a.startup.borrow()))
    {
        *first_log = Some(item);
    }
    for c in &node.children {
        insert_node(a, c, item, depth + 1, first_log);
    }
    // Expand the root and "Windows Logs".
    if depth == 0 || node.label == "Windows Logs" {
        // SAFETY: integer and handle arguments only, sent to the App's own tree view.
        unsafe {
            SendMessageW(
                a.tree,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(item.0)),
            );
        }
    }
}

/// # Safety
/// `lparam` must be the LPARAM of a WM_NOTIFY message sent to the main window, so it points to a live NMHDR
/// (and to the larger struct its `code` implies).
unsafe fn on_notify(lparam: LPARAM) -> Option<LRESULT> {
    // SAFETY: the caller guarantees `lparam` is the NMHDR pointer of a WM_NOTIFY message.
    let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
    // SAFETY: each cast follows a check of `hwndFrom` (our list or tree) and `code`, so `lparam` points to the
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
                    let (from, to) =
                        flip_range(a, hint.iFrom.max(0) as u64, hint.iTo.max(0) as u64);
                    a.engine.hint(from, to);
                    return Some(LRESULT(0));
                }
                LVN_ITEMCHANGED => {
                    let nm = &*(lparam.0 as *const NMLISTVIEW);
                    let now = nm.uNewState & LVIS_SELECTED.0 != 0;
                    let before = nm.uOldState & LVIS_SELECTED.0 != 0;
                    if now && !before && nm.iItem >= 0 {
                        a.selected.set(Some(flip(a, nm.iItem as u64)));
                        show_selected(a);
                    }
                    return Some(LRESULT(0));
                }
                LVN_COLUMNCLICK => {
                    let nm = &*(lparam.0 as *const NMLISTVIEW);
                    on_column_click(a, nm.iSubItem);
                    return Some(LRESULT(0));
                }
                _ => {}
            }
        } else if hdr.hwndFrom == a.tree && hdr.code == TVN_SELCHANGEDW {
            let nm = &*(lparam.0 as *const NMTREEVIEWW);
            let index = nm.itemNew.lParam.0;
            if index > 0 {
                let log = a.logs.borrow().get(index as usize - 1).cloned();
                // Compare in its own statement so the borrow ends before open_log borrows mutably.
                let already_open = log.is_some() && *a.current.borrow() == log;
                if let (Some(log), false) = (log, already_open) {
                    open_log(a, log);
                }
            }
            return Some(LRESULT(0));
        }
        None
    })
    .flatten()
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

fn on_command(id: u16) {
    with_app(|a| match id {
        // SAFETY: `a.hwnd` is the live main window.
        IDM_EXIT => unsafe {
            let _ = DestroyWindow(a.hwnd);
        },
        IDM_REFRESH => reopen(a),
        IDM_SHOW_XML => {
            a.show_xml.set(!a.show_xml.get());
            toggle_menu(a, IDM_SHOW_XML, a.show_xml.get());
            show_selected(a);
        }
        IDM_USE_CLASSIC => {
            a.use_classic.set(!a.use_classic.get());
            toggle_menu(a, IDM_USE_CLASSIC, a.use_classic.get());
            a.engine.set_backends(backends(a.use_classic.get()));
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
        // SAFETY: `text` is NUL-terminated and outlives the modal MessageBoxW.
        IDM_ABOUT => unsafe {
            let text = wide(&format!(
                "event-viewer-rs {}\n\nA fast, non-blocking replacement for the Windows Event Viewer.",
                env!("CARGO_PKG_VERSION")
            ));
            MessageBoxW(
                Some(a.hwnd),
                PCWSTR(text.as_ptr()),
                w!("About"),
                MB_OK | MB_ICONINFORMATION,
            );
        },
        _ => {}
    });
}

/// Checks for the legacy viewer off the UI thread (it reads the registry), then launches it or explains why not.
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
    } else if x >= sx + gap && (sy..sy + gap).contains(&y) {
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
