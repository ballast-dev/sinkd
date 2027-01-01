//! One JSON line on the control socket, for the tray.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sinkd_core::Watch;
use tokio::sync::watch;

use crate::key_of;

#[derive(Clone, Serialize)]
struct AnchorStatus {
    key: String,
    path: String,
    last_sync: Option<i64>,
    error: Option<String>,
    /// What the current sync pass is waiting on: `tree`, `pull`, or `push`.
    stage: Option<&'static str>,
    /// Completed sync passes, successful or not.
    passes: u64,
}

impl AnchorStatus {
    fn new(watch: &Watch) -> Self {
        Self {
            key: key_of(watch),
            path: watch.path.display().to_string(),
            last_sync: None,
            error: None,
            stage: None,
            passes: 0,
        }
    }
}

#[derive(Clone, Serialize)]
struct TransferStatus {
    anchor: String,
    bytes: u64,
    total: u64,
}

#[derive(Clone, Serialize)]
struct DaemonStatus {
    hub: String,
    paused: bool,
    anchors: Vec<AnchorStatus>,
    transfer: Option<TransferStatus>,
    conflicts: usize,
}

pub struct Live {
    tx: watch::Sender<String>,
    state: Mutex<DaemonStatus>,
}

impl Live {
    pub fn open(watches: &[Watch]) -> (Arc<Self>, watch::Receiver<String>) {
        let state = DaemonStatus {
            hub: "offline".into(),
            paused: false,
            anchors: watches.iter().map(AnchorStatus::new).collect(),
            transfer: None,
            conflicts: count_conflicts(),
        };
        let text = serde_json::to_string(&state).unwrap_or_else(|_| "{}".into());
        let (tx, rx) = watch::channel(text);
        (
            Arc::new(Self {
                tx,
                state: Mutex::new(state),
            }),
            rx,
        )
    }

    fn publish(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.conflicts = count_conflicts();
        if let Ok(text) = serde_json::to_string(&*state) {
            let _ = self.tx.send(text);
        }
    }

    pub fn set_hub(&self, online: bool) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.hub = if online { "online" } else { "offline" }.into();
        drop(state);
        self.publish();
    }

    pub fn set_paused(&self, paused: bool) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.paused = paused;
        drop(state);
        self.publish();
    }

    /// Keeps the history of anchors that stay and adds rows for new ones.
    pub fn set_anchors(&self, watches: &[Watch]) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.anchors = watches
            .iter()
            .map(|watch| {
                let mut row = AnchorStatus::new(watch);
                if let Some(old) = state.anchors.iter().find(|old| old.key == row.key) {
                    row.last_sync = old.last_sync;
                    row.error.clone_from(&old.error);
                    row.passes = old.passes;
                }
                row
            })
            .collect();
        drop(state);
        self.publish();
    }

    pub fn stage(&self, anchor: &str, stage: &'static str) {
        log::debug!("{anchor}: {stage}");
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(row) = state.anchors.iter_mut().find(|row| row.key == anchor) {
            row.stage = Some(stage);
        }
        drop(state);
        self.publish();
    }

    /// One sync pass returned. `error` replaces whatever the row showed before.
    pub fn passed(&self, anchor: &str, error: Option<&str>) {
        log::debug!("{anchor}: pass done");
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(row) = state.anchors.iter_mut().find(|row| row.key == anchor) {
            row.stage = None;
            row.passes += 1;
            row.error = error.map(str::to_string);
        }
        drop(state);
        self.publish();
    }

    pub fn begin(&self, anchor: &str) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.transfer = Some(TransferStatus {
            anchor: anchor.to_string(),
            bytes: 0,
            total: 0,
        });
        drop(state);
        self.publish();
    }

    pub fn progress(&self, anchor: &str, bytes: u64, total: u64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.transfer = Some(TransferStatus {
            anchor: anchor.to_string(),
            bytes,
            total,
        });
        drop(state);
        self.publish();
    }

    pub fn finish(&self, anchor: &str) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(row) = state.anchors.iter_mut().find(|row| row.key == anchor) {
            row.last_sync = Some(unix_now());
            row.error = None;
        }
        state.transfer = None;
        drop(state);
        self.publish();
    }

    pub fn fail(&self, anchor: &str, error: &str) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(row) = state.anchors.iter_mut().find(|row| row.key == anchor) {
            row.error = Some(error.to_string());
        }
        state.transfer = None;
        drop(state);
        self.publish();
    }
}

fn count_conflicts() -> usize {
    let root = sinkd_core::expand("~/sinkd/_conflicts_");
    let mut n = 0;
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                n += 1;
            }
        }
    }
    n
}

fn unix_now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs()),
    )
    .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sinkd_core::Watch;

    use super::*;

    #[test]
    fn the_tray_sees_hub_pause_and_a_transfer() {
        let watch = Watch {
            path: PathBuf::from("/data/notes"),
            typed: "/data/notes".into(),
            ignore: Vec::new(),
        };
        let (live, rx) = Live::open(std::slice::from_ref(&watch));
        let key = key_of(&watch);
        live.set_hub(true);
        live.set_paused(true);
        live.progress(&key, 4, 10);
        let value: serde_json::Value = serde_json::from_str(&rx.borrow()).unwrap();
        assert_eq!(value["hub"], "online");
        assert_eq!(value["paused"], true);
        assert_eq!(value["transfer"]["bytes"], 4);
        live.finish(&key);
        let value: serde_json::Value = serde_json::from_str(&rx.borrow()).unwrap();
        assert!(value["transfer"].is_null());
        assert!(value["anchors"][0]["last_sync"].as_i64().is_some());
        live.fail(&key, "disk full");
        let value: serde_json::Value = serde_json::from_str(&rx.borrow()).unwrap();
        assert_eq!(value["anchors"][0]["error"], "disk full");
    }

    #[test]
    fn a_pass_reports_its_stage_and_count_across_a_reload() {
        let watch = |name: &str| Watch {
            path: PathBuf::from(name),
            typed: name.into(),
            ignore: Vec::new(),
        };
        let (live, rx) = Live::open(&[watch("/data/notes")]);
        let key = key_of(&watch("/data/notes"));
        let anchors = || -> serde_json::Value {
            serde_json::from_str::<serde_json::Value>(&rx.borrow()).unwrap()["anchors"].clone()
        };
        live.stage(&key, "tree");
        assert_eq!(anchors()[0]["stage"], "tree");
        live.passed(&key, Some("offline"));
        assert!(anchors()[0]["stage"].is_null());
        assert_eq!(anchors()[0]["passes"], 1);
        assert_eq!(anchors()[0]["error"], "offline");
        live.set_anchors(&[watch("/data/notes"), watch("/data/more")]);
        live.passed(&key, None);
        assert_eq!(anchors()[0]["passes"], 2);
        assert!(anchors()[0]["error"].is_null());
        assert_eq!(anchors()[1]["passes"], 0);
    }
}
