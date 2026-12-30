//! The engine: owns the open log, the caches, the index and the worker threads.
//!
//! The UI calls the non-blocking methods here (`with_row`, `formatted`, `hint`, `position`, ...). They only look at
//! caches, queue work on a miss and return at once. Workers do the backend calls and report back through the
//! `notify` callback, which the UI turns into a window message.
//!
//! Rows are addressed two ways:
//! - a **position** is an event's place in the log as read, 0 = newest (for streamed logs: the order read);
//! - a **row** is a line in the list, which a filter or sort maps to a position (`position`).

use crate::backend::{Backend, Error, OpenLog};
use crate::eventxml;
use crate::filter::{Filter, Labels, Names};
use crate::index::{Entry, Index};
use crate::model::{Column, Formatted, LogId, LogNode, RowData};
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Rows per page read from a backend.
pub const PAGE_LEN: u32 = 256;
/// Pages kept in memory (32 768 rows).
pub const MAX_PAGES: usize = 128;
/// Formatted rows kept in memory.
pub const MAX_FORMATTED: usize = 4096;
/// Worker threads.
pub const WORKERS: usize = 4;
/// Rows the indexer reads per batch.
pub const INDEX_BATCH: u32 = 1024;
/// Readers that build the index of a large log in parallel.
pub const INDEX_THREADS: usize = 2;
/// Logs with at least this many events are indexed in parallel.
pub const PARALLEL_INDEX_MIN: u64 = 50_000;
/// Wait after the first page before indexing, so the first screen isn't slowed down.
const INDEX_DELAY: Duration = Duration::from_millis(150);
/// How often long jobs report progress.
const PROGRESS_EVERY: Duration = Duration::from_millis(150);
/// Most distinct values whose names are looked up for a sort or filter (task categories, users, ...).
const MAX_LABELS: usize = 5000;

/// What the engine reports to the UI. `generation` lets the UI drop replies for a log it no longer shows.
#[derive(Debug, Clone)]
pub enum Notice {
    Opened {
        generation: u64,
        count: Option<u64>,
        backend: &'static str,
    },
    OpenFailed {
        generation: u64,
        error: Error,
    },
    PageReady {
        generation: u64,
        first: u64,
        len: u32,
    },
    PageFailed {
        generation: u64,
        first: u64,
        error: Error,
    },
    /// The row count grew (streamed logs) or changed after a refresh.
    CountChanged {
        generation: u64,
        count: u64,
        complete: bool,
    },
    Formatted {
        generation: u64,
        index: u64,
    },
    Details {
        generation: u64,
        index: u64,
        xml: Result<String, Error>,
    },
    /// The log on disk now has `count` events (more than when it was opened). Shown as a hint; rows don't shift.
    NewEvents {
        generation: u64,
        count: u64,
    },
    Tree(Result<LogNode, Error>),
    /// The background index has read `done` events (of `total`, if known).
    IndexProgress {
        generation: u64,
        done: u64,
        total: Option<u64>,
    },
    IndexReady {
        generation: u64,
        len: u64,
        capped: bool,
    },
    IndexFailed {
        generation: u64,
        error: Error,
    },
    /// The list now has `len` rows under the current filter and sort. `pending` means the filter or sort is
    /// waiting for the index; the rows shown until then are unsorted or empty.
    ViewReady {
        generation: u64,
        len: u64,
        pending: bool,
    },
    ViewFailed {
        generation: u64,
        error: Error,
    },
    FindProgress {
        generation: u64,
        searched: u64,
    },
    /// Find finished: the matching row, or `None`. `wrapped` if the search went past the end and started over.
    /// `field` names where the text was found (like "Computer"), so a match outside the description makes sense.
    Found {
        generation: u64,
        row: Option<u64>,
        wrapped: bool,
        field: &'static str,
    },
    /// Text for the clipboard (Copy).
    Copied {
        generation: u64,
        text: Result<String, Error>,
    },
    ExportProgress {
        done: u64,
        total: u64,
    },
    ExportDone {
        result: Result<String, Error>,
    },
}

/// Which events the list shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ViewFilter {
    #[default]
    None,
    /// The Filter dialog's fields, evaluated in memory.
    Fields(Filter),
    /// An XPath expression or `<QueryList>` typed by the user, run by the Event Log service.
    Query(String),
}

impl ViewFilter {
    pub fn is_none(&self) -> bool {
        matches!(self, ViewFilter::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: Column,
    pub ascending: bool,
}

impl Default for Sort {
    /// Newest first, like the built-in viewer.
    fn default() -> Self {
        Sort {
            column: Column::DateTime,
            ascending: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewSpec {
    pub filter: ViewFilter,
    pub sort: Sort,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Evtx,
    Xml,
    Csv,
    Txt,
}

impl ExportFormat {
    pub fn from_path(path: &str) -> ExportFormat {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".xml") {
            ExportFormat::Xml
        } else if lower.ends_with(".csv") {
            ExportFormat::Csv
        } else if lower.ends_with(".txt") {
            ExportFormat::Txt
        } else {
            ExportFormat::Evtx
        }
    }
}

type Notify = Box<dyn Fn(Notice) + Send + Sync>;
pub type TimeFormat = Arc<dyn Fn(u64) -> String + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Prefetch = 1,
    Format = 2,
    Visible = 3,
    Open = 4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JobKind {
    Open(LogId),
    CheckCount,
    Page(u64),
    Format(u64),
    Details(u64),
    Copy(u64, bool),
}

#[derive(Debug, PartialEq, Eq)]
struct Job {
    priority: Priority,
    seq: u64,
    generation: u64,
    kind: JobKind,
}

impl Ord for Job {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Higher priority first; within a priority, the newest request first,
        // so the rows the user scrolled to last are read first.
        (self.priority, self.seq).cmp(&(other.priority, other.seq))
    }
}

impl PartialOrd for Job {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// How list rows map to positions.
#[derive(Clone, Debug, Default)]
enum View {
    /// Row = position.
    #[default]
    Identity,
    /// Row = count - 1 - position (oldest first).
    Reversed,
    /// Row i shows position `rows[i]`.
    Rows(Arc<Vec<u32>>),
}

/// Names looked up from publisher metadata, keyed by what they depend on (ids are index string ids).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum LabelKey {
    Task(u32, u16),
    Opcode(u32, u8),
    Keywords(u32, u64),
    User(u32),
}

#[derive(Default)]
struct State {
    generation: u64,
    log: Option<Arc<dyn OpenLog>>,
    log_id: Option<LogId>,
    backend: Option<Arc<dyn Backend>>,
    /// Known row count. For streamed logs this grows as the index fills.
    count: u64,
    /// True once the full count is known.
    complete: bool,
    pages: HashMap<u64, Arc<Vec<RowData>>>,
    page_lru: VecDeque<u64>,
    pages_inflight: HashSet<u64>,
    formatted: HashMap<u64, Arc<Formatted>>,
    formatted_lru: VecDeque<u64>,
    format_inflight: HashSet<u64>,
    queue: BinaryHeap<Job>,
    seq: u64,
    shutdown: bool,
    index: Option<Arc<RwLock<Index>>>,
    index_started: bool,
    /// Record ID of the newest event as the pager saw it, so the indexer can line up with it.
    anchor: Option<u64>,
    spec: ViewSpec,
    view: View,
    view_pending: bool,
    view_seq: u64,
    labels: HashMap<LabelKey, String>,
}

impl State {
    fn push(&mut self, priority: Priority, kind: JobKind) {
        self.seq += 1;
        let job = Job {
            priority,
            seq: self.seq,
            generation: self.generation,
            kind,
        };
        self.queue.push(job);
    }

    fn touch_page(&mut self, page: u64) {
        if let Some(pos) = self.page_lru.iter().position(|&p| p == page) {
            self.page_lru.remove(pos);
        }
        self.page_lru.push_back(page);
    }

    fn seekable(&self) -> bool {
        self.log.as_ref().is_some_and(|l| l.seekable())
    }

    fn index_complete(&self) -> bool {
        self.index.as_ref().is_some_and(|ix| read(ix).complete)
    }

    /// Rows in the list.
    fn rows(&self) -> u64 {
        match &self.view {
            View::Rows(r) => r.len() as u64,
            _ => self.count,
        }
    }

    fn position(&self, row: u64) -> Option<u64> {
        match &self.view {
            View::Identity => (row < self.count).then_some(row),
            View::Reversed => (row < self.count).then(|| self.count - 1 - row),
            View::Rows(r) => r.get(row as usize).map(|&p| p as u64),
        }
    }

    /// The row at a position: from the index if it has it, otherwise from the page cache.
    fn row(&self, pos: u64) -> Option<RowData> {
        if let Some(ix) = &self.index {
            let ix = read(ix);
            if let Some(r) = ix.row(pos as usize) {
                return Some(r);
            }
        }
        self.pages
            .get(&(pos / PAGE_LEN as u64))
            .and_then(|p| p.get((pos % PAGE_LEN as u64) as usize).cloned())
    }

    fn has_row(&self, pos: u64) -> bool {
        self.index
            .as_ref()
            .is_some_and(|ix| (pos as usize) < read(ix).len())
            || self.pages.contains_key(&(pos / PAGE_LEN as u64))
    }

    /// A view that needs no index, if the spec allows one.
    fn quick_view(&self) -> Option<View> {
        if !self.spec.filter.is_none() {
            return None;
        }
        if self.seekable() {
            match self.spec.sort {
                Sort {
                    column: Column::DateTime,
                    ascending: false,
                } => return Some(View::Identity),
                Sort {
                    column: Column::DateTime,
                    ascending: true,
                } => return Some(View::Reversed),
                _ => {}
            }
        } else if !self.index_complete() {
            // Streamed logs show rows in the order read until the index is complete.
            return Some(View::Identity);
        }
        None
    }
}

fn read(ix: &RwLock<Index>) -> std::sync::RwLockReadGuard<'_, Index> {
    ix.read().unwrap_or_else(|e| e.into_inner())
}

fn write(ix: &RwLock<Index>) -> std::sync::RwLockWriteGuard<'_, Index> {
    ix.write().unwrap_or_else(|e| e.into_inner())
}

struct Inner {
    backends: Mutex<Vec<Arc<dyn Backend>>>,
    notify: Notify,
    state: Mutex<State>,
    wake: Condvar,
    time: Mutex<TimeFormat>,
    find_seq: AtomicU64,
    export_seq: AtomicU64,
}

impl Inner {
    fn backends(&self) -> Vec<Arc<dyn Backend>> {
        self.backends
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn time(&self) -> TimeFormat {
        self.time.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct Engine {
    inner: Arc<Inner>,
    workers: Vec<JoinHandle<()>>,
}

/// Current time as a FILETIME.
pub fn now_filetime() -> u64 {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (unix.as_secs() + 11_644_473_600) * 10_000_000 + unix.subsec_nanos() as u64 / 100
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            // A bug in a job must not take the process down; the job's notices simply stop.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        });
}

impl Engine {
    /// `backends` are tried in order; the first that supports a log opens it.
    pub fn new(
        backends: Vec<Arc<dyn Backend>>,
        notify: impl Fn(Notice) + Send + Sync + 'static,
    ) -> Engine {
        assert!(!backends.is_empty(), "at least one backend");
        let inner = Arc::new(Inner {
            backends: Mutex::new(backends),
            notify: Box::new(notify),
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            time: Mutex::new(Arc::new(crate::filter::iso_time)),
            find_seq: AtomicU64::new(0),
            export_seq: AtomicU64::new(0),
        });
        let workers = (0..WORKERS)
            .map(|i| {
                let inner = inner.clone();
                std::thread::Builder::new()
                    .name(format!("evcore-worker-{i}"))
                    .spawn(move || worker(inner))
                    .expect("spawn worker")
            })
            .collect();
        Engine { inner, workers }
    }

    /// How dates are written when copying and saving as text (the UI passes the user's locale format).
    pub fn set_time_format(&self, f: TimeFormat) {
        *self.inner.time.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    /// Lists logs on a background thread; the result arrives as `Notice::Tree`.
    /// With `all`, Analytic and Debug logs are listed too.
    pub fn enumerate(&self) {
        let inner = self.inner.clone();
        std::thread::Builder::new()
            .name("evcore-enumerate".into())
            .spawn(move || {
                let tree = inner
                    .backends()
                    .last()
                    .cloned()
                    .expect("backend")
                    .enumerate();
                (inner.notify)(Notice::Tree(tree));
            })
            .expect("spawn enumerator");
    }

    /// Starts opening a log and returns its generation. Everything about the previous log is dropped, including
    /// any filter; the sort order is kept.
    pub fn open(&self, log: LogId) -> u64 {
        self.reset(Some(log))
    }

    /// Closes the open log and returns the new generation: no rows, and nothing more is read.
    pub fn close(&self) -> u64 {
        self.reset(None)
    }

    fn reset(&self, open: Option<LogId>) -> u64 {
        let mut s = self.inner.lock();
        s.generation += 1;
        s.log = None;
        s.log_id = None;
        s.backend = None;
        s.count = 0;
        s.complete = false;
        s.pages.clear();
        s.page_lru.clear();
        s.pages_inflight.clear();
        s.formatted.clear();
        s.formatted_lru.clear();
        s.format_inflight.clear();
        s.queue.clear();
        s.index = None;
        s.index_started = false;
        s.anchor = None;
        s.spec.filter = ViewFilter::None;
        s.view = View::Identity;
        s.view_pending = false;
        s.view_seq += 1;
        s.labels.clear();
        if let Some(log) = open {
            s.push(Priority::Open, JobKind::Open(log));
        }
        let generation = s.generation;
        drop(s);
        self.inner.find_seq.fetch_add(1, Ordering::SeqCst);
        self.inner.wake.notify_all();
        generation
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().generation
    }

    /// Known event count of the log (by position) and whether it is final.
    pub fn count(&self) -> (u64, bool) {
        let s = self.inner.lock();
        (s.count, s.complete)
    }

    /// Rows in the list under the current filter.
    pub fn rows(&self) -> u64 {
        self.inner.lock().rows()
    }

    /// The position shown at a list row.
    pub fn position(&self, row: u64) -> Option<u64> {
        self.inner.lock().position(row)
    }

    /// The list row that shows a position, if it is in the view. Linear in the view size for sorted views.
    pub fn row_of(&self, pos: u64) -> Option<u64> {
        let s = self.inner.lock();
        match &s.view {
            View::Identity => (pos < s.count).then_some(pos),
            View::Reversed => (pos < s.count).then(|| s.count - 1 - pos),
            View::Rows(r) => r.iter().position(|&p| p as u64 == pos).map(|i| i as u64),
        }
    }

    /// List rows that show positions `first..=last` (for redrawing after a page arrives). `None` if they are
    /// scattered (a sorted view), in which case the caller redraws what's visible.
    pub fn rows_for_positions(&self, first: u64, last: u64) -> Option<(u64, u64)> {
        let s = self.inner.lock();
        match &s.view {
            View::Identity => Some((first, last)),
            View::Reversed => {
                let c = s.count.saturating_sub(1);
                Some((c.saturating_sub(last), c.saturating_sub(first)))
            }
            View::Rows(_) => None,
        }
    }

    pub fn view_spec(&self) -> ViewSpec {
        self.inner.lock().spec.clone()
    }

    /// Index progress: (events indexed, complete).
    pub fn index_status(&self) -> (u64, bool) {
        let s = self.inner.lock();
        match &s.index {
            Some(ix) => {
                let ix = read(ix);
                (ix.len() as u64, ix.complete)
            }
            None => (0, false),
        }
    }

    /// Calls `f` with the row at a position if it is cached. On a miss, queues its page at visible priority and
    /// returns `None`.
    pub fn with_row<R>(&self, index: u64, f: impl FnOnce(&RowData) -> R) -> Option<R> {
        let page = index / PAGE_LEN as u64;
        let mut s = self.inner.lock();
        if let Some(ix) = &s.index {
            let ix = ix.clone();
            let ix = read(&ix);
            if (index as usize) < ix.len() {
                drop(s);
                return ix.row(index as usize).as_ref().map(f);
            }
        }
        if let Some(rows) = s.pages.get(&page).cloned() {
            s.touch_page(page);
            drop(s);
            return rows.get((index % PAGE_LEN as u64) as usize).map(f);
        }
        if s.seekable() && s.pages_inflight.insert(page) {
            s.push(Priority::Visible, JobKind::Page(page));
            drop(s);
            self.inner.wake.notify_one();
        }
        None
    }

    /// Returns the formatted text if cached; otherwise queues formatting (if the row is loaded) and returns `None`.
    pub fn formatted(&self, index: u64) -> Option<Arc<Formatted>> {
        let mut s = self.inner.lock();
        if let Some(f) = s.formatted.get(&index) {
            return Some(f.clone());
        }
        if s.has_row(index) && s.format_inflight.insert(index) {
            s.push(Priority::Format, JobKind::Format(index));
            drop(s);
            self.inner.wake.notify_one();
        }
        None
    }

    /// Tells the engine which list rows are about to be shown, so it can read them ahead (from `LVN_ODCACHEHINT`).
    pub fn hint(&self, from: u64, to: u64) {
        let mut s = self.inner.lock();
        if s.log.is_none() || !s.seekable() {
            return;
        }
        let (from, to) = match &s.view {
            View::Identity => (from, to),
            View::Reversed => {
                let c = s.count.saturating_sub(1);
                (c.saturating_sub(to), c.saturating_sub(from))
            }
            View::Rows(_) => return, // sorted views are served from the index
        };
        let first = from / PAGE_LEN as u64;
        let last = to / PAGE_LEN as u64 + 1; // one page of read-ahead
        let indexed = s
            .index
            .as_ref()
            .map(|ix| read(ix).len() as u64)
            .unwrap_or(0);
        let mut queued = false;
        for page in first..=last {
            if (page * PAGE_LEN as u64) >= s.count && s.complete {
                break;
            }
            if (page + 1) * PAGE_LEN as u64 <= indexed {
                continue;
            }
            if !s.pages.contains_key(&page) && s.pages_inflight.insert(page) {
                s.push(Priority::Prefetch, JobKind::Page(page));
                queued = true;
            }
        }
        drop(s);
        if queued {
            self.inner.wake.notify_all();
        }
    }

    /// Loads the XML for the event at a position; the result arrives as `Notice::Details`.
    pub fn request_details(&self, index: u64) {
        let mut s = self.inner.lock();
        s.push(Priority::Visible, JobKind::Details(index));
        drop(s);
        self.inner.wake.notify_one();
    }

    /// Builds the clipboard text for the event at a position (details as text, or its XML);
    /// arrives as `Notice::Copied`.
    pub fn copy(&self, index: u64, as_xml: bool) {
        let mut s = self.inner.lock();
        s.push(Priority::Visible, JobKind::Copy(index, as_xml));
        drop(s);
        self.inner.wake.notify_one();
    }

    /// Checks in the background whether the open log has grown; reports `Notice::NewEvents` if so.
    pub fn check_for_new_events(&self) {
        let mut s = self.inner.lock();
        if s.log.is_none() || !s.complete || !s.seekable() {
            return;
        }
        s.push(Priority::Prefetch, JobKind::CheckCount);
        drop(s);
        self.inner.wake.notify_one();
    }

    /// Replaces the backends (e.g. when the user turns the Classic backend on or off).
    /// Takes effect the next time a log is opened.
    pub fn set_backends(&self, backends: Vec<Arc<dyn Backend>>) {
        assert!(!backends.is_empty(), "at least one backend");
        *self
            .inner
            .backends
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = backends;
    }

    /// Sets the filter and sort. The result arrives as `Notice::ViewReady` (at once if no index is needed).
    pub fn set_view(&self, spec: ViewSpec) {
        let mut s = self.inner.lock();
        s.spec = spec;
        apply_view(&self.inner, s);
    }

    /// Provider names in the open log (for the Filter dialog), once the index is complete.
    pub fn sources(&self) -> Vec<String> {
        let s = self.inner.lock();
        let Some(ix) = s.index.clone() else {
            return Vec::new();
        };
        drop(s);
        let ix = read(&ix);
        let ids: HashSet<u32> = ix.entries.iter().map(|e| e.provider).collect();
        let mut names: Vec<String> = ids
            .into_iter()
            .map(|i| ix.str(i).to_string())
            .filter(|n| !n.is_empty())
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    /// Searches the list for `text` (case-insensitive) in the description and the main columns, starting after
    /// `from` (or at the top/bottom if `None`), going down or up, wrapping once. Arrives as `Notice::Found`.
    pub fn find(&self, text: &str, from: Option<u64>, down: bool) {
        let seq = self.inner.find_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let inner = self.inner.clone();
        let needle = text.to_lowercase();
        spawn("evcore-find", move || {
            find_job(&inner, seq, &needle, from, down)
        });
    }

    pub fn cancel_find(&self) {
        self.inner.find_seq.fetch_add(1, Ordering::SeqCst);
    }

    /// Saves events to `target`. `filtered`: only the rows in the list, in list order; otherwise every event.
    /// Progress arrives as `Notice::ExportProgress`, the end as `Notice::ExportDone`.
    pub fn export(&self, target: String, format: ExportFormat, filtered: bool) {
        let seq = self.inner.export_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let inner = self.inner.clone();
        spawn("evcore-export", move || {
            let result = export_job(&inner, seq, &target, format, filtered).map(|()| target);
            (inner.notify)(Notice::ExportDone { result });
        });
    }

    pub fn cancel_export(&self) {
        self.inner.export_seq.fetch_add(1, Ordering::SeqCst);
    }

    /// The SIDs and task numbers for the names typed in `f`, for a query such as a custom view's. Task category
    /// names come from the open log: this formats one event for each task it hasn't named yet. Account names
    /// the log doesn't use are asked of Windows.
    pub fn names(&self, f: &Filter) -> Names {
        let mut columns = Vec::new();
        if f.needs_task_names() {
            columns.push(Column::TaskCategory);
        }
        if f.needs_user_names() {
            columns.push(Column::User);
        }
        let (log, ix) = {
            let s = self.inner.lock();
            (s.log.clone(), s.index.clone())
        };
        if let (Some(log), Some(ix)) = (log, ix) {
            resolve_labels(&self.inner, &log, &ix, &columns, &|| false);
        }
        #[allow(unused_mut)]
        let mut names = names_in(&self.inner.lock(), f);
        #[cfg(windows)]
        for u in &f.users {
            let key = u.to_lowercase();
            if !crate::filter::is_sid(u)
                && !names.users.contains_key(&key)
                && let Some(sid) = crate::account::sid_of(u)
            {
                names.users.insert(key, sid);
            }
        }
        names
    }

    /// The `<QueryList>` that selects what the list shows (for the filter's XML view, saving, and custom views).
    /// `None` if the open log can't be expressed as one (nothing open).
    pub fn current_query(&self) -> Option<String> {
        let s = self.inner.lock();
        query_for(&s, true)
    }
}

/// The query for the open log, filtered by the current filter if `filtered`.
fn query_for(s: &State, filtered: bool) -> Option<String> {
    let id = s.log_id.as_ref()?;
    let path = match id {
        LogId::Channel(c) => c.clone(),
        LogId::File(f) => format!("file://{f}"),
        LogId::Query { xml, .. } => {
            return Some(xml.clone());
        }
    };
    let filter = if filtered {
        s.spec.filter.clone()
    } else {
        ViewFilter::None
    };
    Some(match filter {
        ViewFilter::None => crate::filter::query_list(&[path], "*", None),
        ViewFilter::Query(q) if q.trim_start().starts_with('<') => q,
        ViewFilter::Query(q) => crate::filter::query_list(&[path], &q, None),
        ViewFilter::Fields(f) => f.query_list(&[path], &names_in(s, &f)),
    })
}

/// The SIDs and task numbers for the names typed in `f`, from the names the open log was seen to use.
fn names_in(s: &State, f: &Filter) -> Names {
    let mut out = Names::default();
    let Some(ix) = s.index.as_ref() else {
        return out;
    };
    let ix = read(ix);
    for (k, v) in &s.labels {
        match *k {
            LabelKey::User(id) if f.users.iter().any(|u| u.eq_ignore_ascii_case(v)) => {
                out.users.insert(v.to_lowercase(), ix.str(id).to_string());
            }
            LabelKey::Task(p, t) if f.tasks.iter().any(|n| n.eq_ignore_ascii_case(v)) => {
                out.tasks
                    .entry(v.to_lowercase())
                    .or_default()
                    .push((ix.str(p).to_string(), t));
            }
            _ => {}
        }
    }
    for v in out.tasks.values_mut() {
        v.sort();
    }
    out
}

/// Recomputes the view after a spec change or when the index completes. Takes the lock guard and releases it.
fn apply_view(inner: &Arc<Inner>, mut s: MutexGuard<'_, State>) {
    s.view_seq += 1;
    let generation = s.generation;
    if s.log.is_none() {
        s.view_pending = true;
        return;
    }
    if let Some(v) = s.quick_view() {
        s.view = v;
        s.view_pending = false;
        let len = s.rows();
        drop(s);
        (inner.notify)(Notice::ViewReady {
            generation,
            len,
            pending: false,
        });
        return;
    }
    if !s.index_complete() {
        // Wait for the index. A filter shows nothing until then (rather than unfiltered rows); a sort keeps the
        // current order.
        s.view_pending = true;
        if !s.spec.filter.is_none() {
            s.view = View::Rows(Arc::new(Vec::new()));
        }
        let len = s.rows();
        drop(s);
        (inner.notify)(Notice::ViewReady {
            generation,
            len,
            pending: true,
        });
        return;
    }
    s.view_pending = true;
    let seq = s.view_seq;
    let spec = s.spec.clone();
    let ix = s.index.clone().expect("complete index");
    let log = s.log.clone().expect("open log");
    drop(s);
    let inner = inner.clone();
    spawn("evcore-view", move || {
        let result = compute_view(&inner, &log, &ix, &spec, seq);
        let mut s = inner.lock();
        if s.view_seq != seq || s.generation != generation {
            return;
        }
        match result {
            Ok(Some(rows)) => {
                let len = rows.len() as u64;
                s.view = View::Rows(Arc::new(rows));
                s.view_pending = false;
                drop(s);
                (inner.notify)(Notice::ViewReady {
                    generation,
                    len,
                    pending: false,
                });
            }
            Ok(None) => {}
            Err(error) => {
                s.view_pending = false;
                drop(s);
                (inner.notify)(Notice::ViewFailed { generation, error });
            }
        }
    });
}

/// Builds the filtered, sorted list of positions. `Ok(None)` if cancelled.
fn compute_view(
    inner: &Inner,
    log: &Arc<dyn OpenLog>,
    ix: &RwLock<Index>,
    spec: &ViewSpec,
    seq: u64,
) -> Result<Option<Vec<u32>>, Error> {
    let cancelled = || inner.lock().view_seq != seq;
    // XML queries run in the Event Log service; map the matching events back to positions.
    let matched: Option<Vec<bool>> = match &spec.filter {
        ViewFilter::Query(q) => {
            let records = log.matching_records(q)?;
            Some(read(ix).mark(&records))
        }
        _ => None,
    };
    let compiled = match &spec.filter {
        ViewFilter::Fields(f) => {
            let mut wanted = Vec::new();
            if f.needs_task_names() {
                wanted.push(Column::TaskCategory);
            }
            if f.needs_user_names() {
                wanted.push(Column::User);
            }
            if !resolve_labels(inner, log, ix, &wanted, &cancelled) {
                return Ok(None);
            }
            let labels = filter_labels(&inner.lock().labels);
            let ix = read(ix);
            Some(
                f.compile(&ix, &labels, now_filetime())
                    .map_err(Error::new)?,
            )
        }
        _ => None,
    };
    if spec.sort.column.needs_format()
        && !resolve_labels(inner, log, ix, &[spec.sort.column], &cancelled)
    {
        return Ok(None);
    }
    let labels = inner.lock().labels.clone();
    let ix = read(ix);
    let mut rows: Vec<u32> = (0..ix.len() as u32)
        .filter(|&i| {
            let e = &ix.entries[i as usize];
            compiled.as_ref().is_none_or(|c| c.matches(e))
                && matched.as_ref().is_none_or(|m| m[i as usize])
        })
        .collect();
    if cancelled() {
        return Ok(None);
    }
    sort_rows(&ix, &mut rows, spec.sort, &labels);
    Ok(Some(rows))
}

fn filter_labels(labels: &HashMap<LabelKey, String>) -> Labels {
    let mut out = Labels::default();
    for (k, v) in labels {
        match *k {
            LabelKey::Task(p, t) => {
                out.tasks.insert((p, t), v.clone());
            }
            LabelKey::User(u) => {
                out.users.insert(u, v.clone());
            }
            _ => {}
        }
    }
    out
}

fn label_key(column: Column, e: &Entry) -> Option<LabelKey> {
    match column {
        Column::TaskCategory => Some(LabelKey::Task(e.provider, e.task)),
        Column::Opcode => Some(LabelKey::Opcode(e.provider, e.opcode)),
        Column::Keywords => Some(LabelKey::Keywords(e.provider, e.keywords)),
        Column::User => (e.user != 0).then_some(LabelKey::User(e.user)),
        _ => None,
    }
}

/// Looks up the names (task category, user, ...) for every distinct value in the index, by formatting one event
/// per value. Returns false if cancelled.
fn resolve_labels(
    inner: &Inner,
    log: &Arc<dyn OpenLog>,
    ix: &RwLock<Index>,
    columns: &[Column],
    cancelled: &dyn Fn() -> bool,
) -> bool {
    if columns.is_empty() {
        return true;
    }
    let known: HashSet<LabelKey> = inner.lock().labels.keys().copied().collect();
    let todo: Vec<(LabelKey, usize)> = {
        let ix = read(ix);
        let mut seen: HashMap<LabelKey, usize> = HashMap::new();
        for (i, e) in ix.entries.iter().enumerate() {
            for &c in columns {
                if let Some(k) = label_key(c, e)
                    && !known.contains(&k)
                    && seen.len() < MAX_LABELS
                {
                    seen.entry(k).or_insert(i);
                }
            }
        }
        seen.into_iter().collect()
    };
    for (key, i) in todo {
        if cancelled() {
            return false;
        }
        let row = read(ix).row(i);
        let Some(row) = row else { continue };
        let f = log.format(&row).unwrap_or_default();
        let e = read(ix).entries[i];
        let mut s = inner.lock();
        s.labels
            .insert(LabelKey::Task(e.provider, e.task), f.task_category.clone());
        s.labels
            .insert(LabelKey::Opcode(e.provider, e.opcode), f.opcode.clone());
        s.labels.insert(
            LabelKey::Keywords(e.provider, e.keywords),
            f.keywords.clone(),
        );
        if e.user != 0 {
            s.labels.insert(LabelKey::User(e.user), f.user.clone());
        }
        s.labels.entry(key).or_default();
    }
    true
}

/// Sorts positions by a column. Ties keep their order (newest first).
fn sort_rows(ix: &Index, rows: &mut Vec<u32>, sort: Sort, labels: &HashMap<LabelKey, String>) {
    // Rank of each string (index string ids, or label texts), case-insensitive.
    let string_rank = |ids: &mut dyn Iterator<Item = u32>| -> HashMap<u32, u64> {
        let mut v: Vec<u32> = ids.collect::<HashSet<_>>().into_iter().collect();
        v.sort_by_cached_key(|&i| ix.str(i).to_lowercase());
        v.into_iter()
            .enumerate()
            .map(|(r, i)| (i, r as u64))
            .collect()
    };
    let label_rank: HashMap<LabelKey, u64> = if sort.column.needs_format() {
        let mut keys: Vec<(String, LabelKey)> = rows
            .iter()
            .filter_map(|&r| label_key(sort.column, &ix.entries[r as usize]))
            .collect::<HashSet<_>>()
            .into_iter()
            .map(|k| {
                (
                    labels.get(&k).cloned().unwrap_or_default().to_lowercase(),
                    k,
                )
            })
            .collect();
        keys.sort();
        // Equal texts share a rank.
        let mut out = HashMap::new();
        let mut rank = 0u64;
        let mut last: Option<String> = None;
        for (text, k) in keys {
            if last.as_ref() != Some(&text) {
                rank += 1;
                last = Some(text);
            }
            out.insert(k, rank);
        }
        out
    } else {
        HashMap::new()
    };
    let str_rank = match sort.column {
        Column::Source => string_rank(&mut rows.iter().map(|&r| ix.entries[r as usize].provider)),
        Column::Computer => string_rank(&mut rows.iter().map(|&r| ix.entries[r as usize].computer)),
        Column::Log => {
            string_rank(&mut rows.iter().map(|&r| ix.entries[r as usize].channel as u32))
        }
        _ => HashMap::new(),
    };
    let key = |r: u32| -> u64 {
        let e = &ix.entries[r as usize];
        match sort.column {
            Column::Level => e.level().severity() as u64,
            Column::DateTime => e.time,
            Column::Source => str_rank.get(&e.provider).copied().unwrap_or(0),
            Column::Computer => str_rank.get(&e.computer).copied().unwrap_or(0),
            Column::Log => str_rank.get(&(e.channel as u32)).copied().unwrap_or(0),
            Column::EventId => e.event_id as u64,
            Column::ProcessId => e.process_id as u64,
            Column::ThreadId => e.thread_id as u64,
            Column::RecordId => e.record_id,
            Column::TaskCategory | Column::Opcode | Column::Keywords | Column::User => {
                label_key(sort.column, e)
                    .and_then(|k| label_rank.get(&k).copied())
                    .unwrap_or(0)
            }
        }
    };
    let mut keyed: Vec<(u64, u32)> = rows.iter().map(|&r| (key(r), r)).collect();
    if sort.ascending {
        keyed.sort_by_key(|&(k, _)| k);
    } else {
        keyed.sort_by_key(|&(k, _)| std::cmp::Reverse(k));
    }
    rows.clear();
    rows.extend(keyed.into_iter().map(|(_, r)| r));
}

/// Reads every event into the index, a batch at a time, behind the pager.
fn index_job(inner: Arc<Inner>, generation: u64, log: Arc<dyn OpenLog>, ix: Arc<RwLock<Index>>) {
    let stale = || {
        let s = inner.lock();
        s.generation != generation || s.shutdown
    };
    let (total, seekable, anchor) = {
        let s = inner.lock();
        (s.complete.then_some(s.count), s.seekable(), s.anchor)
    };
    let mut pos = 0u64;
    let mut skip = 0usize;
    let mut first_batch = true;
    let mut last_report = Instant::now();
    loop {
        if stale() {
            return;
        }
        let mut rows = match log.read_page(pos, INDEX_BATCH) {
            Ok(r) => r,
            Err(error) => {
                (inner.notify)(Notice::IndexFailed { generation, error });
                return;
            }
        };
        let got = rows.len();
        pos += got as u64;
        if first_batch && seekable {
            // The indexer has its own query, opened a moment after the pager's. If events arrived in between, its
            // positions are shifted by that many; drop them so index entries line up with list positions.
            if let Some(a) = anchor
                && let Some(i) = rows.iter().position(|r| r.record_id == a)
            {
                skip = i;
            }
            rows.drain(..skip);
        }
        if skip > 0 && log.locator_is_position() {
            for r in rows.iter_mut() {
                r.locator -= skip as u64;
            }
        }
        first_batch = false;
        let more = write(&ix).push(&rows);
        let done = got < INDEX_BATCH as usize || !more;
        if done {
            break;
        }
        if last_report.elapsed() >= PROGRESS_EVERY {
            last_report = Instant::now();
            let len = read(&ix).len() as u64;
            if !seekable {
                let mut s = inner.lock();
                if s.generation != generation {
                    return;
                }
                s.count = len;
                drop(s);
                (inner.notify)(Notice::CountChanged {
                    generation,
                    count: len,
                    complete: false,
                });
            }
            (inner.notify)(Notice::IndexProgress {
                generation,
                done: len,
                total,
            });
        }
    }
    finish_index(&inner, generation, &ix, seekable);
}

/// Marks the index complete and tells the UI; applies a filter or sort that was waiting for it.
fn finish_index(inner: &Arc<Inner>, generation: u64, ix: &RwLock<Index>, seekable: bool) {
    let (len, capped) = {
        let mut w = write(ix);
        w.complete = true;
        (w.len() as u64, w.capped)
    };
    let mut s = inner.lock();
    if s.generation != generation {
        return;
    }
    if !seekable {
        s.count = len;
        s.complete = true;
    }
    let need_view = s.view_pending || !seekable;
    drop(s);
    if !seekable {
        (inner.notify)(Notice::CountChanged {
            generation,
            count: len,
            complete: true,
        });
    }
    (inner.notify)(Notice::IndexReady {
        generation,
        len,
        capped,
    });
    if need_view {
        apply_view(inner, inner.lock());
    }
}

/// Builds the index of a large seekable log with several readers at once, each reading one range of positions,
/// then joins their parts in order. Returns false if the log changed under it (the caller falls back to one reader).
fn index_parallel(
    inner: &Arc<Inner>,
    generation: u64,
    backend: &Arc<dyn Backend>,
    id: &LogId,
    ix: &RwLock<Index>,
    total: u64,
    anchor: Option<u64>,
) -> Result<bool, Error> {
    let total = total.min(crate::index::MAX_ENTRIES as u64);
    let chunks = INDEX_THREADS as u64;
    let span = total.div_ceil(chunks);
    let done = AtomicU64::new(0);
    let stale = || {
        let s = inner.lock();
        s.generation != generation || s.shutdown
    };
    let parts: Vec<Result<Option<Index>, Error>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..chunks)
            .map(|k| {
                let done = &done;
                let stale = &stale;
                scope.spawn(move || -> Result<Option<Index>, Error> {
                    let reader = backend.open(id)?;
                    // Line this reader's positions up with the pager's (events may have arrived in between).
                    let skip = match anchor {
                        Some(a) => {
                            let head = reader.read_page(0, INDEX_BATCH)?;
                            match head.iter().position(|r| r.record_id == a) {
                                Some(i) => i as u64,
                                None => return Ok(None),
                            }
                        }
                        None => 0,
                    };
                    let (start, end) = (k * span, ((k + 1) * span).min(total));
                    let mut part = Index::default();
                    let mut pos = start;
                    while pos < end {
                        if stale() {
                            return Ok(None);
                        }
                        let want = (end - pos).min(INDEX_BATCH as u64) as u32;
                        let mut rows = reader.read_page(pos + skip, want)?;
                        if rows.is_empty() {
                            break;
                        }
                        if skip > 0 && reader.locator_is_position() {
                            for r in rows.iter_mut() {
                                r.locator -= skip;
                            }
                        }
                        pos += rows.len() as u64;
                        part.push(&rows);
                        done.fetch_add(rows.len() as u64, Ordering::Relaxed);
                    }
                    Ok(Some(part))
                })
            })
            .collect();
        // Report progress while the readers work.
        let mut last = Instant::now();
        while !handles.iter().all(|h| h.is_finished()) {
            std::thread::sleep(Duration::from_millis(20));
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                (inner.notify)(Notice::IndexProgress {
                    generation,
                    done: done.load(Ordering::Relaxed),
                    total: Some(total),
                });
            }
        }
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(Error::new("Internal error while indexing.")))
            })
            .collect()
    });
    let mut merged = Index::default();
    for part in parts {
        match part? {
            Some(p) => merged.append(p),
            None => return Ok(false),
        }
    }
    merged.capped |= total < inner.lock().count;
    *write(ix) = merged;
    Ok(true)
}

/// Starts the indexer for the open log (once).
fn start_index(inner: &Arc<Inner>, s: &mut State) {
    if s.index_started {
        return;
    }
    let (Some(log), Some(id), Some(backend)) = (s.log.clone(), s.log_id.clone(), s.backend.clone())
    else {
        return;
    };
    s.index_started = true;
    let ix = Arc::new(RwLock::new(Index::default()));
    s.index = Some(ix.clone());
    let generation = s.generation;
    let seekable = log.seekable();
    let inner = inner.clone();
    let (count, anchor) = (s.count, s.anchor);
    spawn("evcore-index", move || {
        if seekable {
            // Let the first screen finish drawing before competing with it for the Event Log service.
            std::thread::sleep(INDEX_DELAY);
            if inner.lock().generation != generation {
                return;
            }
        }
        if seekable && count >= PARALLEL_INDEX_MIN {
            match index_parallel(&inner, generation, &backend, &id, &ix, count, anchor) {
                Ok(true) => return finish_index(&inner, generation, &ix, true),
                Ok(false) => {} // stale, or the log changed: one reader below handles both
                Err(error) => {
                    (inner.notify)(Notice::IndexFailed { generation, error });
                    return;
                }
            }
            if inner.lock().generation != generation {
                return;
            }
            *write(&ix) = Index::default();
        }
        // A seekable log gets its own reader so the index doesn't move the pager's cursor. A streamed log is read
        // only by the indexer.
        let reader = if seekable {
            match backend.open(&id) {
                Ok(l) => Arc::from(l),
                Err(error) => {
                    (inner.notify)(Notice::IndexFailed { generation, error });
                    return;
                }
            }
        } else {
            log
        };
        index_job(inner, generation, reader, ix)
    });
}

/// Rows for a find or an export: the list's positions, read from the index or (before it is complete) the log.
struct RowSource<'a> {
    log: &'a Arc<dyn OpenLog>,
    ix: Option<Arc<RwLock<Index>>>,
    page: Option<(u64, Vec<RowData>)>,
}

impl RowSource<'_> {
    fn row(&mut self, pos: u64) -> Result<Option<RowData>, Error> {
        if let Some(ix) = &self.ix {
            let ix = read(ix);
            if (pos as usize) < ix.len() {
                return Ok(ix.row(pos as usize));
            }
        }
        let first = pos / PAGE_LEN as u64 * PAGE_LEN as u64;
        if self.page.as_ref().is_none_or(|(f, _)| *f != first) {
            let rows = self.log.read_page(first, PAGE_LEN)?;
            self.page = Some((first, rows));
        }
        Ok(self
            .page
            .as_ref()
            .and_then(|(_, rows)| rows.get((pos - first) as usize).cloned()))
    }
}

fn find_job(inner: &Inner, seq: u64, needle: &str, from: Option<u64>, down: bool) {
    let cancelled = || inner.find_seq.load(Ordering::SeqCst) != seq;
    let (generation, log, ix, rows) = {
        let s = inner.lock();
        let Some(log) = s.log.clone() else { return };
        (s.generation, log, s.index.clone(), s.rows())
    };
    if rows == 0 || needle.is_empty() {
        (inner.notify)(Notice::Found {
            generation,
            row: None,
            wrapped: false,
            field: "",
        });
        return;
    }
    let time = inner.time();
    let mut src = RowSource {
        log: &log,
        ix,
        page: None,
    };
    let mut last_report = Instant::now();
    let start = match (from, down) {
        (Some(r), true) => r + 1,
        (Some(r), false) => r + rows - 1,
        (None, true) => 0,
        (None, false) => rows - 1,
    };
    for step in 0..rows {
        if cancelled() {
            return;
        }
        let row = if down {
            (start + step) % rows
        } else {
            (start + rows * 2 - step) % rows
        };
        let Some(pos) = inner.lock().position(row) else {
            continue;
        };
        let Ok(Some(data)) = src.row(pos) else {
            continue;
        };
        let cached = inner.lock().formatted.get(&pos).cloned();
        let formatted = match cached {
            Some(f) => f,
            None => Arc::new(log.format(&data).unwrap_or_default()),
        };
        let hay = [
            ("Description", formatted.message.clone()),
            ("Source", data.provider.clone()),
            ("Event ID", data.event_id.to_string()),
            ("Level", data.level.label()),
            ("Date and Time", time(data.time_created)),
            ("Task Category", formatted.task_category.clone()),
            ("User", formatted.user.clone()),
            ("Computer", data.computer.clone()),
        ];
        if let Some((field, _)) = hay.iter().find(|(_, h)| h.to_lowercase().contains(needle)) {
            let field = *field;
            let wrapped = match from {
                Some(f) => (down && row <= f) || (!down && row >= f),
                None => false,
            };
            if !cancelled() {
                (inner.notify)(Notice::Found {
                    generation,
                    row: Some(row),
                    wrapped,
                    field,
                });
            }
            return;
        }
        if last_report.elapsed() >= PROGRESS_EVERY {
            last_report = Instant::now();
            (inner.notify)(Notice::FindProgress {
                generation,
                searched: step + 1,
            });
        }
    }
    if !cancelled() {
        (inner.notify)(Notice::Found {
            generation,
            row: None,
            wrapped: false,
            field: "",
        });
    }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn io_err(e: std::io::Error, target: &str) -> Error {
    Error::new(format!("Saving to {target}: {e}"))
}

fn export_job(
    inner: &Inner,
    seq: u64,
    target: &str,
    format: ExportFormat,
    filtered: bool,
) -> Result<(), Error> {
    let cancelled = || inner.export_seq.load(Ordering::SeqCst) != seq;
    let (log, ix, positions, query, log_name) = {
        let s = inner.lock();
        let log = s.log.clone().ok_or_else(|| Error::new("No log is open."))?;
        let rows = if filtered { s.rows() } else { s.count };
        let positions: Vec<u64> = (0..rows)
            .filter_map(|r| if filtered { s.position(r) } else { Some(r) })
            .collect();
        let view = matches!(s.log_id, Some(LogId::Query { .. }));
        if view && filtered && !s.spec.filter.is_none() && format == ExportFormat::Evtx {
            return Err(Error::new(
                "A filtered custom view can't be saved as an event file. Save it as XML, text or CSV, or add the \
                 filter to the view with Edit Custom View.",
            ));
        }
        let query = if filtered && !s.spec.filter.is_none() {
            query_for(&s, true)
        } else if matches!(s.log_id, Some(LogId::Query { .. })) {
            query_for(&s, false)
        } else {
            None
        };
        let name = s.log_id.as_ref().map(|l| l.to_string()).unwrap_or_default();
        (log, s.index.clone(), positions, query, name)
    };
    if format == ExportFormat::Evtx {
        return log.export_evtx(query.as_deref(), target);
    }
    let file = std::fs::File::create(target).map_err(|e| io_err(e, target))?;
    let mut out = std::io::BufWriter::new(file);
    let time = inner.time();
    let mut src = RowSource {
        log: &log,
        ix,
        page: None,
    };
    let total = positions.len() as u64;
    let mut last_report = Instant::now();
    let w = |out: &mut std::io::BufWriter<std::fs::File>, s: &str| {
        out.write_all(s.as_bytes()).map_err(|e| io_err(e, target))
    };
    match format {
        ExportFormat::Xml => w(
            &mut out,
            "<?xml version=\"1.0\" encoding=\"utf-8\" standalone=\"yes\"?>\r\n<Events>\r\n",
        )?,
        ExportFormat::Csv => w(
            &mut out,
            "\u{feff}Level,Date and Time,Source,Event ID,Task Category,Description\r\n",
        )?,
        ExportFormat::Txt => w(
            &mut out,
            "\u{feff}Level\tDate and Time\tSource\tEvent ID\tTask Category\tDescription\r\n",
        )?,
        ExportFormat::Evtx => {}
    }
    for (done, pos) in positions.into_iter().enumerate() {
        if cancelled() {
            drop(out);
            let _ = std::fs::remove_file(target);
            return Err(Error::new("Saving was cancelled."));
        }
        let Some(row) = src.row(pos)? else { continue };
        match format {
            ExportFormat::Xml => {
                let xml = log.details_xml(&row)?;
                w(&mut out, xml.trim())?;
                w(&mut out, "\r\n")?;
            }
            ExportFormat::Csv | ExportFormat::Txt => {
                let f = log.format(&row).unwrap_or_default();
                let fields = [
                    row.level.label(),
                    time(row.time_created),
                    row.provider.clone(),
                    row.event_id.to_string(),
                    f.task_category.clone(),
                    f.message.clone(),
                ];
                let line = if format == ExportFormat::Csv {
                    fields
                        .iter()
                        .map(|s| csv_field(s))
                        .collect::<Vec<_>>()
                        .join(",")
                } else {
                    fields
                        .iter()
                        .map(|s| {
                            s.replace(['\t'], " ")
                                .replace("\r\n", " ")
                                .replace('\n', " ")
                        })
                        .collect::<Vec<_>>()
                        .join("\t")
                };
                w(&mut out, &line)?;
                w(&mut out, "\r\n")?;
            }
            ExportFormat::Evtx => {}
        }
        if last_report.elapsed() >= PROGRESS_EVERY {
            last_report = Instant::now();
            (inner.notify)(Notice::ExportProgress {
                done: done as u64 + 1,
                total,
            });
        }
    }
    let _ = log_name;
    if format == ExportFormat::Xml {
        w(&mut out, "</Events>\r\n")?;
    }
    out.flush().map_err(|e| io_err(e, target))
}

impl Drop for Engine {
    /// Tells workers to stop and returns without waiting for them.
    ///
    /// Joining could block the caller while a worker is inside a slow Event Log call, and during process exit
    /// worker threads are already gone, where `join` would panic.
    fn drop(&mut self) {
        self.inner.lock().shutdown = true;
        self.inner.find_seq.fetch_add(1, Ordering::SeqCst);
        self.inner.export_seq.fetch_add(1, Ordering::SeqCst);
        self.inner.wake.notify_all();
        self.workers.clear(); // detaches the threads
    }
}

fn worker(inner: Arc<Inner>) {
    loop {
        let (job, log) = {
            let mut s = inner.lock();
            loop {
                if s.shutdown {
                    return;
                }
                if let Some(job) = s.queue.pop() {
                    if job.generation != s.generation {
                        continue; // stale: the user moved on
                    }
                    let log = s.log.clone();
                    break (job, log);
                }
                s = inner.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        // A bug in a backend must not kill the worker or leave the row "loading" forever.
        let generation = job.generation;
        let kind = job.kind.clone();
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&inner, job, log)));
        if outcome.is_err() {
            recover_from_panic(&inner, generation, kind);
        }
    }
}

fn recover_from_panic(inner: &Inner, generation: u64, kind: JobKind) {
    let error = Error::new("Internal error while reading this event.");
    let mut s = inner.lock();
    if s.generation != generation {
        return;
    }
    match kind {
        JobKind::CheckCount => {}
        JobKind::Open(_) => {
            drop(s);
            (inner.notify)(Notice::OpenFailed { generation, error });
        }
        JobKind::Page(page) => {
            s.pages_inflight.remove(&page);
            drop(s);
            (inner.notify)(Notice::PageFailed {
                generation,
                first: page * PAGE_LEN as u64,
                error,
            });
        }
        JobKind::Format(index) => {
            s.format_inflight.remove(&index);
            s.formatted.insert(
                index,
                Arc::new(Formatted {
                    message: error.message,
                    ..Default::default()
                }),
            );
            s.formatted_lru.push_back(index);
            drop(s);
            (inner.notify)(Notice::Formatted { generation, index });
        }
        JobKind::Details(index) => {
            drop(s);
            (inner.notify)(Notice::Details {
                generation,
                index,
                xml: Err(error),
            });
        }
        JobKind::Copy(..) => {
            drop(s);
            (inner.notify)(Notice::Copied {
                generation,
                text: Err(error),
            });
        }
    }
}

fn run(inner: &Arc<Inner>, job: Job, log: Option<Arc<dyn OpenLog>>) {
    let generation = job.generation;
    match job.kind {
        JobKind::Open(id) => {
            let backend = inner.backends().into_iter().find(|b| b.supports(&id));
            let Some(backend) = backend else {
                (inner.notify)(Notice::OpenFailed {
                    generation,
                    error: Error::new(format!("No backend can open {id}")),
                });
                return;
            };
            match backend.open(&id) {
                Ok(opened) => {
                    let opened: Arc<dyn OpenLog> = Arc::from(opened);
                    let count = opened.count();
                    let seekable = opened.seekable();
                    let mut s = inner.lock();
                    if s.generation != generation {
                        return;
                    }
                    s.log = Some(opened);
                    s.log_id = Some(id);
                    s.backend = Some(backend.clone());
                    s.count = count.unwrap_or(0);
                    s.complete = count.is_some();
                    if seekable {
                        // Read the first screen straight away; the indexer starts once it has arrived.
                        s.pages_inflight.insert(0);
                        s.push(Priority::Visible, JobKind::Page(0));
                    } else {
                        // Streamed: the indexer reads it in order and the list grows as it goes.
                        start_index(inner, &mut s);
                    }
                    drop(s);
                    inner.wake.notify_all();
                    (inner.notify)(Notice::Opened {
                        generation,
                        count,
                        backend: backend.name(),
                    });
                    // A sort chosen for the previous log applies to this one too.
                    let s = inner.lock();
                    if s.generation == generation && s.spec != ViewSpec::default() {
                        apply_view(inner, s);
                    }
                }
                Err(error) => (inner.notify)(Notice::OpenFailed { generation, error }),
            }
        }
        JobKind::CheckCount => {
            let Some(log) = log else { return };
            let Some(now) = log.refresh_count() else {
                return;
            };
            let known = inner.lock().count;
            if now > known {
                (inner.notify)(Notice::NewEvents {
                    generation,
                    count: now,
                });
            }
        }
        JobKind::Page(page) => {
            let Some(log) = log else { return };
            let first = page * PAGE_LEN as u64;
            let result = log.read_page(first, PAGE_LEN);
            let mut s = inner.lock();
            if s.generation != generation {
                return;
            }
            s.pages_inflight.remove(&page);
            match result {
                Ok(rows) => {
                    let len = rows.len() as u32;
                    if page == 0 {
                        s.anchor = rows.first().map(|r| r.record_id);
                        start_index(inner, &mut s);
                    }
                    s.pages.insert(page, Arc::new(rows));
                    s.touch_page(page);
                    while s.page_lru.len() > MAX_PAGES {
                        if let Some(old) = s.page_lru.pop_front() {
                            s.pages.remove(&old);
                        }
                    }
                    drop(s);
                    inner.wake.notify_all();
                    (inner.notify)(Notice::PageReady {
                        generation,
                        first,
                        len,
                    });
                }
                Err(error) => {
                    if page == 0 {
                        start_index(inner, &mut s);
                    }
                    drop(s);
                    (inner.notify)(Notice::PageFailed {
                        generation,
                        first,
                        error,
                    });
                }
            }
        }
        JobKind::Format(index) => {
            let Some(log) = log else { return };
            let row = inner.lock().row(index);
            let formatted = match row {
                Some(row) => log.format(&row).unwrap_or_else(|e| Formatted {
                    message: e.message,
                    ..Default::default()
                }),
                None => {
                    inner.lock().format_inflight.remove(&index);
                    return;
                }
            };
            let mut s = inner.lock();
            if s.generation != generation {
                return;
            }
            s.format_inflight.remove(&index);
            s.formatted.insert(index, Arc::new(formatted));
            s.formatted_lru.push_back(index);
            while s.formatted_lru.len() > MAX_FORMATTED {
                if let Some(old) = s.formatted_lru.pop_front() {
                    s.formatted.remove(&old);
                }
            }
            drop(s);
            (inner.notify)(Notice::Formatted { generation, index });
        }
        JobKind::Details(index) => {
            let Some(log) = log else { return };
            let row = inner.lock().row(index);
            let xml = match row {
                Some(row) => log.details_xml(&row),
                None => Err(Error::new("The event is no longer loaded.")),
            };
            (inner.notify)(Notice::Details {
                generation,
                index,
                xml,
            });
        }
        JobKind::Copy(index, as_xml) => {
            let Some(log) = log else { return };
            let (row, cached, name) = {
                let s = inner.lock();
                (
                    s.row(index),
                    s.formatted.get(&index).cloned(),
                    s.log_id.as_ref().map(|l| l.to_string()).unwrap_or_default(),
                )
            };
            let text = match row {
                None => Err(Error::new("The event is no longer loaded.")),
                Some(row) => log.details_xml(&row).map(|xml| {
                    if as_xml {
                        eventxml::pretty(&xml)
                    } else {
                        let f = cached
                            .unwrap_or_else(|| Arc::new(log.format(&row).unwrap_or_default()));
                        eventxml::copy_text(&name, &row, &f, &xml, &*inner.time())
                    }
                }),
            };
            (inner.notify)(Notice::Copied { generation, text });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::fake_row;

    fn index(n: u64) -> Index {
        let mut ix = Index::default();
        let rows: Vec<_> = (0..n).map(fake_row).collect();
        ix.push(&rows);
        ix
    }

    #[test]
    fn sorts_by_number_and_text_keeping_ties_newest_first() {
        let ix = index(100);
        let mut rows: Vec<u32> = (0..100).collect();
        let sort = Sort {
            column: Column::Source,
            ascending: true,
        };
        sort_rows(&ix, &mut rows, sort, &HashMap::new());
        let providers: Vec<&str> = rows
            .iter()
            .map(|&r| ix.str(ix.entries[r as usize].provider))
            .collect();
        let mut sorted = providers.clone();
        sorted.sort();
        assert_eq!(providers, sorted);
        // Within a provider, positions stay ascending (newest first).
        assert!(rows[..15].windows(2).all(|w| w[0] < w[1]));
        let mut rows: Vec<u32> = (0..100).collect();
        sort_rows(
            &ix,
            &mut rows,
            Sort {
                column: Column::EventId,
                ascending: false,
            },
            &HashMap::new(),
        );
        assert_eq!(rows[0], 99);
    }

    #[test]
    fn export_formats_from_extension() {
        assert_eq!(ExportFormat::from_path("a.CSV"), ExportFormat::Csv);
        assert_eq!(ExportFormat::from_path("a.xml"), ExportFormat::Xml);
        assert_eq!(ExportFormat::from_path("a.txt"), ExportFormat::Txt);
        assert_eq!(ExportFormat::from_path("a.evtx"), ExportFormat::Evtx);
        assert_eq!(csv_field("a,\"b\""), "\"a,\"\"b\"\"\"");
    }
}
