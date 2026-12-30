//! The default backend: the Windows Event Log API (`wevtapi.dll`), which covers every log.

use crate::backend::{Backend, Error, OpenLog, RecordKey, Result};
use crate::model::{Formatted, Level, LogId, LogNode, RowData, WINDOWS_LOGS, channel_path};
use crate::wide::{Wide, from_ptr, from_wide};
use std::collections::HashMap;
use std::sync::Mutex;
use windows::Win32::Foundation::{HLOCAL, LocalFree, WIN32_ERROR};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::PSID;
use windows::Win32::System::EventLog::*;
use windows::core::PCWSTR;

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_NO_MORE_ITEMS: u32 = 259;
const ERROR_EVT_UNRESOLVED_VALUE_INSERT: u32 = 15029;
const ERROR_EVT_UNRESOLVED_PARAMETER_INSERT: u32 = 15030;
const ERROR_EVT_MAX_INSERTS_REACHED: u32 = 15031;

/// Owns an `EVT_HANDLE` and closes it on drop.
struct Handle(EVT_HANDLE);

// SAFETY: an EVT_HANDLE is not tied to the thread that created it, and `Handle` owns its handle exclusively
// (closed once, in Drop), so moving it to another thread is sound.
unsafe impl Send for Handle {}
// Deliberately not Sync: Microsoft does not document Evt* handles as safe to use from two threads at once. A handle
// that several threads need is behind a Mutex or in a `HandlePool`.

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a valid handle that we own, and Drop runs once, so it is closed exactly once.
            unsafe {
                let _ = EvtClose(self.0);
            }
        }
    }
}

/// Interchangeable handles (same render context, same publisher) for several threads. Each use takes a handle out,
/// so no two threads ever use the same one, and nobody waits: when all are taken, another is opened. The pool
/// therefore grows to at most one handle per thread that uses it at the same time.
#[derive(Default)]
struct HandlePool(Mutex<Vec<Handle>>);

impl HandlePool {
    fn new(first: Handle) -> Self {
        HandlePool(Mutex::new(vec![first]))
    }

    fn with<R, E>(
        &self,
        open: impl FnOnce() -> std::result::Result<Handle, E>,
        f: impl FnOnce(&Handle) -> R,
    ) -> std::result::Result<R, E> {
        // A statement of its own, so the lock is released before `open` and `f` run.
        let idle = self.0.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let handle = match idle {
            Some(h) => h,
            None => open()?,
        };
        let result = f(&handle);
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handle);
        Ok(result)
    }
}

fn win32_code(e: &windows::core::Error) -> u32 {
    WIN32_ERROR::from_error(e)
        .map(|w| w.0)
        .unwrap_or(e.code().0 as u32)
}

fn err(e: windows::core::Error, context: &str) -> Error {
    Error::win32(win32_code(&e), context)
}

pub struct ModernBackend {
    publishers: PublisherCache,
    /// List Analytic and Debug logs too (View > Show Analytic and Debug Logs).
    all_logs: bool,
}

impl ModernBackend {
    pub fn new() -> Self {
        Self::with_all_logs(false)
    }

    pub fn with_all_logs(all_logs: bool) -> Self {
        ModernBackend {
            publishers: PublisherCache::default(),
            all_logs,
        }
    }
}

/// How a log can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Admin and Operational channels and `.evtx`/`.evt` files: newest first, with a count and random access.
    Seekable,
    /// Analytic and Debug channels and `.etl` files: forward only, no count.
    Forward,
    /// A custom view's `<QueryList>`, possibly over many logs: no count; events are re-found by record ID.
    Query,
}

/// What to pass to `EvtQuery`, kept so a query can be run again.
struct QuerySpec {
    path: Option<Wide>,
    query: Wide,
    flags: u32,
}

impl QuerySpec {
    fn run(&self) -> std::result::Result<Handle, windows::core::Error> {
        let path = self
            .path
            .as_ref()
            .map(Wide::pcwstr)
            .unwrap_or(PCWSTR::null());
        // SAFETY: `path` (null or from `self.path`) and `self.query` are NUL-terminated and outlive the call.
        unsafe { EvtQuery(None, path, self.query.pcwstr(), self.flags) }.map(Handle)
    }
}

fn is_streamed_channel(kind: u32) -> bool {
    kind == EvtChannelTypeAnalytic.0 as u32 || kind == EvtChannelTypeDebug.0 as u32
}

impl Default for ModernBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for ModernBackend {
    fn name(&self) -> &'static str {
        "Modern"
    }

    fn supports(&self, _log: &LogId) -> bool {
        true
    }

    fn open(&self, log: &LogId) -> Result<Box<dyn OpenLog>> {
        let (path, kind, query_flag, open_flag) = match log {
            LogId::Channel(n) => {
                let streamed = channel_config(n).is_some_and(|(_, k)| is_streamed_channel(k));
                let kind = if streamed {
                    Kind::Forward
                } else {
                    Kind::Seekable
                };
                (
                    Some(Wide::new(n)),
                    kind,
                    EvtQueryChannelPath.0,
                    EvtOpenChannelPath.0,
                )
            }
            LogId::File(p) => {
                let etl = p.to_ascii_lowercase().ends_with(".etl");
                let kind = if etl { Kind::Forward } else { Kind::Seekable };
                (
                    Some(Wide::new(p)),
                    kind,
                    EvtQueryFilePath.0,
                    EvtOpenFilePath.0,
                )
            }
            LogId::Query { .. } => (None, Kind::Query, EvtQueryChannelPath.0, 0),
        };
        let query = match log {
            LogId::Query { xml, .. } => Wide::new(xml),
            _ => Wide::new("*"),
        };
        let context = format!("Opening {log}");
        let direction = if kind == Kind::Forward {
            EvtQueryForwardDirection.0
        } else {
            EvtQueryReverseDirection.0
        };
        let spec = QuerySpec {
            path,
            query,
            flags: query_flag | direction | EvtQueryTolerateQueryErrors.0,
        };
        let open_err = |e: windows::core::Error| {
            let mut error = err(e, &context);
            if kind == Kind::Forward && matches!(log, LogId::Channel(_)) {
                error.message.push_str(
                    " Analytic and Debug logs can only be read while they are disabled: turn off \"Enable logging\" \
                     in Log Properties first.",
                );
            }
            error
        };
        let query = spec.run().map_err(open_err)?;
        let lookup = spec.run().map_err(open_err)?;
        let render = system_context()?;
        let count = match (&spec.path, kind) {
            (Some(p), Kind::Seekable) => log_count(p, open_flag),
            _ => None,
        };
        Ok(Box::new(ModernLog {
            spec,
            kind,
            open_flag,
            id: log.clone(),
            count,
            query: Mutex::new(Cursor {
                handle: query,
                next: 0,
            }),
            lookup: Mutex::new(Cursor {
                handle: lookup,
                next: 0,
            }),
            by_channel: Mutex::new(HashMap::new()),
            render: HandlePool::new(render),
            publishers: self.publishers.clone(),
        }))
    }

    fn enumerate(&self) -> Result<LogNode> {
        enumerate_channels(self.all_logs)
    }
}

/// Record count from `EvtGetLogInfo`. `None` for Analytic and Debug channels, which don't report one.
fn log_count(path: &Wide, open_flag: u32) -> Option<u64> {
    // SAFETY: `path` outlives EvtOpenLog and the log handle is owned by `log`. `value` is an aligned EVT_VARIANT
    // whose exact size is passed. Every EVT_VARIANT union field is plain data, so reading `UInt64Val` is defined
    // whatever the API wrote.
    unsafe {
        let log = Handle(EvtOpenLog(None, path.pcwstr(), open_flag).ok()?);
        let mut value = EVT_VARIANT::default();
        let mut used = 0u32;
        EvtGetLogInfo(
            log.0,
            EvtLogNumberOfLogRecords,
            std::mem::size_of::<EVT_VARIANT>() as u32,
            Some(&mut value),
            &mut used,
        )
        .ok()?;
        Some(value.Anonymous.UInt64Val)
    }
}

/// A query handle and the position its next `EvtNext` will return.
struct Cursor {
    handle: Handle,
    next: u64,
}

impl Cursor {
    /// Positions the cursor at `pos` (0 = newest). Seeks only if needed, so sequential reads also work on
    /// Analytic and Debug channels, which can't seek.
    fn seek(&mut self, pos: u64) -> std::result::Result<(), windows::core::Error> {
        if self.next != pos {
            // SAFETY: the handle is a live query handle owned by this cursor, which callers hold under a Mutex.
            unsafe {
                EvtSeek(
                    self.handle.0,
                    pos as i64,
                    None,
                    None,
                    EvtSeekRelativeToFirst.0 | EvtSeekStrict.0,
                )?;
            }
            self.next = pos;
        }
        Ok(())
    }

    /// Positions the cursor at `pos` by reading forward, for logs that can't seek. Starts the query again if `pos`
    /// is behind the cursor.
    fn forward_to(
        &mut self,
        pos: u64,
        spec: &QuerySpec,
    ) -> std::result::Result<(), windows::core::Error> {
        if pos < self.next {
            self.handle = spec.run()?;
            self.next = 0;
        }
        while self.next < pos {
            let skip = (pos - self.next).min(1024) as u32;
            if self.next(skip)?.is_empty() {
                break;
            }
        }
        Ok(())
    }

    /// Reads up to `len` event handles.
    fn next(&mut self, len: u32) -> std::result::Result<Vec<Handle>, windows::core::Error> {
        let events = next_events(&self.handle, len)?;
        self.next += events.len() as u64;
        Ok(events)
    }
}

/// Reads up to `len` event handles from a query.
fn next_events(query: &Handle, len: u32) -> std::result::Result<Vec<Handle>, windows::core::Error> {
    let mut raw = vec![0isize; len as usize];
    let mut returned = 0u32;
    // SAFETY: `raw` is a writable slice of `len` handle slots (the windows crate passes its length), and
    // `returned` is a valid out-pointer.
    let r = unsafe { EvtNext(query.0, &mut raw, u32::MAX, 0, &mut returned) };
    match r {
        Ok(()) => {}
        Err(e) if win32_code(&e) == ERROR_NO_MORE_ITEMS => returned = 0,
        Err(e) => return Err(e),
    }
    // Never trust the count beyond the slots we gave it.
    let returned = (returned as usize).min(raw.len());
    Ok(raw[..returned]
        .iter()
        .map(|&h| Handle(EVT_HANDLE(h)))
        .collect())
}

struct ModernLog {
    spec: QuerySpec,
    kind: Kind,
    open_flag: u32,
    id: LogId,
    count: Option<u64>,
    /// Used for paging.
    query: Mutex<Cursor>,
    /// Used to re-find single events for formatting and details, so it doesn't disturb paging.
    lookup: Mutex<Cursor>,
    /// For custom views: one query per channel, to re-find events by record ID.
    by_channel: Mutex<HashMap<String, Handle>>,
    /// Render contexts for the system properties.
    render: HandlePool,
    publishers: PublisherCache,
}

impl ModernLog {
    fn with_event<R>(&self, row: &RowData, f: impl FnOnce(&Handle) -> Result<R>) -> Result<R> {
        if self.kind == Kind::Query {
            let event = self.find_record(&row.channel, row.record_id)?;
            return f(&event);
        }
        let mut cursor = self.lookup.lock().unwrap_or_else(|e| e.into_inner());
        let positioned = if self.kind == Kind::Seekable {
            cursor.seek(row.locator)
        } else {
            cursor.forward_to(row.locator, &self.spec)
        };
        positioned.map_err(|e| err(e, "Finding the event"))?;
        let events = cursor.next(1).map_err(|e| err(e, "Reading the event"))?;
        let event = events
            .into_iter()
            .next()
            .ok_or_else(|| Error::new("The event is no longer in the log."))?;
        f(&event)
    }

    /// Finds an event in a channel by record ID: seeks to a bookmark, or failing that, queries for the ID.
    fn find_record(&self, channel: &str, record_id: u64) -> Result<Handle> {
        let not_found = || Error::new("The event is no longer in the log.");
        let bookmark = Wide::new(&format!(
            "<BookmarkList><Bookmark Channel='{}' RecordId='{record_id}' IsCurrent='true'/></BookmarkList>",
            crate::filter::xml_escape(channel).replace('\'', "&apos;")
        ));
        let mut queries = self.by_channel.lock().unwrap_or_else(|e| e.into_inner());
        if !queries.contains_key(channel) {
            let spec = QuerySpec {
                path: Some(Wide::new(channel)),
                query: Wide::new("*"),
                flags: EvtQueryChannelPath.0 | EvtQueryForwardDirection.0,
            };
            if let Ok(q) = spec.run() {
                queries.insert(channel.to_string(), q);
            }
        }
        if let Some(q) = queries.get(channel) {
            // SAFETY: `bookmark` is NUL-terminated and outlives the call; the bookmark handle is owned by `bm`, and
            // `q` is a live query handle used only under the `by_channel` lock.
            let found = unsafe {
                EvtCreateBookmark(bookmark.pcwstr())
                    .map(Handle)
                    .and_then(|bm| {
                        EvtSeek(
                            q.0,
                            0,
                            Some(bm.0),
                            None,
                            EvtSeekRelativeToBookmark.0 | EvtSeekStrict.0,
                        )
                    })
            };
            if found.is_ok()
                && let Ok(mut events) = next_events(q, 1)
                && let Some(e) = events.pop()
            {
                return Ok(e);
            }
        }
        drop(queries);
        let spec = QuerySpec {
            path: Some(Wide::new(channel)),
            query: Wide::new(&format!("*[System[EventRecordID={record_id}]]")),
            flags: EvtQueryChannelPath.0 | EvtQueryForwardDirection.0,
        };
        let mut cursor = Cursor {
            handle: spec.run().map_err(|e| err(e, "Finding the event"))?,
            next: 0,
        };
        cursor
            .next(1)
            .map_err(|e| err(e, "Reading the event"))?
            .pop()
            .ok_or_else(not_found)
    }
}

/// A render context for the system properties of an event.
fn system_context() -> Result<Handle> {
    // SAFETY: no value paths are passed, so there are no pointers to keep valid.
    unsafe { EvtCreateRenderContext(None, EvtRenderContextSystem.0) }
        .map(Handle)
        .map_err(|e| err(e, "Preparing to read events"))
}

/// Render context for just the record ID.
fn record_id_context() -> Result<Handle> {
    let path = Wide::new("Event/System/EventRecordID");
    let paths = [path.pcwstr()];
    // SAFETY: `paths` holds one NUL-terminated string that outlives the call; the context copies it.
    unsafe { EvtCreateRenderContext(Some(&paths), EvtRenderContextValues.0) }
        .map(Handle)
        .map_err(|e| err(e, "Preparing the query"))
}

impl OpenLog for ModernLog {
    fn count(&self) -> Option<u64> {
        self.count
    }

    fn read_page(&self, first: u64, len: u32) -> Result<Vec<RowData>> {
        let events = {
            let mut cursor = self.query.lock().unwrap_or_else(|e| e.into_inner());
            let positioned = if self.kind == Kind::Seekable {
                cursor.seek(first)
            } else {
                cursor.forward_to(first, &self.spec)
            };
            match positioned {
                Ok(()) => {}
                // Seeking past the end (the log shrank) returns an empty page.
                Err(_) if self.count.is_some_and(|c| first >= c) => return Ok(Vec::new()),
                Err(e) => return Err(err(e, &format!("Reading {}", self.id))),
            }
            cursor
                .next(len)
                .map_err(|e| err(e, &format!("Reading {}", self.id)))?
        };
        let mut buf = RenderBuffer::default();
        self.render.with(system_context, |ctx| {
            events
                .iter()
                .enumerate()
                .map(|(i, ev)| {
                    let mut row = buf.system_row(ctx, ev, first + i as u64)?;
                    if self.kind == Kind::Query {
                        row.locator = row.record_id;
                    }
                    Ok(row)
                })
                .collect()
        })?
    }

    fn locator_is_position(&self) -> bool {
        self.kind != Kind::Query
    }

    fn seekable(&self) -> bool {
        self.kind == Kind::Seekable && self.count.is_some()
    }

    fn matching_records(&self, query: &str) -> Result<Vec<RecordKey>> {
        let context = "Running the XML filter";
        let structured = query.trim_start().starts_with('<');
        let view_paths = match &self.id {
            LogId::Query { xml, .. } => crate::customview::query_paths(xml),
            _ => Vec::new(),
        };
        let text = if structured || view_paths.is_empty() {
            query.to_string()
        } else {
            // The same condition for every log of the view. Windows skips the parts of a list it can't run, bad
            // XPath included, so check it on a log everyone can read first to report a mistake.
            QuerySpec {
                path: Some(Wide::new("Application")),
                query: Wide::new(query),
                flags: EvtQueryChannelPath.0,
            }
            .run()
            .map_err(|e| err(e, context))?;
            crate::filter::query_list(&view_paths, query, None)
        };
        let spec = QuerySpec {
            path: if text.trim_start().starts_with('<') {
                None
            } else {
                self.spec.path.clone()
            },
            query: Wide::new(&text),
            flags: (self.spec.flags & !EvtQueryReverseDirection.0) | EvtQueryForwardDirection.0,
        };
        let mut cursor = Cursor {
            handle: spec.run().map_err(|e| err(e, context))?,
            next: 0,
        };
        let by_channel = self.kind == Kind::Query;
        let render = if by_channel {
            system_context()?
        } else {
            record_id_context()?
        };
        let mut buf = RenderBuffer::default();
        let mut out = Vec::new();
        let mut last: std::sync::Arc<str> = "".into();
        loop {
            let events = cursor.next(1024).map_err(|e| err(e, context))?;
            if events.is_empty() {
                break;
            }
            for ev in &events {
                if by_channel {
                    let row = buf.system_row(&render, ev, 0)?;
                    if *last != *row.channel {
                        last = row.channel.as_str().into();
                    }
                    out.push(RecordKey {
                        channel: Some(last.clone()),
                        record_id: row.record_id,
                    });
                } else if let Some(record_id) = buf.first_u64(&render, ev) {
                    out.push(RecordKey {
                        channel: None,
                        record_id,
                    });
                }
            }
        }
        Ok(out)
    }

    fn export_evtx(&self, query: Option<&str>, target: &str) -> Result<()> {
        let (path, flag, default_query) = match &self.id {
            LogId::Channel(c) => (Some(c.as_str()), EvtExportLogChannelPath.0, "*"),
            LogId::File(f) => (Some(f.as_str()), EvtExportLogFilePath.0, "*"),
            LogId::Query { xml, .. } => (None, EvtExportLogChannelPath.0, xml.as_str()),
        };
        let query = query.unwrap_or(default_query);
        let path = if query.trim_start().starts_with('<') {
            None
        } else {
            path
        };
        export_log(path, flag, query, target)
    }

    fn format(&self, row: &RowData) -> Result<Formatted> {
        self.with_event(row, |event| {
            let task_category = self.publishers.task_name(&row.provider, row.task, event);
            let message = match self.publishers.with_metadata(&row.provider, |m| {
                format_message(m, event, EvtFormatMessageEvent.0)
            }) {
                Ok(text) if !text.trim().is_empty() => text.trim_end().to_string(),
                _ => missing_description(row, event),
            };
            Ok(Formatted {
                task_category,
                message,
                user: row
                    .user_sid
                    .as_deref()
                    .map(crate::account::account_name)
                    .unwrap_or_default(),
                opcode: self
                    .publishers
                    .opcode_name(&row.provider, row.opcode, event),
                keywords: self
                    .publishers
                    .keyword_names(&row.provider, row.keywords, event),
            })
        })
    }

    fn details_xml(&self, row: &RowData) -> Result<String> {
        self.with_event(row, render_xml)
    }

    fn refresh_count(&self) -> Option<u64> {
        match (&self.spec.path, self.kind) {
            (Some(p), Kind::Seekable) => log_count(p, self.open_flag).or(self.count),
            _ => self.count,
        }
    }
}

/// The text the built-in viewer shows when a provider's messages can't be found.
fn missing_description(row: &RowData, event: &Handle) -> String {
    let data = render_xml(event)
        .map(|x| event_data_strings(&x))
        .unwrap_or_default();
    let mut text = format!(
        "The description for Event ID {} from source {} cannot be found. Either the component that raises this event \
         is not installed on your local computer or the installation is corrupted.",
        row.event_id, row.provider
    );
    if !data.is_empty() {
        text.push_str("\r\n\r\nThe following information was included with the event:\r\n\r\n");
        text.push_str(&data.join("\r\n"));
    }
    text
}

/// Pulls the `<Data>` values out of event XML, without a full XML parser.
fn event_data_strings(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Data") {
        rest = &rest[start..];
        let Some(gt) = rest.find('>') else { break };
        if rest[..gt].ends_with('/') {
            rest = &rest[gt + 1..];
            continue;
        }
        let body = &rest[gt + 1..];
        let Some(end) = body.find("</Data>") else {
            break;
        };
        out.push(unescape(&body[..end]));
        rest = &body[end..];
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn render_xml(event: &Handle) -> Result<String> {
    // SAFETY: `event` is a live event handle. The first call passes no buffer, to learn the size. The second
    // passes `buf` with its exact byte length, which covers `used` bytes plus a NUL slot.
    unsafe {
        let mut used = 0u32;
        let mut count = 0u32;
        let first = EvtRender(
            None,
            event.0,
            EvtRenderEventXml.0,
            0,
            None,
            &mut used,
            &mut count,
        );
        if let Err(e) = first
            && win32_code(&e) != ERROR_INSUFFICIENT_BUFFER
        {
            return Err(err(e, "Rendering the event"));
        }
        let mut buf = vec![0u16; (used as usize).div_ceil(2) + 1];
        EvtRender(
            None,
            event.0,
            EvtRenderEventXml.0,
            (buf.len() * 2) as u32,
            Some(buf.as_mut_ptr().cast()),
            &mut used,
            &mut count,
        )
        .map_err(|e| err(e, "Rendering the event"))?;
        Ok(from_wide(&buf))
    }
}

fn format_message(metadata: Option<&Handle>, event: &Handle, flags: u32) -> Result<String> {
    // SAFETY: `metadata` and `event` are live handles. The buffer is passed as a slice with its length, and has a
    // spare slot so the text stays NUL-terminated.
    unsafe {
        let meta = metadata.map(|m| m.0);
        let mut used = 0u32;
        let first = EvtFormatMessage(meta, Some(event.0), 0, None, flags, None, &mut used);
        match first {
            Ok(()) => return Ok(String::new()),
            Err(e) if win32_code(&e) == ERROR_INSUFFICIENT_BUFFER => {}
            Err(e) => return Err(err(e, "Formatting the message")),
        }
        let mut buf = vec![0u16; used as usize + 1];
        match EvtFormatMessage(
            meta,
            Some(event.0),
            0,
            None,
            flags,
            Some(&mut buf),
            &mut used,
        ) {
            Ok(()) => Ok(from_wide(&buf)),
            // These still return usable, partly formatted text, as in the built-in viewer.
            Err(e)
                if matches!(
                    win32_code(&e),
                    ERROR_EVT_UNRESOLVED_VALUE_INSERT
                        | ERROR_EVT_UNRESOLVED_PARAMETER_INSERT
                        | ERROR_EVT_MAX_INSERTS_REACHED
                ) =>
            {
                Ok(from_wide(&buf))
            }
            Err(e) => Err(err(e, "Formatting the message")),
        }
    }
}

/// Publisher metadata handles and task names, shared by all open logs.
#[derive(Clone, Default)]
struct PublisherCache {
    inner: std::sync::Arc<Mutex<PublisherState>>,
}

#[derive(Default)]
struct PublisherState {
    /// `None` = we tried and the provider has no metadata; don't try again.
    metadata: HashMap<String, Option<std::sync::Arc<HandlePool>>>,
    tasks: HashMap<(String, u16), String>,
    opcodes: HashMap<(String, u8), String>,
    keywords: HashMap<(String, u64), String>,
}

const MAX_PUBLISHERS: usize = 256;

impl PublisherCache {
    fn open_metadata(provider: &str) -> Option<Handle> {
        let name = Wide::new(provider);
        // SAFETY: `name` is NUL-terminated and outlives the call; the log file path is null.
        unsafe { EvtOpenPublisherMetadata(None, name.pcwstr(), PCWSTR::null(), 0, 0) }
            .ok()
            .map(Handle)
    }

    /// Runs `f` with a metadata handle for the provider that no other thread is using (or `None` if it has none).
    fn with_metadata<R>(&self, provider: &str, f: impl Fn(Option<&Handle>) -> R) -> R {
        let cached = self.lock().metadata.get(provider).cloned();
        let pool = cached.unwrap_or_else(|| {
            let opened =
                Self::open_metadata(provider).map(|h| std::sync::Arc::new(HandlePool::new(h)));
            let mut s = self.lock();
            if s.metadata.len() >= MAX_PUBLISHERS {
                s.metadata.clear();
            }
            s.metadata.insert(provider.to_string(), opened.clone());
            opened
        });
        pool.and_then(|p| {
            p.with(|| Self::open_metadata(provider).ok_or(()), |h| f(Some(h)))
                .ok()
        })
        .unwrap_or_else(|| f(None))
    }

    /// Task category name, cached per (provider, task).
    ///
    /// Each new pair is resolved with a freshly opened metadata handle: on Windows 11 24H2/25H2, reusing a handle
    /// makes `EvtFormatMessage` return the same task name for different tasks.
    fn task_name(&self, provider: &str, task: u16, event: &Handle) -> String {
        if task == 0 {
            return "None".into();
        }
        let key = (provider.to_string(), task);
        if let Some(name) = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tasks
            .get(&key)
        {
            return name.clone();
        }
        let fresh = Self::open_metadata(provider);
        let name = match format_message(fresh.as_ref(), event, EvtFormatMessageTask.0) {
            Ok(n) if !n.trim().is_empty() => n.trim().to_string(),
            _ => format!("({task})"),
        };
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tasks
            .insert(key, name.clone());
        name
    }
}

impl PublisherCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, PublisherState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opcode name (`Info`, `Start`), cached per (provider, opcode).
    fn opcode_name(&self, provider: &str, opcode: u8, event: &Handle) -> String {
        let key = (provider.to_string(), opcode);
        if let Some(n) = self.lock().opcodes.get(&key) {
            return n.clone();
        }
        let name = self
            .with_metadata(provider, |m| {
                format_message(m, event, EvtFormatMessageOpcode.0)
            })
            .map(|n| n.trim().to_string())
            .unwrap_or_default();
        let name = if name.is_empty() && opcode == 0 {
            "Info".to_string()
        } else {
            name
        };
        self.lock().opcodes.insert(key, name.clone());
        name
    }

    /// Keyword names joined with commas, cached per (provider, keywords).
    fn keyword_names(&self, provider: &str, keywords: u64, event: &Handle) -> String {
        let key = (provider.to_string(), keywords);
        if let Some(n) = self.lock().keywords.get(&key) {
            return n.clone();
        }
        let mut names: Vec<String> = self
            .with_metadata(provider, |m| {
                format_message_multi(m, event, EvtFormatMessageKeyword.0)
            })
            .unwrap_or_default();
        if names.is_empty() {
            // Providers without metadata: name the standard bits ourselves, as the built-in viewer does.
            names = crate::filter::STANDARD_KEYWORDS
                .iter()
                .filter(|(_, bit)| keywords & bit != 0)
                .map(|(n, _)| n.to_string())
                .collect();
        }
        let joined = names.join(",");
        self.lock().keywords.insert(key, joined.clone());
        joined
    }
}

/// Like `format_message`, for flags that return a list of NUL-separated strings (keywords).
fn format_message_multi(
    metadata: Option<&Handle>,
    event: &Handle,
    flags: u32,
) -> Result<Vec<String>> {
    // SAFETY: as in `format_message`: live handles, and a buffer passed as a slice with its length.
    unsafe {
        let meta = metadata.map(|m| m.0);
        let mut used = 0u32;
        match EvtFormatMessage(meta, Some(event.0), 0, None, flags, None, &mut used) {
            Ok(()) => return Ok(Vec::new()),
            Err(e) if win32_code(&e) == ERROR_INSUFFICIENT_BUFFER => {}
            Err(e) => return Err(err(e, "Formatting keywords")),
        }
        let mut buf = vec![0u16; used as usize + 1];
        EvtFormatMessage(
            meta,
            Some(event.0),
            0,
            None,
            flags,
            Some(&mut buf),
            &mut used,
        )
        .map_err(|e| err(e, "Formatting keywords"))?;
        let used = (used as usize).min(buf.len());
        Ok(buf[..used]
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }
}

/// Saves events to an `.evtx` file with `EvtExportLog`. `path` is `None` for a `<QueryList>` query.
pub fn export_log(path: Option<&str>, flag: u32, query: &str, target: &str) -> Result<()> {
    let path = path.map(Wide::new);
    let query = Wide::new(query);
    let target_w = Wide::new(target);
    // EvtExportLog refuses to overwrite on older Windows; the Save dialog already asked.
    let _ = std::fs::remove_file(target);
    // SAFETY: every string is NUL-terminated and outlives the call; a missing path is passed as null.
    unsafe {
        EvtExportLog(
            None,
            path.as_ref().map(Wide::pcwstr).unwrap_or(PCWSTR::null()),
            query.pcwstr(),
            target_w.pcwstr(),
            flag | EvtExportLogTolerateQueryErrors.0,
        )
    }
    .map_err(|e| err(e, &format!("Saving to {target}")))
}

/// Clears a channel, saving it to `backup` first if given. Needs administrator rights.
pub fn clear_log(channel: &str, backup: Option<&str>) -> Result<()> {
    let c = Wide::new(channel);
    let b = backup.map(Wide::new);
    if let Some(path) = backup {
        let _ = std::fs::remove_file(path);
    }
    // SAFETY: both strings are NUL-terminated and outlive the call; no backup is passed as null.
    unsafe {
        EvtClearLog(
            None,
            c.pcwstr(),
            b.as_ref().map(Wide::pcwstr).unwrap_or(PCWSTR::null()),
            0,
        )
    }
    .map_err(|e| err(e, &format!("Clearing {channel}")))
}

/// What the log does when it reaches its maximum size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    /// Overwrite events as needed (oldest events first).
    Overwrite,
    /// Archive the log when full, do not overwrite events.
    Archive,
    /// Do not overwrite events (clear logs manually).
    DoNotOverwrite,
}

/// The Log Properties dialog's fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogProperties {
    pub name: String,
    pub file_path: String,
    pub size: Option<u64>,
    pub created: Option<u64>,
    pub modified: Option<u64>,
    pub accessed: Option<u64>,
    pub records: Option<u64>,
    pub enabled: bool,
    /// Maximum size in bytes.
    pub max_size: u64,
    pub retention: Retention,
    /// "Admin", "Operational", "Analytic" or "Debug".
    pub kind: &'static str,
    /// A classic log (Application, System and so on), which Windows does not let anyone turn off.
    pub classic: bool,
}

/// A channel config value, copied out of its buffer.
#[derive(PartialEq)]
enum ConfigValue {
    Bool(bool),
    U64(u64),
    Str(String),
}

fn config_value(cfg: &Handle, id: EVT_CHANNEL_CONFIG_PROPERTY_ID) -> Option<ConfigValue> {
    let mut buf = vec![0u64; 64];
    // SAFETY: `cfg` is a live config handle. The buffer is 8-byte aligned, its byte size is passed, and it is
    // regrown to the size the API asks for. The variant is read while `buf` is alive, and a string is copied out
    // before `buf` goes away. The type tag picks which union field is read.
    unsafe {
        let mut used = 0u32;
        let mut r = EvtGetChannelConfigProperty(
            cfg.0,
            id,
            0,
            (buf.len() * 8) as u32,
            Some(buf.as_mut_ptr().cast()),
            &mut used,
        );
        if let Err(e) = &r
            && win32_code(e) == ERROR_INSUFFICIENT_BUFFER
        {
            buf.resize((used as usize).div_ceil(8) + 1, 0);
            r = EvtGetChannelConfigProperty(
                cfg.0,
                id,
                0,
                (buf.len() * 8) as u32,
                Some(buf.as_mut_ptr().cast()),
                &mut used,
            );
        }
        r.ok()?;
        let v = &*buf.as_ptr().cast::<EVT_VARIANT>();
        let t = var_type(v);
        if t == EvtVarTypeBoolean.0 {
            Some(ConfigValue::Bool(v.Anonymous.BooleanVal.as_bool()))
        } else if t == EvtVarTypeString.0 {
            Some(ConfigValue::Str(var_string(v)))
        } else {
            Some(ConfigValue::U64(var_u64(v)))
        }
    }
}

fn open_config(channel: &str) -> Result<Handle> {
    let wide = Wide::new(channel);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    unsafe { EvtOpenChannelConfig(None, wide.pcwstr(), 0) }
        .map(Handle)
        .map_err(|e| err(e, &format!("Reading the settings of {channel}")))
}

fn log_info(log: &Handle, id: EVT_LOG_PROPERTY_ID) -> Option<u64> {
    let mut value = EVT_VARIANT::default();
    let mut used = 0u32;
    // SAFETY: `log` is a live log handle; `value` is an aligned EVT_VARIANT whose size is passed. Only integer
    // fields are read.
    unsafe {
        EvtGetLogInfo(
            log.0,
            id,
            std::mem::size_of::<EVT_VARIANT>() as u32,
            Some(&mut value),
            &mut used,
        )
        .ok()?;
    }
    Some(var_u64(&value))
}

/// Reads the Log Properties for a channel. Runs on a worker thread.
pub fn log_properties(channel: &str) -> Result<LogProperties> {
    let cfg = open_config(channel)?;
    let get_bool = |id| match config_value(&cfg, id) {
        Some(ConfigValue::Bool(b)) => b,
        _ => false,
    };
    let get_u64 = |id| match config_value(&cfg, id) {
        Some(ConfigValue::U64(n)) => n,
        _ => 0,
    };
    let file_path = match config_value(&cfg, EvtChannelLoggingConfigLogFilePath) {
        Some(ConfigValue::Str(s)) => expand_env(&s),
        _ => String::new(),
    };
    let retention = match (
        get_bool(EvtChannelLoggingConfigRetention),
        get_bool(EvtChannelLoggingConfigAutoBackup),
    ) {
        (false, _) => Retention::Overwrite,
        (true, true) => Retention::Archive,
        (true, false) => Retention::DoNotOverwrite,
    };
    let kind = match get_u64(EvtChannelConfigType) as i32 {
        k if k == EvtChannelTypeAdmin.0 => "Admin",
        k if k == EvtChannelTypeOperational.0 => "Operational",
        k if k == EvtChannelTypeAnalytic.0 => "Analytic",
        _ => "Debug",
    };
    let wide = Wide::new(channel);
    // SAFETY: `wide` is NUL-terminated and outlives the call; the handle is owned by `log`.
    let log = unsafe { EvtOpenLog(None, wide.pcwstr(), EvtOpenChannelPath.0) }
        .ok()
        .map(Handle);
    let info = |id| log.as_ref().and_then(|l| log_info(l, id));
    Ok(LogProperties {
        name: channel.to_string(),
        file_path,
        size: info(EvtLogFileSize),
        created: info(EvtLogCreationTime),
        modified: info(EvtLogLastWriteTime),
        accessed: info(EvtLogLastAccessTime),
        records: info(EvtLogNumberOfLogRecords),
        enabled: get_bool(EvtChannelConfigEnabled),
        classic: get_bool(EvtChannelConfigClassicEventlog),
        max_size: get_u64(EvtChannelLoggingConfigMaxSize),
        retention,
        kind,
    })
}

/// Saves Log Properties. Needs administrator rights.
pub fn save_log_properties(
    channel: &str,
    enabled: bool,
    max_size: u64,
    retention: Retention,
) -> Result<()> {
    let cfg = open_config(channel)?;
    let context = format!("Saving the settings of {channel}");
    let boolean = |b: bool| EVT_VARIANT {
        Anonymous: EVT_VARIANT_0 {
            BooleanVal: b.into(),
        },
        Count: 0,
        Type: EvtVarTypeBoolean.0 as u32,
    };
    let (keep, backup) = match retention {
        Retention::Overwrite => (false, false),
        Retention::Archive => (true, true),
        Retention::DoNotOverwrite => (true, false),
    };
    let mut values = Vec::new();
    let changed = |id, new: ConfigValue| config_value(&cfg, id) != Some(new);
    if changed(EvtChannelLoggingConfigMaxSize, ConfigValue::U64(max_size)) {
        values.push((
            EvtChannelLoggingConfigMaxSize,
            EVT_VARIANT {
                Anonymous: EVT_VARIANT_0 {
                    UInt64Val: max_size,
                },
                Count: 0,
                Type: EvtVarTypeUInt64.0 as u32,
            },
        ));
    }
    // Only what changed: classic logs refuse some settings even when the value stays the same.
    for (id, value) in [
        (EvtChannelLoggingConfigRetention, keep),
        (EvtChannelLoggingConfigAutoBackup, backup),
        (EvtChannelConfigEnabled, enabled),
    ] {
        if changed(id, ConfigValue::Bool(value)) {
            values.push((id, boolean(value)));
        }
    }
    if values.is_empty() {
        return Ok(());
    }
    for (id, value) in values {
        // SAFETY: `cfg` is a live config handle and `value` is a local EVT_VARIANT of the type the property takes,
        // holding no pointers.
        unsafe { EvtSetChannelConfigProperty(cfg.0, id, 0, &value) }
            .map_err(|e| err(e, &context))?;
    }
    // SAFETY: `cfg` is a live config handle.
    unsafe { EvtSaveChannelConfig(cfg.0, 0) }.map_err(|e| err(e, &context))
}

fn expand_env(s: &str) -> String {
    let w = Wide::new(s);
    let mut buf = vec![0u16; 1024];
    // SAFETY: `w` is NUL-terminated; the output buffer is passed as a slice with its length.
    let n = unsafe {
        windows::Win32::System::Environment::ExpandEnvironmentStringsW(w.pcwstr(), Some(&mut buf))
    };
    if n == 0 || n as usize > buf.len() {
        return s.to_string();
    }
    from_wide(&buf)
}

/// Names of every Admin channel, for the built-in "Administrative Events" view.
pub fn admin_channels() -> Vec<String> {
    let mut out = Vec::new();
    let _ = for_each_channel(|name| {
        if let Some((_, kind)) = channel_config(name)
            && kind == EvtChannelTypeAdmin.0 as u32
        {
            out.push(name.to_string());
        }
    });
    out
}

/// Counts the recent events of `channels` for the Overview page. `None` if `cancelled` said to stop.
pub fn summarize(
    channels: &[String],
    now: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<crate::summary::Summary>> {
    let render = system_context()?;
    let mut buf = RenderBuffer::default();
    let mut counter = crate::summary::Counter::new(now);
    let mut unreadable = Vec::new();
    for channel in channels {
        let spec = QuerySpec {
            path: Some(Wide::new(channel)),
            query: Wide::new("*"),
            flags: EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
        };
        let Ok(handle) = spec.run() else {
            unreadable.push(channel.clone());
            continue;
        };
        let mut cursor = Cursor { handle, next: 0 };
        // Newest first, so reading stops at the first batch that is all too old. Asking Windows for the last 7 days
        // instead would make it look at every event in the log.
        loop {
            if cancelled() {
                return Ok(None);
            }
            let Ok(events) = cursor.next(256) else {
                unreadable.push(channel.clone());
                break;
            };
            let mut recent = false;
            for ev in &events {
                if let Ok(row) = buf.system_row(&render, ev, 0) {
                    recent |= counter.add(&row);
                }
            }
            if !recent {
                break;
            }
        }
    }
    Ok(Some(counter.finish(unreadable)))
}

/// Reusable buffer for rendering system properties.
#[derive(Default)]
struct RenderBuffer {
    buf: Vec<u64>,
}

impl RenderBuffer {
    /// The first rendered value as an integer (for a one-value render context).
    fn first_u64(&mut self, ctx: &Handle, event: &Handle) -> Option<u64> {
        if self.buf.is_empty() {
            self.buf.resize(16, 0);
        }
        // SAFETY: `ctx` and `event` are live handles; the byte length passed matches `self.buf`, which is 8-byte
        // aligned. Only one variant is read, after checking the API wrote at least one, and only integer fields.
        unsafe {
            let mut used = 0u32;
            let mut count = 0u32;
            EvtRender(
                Some(ctx.0),
                event.0,
                EvtRenderEventValues.0,
                (self.buf.len() * 8) as u32,
                Some(self.buf.as_mut_ptr().cast()),
                &mut used,
                &mut count,
            )
            .ok()?;
            if count == 0 {
                return None;
            }
            Some(var_u64(&*self.buf.as_ptr().cast::<EVT_VARIANT>()))
        }
    }

    fn system_row(&mut self, ctx: &Handle, event: &Handle, position: u64) -> Result<RowData> {
        // SAFETY: `ctx` and `event` are live handles, and the byte length passed matches `self.buf`. A Vec<u64> is
        // 8-byte aligned, as EVT_VARIANT requires. EvtRender writes `count` variants at the start of the buffer,
        // and `count` is checked against the buffer size before the slice is made, so it is in bounds. Pointers inside the variants point into `self.buf`, which is not changed
        // while `values` is alive.
        unsafe {
            let mut used = 0u32;
            let mut count = 0u32;
            if self.buf.is_empty() {
                self.buf.resize(256, 0);
            }
            let mut r = EvtRender(
                Some(ctx.0),
                event.0,
                EvtRenderEventValues.0,
                (self.buf.len() * 8) as u32,
                Some(self.buf.as_mut_ptr().cast()),
                &mut used,
                &mut count,
            );
            if let Err(e) = &r
                && win32_code(e) == ERROR_INSUFFICIENT_BUFFER
            {
                self.buf.resize((used as usize).div_ceil(8), 0);
                r = EvtRender(
                    Some(ctx.0),
                    event.0,
                    EvtRenderEventValues.0,
                    (self.buf.len() * 8) as u32,
                    Some(self.buf.as_mut_ptr().cast()),
                    &mut used,
                    &mut count,
                );
            }
            r.map_err(|e| err(e, "Rendering the event"))?;
            // Don't trust `count` blindly: it sizes the slice below, so it must fit in the buffer we own.
            if count as usize * std::mem::size_of::<EVT_VARIANT>() > self.buf.len() * 8 {
                return Err(Error::new(
                    "Rendering the event returned more values than fit its buffer.",
                ));
            }
            let values =
                std::slice::from_raw_parts(self.buf.as_ptr().cast::<EVT_VARIANT>(), count as usize);
            let get = |id: EVT_SYSTEM_PROPERTY_ID| values.get(id.0 as usize);
            let level = get(EvtSystemLevel).map(var_u64).unwrap_or(0) as u8;
            let keywords = get(EvtSystemKeywords).map(var_u64).unwrap_or(0);
            Ok(RowData {
                record_id: get(EvtSystemEventRecordId).map(var_u64).unwrap_or(0),
                time_created: get(EvtSystemTimeCreated).map(var_u64).unwrap_or(0),
                level: Level::from_raw(level, keywords),
                event_id: get(EvtSystemEventID).map(var_u64).unwrap_or(0) as u32,
                provider: get(EvtSystemProviderName)
                    .map(|v| var_string(v))
                    .unwrap_or_default(),
                task: get(EvtSystemTask).map(var_u64).unwrap_or(0) as u16,
                opcode: get(EvtSystemOpcode).map(var_u64).unwrap_or(0) as u8,
                keywords,
                computer: get(EvtSystemComputer)
                    .map(|v| var_string(v))
                    .unwrap_or_default(),
                user_sid: get(EvtSystemUserID).and_then(|v| var_sid(v)),
                process_id: get(EvtSystemProcessID).map(var_u64).unwrap_or(0) as u32,
                thread_id: get(EvtSystemThreadID).map(var_u64).unwrap_or(0) as u32,
                channel: get(EvtSystemChannel)
                    .map(|v| var_string(v))
                    .unwrap_or_default(),
                locator: position,
            })
        }
    }
}

const TYPE_MASK: u32 = 0x7f;

fn var_type(v: &EVT_VARIANT) -> i32 {
    (v.Type & TYPE_MASK) as i32
}

fn var_u64(v: &EVT_VARIANT) -> u64 {
    let t = var_type(v);
    // SAFETY: every EVT_VARIANT union field read here is plain integer data, so any read is defined; the type tag
    // picks the meaningful one.
    unsafe {
        if t == EvtVarTypeByte.0 {
            v.Anonymous.ByteVal as u64
        } else if t == EvtVarTypeUInt16.0 {
            v.Anonymous.UInt16Val as u64
        } else if t == EvtVarTypeUInt32.0 || t == EvtVarTypeHexInt32.0 {
            v.Anonymous.UInt32Val as u64
        } else if t == EvtVarTypeUInt64.0 || t == EvtVarTypeHexInt64.0 || t == EvtVarTypeFileTime.0
        {
            v.Anonymous.UInt64Val
        } else {
            0
        }
    }
}

/// # Safety
/// If `v` holds a string, its pointer must be to a live NUL-terminated UTF-16 string (true for variants that
/// `EvtRender` wrote into a buffer that is still alive).
unsafe fn var_string(v: &EVT_VARIANT) -> String {
    // SAFETY: the tag says `StringVal` is the active field, and the caller guarantees it points to a live
    // NUL-terminated string.
    unsafe {
        if var_type(v) == EvtVarTypeString.0 {
            from_ptr(v.Anonymous.StringVal.0)
        } else {
            String::new()
        }
    }
}

/// # Safety
/// If `v` holds a SID, its pointer must be to a live, valid SID (true for variants that `EvtRender` wrote into a
/// buffer that is still alive).
unsafe fn var_sid(v: &EVT_VARIANT) -> Option<String> {
    // SAFETY: the tag says `SidVal` is the active field, and the caller guarantees it points to a live SID.
    unsafe {
        if var_type(v) != EvtVarTypeSid.0 {
            return None;
        }
        sid_to_string(v.Anonymous.SidVal)
    }
}

/// # Safety
/// `sid` must be null or point to a valid SID that stays readable for the whole call, including all of its
/// sub-authorities.
pub(crate) unsafe fn sid_to_string(sid: PSID) -> Option<String> {
    // SAFETY: the caller guarantees `sid` is null or a valid SID. `out` is allocated by ConvertSidToStringSidW,
    // NUL-terminated, read once, then freed once with LocalFree.
    unsafe {
        if sid.0.is_null() {
            return None;
        }
        let mut out = windows::core::PWSTR::null();
        ConvertSidToStringSidW(sid, &mut out).ok()?;
        let s = from_ptr(out.0);
        let _ = LocalFree(Some(HLOCAL(out.0.cast())));
        Some(s)
    }
}

/// Calls `f` with every channel name.
fn for_each_channel(mut f: impl FnMut(&str)) -> Result<()> {
    // SAFETY: the enumeration handle is owned by `channels`. `buf` is passed as a slice with its length, and
    // EvtNextChannelPath NUL-terminates what it writes.
    unsafe {
        let channels = Handle(EvtOpenChannelEnum(None, 0).map_err(|e| err(e, "Listing logs"))?);
        let mut buf = vec![0u16; 512];
        loop {
            let mut used = 0u32;
            match EvtNextChannelPath(channels.0, Some(&mut buf), &mut used) {
                Ok(()) => {}
                Err(e) if win32_code(&e) == ERROR_NO_MORE_ITEMS => break,
                Err(e) if win32_code(&e) == ERROR_INSUFFICIENT_BUFFER => {
                    buf.resize(used as usize + 1, 0);
                    continue;
                }
                Err(e) => return Err(err(e, "Listing logs")),
            }
            f(&from_wide(&buf));
        }
    }
    Ok(())
}

/// Builds the log tree: "Windows Logs" and "Applications and Services Logs", like the built-in viewer.
/// Analytic and Debug channels are listed only with `all` (View > Show Analytic and Debug Logs), as there.
fn enumerate_channels(all: bool) -> Result<LogNode> {
    let mut root = LogNode::folder("Event Viewer (Local)");
    let mut windows_logs = LogNode::folder("Windows Logs");
    let mut services = LogNode::folder("Applications and Services Logs");
    let mut found: HashMap<String, bool> = HashMap::new();

    for_each_channel(|name| {
        let Some((enabled, kind)) = channel_config(name) else {
            return;
        };
        if !all && is_streamed_channel(kind) {
            return;
        }
        found.insert(name.to_string(), enabled);
    })?;

    for (channel, label) in WINDOWS_LOGS {
        if let Some(&enabled) = found.get(*channel) {
            windows_logs.children.push(LogNode::leaf(
                *label,
                LogId::Channel(channel.to_string()),
                enabled,
            ));
        }
    }
    let mut names: Vec<_> = found
        .iter()
        .filter(|(n, _)| !WINDOWS_LOGS.iter().any(|(c, _)| c == n))
        .collect();
    names.sort();
    for (name, &enabled) in names {
        let path = channel_path(name);
        let (leaf, folders) = path.split_last().expect("non-empty path");
        let mut node = &mut services;
        for f in folders {
            node = node.folder_mut(f);
        }
        node.children.push(LogNode::leaf(
            leaf.clone(),
            LogId::Channel(name.clone()),
            enabled,
        ));
    }
    services.sort();
    root.children.push(windows_logs);
    root.children.push(services);
    Ok(root)
}

/// (enabled, channel type) for a channel.
fn channel_config(name: &str) -> Option<(bool, u32)> {
    // SAFETY: `wide` outlives EvtOpenChannelConfig and the handle is owned by `cfg`. `value` is an aligned
    // EVT_VARIANT array whose byte size is passed. Only integer union fields (BooleanVal, UInt32Val) are read from
    // the copy, never pointer fields, so nothing dangles once `value` goes out of scope.
    unsafe {
        let wide = Wide::new(name);
        let cfg = Handle(EvtOpenChannelConfig(None, wide.pcwstr(), 0).ok()?);
        let read = |id: EVT_CHANNEL_CONFIG_PROPERTY_ID| -> Option<EVT_VARIANT> {
            let mut value = [EVT_VARIANT::default(); 4];
            let mut used = 0u32;
            EvtGetChannelConfigProperty(
                cfg.0,
                id,
                0,
                std::mem::size_of_val(&value) as u32,
                Some(value.as_mut_ptr()),
                &mut used,
            )
            .ok()?;
            Some(value[0])
        };
        let enabled = read(EvtChannelConfigEnabled)
            .map(|v| v.Anonymous.BooleanVal.as_bool())
            .unwrap_or(false);
        let kind = read(EvtChannelConfigType)
            .map(|v| v.Anonymous.UInt32Val)
            .unwrap_or(0);
        Some((enabled, kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_strings_are_extracted() {
        let xml = "<Event><EventData><Data Name='a'>one &amp; two</Data><Data/><Data>three</Data></EventData></Event>";
        assert_eq!(event_data_strings(xml), ["one & two", "three"]);
    }
}
