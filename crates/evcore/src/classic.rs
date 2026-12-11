//! Optional backend: the classic Event Logging API (`advapi32.dll`), the same public API the legacy
//! "Classic Event Viewer" (`els.dll`) uses. It only covers logs registered under
//! `HKLM\SYSTEM\CurrentControlSet\Services\EventLog`. Kept for comparison profiling; see `docs/plan.md`.
//!
//! Design (from studying the legacy viewer's behaviour, not its code): read a 64 KB block of records around the
//! requested position with `EVENTLOG_SEEK_READ`, and load message DLLs once as data files.

use crate::backend::{Backend, Error, OpenLog, Result};
use crate::model::{
    Formatted, KEYWORD_AUDIT_FAILURE, KEYWORD_AUDIT_SUCCESS, Level, LogId, LogNode, RowData,
};
use crate::wide::{Wide, from_ptr, from_wide};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{FreeLibrary, HANDLE, HLOCAL, HMODULE, LocalFree, WIN32_ERROR};
use windows::Win32::Security::PSID;
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::EventLog::*;
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW,
};
use windows::Win32::System::Registry::*;
use windows::core::{PCWSTR, PWSTR};

const EVENTLOG_FORWARDS_READ: READ_EVENT_LOG_READ_FLAGS = READ_EVENT_LOG_READ_FLAGS(4);
const EVENTLOG_BACKWARDS_READ: READ_EVENT_LOG_READ_FLAGS = READ_EVENT_LOG_READ_FLAGS(8);
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_HANDLE_EOF: u32 = 38;
const BLOCK: usize = 64 * 1024;
const EVENTLOG_KEY: &str = r"SYSTEM\CurrentControlSet\Services\EventLog";

fn win32_code(e: &windows::core::Error) -> u32 {
    WIN32_ERROR::from_error(e)
        .map(|w| w.0)
        .unwrap_or(e.code().0 as u32)
}

/// Names of the logs this backend can open, read once.
fn classic_logs() -> &'static Vec<String> {
    static LOGS: OnceLock<Vec<String>> = OnceLock::new();
    LOGS.get_or_init(|| subkeys(HKEY_LOCAL_MACHINE, EVENTLOG_KEY))
}

fn subkeys(root: HKEY, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    // SAFETY: `p` outlives the calls, and `key` is only used after a successful open and is closed once.
    // RegEnumKeyExW is given `buf`'s length in chars and writes at most that many, so `buf[..len]` is in bounds.
    unsafe {
        let mut key = HKEY::default();
        let p = Wide::new(path);
        if RegOpenKeyExW(root, p.pcwstr(), None, KEY_READ, &mut key).is_err() {
            return out;
        }
        let mut buf = [0u16; 256];
        let mut i = 0;
        loop {
            let mut len = buf.len() as u32;
            if RegEnumKeyExW(
                key,
                i,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
            .is_err()
            {
                break;
            }
            out.push(from_wide(&buf[..len as usize]));
            i += 1;
        }
        let _ = RegCloseKey(key);
    }
    out
}

fn reg_string(path: &str, value: &str) -> Option<String> {
    // SAFETY: `p` and `v` are NUL-terminated and outlive both calls. The second call is given `buf`'s real byte
    // size (one spare char for a NUL), and RegGetValueW NUL-terminates string data.
    unsafe {
        let p = Wide::new(path);
        let v = Wide::new(value);
        let mut size = 0u32;
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            p.pcwstr(),
            v.pcwstr(),
            flags,
            None,
            None,
            Some(&mut size),
        )
        .is_err()
        {
            return None;
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        let mut size = (buf.len() * 2) as u32;
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            p.pcwstr(),
            v.pcwstr(),
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        Some(expand_env(&from_wide(&buf)))
    }
}

fn expand_env(s: &str) -> String {
    // SAFETY: `src` is NUL-terminated and outlives the calls; the output buffer is passed as a slice of the size
    // the first call asked for.
    unsafe {
        let src = Wide::new(s);
        let n = ExpandEnvironmentStringsW(src.pcwstr(), None);
        if n == 0 {
            return s.to_string();
        }
        let mut buf = vec![0u16; n as usize];
        ExpandEnvironmentStringsW(src.pcwstr(), Some(&mut buf));
        from_wide(&buf)
    }
}

pub struct ClassicBackend {
    modules: std::sync::Arc<ModuleCache>,
}

impl ClassicBackend {
    pub fn new() -> Self {
        ClassicBackend {
            modules: Default::default(),
        }
    }
}

impl Default for ClassicBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for ClassicBackend {
    fn name(&self) -> &'static str {
        "Classic"
    }

    fn supports(&self, log: &LogId) -> bool {
        match log {
            LogId::Channel(n) => classic_logs().iter().any(|l| l.eq_ignore_ascii_case(n)),
            LogId::File(_) | LogId::Query { .. } => false,
        }
    }

    fn open(&self, log: &LogId) -> Result<Box<dyn OpenLog>> {
        let name = log.name().to_string();
        let context = format!("Opening {name}");
        // SAFETY: `w` outlives OpenEventLogW. The handle is owned by `handle` straight away, so it is closed even
        // if a later call fails. `count` and `oldest` are valid out-pointers.
        unsafe {
            let w = Wide::new(&name);
            let h = OpenEventLogW(PCWSTR::null(), w.pcwstr())
                .map_err(|e| Error::win32(win32_code(&e), &context))?;
            let handle = LogHandle(h);
            let mut count = 0u32;
            let mut oldest = 0u32;
            GetNumberOfEventLogRecords(h, &mut count)
                .map_err(|e| Error::win32(win32_code(&e), &context))?;
            GetOldestEventLogRecord(h, &mut oldest)
                .map_err(|e| Error::win32(win32_code(&e), &context))?;
            Ok(Box::new(ClassicLog {
                log: name,
                count: count as u64,
                oldest: oldest as u64,
                handle: Mutex::new(handle),
                modules: self.modules.clone(),
            }))
        }
    }

    fn enumerate(&self) -> Result<LogNode> {
        Err(Error::new("The classic backend does not list logs."))
    }
}

struct LogHandle(HANDLE);
// SAFETY: an event log HANDLE is not tied to the thread that opened it. LogHandle is not Sync, and ClassicLog
// keeps it in a Mutex, so only one thread uses it at a time.
unsafe impl Send for LogHandle {}

impl Drop for LogHandle {
    fn drop(&mut self) {
        // SAFETY: we own the handle and Drop runs once, so it is closed exactly once.
        unsafe {
            let _ = CloseEventLog(self.0);
        }
    }
}

struct ClassicLog {
    log: String,
    count: u64,
    oldest: u64,
    handle: Mutex<LogHandle>,
    modules: std::sync::Arc<ModuleCache>,
}

/// One parsed `EVENTLOGRECORD`.
struct Record {
    number: u32,
    time_generated: u32,
    event_id: u32,
    event_type: u16,
    category: u16,
    source: String,
    computer: String,
    sid: Option<String>,
    strings: Vec<String>,
}

impl ClassicLog {
    fn record_number(&self, position: u64) -> u32 {
        (self.oldest + self.count - 1 - position) as u32
    }

    /// Reads records starting at `record` (inclusive), newest to oldest, until `want` are read or the log ends.
    fn read_from(&self, record: u32, want: usize, backwards: bool) -> Result<Vec<Record>> {
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(want);
        let mut buf = vec![0u8; BLOCK];
        let dir = if backwards {
            EVENTLOG_BACKWARDS_READ
        } else {
            EVENTLOG_FORWARDS_READ
        };
        let mut flags = READ_EVENT_LOG_READ_FLAGS(EVENTLOG_SEEK_READ.0 | dir.0);
        while out.len() < want {
            let mut read = 0u32;
            let mut needed = 0u32;
            // SAFETY: the handle is held under its Mutex. `buf` is writable for `buf.len()` bytes, which is the
            // size passed, and `read`/`needed` are valid out-pointers. The records are then parsed with
            // bounds-checked safe code.
            let r = unsafe {
                ReadEventLogW(
                    h.0,
                    flags,
                    record,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut read,
                    &mut needed,
                )
            };
            if let Err(e) = r {
                match win32_code(&e) {
                    ERROR_HANDLE_EOF => break,
                    ERROR_INSUFFICIENT_BUFFER => {
                        buf.resize(needed as usize, 0);
                        continue;
                    }
                    code => return Err(Error::win32(code, &format!("Reading {}", self.log))),
                }
            }
            let mut off = 0usize;
            while off + std::mem::size_of::<EVENTLOGRECORD>() <= read as usize && out.len() < want {
                let rec = parse(&buf[off..read as usize]);
                let len = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
                if len == 0 {
                    break;
                }
                if let Some(rec) = rec {
                    out.push(rec);
                }
                off += len;
            }
            flags = READ_EVENT_LOG_READ_FLAGS(EVENTLOG_SEQUENTIAL_READ.0 | dir.0);
        }
        Ok(out)
    }

    fn read_one(&self, record: u32) -> Result<Record> {
        self.read_from(record, 1, false)?
            .into_iter()
            .next()
            .ok_or_else(|| Error::new("The event is no longer in the log."))
    }
}

fn parse(b: &[u8]) -> Option<Record> {
    let u32_at = |o: usize| u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?).into();
    let u16_at =
        |o: usize| -> Option<u16> { Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) };
    let get = |o: usize| -> Option<u32> { u32_at(o) };
    let length = get(0)? as usize;
    let b = b.get(..length)?;
    let header = std::mem::size_of::<EVENTLOGRECORD>();
    let wstr_at = |start: usize| -> (String, usize) {
        let mut chars = Vec::new();
        let mut o = start;
        while o + 1 < b.len() {
            let c = u16::from_le_bytes([b[o], b[o + 1]]);
            o += 2;
            if c == 0 {
                break;
            }
            chars.push(c);
        }
        (String::from_utf16_lossy(&chars), o)
    };
    let (source, next) = wstr_at(header);
    let (computer, _) = wstr_at(next);
    let num_strings = u16_at(26)?;
    let string_offset = get(36)? as usize;
    let mut strings = Vec::with_capacity(num_strings as usize);
    let mut o = string_offset;
    for _ in 0..num_strings {
        let (s, n) = wstr_at(o);
        strings.push(s);
        o = n;
    }
    let sid_len = get(40)? as usize;
    let sid_off = get(44)? as usize;
    let sid = sid_bytes(b, sid_off, sid_len).and_then(|s| {
        // SAFETY: `sid_bytes` checked that `s` holds a whole SID (header plus every sub-authority it declares),
        // so ConvertSidToStringSidW reads only inside `s`, which outlives the call. PSID is a `*mut` in the
        // bindings, but the call only reads through it.
        unsafe { crate::modern::sid_to_string(PSID(s.as_ptr().cast_mut().cast())) }
    });
    Some(Record {
        number: get(8)?,
        time_generated: get(12)?,
        event_id: get(20)?,
        event_type: u16_at(24)?,
        category: u16_at(28)?,
        source,
        computer,
        sid,
        strings,
    })
}

/// The SID at `off..off + len` in a record, if it is in bounds and long enough for the sub-authorities its header
/// declares. Records come from the log file, so the length fields are not trusted.
fn sid_bytes(b: &[u8], off: usize, len: usize) -> Option<&[u8]> {
    if len == 0 {
        return None;
    }
    let s = b.get(off..off.checked_add(len)?)?;
    // Revision (1 byte), sub-authority count (1), identifier authority (6), then 4 bytes per sub-authority.
    let needed = 8 + 4 * *s.get(1)? as usize;
    (s.len() >= needed).then_some(s)
}

fn to_row(r: &Record) -> RowData {
    let keywords = match REPORT_EVENT_TYPE(r.event_type) {
        EVENTLOG_AUDIT_SUCCESS => KEYWORD_AUDIT_SUCCESS,
        EVENTLOG_AUDIT_FAILURE => KEYWORD_AUDIT_FAILURE,
        _ => 0,
    };
    let level = match REPORT_EVENT_TYPE(r.event_type) {
        EVENTLOG_ERROR_TYPE => 2,
        EVENTLOG_WARNING_TYPE => 3,
        _ => 4,
    };
    RowData {
        record_id: r.number as u64,
        time_created: (r.time_generated as u64 + 11_644_473_600) * 10_000_000,
        level: Level::from_raw(level, keywords),
        event_id: r.event_id & 0xFFFF,
        provider: r.source.clone(),
        task: r.category,
        opcode: 0,
        keywords,
        computer: r.computer.clone(),
        user_sid: r.sid.clone(),
        process_id: 0,
        thread_id: 0,
        channel: String::new(),
        locator: r.number as u64,
    }
}

impl OpenLog for ClassicLog {
    fn locator_is_position(&self) -> bool {
        false // record numbers
    }

    fn count(&self) -> Option<u64> {
        Some(self.count)
    }

    fn read_page(&self, first: u64, len: u32) -> Result<Vec<RowData>> {
        if first >= self.count {
            return Ok(Vec::new());
        }
        let want = len.min((self.count - first) as u32) as usize;
        let records = self.read_from(self.record_number(first), want, true)?;
        Ok(records.iter().map(to_row).collect())
    }

    fn format(&self, row: &RowData) -> Result<Formatted> {
        let rec = self.read_one(row.locator as u32)?;
        let key = format!(r"{EVENTLOG_KEY}\{}\{}", self.log, rec.source);
        let task_category = if rec.category == 0 {
            "None".to_string()
        } else {
            reg_string(&key, "CategoryMessageFile")
                .and_then(|files| self.modules.format(&files, rec.category as u32, &[]))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| format!("({})", rec.category))
        };
        let message = reg_string(&key, "EventMessageFile")
            .and_then(|files| self.modules.format(&files, rec.event_id, &rec.strings))
            .map(|m| {
                let params = reg_string(&key, "ParameterMessageFile");
                substitute_parameters(&m, |id| {
                    params
                        .as_deref()
                        .and_then(|p| self.modules.format(p, id, &[]))
                })
            })
            .map(|m| m.trim_end().to_string());
        let message = message.unwrap_or_else(|| {
            let mut t = format!(
                "The description for Event ID {} from source {} cannot be found. Either the component that raises this \
                 event is not installed on your local computer or the installation is corrupted.",
                row.event_id, rec.source
            );
            if !rec.strings.is_empty() {
                t.push_str("\r\n\r\nThe following information was included with the event:\r\n\r\n");
                t.push_str(&rec.strings.join("\r\n"));
            }
            t
        });
        Ok(Formatted {
            task_category,
            message,
            user: row
                .user_sid
                .as_deref()
                .map(crate::account::account_name)
                .unwrap_or_default(),
            opcode: String::new(),
            keywords: match row.level {
                Level::AuditSuccess => "Audit Success".into(),
                Level::AuditFailure => "Audit Failure".into(),
                _ => "Classic".into(),
            },
        })
    }

    fn details_xml(&self, row: &RowData) -> Result<String> {
        let rec = self.read_one(row.locator as u32)?;
        let esc = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let mut x = String::new();
        x.push_str("<Event xmlns=\"http://schemas.microsoft.com/win/2004/08/events/event\">\r\n  <System>\r\n");
        x.push_str(&format!(
            "    <Provider Name=\"{}\" />\r\n",
            esc(&rec.source)
        ));
        x.push_str(&format!(
            "    <EventID Qualifiers=\"{}\">{}</EventID>\r\n",
            rec.event_id >> 16,
            rec.event_id & 0xFFFF
        ));
        x.push_str(&format!("    <Task>{}</Task>\r\n", rec.category));
        x.push_str(&format!(
            "    <EventRecordID>{}</EventRecordID>\r\n",
            rec.number
        ));
        x.push_str(&format!("    <Channel>{}</Channel>\r\n", esc(&self.log)));
        x.push_str(&format!(
            "    <Computer>{}</Computer>\r\n",
            esc(&rec.computer)
        ));
        if let Some(sid) = &rec.sid {
            x.push_str(&format!("    <Security UserID=\"{sid}\" />\r\n"));
        }
        x.push_str("  </System>\r\n  <EventData>\r\n");
        for s in &rec.strings {
            x.push_str(&format!("    <Data>{}</Data>\r\n", esc(s)));
        }
        x.push_str("  </EventData>\r\n</Event>");
        Ok(x)
    }

    fn refresh_count(&self) -> Option<u64> {
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0u32;
        // SAFETY: the handle is held under its Mutex, and `count` is a valid out-pointer.
        unsafe { GetNumberOfEventLogRecords(h.0, &mut count).ok()? };
        Some(count as u64)
    }
}

/// Replaces `%%1234` parameter references with text from the parameter message file.
fn substitute_parameters(message: &str, lookup: impl Fn(u32) -> Option<String>) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(pos) = rest.find("%%") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 2..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        match digits.parse::<u32>().ok().and_then(&lookup) {
            Some(text) => out.push_str(text.trim_end()),
            None => {
                out.push_str("%%");
                out.push_str(&digits);
            }
        }
        rest = &after[digits.len()..];
    }
    out.push_str(rest);
    out
}

/// Message DLLs loaded once as data files, keyed by path (like the legacy viewer's cache).
#[derive(Default)]
struct ModuleCache {
    modules: Mutex<HashMap<String, Option<usize>>>,
}

impl Drop for ModuleCache {
    fn drop(&mut self) {
        for m in self
            .modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .flatten()
        {
            // SAFETY: each stored value is an HMODULE that LoadLibraryExW returned in `module`. The cache is being
            // dropped, so each one is freed exactly once.
            unsafe {
                let _ = FreeLibrary(HMODULE(*m as *mut _));
            }
        }
    }
}

impl ModuleCache {
    fn module(&self, path: &str) -> Option<HMODULE> {
        let key = path.to_lowercase();
        let mut map = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `w` is NUL-terminated and outlives the call. Loading as a data file / image resource runs no
        // code from the DLL.
        let entry = map.entry(key).or_insert_with(|| unsafe {
            let w = Wide::new(path);
            LoadLibraryExW(
                w.pcwstr(),
                None,
                LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            )
            .ok()
            .map(|h| h.0 as usize)
        });
        entry.map(|h| HMODULE(h as *mut _))
    }

    /// Formats message `id` from the first of the `;`-separated files that has it.
    fn format(&self, files: &str, id: u32, inserts: &[String]) -> Option<String> {
        // FormatMessage reads up to %99, so always pass 99 arguments.
        let wide: Vec<Wide> = (0..99)
            .map(|i| Wide::new(inserts.get(i).map(String::as_str).unwrap_or("")))
            .collect();
        let args: Vec<*const i8> = wide.iter().map(|w| w.pcwstr().0.cast::<i8>()).collect();
        for file in files.split(';').map(str::trim).filter(|f| !f.is_empty()) {
            let Some(module) = self.module(file) else {
                continue;
            };
            // SAFETY: `module` is a live data-file module owned by this cache. With
            // FORMAT_MESSAGE_ALLOCATE_BUFFER, lpBuffer must be a pointer to the PWSTR that receives the
            // allocation, which is what we pass. `args` holds 99 pointers to NUL-terminated strings in `wide`,
            // which outlive the call, so every insert %1..%99 is backed. The returned buffer is read once, then
            // freed once with LocalFree.
            unsafe {
                let mut out = PWSTR::null();
                let flags = FORMAT_MESSAGE_FROM_HMODULE
                    | FORMAT_MESSAGE_ALLOCATE_BUFFER
                    | FORMAT_MESSAGE_ARGUMENT_ARRAY
                    | if inserts.is_empty() {
                        FORMAT_MESSAGE_IGNORE_INSERTS
                    } else {
                        FORMAT_MESSAGE_OPTIONS(0)
                    };
                let n = FormatMessageW(
                    flags,
                    Some(module.0.cast_const()),
                    id,
                    0,
                    PWSTR(std::ptr::from_mut::<PWSTR>(&mut out).cast::<u16>()),
                    0,
                    Some(args.as_ptr()),
                );
                if n > 0 && !out.is_null() {
                    let s = from_ptr(out.0);
                    let _ = LocalFree(Some(HLOCAL(out.0.cast())));
                    return Some(s);
                }
            }
        }
        None
    }
}

/// Whether the legacy Classic Event Viewer is available on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassicViewer {
    /// `els.dll` is not in System32.
    NotInstalled,
    /// `els.dll` exists but its MMC snap-in is not registered (needs `regsvr32 els.dll` as admin).
    NotRegistered,
    /// Registered. `console` is a saved `.msc` console file for it, if one was found.
    Registered { console: Option<PathBuf> },
}

/// Checks for `els.dll`, its snap-in registration and a saved console file.
pub fn classic_viewer_status() -> ClassicViewer {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let dll = PathBuf::from(&system).join("System32").join("els.dll");
    if !dll.exists() {
        return ClassicViewer::NotInstalled;
    }
    let registered = subkeys(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\MMC\SnapIns")
        .iter()
        .any(|clsid| {
            reg_string(
                &format!(r"SOFTWARE\Microsoft\MMC\SnapIns\{clsid}"),
                "NameString",
            )
            .is_some_and(|n| n.eq_ignore_ascii_case("Classic Event Viewer"))
        });
    if !registered {
        return ClassicViewer::NotRegistered;
    }
    let mut candidates = vec![
        PathBuf::from(&system)
            .join("System32")
            .join("CEventVwr.msc"),
    ];
    if let Ok(appdata) = std::env::var("APPDATA") {
        candidates.insert(
            0,
            PathBuf::from(appdata)
                .join("event-viewer-rs")
                .join("ClassicEventViewer.msc"),
        );
    }
    ClassicViewer::Registered {
        console: candidates.into_iter().find(|p| p.exists()),
    }
}

/// Starts MMC with the Classic Event Viewer console, or bare MMC if no console file is saved yet.
pub fn launch_classic_viewer(console: Option<&std::path::Path>) -> std::io::Result<()> {
    let mut cmd = std::process::Command::new("mmc.exe");
    if let Some(c) = console {
        cmd.arg(c);
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_are_substituted() {
        let out = substitute_parameters("Logon type %%2313 and %%9 and 100%", |id| {
            (id == 2313).then(|| "Interactive\r\n".into())
        });
        assert_eq!(out, "Logon type Interactive and %%9 and 100%");
    }

    /// S-1-5-18 (LocalSystem): revision 1, one sub-authority, authority 5, sub-authority 18.
    const LOCAL_SYSTEM: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];

    #[test]
    fn sid_bytes_accepts_a_whole_sid() {
        let mut rec = vec![0xAA; 4];
        rec.extend_from_slice(&LOCAL_SYSTEM);
        assert_eq!(sid_bytes(&rec, 4, 12), Some(&LOCAL_SYSTEM[..]));
    }

    #[test]
    fn sid_bytes_rejects_untrusted_lengths() {
        let rec = LOCAL_SYSTEM.to_vec();
        assert_eq!(sid_bytes(&rec, 0, 0), None, "empty");
        assert_eq!(sid_bytes(&rec, 0, 13), None, "runs past the record");
        assert_eq!(
            sid_bytes(&rec, 4, 12),
            None,
            "offset pushes it past the record"
        );
        assert_eq!(
            sid_bytes(&rec, usize::MAX, 2),
            None,
            "offset + length overflows"
        );
        // The header declares 3 sub-authorities (20 bytes) but the record says the SID is 12 bytes long.
        let mut lying = LOCAL_SYSTEM;
        lying[1] = 3;
        assert_eq!(sid_bytes(&lying, 0, 12), None, "sub-authorities don't fit");
        assert_eq!(sid_bytes(&rec, 0, 1), None, "too short for a header");
    }

    #[test]
    fn sid_of_a_real_record_converts() {
        // SAFETY: LOCAL_SYSTEM is a complete, valid SID and outlives the call.
        let s =
            unsafe { crate::modern::sid_to_string(PSID(LOCAL_SYSTEM.as_ptr().cast_mut().cast())) };
        assert_eq!(s.as_deref(), Some("S-1-5-18"));
    }
}
