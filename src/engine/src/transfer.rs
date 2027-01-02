//! Byte transfer on a stream the caller already holds.

use std::path::{Path, PathBuf};

use sinkd_core::{Root, Rules};

use crate::apply::stage_dir;
use crate::jobs::{self, Cancel, Opts, Stats, TransferSide};

/// Copy the live file into staging so a later receive can delta against it.
pub fn seed_delta(live: &Path, dest: &Path, paths: &[String]) -> Result<(), String> {
    jobs::seed_delta(live, dest, paths)
}

/// Pull, Push, or Get bytes on a socket the caller opened or accepted.
#[allow(clippy::too_many_arguments)]
pub fn transfer(
    socket: &std::net::TcpStream,
    side: TransferSide,
    dir: &Path,
    paths: &[String],
    rules: Rules,
    progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
    cancel: Option<&Cancel>,
    key: Option<[u8; 16]>,
    from_server: bool,
) -> Result<Stats, String> {
    jobs::sync_socket_paths(
        socket,
        side,
        dir,
        Opts::default(),
        rules,
        paths,
        progress,
        cancel,
        key,
        from_server,
    )
}

/// Create hub `.sinkd/stage` and return that directory. A link on the way is refused.
fn prepare_hub_stage(sync_root: &Path, dir: &Path) -> Result<PathBuf, String> {
    let failed = |err: &dyn std::fmt::Display| format!("{}: {err}", dir.display());
    let rel = dir.strip_prefix(sync_root).map_err(|e| failed(&e))?;
    Root::open(sync_root)
        .and_then(|top| top.dir(rel))
        .and_then(|folder| folder.create_dir_all(".sinkd/stage"))
        .map_err(|e| failed(&e))?;
    Ok(stage_dir(dir))
}

/// A path for reading `src` that a later change under the sync root cannot
/// redirect. The handle keeps it valid; systems without one get `src` itself.
fn pin_source(sync_root: &Path, src: &Path) -> Result<(PathBuf, Option<Root>), String> {
    let failed = |err: std::io::Error| format!("{}: {err}", src.display());
    let rel = src.strip_prefix(sync_root).map_err(|e| e.to_string())?;
    let top = Root::open(sync_root).map_err(failed)?;
    let meta = top.metadata(rel).map_err(failed)?;
    let (holder, name) = if meta.is_dir() {
        (top.dir(rel).map_err(failed)?, None)
    } else if meta.is_file() {
        let parent = rel.parent().unwrap_or(Path::new(""));
        (top.dir(parent).map_err(failed)?, rel.file_name())
    } else {
        return Err(format!("{}: not a file", src.display()));
    };
    let Some(mut path) = holder.pinned_path() else {
        return Ok((src.to_path_buf(), None));
    };
    // "." makes libreflect enter the folder instead of sending the handle's link.
    path.push(name.unwrap_or(".".as_ref()));
    Ok((path, Some(holder)))
}

/// Hub data job after accept, token read, and permit lookup. `dir` is below
/// `sync_root`, and nothing between them is reached through a link.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub fn hub_transfer(
    socket: &std::net::TcpStream,
    sync_root: &Path,
    dir: &Path,
    staging: bool,
    client_sends: bool,
    delete: bool,
    update_only: bool,
    paths: &[String],
    ignore: &[String],
    key: Option<[u8; 16]>,
) -> Result<Stats, String> {
    let (transfer_dir, _pinned) = if staging {
        (prepare_hub_stage(sync_root, dir)?, None)
    } else {
        pin_source(sync_root, dir)?
    };
    if staging && client_sends {
        seed_delta(dir, &transfer_dir, paths)?;
    }
    let side = if client_sends {
        TransferSide::Receive
    } else {
        TransferSide::Send
    };
    let rules = Rules::load(&transfer_dir, ignore);
    jobs::sync_socket_paths(
        socket,
        side,
        &transfer_dir,
        Opts {
            delete,
            update_only,
        },
        rules,
        paths,
        None,
        None,
        key,
        true,
    )
}

/// Receive a Get into `.{name}.sinkd-part`, then rename onto `out`.
pub fn get(
    socket: &std::net::TcpStream,
    out: &Path,
    dir: bool,
    progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
    cancel: Option<&Cancel>,
    key: Option<[u8; 16]>,
) -> Result<Stats, String> {
    let staging = staging_for(out)?;
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    }
    std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    let copied = (|| {
        let stats = jobs::sync_socket_keyed(
            socket,
            TransferSide::Receive,
            &staging,
            Opts::default(),
            Rules::default(),
            progress,
            cancel,
            key,
            false,
        )?;
        place_download(&staging, out, dir)?;
        Ok(stats)
    })();
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    copied
}

pub(crate) fn staging_for(out: &Path) -> Result<PathBuf, String> {
    let name = out
        .file_name()
        .ok_or_else(|| format!("{} has no name", out.display()))?;
    let parent = match out.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    Ok(parent.join(format!(".{}.sinkd-part", name.to_string_lossy())))
}

/// A file download is one entry, moved to `out`. A directory download is the staging directory itself.
pub(crate) fn place_download(staging: &Path, out: &Path, dir: bool) -> Result<(), String> {
    if out.exists() {
        return Err(format!("{} already exists", out.display()));
    }
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }
    if dir {
        return std::fs::rename(staging, out).map_err(|e| format!("{}: {e}", out.display()));
    }
    let mut found = None;
    for entry in std::fs::read_dir(staging).map_err(|e| format!("{}: {e}", staging.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        if found.is_some() {
            return Err("hub sent more than one file".into());
        }
        found = Some(entry.path());
    }
    let found = found.ok_or_else(|| "hub sent no file".to_string())?;
    std::fs::rename(&found, out).map_err(|e| format!("{}: {e}", out.display()))?;
    let _ = std::fs::remove_dir_all(staging);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use sinkd_core::Rules;

    use super::{hub_transfer, place_download};

    /// A connected pair whose far end is already closed.
    fn closed_peer() -> std::net::TcpStream {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let near = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        drop(listener.accept().unwrap());
        near
    }

    #[test]
    fn hub_staging_is_not_made_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (sync, outside) = (tmp.path().join("sync"), tmp.path().join("outside"));
        fs::create_dir_all(sync.join("tony/notes")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, sync.join("tony/notes/.sinkd")).unwrap();
        let got = hub_transfer(
            &closed_peer(),
            &sync,
            &sync.join("tony/notes"),
            true,
            true,
            false,
            false,
            &["a".into()],
            &[],
            None,
        );
        assert!(got.is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
    }

    #[test]
    fn hub_does_not_send_from_behind_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (sync, outside) = (tmp.path().join("sync"), tmp.path().join("outside"));
        let got_dir = tmp.path().join("got");
        fs::create_dir_all(sync.join("tony/notes")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&got_dir).unwrap();
        fs::write(outside.join("private"), "private").unwrap();
        std::os::unix::fs::symlink(&outside, sync.join("tony/notes/door")).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let near = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (far, _) = listener.accept().unwrap();
        let into = got_dir.clone();
        let receiver = std::thread::spawn(move || {
            let side = crate::TransferSide::Receive;
            super::transfer(&far, side, &into, &[], Rules::default(), None, None, None, false)
        });
        let got = hub_transfer(
            &near,
            &sync,
            &sync.join("tony/notes/door/private"),
            false,
            false,
            false,
            false,
            &[],
            &[],
            None,
        );
        drop(near);
        let _ = receiver.join().unwrap();
        assert!(got.is_err(), "{got:?}");
        assert!(!got_dir.join("private").exists(), "sent from outside the sync root");
    }

    #[test]
    fn a_file_is_renamed_and_a_directory_is_the_staging_dir() {
        let tmp = std::env::temp_dir().join(format!("sinkd-place-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let staging = tmp.join("stage");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("note.txt"), "hi").unwrap();
        let out = tmp.join("saved.txt");
        place_download(&staging, &out, false).unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"hi");
        assert!(!staging.exists());

        let staging = tmp.join("dir-stage");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("a.txt"), "a").unwrap();
        let out = tmp.join("pics");
        place_download(&staging, &out, true).unwrap();
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"a");
        let _ = fs::remove_dir_all(&tmp);
    }
}
