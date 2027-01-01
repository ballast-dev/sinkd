//! Unsynced edit times. Removed after a successful sync of that path.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::clock::Clock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditStamp {
    pub boot_id: String,
    pub boot_ms: u64,
    pub wall_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditJournal {
    pub edits: BTreeMap<String, EditStamp>,
}

impl EditJournal {
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        postcard::from_bytes(&bytes).unwrap_or_default()
    }

    pub fn store(&self, path: &Path) -> Result<(), String> {
        let bytes = postcard::to_allocvec(self).map_err(|e| e.to_string())?;
        sinkd_core::atomic_write(path, &bytes)
    }

    pub fn note(&mut self, path: &str, clock: &dyn Clock) {
        self.note_seen(path, clock, clock.wall_ms(), clock.wall_ms());
    }

    /// Record the first sighting of an unsynced edit. A file whose mtime is
    /// already old was written while this process was down, so age follows mtime.
    pub fn note_seen(&mut self, path: &str, clock: &dyn Clock, mtime_ms: i64, ctime_ms: i64) {
        self.edits.entry(path.to_string()).or_insert_with(|| {
            let now = clock.wall_ms();
            let file_ms = mtime_ms.max(ctime_ms);
            if file_ms > 0 && now.saturating_sub(file_ms) > 2_000 {
                let age = u64::try_from(now.saturating_sub(file_ms)).unwrap_or(0);
                EditStamp {
                    boot_id: clock.boot_id(),
                    boot_ms: clock.boot_ms().saturating_sub(age),
                    wall_ms: file_ms,
                }
            } else {
                EditStamp {
                    boot_id: clock.boot_id(),
                    boot_ms: clock.boot_ms(),
                    wall_ms: now,
                }
            }
        });
    }

    pub fn clear(&mut self, path: &str) {
        self.edits.remove(path);
    }

    #[must_use]
    pub fn get(&self, path: &str) -> Option<&EditStamp> {
        self.edits.get(path)
    }
}

#[must_use]
pub fn journal_path(state: &Path, anchor_key: &str) -> PathBuf {
    state.join("journal").join(anchor_key)
}

/// Hub commit journal: rename list written before live files move.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitJournal {
    pub anchor_key: String,
    pub head: u64,
    pub writer: String,
    pub ops: Vec<CommitOp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitOp {
    pub path: String,
    pub staged: Option<String>,
    pub delete: bool,
}

impl CommitJournal {
    pub fn load(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        postcard::from_bytes(&bytes).ok()
    }

    pub fn store(&self, path: &Path) -> Result<(), String> {
        let bytes = postcard::to_allocvec(self).map_err(|e| e.to_string())?;
        sinkd_core::atomic_write(path, &bytes)
    }

    pub fn clear(path: &Path) {
        let _ = fs::remove_file(path);
    }
}

#[must_use]
pub fn commit_journal_path(state: &Path, anchor_key: &str) -> PathBuf {
    state.join("commit").join(anchor_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FrozenClock;

    #[test]
    fn first_note_wins_and_clear_removes() {
        let clock = FrozenClock {
            boot_id: "b".into(),
            boot_ms: 10,
            wall_ms: 20,
        };
        let mut journal = EditJournal::default();
        journal.note("a.txt", &clock);
        journal.note("a.txt", &clock);
        assert_eq!(journal.edits.len(), 1);
        journal.clear("a.txt");
        assert!(journal.edits.is_empty());
    }

    #[test]
    fn old_mtime_keeps_the_offline_edit_age() {
        let clock = FrozenClock {
            boot_id: "b".into(),
            boot_ms: 10_000,
            wall_ms: 20_000,
        };
        let mut journal = EditJournal::default();
        journal.note_seen("a.txt", &clock, 12_000, 12_000);
        let stamp = journal.get("a.txt").unwrap();
        assert_eq!(stamp.wall_ms, 12_000);
        assert_eq!(stamp.boot_ms, 2_000);
    }

    #[test]
    fn commit_journal_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("commit");
        let journal = CommitJournal {
            anchor_key: "tony/sync".into(),
            head: 3,
            writer: "abc".into(),
            ops: vec![CommitOp {
                path: "a.txt".into(),
                staged: Some("stage/a.txt".into()),
                delete: false,
            }],
        };
        journal.store(&path).unwrap();
        assert_eq!(CommitJournal::load(&path).unwrap(), journal);
        CommitJournal::clear(&path);
        assert!(CommitJournal::load(&path).is_none());
    }
}
