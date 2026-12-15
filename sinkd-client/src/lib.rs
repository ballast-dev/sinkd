//! Watches anchors, asks the server for a token, and runs libreflect on a TCP socket.

mod status;

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use notify::RecursiveMode;
use notify_debouncer_full::new_debouncer;
use sinkd_core::ClientSettings;
use sinkd_core::{
    anchor_id, anchor_key, config_dir, ensure_client_id, hostname, load_client_bundle,
    manifest_path, open_session, preserve, read_basis, remembered_host, save_client_bundle, serve,
    socket_path, user_name, write_basis, Role, Watch,
};
use sinkd_proto::{
    decode, encode, events_selector, rpc_key, AnchorInfo, Body, EntryInfo, HeadEvent, Reply,
    Request, VERSION,
};
use sinkd_reflect::{sync_socket, Opts, Side};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::timeout;

pub use sinkd_core::{load_client, ClientOverrides};

/// `sinkd://host:7449?code=123456` or a plain host. An explicit `code` wins over the query.
pub fn parse_pair_target(
    input: &str,
    port: u16,
    code: Option<String>,
) -> Result<(String, u16, Option<String>), String> {
    let input = input.trim();
    let Some(rest) = input.strip_prefix("sinkd://") else {
        return Ok((input.to_string(), port, code));
    };
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut from_uri = None;
    for part in query.split('&') {
        if let Some(value) = part.strip_prefix("code=") {
            if !value.is_empty() {
                from_uri = Some(value.to_string());
            }
        }
    }
    let (host, uri_port) = split_host_port(addr)?;
    if host.is_empty() {
        return Err("pair link is missing a host".into());
    }
    Ok((host, uri_port.unwrap_or(port), code.or(from_uri)))
}

fn split_host_port(addr: &str) -> Result<(String, Option<u16>), String> {
    if let Some(rest) = addr.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| "pair link has a bad address".to_string())?;
        let port = tail
            .strip_prefix(':')
            .map(|text| {
                text.parse::<u16>()
                    .map_err(|_| "pair link has a bad port".to_string())
            })
            .transpose()?;
        return Ok((host.to_string(), port));
    }
    match addr.rsplit_once(':') {
        Some((host, text)) if !host.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) => {
            let port = text
                .parse::<u16>()
                .map_err(|_| "pair link has a bad port".to_string())?;
            Ok((host.to_string(), Some(port)))
        }
        _ => Ok((addr.to_string(), None)),
    }
}

pub async fn pair(state: &Path, host: &str, port: u16, code: Option<String>) -> Result<(), String> {
    let client_id = ensure_client_id(state)?;
    let mut sock = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("pair {host}:{port}: {e}"))?;
    write_frame(&mut sock, client_id.as_bytes()).await?;
    let ready = read_frame(&mut sock).await?;
    if ready != b"ready" {
        return Err("server did not accept a pair".into());
    }
    let code = if let Some(code) = code {
        code
    } else {
        eprint!("code from the server: ");
        let line = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            Ok::<String, String>(line)
        })
        .await
        .map_err(|e| e.to_string())??;
        line.trim().to_string()
    };
    write_frame(&mut sock, code.trim().as_bytes()).await?;
    let status = read_frame(&mut sock).await?;
    if status != b"ok" {
        return Err("pair rejected".into());
    }
    let server_id = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let ca = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let cert = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let key = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let secret_bytes = read_frame(&mut sock).await?;
    let secret: [u8; 32] = secret_bytes
        .try_into()
        .map_err(|_| "server secret was not 32 bytes".to_string())?;
    save_client_bundle(state, server_id.trim(), host, &ca, &cert, &key, &secret)?;
    log::info!("paired with {host} ({})", server_id.trim());
    Ok(())
}

pub async fn run(settings: ClientSettings) -> Result<(), String> {
    let bundle = load_client_bundle(&settings.state_dir)?;
    let session = open_session(
        &bundle.ca_pem,
        &bundle.cert_pem,
        &bundle.key_pem,
        Role::Client {
            host: &settings.server,
            port: settings.zenoh_port,
        },
    )
    .await?;
    let rpc = rpc_key(&bundle.server_id);
    let subscriber = session
        .declare_subscriber(events_selector(&bundle.server_id))
        .await
        .map_err(|e| e.to_string())?;

    let (stop_tx, mut stop_rx) = watch::channel(false);
    let (reload_tx, mut reload_rx) = tokio::sync::mpsc::unbounded_channel();
    let applying = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
    let flag = Arc::clone(&applying);
    let mut debouncer = new_debouncer(
        Duration::from_millis(400),
        None,
        move |result: notify_debouncer_full::DebounceEventResult| {
            if flag.load(Ordering::Relaxed) {
                return;
            }
            let Ok(events) = result else { return };
            for event in events {
                for path in event.event.paths {
                    let _ = tx.send(path);
                }
            }
        },
    )
    .map_err(|e| e.to_string())?;

    let watches = prepare(&settings.watches, &settings.config_file)?;
    for watch in &watches {
        debouncer
            .watch(&watch.path, RecursiveMode::Recursive)
            .map_err(|e| anchor_setup_err(&watch.path, &e, &settings.config_file))?;
        log::info!("watching {}", watch.path.display());
    }
    let (live, status_rx) = status::Live::open(&watches);
    let paused = Arc::new(AtomicBool::new(false));
    let (pause_tx, mut pause_rx) = watch::channel(false);
    {
        let stop_tx = stop_tx.clone();
        let path = socket_path(&settings.runtime_dir, "sinkd.sock");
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
    {
        let live = Arc::clone(&live);
        let flag = Arc::clone(&paused);
        tokio::spawn(async move {
            loop {
                if pause_rx.changed().await.is_err() {
                    break;
                }
                let on = *pause_rx.borrow();
                flag.store(on, Ordering::Relaxed);
                live.set_paused(on);
            }
        });
    }
    {
        let live = Arc::clone(&live);
        let session = session.clone();
        let up = sinkd_proto::up_key(&bundle.server_id);
        tokio::spawn(async move {
            let Ok(sub) = session
                .liveliness()
                .declare_subscriber(&up)
                .history(true)
                .await
            else {
                return;
            };
            while let Ok(sample) = sub.recv_async().await {
                live.set_hub(sample.kind() == zenoh::sample::SampleKind::Put);
            }
        });
    }
    let mut rescan = tokio::time::interval(Duration::from_secs(30));
    rescan.tick().await;

    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| format!("sigterm: {e}"))?;
    loop {
        tokio::select! {
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() { break; }
            }
            _ = tokio::signal::ctrl_c() => { let _ = stop_tx.send(true); }
            _ = terminate.recv() => { let _ = stop_tx.send(true); }
            _ = reload_rx.recv() => {
                log::info!("reload is not wired to a new config yet; restart to pick up anchors");
            }
            Some(path) = rx.recv() => {
                if let Some(watch) = watch_for(&watches, &path) {
                    let watch = watch.clone();
                    if ignored_event(&watch, &path) {
                        continue;
                    }
                    // force is false so a pull's own writes, once the manifest matches, do not push again.
                    if let Err(e) = sync_anchor(&session, &rpc, &settings, &bundle.id, &bundle.secret, &watch, false, &applying, &live, &paused).await {
                        live.fail(&key_of(&watch), &e);
                        log::warn!("{}: {e}", watch.path.display());
                    }
                }
            }
            Ok(sample) = subscriber.recv_async() => {
                let event: HeadEvent = match decode(&sample.payload().to_bytes()) {
                    Ok(event) => event,
                    Err(e) => {
                        log::warn!("event: {e}");
                        continue;
                    }
                };
                if event.writer == bundle.id {
                    continue;
                }
                if let Some(watch) = watches.iter().find(|w| {
                    anchor_key(&user_name(), &anchor_id(&w.path.to_string_lossy()), w.share) == event.anchor_key
                }) {
                    let watch = watch.clone();
                    let manifest = sinkd_core::manifest::load(&manifest_path(&settings.state_dir, &key_of(&watch)));
                    let result = if sinkd_core::dirty_with(
                        &watch.path,
                        &manifest,
                        &sinkd_core::Rules::load(&watch.path, &watch.ignore),
                    )
                    .is_empty()
                    {
                        pull(&session, &rpc, &settings, &bundle.id, &bundle.secret, &watch, true, false, &applying, &live, &paused).await
                    } else {
                        sync_anchor(&session, &rpc, &settings, &bundle.id, &bundle.secret, &watch, false, &applying, &live, &paused).await
                    };
                    if let Err(e) = result {
                        live.fail(&key_of(&watch), &e);
                        log::warn!("pull {}: {e}", watch.path.display());
                    }
                }
            }
            _ = rescan.tick() => {
                for watch in &watches.clone() {
                    let manifest = sinkd_core::manifest::load(&manifest_path(&settings.state_dir, &key_of(watch)));
                    let rules = sinkd_core::Rules::load(&watch.path, &watch.ignore);
                    if sinkd_core::dirty_with(&watch.path, &manifest, &rules).is_empty() {
                        continue;
                    }
                    if let Err(e) = sync_anchor(&session, &rpc, &settings, &bundle.id, &bundle.secret, watch, false, &applying, &live, &paused).await {
                        live.fail(&key_of(watch), &e);
                        log::warn!("rescan {}: {e}", watch.path.display());
                    }
                }
            }
        }
    }
    let _ = watches;
    let _ = session.close().await;
    Ok(())
}

fn ignored_event(watch: &Watch, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(&watch.path) else {
        return false;
    };
    let rel = rel.to_string_lossy().replace('\\', "/");
    if rel.is_empty() {
        return false;
    }
    let is_dir = path.is_dir();
    sinkd_core::Rules::load(&watch.path, &watch.ignore).ignored(&rel, is_dir)
}

fn watch_for(watches: &[Watch], path: &Path) -> Option<Watch> {
    watches
        .iter()
        .filter(|watch| path.starts_with(&watch.path))
        .max_by_key(|watch| watch.path.as_os_str().len())
        .cloned()
}

fn key_of(watch: &Watch) -> String {
    anchor_key(
        &user_name(),
        &anchor_id(&watch.path.to_string_lossy()),
        watch.share,
    )
}

async fn sync_anchor(
    session: &zenoh::Session,
    rpc: &str,
    settings: &ClientSettings,
    client_id: &str,
    secret: &[u8; 32],
    watch: &Watch,
    force: bool,
    applying: &AtomicBool,
    live: &Arc<status::Live>,
    paused: &AtomicBool,
) -> Result<(), String> {
    if paused.load(Ordering::Relaxed) {
        return Ok(());
    }
    let key = key_of(watch);
    let manifest_file = manifest_path(&settings.state_dir, &key);
    let rules = sinkd_core::Rules::load(&watch.path, &watch.ignore);
    let was_dirty = !sinkd_core::dirty_with(
        &watch.path,
        &sinkd_core::manifest::load(&manifest_file),
        &rules,
    )
    .is_empty();
    if read_basis(&settings.state_dir, &key).is_none() {
        pull(
            session, rpc, settings, client_id, secret, watch, false, true, applying, live, paused,
        )
        .await?;
    }
    let still_dirty = !sinkd_core::dirty_with(
        &watch.path,
        &sinkd_core::manifest::load(&manifest_file),
        &rules,
    )
    .is_empty();
    if !force && !was_dirty && !still_dirty {
        return Ok(());
    }
    let basis = read_basis(&settings.state_dir, &key).unwrap_or(0);
    let request = Request {
        version: VERSION,
        client_id: client_id.to_string(),
        secret: *secret,
        body: Body::Push {
            anchor_id: anchor_id(&watch.path.to_string_lossy()),
            path: watch.path.display().to_string(),
            user: user_name(),
            share: watch.share,
            basis,
            ignore: watch.ignore.clone(),
        },
    };
    match rpc_call(session, rpc, &request).await? {
        Reply::Granted {
            data_port,
            token,
            head,
            client_sends,
            delete,
            update_only,
            dir: _,
        } => {
            transfer(
                settings,
                data_port,
                token,
                watch,
                client_sends,
                delete,
                update_only,
                applying,
                live,
            )
            .await?;
            write_basis(&settings.state_dir, &key, head.saturating_add(1))?;
            let scanned = sinkd_core::scan_with(
                &watch.path,
                &sinkd_core::Rules::load(&watch.path, &watch.ignore),
            );
            sinkd_core::manifest::store(&manifest_path(&settings.state_dir, &key), &scanned)?;
            Ok(())
        }
        Reply::Behind { head } => {
            log::info!(
                "{} is behind {head}; keeping local edits aside",
                watch.path.display()
            );
            let manifest = sinkd_core::manifest::load(&manifest_path(&settings.state_dir, &key));
            let dirty = sinkd_core::dirty_with(
                &watch.path,
                &manifest,
                &sinkd_core::Rules::load(&watch.path, &watch.ignore),
            );
            let saved = preserve(
                &watch.path,
                &dirty,
                &hostname(),
                &settings.state_dir.join("conflicts").join(&key),
            )?;
            for path in &saved {
                log::warn!("kept {}", path.display());
            }
            pull(
                session, rpc, settings, client_id, secret, watch, true, false, applying, live,
                paused,
            )
            .await?;
            Ok(())
        }
        Reply::Failed { message } => Err(message),
        Reply::Anchors(_) | Reply::Listing { .. } => Err("unexpected reply on sync".into()),
    }
}

async fn pull(
    session: &zenoh::Session,
    rpc: &str,
    settings: &ClientSettings,
    client_id: &str,
    secret: &[u8; 32],
    watch: &Watch,
    delete: bool,
    update_only: bool,
    applying: &AtomicBool,
    live: &Arc<status::Live>,
    paused: &AtomicBool,
) -> Result<(), String> {
    if paused.load(Ordering::Relaxed) {
        return Ok(());
    }
    let request = Request {
        version: VERSION,
        client_id: client_id.to_string(),
        secret: *secret,
        body: Body::Pull {
            anchor_id: anchor_id(&watch.path.to_string_lossy()),
            path: watch.path.display().to_string(),
            user: user_name(),
            share: watch.share,
            delete,
            update_only,
            ignore: watch.ignore.clone(),
        },
    };
    match rpc_call(session, rpc, &request).await? {
        Reply::Granted {
            data_port,
            token,
            head,
            client_sends,
            delete,
            update_only,
            dir: _,
        } => {
            transfer(
                settings,
                data_port,
                token,
                watch,
                client_sends,
                delete,
                update_only,
                applying,
                live,
            )
            .await?;
            let key = key_of(watch);
            write_basis(&settings.state_dir, &key, head)?;
            let scanned = sinkd_core::scan_with(
                &watch.path,
                &sinkd_core::Rules::load(&watch.path, &watch.ignore),
            );
            sinkd_core::manifest::store(&manifest_path(&settings.state_dir, &key), &scanned)?;
            Ok(())
        }
        Reply::Behind { head } => Err(format!("unexpected behind {head} on pull")),
        Reply::Failed { message } => Err(message),
        Reply::Anchors(_) | Reply::Listing { .. } => Err("unexpected reply on sync".into()),
    }
}

async fn transfer(
    settings: &ClientSettings,
    data_port: u16,
    token: [u8; 16],
    watch: &Watch,
    client_sends: bool,
    delete: bool,
    update_only: bool,
    applying: &AtomicBool,
    live: &Arc<status::Live>,
) -> Result<(), String> {
    let host = settings.server.clone();
    let dir = watch.path.clone();
    let rules = sinkd_core::Rules::load(&watch.path, &watch.ignore);
    let anchor = key_of(watch);
    live.begin(&anchor);
    let progress_live = Arc::clone(live);
    let progress_key = anchor.clone();
    let progress: Box<dyn Fn(u64, u64) + Send + Sync> = Box::new(move |bytes, total| {
        progress_live.progress(&progress_key, bytes, total);
    });
    applying.store(true, Ordering::Relaxed);
    let joined = tokio::task::spawn_blocking(move || {
        let sock =
            std::net::TcpStream::connect((host.as_str(), data_port)).map_err(|e| e.to_string())?;
        let _ = sock.set_nodelay(true);
        let _ = sock.set_read_timeout(Some(Duration::from_secs(120)));
        let _ = sock.set_write_timeout(Some(Duration::from_secs(120)));
        std::io::Write::write_all(&mut &sock, &token).map_err(|e| e.to_string())?;
        let side = if client_sends {
            Side::Send
        } else {
            Side::Receive
        };
        sync_socket(
            &sock,
            side,
            &dir,
            Opts {
                delete,
                update_only,
            },
            rules,
            Some(progress),
        )
        .map(|_| ())
    })
    .await;
    applying.store(false, Ordering::Relaxed);
    let result = joined.map_err(|e| e.to_string()).and_then(|inner| inner);
    match &result {
        Ok(()) => live.finish(&anchor),
        Err(error) => live.fail(&anchor, error),
    }
    result
}

fn prepare(watches: &[Watch], config: &Path) -> Result<Vec<Watch>, String> {
    let mut out = Vec::new();
    for watch in watches {
        std::fs::create_dir_all(&watch.path).map_err(|e| anchor_io_err(&watch.path, e, config))?;
        let path = watch
            .path
            .canonicalize()
            .map_err(|e| anchor_io_err(&watch.path, e, config))?;
        out.push(Watch {
            path,
            share: watch.share,
            ignore: watch.ignore.clone(),
        });
    }
    Ok(out)
}

fn anchor_setup_err(path: &Path, err: impl std::fmt::Display, config: &Path) -> String {
    format!(
        "{}: {err}; is the anchor path right? Check [[anchors]].path in {} (--config)",
        path.display(),
        config.display()
    )
}

fn anchor_io_err(path: &Path, err: std::io::Error, config: &Path) -> String {
    let hint = match err.kind() {
        std::io::ErrorKind::NotFound => "no such path",
        std::io::ErrorKind::PermissionDenied => "permission denied",
        _ => "is the anchor path right?",
    };
    format!(
        "{}: {err}; {hint}. Check [[anchors]].path in {} (--config)",
        path.display(),
        config.display()
    )
}

async fn rpc_call(session: &zenoh::Session, key: &str, request: &Request) -> Result<Reply, String> {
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

async fn read_frame(sock: &mut TcpStream) -> Result<Vec<u8>, String> {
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

async fn write_frame(sock: &mut TcpStream, bytes: &[u8]) -> Result<(), String> {
    let len = u32::try_from(bytes.len()).map_err(|_| "frame too large".to_string())?;
    sock.write_all(&len.to_be_bytes())
        .await
        .map_err(|e| e.to_string())?;
    sock.write_all(bytes).await.map_err(|e| e.to_string())?;
    Ok(())
}

pub fn stop_running(runtime: &Path) -> Result<(), String> {
    sinkd_core::notify(&socket_path(runtime, "sinkd.sock"), "stop")
}

pub fn reload_running(runtime: &Path) -> Result<(), String> {
    sinkd_core::notify(&socket_path(runtime, "sinkd.sock"), "reload")
}

/// One hub query. No anchor key lists anchors. A key lists that directory (`dir` empty is the root).
///
/// shortcut: fields are split on tabs, so a path or name that contains a tab will not round-trip.
pub async fn list(
    config: Option<&Path>,
    state: &Path,
    server_override: Option<String>,
    anchor_key: Option<String>,
    dir: Option<String>,
) -> Result<String, String> {
    if anchor_key.is_none() && dir.is_some() {
        return Err("dir requires an anchor key".into());
    }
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
    let request = Request {
        version: VERSION,
        client_id: bundle.id,
        secret: bundle.secret,
        body: match &anchor_key {
            None => Body::Anchors,
            Some(key) => Body::List {
                anchor_key: key.clone(),
                dir: dir.unwrap_or_default(),
            },
        },
    };
    let reply = rpc_call(&session, &rpc_key(&bundle.server_id), &request).await?;
    let _ = session.close().await;
    match (anchor_key.is_some(), reply) {
        (false, Reply::Anchors(anchors)) => Ok(format_anchors(&anchors)),
        (true, Reply::Listing { head, entries }) => Ok(format_listing(head, &entries)),
        (_, Reply::Failed { message }) => Err(message),
        _ => Err("unexpected reply".into()),
    }
}

/// Copy one file or directory from an anchor into `out`. A directory's contents become `out`.
///
/// `progress` may run on a libreflect thread. It is given bytes transferred and the total.
pub async fn get(
    config: Option<&Path>,
    state: &Path,
    server_override: Option<String>,
    anchor_key: String,
    path: String,
    out: &Path,
    progress: impl Fn(u64, u64) + Send + Sync + 'static,
) -> Result<sinkd_reflect::Stats, String> {
    if out.exists() {
        return Err(format!("{} already exists", out.display()));
    }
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
    let request = Request {
        version: VERSION,
        client_id: bundle.id,
        secret: bundle.secret,
        body: Body::Get { anchor_key, path },
    };
    let reply = rpc_call(&session, &rpc_key(&bundle.server_id), &request).await?;
    let _ = session.close().await;
    let (data_port, token, dir) = match reply {
        Reply::Granted {
            data_port,
            token,
            dir,
            client_sends,
            ..
        } => {
            if client_sends {
                return Err("hub asked the client to send".into());
            }
            (data_port, token, dir)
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
    let host = server;
    let result = tokio::task::spawn_blocking(move || {
        let copied = (|| {
            let sock = std::net::TcpStream::connect((host.as_str(), data_port))
                .map_err(|e| e.to_string())?;
            let _ = sock.set_nodelay(true);
            let _ = sock.set_read_timeout(Some(Duration::from_secs(120)));
            let _ = sock.set_write_timeout(Some(Duration::from_secs(120)));
            std::io::Write::write_all(&mut &sock, &token).map_err(|e| e.to_string())?;
            let stats = sync_socket(
                &sock,
                Side::Receive,
                &staging,
                Opts::default(),
                sinkd_core::Rules::default(),
                Some(Box::new(progress)),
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

fn staging_for(out: &Path) -> Result<PathBuf, String> {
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

fn list_endpoint(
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

fn format_anchors(anchors: &[AnchorInfo]) -> String {
    let mut out = String::new();
    for anchor in anchors {
        let share = u8::from(anchor.share);
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{share}\t{}",
            anchor.key, anchor.path, anchor.user, anchor.head
        );
    }
    out
}

fn format_listing(head: u64, entries: &[EntryInfo]) -> String {
    let mut out = format!("head\t{head}\n");
    for entry in entries {
        let kind = if entry.dir { "dir" } else { "file" };
        let _ = writeln!(
            out,
            "{kind}\t{}\t{}\t{}",
            entry.name, entry.size, entry.mtime
        );
    }
    out
}

#[cfg(test)]
mod list_format {
    use sinkd_proto::{AnchorInfo, EntryInfo};

    use super::{format_anchors, format_listing};

    #[test]
    fn anchors_and_a_directory_are_tab_lines() {
        let anchors = format_anchors(&[AnchorInfo {
            key: "tony/abc".into(),
            path: "/data/notes".into(),
            user: "tony".into(),
            share: false,
            head: 3,
        }]);
        assert_eq!(anchors, "tony/abc\t/data/notes\ttony\t0\t3\n");
        let listing = format_listing(
            9,
            &[
                EntryInfo {
                    name: "photos".into(),
                    dir: true,
                    size: 0,
                    mtime: 10,
                },
                EntryInfo {
                    name: "a.txt".into(),
                    dir: false,
                    size: 4,
                    mtime: 11,
                },
            ],
        );
        assert_eq!(listing, "head\t9\ndir\tphotos\t0\t10\nfile\ta.txt\t4\t11\n");
    }
}

#[cfg(test)]
mod pair_target {
    use super::parse_pair_target;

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
