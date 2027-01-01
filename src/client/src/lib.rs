//! Watches anchors, asks the server for a token, and runs libreflect on a TCP socket.

mod folders;
pub mod hub;
mod status;

pub use folders::{add_folder, ensure_default_anchor, list_folders, refuse_overlap, remove_folder};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use notify::event::{AccessKind, AccessMode};
use notify::{EventKind, RecursiveMode};
use notify_debouncer_full::new_debouncer;
use sinkd_core::ClientSettings;
use sinkd_core::{
    anchor_key, config_dir, expand, hostname, load_client_bundle, manifest_path, open_session,
    read_basis, remembered_host, save_client_bundle, serve, socket_path, user_name, write_basis,
    Decision, FileMeta, Role, Watch,
};
use sinkd_proto::{
    decode, encode, events_selector, rpc_key, Body, HeadEvent, Reply, Request, TreeFile,
    WatchAnchor, VERSION,
};
use sinkd_reflect::{sync_socket_keyed, Opts, Side};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::timeout;

pub use hub::{HubClient, Listing};
pub use sinkd_core::{load_client, ClientOverrides};
pub use sinkd_proto::{AnchorInfo, EntryInfo};
pub use sinkd_reflect::Cancel;

/// Fingerprint carried by a `sinkd://` link, if the hub put one there.
#[must_use]
pub fn pair_link_fingerprint(input: &str) -> Option<String> {
    let query = input.trim().strip_prefix("sinkd://")?.split_once('?')?.1;
    for part in query.split('&') {
        if let Some(value) = part.strip_prefix("fp=") {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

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

pub struct PairRequest {
    pub code: Option<String>,
    pub user: Option<String>,
    pub password: Option<String>,
    pub fingerprint: Option<String>,
    /// When this login is already paired as someone else, continue without asking.
    pub switch_user: bool,
    /// Read the one-time code from this file instead of the request or the terminal.
    pub code_file: Option<PathBuf>,
    /// Administrator name, when the caller already knows it. Checked before connecting.
    pub reserved: Option<String>,
}

pub async fn pair(state: &Path, host: &str, port: u16, code: Option<String>) -> Result<(), String> {
    pair_with(
        state,
        host,
        port,
        PairRequest {
            code,
            user: None,
            password: None,
            fingerprint: None,
            switch_user: false,
            code_file: None,
            reserved: None,
        },
        None,
    )
    .await
    .map(|_| ())
}

pub async fn pair_with(
    state: &Path,
    host: &str,
    port: u16,
    req: PairRequest,
    config: Option<&Path>,
) -> Result<String, String> {
    let user = req
        .user
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(user_name);
    if let Some(reserved) = req.reserved.as_deref() {
        if user.trim().eq_ignore_ascii_case(reserved.trim()) && !reserved.trim().is_empty() {
            return Err(format!(
                "{} is reserved for the hub. Choose another name.",
                reserved.trim().to_ascii_lowercase()
            ));
        }
    }
    let password = match req
        .password
        .or_else(|| std::env::var("SINKD_PASSWORD").ok())
    {
        Some(password) if !password.is_empty() => password,
        _ if std::io::IsTerminal::is_terminal(&std::io::stdin()) => read_secret("password: ")?,
        _ => return Err("set SINKD_PASSWORD".into()),
    };
    confirm_switch(state, &user, req.switch_user)?;
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("pair {host}:{port}: {e}"))?;
    let mut sock = pair_tls(tcp, req.fingerprint.as_deref()).await?;
    write_frame(&mut sock, user.as_bytes()).await?;
    let ready = read_frame(&mut sock).await?;
    if ready != b"ready" {
        let message = String::from_utf8_lossy(&ready);
        return Err(if message.is_empty() || ready == b"no" {
            "server did not accept a pair".into()
        } else {
            message.into_owned()
        });
    }
    let code = if let Some(path) = req.code_file.as_deref() {
        read_code_file(path)?
    } else if let Some(code) = req.code {
        code
    } else {
        eprint!("code from the server: ");
        read_line()?
    };
    write_frame(&mut sock, code.trim().as_bytes()).await?;
    write_frame(&mut sock, password.as_bytes()).await?;
    let old_id = std::fs::read_to_string(state.join("id")).unwrap_or_default();
    let old_secret = std::fs::read(state.join("secret")).unwrap_or_default();
    write_frame(&mut sock, old_id.trim().as_bytes()).await?;
    write_frame(&mut sock, &old_secret).await?;
    let status = read_frame(&mut sock).await?;
    if status != b"ok" {
        let message = String::from_utf8_lossy(&status);
        return Err(if message.is_empty() || status == b"no" {
            "pair code rejected".into()
        } else {
            message.into_owned()
        });
    }
    let client_id = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let server_id = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let ca = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let cert = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let key = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let secret_bytes = read_frame(&mut sock).await?;
    let secret: [u8; 32] = secret_bytes
        .try_into()
        .map_err(|_| "server secret was not 32 bytes".to_string())?;
    std::fs::create_dir_all(state).map_err(|e| e.to_string())?;
    sinkd_core::atomic_write(
        &state.join("id"),
        format!("{}\n", client_id.trim()).as_bytes(),
    )?;
    sinkd_core::atomic_write(&state.join("user"), format!("{}\n", user.trim()).as_bytes())?;
    save_client_bundle(state, server_id.trim(), host, &ca, &cert, &key, &secret)?;
    ensure_default_anchor(config)?;
    log::info!("paired with {host} ({})", server_id.trim());
    Ok(code)
}

fn read_code_file(path: &Path) -> Result<String, String> {
    for _ in 0..40 {
        if let Ok(text) = std::fs::read_to_string(path) {
            let code: String = text.chars().filter(char::is_ascii_digit).take(6).collect();
            if code.len() == 6 {
                return Ok(code);
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err("hub did not publish a pair code".into())
}

/// Read the hub certificate fingerprint. Does not start a pair or use a code.
pub async fn hub_fingerprint(host: &str, port: u16) -> Result<String, String> {
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("pair {host}:{port}: {e}"))?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(Pin {
            seen: std::sync::Arc::clone(&seen),
        }))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    let name = rustls::pki_types::ServerName::try_from("sinkd-server")
        .map_err(|e| e.to_string())?
        .to_owned();
    let _sock = connector
        .connect(name, tcp)
        .await
        .map_err(|e| format!("pair tls: {e}"))?;
    let got = seen
        .lock()
        .map_err(|_| "fingerprint lock".to_string())?
        .clone();
    if got.is_empty() {
        Err("hub did not send a fingerprint".into())
    } else {
        Ok(got)
    }
}

fn confirm_switch(state: &Path, user: &str, allowed: bool) -> Result<(), String> {
    let Ok(previous) = std::fs::read_to_string(state.join("user")) else {
        return Ok(());
    };
    let previous = previous.trim();
    if previous.is_empty() || previous == user.trim().to_ascii_lowercase() {
        return Ok(());
    }
    if allowed || std::env::var_os("SINKD_PAIR_YES").is_some() {
        return Ok(());
    }
    eprintln!("this login is paired as {previous}; pairing as {user} will sync its folders to that account");
    eprint!("continue? [y/N] ");
    let answer = read_line()?;
    if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
        Ok(())
    } else {
        Err("pair cancelled".into())
    }
}

fn read_line() -> Result<String, String> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim().to_string())
}

fn read_secret(prompt: &str) -> Result<String, String> {
    eprint!("{prompt}");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    let fd = libc::STDIN_FILENO;
    let mut term = unsafe {
        let mut term = std::mem::zeroed::<libc::termios>();
        if libc::tcgetattr(fd, &raw mut term) != 0 {
            return read_line();
        }
        term
    };
    let original = term;
    term.c_lflag &= !libc::ECHO;
    unsafe {
        libc::tcsetattr(fd, libc::TCSANOW, &raw const term);
    }
    let line = read_line();
    unsafe {
        libc::tcsetattr(fd, libc::TCSANOW, &raw const original);
    }
    eprintln!();
    line
}

async fn pair_tls(
    tcp: TcpStream,
    fingerprint: Option<&str>,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(Pin {
            seen: std::sync::Arc::clone(&seen),
        }))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    let name = rustls::pki_types::ServerName::try_from("sinkd-server")
        .map_err(|e| e.to_string())?
        .to_owned();
    let sock = connector
        .connect(name, tcp)
        .await
        .map_err(|e| format!("pair tls: {e}"))?;
    let got = seen
        .lock()
        .map_err(|_| "fingerprint lock".to_string())?
        .clone();
    let want = fingerprint
        .map(|text| {
            text.chars()
                .filter(char::is_ascii_hexdigit)
                .collect::<String>()
        })
        .filter(|text| !text.is_empty());
    if let Some(want) = want {
        if !got.eq_ignore_ascii_case(&want) {
            return Err("hub fingerprint does not match".into());
        }
    } else if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        eprintln!("hub fingerprint {got}");
        eprint!("trust this hub? [y/N] ");
        let answer = read_line()?;
        if !(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes")) {
            return Err("pair cancelled".into());
        }
    } else {
        return Err("pass --fingerprint".into());
    }
    Ok(sock)
}

#[derive(Debug)]
struct Pin {
    seen: std::sync::Arc<std::sync::Mutex<String>>,
}

impl rustls::client::danger::ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let fp = sinkd_core::fingerprint_sha256(end_entity.as_ref());
        if let Ok(mut seen) = self.seen.lock() {
            *seen = fp;
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub async fn run(settings: ClientSettings) -> Result<(), String> {
    let bundle = load_client_bundle(&settings.state_dir)?;
    set_paired_user(&settings.state_dir);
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
                // inotify reports our own scans as opens; syncing on those never ends.
                if matches!(event.event.kind, EventKind::Access(kind) if kind != AccessKind::Close(AccessMode::Write))
                {
                    continue;
                }
                for path in event.event.paths {
                    let _ = tx.send(path);
                }
            }
        },
    )
    .map_err(|e| e.to_string())?;

    let mut watches = prepare(&settings.watches, &settings.config_file)?;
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
    let rescan_secs = std::env::var("SINKD_RESCAN_SECS")
        .ok()
        .and_then(|text| text.parse().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(30);
    let mut rescan = tokio::time::interval(Duration::from_secs(rescan_secs));
    rescan.tick().await;

    // The first call right after connecting can find no route to the hub yet,
    // so an unreported list is sent again on each rescan.
    let mut reported = report_watch(&session, &rpc, &bundle.id, &bundle.secret, &watches)
        .await
        .map_err(|e| log::warn!("watch list: {e}"))
        .is_ok();

    // Watch events and the 30s rescan miss a clean folder the hub has never
    // seen, including one whose local basis is left over from an older hub.
    for watch in &watches {
        if let Err(e) = sync_anchor(
            &session,
            &rpc,
            &settings,
            &bundle.id,
            &bundle.secret,
            watch,
            true,
            &applying,
            &live,
            &paused,
        )
        .await
        {
            log::warn!("{}: {e}", watch.path.display());
        }
    }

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
                match load_client(Some(&settings.config_file), ClientOverrides {
                    server: Some(settings.server.clone()),
                    state_dir: Some(settings.state_dir.clone()),
                    runtime_dir: Some(settings.runtime_dir.clone()),
                    zenoh_port: Some(settings.zenoh_port),
                    pair_port: Some(settings.pair_port),
                    ..ClientOverrides::default()
                })
                .and_then(|next| prepare(&next.watches, &next.config_file))
                {
                    Ok(next) => {
                        for watch in &next {
                            if !watches.iter().any(|old| old.path == watch.path) {
                                if let Err(e) = debouncer.watch(&watch.path, RecursiveMode::Recursive) {
                                    log::warn!("{}: {e}", watch.path.display());
                                } else {
                                    log::info!("watching {}", watch.path.display());
                                }
                            }
                        }
                        watches = next;
                        live.set_anchors(&watches);
                        reported = report_watch(&session, &rpc, &bundle.id, &bundle.secret, &watches)
                            .await
                            .map_err(|e| log::warn!("watch list: {e}"))
                            .is_ok();
                        for watch in &watches {
                            if let Err(e) = sync_anchor(&session, &rpc, &settings, &bundle.id, &bundle.secret, watch, true, &applying, &live, &paused).await {
                                log::warn!("{}: {e}", watch.path.display());
                            }
                        }
                    }
                    Err(e) => log::warn!("reload: {e}"),
                }
            }
            Some(path) = rx.recv() => {
                if let Some(watch) = watch_for(&watches, &path) {
                    let watch = watch.clone();
                    if ignored_event(&watch, &path) {
                        continue;
                    }
                    // force is false so a pull's own writes, once the manifest matches, do not push again.
                    if let Err(e) = sync_anchor(&session, &rpc, &settings, &bundle.id, &bundle.secret, &watch, false, &applying, &live, &paused).await {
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
                    anchor_key(&paired_user(), &w.typed) == event.anchor_key
                }) {
                    let watch = watch.clone();
                    let result = sync_anchor(
                        &session,
                        &rpc,
                        &settings,
                        &bundle.id,
                        &bundle.secret,
                        &watch,
                        true,
                        &applying,
                        &live,
                        &paused,
                    )
                    .await;
                    if let Err(e) = result {
                        log::warn!("pull {}: {e}", watch.path.display());
                    }
                }
            }
            _ = rescan.tick() => {
                if !reported {
                    reported = report_watch(&session, &rpc, &bundle.id, &bundle.secret, &watches)
                        .await
                        .map_err(|e| log::warn!("watch list: {e}"))
                        .is_ok();
                }
                for watch in &watches.clone() {
                    if let Err(e) = sync_anchor(&session, &rpc, &settings, &bundle.id, &bundle.secret, watch, false, &applying, &live, &paused).await {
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

fn set_paired_user(state: &Path) {
    let user = std::fs::read_to_string(state.join("user"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(user_name);
    let _ = PAIRED_USER.set(user);
}

fn paired_user() -> String {
    PAIRED_USER.get().cloned().unwrap_or_else(user_name)
}

static PAIRED_USER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn key_of(watch: &Watch) -> String {
    anchor_key(&paired_user(), &watch.typed)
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
    let result = merge_anchor(
        session, rpc, settings, client_id, secret, watch, force, applying, live, paused,
    )
    .await;
    live.passed(&key, result.as_ref().err().map(String::as_str));
    result
}

async fn merge_anchor(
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
    let key = key_of(watch);
    let manifest_file = manifest_path(&settings.state_dir, &key);
    for _ in 0..5 {
        live.stage(&key, "tree");
        let (head, hub_id, hub_files) = fetch_tree(session, rpc, client_id, secret, watch).await?;
        let mut manifest = sinkd_core::manifest::load(&manifest_file);
        if reset_base(&settings.state_dir, &key, &watch.path, &hub_id)? {
            manifest = sinkd_core::manifest::Manifest::default();
        }
        let rules = sinkd_core::Rules::load(&watch.path, &watch.ignore);
        let local = sinkd_core::scan_with(&watch.path, &rules);
        let hub = tree_map(&hub_files);
        if !force
            && local.files == manifest.files
            && hub == manifest.files
            && read_basis(&settings.state_dir, &key) == Some(head)
        {
            return Ok(());
        }
        let plan = plan_merge(&manifest.files, &local.files, &hub);
        let aside = settings.state_dir.join("merge-aside").join(&key);
        let _ = std::fs::remove_dir_all(&aside);
        apply_before_pull(&watch.path, &aside, &plan)?;
        live.stage(&key, "pull");
        pull(
            session, rpc, settings, client_id, secret, watch, true, false, applying, live, paused,
        )
        .await?;
        apply_after_pull(&watch.path, &aside, &plan)?;
        let _ = std::fs::remove_dir_all(&aside);
        let merged = sinkd_core::scan_with(&watch.path, &rules);
        live.stage(&key, "tree");
        let (next_head, next_id, next_hub) =
            fetch_tree(session, rpc, client_id, secret, watch).await?;
        if next_id != hub_id {
            continue;
        }
        let next_map = tree_map(&next_hub);
        if merged.files == next_map {
            write_basis(&settings.state_dir, &key, next_head)?;
        } else {
            live.stage(&key, "push");
            match push_tree(
                session, rpc, settings, client_id, secret, watch, next_head, applying, live,
            )
            .await?
            {
                PushResult::Behind => continue,
                PushResult::Ok { head } => {
                    write_basis(&settings.state_dir, &key, head)?;
                }
            }
        }
        live.stage(&key, "tree");
        let (_, final_id, final_hub) = fetch_tree(session, rpc, client_id, secret, watch).await?;
        if final_id != hub_id {
            continue;
        }
        let synced = agreed(
            &merged.files,
            &sinkd_core::scan_with(&watch.path, &rules).files,
            &tree_map(&final_hub),
        );
        sinkd_core::manifest::store(&manifest_file, &synced)?;
        remember_base(&settings.state_dir, &key, &watch.path, &hub_id)?;
        return Ok(());
    }
    Err("hub kept changing during sync".into())
}

enum PushResult {
    Ok { head: u64 },
    Behind,
}

async fn fetch_tree(
    session: &zenoh::Session,
    rpc: &str,
    client_id: &str,
    secret: &[u8; 32],
    watch: &Watch,
) -> Result<(u64, String, Vec<TreeFile>), String> {
    let request = Request {
        version: VERSION,
        client_id: client_id.to_string(),
        secret: *secret,
        body: Body::Tree {
            name: watch.typed.clone(),
            path: watch.path.display().to_string(),
        },
    };
    match rpc_call(session, rpc, &request).await? {
        Reply::Tree { head, id, files } => Ok((head, id, files)),
        Reply::Failed { message } => Err(message),
        _ => Err("unexpected reply on tree".into()),
    }
}

async fn push_tree(
    session: &zenoh::Session,
    rpc: &str,
    settings: &ClientSettings,
    client_id: &str,
    secret: &[u8; 32],
    watch: &Watch,
    basis: u64,
    applying: &AtomicBool,
    live: &Arc<status::Live>,
) -> Result<PushResult, String> {
    let request = Request {
        version: VERSION,
        client_id: client_id.to_string(),
        secret: *secret,
        body: Body::Push {
            name: watch.typed.clone(),
            path: watch.path.display().to_string(),
            basis,
            ignore: watch.ignore.clone(),
            encryption: settings.encryption,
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
            key,
        } => {
            transfer(
                settings,
                data_port,
                token,
                key,
                watch,
                client_sends,
                delete,
                update_only,
                applying,
                live,
            )
            .await?;
            Ok(PushResult::Ok {
                head: head.saturating_add(1),
            })
        }
        Reply::Behind { .. } => Ok(PushResult::Behind),
        Reply::Failed { message } => Err(message),
        _ => Err("unexpected reply on sync".into()),
    }
}

fn tree_map(files: &[TreeFile]) -> std::collections::BTreeMap<String, FileMeta> {
    files
        .iter()
        .map(|file| {
            (
                file.path.clone(),
                FileMeta {
                    size: file.size,
                    mtime: file.mtime,
                },
            )
        })
        .collect()
}

fn plan_merge(
    base: &std::collections::BTreeMap<String, FileMeta>,
    local: &std::collections::BTreeMap<String, FileMeta>,
    hub: &std::collections::BTreeMap<String, FileMeta>,
) -> Vec<(String, Decision)> {
    let mut paths: Vec<String> = base
        .keys()
        .chain(local.keys())
        .chain(hub.keys())
        .cloned()
        .collect();
    paths.sort();
    paths.dedup();
    let mut plan = Vec::new();
    for path in paths {
        if case_shadow(&path, local) || case_shadow(&path, hub) {
            continue;
        }
        let decision = sinkd_core::decide(
            base.get(&path).copied(),
            local.get(&path).copied(),
            hub.get(&path).copied(),
        );
        if decision != Decision::Keep {
            plan.push((path, decision));
        }
    }
    plan
}

/// A missing name is not a delete when the other spelling is present.
fn case_shadow(path: &str, side: &std::collections::BTreeMap<String, FileMeta>) -> bool {
    if side.contains_key(path) {
        return false;
    }
    let fold = path.to_lowercase();
    side.keys().any(|other| other.to_lowercase() == fold)
}

fn apply_before_pull(root: &Path, aside: &Path, plan: &[(String, Decision)]) -> Result<(), String> {
    for (path, decision) in plan {
        match decision {
            Decision::TakeLocal | Decision::Conflict { keep_local: true } => {
                stash(root, aside, path)?;
            }
            Decision::Conflict { keep_local: false } => {
                save_conflict(root, path)?;
            }
            Decision::TakeHub | Decision::Keep => {}
        }
    }
    Ok(())
}

fn apply_after_pull(root: &Path, aside: &Path, plan: &[(String, Decision)]) -> Result<(), String> {
    for (path, decision) in plan {
        if matches!(decision, Decision::Conflict { keep_local: true })
            && !same_bytes(&root.join(path), &aside.join(path))
        {
            save_conflict(root, path)?;
        }
        if matches!(decision, Decision::Conflict { keep_local: false }) {
            drop_same_conflict(root, path);
        }
        if matches!(
            decision,
            Decision::TakeLocal | Decision::Conflict { keep_local: true }
        ) {
            restore(root, aside, path)?;
        }
    }
    Ok(())
}

fn same_bytes(left: &Path, right: &Path) -> bool {
    match (std::fs::read(left), std::fs::read(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn drop_same_conflict(root: &Path, rel: &str) {
    let live = root.join(rel);
    let Some(saved) = latest_conflict(root, rel) else {
        return;
    };
    if same_bytes(&live, &saved) {
        let _ = std::fs::remove_file(saved);
    }
}

fn latest_conflict(root: &Path, rel: &str) -> Option<PathBuf> {
    let anchor = root.file_name().map_or_else(
        || "anchor".into(),
        |name| name.to_string_lossy().into_owned(),
    );
    let parent = Path::new(rel).parent().unwrap_or(Path::new(""));
    let dir = expand("~/sinkd/_conflicts_").join(anchor).join(parent);
    let prefix = Path::new(rel)
        .file_name()
        .map(|name| format!("{}.sinkd-conflict-", name.to_string_lossy()))?;
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    found.sort();
    found.pop()
}

fn stash(root: &Path, aside: &Path, rel: &str) -> Result<(), String> {
    let src = root.join(rel);
    if !src.exists() {
        return Ok(());
    }
    let dest = aside.join(rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    move_file(&src, &dest)
}

fn restore(root: &Path, aside: &Path, rel: &str) -> Result<(), String> {
    let src = aside.join(rel);
    if !src.exists() {
        let dest = root.join(rel);
        if dest.exists() {
            std::fs::remove_file(&dest).map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let dest = root.join(rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if dest.exists() {
        std::fs::remove_file(&dest).map_err(|e| e.to_string())?;
    }
    move_file(&src, &dest)
}

/// Rename when both paths share a filesystem. Docker volumes often do not.
fn move_file(src: &Path, dest: &Path) -> Result<(), String> {
    if std::fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dest).map_err(|e| e.to_string())?;
    if let Ok(meta) = std::fs::metadata(src) {
        if let Ok(mtime) = meta.modified() {
            let _ = std::fs::File::options()
                .write(true)
                .open(dest)
                .and_then(|file| file.set_modified(mtime));
        }
    }
    std::fs::remove_file(src).map_err(|e| e.to_string())
}

fn save_conflict(root: &Path, rel: &str) -> Result<(), String> {
    let src = root.join(rel);
    if !src.is_file() {
        return Ok(());
    }
    let anchor = root.file_name().map_or_else(
        || "anchor".into(),
        |name| name.to_string_lossy().into_owned(),
    );
    let dest_root = expand("~/sinkd/_conflicts_").join(anchor);
    let name = Path::new(rel)
        .file_name()
        .map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());
    let parent = Path::new(rel).parent().unwrap_or(Path::new(""));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dest = dest_root
        .join(parent)
        .join(sinkd_core::conflict_name(&name, &hostname(), now));
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let _ = std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    }
    std::fs::copy(&src, &dest).map_err(|e| e.to_string())?;
    log::warn!("kept {}", dest.display());
    Ok(())
}

fn reset_base(state: &Path, key: &str, root: &Path, hub_id: &str) -> Result<bool, String> {
    let id_path = state.join("anchor-id").join(key);
    let root_path = state.join("anchor-root").join(key);
    let old_id = std::fs::read_to_string(&id_path).unwrap_or_default();
    let old_root = std::fs::read_to_string(&root_path).unwrap_or_default();
    let now_root = root_stamp(root)?;
    let reset = (!old_id.trim().is_empty() && old_id.trim() != hub_id)
        || (!old_root.trim().is_empty() && old_root.trim() != now_root);
    if reset {
        log::warn!("{} changed identity; merging both copies", root.display());
    }
    Ok(reset)
}

fn remember_base(state: &Path, key: &str, root: &Path, hub_id: &str) -> Result<(), String> {
    sinkd_core::atomic_write(&state.join("anchor-id").join(key), hub_id.as_bytes())?;
    sinkd_core::atomic_write(
        &state.join("anchor-root").join(key),
        root_stamp(root)?.as_bytes(),
    )
}

fn root_stamp(root: &Path) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(root).map_err(|e| format!("{}: {e}", root.display()))?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

/// The base for the next merge: each hub file this side has held, either after
/// the pull or now. A change made in between stays a local change.
fn agreed(
    after_pull: &std::collections::BTreeMap<String, FileMeta>,
    now: &std::collections::BTreeMap<String, FileMeta>,
    hub: &std::collections::BTreeMap<String, FileMeta>,
) -> sinkd_core::Manifest {
    let files = hub
        .iter()
        .filter(|(path, meta)| {
            after_pull.get(*path) == Some(*meta) || now.get(*path) == Some(*meta)
        })
        .map(|(path, meta)| (path.clone(), *meta))
        .collect();
    sinkd_core::Manifest { files }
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
            name: watch.typed.clone(),
            path: watch.path.display().to_string(),
            delete,
            update_only,
            ignore: watch.ignore.clone(),
            encryption: settings.encryption,
        },
    };
    match rpc_call(session, rpc, &request).await? {
        Reply::Granted {
            data_port,
            token,
            head: _,
            client_sends,
            delete,
            update_only,
            dir: _,
            key,
        } => {
            transfer(
                settings,
                data_port,
                token,
                key,
                watch,
                client_sends,
                delete,
                update_only,
                applying,
                live,
            )
            .await?;
            Ok(())
        }
        Reply::Behind { head } => Err(format!("unexpected behind {head} on pull")),
        Reply::Failed { message } => Err(message),
        Reply::Ok | Reply::Anchors(_) | Reply::Listing { .. } | Reply::Tree { .. } => {
            Err("unexpected reply on sync".into())
        }
    }
}

async fn transfer(
    settings: &ClientSettings,
    data_port: u16,
    token: [u8; 16],
    key: Option<[u8; 16]>,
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
        sync_socket_keyed(
            &sock,
            side,
            &dir,
            Opts {
                delete,
                update_only,
            },
            rules,
            Some(progress),
            None,
            key,
            false,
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
            typed: watch.typed.clone(),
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

async fn report_watch(
    session: &zenoh::Session,
    rpc: &str,
    client_id: &str,
    secret: &[u8; 32],
    watches: &[Watch],
) -> Result<(), String> {
    let anchors = watches
        .iter()
        .map(|watch| WatchAnchor {
            name: watch.typed.clone(),
            path: watch.path.display().to_string(),
        })
        .collect();
    let request = Request {
        version: VERSION,
        client_id: client_id.to_string(),
        secret: *secret,
        body: Body::Watch {
            host: hostname(),
            anchors,
        },
    };
    match rpc_call(session, rpc, &request).await? {
        Reply::Ok => Ok(()),
        Reply::Failed { message } => Err(message),
        _ => Err("unexpected reply".into()),
    }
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

pub fn stop_running(runtime: &Path) -> Result<(), String> {
    sinkd_core::notify(&socket_path(runtime, "sinkd.sock"), "stop")
}

pub fn reload_running(runtime: &Path) -> Result<(), String> {
    sinkd_core::notify(&socket_path(runtime, "sinkd.sock"), "reload")
}

pub fn pause_running(runtime: &Path) -> Result<(), String> {
    sinkd_core::notify(&socket_path(runtime, "sinkd.sock"), "pause")
}

pub fn resume_running(runtime: &Path) -> Result<(), String> {
    sinkd_core::notify(&socket_path(runtime, "sinkd.sock"), "resume")
}

pub fn status_running(runtime: &Path) -> Result<String, String> {
    let line = sinkd_core::request(&socket_path(runtime, "sinkd.sock"), "status")?;
    let line = line.trim();
    if line.starts_with('{') {
        Ok(line.to_string())
    } else if line.is_empty() {
        Err("status: empty reply".into())
    } else {
        Err(line.to_string())
    }
}

pub use hub::{anchors, get, list};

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

#[cfg(test)]
mod base {
    use super::{agreed, FileMeta};

    #[test]
    fn a_change_made_during_a_pass_keeps_its_base() {
        let side = |mtime| {
            std::collections::BTreeMap::from([("a".to_string(), FileMeta { size: 1, mtime })])
        };
        let (pulled, edited) = (side(1), side(2));
        // Edited after the pull: the pulled copy is still the base.
        assert_eq!(agreed(&pulled, &edited, &pulled).files, pulled);
        // Pushed during this pass: the current copy is the base.
        assert_eq!(agreed(&pulled, &edited, &edited).files, edited);
        assert!(agreed(&pulled, &pulled, &edited).files.is_empty());
    }
}
