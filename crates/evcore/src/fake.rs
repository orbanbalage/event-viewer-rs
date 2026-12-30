//! A deterministic in-memory backend for tests and for running the UI without real logs.

use crate::backend::{Backend, Error, OpenLog, RecordKey, Result};
use crate::model::{Formatted, Level, LogId, LogNode, RowData};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub struct FakeBackend {
    pub rows: u64,
    /// Whether opened logs report a count up front (like Admin/Operational channels) or must be streamed.
    pub counted: bool,
    pub page_delay: Duration,
    pub pages_read: Arc<AtomicUsize>,
}

impl FakeBackend {
    pub fn new(rows: u64) -> Self {
        FakeBackend {
            rows,
            counted: true,
            page_delay: Duration::ZERO,
            pages_read: Arc::default(),
        }
    }
}

pub fn fake_row(i: u64) -> RowData {
    RowData {
        record_id: 100_000_000u64.wrapping_sub(i),
        time_created: 133_000_000_000_000_000u64.wrapping_sub(i.wrapping_mul(10_000_000)),
        level: Level::from_raw((i % 4 + 1) as u8, 0),
        event_id: (i % 9000) as u32,
        provider: format!("Provider{}", i % 7),
        task: (i % 3) as u16,
        opcode: 0,
        keywords: 0,
        computer: "TESTPC".into(),
        user_sid: i.is_multiple_of(5).then(|| "S-1-5-18".to_string()),
        process_id: (i % 13) as u32,
        thread_id: (i % 17) as u32,
        channel: "Application".into(),
        locator: i,
    }
}

struct FakeLog {
    rows: u64,
    counted: bool,
    delay: Duration,
    pages_read: Arc<AtomicUsize>,
    /// A custom view: rows alternate between two channels that use the same record IDs.
    multi: bool,
}

impl FakeLog {
    fn row(&self, i: u64) -> RowData {
        let mut row = fake_row(i);
        if self.multi {
            row.channel = ["Application", "System"][(i % 2) as usize].into();
            row.record_id = 100_000_000 - i / 2;
        }
        row
    }
}

impl Backend for FakeBackend {
    fn name(&self) -> &'static str {
        "Fake"
    }
    fn supports(&self, _log: &LogId) -> bool {
        true
    }
    fn open(&self, log: &LogId) -> Result<Box<dyn OpenLog>> {
        if log.name() == "Denied" {
            return Err(Error::win32(5, "Opening Denied"));
        }
        Ok(Box::new(FakeLog {
            rows: self.rows,
            counted: self.counted,
            delay: self.page_delay,
            pages_read: self.pages_read.clone(),
            multi: matches!(log, LogId::Query { .. }),
        }))
    }
    fn enumerate(&self) -> Result<LogNode> {
        let mut root = LogNode::folder("Event Viewer");
        let win = root.folder_mut("Windows Logs");
        win.children.push(LogNode::leaf(
            "Application",
            LogId::Channel("Application".into()),
            true,
        ));
        root.sort();
        Ok(root)
    }
}

impl OpenLog for FakeLog {
    fn count(&self) -> Option<u64> {
        self.counted.then_some(self.rows)
    }
    fn read_page(&self, first: u64, len: u32) -> Result<Vec<RowData>> {
        std::thread::sleep(self.delay);
        self.pages_read.fetch_add(1, Ordering::SeqCst);
        let end = (first + len as u64).min(self.rows);
        Ok((first..end).map(|i| self.row(i)).collect())
    }
    fn format(&self, row: &RowData) -> Result<Formatted> {
        Ok(Formatted {
            task_category: format!("Task {}", row.task),
            message: format!("Event {}", row.event_id),
            user: row
                .user_sid
                .as_ref()
                .map(|_| "NT AUTHORITY\\SYSTEM".to_string())
                .unwrap_or_default(),
            opcode: "Info".into(),
            keywords: "Classic".into(),
        })
    }
    /// Understands only `EventID=N`, enough for tests.
    fn matching_records(&self, query: &str) -> Result<Vec<RecordKey>> {
        let id: u32 = query
            .split("EventID=")
            .nth(1)
            .and_then(|r| {
                r.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .ok()
            })
            .ok_or_else(|| Error::new("The fake backend only understands EventID=N."))?;
        Ok((0..self.rows)
            .map(|i| self.row(i))
            .filter(|r| r.event_id == id)
            .map(|r| RecordKey {
                channel: self.multi.then(|| r.channel.as_str().into()),
                record_id: r.record_id,
            })
            .collect())
    }

    fn export_evtx(&self, query: Option<&str>, target: &str) -> Result<()> {
        std::fs::write(target, query.unwrap_or("*")).map_err(|e| Error::new(e.to_string()))
    }

    fn details_xml(&self, row: &RowData) -> Result<String> {
        Ok(format!(
            "<Event><System><EventRecordID>{}</EventRecordID></System></Event>",
            row.record_id
        ))
    }
}
