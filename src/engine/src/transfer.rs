//! Byte transfer on a stream the caller already holds.

use std::path::{Path, PathBuf};

use sinkd_core::Rules;

use crate::apply::stage_dir;
use crate::jobs::{self, Cancel, Opts, Stats, TransferSide};

/// Copy the live file into staging so a later receive can delta against it.
pub fn seed_delta(live: &Path, dest: &Path, paths: &[String]) -> Result<(), String> {
    jobs::seed_delta(live, dest, paths)
}

/// Create hub `.sinkd/stage` and return that directory.
pub fn prepare_hub_stage(live: &Path) -> Result<PathBuf, String> {
    let stage = stage_dir(live);
    std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
    Ok(stage)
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

/// Hub data job after accept, token read, and permit lookup.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub fn hub_transfer(
    socket: &std::net::TcpStream,
    dir: &Path,
    staging: bool,
    client_sends: bool,
    delete: bool,
    update_only: bool,
    paths: &[String],
    rules: Rules,
    key: Option<[u8; 16]>,
) -> Result<Stats, String> {
    let transfer_dir = if staging {
        prepare_hub_stage(dir)?
    } else {
        dir.to_path_buf()
    };
    if staging && client_sends {
        seed_delta(dir, &transfer_dir, paths)?;
    }
    let side = if client_sends {
        TransferSide::Receive
    } else {
        TransferSide::Send
    };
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

    use super::place_download;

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
