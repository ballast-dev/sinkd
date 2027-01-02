//! Durable path index. Stat key decides when to rehash.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sinkd_core::{Meta, Root};

use crate::apply::holds_exec;
use crate::entry::{entry_at, Entry, Kind};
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

impl Index {
    /// This index with `entry` expected at `path`, for the scan that checks it landed.
    pub(crate) fn expect(&mut self, path: &str, entry: Entry) {
        let stat = StatKey {
            size: 0,
            mtime_ns: 0,
            ctime_ns: 0,
            inode: 0,
        };
        self.files.insert(
            path.to_string(),
            Indexed {
                entry,
                stat,
                rehash: true,
                mtime_ms: 0,
                ctime_ms: 0,
                edit_ms: 0,
            },
        );
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    /// Relative paths that could not be read, with why. Everything below one is unknown too.
    /// `""` is the folder itself.
    pub unreadable: BTreeMap<String, String>,
    pub hashed: usize,
}

impl ScanReport {
    /// True when acting on `path` could change something the scan did not see:
    /// it is unreadable, is inside an unreadable folder, or holds one.
    #[must_use]
    pub fn blocks(&self, path: &str) -> bool {
        self.unreadable
            .keys()
            .any(|seen| within(path, seen) || within(seen, path))
    }

    /// One line for the status row.
    #[must_use]
    pub fn summary(&self) -> Option<String> {
        let (path, why) = self.unreadable.iter().next()?;
        let more = match self.unreadable.len() - 1 {
            0 => String::new(),
            n => format!(" (and {n} more)"),
        };
        Some(format!("cannot read {path:?}: {why}{more}"))
    }
}

fn within(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Index {
    /// Empty when there is no index yet. An index that cannot be used is an error:
    /// treating it as empty would forget what both sides agreed on.
    pub fn load(path: &Path) -> Result<Self, String> {
        load_state(path)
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

pub(crate) fn load_state<T>(path: &Path) -> Result<T, String>
where
    T: Default + serde::de::DeserializeOwned,
{
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    postcard::from_bytes(&bytes).map_err(|err| format!("{}: {err}", path.display()))
}

pub fn scan(
    root: &Path,
    previous: &Index,
    rules: &sinkd_core::Rules,
    now_ms: i64,
) -> (Index, ScanReport) {
    let mut next = Index::default();
    let mut report = ScanReport::default();
    for (dir, why) in rules.unreadable() {
        report.unreadable.insert(dir.clone(), why.clone());
    }
    match Root::open(root) {
        Ok(top) => {
            walk(&top, "", previous, rules, now_ms, &mut next, &mut report);
            keep_agreed_exec(&top, previous, &mut next);
        }
        Err(err) => {
            report.unreadable.insert(String::new(), err.to_string());
        }
    }
    for (path, item) in &previous.files {
        if report.unreadable.keys().any(|dir| within(path, dir)) {
            next.files.insert(path.clone(), item.clone());
        }
    }
    (next, report)
}

/// A bit that differs from the agreed one is an edit only where files can hold it.
fn keep_agreed_exec(top: &Root, previous: &Index, next: &mut Index) {
    let mut differ: Vec<(&mut Indexed, bool)> = next
        .files
        .iter_mut()
        .filter_map(|(path, item)| {
            let old = &previous.files.get(path)?.entry;
            let both_files = old.kind == Kind::File && item.entry.kind == Kind::File;
            (both_files && old.exec != item.entry.exec).then_some((item, old.exec))
        })
        .collect();
    if differ.is_empty() || holds_exec(top) {
        return;
    }
    for (item, agreed) in &mut differ {
        item.entry.exec = *agreed;
    }
}

fn walk(
    dir: &Root,
    here: &str,
    previous: &Index,
    rules: &sinkd_core::Rules,
    now_ms: i64,
    next: &mut Index,
    report: &mut ScanReport,
) {
    if report.unreadable.contains_key(here) {
        return;
    }
    let names = match dir.list("") {
        Ok(names) => names,
        // A missing folder below the root was deleted.
        Err(err) if err.kind() == io::ErrorKind::NotFound && !here.is_empty() => return,
        Err(err) => {
            report.unreadable.insert(here.to_string(), err.to_string());
            return;
        }
    };
    for os_name in names {
        let rel = join(here, &os_name.to_string_lossy());
        let Some(name) = os_name.to_str() else {
            report
                .unreadable
                .insert(rel, "the name is not UTF-8".into());
            continue;
        };
        if name == ".sinkd" || name.contains(".sinkd-conflict-") {
            continue;
        }
        if safe_rel(&rel).is_err() {
            continue;
        }
        let meta = match dir.metadata(name) {
            Ok(meta) => meta,
            Err(err) => {
                note_error(report, rel, &err);
                continue;
            }
        };
        if meta.is_dir() {
            if rules.ignored(&rel, true) && !rules.descend(&rel) {
                continue;
            }
            match index_one(dir, name, meta, previous.files.get(&rel), now_ms, report) {
                Ok(item) => {
                    next.files.insert(rel.clone(), item);
                }
                Err(err) => note_error(report, rel.clone(), &err),
            }
            match dir.dir(name) {
                Ok(child) => walk(&child, &rel, previous, rules, now_ms, next, report),
                Err(err) => note_error(report, rel, &err),
            }
            continue;
        }
        if !meta.is_file() && !meta.is_symlink() {
            continue;
        }
        if rules.ignored(&rel, false) {
            continue;
        }
        match index_one(dir, name, meta, previous.files.get(&rel), now_ms, report) {
            Ok(item) => {
                next.files.insert(rel, item);
            }
            Err(err) => note_error(report, rel, &err),
        }
    }
}

fn join(here: &str, name: &str) -> String {
    let name = name.replace('\\', "/");
    if here.is_empty() {
        name
    } else {
        format!("{here}/{name}")
    }
}

fn note_error(report: &mut ScanReport, rel: String, err: &io::Error) {
    if err.kind() != io::ErrorKind::NotFound {
        report.unreadable.insert(rel, err.to_string());
    }
}

fn index_one(
    dir: &Root,
    name: &str,
    meta: Meta,
    previous: Option<&Indexed>,
    now_ms: i64,
    report: &mut ScanReport,
) -> io::Result<Indexed> {
    let stat = StatKey {
        size: meta.size,
        mtime_ns: meta.mtime_ns.max(0),
        ctime_ns: meta.ctime_ns,
        inode: meta.inode,
    };
    let mtime_ms = ns_to_ms(stat.mtime_ns);
    let ctime_ms = ns_to_ms(stat.ctime_ns);
    let recent = (now_ms - mtime_ms).abs() <= RECENT_MS || (now_ms - ctime_ms).abs() <= RECENT_MS;
    let reuse = previous.is_some_and(|old| old.stat == stat && !old.rehash);
    let entry = if reuse {
        if meta.is_file() {
            dir.open_file(name)?;
        }
        previous.expect("reuse").entry.clone()
    } else {
        report.hashed += 1;
        entry_at(dir, name)?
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
