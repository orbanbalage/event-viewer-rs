//! The background event index: the fixed fields of every event in the open log, in a compact table.
//!
//! Browsing stays lazy (pages read around what's on screen). The index is filled behind it, a batch at a time, so
//! that filtering, sorting by any column and finding can look at every event in memory. Strings that repeat
//! (provider, computer, user SID, channel) are stored once and referenced by number.

use crate::backend::RecordKey;
use crate::model::{Level, RowData};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Most events indexed for one log (about 320 MB). Past this, filters and sorts cover the newest events only.
pub const MAX_ENTRIES: usize = 5_000_000;

/// One indexed event. 64 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub time: u64,
    pub record_id: u64,
    pub keywords: u64,
    /// The backend's locator, to re-read the full event for formatting and details.
    pub locator: u64,
    pub event_id: u32,
    pub provider: u32,
    pub computer: u32,
    /// Interned SID string; 0 = no user.
    pub user: u32,
    pub process_id: u32,
    pub thread_id: u32,
    pub channel: u16,
    pub task: u16,
    pub opcode: u8,
    /// `Level::to_byte`.
    pub level: u8,
}

impl Entry {
    pub fn level(&self) -> Level {
        Level::from_byte(self.level)
    }
}

/// Stores each distinct string once. Id 0 is always the empty string.
#[derive(Debug)]
pub struct Interner {
    ids: HashMap<Arc<str>, u32>,
    strings: Vec<Arc<str>>,
}

impl Default for Interner {
    fn default() -> Self {
        let empty: Arc<str> = Arc::from("");
        Interner {
            ids: HashMap::from([(empty.clone(), 0)]),
            strings: vec![empty],
        }
    }
}

impl Interner {
    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.ids.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        let s: Arc<str> = Arc::from(s);
        self.strings.push(s.clone());
        self.ids.insert(s, id);
        id
    }

    pub fn get(&self, id: u32) -> &str {
        self.strings.get(id as usize).map(|s| &**s).unwrap_or("")
    }

    pub fn len(&self) -> usize {
        self.strings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.strings.len() <= 1
    }

    /// Ids of every string for which `pred` is true.
    pub fn ids_where(&self, mut pred: impl FnMut(&str) -> bool) -> Vec<u32> {
        (0..self.strings.len() as u32)
            .filter(|&i| pred(self.get(i)))
            .collect()
    }
}

#[derive(Debug, Default)]
pub struct Index {
    pub entries: Vec<Entry>,
    pub strings: Interner,
    /// True once every event (up to `MAX_ENTRIES`) is in.
    pub complete: bool,
    /// True if the log had more than `MAX_ENTRIES` events.
    pub capped: bool,
    by_record: OnceLock<HashMap<u64, u32>>,
}

impl Index {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds rows; returns false once the index is full.
    pub fn push(&mut self, rows: &[RowData]) -> bool {
        for row in rows {
            if self.entries.len() >= MAX_ENTRIES {
                self.capped = true;
                return false;
            }
            let entry = Entry {
                time: row.time_created,
                record_id: row.record_id,
                keywords: row.keywords,
                locator: row.locator,
                event_id: row.event_id,
                provider: self.strings.intern(&row.provider),
                computer: self.strings.intern(&row.computer),
                user: row
                    .user_sid
                    .as_deref()
                    .map(|s| self.strings.intern(s))
                    .unwrap_or(0),
                process_id: row.process_id,
                thread_id: row.thread_id,
                channel: self.strings.intern(&row.channel).min(u16::MAX as u32) as u16,
                task: row.task,
                opcode: row.opcode,
                level: row.level.to_byte(),
            };
            self.entries.push(entry);
        }
        true
    }

    /// Appends another index's entries (built by a parallel reader), re-numbering its strings.
    pub fn append(&mut self, other: Index) {
        let map: Vec<u32> = (0..other.strings.len() as u32)
            .map(|i| self.strings.intern(other.strings.get(i)))
            .collect();
        let m = |id: u32| map.get(id as usize).copied().unwrap_or(0);
        for e in other.entries {
            if self.entries.len() >= MAX_ENTRIES {
                self.capped = true;
                return;
            }
            self.entries.push(Entry {
                provider: m(e.provider),
                computer: m(e.computer),
                user: m(e.user),
                channel: m(e.channel as u32).min(u16::MAX as u32) as u16,
                ..e
            });
        }
        self.capped |= other.capped;
    }

    pub fn str(&self, id: u32) -> &str {
        self.strings.get(id)
    }

    /// The full row for entry `i`.
    pub fn row(&self, i: usize) -> Option<RowData> {
        let e = self.entries.get(i)?;
        Some(RowData {
            record_id: e.record_id,
            time_created: e.time,
            level: e.level(),
            event_id: e.event_id,
            provider: self.str(e.provider).to_string(),
            task: e.task,
            opcode: e.opcode,
            keywords: e.keywords,
            computer: self.str(e.computer).to_string(),
            user_sid: (e.user != 0).then(|| self.str(e.user).to_string()),
            process_id: e.process_id,
            thread_id: e.thread_id,
            channel: self.str(e.channel as u32).to_string(),
            locator: e.locator,
        })
    }

    /// Marks the entries that `records` names.
    pub fn mark(&self, records: &[RecordKey]) -> Vec<bool> {
        let mut keep = vec![false; self.len()];
        // Only views over several logs name channels; this map is built for them alone.
        let mut by_channel: Option<HashMap<(&str, u64), u32>> = None;
        for r in records {
            let found = match &r.channel {
                None => self.entry_of_record(r.record_id),
                Some(channel) => by_channel
                    .get_or_insert_with(|| {
                        self.entries
                            .iter()
                            .enumerate()
                            .map(|(i, e)| ((self.str(e.channel as u32), e.record_id), i as u32))
                            .collect()
                    })
                    .get(&(&**channel, r.record_id))
                    .copied(),
            };
            if let Some(i) = found {
                keep[i as usize] = true;
            }
        }
        keep
    }

    /// Finds the entry with this record ID. Logs read newest first have falling record IDs, so this is a binary
    /// search; anything else falls back to a map built on first use.
    pub fn entry_of_record(&self, record_id: u64) -> Option<u32> {
        let found = self
            .entries
            .binary_search_by(|e| record_id.cmp(&e.record_id))
            .ok()
            .map(|i| i as u32);
        if let Some(i) = found
            && self.entries[i as usize].record_id == record_id
        {
            return Some(i);
        }
        let map = self.by_record.get_or_init(|| {
            self.entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.record_id, i as u32))
                .collect()
        });
        map.get(&record_id).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::fake_row;

    #[test]
    fn entries_are_small() {
        assert_eq!(std::mem::size_of::<Entry>(), 64);
    }

    #[test]
    fn rows_round_trip() {
        let mut ix = Index::default();
        let rows: Vec<_> = (0..100).map(fake_row).collect();
        ix.push(&rows);
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(ix.row(i).as_ref(), Some(r));
        }
        // 7 providers, one computer, one channel, one SID, plus the empty string.
        assert_eq!(ix.strings.len(), 1 + 7 + 1 + 1 + 1);
    }

    #[test]
    fn finds_records_in_either_order() {
        let mut ix = Index::default();
        let rows: Vec<_> = (0..50).map(fake_row).collect();
        ix.push(&rows);
        assert_eq!(ix.entry_of_record(fake_row(17).record_id), Some(17));
        let mut shuffled = Index::default();
        let mut rows = rows;
        rows.swap(3, 40);
        shuffled.push(&rows);
        assert_eq!(shuffled.entry_of_record(fake_row(3).record_id), Some(40));
        assert_eq!(shuffled.entry_of_record(1), None);
    }
}
