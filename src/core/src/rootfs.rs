//! File access below a directory handle that never follows a symlink.
//!
//! Every path given to a [`Root`] is opened one component at a time with
//! `O_NOFOLLOW`, so a link planted or swapped in under the root cannot redirect
//! an operation outside it. The root's own path is trusted and may contain links.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

const DIR_FLAGS: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// `lstat` of one entry.
#[derive(Debug, Clone, Copy)]
pub struct Meta {
    pub kind: FileKind,
    pub mode: u32,
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub inode: u64,
}

impl Meta {
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Dir
    }

    #[must_use]
    pub fn is_file(&self) -> bool {
        self.kind == FileKind::File
    }

    #[must_use]
    pub fn is_symlink(&self) -> bool {
        self.kind == FileKind::Symlink
    }
}

/// An open directory. Relative paths may only name things below it.
#[derive(Debug)]
pub struct Root {
    fd: OwnedFd,
}

impl Root {
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = c_path(path.as_os_str())?;
        let fd = check(unsafe { libc::open(path.as_ptr(), DIR_FLAGS) })?;
        Ok(Self::adopt(fd))
    }

    fn adopt(fd: i32) -> Self {
        Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        }
    }

    fn fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    /// A path that leads to this exact directory for as long as the handle lives,
    /// for code that only takes paths. `None` where the system offers none.
    #[must_use]
    pub fn pinned_path(&self) -> Option<PathBuf> {
        cfg!(target_os = "linux").then(|| PathBuf::from(format!("/proc/self/fd/{}", self.fd())))
    }

    fn child(&self, name: &CStr) -> io::Result<Self> {
        let flags = DIR_FLAGS | libc::O_NOFOLLOW;
        match check(unsafe { libc::openat(self.fd(), name.as_ptr(), flags) }) {
            Ok(fd) => Ok(Self::adopt(fd)),
            // Some systems say "link loop" for a link where a directory was wanted.
            Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
                Err(io::Error::from_raw_os_error(libc::ENOTDIR))
            }
            Err(err) => Err(err),
        }
    }

    fn again(&self) -> io::Result<Self> {
        self.child(c".")
    }

    /// The directory at `rel`; the empty path is this one.
    pub fn dir(&self, rel: impl AsRef<Path>) -> io::Result<Self> {
        let mut here = self.again()?;
        for name in parts(rel.as_ref())? {
            here = here.child(&name)?;
        }
        Ok(here)
    }

    /// Like [`Root::dir`], making the directories that are missing.
    pub fn create_dir_all(&self, rel: impl AsRef<Path>) -> io::Result<Self> {
        let mut here = self.again()?;
        for name in parts(rel.as_ref())? {
            here = match here.child(&name) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    match check(unsafe { libc::mkdirat(here.fd(), name.as_ptr(), 0o777) }) {
                        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
                        _ => here.child(&name)?,
                    }
                }
                other => other?,
            };
        }
        Ok(here)
    }

    /// The directory holding `rel`, and `rel`'s own name.
    fn parent(&self, rel: &Path) -> io::Result<(Self, CString)> {
        let mut names = parts(rel)?;
        let name = names.pop().ok_or_else(bad_path)?;
        let mut here = self.again()?;
        for dir in names {
            here = here.child(&dir)?;
        }
        Ok((here, name))
    }

    pub fn metadata(&self, rel: impl AsRef<Path>) -> io::Result<Meta> {
        let rel = rel.as_ref();
        if parts(rel)?.is_empty() {
            return stat_at(self.fd(), c".");
        }
        let (dir, name) = self.parent(rel)?;
        stat_at(dir.fd(), &name)
    }

    fn open_at(&self, rel: &Path, flags: i32) -> io::Result<File> {
        let (dir, name) = self.parent(rel)?;
        // Never block on a pipe that took the place of a file.
        let flags = flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let mode: libc::c_uint = 0o666;
        let fd = check(unsafe { libc::openat(dir.fd(), name.as_ptr(), flags, mode) })?;
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub fn open_file(&self, rel: impl AsRef<Path>) -> io::Result<File> {
        self.open_at(rel.as_ref(), libc::O_RDONLY)
    }

    /// Create or empty a file for writing.
    pub fn create_file(&self, rel: impl AsRef<Path>) -> io::Result<File> {
        self.open_at(rel.as_ref(), libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC)
    }

    pub fn read_link(&self, rel: impl AsRef<Path>) -> io::Result<OsString> {
        let (dir, name) = self.parent(rel.as_ref())?;
        let mut buf = vec![0_u8; 256];
        loop {
            let len = unsafe {
                libc::readlinkat(dir.fd(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len())
            };
            let len = usize::try_from(len).map_err(|_| io::Error::last_os_error())?;
            if len < buf.len() {
                buf.truncate(len);
                return Ok(OsString::from_vec(buf));
            }
            buf.resize(buf.len() * 2, 0);
        }
    }

    /// Names in the directory at `rel`, sorted, without `.` and `..`.
    pub fn list(&self, rel: impl AsRef<Path>) -> io::Result<Vec<OsString>> {
        let dir = self.dir(rel)?;
        let fd = check(unsafe { libc::dup(dir.fd()) })?;
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let err = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(err);
        }
        let mut names = Vec::new();
        let failed = loop {
            clear_errno();
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                let err = io::Error::last_os_error();
                break (err.raw_os_error() != Some(0)).then_some(err);
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_os_string());
            }
        };
        unsafe { libc::closedir(stream) };
        if let Some(err) = failed {
            return Err(err);
        }
        names.sort();
        Ok(names)
    }

    pub fn symlink(&self, target: impl AsRef<OsStr>, rel: impl AsRef<Path>) -> io::Result<()> {
        let target = c_path(target.as_ref())?;
        let (dir, name) = self.parent(rel.as_ref())?;
        check(unsafe { libc::symlinkat(target.as_ptr(), dir.fd(), name.as_ptr()) }).map(drop)
    }

    fn unlink(&self, rel: &Path, flags: i32) -> io::Result<()> {
        let (dir, name) = self.parent(rel)?;
        check(unsafe { libc::unlinkat(dir.fd(), name.as_ptr(), flags) }).map(drop)
    }

    pub fn remove_file(&self, rel: impl AsRef<Path>) -> io::Result<()> {
        self.unlink(rel.as_ref(), 0)
    }

    /// Only an empty directory.
    pub fn remove_dir(&self, rel: impl AsRef<Path>) -> io::Result<()> {
        self.unlink(rel.as_ref(), libc::AT_REMOVEDIR)
    }

    /// Whatever is at `rel`, with everything below it. Missing is fine.
    pub fn remove_tree(&self, rel: impl AsRef<Path>) -> io::Result<()> {
        let rel = rel.as_ref();
        let meta = match self.metadata(rel) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        if !meta.is_dir() {
            return self.remove_file(rel);
        }
        let dir = self.dir(rel)?;
        for name in dir.list("")? {
            dir.remove_tree(Path::new(&name))?;
        }
        self.remove_dir(rel)
    }

    /// Give the file or link at `rel` a second name, without following it.
    pub fn hard_link(
        &self,
        rel: impl AsRef<Path>,
        to: &Self,
        to_rel: impl AsRef<Path>,
    ) -> io::Result<()> {
        let (from, name) = self.parent(rel.as_ref())?;
        let (into, new) = to.parent(to_rel.as_ref())?;
        check(unsafe { libc::linkat(from.fd(), name.as_ptr(), into.fd(), new.as_ptr(), 0) })
            .map(drop)
    }

    pub fn rename(
        &self,
        rel: impl AsRef<Path>,
        to: &Self,
        to_rel: impl AsRef<Path>,
    ) -> io::Result<()> {
        let (from, name) = self.parent(rel.as_ref())?;
        let (into, new) = to.parent(to_rel.as_ref())?;
        check(unsafe { libc::renameat(from.fd(), name.as_ptr(), into.fd(), new.as_ptr()) })
            .map(drop)
    }

    /// Fails when the destination exists.
    pub fn rename_noreplace(
        &self,
        rel: impl AsRef<Path>,
        to: &Self,
        to_rel: impl AsRef<Path>,
    ) -> io::Result<()> {
        let (rel, to_rel) = (rel.as_ref(), to_rel.as_ref());
        match self.rename_flags(rel, to, to_rel, NOREPLACE) {
            Err(err) if err.kind() != io::ErrorKind::AlreadyExists => {
                // The filesystem has no atomic form.
                if to.metadata(to_rel).is_ok() {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                self.rename(rel, to, to_rel)
            }
            other => other,
        }
    }

    /// Swap the two names atomically. Both must exist.
    pub fn exchange(
        &self,
        rel: impl AsRef<Path>,
        to: &Self,
        to_rel: impl AsRef<Path>,
    ) -> io::Result<()> {
        self.rename_flags(rel.as_ref(), to, to_rel.as_ref(), EXCHANGE)
    }

    fn rename_flags(&self, rel: &Path, to: &Self, to_rel: &Path, flags: u32) -> io::Result<()> {
        let (from, name) = self.parent(rel)?;
        let (into, new) = to.parent(to_rel)?;
        #[cfg(target_os = "linux")]
        let code = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                from.fd(),
                name.as_ptr(),
                into.fd(),
                new.as_ptr(),
                flags,
            )
        };
        #[cfg(target_os = "macos")]
        let code =
            unsafe { libc::renameatx_np(from.fd(), name.as_ptr(), into.fd(), new.as_ptr(), flags) };
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(target_os = "linux")]
const NOREPLACE: u32 = libc::RENAME_NOREPLACE;
#[cfg(target_os = "macos")]
const NOREPLACE: u32 = libc::RENAME_EXCL;
#[cfg(target_os = "linux")]
const EXCHANGE: u32 = libc::RENAME_EXCHANGE;
#[cfg(target_os = "macos")]
const EXCHANGE: u32 = libc::RENAME_SWAP;

fn check(code: i32) -> io::Result<i32> {
    if code < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(code)
    }
}

fn bad_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "bad path")
}

fn c_path(text: &OsStr) -> io::Result<CString> {
    CString::new(text.as_bytes()).map_err(|_| bad_path())
}

/// Plain names only: no root and no `..`.
fn parts(rel: &Path) -> io::Result<Vec<CString>> {
    rel.components()
        .map(|part| match part {
            Component::Normal(name) => c_path(name),
            _ => Err(bad_path()),
        })
        .collect()
}

#[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
fn stat_at(dir: i32, name: &CStr) -> io::Result<Meta> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    check(unsafe { libc::fstatat(dir, name.as_ptr(), &raw mut stat, libc::AT_SYMLINK_NOFOLLOW) })?;
    let mode = u32::from(stat.st_mode);
    let format = mode & u32::from(libc::S_IFMT);
    let kind = if format == u32::from(libc::S_IFREG) {
        FileKind::File
    } else if format == u32::from(libc::S_IFDIR) {
        FileKind::Dir
    } else if format == u32::from(libc::S_IFLNK) {
        FileKind::Symlink
    } else {
        FileKind::Other
    };
    let nanos = |secs: i64, extra: i64| secs.saturating_mul(1_000_000_000).saturating_add(extra);
    Ok(Meta {
        kind,
        mode,
        size: u64::try_from(stat.st_size).unwrap_or(0),
        mtime_ns: nanos(stat.st_mtime as i64, stat.st_mtime_nsec as i64),
        ctime_ns: nanos(stat.st_ctime as i64, stat.st_ctime_nsec as i64),
        inode: stat.st_ino as u64,
    })
}

fn clear_errno() {
    #[cfg(target_os = "linux")]
    unsafe {
        *libc::__errno_location() = 0;
    }
    #[cfg(target_os = "macos")]
    unsafe {
        *libc::__error() = 0;
    }
}

/// Read a config or secret file, following a link only when root or this user owns it.
pub fn read_owned(path: &Path) -> io::Result<Vec<u8>> {
    check_owned_links(path)?;
    std::fs::read(path)
}

pub fn read_owned_to_string(path: &Path) -> io::Result<String> {
    check_owned_links(path)?;
    std::fs::read_to_string(path)
}

/// Fails when a link on the way to `path` belongs to another user.
pub fn check_owned_links(path: &Path) -> io::Result<()> {
    let me = unsafe { libc::geteuid() };
    let mut seen = PathBuf::new();
    let mut rest: Vec<OsString> = path
        .components()
        .rev()
        .map(|part| part.as_os_str().to_os_string())
        .collect();
    let mut links = 0;
    while let Some(part) = rest.pop() {
        seen.push(&part);
        let meta = std::fs::symlink_metadata(&seen)?;
        if !meta.file_type().is_symlink() {
            continue;
        }
        let owner = std::os::unix::fs::MetadataExt::uid(&meta);
        links += 1;
        if (owner != 0 && owner != me) || links > 40 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is a link owned by another user", seen.display()),
            ));
        }
        let target = std::fs::read_link(&seen)?;
        seen.pop();
        rest.extend(
            target
                .components()
                .rev()
                .map(|part| part.as_os_str().to_os_string()),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn nothing_below_the_root_follows_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        let inside = tmp.path().join("inside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(inside.join("real")).unwrap();
        fs::write(outside.join("secret"), b"s").unwrap();
        fs::write(inside.join("real/a"), b"a").unwrap();
        symlink(&outside, inside.join("link")).unwrap();
        symlink(outside.join("secret"), inside.join("leaf")).unwrap();
        let root = Root::open(&inside).unwrap();

        assert!(root.open_file("real/a").is_ok());
        assert!(root.dir("link").is_err());
        assert!(root.open_file("link/secret").is_err());
        assert!(root.open_file("leaf").is_err());
        assert!(root.create_file("leaf").is_err());
        assert!(root.create_file("link/new").is_err());
        assert!(root.create_dir_all("link/new").is_err());
        assert!(root.remove_file("link/secret").is_err());
        assert!(root.open_file("../outside/secret").is_err());
        assert!(root.metadata("leaf").unwrap().is_symlink());
        assert_eq!(root.list("").unwrap(), ["leaf", "link", "real"]);

        root.remove_tree("link").unwrap();
        root.remove_tree("leaf").unwrap();
        assert_eq!(fs::read(outside.join("secret")).unwrap(), b"s");
    }

    #[test]
    fn own_links_to_config_are_followed() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("real.toml"), b"x").unwrap();
        symlink("real.toml", tmp.path().join("link.toml")).unwrap();
        assert_eq!(read_owned(&tmp.path().join("link.toml")).unwrap(), b"x");
        assert!(read_owned(&tmp.path().join("none.toml")).is_err());
    }
}
