//! Data types shared by backends, the engine and the UI.

use std::fmt;

/// Identifies a log the user can open.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogId {
    /// A channel by its full name, e.g. `System` or `Microsoft-Windows-PowerShell/Operational`.
    Channel(String),
    /// A saved `.evtx` file.
    File(String),
}

impl LogId {
    pub fn name(&self) -> &str {
        match self {
            LogId::Channel(n) | LogId::File(n) => n,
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
