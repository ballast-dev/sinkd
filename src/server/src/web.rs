//! Admin site on the hub: dashboard, pairing, devices, and the file store.

use std::collections::HashMap;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use rustls::pki_types::CertificateDer;
use serde::Deserialize;
use serde_json::{json, Value};
use sinkd_core::{
    admin_matches, admin_needs_claim, admin_needs_setup, admin_user, claim_admin, create_admin,
    ensure_web_cert, load_devices, load_peers, random_bytes, remove_peer, store_admin_password,
    user_matches, Root, ServerSettings,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::time::timeout;
use tokio_util::io::ReaderStream;

use crate::{clear_device_watches, delete_hub_copy, syncing_hosts, unix_now, Hub, SharedHub};

#[derive(Clone)]
struct Web {
    hub: SharedHub,
    state_dir: PathBuf,
    pair_port: u16,
    secure: bool,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    attempts: Arc<Mutex<HashMap<String, Attempt>>>,
    pair_rx: watch::Receiver<u64>,
    usage: Arc<Mutex<Option<(Instant, Value)>>>,
}

#[derive(Clone)]
struct Session {
    at: Instant,
    role: Role,
}

#[derive(Clone)]
enum Role {
    Admin,
    User(String),
}

struct Attempt {
    fails: u32,
    until: Option<Instant>,
}

const TLS_HANDSHAKE: Duration = Duration::from_secs(10);
const TLS_RECORD_HANDSHAKE: u8 = 0x16;

struct TlsListen {
    local: std::net::SocketAddr,
    incoming: mpsc::Receiver<(
        tokio_rustls::server::TlsStream<TcpStream>,
        std::net::SocketAddr,
    )>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TlsListen {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TlsListen {
    fn start(inner: TcpListener, acceptor: tokio_rustls::TlsAcceptor) -> Result<Self, String> {
        let local = inner.local_addr().map_err(|e| e.to_string())?;
        let (tx, incoming) = mpsc::channel(32);
        let task = tokio::spawn(async move {
            loop {
                let (tcp, addr) = match inner.accept().await {
                    Ok(pair) => pair,
                    Err(error) => {
                        log::warn!("web accept: {error}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let acceptor = acceptor.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Err(error) = finish_tls(tcp, addr, acceptor, tx).await {
                        log::warn!("web tls: {error}");
                    }
                });
            }
        });
        Ok(Self {
            local,
            incoming,
            task,
        })
    }
}

async fn finish_tls(
    tcp: TcpStream,
    addr: std::net::SocketAddr,
    acceptor: tokio_rustls::TlsAcceptor,
    tx: mpsc::Sender<(
        tokio_rustls::server::TlsStream<TcpStream>,
        std::net::SocketAddr,
    )>,
) -> Result<(), String> {
    let mut first = [0u8; 1];
    let n = timeout(TLS_HANDSHAKE, tcp.peek(&mut first))
        .await
        .map_err(|_| "handshake timed out".to_string())?
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(());
    }
    if first[0] != TLS_RECORD_HANDSHAKE {
        return redirect_https(tcp).await;
    }
    let tls = timeout(TLS_HANDSHAKE, acceptor.accept(tcp))
        .await
        .map_err(|_| "handshake timed out".to_string())?
        .map_err(|e| e.to_string())?;
    tx.send((tls, addr))
        .await
        .map_err(|_| "web listener closed".to_string())?;
    Ok(())
}

async fn redirect_https(mut tcp: TcpStream) -> Result<(), String> {
    let mut buf = vec![0u8; 2048];
    let mut filled = 0;
    let deadline = Instant::now() + Duration::from_secs(2);
    while filled < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let n = timeout(left, tcp.read(&mut buf[filled..]))
            .await
            .map_err(|_| "http redirect timed out".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        filled += n;
        if buf[..filled].windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf[..filled]);
    let mut lines = text.split("\r\n");
    let path = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .filter(|path| path.starts_with('/') && !path.bytes().any(|b| b.is_ascii_whitespace()))
        .unwrap_or("/");
    let host = lines
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("host").then_some(value.trim())
        })
        .filter(|host| {
            !host.is_empty()
                && host.len() < 256
                && host.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
                })
        })
        .map(str::to_string)
        .or_else(|| tcp.local_addr().ok().map(|addr| addr.to_string()))
        .unwrap_or_else(|| "127.0.0.1:7450".into());
    let response = format!(
        "HTTP/1.1 308 Permanent Redirect\r\nLocation: https://{host}{path}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    tcp.write_all(response.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let _ = tcp.shutdown().await;
    Ok(())
}

impl axum::serve::Listener for TlsListen {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Some(pair) = self.incoming.recv().await {
                return pair;
            }
            std::future::pending::<()>().await;
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local)
    }
}

pub fn install_admin(state: &Path) -> Result<(), String> {
    if !admin_needs_setup(state) {
        return Ok(());
    }
    let Ok(password) = std::env::var("SINKD_ADMIN_PASSWORD") else {
        return Ok(());
    };
    if password.is_empty() {
        return Ok(());
    }
    store_admin_password(state, &password)
}

pub async fn serve(
    settings: ServerSettings,
    hub: SharedHub,
    pair_rx: watch::Receiver<u64>,
    listener: TcpListener,
    mut stop: watch::Receiver<bool>,
) -> Result<(), String> {
    let secure = settings.web_tls;
    let web = Web {
        hub,
        state_dir: settings.state_dir.clone(),
        pair_port: settings.pair_port,
        secure,
        sessions: Arc::new(Mutex::new(HashMap::new())),
        attempts: Arc::new(Mutex::new(HashMap::new())),
        pair_rx,
        usage: Arc::new(Mutex::new(None)),
    };
    let app = router(web);
    let shutdown = async move {
        let _ = stop.wait_for(|stop| *stop).await;
    };
    if secure {
        let (cert, key) = ensure_web_cert(&settings.state_dir)?;
        let acceptor = tls_acceptor(&cert, &key)?;
        axum::serve(TlsListen::start(listener, acceptor)?, app)
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(|e| e.to_string())
    } else {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(|e| e.to_string())
    }
}

fn router(web: Web) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/api/session", get(session_info))
        .route("/api/setup", post(setup))
        .route("/api/claim", post(claim))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/home", get(home))
        .route("/api/dashboard", get(dashboard))
        .route("/api/pair", post(arm_pair))
        .route("/api/pair/events", get(pair_events))
        .route("/api/devices", delete(revoke))
        .route("/api/anchors", delete(forget))
        .route("/api/files", get(files))
        .route("/api/files/raw", get(raw_file))
        .fallback(asset)
        .layer(middleware::from_fn_with_state(web.clone(), require_auth))
        .with_state(web)
}

fn tls_acceptor(cert: &Path, key: &Path) -> Result<tokio_rustls::TlsAcceptor, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert_file = sinkd_core::check_owned_links(cert)
        .and_then(|()| std::fs::File::open(cert))
        .map_err(|e| e.to_string())?;
    let key_file = sinkd_core::check_owned_links(key)
        .and_then(|()| std::fs::File::open(key))
        .map_err(|e| e.to_string())?;
    let certs = rustls_pemfile::certs(&mut BufReader::new(cert_file))
        .collect::<Result<Vec<CertificateDer<'static>>, _>>()
        .map_err(|e| e.to_string())?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_file))
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "web key is empty".to_string())?;
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

async fn session_role(web: &Web, headers: &HeaderMap) -> Option<Role> {
    let token = cookie(headers, "sinkd")?;
    let mut sessions = web.sessions.lock().await;
    match sessions.get(token) {
        Some(session) if session.at.elapsed() < Duration::from_hours(168) => {
            Some(session.role.clone())
        }
        Some(_) => {
            sessions.remove(token);
            None
        }
        None => None,
    }
}

async fn new_session(web: &Web, role: Role) -> String {
    let bytes = random_bytes::<32>().unwrap_or([0; 32]);
    let token = hex(&bytes);
    web.sessions.lock().await.insert(
        token.clone(),
        Session {
            at: Instant::now(),
            role,
        },
    );
    token
}

async fn require_admin(web: &Web, headers: &HeaderMap) -> Result<(), ApiError> {
    match session_role(web, headers).await {
        Some(Role::Admin) => Ok(()),
        Some(Role::User(_)) => Err(ApiError::new(StatusCode::FORBIDDEN, "administrator only")),
        None => Err(ApiError::new(StatusCode::UNAUTHORIZED, "sign in")),
    }
}

fn attempt_key(user: &str) -> String {
    user.trim().to_ascii_lowercase()
}

async fn blocked(web: &Web, user: &str) -> bool {
    let mut attempts = web.attempts.lock().await;
    let Some(attempt) = attempts.get_mut(&attempt_key(user)) else {
        return false;
    };
    match attempt.until {
        Some(until) if Instant::now() < until => true,
        Some(_) => {
            attempts.remove(&attempt_key(user));
            false
        }
        None => false,
    }
}

async fn note_failure(web: &Web, user: &str) {
    let mut attempts = web.attempts.lock().await;
    let attempt = attempts.entry(attempt_key(user)).or_insert(Attempt {
        fails: 0,
        until: None,
    });
    attempt.fails = attempt.fails.saturating_add(1);
    if attempt.fails >= 5 {
        attempt.until = Some(Instant::now() + Duration::from_secs(60));
        attempt.fails = 0;
    }
}

async fn clear_failures(web: &Web, user: &str) {
    web.attempts.lock().await.remove(&attempt_key(user));
}

fn session_cookie(token: &str, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("sinkd={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=604800{secure}")
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

fn public_host(headers: &HeaderMap) -> String {
    let Some(raw) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return "localhost".into();
    };
    let host = if let Some(rest) = raw.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        raw.split(':').next().unwrap_or(raw)
    };
    if host.is_empty() {
        "localhost".into()
    } else {
        host.to_string()
    }
}

async fn require_auth(State(web): State<Web>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if is_public(path) || session_role(&web, request.headers()).await.is_some() {
        return next.run(request).await;
    }
    StatusCode::UNAUTHORIZED.into_response()
}

fn is_public(path: &str) -> bool {
    matches!(
        path,
        "/healthz"
            | "/api/session"
            | "/api/setup"
            | "/api/claim"
            | "/api/login"
            | "/"
            | "/app.js"
            | "/app.css"
            | "/favicon.svg"
            | "/moonhouse.ttf"
    )
}

async fn health() -> &'static str {
    "ok\n"
}

async fn session_info(State(web): State<Web>, headers: HeaderMap) -> Json<Value> {
    let role = session_role(&web, &headers).await;
    let (user, kind) = match &role {
        Some(Role::Admin) => (admin_user(&web.state_dir), "admin"),
        Some(Role::User(name)) => (Some(name.clone()), "user"),
        None => (None, ""),
    };
    Json(json!({
        "setup": admin_needs_setup(&web.state_dir),
        "claim": admin_needs_claim(&web.state_dir),
        "authed": role.is_some(),
        "role": kind,
        "user": user,
        "admin_user": admin_user(&web.state_dir),
    }))
}

#[derive(Deserialize)]
struct PasswordBody {
    #[serde(default)]
    user: String,
    password: String,
}

async fn setup(
    State(web): State<Web>,
    Json(body): Json<PasswordBody>,
) -> Result<Response, ApiError> {
    if !admin_needs_setup(&web.state_dir) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "administrator already set",
        ));
    }
    let user = create_admin(&web.state_dir, &body.user, &body.password)?;
    Ok(signed_in(&web, Role::Admin, &user).await)
}

async fn claim(
    State(web): State<Web>,
    Json(body): Json<PasswordBody>,
) -> Result<Response, ApiError> {
    if admin_needs_setup(&web.state_dir) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "set up the administrator account first",
        ));
    }
    if blocked(&web, "admin").await {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many tries. Wait a minute and try again.",
        ));
    }
    match claim_admin(&web.state_dir, &body.password, &body.user) {
        Ok(user) => {
            clear_failures(&web, "admin").await;
            Ok(signed_in(&web, Role::Admin, &user).await)
        }
        Err(message) if message == "wrong password" => {
            note_failure(&web, "admin").await;
            Err(ApiError::new(StatusCode::UNAUTHORIZED, "wrong password"))
        }
        Err(message) => Err(ApiError::bad(message)),
    }
}

async fn login(
    State(web): State<Web>,
    Json(body): Json<PasswordBody>,
) -> Result<Response, ApiError> {
    if admin_needs_setup(&web.state_dir) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "set up the administrator account first",
        ));
    }
    let typed = body.user.trim();
    let admin_name = admin_user(&web.state_dir);
    let as_admin = typed.is_empty()
        || admin_name
            .as_deref()
            .is_some_and(|name| typed.eq_ignore_ascii_case(name));
    let key = if as_admin {
        admin_name.clone().unwrap_or_else(|| "admin".into())
    } else {
        typed.to_ascii_lowercase()
    };
    if blocked(&web, &key).await {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many tries. Wait a minute and try again.",
        ));
    }
    if as_admin {
        if !admin_matches(&web.state_dir, &body.password) {
            note_failure(&web, &key).await;
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "wrong username or password",
            ));
        }
        clear_failures(&web, &key).await;
        let name = admin_name.unwrap_or_default();
        return Ok(signed_in(&web, Role::Admin, &name).await);
    }
    if !user_matches(&web.state_dir, typed, &body.password) {
        note_failure(&web, &key).await;
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "wrong username or password",
        ));
    }
    clear_failures(&web, &key).await;
    let name = typed.to_ascii_lowercase();
    Ok(signed_in(&web, Role::User(name.clone()), &name).await)
}

async fn signed_in(web: &Web, role: Role, user: &str) -> Response {
    let token = new_session(web, role.clone()).await;
    let kind = match role {
        Role::Admin => "admin",
        Role::User(_) => "user",
    };
    (
        [(header::SET_COOKIE, session_cookie(&token, web.secure))],
        Json(json!({ "ok": true, "role": kind, "user": user })),
    )
        .into_response()
}

async fn logout(State(web): State<Web>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie(&headers, "sinkd") {
        web.sessions.lock().await.remove(token);
    }
    (
        [(
            header::SET_COOKIE,
            "sinkd=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
        )],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn dashboard(State(web): State<Web>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require_admin(&web, &headers).await?;
    let usage = usage_snapshot(&web).await?;
    let (disk, devices, events, anchors) = {
        let hub = web.hub.lock().await;
        let disk = disk_space(&hub.sync_root).unwrap_or((0, 0));
        let mut anchors = usage["anchors"].clone();
        if let Some(rows) = anchors.as_array_mut() {
            for row in rows {
                let key = row["key"].as_str().unwrap_or("").to_string();
                row["syncing"] = json!(syncing_hosts(&hub, &key));
            }
        }
        (disk, devices_of(&hub), events_of(&hub), anchors)
    };
    Ok(Json(json!({
        "disk": { "total": disk.0, "free": disk.1 },
        "folders": usage["folders"],
        "files": usage["files"],
        "anchors": anchors,
        "devices": devices,
        "events": events,
        "users": user_usage(&anchors),
    })))
}

fn user_usage(anchors: &Value) -> Value {
    let mut totals: HashMap<String, u64> = HashMap::new();
    if let Some(rows) = anchors.as_array() {
        for row in rows {
            let user = row["user"].as_str().unwrap_or("").to_string();
            let bytes = row["bytes"].as_u64().unwrap_or(0);
            *totals.entry(user).or_insert(0) += bytes;
        }
    }
    let mut rows: Vec<_> = totals
        .into_iter()
        .map(|(user, bytes)| json!({ "user": user, "bytes": bytes }))
        .collect();
    rows.sort_by(|a, b| a["user"].as_str().cmp(&b["user"].as_str()));
    json!(rows)
}

async fn home(State(web): State<Web>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let Some(Role::User(user)) = session_role(&web, &headers).await else {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "sign in as a user"));
    };
    let usage = usage_snapshot(&web).await?;
    let disk = {
        let hub = web.hub.lock().await;
        disk_space(&hub.sync_root).unwrap_or((0, 0))
    };
    let mut anchors = Vec::new();
    let mut bytes = 0_u64;
    if let Some(rows) = usage["anchors"].as_array() {
        for row in rows {
            if row["user"].as_str() == Some(user.as_str()) {
                bytes = bytes.saturating_add(row["bytes"].as_u64().unwrap_or(0));
                anchors.push(row.clone());
            }
        }
    }
    Ok(Json(json!({
        "user": user,
        "disk": { "total": disk.0, "free": disk.1 },
        "bytes": bytes,
        "anchors": anchors,
    })))
}

async fn usage_snapshot(web: &Web) -> Result<Value, ApiError> {
    let live = {
        let hub = web.hub.lock().await;
        let mut keys: Vec<String> = hub.anchors.keys().cloned().collect();
        keys.sort();
        keys
    };
    let cached = web.usage.lock().await.as_ref().cloned();
    if let Some((at, value)) = cached {
        if at.elapsed() < Duration::from_secs(30) && cached_anchor_keys(&value) == live {
            return Ok(value);
        }
    }
    fresh_usage(web).await
}

fn cached_anchor_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value["anchors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["key"].as_str().map(str::to_string))
        .collect();
    keys.sort();
    keys
}

async fn fresh_usage(web: &Web) -> Result<Value, ApiError> {
    let root = web.hub.lock().await.sync_root.clone();
    let anchors: Vec<(String, String, String, bool)> = web
        .hub
        .lock()
        .await
        .anchors
        .iter()
        .map(|(key, anchor)| {
            (
                key.clone(),
                anchor.path.clone(),
                anchor.user.clone(),
                anchor.share,
            )
        })
        .collect();
    let value = tokio::task::spawn_blocking(move || anchor_usage(&root, &anchors))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    *web.usage.lock().await = Some((Instant::now(), value.clone()));
    Ok(value)
}

fn anchor_usage(root: &Path, anchors: &[(String, String, String, bool)]) -> Value {
    let mut rows = Vec::new();
    let mut folders = 0_u64;
    let mut files = 0_u64;
    for (key, path, user, share) in anchors {
        let (bytes, file_n, folder_n) = walk_usage(&root.join(key));
        folders += folder_n;
        files += file_n;
        rows.push(json!({
            "key": key,
            "path": path,
            "user": user,
            "share": share,
            "bytes": bytes,
            "files": file_n,
            "folders": folder_n,
        }));
    }
    rows.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
    json!({ "folders": folders, "files": files, "anchors": rows })
}

fn walk_usage(dir: &Path) -> (u64, u64, u64) {
    let mut bytes = 0_u64;
    let mut files = 0_u64;
    let mut folders = 0_u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&path) else {
            continue;
        };
        for item in read.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(item.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                folders += 1;
                stack.push(item.path());
            } else if meta.is_file() {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    (bytes, files, folders)
}

fn devices_of(hub: &Hub) -> Vec<Value> {
    let now = unix_now();
    let devices = load_devices(&hub.state_dir).unwrap_or_default();
    let mut ids: Vec<_> = hub.peers.keys().cloned().collect();
    ids.sort();
    ids.into_iter()
        .map(|id| {
            let seen = hub.seen.get(&id).copied();
            let online = seen.is_some_and(|at| now.saturating_sub(at) < 90);
            let host = devices
                .get(&id)
                .map(|device| device.host.clone())
                .filter(|host| !host.is_empty())
                .or_else(|| hub.watches.get(&id).map(|watch| watch.host.clone()))
                .unwrap_or_default();
            let user = hub.users.get(&id).cloned().unwrap_or_default();
            json!({
                "id": id,
                "online": online,
                "host": host,
                "user": user,
                "last_seen": seen,
            })
        })
        .collect()
}

fn events_of(hub: &Hub) -> Vec<Value> {
    let devices = load_devices(&hub.state_dir).unwrap_or_default();
    hub.events
        .iter()
        .rev()
        .map(|event| {
            let host = devices
                .get(&event.writer)
                .map(|device| device.host.clone())
                .filter(|host| !host.is_empty())
                .unwrap_or_else(|| event.writer.clone());
            json!({
                "anchor_key": event.anchor_key,
                "head": event.head,
                "writer": event.writer,
                "host": host,
                "at": event.at,
            })
        })
        .collect()
}

fn disk_space(path: &Path) -> Result<(u64, u64), String> {
    let text = path.to_string_lossy();
    let c_path = std::ffi::CString::new(text.as_ref()).map_err(|e| e.to_string())?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // Safety: `stat` is a valid out-object and `c_path` is a NUL-terminated path.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &raw mut stat) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // f_frsize is u64 everywhere. f_blocks and f_bavail are u32 on macOS.
    let block = stat.f_frsize;
    #[cfg(target_vendor = "apple")]
    let (blocks, avail) = (u64::from(stat.f_blocks), u64::from(stat.f_bavail));
    #[cfg(not(target_vendor = "apple"))]
    let (blocks, avail) = (stat.f_blocks, stat.f_bavail);
    let total = block.saturating_mul(blocks);
    let free = block.saturating_mul(avail);
    Ok((total, free))
}

async fn arm_pair(State(web): State<Web>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require_admin(&web, &headers).await?;
    let raw = random_bytes::<4>().map_err(ApiError::bad)?;
    let code = format!("{:06}", u32::from_be_bytes(raw) % 1_000_000);
    web.hub.lock().await.pending = Some((code.clone(), Instant::now()));
    eprintln!("pair code {code} (web)");
    crate::sd_status(&format!("pair code {code}"));
    if let Err(e) = sinkd_core::write_pair_code(&web.state_dir, &code) {
        log::warn!("pair code file: {e}");
    }
    let host = public_host(&headers);
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let fingerprint =
        std::fs::read_to_string(web.state_dir.join("fingerprint")).unwrap_or_default();
    let fingerprint = fingerprint.trim().to_string();
    let uri = format!(
        "sinkd://{host}:{}?code={code}&fp={fingerprint}",
        web.pair_port
    );
    let svg = qr_svg(&uri)?;
    Ok(Json(
        json!({ "code": code, "uri": uri, "svg": svg, "fingerprint": fingerprint }),
    ))
}

fn qr_svg(uri: &str) -> Result<String, ApiError> {
    let code = qrcode::QrCode::new(uri.as_bytes()).map_err(|e| ApiError::bad(e.to_string()))?;
    Ok(code
        .render::<qrcode::render::svg::Color<'_>>()
        .min_dimensions(220, 220)
        .build())
}

async fn pair_events(
    State(web): State<Web>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError> {
    require_admin(&web, &headers).await?;
    let mut rx = web.pair_rx.clone();
    // A fresh receiver treats the current value as unseen, so `changed`
    // would return immediately and the page would say the code expired.
    rx.mark_unchanged();
    let stream = stream::unfold(Some(rx), |state| async move {
        let mut rx = state?;
        let start = *rx.borrow();
        let changed = tokio::time::timeout(Duration::from_mins(10), rx.changed()).await;
        let event = match changed {
            Ok(Ok(())) if *rx.borrow() != start => Event::default().data("paired"),
            _ => Event::default().event("timeout").data("timeout"),
        };
        Some((Ok(event), None))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
struct IdQuery {
    id: String,
}

async fn revoke(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(query): Query<IdQuery>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&web, &headers).await?;
    remove_peer(&web.state_dir, &query.id).map_err(ApiError::bad)?;
    let mut hub = web.hub.lock().await;
    hub.peers = load_peers(&web.state_dir).map_err(ApiError::bad)?;
    hub.users = crate::load_users(&web.state_dir).map_err(ApiError::bad)?;
    hub.seen.remove(&query.id);
    clear_device_watches(&mut hub, &query.id).map_err(ApiError::bad)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct KeyQuery {
    key: String,
}

async fn forget(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(query): Query<KeyQuery>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&web, &headers).await?;
    let mut hub = web.hub.lock().await;
    delete_hub_copy(&mut hub, &query.key).map_err(|message| {
        if message == "missing anchor" {
            ApiError::new(StatusCode::NOT_FOUND, message)
        } else {
            ApiError::bad(message)
        }
    })?;
    *web.usage.lock().await = None;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    inline: bool,
}

async fn files(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(query): Query<PathQuery>,
) -> Result<Json<Value>, ApiError> {
    let path = scoped_path(&web, &headers, &query.path).await?;
    let root = web.hub.lock().await.sync_root.clone();
    let (top, rel) = open_inside(&root, &path)?;
    let mut entries = Vec::new();
    let dir = top.dir(&rel).map_err(|e| missing(&e))?;
    for name in dir.list("").map_err(|e| ApiError::bad(e.to_string()))? {
        let Ok(meta) = dir.metadata(&name) else {
            continue;
        };
        let name = name.to_string_lossy().to_string();
        if name.starts_with('.') || meta.is_symlink() {
            continue;
        }
        entries.push(json!({
            "name": name,
            "dir": meta.is_dir(),
            "size": meta.size,
        }));
    }
    entries.sort_by(|a, b| {
        let dir = b["dir"].as_bool().cmp(&a["dir"].as_bool());
        dir.then(a["name"].as_str().cmp(&b["name"].as_str()))
    });
    Ok(Json(json!({ "path": path, "entries": entries })))
}

async fn raw_file(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let scoped = scoped_path(&web, &headers, &query.path).await?;
    let root = web.hub.lock().await.sync_root.clone();
    let (top, path) = open_inside(&root, &scoped)?;
    if !top.metadata(&path).map_err(|e| missing(&e))?.is_file() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "not a file"));
    }
    let file = top.open_file(&path).map_err(|e| missing(&e))?;
    let meta = file.metadata().map_err(|e| ApiError::bad(e.to_string()))?;
    let file = tokio::fs::File::from_std(file);
    let name = path.file_name().map_or_else(
        || "download".into(),
        |name| name.to_string_lossy().replace('"', ""),
    );
    if query.inline {
        let Some(mime) = image_type(&name) else {
            return Err(ApiError::bad("not an image"));
        };
        if meta.len() > IMAGE_PREVIEW_CAP {
            return Err(ApiError::bad("too large to preview"));
        }
        return Ok((
            [
                (header::CONTENT_TYPE, mime.to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("inline; filename=\"{name}\""),
                ),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
            ],
            Body::from_stream(ReaderStream::new(file)),
        )
            .into_response());
    }
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}

const IMAGE_PREVIEW_CAP: u64 = 50 * 1024 * 1024;

fn image_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

async fn scoped_path(web: &Web, headers: &HeaderMap, path: &str) -> Result<String, ApiError> {
    match session_role(web, headers).await {
        Some(Role::Admin) => Ok(path.to_string()),
        Some(Role::User(user)) => {
            let prefix = format!("{user}/");
            if path == user || path.starts_with(&prefix) {
                Ok(path.to_string())
            } else {
                Err(ApiError::new(StatusCode::FORBIDDEN, "not your files"))
            }
        }
        None => Err(ApiError::new(StatusCode::UNAUTHORIZED, "sign in")),
    }
}

/// The sync root and the clean path below it. Nothing below is reached through a link.
fn open_inside(root: &Path, rel: &str) -> Result<(Root, PathBuf), ApiError> {
    let bad = || ApiError::new(StatusCode::BAD_REQUEST, "bad path");
    let mut clean = PathBuf::new();
    for component in Path::new(rel).components() {
        match component {
            std::path::Component::Normal(name) if name != ".sinkd" => clean.push(name),
            std::path::Component::CurDir => {}
            _ => return Err(bad()),
        }
    }
    let top = Root::open(root).map_err(|e| ApiError::bad(e.to_string()))?;
    Ok((top, clean))
}

fn missing(err: &std::io::Error) -> ApiError {
    match err.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            ApiError::new(StatusCode::NOT_FOUND, "missing path")
        }
        _ => ApiError::bad(err.to_string()),
    }
}

#[derive(rust_embed::RustEmbed)]
#[folder = "web/"]
struct Assets;

async fn asset(uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(file) = Assets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ext = Path::new(path).extension();
    let mime = if ext.is_some_and(|ext| ext.eq_ignore_ascii_case("js")) {
        "text/javascript; charset=utf-8"
    } else if ext.is_some_and(|ext| ext.eq_ignore_ascii_case("css")) {
        "text/css; charset=utf-8"
    } else if ext.is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) {
        "image/svg+xml"
    } else if ext.is_some_and(|ext| ext.eq_ignore_ascii_case("ttf")) {
        "font/ttf"
    } else {
        "text/html; charset=utf-8"
    };
    ([(header::CONTENT_TYPE, mime)], file.data.to_vec()).into_response()
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self::bad(message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, self.message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::routing::get;
    use axum::Router;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, Error, SignatureScheme};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::{image_type, tls_acceptor, Role, Session, TlsListen, Web};

    #[test]
    fn inline_preview_accepts_browser_images_only() {
        assert_eq!(image_type("shot.JPG"), Some("image/jpeg"));
        assert_eq!(image_type("icon.png"), Some("image/png"));
        assert_eq!(image_type("note.html"), None);
        assert_eq!(image_type("draw.svg"), None);
        assert_eq!(image_type("readme.txt"), None);
    }

    #[derive(Debug)]
    struct TrustAny;

    impl ServerCertVerifier for TrustAny {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    #[tokio::test]
    async fn tls_page_survives_a_stalled_client_and_redirects_http() {
        let dir = std::env::temp_dir().join(format!(
            "sinkd-web-tls-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        sinkd_core::ensure_server_identity(&dir).unwrap();
        let (cert, key) = sinkd_core::ensure_web_cert(&dir).unwrap();
        let acceptor = tls_acceptor(&cert, &key).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let listen = TlsListen::start(listener, acceptor).unwrap();
        tokio::spawn(async move {
            axum::serve(listen, Router::new().route("/", get(|| async { "hub" })))
                .await
                .unwrap();
        });

        let _stall = TcpStream::connect(addr).await.unwrap();

        let mut http = TcpStream::connect(addr).await.unwrap();
        http.write_all(b"GET /setup HTTP/1.1\r\nHost: localhost:7450\r\n\r\n")
            .await
            .unwrap();
        let mut reply = vec![0u8; 256];
        let n = tokio::time::timeout(Duration::from_secs(2), http.read(&mut reply))
            .await
            .unwrap()
            .unwrap();
        let reply = String::from_utf8_lossy(&reply[..n]);
        assert!(reply.starts_with("HTTP/1.1 308"), "{reply}");
        assert!(
            reply.contains("Location: https://localhost:7450/setup"),
            "{reply}"
        );

        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(TrustAny))
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut tls = connector
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();
        tls.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut body = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), tls.read_to_end(&mut body))
            .await
            .unwrap()
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("hub"), "{body}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn web_files_stop_at_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let sync = tmp.path().join("sync");
        std::fs::create_dir_all(sync.join("bob/notes")).unwrap();
        std::fs::create_dir_all(sync.join("tony")).unwrap();
        std::fs::write(sync.join("bob/notes/keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink("../bob/notes", sync.join("tony/door")).unwrap();
        let (web, headers) = test_web(tmp.path(), "tony");
        for path in ["tony/door", "tony/door/keep.txt"] {
            let query = || {
                axum::extract::Query(super::PathQuery {
                    path: path.into(),
                    inline: false,
                })
            };
            let state = axum::extract::State(web.clone());
            assert!(
                super::files(state.clone(), headers.clone(), query())
                    .await
                    .is_err(),
                "{path}"
            );
            assert!(
                super::raw_file(state, headers.clone(), query())
                    .await
                    .is_err(),
                "{path}"
            );
        }
    }

    fn test_web(root: &std::path::Path, user: &str) -> (Web, axum::http::HeaderMap) {
        let (pair_tx, pair_rx) = tokio::sync::watch::channel(0_u64);
        let session = Session {
            at: std::time::Instant::now(),
            role: Role::User(user.into()),
        };
        let web = Web {
            hub: Arc::new(tokio::sync::Mutex::new(crate::Hub {
                anchors: std::collections::HashMap::new(),
                permits: std::collections::HashMap::new(),
                committed: std::collections::HashMap::new(),
                peers: std::collections::HashMap::new(),
                users: std::collections::HashMap::new(),
                sync_root: root.join("sync"),
                state_dir: root.join("state"),
                watches: std::collections::HashMap::new(),
                pending: None,
                pair_gen: pair_tx,
                events: std::collections::VecDeque::default(),
                seen: std::collections::HashMap::new(),
            })),
            state_dir: root.join("state"),
            pair_port: 0,
            secure: false,
            sessions: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::from([("t".to_string(), session)]))),
            attempts: Arc::default(),
            pair_rx,
            usage: Arc::default(),
        };
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(axum::http::header::COOKIE, "sinkd=t".parse().unwrap());
        (web, headers)
    }
}
