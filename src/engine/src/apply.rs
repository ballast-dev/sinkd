//! Staging, hash check, and atomic swap.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::entry::{entry_from_path, hash_file, Entry, Kind};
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
}

impl Staging {
    pub fn open(root: &Path) -> Result<Self, ApplyError> {
        if !root.is_dir() {
            return Err(ApplyError::Io(format!(
                "{}: folder is missing",
                root.display()
            )));
        }
        let dir = stage_dir(root);
        fs::create_dir_all(&dir)?;
        let gitignore = root.join(".sinkd").join(".gitignore");
        if !gitignore.exists() {
            fs::write(&gitignore, "*\n")?;
        }
        Ok(Self {
            root: root.to_path_buf(),
            dir,
        })
    }

    #[must_use]
    pub fn staged_path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    pub fn verify(&self, rel: &str, expected: &Entry) -> Result<(), ApplyError> {
        let path = self.staged_path(rel);
        let got = entry_from_path(&path)?;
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
    let live = staging.root.join(&rel_path);
    let staged = staging.staged_path(rel);
    if let Some(parent) = live.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(parent) = staged.parent() {
        fs::create_dir_all(parent)?;
    }
    flush_path(&staged)?;
    if !live.exists() && live.symlink_metadata().is_err() {
        rename_noreplace(&staged, &live)?;
        return Ok(None);
    }
    let displaced_dir = staging.root.join(".sinkd").join("displaced");
    fs::create_dir_all(&displaced_dir)?;
    let displaced = displaced_dir.join(rel.replace('/', "__"));
    if displaced.exists() {
        let _ = fs::remove_file(&displaced);
        let _ = fs::remove_dir_all(&displaced);
    }
    exchange_or_rename(&staged, &live)?;
    if staged.exists() || staged.symlink_metadata().is_ok() {
        fs::rename(&staged, &displaced).or_else(|_| {
            copy_then_remove(&staged, &displaced)?;
            Ok::<(), io::Error>(())
        })?;
    } else if live.symlink_metadata().is_ok() && expected_live.is_some() {
        // Exchange left the old live file at `staged` only when both existed.
    }
    if let Some(expected) = expected_live.filter(|_| displaced.symlink_metadata().is_ok()) {
        if !entry_from_path(&displaced).is_ok_and(|actual| expected.same_content(&actual)) {
            // Put the unexpected file back and ask the caller to replan.
            let _ = exchange_or_rename(&displaced, &live);
            return Err(ApplyError::Displaced {
                path: rel.to_string(),
            });
        }
    }
    Ok(Some(Displaced {
        path: rel.to_string(),
        staged: displaced,
        expected: expected_live.cloned(),
    }))
}

pub fn delete_live(root: &Path, rel: &str, expected: Option<&Entry>) -> Result<Option<Displaced>, ApplyError> {
    let rel_path = safe_rel(rel).map_err(ApplyError::Io)?;
    if write_through_symlink(root, &rel_path) {
        return Err(ApplyError::SymlinkParent {
            path: rel.to_string(),
        });
    }
    let live = root.join(&rel_path);
    if live.symlink_metadata().is_err() {
        return Ok(None);
    }
    if let Some(expected) = expected {
        let actual = entry_from_path(&live)?;
        if !expected.same_content(&actual) {
            return Err(ApplyError::Displaced {
                path: rel.to_string(),
            });
        }
    }
    let displaced_dir = root.join(".sinkd").join("displaced");
    fs::create_dir_all(&displaced_dir)?;
    let displaced = displaced_dir.join(rel.replace('/', "__"));
    fs::rename(&live, &displaced)?;
    Ok(Some(Displaced {
        path: rel.to_string(),
        staged: displaced,
        expected: expected.cloned(),
    }))
}

/// Recheck displaced files after the next scan. Restore a write that landed on the open inode.
pub fn recheck_displaced(root: &Path, items: &[Displaced]) -> Result<Vec<String>, ApplyError> {
    let mut restored = Vec::new();
    for item in items {
        if item.staged.symlink_metadata().is_err() {
            continue;
        }
        let actual = entry_from_path(&item.staged).ok();
        let changed = match (&item.expected, &actual) {
            (Some(expected), Some(actual)) => !expected.same_content(actual),
            // Nothing that cannot be read is thrown away.
            (_, None) | (None, Some(_)) => true,
        };
        if changed {
            let live = root.join(&item.path);
            if live.symlink_metadata().is_err() {
                fs::rename(&item.staged, &live)?;
                restored.push(item.path.clone());
            }
        } else {
            let _ = fs::remove_file(&item.staged);
            let _ = fs::remove_dir_all(&item.staged);
        }
    }
    cleanup_staging(root)?;
    Ok(restored)
}

pub fn cleanup_staging(root: &Path) -> Result<(), ApplyError> {
    let sinkd = root.join(".sinkd");
    if !sinkd.exists() {
        return Ok(());
    }
    remove_if_empty(&sinkd.join("stage"))?;
    remove_if_empty(&sinkd.join("displaced"))?;
    remove_if_empty(&sinkd.join("partial"))?;
    // Keep .gitignore only while the folder still has other entries.
    if dir_is_empty_except_gitignore(&sinkd)? {
        let _ = fs::remove_file(sinkd.join(".gitignore"));
        let _ = fs::remove_dir(&sinkd);
    }
    Ok(())
}

fn dir_is_empty_except_gitignore(dir: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() != ".gitignore" {
            return Ok(false);
        }
    }
    Ok(true)
}

fn remove_if_empty(dir: &Path) -> io::Result<()> {
    if dir.is_dir() && fs::read_dir(dir)?.next().is_none() {
        fs::remove_dir(dir)?;
    }
    Ok(())
}

pub fn materialize(root: &Path, rel: &str, entry: &Entry, bytes: Option<&[u8]>) -> Result<(), ApplyError> {
    let rel_path = safe_rel(rel).map_err(ApplyError::Io)?;
    if write_through_symlink(root, &rel_path) {
        return Err(ApplyError::SymlinkParent {
            path: rel.to_string(),
        });
    }
    let dest = root.join(rel_path);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    match entry.kind {
        Kind::Dir => {
            fs::create_dir_all(&dest)?;
        }
        Kind::Symlink => {
            if dest.symlink_metadata().is_ok() {
                let _ = fs::remove_file(&dest);
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&entry.target, &dest)?;
        }
        Kind::File => {
            let data = bytes.ok_or_else(|| ApplyError::Io("missing file bytes".into()))?;
            fs::write(&dest, data)?;
            set_exec(&dest, entry.exec)?;
            let (hash, _) = hash_file(&dest)?;
            if hash != entry.hash {
                return Err(ApplyError::HashMismatch {
                    path: rel.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn set_exec(path: &Path, exec: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path)?.permissions();
        let mut mode = perms.mode();
        if exec {
            mode |= 0o111;
        } else {
            mode &= !0o111;
        }
        perms.set_mode(mode);
        fs::set_permissions(path, perms)?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, exec);
    }
    Ok(())
}

fn flush_path(path: &Path) -> io::Result<()> {
    if path.is_file() {
        File::open(path)?.sync_all()?;
    }
    Ok(())
}

fn copy_then_remove(src: &Path, dest: &Path) -> io::Result<()> {
    if src.is_dir() {
        copy_dir(src, dest)?;
        fs::remove_dir_all(src)?;
    } else {
        fs::copy(src, dest)?;
        fs::remove_file(src)?;
    }
    Ok(())
}

fn copy_dir(src: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

fn exchange_or_rename(staged: &Path, live: &Path) -> io::Result<()> {
    if live.symlink_metadata().is_err() {
        return rename_noreplace(staged, live);
    }
    if rename_exchange(staged, live).is_ok() {
        return Ok(());
    }
    // Two-rename fallback for filesystems without swap.
    let tmp = live.with_extension("sinkd-swap");
    fs::rename(live, &tmp)?;
    match fs::rename(staged, live) {
        Ok(()) => {
            fs::rename(&tmp, staged)?;
            Ok(())
        }
        Err(err) => {
            let _ = fs::rename(&tmp, live);
            Err(err)
        }
    }
}

fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    if rename_noreplace_sys(from, to).is_ok() {
        return Ok(());
    }
    if to.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination exists",
        ));
    }
    fs::rename(from, to)
}

pub(crate) fn rename_exchange(a: &Path, b: &Path) -> io::Result<()> {
    renameat_flags(a, b, exchange_flag())
}

fn rename_noreplace_sys(a: &Path, b: &Path) -> io::Result<()> {
    renameat_flags(a, b, noreplace_flag())
}

fn exchange_flag() -> u32 {
    #[cfg(target_os = "linux")]
    {
        libc::RENAME_EXCHANGE
    }
    #[cfg(target_os = "macos")]
    {
        libc::RENAME_SWAP
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

fn noreplace_flag() -> u32 {
    #[cfg(target_os = "linux")]
    {
        libc::RENAME_NOREPLACE
    }
    #[cfg(target_os = "macos")]
    {
        libc::RENAME_EXCL
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

fn renameat_flags(a: &Path, b: &Path, flags: u32) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let a = CString::new(a.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let b = CString::new(b.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let rc = unsafe {
            #[cfg(target_os = "linux")]
            {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    a.as_ptr(),
                    libc::AT_FDCWD,
                    b.as_ptr(),
                    flags,
                ) as i32
            }
            #[cfg(target_os = "macos")]
            {
                libc::renameatx_np(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), flags)
            }
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (a, b, flags);
        Err(io::Error::new(io::ErrorKind::Unsupported, "no swap"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{hash_bytes, Entry};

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
