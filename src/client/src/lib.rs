//! Watches anchors, asks the server for a token, and runs libreflect on a TCP socket.

mod daemon;
mod folders;
pub mod hub;
mod link;
mod pair;
mod status;

pub use daemon::{
    pause_running, reload_running, resume_running, run, status_running, stop_running,
};
pub use folders::{add_folder, ensure_default_anchor, list_folders, refuse_overlap, remove_folder};
pub use hub::{anchors, get, list, HubClient, Listing};
pub use pair::{hub_fingerprint, pair, pair_link_fingerprint, pair_with, parse_pair_target, PairRequest};
pub use sinkd_core::{load_client, ClientOverrides};
pub use sinkd_proto::{AnchorInfo, EntryInfo};
pub use sinkd_reflect::Cancel;
pub(crate) use daemon::key_of;
pub(crate) use link::rpc_call;

use std::path::{Path, PathBuf};

use sinkd_core::{config_dir, remembered_host};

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
pub fn place_download(staging: &Path, out: &Path, dir: bool) -> Result<(), String> {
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

pub(crate) fn list_endpoint(
    config: Option<&Path>,
    state: &Path,
    server_override: Option<String>,
) -> Result<(String, u16), String> {
    #[derive(serde::Deserialize, Default)]
    struct File {
        server: Option<String>,
        zenoh_port: Option<u16>,
    }
    let path = config.map_or_else(|| config_dir().join("client.toml"), PathBuf::from);
    let file = if path.exists() {
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        toml::from_str::<File>(&text).map_err(|e| format!("{}: {e}", path.display()))?
    } else {
        File::default()
    };
    let server = server_override
        .or(file.server)
        .or_else(|| remembered_host(state))
        .ok_or_else(|| {
            "no server set; pass --server, set it in client.toml, or run `sinkd pair <host>`"
                .to_string()
        })?;
    Ok((server, file.zenoh_port.unwrap_or(7447)))
}

#[cfg(test)]
mod pair_target {
    use crate::parse_pair_target;

    #[test]
    fn uri_carries_host_port_and_code() {
        let (host, port, code) =
            parse_pair_target("sinkd://nas.local:7449?code=123456", 1, None).unwrap();
        assert_eq!(host, "nas.local");
        assert_eq!(port, 7449);
        assert_eq!(code.as_deref(), Some("123456"));
    }

    #[test]
    fn a_bracketed_address_keeps_the_host() {
        let (host, port, code) =
            parse_pair_target("sinkd://[::1]:7449?code=123456", 1, None).unwrap();
        assert_eq!(host, "::1");
        assert_eq!(port, 7449);
        assert_eq!(code.as_deref(), Some("123456"));
    }

    #[test]
    fn a_plain_host_keeps_the_given_port_and_code() {
        let (host, port, code) =
            parse_pair_target("nas.local", 7449, Some("000111".into())).unwrap();
        assert_eq!(host, "nas.local");
        assert_eq!(port, 7449);
        assert_eq!(code.as_deref(), Some("000111"));
    }
}

#[cfg(test)]
mod place {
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
