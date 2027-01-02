//! Hub store: index, staging, and the commit journal.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sinkd_core::Root;

use crate::apply::{cleanup_staging, materialize, stage_dir, Staging};
use crate::clock::{wall_ms_now, Clock};
use crate::entry::{entry_at, Entry};
use crate::index::{index_path, scan, Index};
use crate::journal::{commit_journal_path, CommitJournal, CommitOp};
use crate::path::safe_rel;
use crate::{CommitReply, PushChange, TreeFile, TreeReply};

const PARTIAL_KEEP_SECS: u64 = 7 * 24 * 60 * 60;
const STAGE: &str = ".sinkd/stage";
const PUBLISH: &str = ".sinkd/publish";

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

    /// The folder of `anchor_key`, reached without following a link.
    fn open_folder(&self, anchor_key: &str) -> io::Result<Root> {
        Root::open(&self.sync_root)?.dir(anchor_key)
    }

    /// Create the folder of a new anchor. One that was indexed before and is gone
    /// stays gone: an empty stand-in would tell every client to delete its copy.
    pub fn ensure_folder(&self, anchor_key: &str) -> Result<(), String> {
        let failed = |err: io::Error| format!("{anchor_key}: {err}");
        fs::create_dir_all(&self.sync_root).map_err(failed)?;
        match self.open_folder(anchor_key) {
            Ok(_) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            // A link or a file where the folder belongs.
            Err(err) => return Err(failed(err)),
        }
        if index_path(&self.state_dir, anchor_key)
            .try_exists()
            .map_err(failed)?
        {
            return Err(format!("the hub copy of {anchor_key} is missing"));
        }
        Root::open(&self.sync_root)
            .and_then(|top| top.create_dir_all(anchor_key))
            .map_err(failed)?;
        Ok(())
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
        materialize(staging.stage(), rel, entry, bytes).map_err(|e| e.to_string())?;
        staging.verify(rel, entry).map_err(|e| e.to_string())
    }

    pub fn needed(&self, anchor_key: &str, changes: &[PushChange]) -> Vec<String> {
        let top = self.open_folder(anchor_key).ok();
        let stage = Path::new(STAGE);
        let mut need = Vec::new();
        for change in changes {
            let Some(entry) = &change.new else {
                continue;
            };
            let have = top.as_ref().and_then(|top| {
                entry_at(top, stage.join(&change.path))
                    .or_else(|_| entry_at(top, &change.path))
                    .ok()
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
        let top = self
            .open_folder(anchor_key)
            .map_err(|err| format!("the hub cannot read {anchor_key}: {err}"))?;
        let index = Index::load(&index_path(&self.state_dir, anchor_key))?;
        let mut rejected = Vec::new();
        for change in changes {
            let rel = safe_rel(&change.path)?;
            let unreadable = |err: io::Error| format!("the hub cannot read {}: {err}", change.path);
            let current = match top.metadata(&rel) {
                Ok(meta) => {
                    if meta.is_file() {
                        top.open_file(&rel).map_err(unreadable)?;
                    }
                    Some(match index.files.get(&change.path) {
                        Some(item) => item.entry.hash,
                        None => entry_at(&top, &rel).map_err(unreadable)?.hash,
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
        let top = self
            .open_folder(anchor_key)
            .map_err(|err| format!("the hub cannot read {anchor_key}: {err}"))?;
        let mut rejected = Vec::new();
        for change in changes {
            let Some(entry) = &change.new else {
                continue;
            };
            let staged = Path::new(STAGE).join(&change.path);
            let got = if top.metadata(&staged).is_ok() {
                entry_at(&top, &staged).ok()
            } else {
                entry_at(&top, &change.path).ok()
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
        let key = &journal.anchor_key;
        self.ensure_folder(key)?;
        let failed = |err: io::Error| format!("publish {key}: {err}");
        let top = Root::open(&self.sync_root).map_err(failed)?;
        let publish = top.create_dir_all(PUBLISH).map_err(failed)?;
        publish.remove_tree(key).map_err(failed)?;
        let next = publish.create_dir_all(key).map_err(failed)?;
        snapshot_tree(&top.dir(key).map_err(failed)?, &next).map_err(failed)?;
        apply_ops(&next, journal)?;
        cleanup_staging(&self.sync_root.join(PUBLISH).join(key)).map_err(|e| e.to_string())?;
        top.exchange(Path::new(PUBLISH).join(key), &top, key)
            .map_err(failed)?;
        // The commit is live now. Leftovers are cleared by the next one.
        let _ = publish.remove_tree(key);
        let _ = cleanup_staging(&self.folder(key));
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
        let Ok(partial) = self
            .open_folder(anchor_key)
            .and_then(|top| top.dir(".sinkd/partial"))
        else {
            return Ok(());
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        prune_old(&partial, now).map_err(|e| e.to_string())?;
        cleanup_staging(&self.folder(anchor_key)).map_err(|e| e.to_string())
    }

    pub fn live_map(&self, anchor_key: &str) -> Result<BTreeMap<String, Entry>, String> {
        Ok(Index::load(&index_path(&self.state_dir, anchor_key))?.entries())
    }
}

fn prune_old(dir: &Root, now: u64) -> io::Result<()> {
    for name in dir.list("")? {
        let meta = dir.metadata(&name)?;
        if meta.is_dir() {
            prune_old(&dir.dir(&name)?, now)?;
            continue;
        }
        let modified = u64::try_from(meta.mtime_ns / 1_000_000_000).unwrap_or(0);
        if now.saturating_sub(modified) > PARTIAL_KEEP_SECS {
            let _ = dir.remove_file(&name);
        }
    }
    Ok(())
}

fn apply_ops(root: &Root, journal: &CommitJournal) -> Result<(), String> {
    let mut ops: Vec<&CommitOp> = journal.ops.iter().collect();
    // Deletes first and deepest first, so a folder is empty by the time it is removed.
    ops.sort_by(|a, b| match (a.delete, b.delete) {
        (true, true) => b.path.cmp(&a.path),
        (false, false) => a.path.cmp(&b.path),
        (a_delete, b_delete) => b_delete.cmp(&a_delete),
    });
    for op in ops {
        let live = safe_rel(&op.path)?;
        let failed = |err: io::Error| format!("{}: {err}", op.path);
        let present = match root.metadata(&live) {
            Ok(meta) => Some(meta),
            Err(err) if is_absent(&err) => None,
            Err(err) => return Err(failed(err)),
        };
        if op.delete {
            let Some(meta) = present else { continue };
            let removed = if meta.is_dir() {
                root.remove_dir(&live)
            } else {
                root.remove_file(&live)
            };
            match removed {
                Ok(()) => {}
                // It holds something the writer never listed. Keep the folder.
                Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => {}
                Err(err) => return Err(failed(err)),
            }
            continue;
        }
        let staged = Path::new(STAGE).join(&live);
        let staged_meta = match root.metadata(&staged) {
            Ok(meta) => meta,
            // Already applied, or the live copy matched and nothing was sent.
            Err(err) if is_absent(&err) && present.is_some() => continue,
            Err(err) => return Err(failed(err)),
        };
        if staged_meta.is_dir() {
            if present.is_some_and(|meta| !meta.is_dir()) {
                root.remove_file(&live).map_err(failed)?;
            }
            root.create_dir_all(&live).map_err(failed)?;
            continue;
        }
        if let Some(parent) = live.parent() {
            root.create_dir_all(parent).map_err(failed)?;
        }
        if present.is_some_and(|meta| meta.is_dir()) {
            root.remove_tree(&live).map_err(failed)?;
        }
        if staged_meta.is_file() {
            root.open_file(&staged)
                .and_then(|file| file.sync_all())
                .map_err(failed)?;
        }
        root.rename(&staged, root, &live).map_err(failed)?;
    }
    Ok(())
}

fn is_absent(err: &io::Error) -> bool {
    matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Copy a folder as it is: files are shared, links stay links, none is followed.
fn snapshot_tree(from: &Root, to: &Root) -> io::Result<()> {
    for name in from.list("")? {
        let meta = from.metadata(&name)?;
        if meta.is_dir() {
            snapshot_tree(&from.dir(&name)?, &to.create_dir_all(&name)?)?;
        } else if meta.is_symlink() {
            to.symlink(from.read_link(&name)?, &name)?;
        } else if let Err(err) = from.hard_link(&name, to, &name) {
            if !meta.is_file() {
                return Err(err);
            }
            let mut source = from.open_file(&name)?;
            let mut copy = to.create_file(&name)?;
            io::copy(&mut source, &mut copy)?;
            copy.set_permissions(source.metadata()?.permissions())?;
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
