//! The interface every event source implements.
//!
//! Backends are called only from engine worker threads, never from the UI thread.

use crate::model::{Formatted, LogId, LogNode, RowData};
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// Win32 error code, if there is one.
    pub code: Option<u32>,
    pub message: String,
}

/// What Windows calls an error code, like "The parameter is incorrect."
fn system_text(code: u32) -> Option<String> {
    let text = std::io::Error::from_raw_os_error(code as i32).to_string();
    let text = text.split(" (os error").next()?.trim();
    let known =
        !text.is_empty() && !text.starts_with("Unknown error") && !text.starts_with("OS Error");
    known.then(|| format!("{}.", text.trim_end_matches('.')))
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Error {
            code: None,
            message: message.into(),
        }
    }

    pub fn win32(code: u32, context: &str) -> Self {
        let message = match code {
            5 => format!("{context}: access denied. This log may need administrator rights."),
            2 | 15007 => format!("{context}: the log was not found."),
            _ => match system_text(code) {
                Some(text) => format!("{context}: {text}"),
                None => format!("{context}: Windows error {code}."),
            },
        };
        Error {
            code: Some(code),
            message,
        }
    }

    pub fn is_access_denied(&self) -> bool {
        self.code == Some(5)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// A source of event logs.
pub trait Backend: Send + Sync {
    /// Short name shown in the status bar, e.g. "Modern" or "Classic".
    fn name(&self) -> &'static str;

    /// Whether this backend can open the log. The engine falls back to another backend if not.
    fn supports(&self, log: &LogId) -> bool;

    /// Opens a log. Must be cheap: no reading of events beyond what's needed to know the count.
    fn open(&self, log: &LogId) -> Result<Box<dyn OpenLog>>;

    /// Lists the logs for the tree. May be slow; called on a worker thread.
    fn enumerate(&self) -> Result<LogNode>;
}

/// An opened log. Rows are addressed by position, 0 = newest.
/// Identifies an event. Record IDs are unique within a channel, so a view over several logs needs both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordKey {
    /// `None` when the open log is a single log, where the ID is enough.
    pub channel: Option<Arc<str>>,
    pub record_id: u64,
}

pub trait OpenLog: Send + Sync {
    /// Number of events, if the log can tell us without reading them all.
    /// `None` means the engine must stream pages until `read_page` returns fewer rows than asked.
    fn count(&self) -> Option<u64>;

    /// Reads `len` rows starting at position `first`. Returns fewer at the end of the log.
    fn read_page(&self, first: u64, len: u32) -> Result<Vec<RowData>>;

    /// Task category and message text for one row.
    fn format(&self, row: &RowData) -> Result<Formatted>;

    /// The event as XML, for the Details tab.
    fn details_xml(&self, row: &RowData) -> Result<String>;

    /// Re-reads the count after the log changed. Default: unchanged.
    fn refresh_count(&self) -> Option<u64> {
        self.count()
    }

    /// Whether a row's `locator` is its position in this reader (so a second reader of the same log, opened a
    /// moment later, may need its locators shifted). False for locators like record numbers.
    fn locator_is_position(&self) -> bool {
        true
    }

    /// Whether `read_page` can start at any position. If not (Analytic and Debug logs, `.etl` files, custom views),
    /// the engine reads it once from the start, in order, and shows rows from its index.
    fn seekable(&self) -> bool {
        self.count().is_some()
    }

    /// The events that match an XPath expression or a `<QueryList>`, for a filter typed as XML. May include events
    /// that are not in this log or view.
    fn matching_records(&self, query: &str) -> Result<Vec<RecordKey>> {
        let _ = query;
        Err(Error::new("This log can't be filtered with an XML query."))
    }

    /// Saves the events that match `query` (all events if `None`) to an `.evtx` file.
    fn export_evtx(&self, query: Option<&str>, target: &str) -> Result<()> {
        let _ = (query, target);
        Err(Error::new("This log can't be saved as .evtx."))
    }
}
