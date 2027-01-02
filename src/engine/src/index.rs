//! Durable path index. Stat key decides when to rehash.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::entry::{entry_from_path, Entry};
use crate::path::safe_rel;

const RECENT_MS: i64 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatKey {
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub inode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Indexed {
    pub entry: Entry,
    pub stat: StatKey,
    pub rehash: bool,
    pub mtime_ms: i64,
    pub ctime_ms: i64,
    #[serde(default)]
    pub edit_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub files: BTreeMap<String, Indexed>,
}

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub skipped_non_utf8: Vec<PathBuf>,
    pub hashed: usize,
}

impl Index {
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

    #[must_use]
    pub fn entries(&self) -> BTreeMap<String, Entry> {
        self.files
            .iter()
            .map(|(path, item)| (path.clone(), item.entry.clone()))
            .collect()
    }
}

#[must_use]
pub fn index_path(state: &Path, anchor_key: &str) -> PathBuf {
    state.join("index").join(anchor_key)
}

pub fn scan(
    root: &Path,
    previous: &Index,
    rules: &sinkd_core::Rules,
    now_ms: i64,
) -> (Index, ScanReport) {
    let mut next = Index::default();
    let mut report = ScanReport::default();
    walk(root, root, previous, rules, now_ms, &mut next, &mut report);
    (next, report)
}

fn walk(
    root: &Path,
    dir: &Path,
    previous: &Index,
    rules: &sinkd_core::Rules,
    now_ms: i64,
    next: &mut Index,
    report: &mut ScanReport,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            report.skipped_non_utf8.push(entry.path());
            continue;
        };
        if name == ".sinkd" || name.contains(".sinkd-conflict-") {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if safe_rel(&rel).is_err() {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if rules.ignored(&rel, true) && !rules.descend(&rel) {
                continue;
            }
            if let Ok(item) = index_one(&path, previous.files.get(&rel), now_ms, report) {
                next.files.insert(rel.clone(), item);
            }
            walk(root, &path, previous, rules, now_ms, next, report);
            continue;
        }
        if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        if rules.ignored(&rel, false) {
            continue;
        }
        if let Ok(item) = index_one(&path, previous.files.get(&rel), now_ms, report) {
            next.files.insert(rel, item);
        }
    }
}

fn index_one(
    path: &Path,
    previous: Option<&Indexed>,
    now_ms: i64,
    report: &mut ScanReport,
) -> Result<Indexed, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    let stat = stat_key(&meta);
    let mtime_ms = ns_to_ms(stat.mtime_ns);
    let ctime_ms = ns_to_ms(stat.ctime_ns);
    let recent = (now_ms - mtime_ms).abs() <= RECENT_MS || (now_ms - ctime_ms).abs() <= RECENT_MS;
    let reuse = previous.is_some_and(|old| old.stat == stat && !old.rehash);
    let entry = if reuse {
        previous.expect("reuse").entry.clone()
    } else {
        report.hashed += 1;
        entry_from_path(path).map_err(|e| e.to_string())?
    };
    let edit_ms = previous
        .filter(|old| old.entry.hash == entry.hash && old.edit_ms != 0)
        .map_or(mtime_ms, |old| old.edit_ms);
    Ok(Indexed {
        entry,
        stat,
        rehash: recent,
        mtime_ms,
        ctime_ms,
        edit_ms,
    })
}

fn stat_key(meta: &fs::Metadata) -> StatKey {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        StatKey {
            size: meta.len(),
            mtime_ns,
            ctime_ns: meta.ctime().saturating_mul(1_000_000_000) + meta.ctime_nsec(),
            inode: meta.ino(),
        }
    }
    #[cfg(not(unix))]
    {
        StatKey {
            size: meta.len(),
            mtime_ns,
            ctime_ns: mtime_ns,
            inode: 0,
        }
    }
}

fn ns_to_ms(ns: i64) -> i64 {
    ns / 1_000_000
}

/// Paths whose content hash changed, plus deletions.
#[must_use]
pub fn changed(previous: &Index, now: &Index) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (path, item) in &now.files {
        match previous.files.get(path) {
            Some(old) if old.entry.same_content(&item.entry) => {}
            _ => {
                out.insert(path.clone());
            }
        }
    }
    for path in previous.files.keys() {
        if !now.files.contains_key(path) {
            out.insert(path.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn same_stat_reuses_hash_unless_recent() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.txt");
        fs::write(&path, b"one").unwrap();
        let rules = sinkd_core::Rules::default();
        let now = crate::clock::wall_ms_now();
        let (first, report) = scan(tmp.path(), &Index::default(), &rules, now);
        assert_eq!(report.hashed, 1);
        // The first scan marks a just-written file for one more hash.
        let (second, _) = scan(tmp.path(), &first, &rules, now + 10_000);
        let (third, report) = scan(tmp.path(), &second, &rules, now + 20_000);
        assert_eq!(report.hashed, 0);
        assert_eq!(second.files["a.txt"].entry, third.files["a.txt"].entry);
    }

    #[test]
    fn recent_file_is_rehashed_next_scan() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.txt"), b"one").unwrap();
        let rules = sinkd_core::Rules::default();
        let now = crate::clock::wall_ms_now();
        let (first, _) = scan(tmp.path(), &Index::default(), &rules, now);
        assert!(first.files["a.txt"].rehash);
        let (_second, report) = scan(tmp.path(), &first, &rules, now + 10_000);
        assert_eq!(report.hashed, 1);
    }

    #[test]
    fn same_size_mtime_preserving_write_is_seen_via_ctime() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("same.txt");
        fs::write(&path, b"aaaa\n").unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        let rules = sinkd_core::Rules::default();
        let now = crate::clock::wall_ms_now() + 10_000;
        let (first, _) = scan(tmp.path(), &Index::default(), &rules, now);
        thread::sleep(Duration::from_millis(20));
        fs::write(&path, b"bbbb\n").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let (second, _) = scan(tmp.path(), &first, &rules, now);
        assert_ne!(
            first.files["same.txt"].entry.hash,
            second.files["same.txt"].entry.hash
        );
    }

    #[test]
    fn skips_staging_dir() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".sinkd")).unwrap();
        fs::write(tmp.path().join(".sinkd/x"), b"nope").unwrap();
        fs::write(tmp.path().join("keep.txt"), b"yes").unwrap();
        let (index, _) = scan(
            tmp.path(),
            &Index::default(),
            &sinkd_core::Rules::default(),
            crate::clock::wall_ms_now(),
        );
        assert!(index.files.contains_key("keep.txt"));
        assert!(!index.files.keys().any(|path| path.contains(".sinkd")));
    }

    #[test]
    fn changed_sees_delete() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.txt"), b"one").unwrap();
        let rules = sinkd_core::Rules::default();
        let now = crate::clock::wall_ms_now();
        let (first, _) = scan(tmp.path(), &Index::default(), &rules, now);
        fs::remove_file(tmp.path().join("a.txt")).unwrap();
        let (second, _) = scan(tmp.path(), &first, &rules, now);
        assert!(changed(&first, &second).contains("a.txt"));
        let _ = File::create(tmp.path().join("b.txt")).and_then(|mut f| f.write_all(b"x"));
    }
}
