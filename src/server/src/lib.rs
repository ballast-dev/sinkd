//! Hub: Zenoh for control, TCP for file bytes, engine transfer on the socket.

mod web;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sinkd_core::{
    admit_user, anchor_key, atomic_write, ensure_server_identity, fingerprint_sha256, issue_client,
    issue_device, load_peers, open_session, printable, random_bytes, secrets_eq, serve, socket_path, Role,
    Root, Rules, ServerSettings,
};
use sinkd_engine::{BootClock, CommitReply, HubStore, PushChange, HUB_BUSY};
use sinkd_proto::{
    decode, encode, event_key, rpc_key, up_key, AnchorInfo, Body, Change, EntryInfo, HeadEvent,
    Reply, Request, TreeFile, WatchAnchor, WireEntry, MAX_ENTRIES, MAX_REQUEST, VERSION,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Mutex, Semaphore};
use tokio::time::timeout;

/// Control requests answered at once.
const MAX_REQUESTS: usize = 64;

/// How long a tree request waits for a folder scan. Under the client's own
/// request timeout, so the client hears that the hub is still busy.
const TREE_WAIT: Duration = Duration::from_secs(20);

/// File byte connections open at once, with or without a token yet.
const MAX_TRANSFERS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AnchorStore {
    #[serde(default)]
    format: u32,
    anchors: HashMap<String, StoredAnchor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredAnchor {
    generation: u64,
    path: String,
    user: String,
    share: bool,
    #[serde(default)]
    id: String,
}

struct Anchor {
    generation: u64,
    path: String,
    user: String,
    share: bool,
    id: String,
    lock: Arc<Mutex<()>>,
}

fn new_anchor_id() -> String {
    random_bytes::<16>().map_or_else(|_| "0".into(), |bytes| sinkd_core::hex_encode(&bytes))
}

#[derive(Clone)]
enum JobKind {
    Reflect {
        client_sends: bool,
        delete: bool,
        update_only: bool,
        ignore: Vec<String>,
        paths: Vec<String>,
        changes: Vec<Change>,
        staging: bool,
    },
}

#[derive(Clone)]
struct Permit {
    dir: PathBuf,
    anchor_key: String,
    client_id: String,
    kind: JobKind,
    key: Option<[u8; 16]>,
}

struct Recent {
    anchor_key: String,
    head: u64,
    writer: String,
    at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct WatchStore {
    clients: HashMap<String, DeviceWatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DeviceWatch {
    host: String,
    keys: Vec<String>,
}

struct Hub {
    anchors: HashMap<String, Anchor>,
    permits: HashMap<[u8; 16], Permit>,
    /// Folder key of the last successful commit, keyed by the push token.
    committed: HashMap<[u8; 16], String>,
    peers: HashMap<String, [u8; 32]>,
    users: HashMap<String, String>,
    sync_root: PathBuf,
    state_dir: PathBuf,
    watches: HashMap<String, DeviceWatch>,
    /// One-time code from the web UI, and when it was armed.
    pending: Option<(String, Instant)>,
    pair_gen: watch::Sender<u64>,
    events: VecDeque<Recent>,
    /// Last successful request, unix seconds.
    seen: HashMap<String, i64>,
}

type SharedHub = Arc<Mutex<Hub>>;

fn ipv6_listen_ok() -> bool {
    let Ok(socket) = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::STREAM, None)
    else {
        return false;
    };
    let _ = socket.set_only_v6(false);
    let Ok(addr) = "[::]:0".parse::<std::net::SocketAddr>() else {
        return false;
    };
    socket.bind(&addr.into()).is_ok()
}

/// Dual-stack when `bind` is IPv6, so an IPv4 client still connects.
fn listen(bind: &str, port: u16) -> Result<TcpListener, String> {
    let text = sinkd_core::host_port(bind, port);
    let addr: std::net::SocketAddr = text.parse().map_err(|e| format!("{text}: {e}"))?;
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(addr),
        socket2::Type::STREAM,
        None,
    )
    .map_err(|e| format!("{text}: {e}"))?;
    if addr.is_ipv6() {
        let _ = socket.set_only_v6(false);
    }
    // A restarted hub must get its ports back while old connections are in
    // TIME_WAIT. std and tokio set this; a hand-built socket does not.
    socket
        .set_reuse_address(true)
        .map_err(|e| format!("{text}: {e}"))?;
    socket
        .bind(&addr.into())
        .map_err(|e| format!("{text}: {e}"))?;
    socket.listen(128).map_err(|e| format!("{text}: {e}"))?;
    socket.set_nonblocking(true).map_err(|e| e.to_string())?;
    TcpListener::from_std(std::net::TcpListener::from(socket)).map_err(|e| e.to_string())
}

pub async fn run(mut settings: ServerSettings) -> Result<(), String> {
    if settings.bind == "::" && !ipv6_listen_ok() {
        log::warn!("IPv6 is unavailable; listening on 0.0.0.0");
        settings.bind = "0.0.0.0".into();
    }
    if settings.web_bind == "::" && !ipv6_listen_ok() {
        settings.web_bind = "0.0.0.0".into();
    }
    std::fs::create_dir_all(&settings.sync_root).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&settings.state_dir).map_err(|e| e.to_string())?;
    let identity = ensure_server_identity(&settings.state_dir)?;
    let cert_file = sinkd_core::check_owned_links(&identity.cert_pem)
        .and_then(|()| std::fs::File::open(&identity.cert_pem))
        .map_err(|e| e.to_string())?;
    let cert_der = rustls_pemfile::certs(&mut std::io::BufReader::new(cert_file))
        .next()
        .ok_or_else(|| "server cert is empty".to_string())?
        .map_err(|e| e.to_string())?;
    let fingerprint = fingerprint_sha256(cert_der.as_ref());
    atomic_write(
        &settings.state_dir.join("fingerprint"),
        format!("{fingerprint}\n").as_bytes(),
    )?;
    log::info!("server {}", identity.id);
    log::info!("pair fingerprint {fingerprint}");
    let session = open_session(
        &identity.ca_pem,
        &identity.cert_pem,
        &identity.key_pem,
        Role::Server {
            bind: &settings.bind,
            port: settings.zenoh_port,
        },
    )
    .await?;
    let _alive = session
        .liveliness()
        .declare_token(up_key(&identity.id))
        .await
        .map_err(|e| e.to_string())?;

    let (pair_tx, pair_rx) = watch::channel(0_u64);
    {
        let store = HubStore::new(settings.sync_root.clone(), settings.state_dir.clone());
        if let Ok(anchors) = load_anchors(&settings.sync_root) {
            for key in anchors.keys() {
                if let Err(e) = store.recover(key) {
                    log::warn!("recover {key}: {e}");
                }
            }
        }
    }
    let hub: SharedHub = Arc::new(Mutex::new(Hub {
        anchors: load_anchors(&settings.sync_root)?,
        permits: HashMap::new(),
        committed: HashMap::new(),
        peers: load_peers(&settings.state_dir)?,
        users: load_users(&settings.state_dir)?,
        sync_root: settings.sync_root.clone(),
        state_dir: settings.state_dir.clone(),
        watches: load_watches(&settings.state_dir)?,
        pending: None,
        pair_gen: pair_tx,
        events: VecDeque::new(),
        seen: HashMap::new(),
    }));

    let (stop_tx, mut stop_rx) = watch::channel(false);
    let (reload_tx, mut reload_rx) = tokio::sync::mpsc::unbounded_channel();
    let (status_tx, status_rx) = watch::channel("{}".to_string());
    let (pause_tx, _pause_rx) = watch::channel(false);
    drop(status_tx);
    {
        let stop_tx = stop_tx.clone();
        let path = socket_path(&settings.runtime_dir, "sinkd-srv.sock");
        tokio::spawn(async move {
            if let Err(e) = serve(
                path,
                stop_tx.clone(),
                stop_tx.subscribe(),
                reload_tx,
                status_rx,
                pause_tx,
            )
            .await
            {
                log::warn!("control socket: {e}");
            }
        });
    }

    web::install_admin(&settings.state_dir)?;
    let web_listener = listen(&settings.web_bind, settings.web_port)?;
    log::info!(
        "web {}://{}:{}",
        if settings.web_tls { "https" } else { "http" },
        settings.web_bind,
        settings.web_port
    );
    {
        let hub = Arc::clone(&hub);
        let settings = settings.clone();
        let stop = stop_tx.subscribe();
        tokio::spawn(async move {
            if let Err(e) = web::serve(settings, hub, pair_rx, web_listener, stop).await {
                log::warn!("web: {e}");
            }
        });
    }

    let pair_listener = listen(&settings.bind, settings.pair_port)?;
    let data_listener = listen(&settings.bind, settings.data_port)?;
    log::info!(
        "zenoh tls/{}:{}  pair {}  data {}",
        settings.bind,
        settings.zenoh_port,
        settings.pair_port,
        settings.data_port
    );
    let rpc = rpc_key(&identity.id);
    let queryable = session
        .declare_queryable(&rpc)
        .await
        .map_err(|e| e.to_string())?;

    let requests = Arc::new(Semaphore::new(MAX_REQUESTS));
    let transfers = Arc::new(Semaphore::new(MAX_TRANSFERS));
    loop {
        tokio::select! {
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() { break; }
            }
            _ = tokio::signal::ctrl_c() => { let _ = stop_tx.send(true); }
            _ = reload_rx.recv() => {
                if let Ok(peers) = load_peers(&settings.state_dir) {
                    let mut locked = hub.lock().await;
                    locked.peers = peers;
                    if let Ok(users) = load_users(&settings.state_dir) {
                        locked.users = users;
                    }
                    log::info!("reloaded peers");
                }
            }
            accepted = pair_listener.accept() => {
                if let Ok((sock, addr)) = accepted {
                    let state = settings.state_dir.clone();
                    let code = settings.fixed_pair_code.clone();
                    let hub = Arc::clone(&hub);
                    let cert = settings.state_dir.join("cert.pem");
                    let key = settings.state_dir.join("key.pem");
                    tokio::spawn(async move {
                        if let Err(e) =
                            handle_pair(sock, &state, code.as_deref(), &hub, &cert, &key).await
                        {
                            log::warn!("pair {addr}: {e}");
                        }
                    });
                }
            }
            accepted = data_listener.accept() => {
                if let Ok((sock, addr)) = accepted {
                    let Ok(slot) = Arc::clone(&transfers).try_acquire_owned() else {
                        log::warn!("data {addr}: too many connections");
                        continue;
                    };
                    log::debug!("data {addr}: connected");
                    let hub = Arc::clone(&hub);
                    let session = session.clone();
                    let server_id = identity.id.clone();
                    tokio::spawn(async move {
                        let _slot = slot;
                        if let Err(e) = handle_data(sock, &hub, &session, &server_id).await {
                            log::warn!("data {addr}: {e}");
                        }
                    });
                }
            }
            incoming = queryable.recv_async() => {
                let Ok(query) = incoming else { continue; };
                let hub = Arc::clone(&hub);
                let rpc = rpc.clone();
                let data_port = settings.data_port;
                let session = session.clone();
                let server_id = identity.id.clone();
                let requests = Arc::clone(&requests);
                tokio::spawn(async move {
                    let payload = query.payload().cloned();
                    let reply = admit(&requests, &hub, data_port, payload.as_ref()).await;
                    if let Reply::Committed { head } = &reply {
                        if let Some(payload) = payload.as_ref() {
                            if let Ok(request) = decode::<Request>(&payload.to_bytes()) {
                                if let Body::Commit { token, .. } = request.body {
                                    publish_commit(
                                        &hub, &session, &server_id, &request, token, *head,
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    if let Ok(bytes) = encode(&reply) {
                        let _ = query.reply(&rpc, bytes).await;
                    }
                });
            }
        }
    }
    let _ = session.close().await;
    Ok(())
}

async fn handle_pair(
    sock: TcpStream,
    state: &Path,
    fixed: Option<&str>,
    hub: &SharedHub,
    cert_path: &Path,
    key_path: &Path,
) -> Result<(), String> {
    let acceptor = pair_acceptor(cert_path, key_path)?;
    let mut sock = acceptor
        .accept(sock)
        .await
        .map_err(|e| format!("pair tls: {e}"))?;
    let user = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    if let Some(admin) = sinkd_core::admin_user(state) {
        if user.trim().eq_ignore_ascii_case(&admin) {
            let message = format!("{admin} is reserved for the hub. Choose another name.");
            write_frame(&mut sock, message.as_bytes()).await?;
            return Err(message);
        }
    }
    let code = match take_code(fixed, &mut hub.lock().await.pending) {
        Some(code) => code,
        None => format!(
            "{:06}",
            u32::from_be_bytes(random_bytes::<4>()?) % 1_000_000
        ),
    };
    eprintln!("pair code {code} for user {}", printable(user.trim()));
    sd_status(&format!("pair code {code}"));
    if let Err(e) = sinkd_core::write_pair_code(state, &code) {
        log::warn!("pair code file: {e}");
    }
    let _clear = ClearStatus;
    write_frame(&mut sock, b"ready").await?;
    let typed = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let password = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let old_id = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let old_secret = read_frame(&mut sock).await?;
    if typed.trim() != code {
        write_frame(&mut sock, b"no").await?;
        return Err("pair code rejected".into());
    }
    let user = match admit_user(state, user.trim(), password.trim()) {
        Ok(user) => user,
        Err(message) => {
            write_frame(&mut sock, message.as_bytes()).await?;
            return Err(message);
        }
    };
    let retire = if old_secret.len() == 32 {
        let mut secret = [0u8; 32];
        secret.copy_from_slice(&old_secret);
        Some((old_id.trim().to_string(), secret))
    } else {
        None
    };
    let host = String::new();
    let (client_id, secret) = issue_device(
        state,
        &user,
        &host,
        retire.as_ref().map(|(id, secret)| (id.as_str(), secret)),
    )?;
    let server_id = std::fs::read_to_string(state.join("id")).map_err(|e| e.to_string())?;
    let (ca, cert, key, _) = issue_client(state, &client_id)?;
    {
        let mut locked = hub.lock().await;
        locked.peers = load_peers(state)?;
        locked.users = load_users(state)?;
        let next = locked.pair_gen.borrow().saturating_add(1);
        let _ = locked.pair_gen.send(next);
    }
    write_frame(&mut sock, b"ok").await?;
    write_frame(&mut sock, client_id.as_bytes()).await?;
    write_frame(&mut sock, server_id.trim().as_bytes()).await?;
    write_frame(&mut sock, ca.as_bytes()).await?;
    write_frame(&mut sock, cert.as_bytes()).await?;
    write_frame(&mut sock, key.as_bytes()).await?;
    write_frame(&mut sock, &secret).await?;
    sinkd_core::clear_pair_code(state);
    log::info!("paired {client_id} as {user}");
    Ok(())
}

fn pair_acceptor(cert: &Path, key: &Path) -> Result<tokio_rustls::TlsAcceptor, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert_file = sinkd_core::check_owned_links(cert)
        .and_then(|()| std::fs::File::open(cert))
        .map_err(|e| e.to_string())?;
    let key_file = sinkd_core::check_owned_links(key)
        .and_then(|()| std::fs::File::open(key))
        .map_err(|e| e.to_string())?;
    let certs = rustls_pemfile::certs(&mut std::io::BufReader::new(cert_file))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let key = rustls_pemfile::private_key(&mut std::io::BufReader::new(key_file))
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "pair key is empty".to_string())?;
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config)))
}

async fn read_frame<S>(sock: &mut S) -> Result<Vec<u8>, String>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    timeout(Duration::from_secs(60), sock.read_exact(&mut len_buf))
        .await
        .map_err(|_| "pair timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let len = usize::try_from(u32::from_be_bytes(len_buf)).map_err(|_| "bad frame".to_string())?;
    if len > 1_000_000 {
        return Err("pair frame too large".into());
    }
    let mut buf = vec![0u8; len];
    timeout(Duration::from_secs(60), sock.read_exact(&mut buf))
        .await
        .map_err(|_| "pair timed out".to_string())?
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

async fn write_frame<S>(sock: &mut S, bytes: &[u8]) -> Result<(), String>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    let len = u32::try_from(bytes.len()).map_err(|_| "frame too large".to_string())?;
    sock.write_all(&len.to_be_bytes())
        .await
        .map_err(|e| e.to_string())?;
    sock.write_all(bytes).await.map_err(|e| e.to_string())?;
    Ok(())
}

/// [`answer`] while a request slot is free.
async fn admit(
    slots: &Semaphore,
    hub: &SharedHub,
    data_port: u16,
    payload: Option<&zenoh::bytes::ZBytes>,
) -> Reply {
    let Ok(_slot) = slots.try_acquire() else {
        return Reply::Failed {
            message: HUB_BUSY.into(),
        };
    };
    answer(hub, data_port, payload).await
}

/// How many changes, paths, or folders a request names.
fn entries(body: &Body) -> usize {
    match body {
        Body::Push { changes, .. } => changes.len(),
        Body::Pull { paths, .. } | Body::Commit { paths, .. } => paths.len(),
        Body::Watch { anchors, .. } => anchors.len(),
        Body::Tree { .. }
        | Body::Anchors
        | Body::List { .. }
        | Body::Get { .. }
        | Body::Drop { .. } => 0,
    }
}

async fn answer(hub: &SharedHub, data_port: u16, payload: Option<&zenoh::bytes::ZBytes>) -> Reply {
    let Some(payload) = payload else {
        return Reply::Failed {
            message: "empty query".into(),
        };
    };
    if payload.len() > MAX_REQUEST {
        return Reply::Failed {
            message: format!("request over {MAX_REQUEST} bytes"),
        };
    }
    let request: Request = match decode(&payload.to_bytes()) {
        Ok(request) => request,
        Err(e) => return Reply::Failed { message: e },
    };
    if request.version != VERSION {
        return Reply::Failed {
            message: "protocol version mismatch".into(),
        };
    }
    if entries(&request.body) > MAX_ENTRIES {
        return Reply::Failed {
            message: format!("one request may name at most {MAX_ENTRIES} files"),
        };
    }
    // `Body` carries no secret, token, or key.
    log::debug!("request from {}: {:?}", request.client_id, request.body);
    match &request.body {
        Body::Push {
            name,
            changes,
            encryption,
        } => push_grant(hub, data_port, &request, name, changes, *encryption).await,
        Body::Pull {
            name,
            paths,
            encryption,
        } => pull_grant(hub, data_port, &request, name, paths, *encryption).await,
        Body::Commit { token, paths } => commit(hub, &request, *token, paths).await,
        Body::Anchors => list_anchors(hub, &request).await,
        Body::List { anchor_key, dir } => list_dir(hub, &request, anchor_key, dir).await,
        Body::Get {
            anchor_key,
            path,
            encryption,
        } => get_grant(hub, data_port, &request, anchor_key, path, *encryption).await,
        Body::Watch { host, anchors } => set_watch(hub, &request, host, anchors).await,
        Body::Drop { name, delete } => drop_watch(hub, &request, name, *delete).await,
        Body::Tree { name, known_head } => tree(hub, &request, name, *known_head).await,
    }
}

async fn pull_grant(
    hub: &SharedHub,
    data_port: u16,
    request: &Request,
    name: &str,
    paths: &[String],
    encryption: bool,
) -> Reply {
    match open_transfer(hub, request, name, paths, Vec::new(), false, false, encryption).await {
        Ok((token, head, key, _)) => Reply::Granted {
            data_port,
            token,
            head,
            client_sends: false,
            delete: false,
            update_only: false,
            dir: false,
            key,
        },
        Err(reply) => reply,
    }
}

async fn push_grant(
    hub: &SharedHub,
    data_port: u16,
    request: &Request,
    name: &str,
    changes: &[Change],
    encryption: bool,
) -> Reply {
    let paths: Vec<String> = changes.iter().map(|change| change.path.clone()).collect();
    match open_transfer(hub, request, name, &paths, changes.to_vec(), true, true, encryption).await
    {
        Ok((token, head, key, need)) => Reply::Need {
            data_port,
            token,
            head,
            need,
            key,
        },
        Err(reply) => reply,
    }
}

async fn open_transfer(
    hub: &SharedHub,
    request: &Request,
    name: &str,
    paths: &[String],
    changes: Vec<Change>,
    client_sends: bool,
    staging: bool,
    encryption: bool,
) -> Result<([u8; 16], u64, Option<[u8; 16]>, Vec<String>), Reply> {
    let user = {
        let mut locked = hub.lock().await;
        auth(&mut locked, request).map_err(|message| Reply::Failed { message })?
    };
    let key = anchor_key(&user, name).map_err(|message| Reply::Failed { message })?;
    ensure_anchor(hub, &key, name, &user, false)
        .await
        .map_err(|message| Reply::Failed { message })?;
    for path in paths {
        if let Err(message) = safe_rel(path) {
            return Err(Reply::Failed { message });
        }
    }
    let mut locked = hub.lock().await;
    auth(&mut locked, request).map_err(|message| Reply::Failed { message })?;
    let Some(anchor) = locked.anchors.get(&key) else {
        return Err(Reply::Failed {
            message: "missing anchor".into(),
        });
    };
    let head = anchor.generation;
    let dir = locked.sync_root.join(&key);
    let store = HubStore::new(locked.sync_root.clone(), locked.state_dir.clone());
    if let Err(message) = store.ensure_folder(&key) {
        return Err(Reply::Failed { message });
    }
    let engine_changes: Vec<PushChange> = changes.iter().map(engine_change).collect();
    let need = if client_sends {
        store.needed(&key, &engine_changes)
    } else {
        paths.to_vec()
    };
    let Ok(token) = random_bytes::<16>() else {
        return Err(Reply::Failed {
            message: "token entropy failed".into(),
        });
    };
    let key_bytes = if encryption {
        match random_bytes::<16>() {
            Ok(key) => Some(key),
            Err(_) => {
                return Err(Reply::Failed {
                    message: "key entropy failed".into(),
                });
            }
        }
    } else {
        None
    };
    locked.permits.insert(
        token,
        Permit {
            dir,
            anchor_key: key,
            client_id: request.client_id.clone(),
            kind: JobKind::Reflect {
                client_sends,
                delete: false,
                update_only: false,
                ignore: Vec::new(),
                paths: paths.to_vec(),
                changes,
                staging,
            },
            key: key_bytes,
        },
    );
    drop(locked);
    let hub = Arc::clone(hub);
    let wait = if staging { 600 } else { 30 };
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        if hub.lock().await.permits.remove(&token).is_some() {
            log::info!("grant expired");
        }
    });
    Ok((token, head, key_bytes, need))
}

async fn commit(hub: &SharedHub, request: &Request, token: [u8; 16], paths: &[String]) -> Reply {
    let permit = {
        let mut locked = hub.lock().await;
        if let Err(message) = auth(&mut locked, request) {
            return Reply::Failed { message };
        }
        locked.permits.remove(&token)
    };
    let Some(permit) = permit else {
        return Reply::Failed {
            message: "unknown or expired token".into(),
        };
    };
    let JobKind::Reflect { changes, .. } = permit.kind;
    let selected: Vec<PushChange> = changes
        .iter()
        .filter(|change| paths.iter().any(|path| path == &change.path))
        .map(engine_change)
        .collect();
    let (lock, head, store) = {
        let locked = hub.lock().await;
        if let Some(path) = replaces_anchor(&locked, &permit.anchor_key, &selected) {
            return Reply::Failed {
                message: format!("{path} holds a folder that syncs on its own"),
            };
        }
        let Some(anchor) = locked.anchors.get(&permit.anchor_key) else {
            return Reply::Failed {
                message: "missing anchor".into(),
            };
        };
        (
            Arc::clone(&anchor.lock),
            anchor.generation,
            HubStore::new(locked.sync_root.clone(), locked.state_dir.clone()),
        )
    };
    let _guard = lock.lock().await;
    match store.commit(&permit.anchor_key, head, &permit.client_id, &selected) {
        Ok(CommitReply::Committed { head }) => {
            let mut locked = hub.lock().await;
            if let Some(anchor) = locked.anchors.get_mut(&permit.anchor_key) {
                anchor.generation = head;
            }
            locked.committed.insert(token, permit.anchor_key.clone());
            let sync_root = locked.sync_root.clone();
            let _ = save_anchors(&locked, &sync_root);
            Reply::Committed { head }
        }
        Ok(CommitReply::Rejected { paths }) => Reply::Rejected { paths },
        Err(message) => Reply::Failed { message },
    }
}

/// A change that would put a file or link where another synced folder, or the
/// way to one, is. Publishing it would remove that folder or lead out of it.
fn replaces_anchor(hub: &Hub, anchor_key: &str, changes: &[PushChange]) -> Option<String> {
    changes
        .iter()
        .filter(|change| {
            change
                .new
                .as_ref()
                .is_some_and(|entry| entry.kind != sinkd_engine::Kind::Dir)
        })
        .find(|change| {
            let full = format!("{anchor_key}/{}", change.path);
            hub.anchors.keys().any(|other| {
                other
                    .strip_prefix(&full)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
        })
        .map(|change| change.path.clone())
}

fn auth(hub: &mut Hub, request: &Request) -> Result<String, String> {
    let Some(secret) = hub.peers.get(&request.client_id).copied() else {
        return Err("client is not paired".into());
    };
    if !secrets_eq(&secret, &request.secret) {
        return Err("bad client secret".into());
    }
    hub.seen.insert(request.client_id.clone(), unix_now());
    hub.users
        .get(&request.client_id)
        .cloned()
        .ok_or_else(|| "client is not paired".into())
}

fn owns(user: &str, key: &str) -> bool {
    key.starts_with(&format!("{user}/"))
}

fn unix_now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    )
    .unwrap_or(i64::MAX)
}

/// `--pair-code`, then a fresh web code, then `None` so the caller prints a random one.
fn take_code(fixed: Option<&str>, pending: &mut Option<(String, Instant)>) -> Option<String> {
    if let Some(code) = fixed {
        return Some(code.to_string());
    }
    let (code, at) = pending.take()?;
    if at.elapsed() > Duration::from_mins(10) {
        return None;
    }
    Some(code)
}

async fn ensure_anchor(
    hub: &SharedHub,
    key: &str,
    path: &str,
    user: &str,
    share: bool,
) -> Result<(), String> {
    let mut locked = hub.lock().await;
    start_new_folder_fresh(&locked, key)?;
    locked
        .anchors
        .entry(key.to_string())
        .or_insert_with(|| Anchor {
            generation: 0,
            path: path.to_string(),
            user: user.to_string(),
            share,
            id: new_anchor_id(),
            lock: Arc::new(Mutex::new(())),
        });
    let sync_root = locked.sync_root.clone();
    save_anchors(&locked, &sync_root)
}

/// A folder registered for the first time has nothing agreed yet, whatever an
/// older one of the same name left behind. Its new id makes clients merge.
fn start_new_folder_fresh(hub: &Hub, key: &str) -> Result<(), String> {
    if hub.anchors.contains_key(key) || hub.sync_root.join(key).is_dir() {
        return Ok(());
    }
    HubStore::new(hub.sync_root.clone(), hub.state_dir.clone()).forget(key)
}

fn safe_rel(path: &str) -> Result<PathBuf, String> {
    if path.contains('\0') || path.starts_with('/') || path.starts_with('\\') {
        return Err("bad path".into());
    }
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            std::path::Component::Normal(name) => {
                if name == ".sinkd" || name.to_string_lossy().contains(".sinkd-conflict-") {
                    return Err("bad path".into());
                }
                out.push(name);
            }
            std::path::Component::CurDir => {}
            _ => return Err("bad path".into()),
        }
    }
    Ok(out)
}

pub(crate) fn load_users(state: &Path) -> Result<HashMap<String, String>, String> {
    Ok(sinkd_core::load_devices(state)?
        .into_iter()
        .map(|(id, device)| (id, device.user))
        .collect())
}

async fn tree(hub: &SharedHub, request: &Request, name: &str, known_head: u64) -> Reply {
    let user = {
        let mut locked = hub.lock().await;
        match auth(&mut locked, request) {
            Ok(user) => user,
            Err(message) => return Reply::Failed { message },
        }
    };
    let key = match anchor_key(&user, name) {
        Ok(key) => key,
        Err(message) => return Reply::Failed { message },
    };
    if let Err(message) = ensure_anchor(hub, &key, name, &user, false).await {
        return Reply::Failed { message };
    }
    let (head, id, lock, store) = {
        let mut locked = hub.lock().await;
        if let Err(message) = auth(&mut locked, request) {
            return Reply::Failed { message };
        }
        let Some(anchor) = locked.anchors.get_mut(&key) else {
            return Reply::Failed {
                message: "missing anchor".into(),
            };
        };
        if anchor.id.is_empty() {
            anchor.id = new_anchor_id();
            let sync_root = locked.sync_root.clone();
            if let Err(message) = save_anchors(&locked, &sync_root) {
                return Reply::Failed { message };
            }
        }
        let Some(anchor) = locked.anchors.get(&key) else {
            return Reply::Failed {
                message: "missing anchor".into(),
            };
        };
        (
            anchor.generation,
            anchor.id.clone(),
            Arc::clone(&anchor.lock),
            HubStore::new(locked.sync_root.clone(), locked.state_dir.clone()),
        )
    };
    let started = tokio::time::Instant::now();
    let Ok(guard) = timeout(TREE_WAIT, lock.lock_owned()).await else {
        return Reply::Busy;
    };
    // The first scan of a large folder hashes all of it. It carries on past the
    // wait, and the next request finds the hashes in the index.
    let scan = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let _ = store.drop_old_partials(&key);
        store.tree(&key, known_head, head, &id, "hub", &BootClock)
    });
    let left = TREE_WAIT.saturating_sub(started.elapsed());
    let Ok(done) = timeout(left, scan).await else {
        return Reply::Busy;
    };
    match done.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(sinkd_engine::TreeReply::Unchanged { head, id }) => Reply::Unchanged { head, id },
        Ok(sinkd_engine::TreeReply::Busy) => Reply::Busy,
        Ok(sinkd_engine::TreeReply::Tree {
            head,
            id,
            now,
            files,
        }) => Reply::Tree {
            head,
            id,
            now,
            files: files
                .into_iter()
                .map(|file| TreeFile {
                    path: file.path,
                    entry: wire_entry(&file.entry),
                    edit_ms: file.edit_ms,
                    writer: file.writer,
                })
                .collect(),
        },
        Err(message) => Reply::Failed { message },
    }
}

fn wire_entry(entry: &sinkd_engine::Entry) -> WireEntry {
    WireEntry {
        kind: match entry.kind {
            sinkd_engine::Kind::File => 0,
            sinkd_engine::Kind::Symlink => 1,
            sinkd_engine::Kind::Dir => 2,
        },
        hash: entry.hash,
        size: entry.size,
        exec: entry.exec,
        target: entry.target.clone(),
    }
}

fn engine_entry(entry: &WireEntry) -> sinkd_engine::Entry {
    sinkd_engine::Entry {
        kind: match entry.kind {
            1 => sinkd_engine::Kind::Symlink,
            2 => sinkd_engine::Kind::Dir,
            _ => sinkd_engine::Kind::File,
        },
        hash: entry.hash,
        size: entry.size,
        exec: entry.exec,
        target: entry.target.clone(),
    }
}

fn engine_change(change: &Change) -> PushChange {
    PushChange {
        path: change.path.clone(),
        base: change.base,
        new: change.new.as_ref().map(engine_entry),
        age_ms: change.age_ms,
    }
}

async fn list_anchors(hub: &SharedHub, request: &Request) -> Reply {
    let mut locked = hub.lock().await;
    let user = match auth(&mut locked, request) {
        Ok(user) => user,
        Err(message) => return Reply::Failed { message },
    };
    let mut anchors: Vec<AnchorInfo> = locked
        .anchors
        .iter()
        .filter(|(key, _)| owns(&user, key))
        .map(|(key, anchor)| AnchorInfo {
            key: key.clone(),
            path: anchor.path.clone(),
            user: anchor.user.clone(),
            share: anchor.share,
            head: anchor.generation,
        })
        .collect();
    anchors.sort_by(|a, b| a.key.cmp(&b.key));
    Reply::Anchors(anchors)
}

async fn list_dir(hub: &SharedHub, request: &Request, anchor_key: &str, dir: &str) -> Reply {
    let rel = match safe_rel(dir) {
        Ok(rel) => rel,
        Err(message) => return Reply::Failed { message },
    };
    let mut locked = hub.lock().await;
    let user = match auth(&mut locked, request) {
        Ok(user) => user,
        Err(message) => return Reply::Failed { message },
    };
    if !owns(&user, anchor_key) {
        return Reply::Failed {
            message: "missing anchor".into(),
        };
    }
    let Some(anchor) = locked.anchors.get(anchor_key) else {
        return Reply::Failed {
            message: "missing anchor".into(),
        };
    };
    let head = anchor.generation;
    let lock = Arc::clone(&anchor.lock);
    let sync_root = locked.sync_root.clone();
    let root = sync_root.join(anchor_key);
    drop(locked);
    // Commit holds this lock while live files move, so a listing never sees half a push.
    let _guard = lock.lock().await;
    let rules = Rules::load(&root, &[]);
    let mut entries = Vec::new();
    let Ok(folder) = Root::open(&sync_root)
        .and_then(|top| top.dir(anchor_key))
        .and_then(|anchor| anchor.dir(&rel))
    else {
        return Reply::Listing { head, entries };
    };
    for os_name in folder.list("").unwrap_or_default() {
        let Ok(meta) = folder.metadata(&os_name) else {
            continue;
        };
        let name = os_name.to_string_lossy().to_string();
        if name.starts_with('.') || name.contains(".sinkd-conflict-") {
            continue;
        }
        let child = if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        let is_dir = meta.is_dir();
        if rules.ignored(&child, is_dir) {
            continue;
        }
        entries.push(EntryInfo {
            name,
            dir: is_dir,
            size: meta.size,
            mtime: (meta.mtime_ns / 1_000_000_000).max(0),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Reply::Listing { head, entries }
}

async fn get_grant(
    hub: &SharedHub,
    data_port: u16,
    request: &Request,
    anchor_key: &str,
    path: &str,
    encryption: bool,
) -> Reply {
    let rel = match safe_rel(path) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel,
        _ => {
            return Reply::Failed {
                message: "bad path".into(),
            }
        }
    };
    let lock = {
        let mut locked = hub.lock().await;
        let user = match auth(&mut locked, request) {
            Ok(user) => user,
            Err(message) => return Reply::Failed { message },
        };
        if !owns(&user, anchor_key) {
            return Reply::Failed {
                message: "missing anchor".into(),
            };
        }
        let Some(anchor) = locked.anchors.get(anchor_key) else {
            return Reply::Failed {
                message: "missing anchor".into(),
            };
        };
        Arc::clone(&anchor.lock)
    };
    let _guard = lock.lock().await;
    let mut locked = hub.lock().await;
    let Some(anchor) = locked.anchors.get(anchor_key) else {
        return Reply::Failed {
            message: "missing anchor".into(),
        };
    };
    let Ok(meta) = Root::open(&locked.sync_root)
        .and_then(|top| top.dir(anchor_key))
        .and_then(|folder| folder.metadata(&rel))
    else {
        return Reply::Failed {
            message: "missing file".into(),
        };
    };
    if !(meta.is_file() || meta.is_dir()) {
        return Reply::Failed {
            message: "not a file".into(),
        };
    }
    let is_dir = meta.is_dir();
    let src = locked.sync_root.join(anchor_key).join(&rel);
    let head = anchor.generation;
    let Ok(token) = random_bytes::<16>() else {
        return Reply::Failed {
            message: "token entropy failed".into(),
        };
    };
    let key_bytes = if encryption {
        match random_bytes::<16>() {
            Ok(key) => Some(key),
            Err(_) => {
                return Reply::Failed {
                    message: "key entropy failed".into(),
                };
            }
        }
    } else {
        None
    };
    log::debug!("{anchor_key}: granted get at head {head}");
    locked.permits.insert(
        token,
        Permit {
            dir: src,
            anchor_key: anchor_key.to_string(),
            client_id: request.client_id.clone(),
            kind: JobKind::Reflect {
                client_sends: false,
                delete: false,
                update_only: false,
                ignore: Vec::new(),
                paths: Vec::new(),
                changes: Vec::new(),
                staging: false,
            },
            key: key_bytes,
        },
    );
    drop(locked);
    let hub = Arc::clone(hub);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if hub.lock().await.permits.remove(&token).is_some() {
            log::info!("grant expired");
        }
    });
    Reply::Granted {
        data_port,
        token,
        head,
        client_sends: false,
        delete: false,
        update_only: false,
        dir: is_dir,
        key: key_bytes,
    }
}

async fn handle_data(
    sock: TcpStream,
    hub: &SharedHub,
    session: &zenoh::Session,
    server_id: &str,
) -> Result<(), String> {
    let mut sock = sock;
    let _ = sock.set_nodelay(true);
    let mut token = [0u8; 16];
    timeout(Duration::from_secs(30), sock.read_exact(&mut token))
        .await
        .map_err(|_| "token timed out".to_string())?
        .map_err(|e| format!("token: {e}"))?;
    let (permit, sync_root) = {
        let mut locked = hub.lock().await;
        let staging = matches!(
            locked.permits.get(&token).map(|permit| &permit.kind),
            Some(JobKind::Reflect { staging: true, .. })
        );
        let permit = if staging {
            locked.permits.get(&token).cloned()
        } else {
            locked.permits.remove(&token)
        };
        (
            permit.ok_or_else(|| "unknown or expired token".to_string())?,
            locked.sync_root.clone(),
        )
    };
    let Permit {
        dir,
        anchor_key,
        client_id,
        kind,
        key,
    } = permit;
    let JobKind::Reflect {
        client_sends,
        delete,
        update_only,
        ignore,
        paths,
        changes: _,
        staging,
    } = kind;
    log::debug!("{anchor_key}: transfer for {client_id}, client_sends={client_sends}");
    let mut pinned = None;
    let transfer_dir = if staging {
        Root::open(&sync_root)
            .and_then(|top| top.dir(&anchor_key))
            .and_then(|folder| folder.create_dir_all(".sinkd/stage"))
            .map_err(|e| format!("{anchor_key}: {e}"))?;
        dir.join(".sinkd").join("stage")
    } else {
        let (path, handle) = pin_source(&sync_root, &dir)?;
        pinned = handle;
        path
    };
    if staging && client_sends {
        sinkd_engine::seed_delta(&dir, &transfer_dir, &paths)?;
    }
    let rules = Rules::load(&transfer_dir, &ignore);
    let std_sock = sock.into_std().map_err(|e| e.to_string())?;
    std_sock.set_nonblocking(false).map_err(|e| e.to_string())?;
    let _ = std_sock.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = std_sock.set_write_timeout(Some(Duration::from_secs(120)));
    let stats = tokio::task::spawn_blocking(move || {
        let _pinned = pinned;
        sinkd_engine::hub_transfer(
            &std_sock,
            &dir,
            staging,
            client_sends,
            delete,
            update_only,
            &paths,
            rules,
            key,
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    log::info!(
        "{anchor_key}: files={} bytes={} deleted={}",
        stats.files,
        stats.bytes,
        stats.deleted
    );
    let _ = (session, server_id);
    Ok(())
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

async fn publish_commit(
    hub: &SharedHub,
    session: &zenoh::Session,
    server_id: &str,
    request: &Request,
    token: [u8; 16],
    head: u64,
) {
    let Some(anchor_key) = hub.lock().await.committed.remove(&token) else {
        return;
    };
    let event = HeadEvent {
        anchor_key: anchor_key.clone(),
        head,
        writer: request.client_id.clone(),
    };
    if let Ok(bytes) = encode(&event) {
        if let Err(e) = session
            .put(event_key(server_id, &anchor_key), bytes)
            .await
        {
            log::warn!("event publish {anchor_key}: {e}");
        }
    }
    let mut locked = hub.lock().await;
    locked.events.push_back(Recent {
        anchor_key,
        head,
        writer: request.client_id.clone(),
        at: unix_now(),
    });
    while locked.events.len() > 20 {
        locked.events.pop_front();
    }
}

async fn set_watch(
    hub: &SharedHub,
    request: &Request,
    host: &str,
    anchors: &[WatchAnchor],
) -> Reply {
    let mut locked = hub.lock().await;
    let user = match auth(&mut locked, request) {
        Ok(user) => user,
        Err(message) => return Reply::Failed { message },
    };
    let keys: Vec<String> = match anchors
        .iter()
        .map(|anchor| anchor_key(&user, &anchor.name))
        .collect()
    {
        Ok(keys) => keys,
        Err(message) => return Reply::Failed { message },
    };
    for (anchor, key) in anchors.iter().zip(&keys) {
        let path = if anchor.path.is_empty() {
            anchor.name.clone()
        } else {
            anchor.path.clone()
        };
        if let Err(message) = start_new_folder_fresh(&locked, key) {
            return Reply::Failed { message };
        }
        locked
            .anchors
            .entry(key.clone())
            .and_modify(|existing| {
                existing.path.clone_from(&path);
            })
            .or_insert_with(|| Anchor {
                generation: 0,
                path,
                user: user.clone(),
                share: false,
                id: new_anchor_id(),
                lock: Arc::new(Mutex::new(())),
            });
    }
    locked.watches.insert(
        request.client_id.clone(),
        DeviceWatch {
            host: host.to_string(),
            keys,
        },
    );
    let _ = sinkd_core::remember_device_host(&locked.state_dir, &request.client_id, host);
    if let Err(message) = save_watches(&locked) {
        return Reply::Failed { message };
    }
    let sync_root = locked.sync_root.clone();
    if let Err(message) = save_anchors(&locked, &sync_root) {
        return Reply::Failed { message };
    }
    Reply::Ok
}

async fn drop_watch(hub: &SharedHub, request: &Request, name: &str, delete: bool) -> Reply {
    let mut locked = hub.lock().await;
    let user = match auth(&mut locked, request) {
        Ok(user) => user,
        Err(message) => return Reply::Failed { message },
    };
    let key = match anchor_key(&user, name) {
        Ok(key) => key,
        Err(message) => return Reply::Failed { message },
    };
    if let Some(device) = locked.watches.get_mut(&request.client_id) {
        device.keys.retain(|watched| watched != &key);
    }
    if let Err(message) = save_watches(&locked) {
        return Reply::Failed { message };
    }
    if delete {
        if let Err(message) = delete_hub_copy(&mut locked, &key) {
            return Reply::Failed { message };
        }
    }
    Reply::Ok
}

pub(crate) fn syncing_hosts(hub: &Hub, key: &str) -> Vec<String> {
    let mut hosts: Vec<String> = hub
        .watches
        .values()
        .filter(|device| device.keys.iter().any(|watched| watched == key))
        .map(|device| {
            if device.host.is_empty() {
                "a paired device".to_string()
            } else {
                device.host.clone()
            }
        })
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

pub(crate) fn clear_device_watches(hub: &mut Hub, client_id: &str) -> Result<(), String> {
    hub.watches.remove(client_id);
    save_watches(hub)
}

pub(crate) fn delete_hub_copy(hub: &mut Hub, key: &str) -> Result<(), String> {
    if key.contains("..") || key.contains('\\') || key.starts_with('/') {
        return Err("bad anchor".into());
    }
    if !syncing_hosts(hub, key).is_empty() {
        return Err("a device is still syncing this folder".into());
    }
    if hub.anchors.remove(key).is_none() {
        return Err("missing anchor".into());
    }
    match Root::open(&hub.sync_root).and_then(|top| top.remove_tree(key)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    HubStore::new(hub.sync_root.clone(), hub.state_dir.clone()).forget(key)?;
    let root = hub.sync_root.clone();
    save_anchors(hub, &root)
}

fn watches_file(state_dir: &Path) -> PathBuf {
    state_dir.join("watches.toml")
}

fn load_watches(state_dir: &Path) -> Result<HashMap<String, DeviceWatch>, String> {
    let path = watches_file(state_dir);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let store: WatchStore = toml::from_str(&text).map_err(|e| e.to_string())?;
    Ok(store.clients)
}

fn save_watches(hub: &Hub) -> Result<(), String> {
    let store = WatchStore {
        clients: hub.watches.clone(),
    };
    let text = toml::to_string_pretty(&store).map_err(|e| e.to_string())?;
    atomic_write(&watches_file(&hub.state_dir), text.as_bytes())
}

fn anchors_file(sync_root: &Path) -> PathBuf {
    sync_root.join(".sinkd").join("anchors.toml")
}

fn load_anchors(sync_root: &Path) -> Result<HashMap<String, Anchor>, String> {
    let path = anchors_file(sync_root);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let store: AnchorStore = toml::from_str(&text).map_err(|e| e.to_string())?;
    if store.format != 2 {
        return Err("hub data has no format version; this release needs a fresh sync root".into());
    }
    Ok(store
        .anchors
        .into_iter()
        .filter(|(key, _)| {
            let valid = sinkd_core::valid_anchor_key(key);
            if !valid {
                log::warn!("skipping stored folder with a bad name: {key:?}");
            }
            valid
        })
        .map(|(key, stored)| {
            (
                key,
                Anchor {
                    generation: stored.generation,
                    path: stored.path,
                    user: stored.user,
                    share: stored.share,
                    id: stored.id,
                    lock: Arc::new(Mutex::new(())),
                },
            )
        })
        .collect())
}

fn save_anchors(hub: &Hub, sync_root: &Path) -> Result<(), String> {
    let store = AnchorStore {
        format: 2,
        anchors: hub
            .anchors
            .iter()
            .map(|(key, anchor)| {
                (
                    key.clone(),
                    StoredAnchor {
                        generation: anchor.generation,
                        path: anchor.path.clone(),
                        user: anchor.user.clone(),
                        share: anchor.share,
                        id: anchor.id.clone(),
                    },
                )
            })
            .collect(),
    };
    let text = toml::to_string_pretty(&store).map_err(|e| e.to_string())?;
    atomic_write(&anchors_file(sync_root), text.as_bytes())
}

// Clears the systemd status line when the pair attempt ends.
struct ClearStatus;
impl Drop for ClearStatus {
    fn drop(&mut self) {
        sd_status("");
    }
}

fn sd_status(text: &str) {
    let Ok(notify) = std::env::var("NOTIFY_SOCKET") else {
        return;
    };
    if notify.is_empty() {
        return;
    }
    let msg = format!("STATUS={text}\n");
    let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() else {
        return;
    };
    let _ = send_notify(&sock, &notify, msg.as_bytes());
}

fn send_notify(
    sock: &std::os::unix::net::UnixDatagram,
    addr: &str,
    msg: &[u8],
) -> std::io::Result<usize> {
    // shortcut: filesystem NOTIFY_SOCKET only, upgrade if a host still uses an abstract socket
    if addr.starts_with('@') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "abstract socket",
        ));
    }
    sock.send_to(msg, std::path::Path::new(addr))
}

#[cfg(test)]
mod pair_code_test {
    use std::time::{Duration, Instant};

    use super::take_code;

    #[test]
    fn fixed_code_wins_and_pending_expires() {
        let mut pending = Some(("111111".to_string(), Instant::now()));
        assert_eq!(
            take_code(Some("999999"), &mut pending).as_deref(),
            Some("999999")
        );
        assert!(pending.is_some());
        assert_eq!(take_code(None, &mut pending).as_deref(), Some("111111"));
        assert!(pending.is_none());

        pending = Instant::now()
            .checked_sub(Duration::from_secs(601))
            .map(|at| ("222222".to_string(), at));
        assert!(take_code(None, &mut pending).is_none());
    }
}

#[cfg(test)]
mod watch_test {
    use std::collections::{HashMap, VecDeque};
    use std::sync::Arc;

    use tokio::sync::{watch, Mutex};

    use super::{delete_hub_copy, save_watches, syncing_hosts, Anchor, DeviceWatch, Hub};

    fn hub(root: &std::path::Path) -> Hub {
        let (pair_tx, _) = watch::channel(0_u64);
        Hub {
            anchors: HashMap::new(),
            permits: HashMap::new(),
            committed: HashMap::new(),
            peers: HashMap::new(),
            users: HashMap::new(),
            sync_root: root.to_path_buf(),
            state_dir: root.join("state"),
            watches: HashMap::new(),
            pending: None,
            pair_gen: pair_tx,
            events: VecDeque::default(),
            seen: HashMap::new(),
        }
    }

    #[test]
    fn delete_refuses_a_watched_folder_and_removes_an_unwatched_copy() {
        let root = std::env::temp_dir().join(format!("sinkd-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("tony/abc")).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::write(root.join("tony/abc/note.txt"), b"hi").unwrap();
        let mut hub = hub(&root);
        hub.anchors.insert(
            "tony/abc".into(),
            Anchor {
                generation: 1,
                path: "/Users/tony/Desktop".into(),
                user: "tony".into(),
                share: false,
                id: "id".into(),
                lock: Arc::new(Mutex::new(())),
            },
        );
        hub.watches.insert(
            "dev".into(),
            DeviceWatch {
                host: "macbook".into(),
                keys: vec!["tony/abc".into()],
            },
        );
        save_watches(&hub).unwrap();
        assert_eq!(syncing_hosts(&hub, "tony/abc"), ["macbook"]);
        assert!(delete_hub_copy(&mut hub, "tony/abc").is_err());
        assert!(root.join("tony/abc/note.txt").exists());

        hub.watches.get_mut("dev").unwrap().keys.clear();
        let index = sinkd_engine::index_path(&hub.state_dir, "tony/abc");
        std::fs::create_dir_all(index.parent().unwrap()).unwrap();
        std::fs::write(&index, []).unwrap();
        delete_hub_copy(&mut hub, "tony/abc").unwrap();
        assert!(!hub.anchors.contains_key("tony/abc"));
        assert!(!root.join("tony/abc").exists());
        assert!(!index.exists());

        hub.anchors.insert(
            "tony/abc".into(),
            Anchor {
                generation: 1,
                path: "/Users/tony/Desktop".into(),
                user: "tony".into(),
                share: false,
                id: "id".into(),
                lock: Arc::new(Mutex::new(())),
            },
        );
        hub.watches.insert(
            "other".into(),
            DeviceWatch {
                host: "studio".into(),
                keys: vec!["tony/abc".into()],
            },
        );
        assert_eq!(syncing_hosts(&hub, "tony/abc"), ["studio"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod path_test {
    use super::safe_rel;

    #[test]
    fn rejects_escape_and_hidden_sinkd_paths() {
        assert!(safe_rel("notes.md").is_ok());
        assert!(safe_rel("photos/reef.png").is_ok());
        assert!(safe_rel("../secret").is_err());
        assert!(safe_rel("/etc/passwd").is_err());
        assert!(safe_rel(".sinkd/anchors.toml").is_err());
        assert!(safe_rel("notes.md.sinkd-conflict-phone-1").is_err());
    }
}

#[cfg(test)]
mod notify_test {
    use super::sd_status;

    #[test]
    fn status_reaches_the_notify_socket() {
        let dir = std::env::temp_dir().join(format!("sinkd-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notify.sock");
        let recv = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
        std::env::set_var("NOTIFY_SOCKET", &path);
        sd_status("pair code 424242");
        std::env::remove_var("NOTIFY_SOCKET");
        let mut buf = [0u8; 64];
        let n = recv.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"STATUS=pair code 424242\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod name_test {
    use std::collections::{HashMap, VecDeque};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use sinkd_proto::{encode, Body, Change, Reply, Request, WatchAnchor, WireEntry, VERSION};
    use tokio::sync::{watch, Mutex};

    use super::{answer, Anchor, Hub, SharedHub};

    fn hub(root: &Path) -> SharedHub {
        let (pair_tx, _) = watch::channel(0_u64);
        let mut anchors = HashMap::new();
        anchors.insert(
            "bob/notes".to_string(),
            Anchor {
                generation: 1,
                path: "~/notes".into(),
                user: "bob".into(),
                share: false,
                id: "id".into(),
                lock: Arc::new(Mutex::new(())),
            },
        );
        Arc::new(Mutex::new(Hub {
            anchors,
            permits: HashMap::new(),
            committed: HashMap::new(),
            peers: HashMap::from([("dev".to_string(), [1_u8; 32])]),
            users: HashMap::from([("dev".to_string(), "tony".to_string())]),
            sync_root: root.join("sync"),
            state_dir: root.join("state"),
            watches: HashMap::new(),
            pending: None,
            pair_gen: pair_tx,
            events: VecDeque::default(),
            seen: HashMap::new(),
        }))
    }

    fn outside_tony(sync: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![sync.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                let rel = path.strip_prefix(sync).unwrap().to_path_buf();
                if rel.starts_with("tony") || rel.starts_with(".sinkd/anchors.toml") {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                }
                out.push(rel);
            }
        }
        out.sort();
        out
    }

    async fn ask(hub: &SharedHub, body: Body) -> Reply {
        let request = Request {
            version: VERSION,
            client_id: "dev".into(),
            secret: [1; 32],
            body,
        };
        let bytes = zenoh::bytes::ZBytes::from(encode(&request).unwrap());
        answer(hub, 1, Some(&bytes)).await
    }

    #[tokio::test]
    async fn folder_names_stay_inside_the_user_folder() {
        let root = std::env::temp_dir().join(format!("sinkd-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sync/bob/notes")).unwrap();
        std::fs::create_dir_all(root.join("sync/tony")).unwrap();
        std::fs::create_dir_all(root.join("sync/.sinkd")).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::write(root.join("sync/bob/notes/keep.txt"), b"keep").unwrap();
        let hub = hub(&root);
        let before = outside_tony(&root.join("sync"));
        let names = [
            "../bob/notes",
            "x/../../bob/notes",
            "../new",
            "..",
            ".",
            "",
            "a/./b",
            "a//b",
            "a\\b",
            "a\0b",
            ".sinkd",
            "a/.sinkd/b",
        ];
        for name in names {
            let tree = Body::Tree {
                name: name.into(),
                known_head: 0,
            };
            let push = Body::Push {
                name: name.into(),
                changes: vec![Change {
                    path: "new.txt".into(),
                    base: None,
                    new: Some(WireEntry {
                        kind: 0,
                        hash: [0; 32],
                        size: 0,
                        exec: false,
                        target: String::new(),
                    }),
                    age_ms: 0,
                }],
                encryption: false,
            };
            let pull = Body::Pull {
                name: name.into(),
                paths: vec!["keep.txt".into()],
                encryption: false,
            };
            let watched = Body::Watch {
                host: "h".into(),
                anchors: vec![WatchAnchor {
                    name: name.into(),
                    path: String::new(),
                }],
            };
            let dropped = Body::Drop {
                name: name.into(),
                delete: true,
            };
            for body in [tree, push, pull, watched, dropped] {
                let label = format!("{body:?}");
                let reply = ask(&hub, body).await;
                assert!(matches!(reply, Reply::Failed { .. }), "{label}: {reply:?}");
            }
        }
        assert_eq!(outside_tony(&root.join("sync")), before);
        assert_eq!(
            std::fs::read(root.join("sync/bob/notes/keep.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(hub.lock().await.anchors.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `tony/notes` holds `door`, a link to bob's folder.
    async fn doored(root: &Path) -> SharedHub {
        let sync = root.join("sync");
        std::fs::create_dir_all(sync.join("bob/notes")).unwrap();
        std::fs::create_dir_all(sync.join("tony/notes")).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::write(sync.join("bob/notes/keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink("../../bob/notes", sync.join("tony/notes/door")).unwrap();
        let hub = hub(root);
        for key in ["tony/notes", "tony/notes/inner"] {
            hub.lock().await.anchors.insert(
                key.into(),
                Anchor {
                    generation: 1,
                    path: "p".into(),
                    user: "tony".into(),
                    share: false,
                    id: "id".into(),
                    lock: Arc::new(Mutex::new(())),
                },
            );
        }
        hub
    }

    #[tokio::test]
    async fn list_and_get_stop_at_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = doored(tmp.path()).await;
        let list = Body::List {
            anchor_key: "tony/notes".into(),
            dir: "door".into(),
        };
        let reply = ask(&hub, list).await;
        assert!(
            matches!(&reply, Reply::Listing { entries, .. } if entries.is_empty()),
            "{reply:?}"
        );
        let get = Body::Get {
            anchor_key: "tony/notes".into(),
            path: "door/keep.txt".into(),
            encryption: false,
        };
        let reply = ask(&hub, get).await;
        assert!(matches!(reply, Reply::Failed { .. }), "{reply:?}");
    }

    #[tokio::test]
    async fn a_push_cannot_replace_a_synced_folder_with_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = doored(tmp.path()).await;
        let push = Body::Push {
            name: "notes".into(),
            changes: vec![Change {
                path: "inner".into(),
                base: None,
                new: Some(WireEntry {
                    kind: 1,
                    hash: sinkd_engine::hash_bytes(b"/etc"),
                    size: 4,
                    exec: false,
                    target: "/etc".into(),
                }),
                age_ms: 0,
            }],
            encryption: false,
        };
        let Reply::Need { token, .. } = ask(&hub, push).await else {
            panic!("no grant");
        };
        let stage = tmp.path().join("sync/tony/notes/.sinkd/stage");
        std::fs::create_dir_all(&stage).unwrap();
        std::os::unix::fs::symlink("/etc", stage.join("inner")).unwrap();
        let commit = Body::Commit {
            token,
            paths: vec!["inner".into()],
        };
        let reply = ask(&hub, commit).await;
        assert!(matches!(reply, Reply::Failed { .. }), "{reply:?}");
        assert!(std::fs::symlink_metadata(tmp.path().join("sync/tony/notes/inner")).is_err());
    }

    #[tokio::test]
    async fn a_tree_of_a_slow_scan_is_answered_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = doored(tmp.path()).await;
        let hold = tmp.path().join("state/scan-hold");
        std::fs::write(&hold, "tony/notes 25000\n").unwrap();
        let tree = || Body::Tree {
            name: "notes".into(),
            known_head: 0,
        };
        let reply = ask(&hub, tree()).await;
        assert!(matches!(reply, Reply::Busy), "{reply:?}");
        std::fs::remove_file(&hold).unwrap();
        let reply = ask(&hub, tree()).await;
        assert!(matches!(reply, Reply::Tree { .. }), "{reply:?}");
    }

    #[tokio::test]
    async fn a_request_past_the_limit_is_told_the_hub_is_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = doored(tmp.path()).await;
        let reply = super::admit(&tokio::sync::Semaphore::new(0), &hub, 1, None).await;
        assert!(
            matches!(&reply, Reply::Failed { message } if message == "hub busy"),
            "{reply:?}"
        );
    }

    #[tokio::test]
    async fn requests_are_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = doored(tmp.path()).await;
        let large = Body::Watch {
            host: "h".repeat(129 * 1024 * 1024),
            anchors: Vec::new(),
        };
        let reply = ask(&hub, large).await;
        assert!(matches!(reply, Reply::Failed { .. }), "size: {reply:?}");
        let many = Body::Pull {
            name: "notes".into(),
            paths: vec!["a".into(); 500_001],
            encryption: false,
        };
        let reply = ask(&hub, many).await;
        assert!(matches!(reply, Reply::Failed { .. }), "count");
    }

    #[test]
    fn stored_folder_keys_with_bad_names_are_skipped() {
        let root = std::env::temp_dir().join(format!("sinkd-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".sinkd")).unwrap();
        let row = |key: &str| {
            format!("[anchors.\"{key}\"]\ngeneration = 1\npath = \"p\"\nuser = \"tony\"\nshare = false\n")
        };
        let text = format!("format = 2\n{}{}", row("tony/ok"), row("tony/../bob/notes"));
        std::fs::write(root.join(".sinkd/anchors.toml"), text).unwrap();
        let loaded = super::load_anchors(&root).unwrap();
        let keys: Vec<_> = loaded.keys().collect();
        assert_eq!(keys, ["tony/ok"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
