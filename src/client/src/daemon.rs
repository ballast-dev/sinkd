//! Watch daemon: one worker per folder, dirty flags, and retries.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use notify::event::{AccessKind, AccessMode};
use notify::{EventKind, RecursiveMode};
use notify_debouncer_full::new_debouncer;
use sinkd_core::ClientSettings;
use sinkd_core::{
    anchor_key, clean_typed, expand, hostname, load_client_bundle, load_client, open_session, serve, socket_path,
    user_name, ClientOverrides, Role, Watch,
};
use sinkd_engine::{index_path, BootClock, ClientPass, HUB_BUSY};
use sinkd_proto::{decode, events_selector, rpc_key, Body, HeadEvent, Reply, Request, WatchAnchor, VERSION};
use tokio::sync::watch;

use crate::link::{rpc_call, BlockingLink, ZenohLink};
use crate::status;

pub async fn run(settings: ClientSettings) -> Result<(), String> {
    let bundle = load_client_bundle(&settings.state_dir)?;
    set_paired_user(&settings.state_dir);
    let rpc = rpc_key(&bundle.server_id);

    let (stop_tx, mut stop_rx) = watch::channel(false);
    let (reload_tx, mut reload_rx) = tokio::sync::mpsc::unbounded_channel();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
    let mut debouncer = new_debouncer(
        Duration::from_millis(400),
        None,
        move |result: notify_debouncer_full::DebounceEventResult| {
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

    let mut watches = prepare(&settings.watches, &settings.state_dir, &settings.config_file)?;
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

    let (session_tx, session_rx) = watch::channel(None::<zenoh::Session>);
    let dirties = Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
        String,
        watch::Sender<u64>,
    >::new()));
    let watches_lock = Arc::new(std::sync::Mutex::new(watches.clone()));
    spawn_workers(
        &watches,
        &dirties,
        &settings,
        &bundle.id,
        &bundle.secret,
        &rpc,
        session_rx.clone(),
        &live,
        &paused,
        stop_rx.clone(),
    );

    {
        let settings = settings.clone();
        let bundle = bundle.clone();
        let live = Arc::clone(&live);
        let dirties = Arc::clone(&dirties);
        let watches_lock = Arc::clone(&watches_lock);
        let rpc = rpc.clone();
        let session_tx = session_tx.clone();
        let mut stop_rx = stop_rx.clone();
        tokio::spawn(async move {
            loop {
                if *stop_rx.borrow() {
                    break;
                }
                match open_session(
                    &bundle.ca_pem,
                    &bundle.cert_pem,
                    &bundle.key_pem,
                    Role::Client {
                        host: &settings.server,
                        port: settings.zenoh_port,
                    },
                )
                .await
                {
                    Ok(session) => {
                        live.set_hub(true);
                        let _ = session_tx.send(Some(session.clone()));
                        mark_all(&dirties);
                        let watches = watches_lock.lock().map_or_default(|g| g.clone());
                        if let Err(e) =
                            report_watch(&session, &rpc, &bundle.id, &bundle.secret, &watches).await
                        {
                            log::warn!("watch list: {e}");
                        }
                        let up = sinkd_proto::up_key(&bundle.server_id);
                        if let Ok(sub) = session
                            .liveliness()
                            .declare_subscriber(&up)
                            .history(true)
                            .await
                        {
                            let live = Arc::clone(&live);
                            let dirties = Arc::clone(&dirties);
                            tokio::spawn(async move {
                                while let Ok(sample) = sub.recv_async().await {
                                    let online = sample.kind() == zenoh::sample::SampleKind::Put;
                                    live.set_hub(online);
                                    if online {
                                        mark_all(&dirties);
                                    }
                                }
                            });
                        }
                        match session
                            .declare_subscriber(events_selector(&bundle.server_id))
                            .await
                        {
                            Err(e) => log::warn!("event subscribe: {e}"),
                            Ok(subscriber) => {
                            // Catch a head that landed while this device was still pairing.
                            mark_all(&dirties);
                            let dirties = Arc::clone(&dirties);
                            let watches_lock = Arc::clone(&watches_lock);
                            let writer = bundle.id.clone();
                            tokio::spawn(async move {
                                while let Ok(sample) = subscriber.recv_async().await {
                                    let event: HeadEvent = match decode(&sample.payload().to_bytes())
                                    {
                                        Ok(event) => event,
                                        Err(e) => {
                                            log::warn!("event: {e}");
                                            continue;
                                        }
                                    };
                                    if event.writer == writer {
                                        continue;
                                    }
                                    let watches =
                                        watches_lock.lock().map_or_default(|g| g.clone());
                                    if let Some(watch) =
                                        watches.iter().find(|w| key_of(w) == event.anchor_key)
                                    {
                                        log::debug!("event {} head {}", event.anchor_key, event.head);
                                        mark_one(&dirties, &key_of(watch));
                                    }
                                }
                            });
                            }
                        }
                        let _ = stop_rx.changed().await;
                        break;
                    }
                    Err(e) => {
                        log::warn!("hub unreachable: {e}");
                        live.set_hub(false);
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_secs(2)) => {}
                            _ = stop_rx.changed() => break,
                        }
                    }
                }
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
                .and_then(|next| {
                    prepare(&next.watches, &settings.state_dir, &next.config_file)
                })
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
                        if let Ok(mut slot) = watches_lock.lock() {
                            slot.clone_from(&watches);
                        }
                        live.set_anchors(&watches);
                        spawn_workers(
                            &watches,
                            &dirties,
                            &settings,
                            &bundle.id,
                            &bundle.secret,
                            &rpc,
                            session_rx.clone(),
                            &live,
                            &paused,
                            stop_rx.clone(),
                        );
                        if let Some(session) = session_rx.borrow().clone() {
                            let _ = report_watch(&session, &rpc, &bundle.id, &bundle.secret, &watches).await;
                        }
                    }
                    Err(e) => log::warn!("reload: {e}"),
                }
            }
            Some(path) = rx.recv() => {
                if let Some(watch) = watch_for(&watches, &path) {
                    if ignored_event(&watch, &path) {
                        continue;
                    }
                    mark_one(&dirties, &key_of(&watch));
                }
            }
            _ = rescan.tick() => {
                mark_all(&dirties);
            }
        }
    }
    let _ = watches;
    if let Some(session) = session_rx.borrow().clone() {
        let _ = session.close().await;
    }
    Ok(())
}

pub(crate) fn mark_one(
    dirties: &std::sync::Mutex<std::collections::HashMap<String, watch::Sender<u64>>>,
    key: &str,
) {
    if let Ok(map) = dirties.lock() {
        if let Some(tx) = map.get(key) {
            let next = tx.borrow().saturating_add(1);
            let _ = tx.send(next);
        }
    }
}

pub(crate) fn mark_all(dirties: &std::sync::Mutex<std::collections::HashMap<String, watch::Sender<u64>>>) {
    if let Ok(map) = dirties.lock() {
        for tx in map.values() {
            let next = tx.borrow().saturating_add(1);
            let _ = tx.send(next);
        }
    }
}

pub(crate) fn spawn_workers(
    watches: &[Watch],
    dirties: &Arc<std::sync::Mutex<std::collections::HashMap<String, watch::Sender<u64>>>>,
    settings: &ClientSettings,
    client_id: &str,
    secret: &[u8; 32],
    rpc: &str,
    session_rx: watch::Receiver<Option<zenoh::Session>>,
    live: &Arc<status::Live>,
    paused: &Arc<AtomicBool>,
    stop_rx: watch::Receiver<bool>,
) {
    for watch in watches {
        let key = key_of(watch);
        let already = dirties.lock().is_ok_and(|map| map.contains_key(&key));
        if already {
            mark_one(dirties, &key);
            continue;
        }
        let (dirty_tx, dirty_rx) = watch::channel(1_u64);
        if let Ok(mut map) = dirties.lock() {
            map.insert(key, dirty_tx);
        }
        let watch = watch.clone();
        let settings = settings.clone();
        let client_id = client_id.to_string();
        let secret = *secret;
        let rpc = rpc.to_string();
        let session_rx = session_rx.clone();
        let live = Arc::clone(live);
        let paused = Arc::clone(paused);
        let stop_rx = stop_rx.clone();
        tokio::spawn(async move {
            folder_worker(
                watch, settings, client_id, secret, rpc, session_rx, dirty_rx, live, paused, stop_rx,
            )
            .await;
        });
    }
}

pub(crate) async fn folder_worker(
    watch: Watch,
    settings: ClientSettings,
    client_id: String,
    secret: [u8; 32],
    rpc: String,
    mut session_rx: watch::Receiver<Option<zenoh::Session>>,
    mut dirty_rx: watch::Receiver<u64>,
    live: Arc<status::Live>,
    paused: Arc<AtomicBool>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut displaced = Vec::new();
    let mut delay = 1_u64;
    let mut retry = true;
    loop {
        if !retry {
            tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() { break; }
                }
                changed = dirty_rx.changed() => {
                    if changed.is_err() { break; }
                }
                changed = session_rx.changed() => {
                    if changed.is_err() { break; }
                }
            }
        }
        retry = false;
        while paused.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if *stop_rx.borrow() {
                return;
            }
        }
        // A hub event or file change during the pass must start another pass.
        let seen = *dirty_rx.borrow();
        let session = session_rx.borrow().clone();
        let result = if let Some(session) = session {
            sync_anchor(
                &session,
                &rpc,
                &settings,
                &client_id,
                &secret,
                &watch,
                &live,
                &paused,
                &mut displaced,
            )
            .await
        } else {
            note_offline(&settings, &watch)
        };
        match result {
            Ok(()) => {
                delay = 1;
                // A second pass lets settle observe a pass that started after the first.
                let session = session_rx.borrow().clone();
                if let Some(session) = session {
                    let _ = sync_anchor(
                        &session,
                        &rpc,
                        &settings,
                        &client_id,
                        &secret,
                        &watch,
                        &live,
                        &paused,
                        &mut displaced,
                    )
                    .await;
                }
                if *dirty_rx.borrow() != seen {
                    retry = true;
                }
            }
            Err(e) => {
                if e == HUB_BUSY {
                    log::info!("{}: waiting, {e}", watch.path.display());
                } else {
                    log::warn!("{}: {e}", watch.path.display());
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay.saturating_mul(2)).min(30);
                retry = true;
            }
        }
    }
}

pub(crate) fn note_offline(settings: &ClientSettings, watch: &Watch) -> Result<(), String> {
    let pass = ClientPass {
        root: watch.path.clone(),
        state: settings.state_dir.clone(),
        anchor_key: key_of(watch),
        name: clean_typed(&watch.typed),
        rules: sinkd_core::Rules::load(&watch.path, &watch.ignore),
        conflicts: expand("~/sinkd/_conflicts_"),
        host: hostname(),
        clock: &BootClock,
        hub_id_path: settings.state_dir.join("anchor-id").join(key_of(watch)),
    };
    pass.note_local()
}

pub(crate) fn ignored_event(watch: &Watch, path: &Path) -> bool {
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

pub(crate) fn watch_for(watches: &[Watch], path: &Path) -> Option<Watch> {
    watches
        .iter()
        .filter(|watch| path.starts_with(&watch.path))
        .max_by_key(|watch| watch.path.as_os_str().len())
        .cloned()
}

pub(crate) fn set_paired_user(state: &Path) {
    let _ = PAIRED_USER.set(user_of(state));
}

pub(crate) fn user_of(state: &Path) -> String {
    std::fs::read_to_string(state.join("user"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(user_name)
}

pub(crate) fn paired_user() -> String {
    PAIRED_USER.get().cloned().unwrap_or_else(user_name)
}

pub(crate) static PAIRED_USER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// `prepare` refuses a watch whose name has no key, so a running watch always has one.
pub(crate) fn key_of(watch: &Watch) -> String {
    anchor_key(&paired_user(), &clean_typed(&watch.typed)).unwrap_or_default()
}

pub(crate) async fn sync_anchor(
    session: &zenoh::Session,
    rpc: &str,
    settings: &ClientSettings,
    client_id: &str,
    secret: &[u8; 32],
    watch: &Watch,
    live: &Arc<status::Live>,
    paused: &Arc<AtomicBool>,
    displaced: &mut Vec<sinkd_engine::Displaced>,
) -> Result<(), String> {
    if paused.load(Ordering::Relaxed) {
        return Ok(());
    }
    let key = key_of(watch);
    live.stage(&key, "sync");
    let result = run_pass(
        session, rpc, settings, client_id, secret, watch, live, paused, displaced,
    )
    .await;
    match &result {
        // The pass synced the rest, so this is shown without retrying.
        Ok(unreadable) => live.passed(&key, unreadable.as_deref()),
        // Still waiting on the hub, so the row keeps its stage.
        Err(error) if error == HUB_BUSY => {}
        Err(error) => live.passed(&key, Some(error)),
    }
    result.map(drop)
}

pub(crate) async fn run_pass(
    session: &zenoh::Session,
    rpc: &str,
    settings: &ClientSettings,
    client_id: &str,
    secret: &[u8; 32],
    watch: &Watch,
    live: &Arc<status::Live>,
    paused: &Arc<AtomicBool>,
    displaced: &mut Vec<sinkd_engine::Displaced>,
) -> Result<Option<String>, String> {
    let key = key_of(watch);
    let link = ZenohLink {
        session: session.clone(),
        rpc: rpc.to_string(),
        settings: settings.clone(),
        client_id: client_id.to_string(),
        secret: *secret,
        watch: watch.clone(),
        live: Arc::clone(live),
        pending: Vec::new(),
    };
    let pass = ClientPass {
        root: watch.path.clone(),
        state: settings.state_dir.clone(),
        anchor_key: key.clone(),
        name: clean_typed(&watch.typed),
        rules: sinkd_core::Rules::load(&watch.path, &watch.ignore),
        conflicts: expand("~/sinkd/_conflicts_"),
        host: hostname(),
        clock: &BootClock,
        hub_id_path: settings.state_dir.join("anchor-id").join(&key),
    };
    let paused = Arc::clone(paused);
    let mut held = std::mem::take(displaced);
    // ClientPass is sync; drive the async link from a blocking thread via a local runtime handle.
    let handle = tokio::runtime::Handle::current();
    let (result, held) = tokio::task::spawn_blocking(move || {
        let mut bridge = BlockingLink {
            handle,
            inner: link,
        };
        let mut probe = PauseProbe { paused };
        let result = pass
            .run(&mut bridge, &mut probe, 0, &mut held)
            .map(|report| {
                if !report.churn.is_empty() {
                    log::warn!("churning files: {}", report.churn.join(","));
                }
                if let Some(message) = &report.unreadable {
                    log::warn!("{message}");
                }
                report.unreadable
            });
        (result, held)
    })
    .await
    .map_err(|e| e.to_string())?;
    *displaced = held;
    result
}

struct PauseProbe {
    paused: Arc<AtomicBool>,
}

impl sinkd_engine::Probe for PauseProbe {
    fn step(&mut self, _name: &str) {
        while self.paused.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}


/// A folder is created only before its first sync. One that synced and is gone
/// stays gone: an empty stand-in would delete the hub copy.
pub(crate) fn prepare(
    watches: &[Watch],
    state: &Path,
    config: &Path,
) -> Result<Vec<Watch>, String> {
    let mut out = Vec::new();
    for watch in watches {
        let key = anchor_key(&paired_user(), &clean_typed(&watch.typed))
            .map_err(|e| anchor_setup_err(&watch.path, e, config))?;
        if index_path(state, &key).try_exists().unwrap_or(true) {
            if !watch.path.is_dir() {
                return Err(anchor_setup_err(
                    &watch.path,
                    "the folder synced before and is missing now; restore it, or `sinkd rm` and `sinkd add` it",
                    config,
                ));
            }
        } else {
            std::fs::create_dir_all(&watch.path)
                .map_err(|e| anchor_io_err(&watch.path, e, config))?;
        }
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

pub(crate) fn anchor_setup_err(path: &Path, err: impl std::fmt::Display, config: &Path) -> String {
    format!(
        "{}: {err}; is the anchor path right? Check [[anchors]].path in {} (--config)",
        path.display(),
        config.display()
    )
}

pub(crate) fn anchor_io_err(path: &Path, err: std::io::Error, config: &Path) -> String {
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

pub(crate) async fn report_watch(
    session: &zenoh::Session,
    rpc: &str,
    client_id: &str,
    secret: &[u8; 32],
    watches: &[Watch],
) -> Result<(), String> {
    let anchors = watches
        .iter()
        .map(|watch| WatchAnchor {
            name: clean_typed(&watch.typed),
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

#[cfg(test)]
mod hub_name_test {
    use std::path::PathBuf;

    use sinkd_core::Watch;

    use super::{key_of, paired_user};

    #[test]
    fn dot_segments_are_resolved_before_the_hub_sees_them() {
        let key = |typed: &str| {
            key_of(&Watch {
                path: PathBuf::from("/unused"),
                typed: typed.into(),
                ignore: Vec::new(),
            })
        };
        let user = paired_user();
        assert_eq!(key("~/a/../b"), format!("{user}/b"));
        assert_eq!(key("~/./a//b/"), format!("{user}/a/b"));
        assert_eq!(key("/srv/x/../y"), format!("{user}/abs/srv/y"));
        let above = std::path::Path::new(&std::env::var("HOME").unwrap())
            .parent()
            .unwrap()
            .join("other");
        assert_eq!(key("~/../other"), format!("{user}/abs{}", above.display()));
    }
}

#[cfg(test)]
mod prepare_test {
    use super::*;

    #[test]
    fn a_folder_that_synced_before_is_not_recreated() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let watch = Watch {
            path: tmp.path().join("notes"),
            typed: "/notes".into(),
            ignore: Vec::new(),
        };
        let watches = std::slice::from_ref(&watch);
        prepare(watches, &state, Path::new("client.toml")).unwrap();
        assert!(watch.path.is_dir());

        let index = index_path(&state, &key_of(&watch));
        std::fs::create_dir_all(index.parent().unwrap()).unwrap();
        std::fs::write(index, []).unwrap();
        std::fs::remove_dir(&watch.path).unwrap();
        assert!(prepare(watches, &state, Path::new("client.toml")).is_err());
        assert!(!watch.path.exists());
    }
}
