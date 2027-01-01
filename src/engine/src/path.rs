//! Relative path checks shared by the client and the hub.

use std::path::{Component, Path, PathBuf};

/// Reject empty, absolute, parent, `.sinkd`, and conflict names.
pub fn safe_rel(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() || path.contains('\0') || path.starts_with('/') || path.starts_with('\\') {
        return Err("bad path".into());
    }
    let rel = Path::new(path);
    let mut out = PathBuf::new();
    for component in rel.components() {
        match component {
            Component::Normal(name) => {
                let text = name.to_string_lossy();
                if text == ".sinkd"
                    || text.contains(".sinkd-conflict-")
                    || text == "."
                    || text == ".."
                {
                    return Err("bad path".into());
                }
                out.push(name);
            }
            Component::CurDir => {}
            _ => return Err("bad path".into()),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("bad path".into());
    }
    Ok(out)
}

/// True when any parent of `rel` under `root` is a symlink.
#[must_use]
pub fn write_through_symlink(root: &Path, rel: &Path) -> bool {
    let mut cursor = root.to_path_buf();
    let mut parts = rel.components().peekable();
    while let Some(component) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        cursor.push(component);
        if cursor
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn rejects_escape_and_staging() {
        assert!(safe_rel("notes.md").is_ok());
        assert!(safe_rel("photos/reef.png").is_ok());
        assert!(safe_rel("../secret").is_err());
        assert!(safe_rel("/etc/passwd").is_err());
        assert!(safe_rel(".sinkd/anchors.toml").is_err());
        assert!(safe_rel("notes.md.sinkd-conflict-phone-1").is_err());
        assert!(safe_rel("").is_err());
    }

    #[test]
    fn refuses_write_through_symlinked_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("real")).unwrap();
        symlink(root.join("real"), root.join("link")).unwrap();
        assert!(write_through_symlink(root, Path::new("link/a.txt")));
        assert!(!write_through_symlink(root, Path::new("real/a.txt")));
    }
}
