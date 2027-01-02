//! Watches anchors, asks the server for a token, and hands the data socket to the engine.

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
pub use sinkd_engine::Cancel;
pub use sinkd_proto::{AnchorInfo, EntryInfo};
pub(crate) use daemon::key_of;
pub(crate) use link::rpc_call;

use std::path::{Path, PathBuf};

use sinkd_core::{config_dir, remembered_host};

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
            sinkd_core::read_owned_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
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
