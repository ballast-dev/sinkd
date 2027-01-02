//! One indexed path: kind, content hash, size, and executable bit.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    File,
    Symlink,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub kind: Kind,
    pub hash: [u8; 32],
    pub size: u64,
    pub exec: bool,
    #[serde(default)]
    pub target: String,
}

impl Entry {
    #[must_use]
    pub fn file(hash: [u8; 32], size: u64, exec: bool) -> Self {
        Self {
            kind: Kind::File,
            hash,
            size,
            exec,
            target: String::new(),
        }
    }

    #[must_use]
    pub fn dir() -> Self {
        Self {
            kind: Kind::Dir,
            hash: [0; 32],
            size: 0,
            exec: true,
            target: String::new(),
        }
    }

    #[must_use]
    pub fn symlink(target: String) -> Self {
        let hash = hash_bytes(target.as_bytes());
        let size = target.len() as u64;
        Self {
            kind: Kind::Symlink,
            hash,
            size,
            exec: false,
            target,
        }
    }

    #[must_use]
    pub fn same_content(&self, other: &Self) -> bool {
        self.kind == other.kind && self.hash == other.hash && self.exec == other.exec
    }
}

#[must_use]
pub fn hash_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn hash_file(path: &Path) -> io::Result<([u8; 32], u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut size = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((hasher.finalize().into(), size))
}

pub fn entry_from_path(path: &Path) -> io::Result<Entry> {
    let meta = fs::symlink_metadata(path)?;
    let exec = is_exec(&meta);
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path)?;
        let target = target.into_os_string().into_string().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "the link target is not UTF-8")
        })?;
        return Ok(Entry::symlink(target));
    }
    if meta.is_dir() {
        return Ok(Entry::dir());
    }
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported file type",
        ));
    }
    let (hash, size) = hash_file(path)?;
    Ok(Entry::file(hash, size, exec))
}

fn is_exec(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_hash_is_stable() {
        assert_eq!(
            hash_bytes(b""),
            [
                0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
                0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
                0x78, 0x52, 0xb8, 0x55
            ]
        );
    }
}
