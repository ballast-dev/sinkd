//! One client sync pass: scan, plan, pull, swap, push, commit.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sinkd_core::Root;

use crate::apply::{
    cleanup_staging, delete_live, recheck_displaced, swap_in, Displaced, Staging,
};
use crate::clock::{edit_age_ms, Clock};
use crate::entry::{entry_at, Entry, Kind};
use crate::index::{changed, index_path, scan, Index, ScanReport};
use crate::journal::{journal_path, EditJournal};
use crate::path::safe_rel;
use crate::plan::{plan, Action};
use crate::{CommitReply, Link, Probe, PushChange, TreeReply, HUB_BUSY};

pub struct ClientPass<'a> {
    pub root: PathBuf,
    pub state: PathBuf,
    pub anchor_key: String,
    pub name: String,
    pub rules: sinkd_core::Rules,
    pub conflicts: PathBuf,
    pub host: String,
    pub clock: &'a dyn Clock,
    pub hub_id_path: PathBuf,
}

#[derive(Debug, Default)]
pub struct PassReport {
    pub pulled: usize,
    pub pushed: usize,
    pub conflicts: usize,
    pub churn: Vec<String>,
    /// Set when some paths could not be read. They were left alone on both sides.
    pub unreadable: Option<String>,
    pub idle: bool,
}

impl ClientPass<'_> {
    /// Record local edit times while the hub is unreachable. Does not move the agreed index.
    pub fn note_local(&self) -> Result<(), String> {
        let index_file = index_path(&self.state, &self.anchor_key);
        let journal_file = journal_path(&self.state, &self.anchor_key);
        let mut journal = EditJournal::load(&journal_file)?;
        let previous = Index::load(&index_file)?;
        let (local_index, _) = self.scan_folder(&previous)?;
        note_edits(&previous, &local_index, &mut journal, self.clock);
        journal.store(&journal_file)
    }

    /// Fails when the folder itself is missing or unreadable.
    fn scan_folder(&self, previous: &Index) -> Result<(Index, ScanReport), String> {
        let (index, report) = scan(&self.root, previous, &self.rules, self.clock.wall_ms());
        match report.unreadable.get("") {
            Some(why) => Err(format!("cannot read {}: {why}", self.root.display())),
            None => Ok((index, report)),
        }
    }

    pub fn run(
        &self,
        link: &mut dyn Link,
        probe: &mut dyn Probe,
        known_head: u64,
        displaced: &mut Vec<Displaced>,
    ) -> Result<PassReport, String> {
        probe.step("scan");
        let restored = recheck_displaced(&self.root, displaced).map_err(|e| e.to_string())?;
        displaced.clear();
        let index_file = index_path(&self.state, &self.anchor_key);
        let journal_file = journal_path(&self.state, &self.anchor_key);
        let mut journal = EditJournal::load(&journal_file)?;
        let previous = Index::load(&index_file)?;
        let (local_index, scanned) = self.scan_folder(&previous)?;
        note_edits(&previous, &local_index, &mut journal, self.clock);
        journal.store(&journal_file)?;

        probe.step("tree");
        let mut tree = link.tree(&self.name, known_head)?;
        // Head numbers restart when the hub identity changes, so Unchanged is
        // only idle when this client already applied that same hub.
        let same_hub = match &tree {
            TreeReply::Unchanged { id, .. } => {
                fs::read_to_string(&self.hub_id_path).is_ok_and(|old| old.trim() == id)
            }
            _ => false,
        };
        if same_hub
            && changed(&previous, &local_index).is_empty()
            && restored.is_empty()
        {
            local_index.store(&index_file)?;
            return Ok(PassReport {
                idle: true,
                unreadable: scanned.summary(),
                ..PassReport::default()
            });
        }
        if matches!(tree, TreeReply::Unchanged { .. }) {
            tree = link.tree(&self.name, 0)?;
        }
        let (_head, hub_files, hub_ages, hub_id) = match tree {
            TreeReply::Busy => return Err(HUB_BUSY.into()),
            TreeReply::Unchanged { .. } => return Err("hub tree missing".into()),
            TreeReply::Tree {
                head,
                files,
                now: _,
                id,
            } => {
                let mut map = BTreeMap::new();
                let mut ages = BTreeMap::new();
                for file in files {
                    ages.insert(
                        file.path.clone(),
                        age_from_edit(self.clock.wall_ms(), file.edit_ms),
                    );
                    map.insert(file.path, file.entry);
                }
                (head, map, ages, id)
            }
        };
        let previous = if reset_base(&self.hub_id_path, &hub_id)? {
            Index::default()
        } else {
            previous
        };
        let base = previous.entries();
        let local = local_index.entries();
        let local_ages = ages_for(&local_index, &journal, self.clock);
        let mut items = plan(&base, &local, &hub_files, &local_ages, &hub_ages);
        items.retain(|item| !scanned.blocks(&item.path));

        let mut pulls = Vec::new();
        let mut pushes = Vec::new();
        let mut deletes = Vec::new();
        let mut keep_local = Vec::new();
        let mut report = PassReport {
            unreadable: scanned.summary(),
            ..PassReport::default()
        };
        for item in items {
            match item.action {
                Action::Keep => {}
                Action::Pull => {
                    if hub_files
                        .get(&item.path)
                        .is_some_and(|entry| entry.kind == Kind::Dir)
                    {
                        self.make_dir(&item.path, local.get(&item.path))?;
                    } else {
                        pulls.push(item.path);
                    }
                }
                Action::Push | Action::DeleteHub => pushes.push(item.path),
                Action::DeleteLocal => deletes.push(item.path),
                Action::Conflict { keep_local: local_wins } => {
                    report.conflicts += 1;
                    if local_wins {
                        keep_local.push(item.path.clone());
                        pushes.push(item.path);
                    } else {
                        if let Some(local_entry) = local.get(&item.path) {
                            self.save_conflict(&item.path, local_entry, &self.root, &item.path)?;
                        }
                        if hub_files
                            .get(&item.path)
                            .is_some_and(|entry| entry.kind == Kind::Dir)
                        {
                            self.make_dir(&item.path, local.get(&item.path))?;
                        } else {
                            pulls.push(item.path);
                        }
                    }
                }
            }
        }

        probe.step("pull");
        if !keep_local.is_empty() {
            let staging = Staging::open(&self.root).map_err(|e| e.to_string())?;
            let vanished = link.pull(&self.name, &keep_local, &staging.dir)?;
            let mut missed = Vec::new();
            for path in &keep_local {
                let expected = hub_files
                    .get(path)
                    .ok_or_else(|| format!("hub tree missing {path}"))?;
                match staging.verify(path, expected) {
                    Ok(()) => self.save_conflict(path, expected, &staging.dir, path)?,
                    Err(_) if vanished => missed.push(path.clone()),
                    Err(err) => return Err(err.to_string()),
                }
                // Nothing moves this copy out of staging, unlike a pulled one.
                let _ = staging.stage().remove_file(path);
            }
            // Do not overwrite a hub copy that could not be kept first.
            pushes.retain(|path| !missed.contains(path));
        }
        if !pulls.is_empty() {
            let staging = Staging::open(&self.root).map_err(|e| e.to_string())?;
            let vanished = link.pull(&self.name, &pulls, &staging.dir)?;
            let mut missed = Vec::new();
            for path in &pulls {
                probe.step("verify");
                let expected = hub_files
                    .get(path)
                    .ok_or_else(|| format!("hub tree missing {path}"))?;
                match staging.verify(path, expected) {
                    Ok(()) => {}
                    Err(_) if vanished => {
                        let _ = staging.stage().remove_file(path);
                        missed.push(path.clone());
                        continue;
                    }
                    Err(err) => return Err(err.to_string()),
                }
                probe.step("swap");
                match swap_in(&staging, path, local.get(path)) {
                    Ok(Some(item)) => displaced.push(item),
                    Ok(None) => {}
                    Err(crate::apply::ApplyError::Displaced { path }) => {
                        report.churn.push(path);
                    }
                    Err(err) => return Err(err.to_string()),
                }
                report.pulled += 1;
            }
            pulls.retain(|path| !missed.contains(path));
        }

        probe.step("delete");
        for path in deletes {
            match delete_live(&self.root, &path, local.get(&path)) {
                Ok(Some(item)) => displaced.push(item),
                Ok(None) => {}
                Err(crate::apply::ApplyError::Displaced { path }) => report.churn.push(path),
                Err(err) => return Err(err.to_string()),
            }
        }

        probe.step("push");
        if !pushes.is_empty() {
            let mut changes = Vec::new();
            for path in &pushes {
                let new = local_index.files.get(path).map(|item| item.entry.clone());
                // A kept local conflict overwrites the hub copy we just observed.
                let base_hash = if keep_local.iter().any(|kept| kept == path) {
                    hub_files.get(path).map(|entry| entry.hash)
                } else {
                    base.get(path).map(|entry| entry.hash)
                };
                changes.push(PushChange {
                    path: path.clone(),
                    base: base_hash,
                    new,
                    age_ms: local_ages.get(path).copied().unwrap_or(0),
                });
            }
            let need = link.push(&self.name, &changes, &self.root)?;
            // What disappeared while being sent did not arrive. Leave it out; the
            // next pass acts on what is there then.
            let top = Root::open(&self.root).map_err(|e| e.to_string())?;
            pushes.retain(|path| {
                !local_index.files.contains_key(path)
                    || safe_rel(path).is_ok_and(|rel| top.metadata(rel).is_ok())
            });
            if !pushes.is_empty() {
                probe.step("commit");
                match link.commit(need.token, &pushes)? {
                    CommitReply::Committed { .. } => {
                        report.pushed = pushes.len();
                        for path in &pushes {
                            journal.clear(path);
                        }
                    }
                    CommitReply::Rejected { paths } => {
                        return Err(format!("hub rejected {}", paths.join(",")));
                    }
                }
            }
        }

        for path in &pulls {
            journal.clear(path);
        }
        journal.store(&journal_file)?;
        let mut expected = local_index.clone();
        for path in &pulls {
            if let Some(entry) = hub_files.get(path) {
                expected.expect(path, entry.clone());
            }
        }
        let (after, _) = scan(&self.root, &expected, &self.rules, self.clock.wall_ms());
        agreed_index(
            &previous,
            &after,
            &hub_files,
            &local_index,
            &pulls,
            &pushes,
        )
        .store(&index_file)?;
        sinkd_core::atomic_write(&self.hub_id_path, format!("{hub_id}\n").as_bytes())?;
        cleanup_staging(&self.root).map_err(|e| e.to_string())?;
        report.idle = report.pulled == 0 && report.pushed == 0 && restored.is_empty();
        Ok(report)
    }
}

impl ClientPass<'_> {
    /// Make a folder the hub has. A link in its place is replaced, never followed.
    fn make_dir(&self, rel: &str, scanned: Option<&Entry>) -> Result<(), String> {
        let rel_path = safe_rel(rel)?;
        let failed = |err: io::Error| format!("{rel}: {err}");
        let top = Root::open(&self.root).map_err(failed)?;
        if scanned.is_some_and(|entry| entry.kind == Kind::Symlink)
            && entry_at(&top, &rel_path).is_ok_and(|now| Some(&now) == scanned)
        {
            top.remove_file(&rel_path).map_err(failed)?;
        }
        top.create_dir_all(&rel_path).map_err(failed)?;
        Ok(())
    }

    /// Keep the losing copy of `rel`, read from `from_rel` below `from`.
    fn save_conflict(
        &self,
        rel: &str,
        entry: &Entry,
        from: &Path,
        from_rel: &str,
    ) -> Result<(), String> {
        let anchor = self
            .root
            .file_name()
            .map_or_else(|| "anchor".into(), |name| name.to_string_lossy().into_owned());
        let rel_path = safe_rel(rel)?;
        let name = rel_path
            .file_name()
            .map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());
        let name = format!("{name}.sinkd-conflict-{}", hex8(&entry.hash));
        let parent = rel_path.parent().unwrap_or(Path::new(""));
        copy_into(
            &self.conflicts,
            &Path::new(&anchor).join(parent),
            &name,
            from,
            &safe_rel(from_rel)?,
        )
        .map_err(|err| format!("cannot keep a copy of {rel}: {err}"))
    }
}

/// Copy a file or link to `conflicts/dir/name` without following any link below either root.
fn copy_into(
    conflicts: &Path,
    dir: &Path,
    name: &str,
    from: &Path,
    rel: &Path,
) -> io::Result<()> {
    fs::create_dir_all(conflicts)?;
    let dest = Root::open(conflicts)?.create_dir_all(dir)?;
    let from = Root::open(from)?;
    let meta = match from.metadata(rel) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.is_symlink() {
        let target = from.read_link(rel)?;
        dest.remove_tree(name)?;
        dest.symlink(target, name)?;
    } else if meta.is_file() {
        let mut source = from.open_file(rel)?;
        dest.remove_tree(name)?;
        let mut copy = dest.create_file(name)?;
        io::copy(&mut source, &mut copy)?;
        copy.set_permissions(source.metadata()?.permissions())?;
    }
    Ok(())
}

/// The durable index is the last agreed tree, not whatever the disk holds now.
/// A file written after the scan must stay unagreed so the next pass can push it.
fn agreed_index(
    previous: &Index,
    after: &Index,
    hub: &BTreeMap<String, Entry>,
    scanned: &Index,
    pulls: &[String],
    pushes: &[String],
) -> Index {
    let mut hub_after = hub.clone();
    for path in pulls {
        if let Some(entry) = hub.get(path) {
            hub_after.insert(path.clone(), entry.clone());
        }
    }
    for path in pushes {
        match scanned.files.get(path) {
            Some(item) => {
                hub_after.insert(path.clone(), item.entry.clone());
            }
            None => {
                hub_after.remove(path);
            }
        }
    }
    let mut next = Index::default();
    for (path, item) in &after.files {
        if hub_after
            .get(path)
            .is_some_and(|entry| entry.same_content(&item.entry))
        {
            next.files.insert(path.clone(), item.clone());
        } else if let Some(old) = previous.files.get(path) {
            next.files.insert(path.clone(), old.clone());
        }
    }
    // A local delete after the scan must stay agreed with the hub. Dropping
    // the path here makes the next pass pull the hub copy back.
    for (path, old) in &previous.files {
        if next.files.contains_key(path) {
            continue;
        }
        if hub_after
            .get(path)
            .is_some_and(|entry| entry.same_content(&old.entry))
        {
            next.files.insert(path.clone(), old.clone());
        }
    }
    // A push can land and then disappear before the rescan. Keep that
    // agreement so the next pass deletes the hub copy. A pull that is
    // not on disk stays unagreed, so a missing file is pulled again
    // instead of being treated as a local delete.
    for path in pushes {
        if next.files.contains_key(path) {
            continue;
        }
        let Some(item) = scanned.files.get(path) else {
            continue;
        };
        if hub_after
            .get(path)
            .is_some_and(|entry| entry.same_content(&item.entry))
        {
            next.files.insert(path.clone(), item.clone());
        }
    }
    next
}

fn reset_base(path: &Path, hub_id: &str) -> Result<bool, String> {
    let old = fs::read_to_string(path).unwrap_or_default();
    Ok(!old.trim().is_empty() && old.trim() != hub_id)
}

fn note_edits(previous: &Index, now: &Index, journal: &mut EditJournal, clock: &dyn Clock) {
    for path in changed(previous, now) {
        if now.files.contains_key(&path) {
            if let Some(item) = now.files.get(&path) {
                journal.note_seen(&path, clock, item.mtime_ms, item.ctime_ms);
            }
        } else {
            journal.clear(&path);
        }
    }
}

fn ages_for(index: &Index, journal: &EditJournal, clock: &dyn Clock) -> BTreeMap<String, u64> {
    index
        .files
        .iter()
        .map(|(path, item)| {
            (
                path.clone(),
                edit_age_ms(clock, journal.get(path), item.mtime_ms, item.ctime_ms),
            )
        })
        .collect()
}

fn age_from_edit(now_ms: i64, edit_ms: i64) -> u64 {
    u64::try_from(now_ms.saturating_sub(edit_ms).max(0)).unwrap_or(0)
}

fn hex8(hash: &[u8; 32]) -> String {
    hash.iter().take(4).fold(String::new(), |mut out, byte| {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::hash_bytes;
    use crate::index::{Indexed, StatKey};
    use crate::plan::{decide, Action};

    fn file(body: &str) -> Entry {
        Entry::file(hash_bytes(body.as_bytes()), body.len() as u64, false)
    }

    fn indexed(body: &str) -> Indexed {
        Indexed {
            entry: file(body),
            stat: StatKey {
                size: 0,
                mtime_ns: 0,
                ctime_ns: 0,
                inode: 0,
            },
            rehash: true,
            mtime_ms: 0,
            ctime_ms: 0,
            edit_ms: 0,
        }
    }

    #[test]
    fn deleted_agreed_file_stays_in_the_index() {
        let mut previous = Index::default();
        previous
            .files
            .insert("tracked.txt".into(), indexed("v1\n"));
        let after = Index::default();
        let mut hub = BTreeMap::new();
        hub.insert("tracked.txt".into(), file("v1\n"));
        let next = agreed_index(&previous, &after, &hub, &previous, &[], &[]);
        assert!(next.files.contains_key("tracked.txt"));
        assert_eq!(
            decide(
                next.entries().get("tracked.txt"),
                None,
                hub.get("tracked.txt"),
                1,
                1
            ),
            Action::DeleteHub
        );
    }

    #[test]
    fn push_then_local_delete_is_still_agreed() {
        let mut scanned = Index::default();
        scanned
            .files
            .insert("tracked.txt".into(), indexed("t\n"));
        let after = Index::default();
        let previous = Index::default();
        let hub = BTreeMap::new();
        let next = agreed_index(
            &previous,
            &after,
            &hub,
            &scanned,
            &[],
            &["tracked.txt".into()],
        );
        assert!(next.files.contains_key("tracked.txt"));
        let mut hub_after = BTreeMap::new();
        hub_after.insert("tracked.txt".to_string(), file("t\n"));
        assert_eq!(
            decide(
                next.entries().get("tracked.txt"),
                None,
                hub_after.get("tracked.txt"),
                1,
                1
            ),
            Action::DeleteHub
        );
    }
}
