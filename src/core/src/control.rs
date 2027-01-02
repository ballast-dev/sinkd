use std::path::{Path, PathBuf};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, watch};

pub fn socket_path(runtime: &Path, name: &str) -> PathBuf {
    runtime.join(name)
}

pub async fn serve(
    path: PathBuf,
    stop_tx: watch::Sender<bool>,
    mut stop_rx: watch::Receiver<bool>,
    reload: mpsc::UnboundedSender<()>,
    status: watch::Receiver<String>,
    pause: watch::Sender<bool>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o600);
    if let Err(e) = std::fs::set_permissions(&path, mode) {
        log::warn!("control socket {} is not private: {e}", path.display());
    }
    log::info!("control socket {}", path.display());
    loop {
        tokio::select! {
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(pair) => pair,
                    Err(e) => {
                        log::warn!("control accept: {e}");
                        continue;
                    }
                };
                let stop_tx = stop_tx.clone();
                let reload = reload.clone();
                let status = status.clone();
                let pause = pause.clone();
                tokio::spawn(async move {
                    let mut lines = BufReader::new(stream);
                    let mut line = String::new();
                    if lines.read_line(&mut line).await.is_err() {
                        return;
                    }
                    match line.trim() {
                        "stop" => {
                            let _ = stop_tx.send(true);
                        }
                        "reload" => {
                            let _ = reload.send(());
                        }
                        "status" => {
                            let mut text = status.borrow().clone();
                            if !text.ends_with('\n') {
                                text.push('\n');
                            }
                            if let Err(e) = lines.write_all(text.as_bytes()).await {
                                log::warn!("control status: {e}");
                            }
                        }
                        "pause" => {
                            let _ = pause.send(true);
                        }
                        "resume" => {
                            let _ = pause.send(false);
                        }
                        other => {
                            let _ = lines.write_all(format!("unknown {other}\n").as_bytes()).await;
                        }
                    }
                });
            }
        }
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}

pub fn notify(path: &Path, cmd: &str) -> Result<(), String> {
    use std::io::Write;
    let mut stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|e| format!("{}: {e} (is it running?)", path.display()))?;
    stream
        .write_all(format!("{cmd}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Paths a running client may have bound: user runtime, system unit, then temp.
#[must_use]
pub fn control_sockets() -> Vec<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let user = crate::user_name();
    let system = PathBuf::from(format!("/run/sinkd-{user}/sinkd.sock"));
    let temp = std::env::temp_dir().join("sinkd.sock");
    [
        runtime.map(|dir| dir.join("sinkd.sock")),
        Some(system),
        Some(temp),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub fn request(path: &Path, cmd: &str) -> Result<String, String> {
    use std::io::{BufRead, Write};
    use std::time::Duration;
    let mut stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|e| format!("{}: {e} (is it running?)", path.display()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .map_err(|e| e.to_string())?;
    stream
        .write_all(format!("{cmd}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::BufReader::new(&stream)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line)
}

/// First socket that answers `status` with one JSON line.
#[must_use]
pub fn status_json() -> Option<String> {
    for path in control_sockets() {
        if let Ok(line) = request(&path, "status") {
            let line = line.trim();
            if line.starts_with('{') {
                return Some(line.to_string());
            }
        }
    }
    None
}
