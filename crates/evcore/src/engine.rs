//! The engine: owns the open log, the caches and the worker threads.
//!
//! The UI calls the non-blocking methods here (`with_row`, `formatted`, `hint`, ...). They only look at caches,
//! queue work on a miss and return at once. Workers do the backend calls and report back through the
//! `notify` callback, which the UI turns into a window message.

use crate::backend::{Backend, Error, OpenLog};
use crate::model::{Formatted, LogId, LogNode, RowData};
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Rows per page read from a backend.
pub const PAGE_LEN: u32 = 256;
/// Pages kept in memory (32 768 rows).
pub const MAX_PAGES: usize = 128;
/// Formatted rows kept in memory.
pub const MAX_FORMATTED: usize = 4096;
/// Worker threads.
pub const WORKERS: usize = 4;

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
}

type Notify = Box<dyn Fn(Notice) + Send + Sync>;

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

#[derive(Default)]
struct State {
    generation: u64,
    log: Option<Arc<dyn OpenLog>>,
    /// Known row count. For streamed logs this grows as pages arrive.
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
}

struct Inner {
    backends: Mutex<Vec<Arc<dyn Backend>>>,
    notify: Notify,
    state: Mutex<State>,
    wake: Condvar,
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
}

pub struct Engine {
    inner: Arc<Inner>,
    workers: Vec<JoinHandle<()>>,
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

    /// Lists logs on a background thread; the result arrives as `Notice::Tree`.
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

    /// Starts opening a log and returns its generation. Everything about the previous log is dropped.
    pub fn open(&self, log: LogId) -> u64 {
        let mut s = self.inner.lock();
        s.generation += 1;
        s.log = None;
        s.count = 0;
        s.complete = false;
        s.pages.clear();
        s.page_lru.clear();
        s.pages_inflight.clear();
        s.formatted.clear();
        s.formatted_lru.clear();
        s.format_inflight.clear();
        s.queue.clear();
        s.push(Priority::Open, JobKind::Open(log));
        let generation = s.generation;
        drop(s);
        self.inner.wake.notify_all();
        generation
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().generation
    }

    /// Known row count and whether it is final.
    pub fn count(&self) -> (u64, bool) {
        let s = self.inner.lock();
        (s.count, s.complete)
    }

    /// Calls `f` with the row if it is cached. On a miss, queues its page at visible priority and returns `None`.
    pub fn with_row<R>(&self, index: u64, f: impl FnOnce(&RowData) -> R) -> Option<R> {
        let page = index / PAGE_LEN as u64;
        let mut s = self.inner.lock();
        if let Some(rows) = s.pages.get(&page).cloned() {
            s.touch_page(page);
            drop(s);
            return rows.get((index % PAGE_LEN as u64) as usize).map(f);
        }
        if s.log.is_some() && s.pages_inflight.insert(page) {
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
        let page = index / PAGE_LEN as u64;
        if s.pages.contains_key(&page) && s.format_inflight.insert(index) {
            s.push(Priority::Format, JobKind::Format(index));
            drop(s);
            self.inner.wake.notify_one();
        }
        None
    }

    /// Tells the engine which rows are about to be shown, so it can read them ahead (from `LVN_ODCACHEHINT`).
    pub fn hint(&self, from: u64, to: u64) {
        let mut s = self.inner.lock();
        if s.log.is_none() {
            return;
        }
        let first = from / PAGE_LEN as u64;
        let last = to / PAGE_LEN as u64 + 1; // one page of read-ahead
        let mut queued = false;
        for page in first..=last {
            if (page * PAGE_LEN as u64) >= s.count && s.complete {
                break;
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

    /// Loads the XML for one row; the result arrives as `Notice::Details`.
    pub fn request_details(&self, index: u64) {
        let mut s = self.inner.lock();
        s.push(Priority::Visible, JobKind::Details(index));
        drop(s);
        self.inner.wake.notify_one();
    }

    /// Checks in the background whether the open log has grown; reports `Notice::NewEvents` if so.
    pub fn check_for_new_events(&self) {
        let mut s = self.inner.lock();
        if s.log.is_none() || !s.complete {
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
}

impl Drop for Engine {
    /// Tells workers to stop and returns without waiting for them.
    ///
    /// Joining could block the caller while a worker is inside a slow Event Log call, and during process exit
    /// worker threads are already gone, where `join` would panic.
    fn drop(&mut self) {
        self.inner.lock().shutdown = true;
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
    }
}

fn run(inner: &Inner, job: Job, log: Option<Arc<dyn OpenLog>>) {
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
                    let mut s = inner.lock();
                    if s.generation != generation {
                        return;
                    }
                    s.log = Some(opened);
                    s.count = count.unwrap_or(0);
                    s.complete = count.is_some();
                    // Read the first screen straight away, and start streaming if there's no count.
                    s.pages_inflight.insert(0);
                    s.push(Priority::Visible, JobKind::Page(0));
                    drop(s);
                    inner.wake.notify_all();
                    (inner.notify)(Notice::Opened {
                        generation,
                        count,
                        backend: backend.name(),
                    });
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
                    let mut count_notice = None;
                    if !s.complete {
                        let end = first + len as u64;
                        let mut changed = false;
                        if end > s.count {
                            s.count = end;
                            changed = true;
                        }
                        if len < PAGE_LEN {
                            s.complete = true;
                            changed = true;
                        } else if !s.pages_inflight.contains(&(page + 1))
                            && !s.pages.contains_key(&(page + 1))
                        {
                            // Keep streaming in the background until the end.
                            s.pages_inflight.insert(page + 1);
                            s.push(Priority::Prefetch, JobKind::Page(page + 1));
                        }
                        if changed {
                            count_notice = Some((s.count, s.complete));
                        }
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
                    if let Some((count, complete)) = count_notice {
                        (inner.notify)(Notice::CountChanged {
                            generation,
                            count,
                            complete,
                        });
                    }
                    (inner.notify)(Notice::PageReady {
                        generation,
                        first,
                        len,
                    });
                }
                Err(error) => {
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
            let row = {
                let s = inner.lock();
                s.pages
                    .get(&(index / PAGE_LEN as u64))
                    .and_then(|p| p.get((index % PAGE_LEN as u64) as usize).cloned())
            };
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
            let row = {
                let s = inner.lock();
                s.pages
                    .get(&(index / PAGE_LEN as u64))
                    .and_then(|p| p.get((index % PAGE_LEN as u64) as usize).cloned())
            };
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
    }
}
