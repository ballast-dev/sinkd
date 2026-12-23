//! Hub browse and download go through `sinkd_client`. Daemon lifecycle still uses the installed `sinkd` binary and its control socket.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use iced::futures::SinkExt;
use sinkd_client::{parse_pair_target, HubClient};
use sinkd_core::{control_sockets, notify, read_pair_code, state_dir, status_json};

use crate::listing::{HubAnchor, HubDir};
use crate::runtime;

static HUB: Mutex<Option<HubClient>> = Mutex::new(None);

pub fn running() -> bool {
    control_sockets()
        .into_iter()
        .any(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
}

pub fn stop() -> Result<(), String> {
    command("stop")
}

pub fn command(line: &str) -> Result<(), String> {
    for path in control_sockets() {
        if notify(&path, line).is_ok() {
            return Ok(());
        }
    }
    Err(format!("{line}: sinkd is not running"))
}

#[derive(Debug, Clone)]
pub struct Status {
    pub hub: String,
    pub paused: bool,
    pub error: bool,
    pub syncing: bool,
}

/// One JSON line from a current `sinkd`. Older builds answer `unknown` and this returns `None`.
pub fn status() -> Option<Status> {
    let value: serde_json::Value = serde_json::from_str(&status_json()?).ok()?;
    Some(Status {
        hub: value.get("hub")?.as_str()?.to_string(),
        paused: value
            .get("paused")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        error: value
            .get("anchors")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.get("error").is_some_and(|error| !error.is_null()))
            }),
        syncing: value
            .get("transfer")
            .is_some_and(|transfer| !transfer.is_null()),
    })
}

pub fn hub_code() -> Option<String> {
    read_pair_code(&state_dir("sinkd-srv"))
}

pub fn drop_hub() {
    if let Ok(mut slot) = HUB.lock() {
        if let Some(client) = slot.take() {
            runtime::block_on(client.close()).ok();
        }
    }
}

fn with_hub<T>(
    f: impl FnOnce(&HubClient) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, String>> + '_>>,
) -> Result<T, String> {
    runtime::block_on(async {
        let client = {
            let mut slot = HUB.lock().map_err(|_| "hub lock".to_string())?;
            slot.take()
        };
        let client = match client {
            Some(client) => client,
            None => {
                HubClient::open(
                    Some(&sinkd_core::client_config_path()),
                    &state_dir("sinkd"),
                    None,
                )
                .await?
            }
        };
        let result = f(&client).await;
        if result.is_ok() {
            if let Ok(mut slot) = HUB.lock() {
                if slot.is_none() {
                    *slot = Some(client);
                    return result;
                }
            }
        }
        let _ = client.close().await;
        result
    })
}

pub fn anchors() -> Result<Vec<HubAnchor>, String> {
    let rows = with_hub(|hub| Box::pin(hub.anchors()))?;
    Ok(rows.into_iter().map(HubAnchor::from).collect())
}

pub fn list_dir(key: &str, dir: &str) -> Result<HubDir, String> {
    let listing = with_hub(|hub| {
        let key = key.to_string();
        let dir = dir.to_string();
        Box::pin(async move { hub.list(&key, &dir).await })
    })?;
    Ok(HubDir {
        head: listing.head,
        entries: listing.entries.into_iter().map(Into::into).collect(),
    })
}

pub fn start_hub(sync_root: &str) -> Result<(), String> {
    if hub_running() {
        return Ok(());
    }
    let mut cmd = Command::new("sinkd-srv");
    cmd.args(["--sync-root", sync_root])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let log = hub_log();
    let _ = std::fs::create_dir_all(log.parent().unwrap());
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
    {
        cmd.stderr(Stdio::from(file));
    }
    let child = cmd.spawn().map_err(|e| format!("sinkd-srv: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait_with_output();
    });
    std::thread::sleep(Duration::from_secs(2));
    if hub_running() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    Err(text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("sinkd-srv exited at startup")
        .to_string())
}

/// Pair this machine with a hub on localhost. The hub writes the current code to its state dir.
pub fn pair_local() -> Result<(), String> {
    let mut code = None;
    for _ in 0..40 {
        if let Some(found) = hub_code() {
            code = Some(found);
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let code = code.ok_or("hub did not publish a pair code")?;
    pair_host("127.0.0.1", Some(code), None)
}

pub fn pair_host(host: &str, code: Option<String>, pair_port: Option<u16>) -> Result<(), String> {
    let port = pair_port.unwrap_or(7449);
    let (host, port, code) = parse_pair_target(host, port, code)?;
    runtime::block_on(sinkd_client::pair(
        &state_dir("sinkd"),
        &host,
        port,
        code,
    ))?;
    drop_hub();
    Ok(())
}

fn hub_running() -> bool {
    std::net::TcpStream::connect_timeout(
        &"127.0.0.1:7449".parse().unwrap(),
        Duration::from_millis(200),
    )
    .is_ok()
}

fn hub_log() -> PathBuf {
    log_file().with_file_name("sinkd-srv.log")
}

pub fn start() -> Result<(), String> {
    if running() {
        return Ok(());
    }
    let mut cmd = Command::new("sinkd");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let log = log_file();
    let _ = std::fs::create_dir_all(log.parent().unwrap());
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
    {
        cmd.stderr(Stdio::from(file));
    }
    let child = cmd.spawn().map_err(|e| format!("sinkd: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait_with_output();
    });
    std::thread::sleep(Duration::from_secs(3));
    if running() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    Err(text
        .lines()
        .rev()
        .find(|line| line.contains("sinkd:"))
        .unwrap_or("sinkd exited at startup")
        .to_string())
}

fn log_file() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".local/state"))
                .unwrap_or_else(std::env::temp_dir)
        });
    base.join("sinkd-ui").join("sinkd.log")
}

pub fn open_path(path: &str) -> Result<(), String> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(program)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{program}: {e}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GetUpdate {
    Progress { bytes: u64, total: u64 },
    Done { files: u64, bytes: u64 },
}

/// Copy one path and wait until it finishes. Preview uses this; downloads use [`get`].
pub fn get_wait(key: String, path: String, out: std::path::PathBuf) -> Result<(), String> {
    with_hub(|hub| {
        Box::pin(async move { hub.get(key, path, &out, |_, _| {}, None).await.map(|_| ()) })
    })
}

pub fn get(
    key: String,
    path: String,
    out: std::path::PathBuf,
) -> impl iced::futures::Stream<Item = Result<GetUpdate, String>> {
    iced::stream::try_channel(16, async move |mut sender| {
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let progress_tx = tx.clone();
            let result = with_hub(|hub| {
                Box::pin(async move {
                    hub.get(
                        key,
                        path,
                        &out,
                        move |bytes, total| {
                            let _ = progress_tx.send(GetUpdate::Progress { bytes, total });
                        },
                        None,
                    )
                    .await
                })
            });
            match result {
                Ok(stats) => {
                    let _ = tx.send(GetUpdate::Done {
                        files: u64::try_from(stats.files).unwrap_or(0),
                        bytes: u64::try_from(stats.bytes).unwrap_or(0),
                    });
                    Ok(())
                }
                Err(error) => Err(error),
            }
        });
        loop {
            match rx.try_recv() {
                Ok(update) => sender
                    .send(update)
                    .await
                    .map_err(|_| "download closed".to_string())?,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if worker.is_finished() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        match worker.join() {
            Ok(result) => result,
            Err(_) => Err("download stopped".into()),
        }
    })
}

extern "C" {
    fn setsid() -> i32;
}
