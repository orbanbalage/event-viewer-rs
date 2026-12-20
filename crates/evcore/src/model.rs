//! Data types shared by backends, the engine and the UI.

use std::fmt;

/// Identifies a log the user can open.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogId {
    /// A channel by its full name, e.g. `System` or `Microsoft-Windows-PowerShell/Operational`.
    Channel(String),
    /// A saved `.evtx`, `.evt` or `.etl` file.
    File(String),
    /// A custom view: a structured query (`<QueryList>` XML) that can span several logs.
    Query { name: String, xml: String },
}

impl LogId {
    pub fn name(&self) -> &str {
        match self {
            LogId::Channel(n) | LogId::File(n) => n,
            LogId::Query { name, .. } => name,
        }
    }

    /// The channel name or file path a single-log source reads, `None` for a multi-log query.
    pub fn path(&self) -> Option<&str> {
        match self {
            LogId::Channel(n) | LogId::File(n) => Some(n),
            LogId::Query { .. } => None,
        }
    }
}

impl fmt::Display for LogId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Event level, as shown in the Level column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    LogAlways,
    Critical,
    Error,
    Warning,
    Information,
    Verbose,
    /// Audit Success (Security log, keyword based).
    AuditSuccess,
    /// Audit Failure (Security log, keyword based).
    AuditFailure,
    Other(u8),
}

/// The levels the Filter dialog offers, in the built-in dialog's order.
pub const FILTER_LEVELS: &[(Level, &str)] = &[
    (Level::Critical, "Critical"),
    (Level::Warning, "Warning"),
    (Level::Verbose, "Verbose"),
    (Level::Error, "Error"),
    (Level::Information, "Information"),
];

/// Keyword bits the Security log uses instead of levels.
pub const KEYWORD_AUDIT_FAILURE: u64 = 0x0010_0000_0000_0000;
pub const KEYWORD_AUDIT_SUCCESS: u64 = 0x0020_0000_0000_0000;

impl Level {
    /// Maps the raw level and keywords the way the built-in viewer does.
    pub fn from_raw(level: u8, keywords: u64) -> Level {
        if keywords & KEYWORD_AUDIT_FAILURE != 0 {
            return Level::AuditFailure;
        }
        if keywords & KEYWORD_AUDIT_SUCCESS != 0 {
            return Level::AuditSuccess;
        }
        match level {
            0 => Level::Information, // LogAlways is shown as Information by the built-in viewer
            1 => Level::Critical,
            2 => Level::Error,
            3 => Level::Warning,
            4 => Level::Information,
            5 => Level::Verbose,
            n => Level::Other(n),
        }
    }

    /// Packs the level into one byte, for the index.
    pub fn to_byte(self) -> u8 {
        match self {
            Level::LogAlways => 0xF0,
            Level::Critical => 0xF1,
            Level::Error => 0xF2,
            Level::Warning => 0xF3,
            Level::Information => 0xF4,
            Level::Verbose => 0xF5,
            Level::AuditSuccess => 0xF6,
            Level::AuditFailure => 0xF7,
            Level::Other(n) => n.min(0xEF),
        }
    }

    pub fn from_byte(b: u8) -> Level {
        match b {
            0xF0 => Level::LogAlways,
            0xF1 => Level::Critical,
            0xF2 => Level::Error,
            0xF3 => Level::Warning,
            0xF4 => Level::Information,
            0xF5 => Level::Verbose,
            0xF6 => Level::AuditSuccess,
            0xF7 => Level::AuditFailure,
            n => Level::Other(n),
        }
    }

    /// Sort rank, most severe first.
    pub fn severity(self) -> u8 {
        match self {
            Level::Critical => 0,
            Level::Error => 1,
            Level::AuditFailure => 2,
            Level::Warning => 3,
            Level::Information | Level::LogAlways => 4,
            Level::AuditSuccess => 5,
            Level::Verbose => 6,
            Level::Other(n) => 7u8.saturating_add(n),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Level::LogAlways | Level::Information => "Information".into(),
            Level::Critical => "Critical".into(),
            Level::Error => "Error".into(),
            Level::Warning => "Warning".into(),
            Level::Verbose => "Verbose".into(),
            Level::AuditSuccess => "Audit Success".into(),
            Level::AuditFailure => "Audit Failure".into(),
            Level::Other(n) => format!("Level {n}"),
        }
    }
}

/// The cheap, always-available columns of one event.
#[derive(Clone, Debug, PartialEq)]
pub struct RowData {
    pub record_id: u64,
    /// Time created, as a Windows FILETIME (100 ns ticks since 1601-01-01 UTC).
    pub time_created: u64,
    pub level: Level,
    pub event_id: u32,
    pub provider: String,
    pub task: u16,
    pub opcode: u8,
    pub keywords: u64,
    pub computer: String,
    /// User SID as a string (`S-1-5-18`), if the event has one.
    pub user_sid: Option<String>,
    pub process_id: u32,
    pub thread_id: u32,
    /// The channel the event was logged to (`System`). Custom views mix events from several logs.
    pub channel: String,
    /// Backend-specific locator used to re-read this exact event (for formatting and details).
    pub locator: u64,
}

/// Text that needs publisher metadata, filled in lazily for visible rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Formatted {
    pub task_category: String,
    pub message: String,
    /// Account name for the event's user SID (`DOMAIN\\name`), empty if the event has no user.
    pub user: String,
    /// Opcode name (`Info`, `Start`), empty if the provider has none.
    pub opcode: String,
    /// Keyword names joined with commas (`Classic`, `Audit Success`).
    pub keywords: String,
}

/// The list columns, as offered by View > Add/Remove Columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Column {
    Level,
    DateTime,
    Source,
    EventId,
    TaskCategory,
    User,
    Opcode,
    Log,
    Computer,
    ProcessId,
    ThreadId,
    Keywords,
    RecordId,
}

impl Column {
    pub const ALL: [Column; 13] = [
        Column::Level,
        Column::DateTime,
        Column::Source,
        Column::EventId,
        Column::TaskCategory,
        Column::User,
        Column::Opcode,
        Column::Log,
        Column::Computer,
        Column::ProcessId,
        Column::ThreadId,
        Column::Keywords,
        Column::RecordId,
    ];

    /// The built-in viewer's default columns.
    pub const DEFAULT: [Column; 5] = [
        Column::Level,
        Column::DateTime,
        Column::Source,
        Column::EventId,
        Column::TaskCategory,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Column::Level => "Level",
            Column::DateTime => "Date and Time",
            Column::Source => "Source",
            Column::EventId => "Event ID",
            Column::TaskCategory => "Task Category",
            Column::User => "User",
            Column::Opcode => "Operational Code",
            Column::Log => "Log",
            Column::Computer => "Computer",
            Column::ProcessId => "Process ID",
            Column::ThreadId => "Thread ID",
            Column::Keywords => "Keywords",
            Column::RecordId => "Record ID",
        }
    }

    /// Stable short name, for the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Column::Level => "level",
            Column::DateTime => "date",
            Column::Source => "source",
            Column::EventId => "id",
            Column::TaskCategory => "task",
            Column::User => "user",
            Column::Opcode => "opcode",
            Column::Log => "log",
            Column::Computer => "computer",
            Column::ProcessId => "pid",
            Column::ThreadId => "tid",
            Column::Keywords => "keywords",
            Column::RecordId => "record",
        }
    }

    pub fn from_key(k: &str) -> Option<Column> {
        Column::ALL.into_iter().find(|c| c.key() == k)
    }

    pub fn default_width(self) -> i32 {
        match self {
            Column::Level => 110,
            Column::DateTime => 170,
            Column::Source => 220,
            Column::EventId | Column::ProcessId | Column::ThreadId => 80,
            Column::TaskCategory | Column::User => 160,
            Column::Opcode | Column::Keywords | Column::Computer | Column::Log => 140,
            Column::RecordId => 90,
        }
    }

    /// Whether the column's text needs publisher metadata (filled in by the formatter, not stored in the index).
    pub fn needs_format(self) -> bool {
        matches!(
            self,
            Column::TaskCategory | Column::User | Column::Opcode | Column::Keywords
        )
    }

    /// Text of a column that doesn't need formatting. `log` is shown when the row has no channel of its own.
    pub fn plain_text(self, row: &RowData, log: &str, time: &dyn Fn(u64) -> String) -> String {
        match self {
            Column::Level => row.level.label(),
            Column::DateTime => time(row.time_created),
            Column::Source => row.provider.clone(),
            Column::EventId => row.event_id.to_string(),
            Column::Log => {
                if row.channel.is_empty() {
                    log.to_string()
                } else {
                    row.channel.clone()
                }
            }
            Column::Computer => row.computer.clone(),
            Column::ProcessId => row.process_id.to_string(),
            Column::ThreadId => row.thread_id.to_string(),
            Column::RecordId => row.record_id.to_string(),
            Column::User => row.user_sid.clone().unwrap_or_else(|| "N/A".into()),
            Column::TaskCategory | Column::Opcode | Column::Keywords => String::new(),
        }
    }

    /// Text of a column that needs formatting.
    pub fn formatted_text(self, f: &Formatted) -> Option<&str> {
        match self {
            Column::TaskCategory => Some(&f.task_category),
            Column::User => Some(if f.user.is_empty() { "N/A" } else { &f.user }),
            Column::Opcode => Some(&f.opcode),
            Column::Keywords => Some(&f.keywords),
            _ => None,
        }
    }
}

/// One node of the log tree shown on the left.
#[derive(Clone, Debug, PartialEq)]
pub struct LogNode {
    pub label: String,
    /// `None` for folders.
    pub log: Option<LogId>,
    pub enabled: bool,
    pub children: Vec<LogNode>,
}

impl LogNode {
    pub fn folder(label: impl Into<String>) -> Self {
        LogNode {
            label: label.into(),
            log: None,
            enabled: true,
            children: Vec::new(),
        }
    }

    pub fn leaf(label: impl Into<String>, log: LogId, enabled: bool) -> Self {
        LogNode {
            label: label.into(),
            log: Some(log),
            enabled,
            children: Vec::new(),
        }
    }

    /// Finds or creates a child folder with this label.
    pub fn folder_mut(&mut self, label: &str) -> &mut LogNode {
        if let Some(i) = self
            .children
            .iter()
            .position(|c| c.log.is_none() && c.label == label)
        {
            return &mut self.children[i];
        }
        self.children.push(LogNode::folder(label));
        self.children.last_mut().unwrap()
    }

    /// Sorts folders before logs, each alphabetically, recursively.
    pub fn sort(&mut self) {
        self.children.sort_by(|a, b| {
            (a.log.is_some(), a.label.to_lowercase())
                .cmp(&(b.log.is_some(), b.label.to_lowercase()))
        });
        for c in &mut self.children {
            c.sort();
        }
    }
}

/// Channel names that appear under "Windows Logs", in display order.
pub const WINDOWS_LOGS: &[(&str, &str)] = &[
    ("Application", "Application"),
    ("Security", "Security"),
    ("Setup", "Setup"),
    ("System", "System"),
    ("ForwardedEvents", "Forwarded Events"),
];

/// Builds the "Applications and Services Logs" path for a channel name, the way the built-in viewer nests them.
///
/// `Microsoft-Windows-PowerShell/Operational` becomes `["Microsoft", "Windows", "PowerShell", "Operational"]`.
/// Names without `/` (classic logs like `Windows PowerShell`) stay as one segment.
pub fn channel_path(name: &str) -> Vec<String> {
    let (publisher, channel) = match name.split_once('/') {
        Some((p, c)) => (p, Some(c)),
        None => (name, None),
    };
    let mut parts: Vec<String> = if channel.is_some() && publisher.starts_with("Microsoft-Windows-")
    {
        let rest = &publisher["Microsoft-Windows-".len()..];
        vec!["Microsoft".into(), "Windows".into(), rest.into()]
    } else if channel.is_some() && publisher.starts_with("Microsoft-") {
        let rest = &publisher["Microsoft-".len()..];
        vec!["Microsoft".into(), rest.into()]
    } else {
        vec![publisher.into()]
    };
    if let Some(c) = channel {
        parts.push(c.into());
    }
    parts
}

/// Converts a FILETIME to (year, month, day, hour, minute, second) in UTC.
pub fn filetime_to_utc(ft: u64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = (ft / 10_000_000) as i64 - 11_644_473_600;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem % 3600 / 60) as u32,
        (rem % 60) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_paths_nest_like_builtin_viewer() {
        assert_eq!(
            channel_path("Microsoft-Windows-PowerShell/Operational"),
            ["Microsoft", "Windows", "PowerShell", "Operational"]
        );
        assert_eq!(
            channel_path("Microsoft-Client-Licensing-Platform/Admin"),
            ["Microsoft", "Client-Licensing-Platform", "Admin"]
        );
        assert_eq!(channel_path("Windows PowerShell"), ["Windows PowerShell"]);
        assert_eq!(
            channel_path("OpenSSH/Operational"),
            ["OpenSSH", "Operational"]
        );
    }

    #[test]
    fn levels_map_like_builtin_viewer() {
        assert_eq!(Level::from_raw(0, 0), Level::Information);
        assert_eq!(Level::from_raw(2, 0), Level::Error);
        assert_eq!(
            Level::from_raw(0, KEYWORD_AUDIT_SUCCESS),
            Level::AuditSuccess
        );
        assert_eq!(
            Level::from_raw(0, KEYWORD_AUDIT_FAILURE | 0x8000),
            Level::AuditFailure
        );
    }

    #[test]
    fn filetime_converts() {
        // 2024-02-29 12:34:56 UTC
        let ft = (1_709_210_096 + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime_to_utc(ft), (2024, 2, 29, 12, 34, 56));
    }

    #[test]
    fn tree_sorts_folders_first() {
        let mut root = LogNode::folder("root");
        root.children
            .push(LogNode::leaf("b", LogId::Channel("b".into()), true));
        root.folder_mut("Z");
        root.folder_mut("A");
        root.sort();
        let labels: Vec<_> = root.children.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["A", "Z", "b"]);
    }
}
