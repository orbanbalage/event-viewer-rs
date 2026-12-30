//! The Overview page's numbers: how many events of each kind were logged in the last hour, 24 hours and 7 days.

use crate::filter::{Filter, Logged};
use crate::model::{FILTER_LEVELS, Level, RowData};
use std::collections::HashMap;

/// One hour as a FILETIME difference.
const HOUR: u64 = 3600 * 10_000_000;
/// How far back the summary looks, in hours.
pub const SUMMARY_HOURS: u32 = 7 * 24;

/// Events in the last hour, 24 hours and 7 days. Each includes the one before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub hour: u64,
    pub day: u64,
    pub week: u64,
}

impl Counts {
    fn add(&mut self, other: Counts) {
        self.hour += other.hour;
        self.day += other.day;
        self.week += other.week;
    }
}

/// Events that share a level, ID, source and log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kind {
    pub level: Level,
    pub event_id: u32,
    pub provider: String,
    pub channel: String,
    pub counts: Counts,
}

impl Kind {
    /// The filter that shows these events in their log.
    pub fn filter(&self) -> Filter {
        Filter {
            logged: Logged::LastHours(SUMMARY_HOURS),
            // Audit events have no level to filter by.
            levels: FILTER_LEVELS
                .iter()
                .filter(|(l, _)| *l == self.level)
                .map(|(l, _)| *l)
                .collect(),
            sources: vec![self.provider.clone()],
            event_ids: self.event_id.to_string(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelSummary {
    pub level: Level,
    pub counts: Counts,
    /// Most frequent first.
    pub kinds: Vec<Kind>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Most severe first. The usual levels are always there, even with no events.
    pub levels: Vec<LevelSummary>,
    /// Logs that could not be read, usually for lack of administrator rights.
    pub unreadable: Vec<String>,
}

fn severity(level: Level) -> u32 {
    match level {
        Level::Critical => 0,
        Level::Error => 1,
        Level::Warning => 2,
        Level::Information | Level::LogAlways => 3,
        Level::AuditFailure => 4,
        Level::AuditSuccess => 5,
        Level::Verbose => 6,
        Level::Other(n) => 7 + n as u32,
    }
}

/// Counts events as they are read.
pub struct Counter {
    now: u64,
    kinds: HashMap<(u8, u32, String, String), Counts>,
}

impl Counter {
    /// `now` is a FILETIME.
    pub fn new(now: u64) -> Self {
        Counter {
            now,
            kinds: HashMap::new(),
        }
    }

    /// Counts the event if it is recent enough, and says whether it was.
    pub fn add(&mut self, row: &RowData) -> bool {
        // An event stamped after `now` (logged while counting, or a clock change) counts as brand new.
        let age = self.now.saturating_sub(row.time_created);
        if age > SUMMARY_HOURS as u64 * HOUR {
            return false;
        }
        let key = (
            row.level.to_byte(),
            row.event_id,
            row.provider.clone(),
            row.channel.clone(),
        );
        self.kinds.entry(key).or_default().add(Counts {
            hour: (age <= HOUR) as u64,
            day: (age <= 24 * HOUR) as u64,
            week: 1,
        });
        true
    }

    pub fn finish(self, unreadable: Vec<String>) -> Summary {
        let mut levels: Vec<LevelSummary> = [
            Level::Critical,
            Level::Error,
            Level::Warning,
            Level::Information,
            Level::AuditFailure,
            Level::AuditSuccess,
        ]
        .into_iter()
        .map(|level| LevelSummary {
            level,
            counts: Counts::default(),
            kinds: Vec::new(),
        })
        .collect();
        for ((level, event_id, provider, channel), counts) in self.kinds {
            let level = Level::from_byte(level);
            let at = match levels.iter().position(|l| l.level == level) {
                Some(i) => i,
                None => {
                    levels.push(LevelSummary {
                        level,
                        counts: Counts::default(),
                        kinds: Vec::new(),
                    });
                    levels.len() - 1
                }
            };
            levels[at].counts.add(counts);
            levels[at].kinds.push(Kind {
                level,
                event_id,
                provider,
                channel,
                counts,
            });
        }
        levels.sort_by_key(|l| severity(l.level));
        for l in &mut levels {
            l.kinds.sort_by(|a, b| {
                (b.counts.week, &a.channel, &a.provider, a.event_id).cmp(&(
                    a.counts.week,
                    &b.channel,
                    &b.provider,
                    b.event_id,
                ))
            });
        }
        Summary { levels, unreadable }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::fake_row;

    const NOW: u64 = 133_000_000_000_000_000;

    fn row(hours_ago: u64, level: Level, event_id: u32) -> RowData {
        RowData {
            time_created: NOW - hours_ago * HOUR,
            level,
            event_id,
            provider: "P".into(),
            ..fake_row(0)
        }
    }

    #[test]
    fn counts_by_age_and_level() {
        let mut c = Counter::new(NOW);
        for r in [
            row(0, Level::Error, 7),
            row(2, Level::Error, 7),
            row(30, Level::Error, 7),
            row(30, Level::Error, 8),
            row(100, Level::Warning, 7),
        ] {
            assert!(c.add(&r));
        }
        assert!(!c.add(&row(169, Level::Critical, 1)), "older than 7 days");
        let mut future = row(0, Level::Verbose, 1);
        future.time_created = NOW + HOUR;
        assert!(c.add(&future));
        let s = c.finish(Vec::new());
        let names: Vec<String> = s.levels.iter().map(|l| l.level.label()).collect();
        assert_eq!(
            names,
            [
                "Critical",
                "Error",
                "Warning",
                "Information",
                "Audit Failure",
                "Audit Success",
                "Verbose"
            ]
        );
        assert_eq!(s.levels[0].counts, Counts::default());
        let errors = &s.levels[1];
        assert_eq!(
            errors.counts,
            Counts {
                hour: 1,
                day: 2,
                week: 4
            }
        );
        assert_eq!(errors.kinds[0].event_id, 7);
        assert_eq!(errors.kinds[0].counts.week, 3);
        assert_eq!(s.levels[6].counts.hour, 1);
    }

    #[test]
    fn a_kinds_filter_names_its_source_id_and_level() {
        let mut c = Counter::new(NOW);
        c.add(&row(1, Level::Error, 7));
        c.add(&row(1, Level::AuditFailure, 4625));
        let s = c.finish(Vec::new());
        let f = s.levels[1].kinds[0].filter();
        assert_eq!(f.levels, [Level::Error]);
        assert_eq!(f.sources, ["P"]);
        assert_eq!(f.event_ids, "7");
        assert!(f.validate().is_ok());
        assert!(s.levels[4].kinds[0].filter().levels.is_empty());
    }
}
