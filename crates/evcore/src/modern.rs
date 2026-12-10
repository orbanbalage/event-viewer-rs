//! The default backend: the Windows Event Log API (`wevtapi.dll`), which covers every log.

use crate::backend::{Backend, Error, OpenLog, Result};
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
// SAFETY: `&Handle` only hands the handle value to wevtapi. Query cursors are serialised by a Mutex. The render
// context and the publisher metadata handles are used from several worker threads at once, which relies on
// wevtapi's internal locking (Microsoft does not document Evt* handles as thread-safe).
unsafe impl Sync for Handle {}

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
}

impl ModernBackend {
    pub fn new() -> Self {
        ModernBackend {
            publishers: PublisherCache::default(),
        }
    }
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
        let (path, query_flag, open_flag) = match log {
            LogId::Channel(n) => (Wide::new(n), EvtQueryChannelPath.0, EvtOpenChannelPath.0),
            LogId::File(p) => (Wide::new(p), EvtQueryFilePath.0, EvtOpenFilePath.0),
        };
        let context = format!("Opening {log}");
        let flags = query_flag | EvtQueryReverseDirection.0 | EvtQueryTolerateQueryErrors.0;
        let star = Wide::new("*");
        // SAFETY: `path` and `star` are NUL-terminated wide strings that outlive the call.
        let query = unsafe { EvtQuery(None, path.pcwstr(), star.pcwstr(), flags) }
            .map_err(|e| err(e, &context))?;
        // SAFETY: same as above: `path` and `star` outlive the call.
        let lookup = unsafe { EvtQuery(None, path.pcwstr(), star.pcwstr(), flags) }
            .map_err(|e| err(e, &context))?;
        // SAFETY: no value paths are passed, so there are no pointers to keep valid.
        let render = unsafe { EvtCreateRenderContext(None, EvtRenderContextSystem.0) }
            .map_err(|e| err(e, &context))?;
        let count = log_count(&path, open_flag);
        Ok(Box::new(ModernLog {
            path,
            open_flag,
            id: log.clone(),
            count,
            query: Mutex::new(Cursor {
                handle: Handle(query),
                next: 0,
            }),
            lookup: Mutex::new(Cursor {
                handle: Handle(lookup),
                next: 0,
            }),
            render: Handle(render),
            publishers: self.publishers.clone(),
        }))
    }

    fn enumerate(&self) -> Result<LogNode> {
        enumerate_channels()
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

    /// Reads up to `len` event handles.
    fn next(&mut self, len: u32) -> std::result::Result<Vec<Handle>, windows::core::Error> {
        let mut raw = vec![0isize; len as usize];
        let mut returned = 0u32;
        // SAFETY: `raw` is a writable slice of `len` handle slots (the windows crate passes its length), and
        // `returned` is a valid out-pointer.
        let r = unsafe { EvtNext(self.handle.0, &mut raw, u32::MAX, 0, &mut returned) };
        match r {
            Ok(()) => {}
            Err(e) if win32_code(&e) == ERROR_NO_MORE_ITEMS => returned = 0,
            Err(e) => return Err(e),
        }
        self.next += returned as u64;
        Ok(raw[..returned as usize]
            .iter()
            .map(|&h| Handle(EVT_HANDLE(h)))
            .collect())
    }
}

struct ModernLog {
    path: Wide,
    open_flag: u32,
    id: LogId,
    count: Option<u64>,
    /// Used for paging.
    query: Mutex<Cursor>,
    /// Used to re-find single events for formatting and details, so it doesn't disturb paging.
    lookup: Mutex<Cursor>,
    render: Handle,
    publishers: PublisherCache,
}

impl ModernLog {
    fn with_event<R>(&self, row: &RowData, f: impl FnOnce(&Handle) -> Result<R>) -> Result<R> {
        let mut cursor = self.lookup.lock().unwrap_or_else(|e| e.into_inner());
        cursor
            .seek(row.locator)
            .map_err(|e| err(e, "Finding the event"))?;
        let events = cursor.next(1).map_err(|e| err(e, "Reading the event"))?;
        let event = events
            .first()
            .ok_or_else(|| Error::new("The event is no longer in the log."))?;
        f(event)
    }
}

impl OpenLog for ModernLog {
    fn count(&self) -> Option<u64> {
        self.count
    }

    fn read_page(&self, first: u64, len: u32) -> Result<Vec<RowData>> {
        let events = {
            let mut cursor = self.query.lock().unwrap_or_else(|e| e.into_inner());
            match cursor.seek(first) {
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
        events
            .iter()
            .enumerate()
            .map(|(i, ev)| buf.system_row(&self.render, ev, first + i as u64))
            .collect()
    }

    fn format(&self, row: &RowData) -> Result<Formatted> {
        self.with_event(row, |event| {
            let task_category = self.publishers.task_name(&row.provider, row.task, event);
            let message = match self.publishers.with_metadata(&row.provider, |m| {
                format_message(m, event, EvtFormatMessageEvent.0)
            }) {
                Some(Ok(text)) if !text.trim().is_empty() => text.trim_end().to_string(),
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
            })
        })
    }

    fn details_xml(&self, row: &RowData) -> Result<String> {
        self.with_event(row, render_xml)
    }

    fn refresh_count(&self) -> Option<u64> {
        log_count(&self.path, self.open_flag).or(self.count)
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
    metadata: HashMap<String, Option<std::sync::Arc<Handle>>>,
    tasks: HashMap<(String, u16), String>,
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

    /// Runs `f` with the provider's metadata handle (or `None` if it has none).
    fn with_metadata<R>(&self, provider: &str, f: impl FnOnce(Option<&Handle>) -> R) -> Option<R> {
        let cached = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .metadata
            .get(provider)
            .cloned();
        let handle = match cached {
            Some(h) => h,
            None => {
                let opened = Self::open_metadata(provider).map(std::sync::Arc::new);
                let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if s.metadata.len() >= MAX_PUBLISHERS {
                    s.metadata.clear();
                }
                s.metadata.insert(provider.to_string(), opened.clone());
                opened
            }
        };
        Some(f(handle.as_deref()))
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

/// Reusable buffer for rendering system properties.
#[derive(Default)]
struct RenderBuffer {
    buf: Vec<u64>,
}

impl RenderBuffer {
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

/// Builds the log tree: "Windows Logs" and "Applications and Services Logs", like the built-in viewer.
/// Analytic and Debug channels are hidden, matching its default.
fn enumerate_channels() -> Result<LogNode> {
    let mut root = LogNode::folder("Event Viewer (Local)");
    let mut windows_logs = LogNode::folder("Windows Logs");
    let mut services = LogNode::folder("Applications and Services Logs");
    let mut found: HashMap<String, bool> = HashMap::new();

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
            let name = from_wide(&buf);
            let Some((enabled, kind)) = channel_config(&name) else {
                continue;
            };
            if kind == EvtChannelTypeAnalytic.0 as u32 || kind == EvtChannelTypeDebug.0 as u32 {
                continue;
            }
            found.insert(name, enabled);
        }
    }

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
