//! Hub store: index, staging, and the commit journal.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::apply::{cleanup_staging, materialize, rename_exchange, stage_dir, Staging};
use crate::clock::{wall_ms_now, Clock};
use crate::entry::{entry_from_path, Entry};
use crate::index::{index_path, scan, Index};
use std::io::ErrorKind;
use crate::journal::{commit_journal_path, CommitJournal, CommitOp};
use crate::path::safe_rel;
use crate::{CommitReply, PushChange, TreeFile, TreeReply};

const PARTIAL_KEEP_SECS: u64 = 7 * 24 * 60 * 60;

pub struct HubStore {
    pub sync_root: PathBuf,
    pub state_dir: PathBuf,
}

impl HubStore {
    #[must_use]
    pub fn new(sync_root: PathBuf, state_dir: PathBuf) -> Self {
        Self {
            sync_root,
            state_dir,
        }
    }

    #[must_use]
    pub fn folder(&self, anchor_key: &str) -> PathBuf {
        self.sync_root.join(anchor_key)
    }

    /// Create the folder of a new anchor. One that was indexed before and is gone
    /// stays gone: an empty stand-in would tell every client to delete its copy.
    pub fn ensure_folder(&self, anchor_key: &str) -> Result<(), String> {
        let root = self.folder(anchor_key);
        if root.is_dir() {
            return Ok(());
        }
        if index_path(&self.state_dir, anchor_key)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Err(format!("the hub copy of {anchor_key} is missing"));
        }
        fs::create_dir_all(&root).map_err(|e| e.to_string())
    }

    /// Drop what was indexed for a folder that no longer exists as an anchor.
    pub fn forget(&self, anchor_key: &str) -> Result<(), String> {
        match fs::remove_file(index_path(&self.state_dir, anchor_key)) {
            // A directory here belongs to anchors nested under this key.
            Err(e) if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) => {
                Err(e.to_string())
            }
            _ => Ok(()),
        }
    }

    pub fn recover(&self, anchor_key: &str) -> Result<(), String> {
        let path = commit_journal_path(&self.state_dir, anchor_key);
        let Some(journal) = CommitJournal::load(&path)? else {
            return Ok(());
        };
        self.finish_commit(&journal)?;
        CommitJournal::clear(&path);
        Ok(())
    }

    pub fn tree(
        &self,
        anchor_key: &str,
        known_head: u64,
        head: u64,
        id: &str,
        writer: &str,
        clock: &dyn Clock,
    ) -> Result<TreeReply, String> {
        if known_head == head && head != 0 {
            return Ok(TreeReply::Unchanged {
                head,
                id: id.to_string(),
            });
        }
        let root = self.folder(anchor_key);
        self.ensure_folder(anchor_key)?;
        // Scenario tests write `anchor_key millis` here so one slow scan can be observed.
        if let Ok(text) = fs::read_to_string(self.state_dir.join("scan-hold")) {
            let mut parts = text.split_whitespace();
            if parts.next() == Some(anchor_key) {
                if let Some(ms) = parts.next().and_then(|value| value.parse::<u64>().ok()) {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
            }
        }
        let index_file = index_path(&self.state_dir, anchor_key);
        let previous = Index::load(&index_file)?;
        let (index, report) = scan(
            &root,
            &previous,
            &sinkd_core::Rules::load(&root, &[]),
            clock.wall_ms(),
        );
        // The old entry stands in for what cannot be read now. With none, any tree
        // sent would say the path does not exist.
        if let Some((path, why)) = report
            .unreadable
            .iter()
            .find(|(path, _)| !previous.files.contains_key(*path))
        {
            return Err(format!("the hub cannot read {anchor_key}/{path}: {why}"));
        }
        index.store(&index_file)?;
        let files = index
            .files
            .iter()
            .map(|(path, item)| TreeFile {
                path: path.clone(),
                entry: item.entry.clone(),
                edit_ms: if item.edit_ms == 0 {
                    item.mtime_ms
                } else {
                    item.edit_ms
                },
                writer: writer.to_string(),
            })
            .collect();
        Ok(TreeReply::Tree {
            head,
            id: id.to_string(),
            now: clock.wall_ms(),
            files,
        })
    }

    pub fn stage_bytes(
        &self,
        anchor_key: &str,
        rel: &str,
        entry: &Entry,
        bytes: Option<&[u8]>,
    ) -> Result<(), String> {
        safe_rel(rel)?;
        let root = self.folder(anchor_key);
        let staging = Staging::open(&root).map_err(|e| e.to_string())?;
        materialize(&staging.dir, rel, entry, bytes).map_err(|e| e.to_string())?;
        staging.verify(rel, entry).map_err(|e| e.to_string())
    }

    pub fn needed(&self, anchor_key: &str, changes: &[PushChange]) -> Vec<String> {
        let root = self.folder(anchor_key);
        let staging = stage_dir(&root);
        let mut need = Vec::new();
        for change in changes {
            let Some(entry) = &change.new else {
                continue;
            };
            let staged = staging.join(&change.path);
            let live = root.join(&change.path);
            let have = staged
                .symlink_metadata()
                .ok()
                .and_then(|_| entry_from_path(&staged).ok())
                .or_else(|| {
                    live.symlink_metadata()
                        .ok()
                        .and_then(|_| entry_from_path(&live).ok())
                });
            if have.as_ref().is_none_or(|got| !got.same_content(entry)) {
                need.push(change.path.clone());
            }
        }
        need
    }

    pub fn check_bases(
        &self,
        anchor_key: &str,
        changes: &[PushChange],
    ) -> Result<Vec<String>, String> {
        let root = self.folder(anchor_key);
        let index = Index::load(&index_path(&self.state_dir, anchor_key))?;
        let mut rejected = Vec::new();
        for change in changes {
            safe_rel(&change.path)?;
            let live = root.join(&change.path);
            let unreadable =
                |err: std::io::Error| format!("the hub cannot read {}: {err}", change.path);
            let current = match live.symlink_metadata() {
                Ok(meta) => {
                    if meta.is_file() {
                        fs::File::open(&live).map_err(unreadable)?;
                    }
                    Some(match index.files.get(&change.path) {
                        Some(item) => item.entry.hash,
                        None => entry_from_path(&live).map_err(unreadable)?.hash,
                    })
                }
                Err(err) if is_absent(&err) => None,
                Err(err) => return Err(unreadable(err)),
            };
            if current != change.base && current != change.new.as_ref().map(|entry| entry.hash) {
                rejected.push(change.path.clone());
            }
        }
        Ok(rejected)
    }

    fn check_staged(&self, anchor_key: &str, changes: &[PushChange]) -> Result<Vec<String>, String> {
        let root = self.folder(anchor_key);
        let staging = stage_dir(&root);
        let mut rejected = Vec::new();
        for change in changes {
            let Some(entry) = &change.new else {
                continue;
            };
            let staged = staging.join(&change.path);
            let live = root.join(&change.path);
            let got = if staged.symlink_metadata().is_ok() {
                entry_from_path(&staged).ok()
            } else if live.symlink_metadata().is_ok() {
                entry_from_path(&live).ok()
            } else {
                None
            };
            if got.as_ref().is_none_or(|got| !got.same_content(entry)) {
                rejected.push(change.path.clone());
            }
        }
        Ok(rejected)
    }

    pub fn commit(
        &self,
        anchor_key: &str,
        head: u64,
        writer: &str,
        changes: &[PushChange],
    ) -> Result<CommitReply, String> {
        let mut rejected = self.check_bases(anchor_key, changes)?;
        rejected.extend(self.check_staged(anchor_key, changes)?);
        rejected.sort();
        rejected.dedup();
        if !rejected.is_empty() {
            return Ok(CommitReply::Rejected { paths: rejected });
        }
        let mut ops = Vec::new();
        for change in changes {
            ops.push(CommitOp {
                path: change.path.clone(),
                staged: change
                    .new
                    .as_ref()
                    .map(|_| stage_dir(&self.folder(anchor_key)).join(&change.path).display().to_string()),
                delete: change.new.is_none(),
            });
        }
        let journal = CommitJournal {
            anchor_key: anchor_key.to_string(),
            head,
            writer: writer.to_string(),
            ops,
        };
        let journal_path = commit_journal_path(&self.state_dir, anchor_key);
        journal.store(&journal_path)?;
        // A failed publish leaves the live folder as it was, so there is nothing to replay.
        let finished = self.finish_commit(&journal);
        CommitJournal::clear(&journal_path);
        finished?;
        self.refresh_index(anchor_key)?;
        self.stamp_edits(anchor_key, changes)?;
        Ok(CommitReply::Committed {
            head: head.saturating_add(1),
        })
    }

    fn stamp_edits(&self, anchor_key: &str, changes: &[PushChange]) -> Result<(), String> {
        let index_file = index_path(&self.state_dir, anchor_key);
        let mut index = Index::load(&index_file)?;
        let now = wall_ms_now();
        for change in changes {
            if change.new.is_none() {
                continue;
            }
            if let Some(item) = index.files.get_mut(&change.path) {
                item.edit_ms = now.saturating_sub(i64::try_from(change.age_ms).unwrap_or(i64::MAX));
            }
        }
        index.store(&index_file)
    }

    fn finish_commit(&self, journal: &CommitJournal) -> Result<(), String> {
        if !sinkd_core::valid_anchor_key(&journal.anchor_key) {
            return Err("bad anchor".into());
        }
        let root = self.folder(&journal.anchor_key);
        self.ensure_folder(&journal.anchor_key)?;
        let next = publish_dir(&self.sync_root, &journal.anchor_key);
        if next.exists() {
            fs::remove_dir_all(&next).map_err(|e| e.to_string())?;
        }
        snapshot_tree(&root, &next)?;
        apply_ops(&next, journal)?;
        cleanup_staging(&next).map_err(|e| e.to_string())?;
        rename_exchange(&next, &root).map_err(|e| e.to_string())?;
        // The commit is live now. Leftovers are cleared by the next one.
        let _ = fs::remove_dir_all(&next);
        let _ = cleanup_staging(&root);
        Ok(())
    }

    fn refresh_index(&self, anchor_key: &str) -> Result<(), String> {
        let root = self.folder(anchor_key);
        let index_file = index_path(&self.state_dir, anchor_key);
        let previous = Index::load(&index_file)?;
        let (index, _) = scan(
            &root,
            &previous,
            &sinkd_core::Rules::load(&root, &[]),
            wall_ms_now(),
        );
        index.store(&index_file)
    }

    pub fn drop_old_partials(&self, anchor_key: &str) -> Result<(), String> {
        let partial = self.folder(anchor_key).join(".sinkd").join("partial");
        if !partial.exists() {
            return Ok(());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        prune_old(&partial, now)?;
        cleanup_staging(&self.folder(anchor_key)).map_err(|e| e.to_string())
    }

    pub fn live_map(&self, anchor_key: &str) -> Result<BTreeMap<String, Entry>, String> {
        Ok(Index::load(&index_path(&self.state_dir, anchor_key))?.entries())
    }
}

fn prune_old(dir: &Path, now: u64) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.is_dir() {
            prune_old(&path, now)?;
            continue;
        }
        let age = entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| now.saturating_sub(d.as_secs()));
        if age > PARTIAL_KEEP_SECS {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

fn flush(path: &Path) -> Result<(), String> {
    if path.is_file() {
        fs::File::open(path)
            .and_then(|file| file.sync_all())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn publish_dir(sync_root: &Path, anchor_key: &str) -> PathBuf {
    sync_root.join(".sinkd").join("publish").join(anchor_key)
}

fn apply_ops(root: &Path, journal: &CommitJournal) -> Result<(), String> {
    let staging = stage_dir(root);
    let mut ops: Vec<&CommitOp> = journal.ops.iter().collect();
    // Deletes first and deepest first, so a folder is empty by the time it is removed.
    ops.sort_by(|a, b| match (a.delete, b.delete) {
        (true, true) => b.path.cmp(&a.path),
        (false, false) => a.path.cmp(&b.path),
        (a_delete, b_delete) => b_delete.cmp(&a_delete),
    });
    for op in ops {
        safe_rel(&op.path)?;
        let live = root.join(&op.path);
        let failed = |err: std::io::Error| format!("{}: {err}", op.path);
        let present = match live.symlink_metadata() {
            Ok(meta) => Some(meta),
            Err(err) if is_absent(&err) => None,
            Err(err) => return Err(failed(err)),
        };
        if op.delete {
            let Some(meta) = present else { continue };
            let removed = if meta.is_dir() {
                fs::remove_dir(&live)
            } else {
                fs::remove_file(&live)
            };
            match removed {
                Ok(()) => {}
                // It holds something the writer never listed. Keep the folder.
                Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => {}
                Err(err) => return Err(failed(err)),
            }
            continue;
        }
        let staged = staging.join(&op.path);
        let staged_meta = match staged.symlink_metadata() {
            Ok(meta) => meta,
            // Already applied, or the live copy matched and nothing was sent.
            Err(err) if is_absent(&err) && present.is_some() => continue,
            Err(err) => return Err(failed(err)),
        };
        if staged_meta.is_dir() {
            if present.as_ref().is_some_and(|meta| !meta.is_dir()) {
                fs::remove_file(&live).map_err(failed)?;
            }
            fs::create_dir_all(&live).map_err(failed)?;
            continue;
        }
        if let Some(parent) = live.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        if present.is_some_and(|meta| meta.is_dir()) {
            fs::remove_dir_all(&live).map_err(failed)?;
        }
        flush(&staged)?;
        fs::rename(&staged, &live).map_err(failed)?;
    }
    Ok(())
}

fn is_absent(err: &std::io::Error) -> bool {
    matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn snapshot_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let entries = match fs::read_dir(from) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.to_string()),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let meta = fs::symlink_metadata(&src).map_err(|e| e.to_string())?;
        if meta.is_dir() {
            snapshot_tree(&src, &dst)?;
        } else if meta.file_type().is_symlink() {
            let target = fs::read_link(&src).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &dst).map_err(|e| e.to_string())?;
            #[cfg(not(unix))]
            {
                let _ = target;
                fs::copy(&src, &dst).map_err(|e| e.to_string())?;
            }
        } else if fs::hard_link(&src, &dst).is_err() {
            fs::copy(&src, &dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::BootClock;
    use crate::entry::hash_bytes;
    use crate::PushChange;

    #[test]
    fn commit_rejects_stale_base() {
        let tmp = tempfile::tempdir().unwrap();
        let store = HubStore::new(tmp.path().join("sync"), tmp.path().join("state"));
        fs::create_dir_all(store.folder("tony/sync")).unwrap();
        fs::write(store.folder("tony/sync").join("a.txt"), b"hub").unwrap();
        store.refresh_index("tony/sync").unwrap();
        let change = PushChange {
            path: "a.txt".into(),
            base: Some(hash_bytes(b"old")),
            new: Some(Entry::file(hash_bytes(b"new"), 3, false)),
            age_ms: 1,
        };
        store
            .stage_bytes(
                "tony/sync",
                "a.txt",
                change.new.as_ref().unwrap(),
                Some(b"new"),
            )
            .unwrap();
        match store.commit("tony/sync", 1, "c", &[change]).unwrap() {
            CommitReply::Rejected { paths } => assert_eq!(paths, ["a.txt"]),
            CommitReply::Committed { .. } => panic!("stale base committed"),
        }
    }

    #[test]
    fn publish_stays_inside_the_sync_root() {
        let tmp = tempfile::tempdir().unwrap();
        let store = HubStore::new(tmp.path().join("sync"), tmp.path().join("state"));
        fs::create_dir_all(tmp.path().join("sync/tony")).unwrap();
        fs::create_dir_all(tmp.path().join("sync/bob")).unwrap();
        fs::write(tmp.path().join("sync/bob/keep.txt"), b"keep").unwrap();
        let journal = CommitJournal {
            anchor_key: "tony/../../../bob".into(),
            head: 1,
            writer: "c".into(),
            ops: Vec::new(),
        };
        assert!(store.finish_commit(&journal).is_err());
        assert_eq!(fs::read(tmp.path().join("sync/bob/keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn unfinished_journal_is_completed() {
        let tmp = tempfile::tempdir().unwrap();
        let store = HubStore::new(tmp.path().join("sync"), tmp.path().join("state"));
        let root = store.folder("tony/sync");
        fs::create_dir_all(stage_dir(&root)).unwrap();
        fs::write(stage_dir(&root).join("a.txt"), b"landed").unwrap();
        let journal = CommitJournal {
            anchor_key: "tony/sync".into(),
            head: 1,
            writer: "c".into(),
            ops: vec![CommitOp {
                path: "a.txt".into(),
                staged: Some(stage_dir(&root).join("a.txt").display().to_string()),
                delete: false,
            }],
        };
        journal
            .store(&commit_journal_path(&store.state_dir, "tony/sync"))
            .unwrap();
        store.recover("tony/sync").unwrap();
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"landed");
        let _ = BootClock;
    }
}
