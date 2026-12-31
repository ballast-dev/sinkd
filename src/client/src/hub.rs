//! Typed hub browse and download. One Zenoh session, reused until `close`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sinkd_core::{load_client_bundle, open_session, ClientBundle, Role};
use sinkd_proto::{rpc_key, AnchorInfo, Body, EntryInfo, Reply, Request, VERSION};
use sinkd_reflect::{sync_socket_keyed, Cancel, Opts, Side, Stats};

use crate::{list_endpoint, place_download, rpc_call, staging_for};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub head: u64,
    pub entries: Vec<EntryInfo>,
}

pub struct HubClient {
    session: zenoh::Session,
    bundle: ClientBundle,
    server: String,
    rpc: String,
    encryption: bool,
}

impl HubClient {
    pub async fn open(
        config: Option<&Path>,
        state: &Path,
        server_override: Option<String>,
    ) -> Result<Self, String> {
        let (server, port) = list_endpoint(config, state, server_override)?;
        let bundle = load_client_bundle(state)?;
        let session = open_session(
            &bundle.ca_pem,
            &bundle.cert_pem,
            &bundle.key_pem,
            Role::Client {
                host: &server,
                port,
            },
        )
        .await?;
        let rpc = rpc_key(&bundle.server_id);
        let encryption = sinkd_core::load_client_draft(
            &config.map_or_else(sinkd_core::client_config_path, PathBuf::from),
        )
        .is_ok_and(|draft| draft.encryption);
        Ok(Self {
            session,
            bundle,
            server,
            rpc,
            encryption,
        })
    }

    pub async fn close(self) -> Result<(), String> {
        self.session.close().await.map_err(|e| e.to_string())
    }

    pub async fn drop_anchor(&self, name: String, delete: bool) -> Result<(), String> {
        match self.rpc(Body::Drop { name, delete }).await? {
            Reply::Ok => Ok(()),
            Reply::Failed { message } => Err(message),
            _ => Err("unexpected reply".into()),
        }
    }

    pub async fn anchors(&self) -> Result<Vec<AnchorInfo>, String> {
        match self.rpc(Body::Anchors).await? {
            Reply::Anchors(anchors) => Ok(anchors),
            Reply::Failed { message } => Err(message),
            _ => Err("unexpected reply".into()),
        }
    }

    pub async fn list(&self, anchor_key: &str, dir: &str) -> Result<Listing, String> {
        match self
            .rpc(Body::List {
                anchor_key: anchor_key.to_string(),
                dir: dir.to_string(),
            })
            .await?
        {
            Reply::Listing { head, entries } => Ok(Listing { head, entries }),
            Reply::Failed { message } => Err(message),
            _ => Err("unexpected reply".into()),
        }
    }

    pub async fn get(
        &self,
        anchor_key: String,
        path: String,
        out: &Path,
        progress: impl Fn(u64, u64) + Send + Sync + 'static,
        cancel: Option<Cancel>,
    ) -> Result<Stats, String> {
        if out.exists() {
            return Err(format!("{} already exists", out.display()));
        }
        let reply = self
            .rpc(Body::Get {
                anchor_key,
                path,
                encryption: self.encryption,
            })
            .await?;
        let (data_port, token, dir, key) = match reply {
            Reply::Granted {
                data_port,
                token,
                dir,
                client_sends,
                key,
                ..
            } => {
                if client_sends {
                    return Err("hub asked the client to send".into());
                }
                (data_port, token, dir, key)
            }
            Reply::Failed { message } => return Err(message),
            _ => return Err("unexpected reply".into()),
        };
        let staging = staging_for(out)?;
        if staging.exists() {
            std::fs::remove_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
        }
        std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
        let out = out.to_path_buf();
        let host = self.server.clone();
        let result = tokio::task::spawn_blocking(move || {
            let copied = (|| {
                let sock = std::net::TcpStream::connect((host.as_str(), data_port))
                    .map_err(|e| e.to_string())?;
                let _ = sock.set_nodelay(true);
                let _ = sock.set_read_timeout(Some(Duration::from_secs(120)));
                let _ = sock.set_write_timeout(Some(Duration::from_secs(120)));
                std::io::Write::write_all(&mut &sock, &token).map_err(|e| e.to_string())?;
                let stats = sync_socket_keyed(
                    &sock,
                    Side::Receive,
                    &staging,
                    Opts::default(),
                    sinkd_core::Rules::default(),
                    Some(Box::new(progress)),
                    cancel.as_ref(),
                    key,
                    false,
                )?;
                place_download(&staging, &out, dir)?;
                Ok(stats)
            })();
            if copied.is_err() {
                let _ = std::fs::remove_dir_all(&staging);
            }
            copied
        })
        .await
        .map_err(|e| e.to_string())?;
        result
    }

    async fn rpc(&self, body: Body) -> Result<Reply, String> {
        let request = Request {
            version: VERSION,
            client_id: self.bundle.id.clone(),
            secret: self.bundle.secret,
            body,
        };
        rpc_call(&self.session, &self.rpc, &request).await
    }
}

/// One-shot anchors list. Opens a session, queries, closes.
pub async fn anchors(
    config: Option<&Path>,
    state: &Path,
    server_override: Option<String>,
) -> Result<Vec<AnchorInfo>, String> {
    let client = HubClient::open(config, state, server_override).await?;
    let anchors = client.anchors().await;
    let _ = client.close().await;
    anchors
}

/// One-shot directory list.
pub async fn list(
    config: Option<&Path>,
    state: &Path,
    server_override: Option<String>,
    anchor_key: &str,
    dir: &str,
) -> Result<Listing, String> {
    let client = HubClient::open(config, state, server_override).await?;
    let listing = client.list(anchor_key, dir).await;
    let _ = client.close().await;
    listing
}

/// One-shot copy. Same contract as the old CLI `get`.
pub async fn get(
    config: Option<&Path>,
    state: &Path,
    server_override: Option<String>,
    anchor_key: String,
    path: String,
    out: &Path,
    progress: impl Fn(u64, u64) + Send + Sync + 'static,
) -> Result<Stats, String> {
    let client = HubClient::open(config, state, server_override).await?;
    let stats = client.get(anchor_key, path, out, progress, None).await;
    let _ = client.close().await;
    stats
}
