//! Shared pieces for the sinkd client and server.

pub(crate) mod accounts;
mod auth;
mod control;
mod draft;
pub mod ignore;
mod paths;
pub mod rootfs;
mod session;

pub use accounts::{
    account_exists, admin_matches, admin_needs_claim, admin_needs_setup, admin_user, admit_user,
    claim_admin, create_admin, device_secret, fingerprint_sha256, issue_device, load_devices,
    normalize_user, remember_device_host, remove_device, set_password, store_admin_password,
    user_matches, Device,
};
pub use auth::{
    ensure_client_id, ensure_server_identity, ensure_web_cert, issue_client, load_client_bundle,
    load_peers, remove_peer, save_client_bundle, save_peer, secrets_eq, ClientBundle,
    ServerIdentity,
};
pub use control::{control_sockets, notify, request, serve, socket_path, status_json};
pub use draft::{
    client_config_path, load_client_draft, parse_client_draft, render_client_draft,
    save_client_draft, AnchorDraft, ClientDraft,
};
pub use ignore::Rules;
pub use paths::{
    anchor_id, anchor_key, bare_host, clean_typed, config_dir, expand, hex_encode, host_port,
    hostname, hub_name, random_bytes, runtime_dir, sanitize, state_dir, user_name,
    valid_anchor_key,
};
pub use rootfs::{check_owned_links, read_owned, read_owned_to_string, FileKind, Meta, Root};
pub use session::{open_session, Role};

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// `text` with control characters written out, so a name cannot drive a
/// terminal or start a log line. The `\uXXXX` form keeps JSON valid.
#[must_use]
pub fn printable(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() && c != '\t' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Watch {
    pub path: PathBuf,
    /// Path as typed in config or on the command line, before canonicalize.
    pub typed: String,
    pub ignore: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ServerSettings {
    pub sync_root: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub bind: String,
    pub zenoh_port: u16,
    pub data_port: u16,
    pub pair_port: u16,
    pub fixed_pair_code: Option<String>,
    pub web_port: u16,
    pub web_bind: String,
    pub web_tls: bool,
}

#[derive(Debug, Clone)]
pub struct ClientSettings {
    pub server: String,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub zenoh_port: u16,
    pub pair_port: u16,
    pub watches: Vec<Watch>,
    pub config_file: PathBuf,
    pub encryption: bool,
}

#[derive(Debug, Deserialize, Default)]
struct ServerFile {
    sync_root: Option<String>,
    bind: Option<String>,
    zenoh_port: Option<u16>,
    data_port: Option<u16>,
    pair_port: Option<u16>,
    web_port: Option<u16>,
    web_bind: Option<String>,
    web_tls: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum AnchorSpec {
    Path(String),
    Table {
        path: String,
        #[serde(default, alias = "excludes")]
        ignore: Vec<String>,
    },
}

#[derive(Debug, Deserialize, Default)]
struct ClientFile {
    server: Option<String>,
    zenoh_port: Option<u16>,
    pair_port: Option<u16>,
    anchors: Option<Vec<AnchorSpec>>,
    shares: Option<Vec<String>>,
    encryption: Option<bool>,
}

#[derive(Debug, Default)]
pub struct ServerOverrides {
    pub sync_root: Option<PathBuf>,
    pub bind: Option<String>,
    pub zenoh_port: Option<u16>,
    pub data_port: Option<u16>,
    pub pair_port: Option<u16>,
    pub state_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub fixed_pair_code: Option<String>,
    pub web_port: Option<u16>,
    pub web_bind: Option<String>,
    pub web_tls: Option<bool>,
}

#[derive(Debug, Default)]
pub struct ClientOverrides {
    pub server: Option<String>,
    pub anchors: Vec<PathBuf>,
    pub zenoh_port: Option<u16>,
    pub pair_port: Option<u16>,
    pub state_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
}

fn read_toml<T: for<'de> Deserialize<'de> + Default>(path: &std::path::Path) -> Result<T, String> {
    if !path.exists() {
        return Ok(T::default());
    }
    let text = read_owned_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn load_server(
    config: Option<&std::path::Path>,
    over: ServerOverrides,
) -> Result<ServerSettings, String> {
    let path = config.map_or_else(|| config_dir().join("server.toml"), PathBuf::from);
    let file = read_toml::<ServerFile>(&path)?;
    let sync_root = over
        .sync_root
        .or(file.sync_root.map(|s| expand(&s)))
        .unwrap_or_else(|| expand("~/sinkd-data"));
    let bind = over.bind.or(file.bind).unwrap_or_else(|| "::".to_string());
    Ok(ServerSettings {
        sync_root,
        state_dir: over.state_dir.unwrap_or_else(|| state_dir("sinkd-srv")),
        runtime_dir: over.runtime_dir.unwrap_or_else(runtime_dir),
        web_bind: over
            .web_bind
            .or(file.web_bind)
            .unwrap_or_else(|| bind.clone()),
        bind,
        zenoh_port: over.zenoh_port.or(file.zenoh_port).unwrap_or(7447),
        data_port: over.data_port.or(file.data_port).unwrap_or(7448),
        pair_port: over.pair_port.or(file.pair_port).unwrap_or(7449),
        fixed_pair_code: over.fixed_pair_code,
        web_port: over.web_port.or(file.web_port).unwrap_or(7450),
        web_tls: over.web_tls.or(file.web_tls).unwrap_or(true),
    })
}

pub fn load_client(
    config: Option<&std::path::Path>,
    over: ClientOverrides,
) -> Result<ClientSettings, String> {
    let path = config.map_or_else(|| config_dir().join("client.toml"), PathBuf::from);
    let file = read_toml::<ClientFile>(&path)?;
    let state = over.state_dir.clone().unwrap_or_else(|| state_dir("sinkd"));
    let file_watches = watches_from_file(&file);
    let server = over
        .server
        .or_else(|| file.server.clone())
        .or_else(|| remembered_host(&state))
        .ok_or_else(|| {
            "no server set; pass --server, set it in client.toml, or run `sinkd pair <host>`"
                .to_string()
        })?;
    if file
        .shares
        .as_ref()
        .is_some_and(|shares| !shares.is_empty())
    {
        log::warn!("shares in client.toml are ignored; per-user shares come later");
    }
    let watches = if over.anchors.is_empty() {
        file_watches
    } else {
        let mut out = Vec::new();
        for path in over.anchors {
            if let Some(watch) = watch_for_path(&file_watches, &path) {
                out.push(watch);
            } else {
                out.push(Watch {
                    typed: path.to_string_lossy().into_owned(),
                    path,
                    ignore: Vec::new(),
                });
            }
        }
        out
    };
    Ok(ClientSettings {
        server,
        state_dir: state,
        runtime_dir: over.runtime_dir.unwrap_or_else(runtime_dir),
        zenoh_port: over.zenoh_port.or(file.zenoh_port).unwrap_or(7447),
        pair_port: over.pair_port.or(file.pair_port).unwrap_or(7449),
        watches,
        config_file: path,
        encryption: file.encryption.unwrap_or(false),
    })
}

fn watches_from_file(file: &ClientFile) -> Vec<Watch> {
    let mut out = Vec::new();
    for spec in file.anchors.clone().unwrap_or_default() {
        let (path, ignore) = match spec {
            AnchorSpec::Path(path) => (path, Vec::new()),
            AnchorSpec::Table { path, ignore } => (path, ignore),
        };
        out.push(Watch {
            path: expand(&path),
            typed: path,
            ignore,
        });
    }
    out
}

fn watch_for_path(file_watches: &[Watch], path: &Path) -> Option<Watch> {
    file_watches
        .iter()
        .find(|watch| paths_match(&watch.path, path))
        .cloned()
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn pair_code_path(state: &std::path::Path) -> PathBuf {
    state.join("pair_code")
}

pub fn write_pair_code(state: &std::path::Path, code: &str) -> Result<(), String> {
    atomic_write(&pair_code_path(state), format!("{code}\n").as_bytes())
}

#[must_use]
pub fn read_pair_code(state: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(pair_code_path(state)).ok()?;
    let code: String = text.chars().filter(char::is_ascii_digit).take(6).collect();
    (code.len() == 6).then_some(code)
}

pub fn clear_pair_code(state: &std::path::Path) {
    let _ = std::fs::remove_file(pair_code_path(state));
}

pub fn remembered_host(state: &std::path::Path) -> Option<String> {
    read_owned_to_string(&state.join("server_host"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod anchor_parse {
    use std::path::PathBuf;

    use super::load_client;

    #[test]
    fn cli_anchor_keeps_file_ignore_when_paths_match() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("client.toml");
        std::fs::write(
            &cfg,
            "server = \"hub\"\n[[anchors]]\npath = \"/data\"\nignore = [\"skip/\"]\n",
        )
        .unwrap();
        let settings = load_client(
            Some(&cfg),
            super::ClientOverrides {
                anchors: vec![PathBuf::from("/data")],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(settings.watches[0].ignore, ["skip/"]);
    }

    /// Needs root to hand a link to another user; passes without checking otherwise.
    #[test]
    fn config_behind_another_users_link_is_refused() {
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.toml");
        let link = dir.path().join("client.toml");
        std::fs::write(&real, "server = \"hub\"\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        std::os::unix::fs::lchown(&link, Some(65534), None).unwrap();
        assert!(load_client(Some(&link), super::ClientOverrides::default()).is_err());
    }

    #[test]
    fn excludes_alias_parses_as_ignore() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("client.toml");
        std::fs::write(
            &cfg,
            "server = \"hub\"\n[[anchors]]\npath = \"/data\"\nexcludes = [\"old/\"]\n",
        )
        .unwrap();
        let settings = load_client(Some(&cfg), super::ClientOverrides::default()).unwrap();
        assert_eq!(settings.watches[0].ignore, ["old/"]);
    }

    #[test]
    fn table_keeps_ignore_and_a_string_list_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("client.toml");
        std::fs::write(
            &cfg,
            "server = \"hub\"\n[[anchors]]\npath = \"/data\"\nignore = [\"skip/\"]\n",
        )
        .unwrap();
        let settings = load_client(Some(&cfg), super::ClientOverrides::default()).unwrap();
        assert_eq!(settings.watches[0].ignore, ["skip/"]);

        std::fs::write(&cfg, "server = \"hub\"\nanchors = [\"/data\"]\n").unwrap();
        let settings = load_client(Some(&cfg), super::ClientOverrides::default()).unwrap();
        assert_eq!(settings.watches[0].ignore, Vec::<String>::new());
    }
}
