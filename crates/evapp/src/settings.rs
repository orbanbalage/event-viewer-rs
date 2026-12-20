//! Settings kept between runs, in `%APPDATA%\event-viewer-rs\settings.ini` (plain `key=value` lines).

use evcore::Column;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub fn app_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("event-viewer-rs")
}

/// Where our custom views are saved (one `<ViewerConfig>` file each, like the built-in viewer).
pub fn views_dir() -> PathBuf {
    app_dir().join("Views")
}

/// Where the built-in viewer keeps custom views. Listed too, read-only.
pub fn builtin_views_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join(r"Microsoft\Event Viewer\Views")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Visible columns, in display order.
    pub columns: Vec<Column>,
    /// Column widths at 96 DPI, by column.
    pub widths: BTreeMap<&'static str, i32>,
    /// 0 = General, 1 = Friendly, 2 = XML.
    pub detail_mode: u8,
    pub all_logs: bool,
    pub saved_logs: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            columns: Column::DEFAULT.to_vec(),
            widths: BTreeMap::new(),
            detail_mode: 0,
            all_logs: false,
            saved_logs: Vec::new(),
        }
    }
}

impl Settings {
    pub fn width(&self, c: Column) -> i32 {
        self.widths
            .get(c.key())
            .copied()
            .unwrap_or_else(|| c.default_width())
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "columns" => {
                    let cols: Vec<Column> = v.split(',').filter_map(Column::from_key).collect();
                    if !cols.is_empty() {
                        s.columns = cols;
                    }
                }
                "detail_mode" => s.detail_mode = v.parse().unwrap_or(0).min(2),
                "all_logs" => s.all_logs = v == "1",
                "saved_log" => s.saved_logs.push(v.to_string()),
                _ => {
                    if let Some(col) = k.strip_prefix("width.").and_then(Column::from_key)
                        && let Ok(w) = v.parse::<i32>()
                    {
                        s.widths.insert(col.key(), w.clamp(20, 2000));
                    }
                }
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let mut out = format!(
            "columns={}\r\ndetail_mode={}\r\nall_logs={}\r\n",
            self.columns
                .iter()
                .map(|c| c.key())
                .collect::<Vec<_>>()
                .join(","),
            self.detail_mode,
            self.all_logs as u8
        );
        for (k, w) in &self.widths {
            out.push_str(&format!("width.{k}={w}\r\n"));
        }
        for p in &self.saved_logs {
            out.push_str(&format!("saved_log={p}\r\n"));
        }
        out
    }

    pub fn load() -> Settings {
        std::fs::read_to_string(app_dir().join("settings.ini"))
            .map(|t| Settings::parse(&t))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let dir = app_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("settings.ini"), self.to_text());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut s = Settings {
            columns: vec![Column::EventId, Column::Level, Column::RecordId],
            detail_mode: 2,
            all_logs: true,
            saved_logs: vec![r"C:\logs\a=b.evtx".into()],
            ..Default::default()
        };
        s.widths.insert(Column::EventId.key(), 99);
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse("junk\ncolumns=nope"), Settings::default());
    }
}
