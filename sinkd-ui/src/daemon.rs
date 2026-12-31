//! Daemon lifecycle uses the installed `sinkd` binary and its control socket. Pairing goes through `sinkd_client`.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use sinkd_client::parse_pair_target;
use sinkd_core::{control_sockets, notify, read_pair_code, state_dir, status_json};

use crate::runtime;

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
    pub conflicts: usize,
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
        conflicts: value
            .get("conflicts")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize,
    })
}

pub fn hub_code() -> Option<String> {
    read_pair_code(&state_dir("sinkd-srv"))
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
pub fn pair_local(user: Option<String>, password: Option<String>) -> Result<(), String> {
    let mut code = None;
    for _ in 0..40 {
        if let Some(found) = hub_code() {
            code = Some(found);
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let code = code.ok_or("hub did not publish a pair code")?;
    let _ = code;
    pair_host("127.0.0.1", None, None, user, password, local_fingerprint())
}

pub fn open_hub_page() -> Result<(), String> {
    open_path("https://127.0.0.1:7450")
}

pub fn pair_host(
    host: &str,
    code: Option<String>,
    pair_port: Option<u16>,
    user: Option<String>,
    password: Option<String>,
    fingerprint: Option<String>,
) -> Result<(), String> {
    let port = pair_port.unwrap_or(7449);
    let link_fingerprint = sinkd_client::pair_link_fingerprint(host);
    let (host, port, code) = parse_pair_target(host, port, code)?;
    let local = host == "127.0.0.1" && code.is_none();
    let fingerprint = match fingerprint.filter(|text| !text.trim().is_empty()) {
        Some(fingerprint) => Some(fingerprint),
        None => {
            if let Some(fingerprint) = link_fingerprint {
                Some(fingerprint)
            } else if host == "127.0.0.1" || host == "localhost" {
                match local_fingerprint() {
                    Some(fingerprint) => Some(fingerprint),
                    None => Some(runtime::block_on(sinkd_client::hub_fingerprint(
                        &host, port,
                    ))?),
                }
            } else {
                Some(runtime::block_on(sinkd_client::hub_fingerprint(
                    &host, port,
                ))?)
            }
        }
    };
    runtime::block_on(sinkd_client::pair_with(
        &state_dir("sinkd"),
        &host,
        port,
        sinkd_client::PairRequest {
            code,
            user,
            password,
            fingerprint,
            switch_user: true,
            code_file: local.then(|| state_dir("sinkd-srv").join("pair_code")),
            reserved: None,
        },
    ))?;
    Ok(())
}

fn local_fingerprint() -> Option<String> {
    std::fs::read_to_string(state_dir("sinkd-srv").join("fingerprint"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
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

extern "C" {
    fn setsid() -> i32;
}
