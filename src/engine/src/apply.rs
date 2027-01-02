//! Staging, hash check, and atomic swap.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use sinkd_core::Root;

use crate::entry::{entry_at, hash_bytes, Entry, Kind};
use crate::path::{safe_rel, write_through_symlink};

#[derive(Debug)]
pub enum ApplyError {
    Io(String),
    HashMismatch { path: String },
    Displaced { path: String },
    SymlinkParent { path: String },
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(f, "{message}"),
            Self::HashMismatch { path } => write!(f, "hash mismatch for {path}"),
            Self::Displaced { path } => write!(f, "displaced file changed at {path}"),
            Self::SymlinkParent { path } => write!(f, "refusing write through symlink at {path}"),
        }
    }
}

impl From<io::Error> for ApplyError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct Displaced {
    pub path: String,
    pub staged: PathBuf,
    pub expected: Option<Entry>,
}

pub struct Staging {
    pub root: PathBuf,
    pub dir: PathBuf,
    top: Root,
    stage: Root,
}

impl Staging {
    pub fn open(root: &Path) -> Result<Self, ApplyError> {
        let Ok(top) = Root::open(root) else {
            return Err(ApplyError::Io(format!(
                "{}: folder is missing",
                root.display()
            )));
        };
        let own = top.create_dir_all(".sinkd")?;
        let stage = own.create_dir_all("stage")?;
        if own.metadata(".gitignore").is_err() {
            own.create_file(".gitignore")?.write_all(b"*\n")?;
        }
        Ok(Self {
            root: root.to_path_buf(),
            dir: stage_dir(root),
            top,
            stage,
        })
    }

    #[must_use]
    pub fn staged_path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    pub(crate) fn stage(&self) -> &Root {
        &self.stage
    }

    pub fn verify(&self, rel: &str, expected: &Entry) -> Result<(), ApplyError> {
        let mut got = entry_at(&self.stage, rel)?;
        settle_exec(&self.stage, Path::new(rel), &mut got, expected)?;
        if got.same_content(expected) {
            Ok(())
        } else {
            Err(ApplyError::HashMismatch {
                path: rel.to_string(),
            })
        }
    }
}

#[must_use]
pub fn stage_dir(root: &Path) -> PathBuf {
    root.join(".sinkd").join("stage")
}

const DISPLACED: &str = ".sinkd/displaced";

/// Swap a verified staged file onto the live path. Returns the displaced copy, if any.
pub fn swap_in(
    staging: &Staging,
    rel: &str,
    expected_live: Option<&Entry>,
) -> Result<Option<Displaced>, ApplyError> {
    let rel_path = safe_rel(rel).map_err(ApplyError::Io)?;
    if write_through_symlink(&staging.root, &rel_path) {
        return Err(ApplyError::SymlinkParent {
            path: rel.to_string(),
        });
    }
    let (top, stage) = (&staging.top, &staging.stage);
    if let Some(parent) = rel_path.parent() {
        top.create_dir_all(parent)?;
        stage.create_dir_all(parent)?;
    }
    if stage.metadata(&rel_path)?.is_file() {
        stage.open_file(&rel_path)?.sync_all()?;
    }
    if is_missing(top, &rel_path) {
        stage.rename_noreplace(&rel_path, top, &rel_path)?;
        return Ok(None);
    }
    let displaced_dir = top.create_dir_all(DISPLACED)?;
    let name = rel.replace('/', "__");
    let _ = displaced_dir.remove_tree(&name);
    exchange_or_rename(stage, &rel_path, top, &rel_path)?;
    if !is_missing(stage, &rel_path) {
        stage.rename(&rel_path, &displaced_dir, &name)?;
    }
    if let Some(expected) = expected_live.filter(|_| !is_missing(&displaced_dir, name.as_ref())) {
        if !entry_at(&displaced_dir, &name).is_ok_and(|actual| expected.same_content(&actual)) {
            // Put the unexpected file back and ask the caller to replan.
            let _ = exchange_or_rename(&displaced_dir, name.as_ref(), top, &rel_path);
            return Err(ApplyError::Displaced {
                path: rel.to_string(),
            });
        }
    }
    Ok(Some(Displaced {
        path: rel.to_string(),
        staged: staging.root.join(DISPLACED).join(name),
        expected: expected_live.cloned(),
    }))
}

pub fn delete_live(
    root: &Path,
    rel: &str,
    expected: Option<&Entry>,
) -> Result<Option<Displaced>, ApplyError> {
    let rel_path = safe_rel(rel).map_err(ApplyError::Io)?;
    if write_through_symlink(root, &rel_path) {
        return Err(ApplyError::SymlinkParent {
            path: rel.to_string(),
        });
    }
    let top = Root::open(root)?;
    match top.metadata(&rel_path) {
        Ok(_) => {}
        Err(err) if is_absent(&err) => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    if let Some(expected) = expected {
        let actual = entry_at(&top, &rel_path)?;
        if !expected.same_content(&actual) {
            return Err(ApplyError::Displaced {
                path: rel.to_string(),
            });
        }
    }
    let displaced_dir = top.create_dir_all(DISPLACED)?;
    let name = rel.replace('/', "__");
    top.rename(&rel_path, &displaced_dir, &name)?;
    Ok(Some(Displaced {
        path: rel.to_string(),
        staged: root.join(DISPLACED).join(name),
        expected: expected.cloned(),
    }))
}

/// Recheck displaced files after the next scan. Restore a write that landed on the open inode.
pub fn recheck_displaced(root: &Path, items: &[Displaced]) -> Result<Vec<String>, ApplyError> {
    let mut restored = Vec::new();
    let top = match Root::open(root) {
        Ok(top) => top,
        Err(err) if is_absent(&err) => return Ok(restored),
        Err(err) => return Err(err.into()),
    };
    for item in items {
        let Ok(staged) = item.staged.strip_prefix(root) else {
            continue;
        };
        if top.metadata(staged).is_err() {
            continue;
        }
        let actual = entry_at(&top, staged).ok();
        let changed = match (&item.expected, &actual) {
            (Some(expected), Some(actual)) => !expected.same_content(actual),
            // Nothing that cannot be read is thrown away.
            (_, None) | (None, Some(_)) => true,
        };
        if changed {
            if is_missing(&top, Path::new(&item.path)) {
                top.rename(staged, &top, &item.path)?;
                restored.push(item.path.clone());
            }
        } else {
            let _ = top.remove_tree(staged);
        }
    }
    cleanup_staging(root)?;
    Ok(restored)
}

pub fn cleanup_staging(root: &Path) -> Result<(), ApplyError> {
    let Ok(top) = Root::open(root) else {
        return Ok(());
    };
    let Ok(own) = top.dir(".sinkd") else {
        return Ok(());
    };
    for name in ["stage", "displaced", "partial"] {
        match own.remove_dir(name) {
            Err(err) if !is_absent(&err) && err.kind() != io::ErrorKind::DirectoryNotEmpty => {
                return Err(err.into());
            }
            _ => {}
        }
    }
    // Keep .gitignore only while the folder still has other entries.
    if own.list("")?.iter().all(|name| name == ".gitignore") {
        let _ = own.remove_file(".gitignore");
        let _ = top.remove_dir(".sinkd");
    }
    Ok(())
}

pub(crate) fn materialize(
    root: &Root,
    rel: &str,
    entry: &Entry,
    bytes: Option<&[u8]>,
) -> Result<(), ApplyError> {
    let rel_path = safe_rel(rel).map_err(ApplyError::Io)?;
    if let Some(parent) = rel_path.parent() {
        root.create_dir_all(parent)?;
    }
    let linked = root.metadata(&rel_path).is_ok_and(|meta| meta.is_symlink());
    match entry.kind {
        Kind::Dir => {
            root.create_dir_all(&rel_path)?;
        }
        Kind::Symlink => {
            let _ = root.remove_file(&rel_path);
            root.symlink(&entry.target, &rel_path)?;
        }
        Kind::File => {
            let data = bytes.ok_or_else(|| ApplyError::Io("missing file bytes".into()))?;
            if linked {
                root.remove_file(&rel_path)?;
            }
            let mut file = root.create_file(&rel_path)?;
            file.write_all(data)?;
            set_exec(&file, entry.exec)?;
            if hash_bytes(data) != entry.hash {
                return Err(ApplyError::HashMismatch {
                    path: rel.to_string(),
                });
            }
        }
    }
    Ok(())
}

/// Set the executable bit. `false` means the filesystem will not hold it.
fn set_exec(file: &File, exec: bool) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = file.metadata()?.permissions();
    let mode = perms.mode();
    if (mode & 0o111 != 0) == exec {
        return Ok(true);
    }
    perms.set_mode(if exec { mode | 0o111 } else { mode & !0o111 });
    match file.set_permissions(perms) {
        // Some filesystems accept the change and drop it.
        Ok(()) => Ok((file.metadata()?.permissions().mode() & 0o111 != 0) == exec),
        Err(err)
            if matches!(
                err.raw_os_error(),
                Some(libc::EPERM | libc::ENOTSUP | libc::ENOSYS)
            ) =>
        {
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

/// Give the received file at `rel` the wanted bit. Where that is refused the file
/// is kept, and the wanted bit still stands for it.
fn settle_exec(root: &Root, rel: &Path, got: &mut Entry, want: &Entry) -> io::Result<()> {
    if got.kind == Kind::File && got.exec != want.exec {
        set_exec(&root.open_file(rel)?, want.exec)?;
        got.exec = want.exec;
    }
    Ok(())
}

/// Whether files under `root` keep the executable bit they are given. Asked of a
/// throwaway file; `true` when it cannot be asked.
pub(crate) fn holds_exec(root: &Root) -> bool {
    let probe = || -> io::Result<bool> {
        let own = root.create_dir_all(".sinkd")?;
        let file = own.create_file("mode-probe")?;
        let held = set_exec(&file, true)? && set_exec(&file, false)?;
        own.remove_file("mode-probe")?;
        Ok(held)
    };
    let held = probe().unwrap_or(true);
    let _ = root.remove_dir(".sinkd");
    held
}

fn is_absent(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn is_missing(root: &Root, rel: &Path) -> bool {
    root.metadata(rel).is_err_and(|err| is_absent(&err))
}

fn exchange_or_rename(from: &Root, rel: &Path, to: &Root, to_rel: &Path) -> io::Result<()> {
    if is_missing(to, to_rel) {
        return from.rename_noreplace(rel, to, to_rel);
    }
    if from.exchange(rel, to, to_rel).is_ok() {
        return Ok(());
    }
    // Two-rename fallback for filesystems without swap.
    let tmp = to_rel.with_extension("sinkd-swap");
    to.rename(to_rel, to, &tmp)?;
    match from.rename(rel, to, to_rel) {
        Ok(()) => to.rename(&tmp, from, rel),
        Err(err) => {
            let _ = to.rename(&tmp, to, to_rel);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::entry::Entry;

    #[test]
    fn swap_replaces_live_and_keeps_displaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("a.txt"), b"old").unwrap();
        let staging = Staging::open(root).unwrap();
        fs::create_dir_all(staging.staged_path("a.txt").parent().unwrap()).unwrap();
        fs::write(staging.staged_path("a.txt"), b"new").unwrap();
        let expected = Entry::file(hash_bytes(b"old"), 3, false);
        let displaced = swap_in(&staging, "a.txt", Some(&expected)).unwrap().unwrap();
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"new");
        assert_eq!(fs::read(&displaced.staged).unwrap(), b"old");
    }

    #[test]
    fn unexpected_displaced_file_is_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("a.txt"), b"raced").unwrap();
        let staging = Staging::open(root).unwrap();
        fs::write(staging.staged_path("a.txt"), b"hub").unwrap();
        let scanned = Entry::file(hash_bytes(b"old"), 3, false);
        let err = swap_in(&staging, "a.txt", Some(&scanned)).unwrap_err();
        assert!(matches!(err, ApplyError::Displaced { .. }));
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"raced");
    }

    #[test]
    fn a_displaced_file_that_cannot_be_read_is_not_thrown_away() {
        use std::os::unix::fs::PermissionsExt;
        // Root reads through any mode.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.txt"), b"live").unwrap();
        let displaced = tmp.path().join("displaced");
        fs::write(&displaced, b"old").unwrap();
        fs::set_permissions(&displaced, fs::Permissions::from_mode(0o000)).unwrap();
        let item = Displaced {
            path: "a.txt".into(),
            staged: displaced.clone(),
            expected: Some(Entry::file(hash_bytes(b"old"), 3, false)),
        };
        recheck_displaced(tmp.path(), &[item]).unwrap();
        assert!(displaced.exists());
    }
}
