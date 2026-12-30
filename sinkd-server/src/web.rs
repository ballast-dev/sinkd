//! Admin site on the hub: dashboard, pairing, devices, and the file store.

use std::collections::HashMap;
use std::io::BufReader;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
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
use sinkd_core::{ensure_web_cert, load_peers, random_bytes, remove_peer, ServerSettings};
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex};
use tokio_util::io::ReaderStream;

use crate::{clear_device_watches, delete_hub_copy, syncing_hosts, unix_now, Hub, SharedHub};

#[derive(Clone)]
struct Web {
    hub: SharedHub,
    state_dir: PathBuf,
    pair_port: u16,
    secure: bool,
    sessions: Arc<Mutex<HashMap<String, Instant>>>,
    pair_rx: watch::Receiver<u64>,
    usage: Arc<Mutex<Option<(Instant, Value)>>>,
}

struct TlsListen {
    inner: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
}

impl axum::serve::Listener for TlsListen {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (tcp, addr) = match self.inner.accept().await {
                Ok(pair) => pair,
                Err(error) => {
                    log::warn!("web accept: {error}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            match self.acceptor.accept(tcp).await {
                Ok(tls) => return (tls, addr),
                Err(error) => log::warn!("web tls: {error}"),
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

pub fn install_admin(state: &Path) -> Result<(), String> {
    let path = admin_path(state);
    if path.exists() {
        return Ok(());
    }
    let Ok(password) = std::env::var("SINKD_ADMIN_PASSWORD") else {
        return Ok(());
    };
    if password.is_empty() {
        return Ok(());
    }
    store_password(&path, &password)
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
        axum::serve(
            TlsListen {
                inner: listener,
                acceptor,
            },
            app,
        )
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
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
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
    let cert_file = std::fs::File::open(cert).map_err(|e| e.to_string())?;
    let key_file = std::fs::File::open(key).map_err(|e| e.to_string())?;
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

fn admin_path(state: &Path) -> PathBuf {
    state.join("admin")
}

fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

fn store_password(path: &Path, password: &str) -> Result<(), String> {
    if password.len() < 8 {
        return Err("password must be at least 8 characters".into());
    }
    let hash = hash_password(password)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| {
            use std::io::Write;
            file.write_all(hash.as_bytes())
        })
        .map_err(|e| e.to_string())
}

fn password_matches(state: &Path, password: &str) -> bool {
    let Ok(stored) = std::fs::read_to_string(admin_path(state)) else {
        return false;
    };
    let Ok(parsed) = PasswordHash::new(stored.trim()) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

fn needs_setup(state: &Path) -> bool {
    !admin_path(state).exists()
}

async fn session_ok(web: &Web, headers: &HeaderMap) -> bool {
    let Some(token) = cookie(headers, "sinkd") else {
        return false;
    };
    let mut sessions = web.sessions.lock().await;
    match sessions.get(token).copied() {
        Some(at) if at.elapsed() < Duration::from_hours(168) => true,
        Some(_) => {
            sessions.remove(token);
            false
        }
        None => false,
    }
}

async fn new_session(web: &Web) -> String {
    let bytes = random_bytes::<32>().unwrap_or([0; 32]);
    let token = hex(&bytes);
    web.sessions
        .lock()
        .await
        .insert(token.clone(), Instant::now());
    token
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
    if is_public(path) || session_ok(&web, request.headers()).await {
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
    Json(json!({
        "setup": needs_setup(&web.state_dir),
        "authed": session_ok(&web, &headers).await,
    }))
}

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

async fn setup(
    State(web): State<Web>,
    Json(body): Json<PasswordBody>,
) -> Result<Response, ApiError> {
    if !needs_setup(&web.state_dir) {
        return Err(ApiError::new(StatusCode::CONFLICT, "password already set"));
    }
    store_password(&admin_path(&web.state_dir), &body.password)?;
    Ok(signed_in(&web).await)
}

async fn login(
    State(web): State<Web>,
    Json(body): Json<PasswordBody>,
) -> Result<Response, ApiError> {
    if needs_setup(&web.state_dir) {
        return Err(ApiError::new(StatusCode::CONFLICT, "set a password first"));
    }
    if !password_matches(&web.state_dir, &body.password) {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "wrong password"));
    }
    Ok(signed_in(&web).await)
}

async fn signed_in(web: &Web) -> Response {
    let token = new_session(web).await;
    (
        [(header::SET_COOKIE, session_cookie(&token, web.secure))],
        Json(json!({ "ok": true })),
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

async fn dashboard(State(web): State<Web>) -> Result<Json<Value>, ApiError> {
    let cached = web.usage.lock().await.as_ref().cloned();
    let usage = if let Some((at, value)) = cached {
        if at.elapsed() < Duration::from_secs(30) {
            value
        } else {
            fresh_usage(&web).await?
        }
    } else {
        fresh_usage(&web).await?
    };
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
    })))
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
    let mut ids: Vec<_> = hub.peers.keys().cloned().collect();
    ids.sort();
    ids.into_iter()
        .map(|id| {
            let online = hub
                .seen
                .get(&id)
                .is_some_and(|at| now.saturating_sub(*at) < 90);
            json!({ "id": id, "online": online })
        })
        .collect()
}

fn events_of(hub: &Hub) -> Vec<Value> {
    hub.events
        .iter()
        .rev()
        .map(|event| {
            json!({
                "anchor_key": event.anchor_key,
                "head": event.head,
                "writer": event.writer,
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
    let raw = random_bytes::<4>().map_err(ApiError::bad)?;
    let code = format!("{:06}", u32::from_be_bytes(raw) % 1_000_000);
    web.hub.lock().await.pending = Some((code.clone(), Instant::now()));
    eprintln!("pair code {code} (web)");
    crate::sd_status(&format!("pair code {code}"));
    let _ = sinkd_core::write_pair_code(&web.state_dir, &code);
    let host = public_host(&headers);
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let fingerprint =
        std::fs::read_to_string(web.state_dir.join("fingerprint")).unwrap_or_default();
    let uri = format!(
        "sinkd://{host}:{}?code={code}&fp={}",
        web.pair_port,
        fingerprint.trim()
    );
    let svg = qr_svg(&uri)?;
    Ok(Json(json!({ "code": code, "uri": uri, "svg": svg })))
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
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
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
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct IdQuery {
    id: String,
}

async fn revoke(
    State(web): State<Web>,
    Query(query): Query<IdQuery>,
) -> Result<Json<Value>, ApiError> {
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
    Query(query): Query<KeyQuery>,
) -> Result<Json<Value>, ApiError> {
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
    Query(query): Query<PathQuery>,
) -> Result<Json<Value>, ApiError> {
    let root = web.hub.lock().await.sync_root.clone();
    let dir = resolve_inside(&root, &query.path)?;
    let mut entries = Vec::new();
    let read = std::fs::read_dir(&dir).map_err(|e| ApiError::bad(e.to_string()))?;
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(item.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        entries.push(json!({
            "name": name,
            "dir": meta.is_dir(),
            "size": meta.len(),
        }));
    }
    entries.sort_by(|a, b| {
        let dir = b["dir"].as_bool().cmp(&a["dir"].as_bool());
        dir.then(a["name"].as_str().cmp(&b["name"].as_str()))
    });
    Ok(Json(json!({ "path": query.path, "entries": entries })))
}

async fn raw_file(
    State(web): State<Web>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let root = web.hub.lock().await.sync_root.clone();
    let path = resolve_inside(&root, &query.path)?;
    let meta = std::fs::metadata(&path).map_err(|e| ApiError::bad(e.to_string()))?;
    if !meta.is_file() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "not a file"));
    }
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| ApiError::bad(e.to_string()))?;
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

fn resolve_inside(root: &Path, rel: &str) -> Result<PathBuf, ApiError> {
    if rel.contains('\0') {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "bad path"));
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "bad path"));
    }
    for component in rel_path.components() {
        match component {
            std::path::Component::Normal(name) if name != ".sinkd" && name != ".." => {}
            std::path::Component::CurDir => {}
            _ => return Err(ApiError::new(StatusCode::BAD_REQUEST, "bad path")),
        }
    }
    let root = root
        .canonicalize()
        .map_err(|e| ApiError::bad(e.to_string()))?;
    let joined = root.join(rel_path);
    if !joined.exists() {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "missing path"));
    }
    let canon = joined
        .canonicalize()
        .map_err(|e| ApiError::bad(e.to_string()))?;
    if !canon.starts_with(&root) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "bad path"));
    }
    Ok(canon)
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
    use super::image_type;

    #[test]
    fn inline_preview_accepts_browser_images_only() {
        assert_eq!(image_type("shot.JPG"), Some("image/jpeg"));
        assert_eq!(image_type("icon.png"), Some("image/png"));
        assert_eq!(image_type("note.html"), None);
        assert_eq!(image_type("draw.svg"), None);
        assert_eq!(image_type("readme.txt"), None);
    }
}
