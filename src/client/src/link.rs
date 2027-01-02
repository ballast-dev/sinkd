//! Zenoh RPCs and engine transfers for one sync pass.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use sinkd_core::{ClientSettings, Watch};
use sinkd_engine::{
    CommitReply as EngineCommit, Entry, Kind, Link, PushChange, PushNeed, TransferSide,
    TreeFile as EngineTreeFile, TreeReply,
};
use sinkd_proto::{decode, encode, Body, Change, Reply, Request, WireEntry, VERSION};

use crate::daemon::key_of;
use crate::status;

pub(crate) struct ZenohLink {
    pub(crate) session: zenoh::Session,
    pub(crate) rpc: String,
    pub(crate) settings: ClientSettings,
    pub(crate) client_id: String,
    pub(crate) secret: [u8; 32],
    pub(crate) watch: Watch,
    pub(crate) live: Arc<status::Live>,
    pub(crate) pending: Vec<Change>,
}

pub(crate) struct BlockingLink {
    pub(crate) handle: tokio::runtime::Handle,
    pub(crate) inner: ZenohLink,
}

impl Link for BlockingLink {
    fn tree(&mut self, name: &str, known_head: u64) -> Result<TreeReply, String> {
        self.handle.block_on(self.inner.tree(name, known_head))
    }
    fn pull(&mut self, name: &str, paths: &[String], dest: &Path) -> Result<bool, String> {
        self.handle.block_on(self.inner.pull(name, paths, dest))
    }
    fn push(
        &mut self,
        name: &str,
        changes: &[PushChange],
        src: &Path,
    ) -> Result<PushNeed, String> {
        self.handle.block_on(self.inner.push(name, changes, src))
    }
    fn commit(&mut self, token: [u8; 16], paths: &[String]) -> Result<EngineCommit, String> {
        self.handle.block_on(self.inner.commit(token, paths))
    }
}

impl ZenohLink {
    async fn rpc(&self, body: Body) -> Result<Reply, String> {
        let request = Request {
            version: VERSION,
            client_id: self.client_id.clone(),
            secret: self.secret,
            body,
        };
        rpc_call(&self.session, &self.rpc, &request).await
    }

    async fn tree(&mut self, name: &str, known_head: u64) -> Result<TreeReply, String> {
        match self
            .rpc(Body::Tree {
                name: name.to_string(),
                known_head,
            })
            .await?
        {
            Reply::Unchanged { head, id } => Ok(TreeReply::Unchanged { head, id }),
            Reply::Busy => Ok(TreeReply::Busy),
            Reply::Tree {
                head,
                id,
                now,
                files,
            } => Ok(TreeReply::Tree {
                head,
                id,
                now,
                files: files
                    .into_iter()
                    .map(|file| EngineTreeFile {
                        path: file.path,
                        entry: from_wire(&file.entry),
                        edit_ms: file.edit_ms,
                        writer: file.writer,
                    })
                    .collect(),
            }),
            Reply::Failed { message } => Err(message),
            _ => Err("unexpected tree reply".into()),
        }
    }

    async fn pull(&mut self, name: &str, paths: &[String], dest: &Path) -> Result<bool, String> {
        match self
            .rpc(Body::Pull {
                name: name.to_string(),
                paths: paths.to_vec(),
                encryption: self.settings.encryption,
            })
            .await?
        {
            Reply::Granted {
                data_port,
                token,
                key,
                ..
            } => {
                sinkd_engine::seed_delta(&self.watch.path, dest, paths)?;
                transfer_paths(
                    &self.settings,
                    data_port,
                    token,
                    key,
                    dest,
                    TransferSide::Receive,
                    paths,
                    &self.live,
                    &key_of(&self.watch),
                    None,
                )
                .await
            }
            Reply::Failed { message } => Err(message),
            _ => Err("unexpected pull reply".into()),
        }
    }

    async fn push(
        &mut self,
        name: &str,
        changes: &[PushChange],
        src: &Path,
    ) -> Result<PushNeed, String> {
        let wire: Vec<Change> = changes.iter().map(to_change).collect();
        self.pending.clone_from(&wire);
        match self
            .rpc(Body::Push {
                name: name.to_string(),
                changes: wire,
                encryption: self.settings.encryption,
            })
            .await?
        {
            Reply::Need {
                data_port,
                token,
                need,
                key,
                ..
            } => {
                if !need.is_empty() {
                    transfer_paths(
                        &self.settings,
                        data_port,
                        token,
                        key,
                        src,
                        TransferSide::Send,
                        &need,
                        &self.live,
                        &key_of(&self.watch),
                        None,
                    )
                    .await?;
                }
                // A file that vanished is caught by the pass: it is gone from disk.
                Ok(PushNeed { token, need })
            }
            Reply::Failed { message } => Err(message),
            _ => Err("unexpected push reply".into()),
        }
    }

    async fn commit(&mut self, token: [u8; 16], paths: &[String]) -> Result<EngineCommit, String> {
        match self
            .rpc(Body::Commit {
                token,
                paths: paths.to_vec(),
            })
            .await?
        {
            Reply::Committed { head } => Ok(EngineCommit::Committed { head }),
            Reply::Rejected { paths } => Ok(EngineCommit::Rejected { paths }),
            Reply::Failed { message } => Err(message),
            _ => Err("unexpected commit reply".into()),
        }
    }
}

fn to_change(change: &PushChange) -> Change {
    Change {
        path: change.path.clone(),
        base: change.base,
        new: change.new.as_ref().map(to_wire),
        age_ms: change.age_ms,
    }
}

fn to_wire(entry: &Entry) -> WireEntry {
    WireEntry {
        kind: match entry.kind {
            Kind::File => 0,
            Kind::Symlink => 1,
            Kind::Dir => 2,
        },
        hash: entry.hash,
        size: entry.size,
        exec: entry.exec,
        target: entry.target.clone(),
    }
}

fn from_wire(entry: &WireEntry) -> Entry {
    Entry {
        kind: match entry.kind {
            1 => Kind::Symlink,
            2 => Kind::Dir,
            _ => Kind::File,
        },
        hash: entry.hash,
        size: entry.size,
        exec: entry.exec,
        target: entry.target.clone(),
    }
}

async fn transfer_paths(
    settings: &ClientSettings,
    data_port: u16,
    token: [u8; 16],
    key: Option<[u8; 16]>,
    dir: &Path,
    side: TransferSide,
    paths: &[String],
    live: &Arc<status::Live>,
    anchor: &str,
    cancel: Option<sinkd_engine::Cancel>,
) -> Result<bool, String> {
    let host = settings.server.clone();
    let dir = dir.to_path_buf();
    let paths = paths.to_vec();
    let anchor = anchor.to_string();
    live.begin(&anchor);
    let progress_live = Arc::clone(live);
    let progress_key = anchor.clone();
    let progress: Box<dyn Fn(u64, u64) + Send + Sync> = Box::new(move |bytes, total| {
        progress_live.progress(&progress_key, bytes, total);
    });
    let joined = tokio::task::spawn_blocking(move || {
        let sock =
            std::net::TcpStream::connect((host.as_str(), data_port)).map_err(|e| e.to_string())?;
        let _ = sock.set_nodelay(true);
        let _ = sock.set_read_timeout(Some(Duration::from_secs(120)));
        let _ = sock.set_write_timeout(Some(Duration::from_secs(120)));
        std::io::Write::write_all(&mut &sock, &token).map_err(|e| e.to_string())?;
        sinkd_engine::transfer(
            &sock,
            side,
            &dir,
            &paths,
            sinkd_core::Rules::default(),
            Some(progress),
            cancel.as_ref(),
            key,
            false,
        )
        .map(|stats| stats.vanished)
    })
    .await;
    let result = joined.map_err(|e| e.to_string()).and_then(|inner| inner);
    match &result {
        Ok(_) => live.finish(&anchor),
        Err(error) => live.fail(&anchor, error),
    }
    result
}

pub(crate) async fn rpc_call(
    session: &zenoh::Session,
    key: &str,
    request: &Request,
) -> Result<Reply, String> {
    let replies = session
        .get(key)
        .payload(encode(request)?)
        .timeout(Duration::from_secs(60))
        .await
        .map_err(|e| e.to_string())?;
    let reply = replies.recv_async().await.map_err(|e| e.to_string())?;
    let sample = reply.result().map_err(std::string::ToString::to_string)?;
    decode(&sample.payload().to_bytes())
}
