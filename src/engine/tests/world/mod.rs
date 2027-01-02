//! One client and one hub store, linked by plain copies.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use sinkd_engine::{
    ClientPass, CommitReply, FrozenClock, HubStore, Kind, Link, PushChange, PushNeed, SilentProbe,
    TreeReply,
};

pub const KEY: &str = "tony/sync";

pub struct World {
    pub tmp: tempfile::TempDir,
    pub store: HubStore,
    pub head: u64,
    pub client: PathBuf,
    pub state: PathBuf,
    /// A path that disappears from the sending side in the next transfers.
    pub vanish: Option<String>,
    pending: Vec<PushChange>,
}

impl World {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let client = tmp.path().join("client");
        fs::create_dir_all(&client).unwrap();
        Self {
            store: HubStore::new(tmp.path().join("hub"), tmp.path().join("hub-state")),
            head: 0,
            state: tmp.path().join("client-state"),
            client,
            vanish: None,
            pending: Vec::new(),
            tmp,
        }
    }

    pub fn pass(&mut self) -> Result<(), String> {
        let clock = FrozenClock {
            boot_id: "b".into(),
            boot_ms: 1_000,
            wall_ms: 10_000,
        };
        let pass = ClientPass {
            root: self.client.clone(),
            state: self.state.clone(),
            anchor_key: KEY.into(),
            name: "sync".into(),
            rules: sinkd_core::Rules::load(&self.client, &[]),
            conflicts: self.state.join("conflicts"),
            host: "test".into(),
            clock: &clock,
            hub_id_path: self.state.join("hub-id"),
        };
        pass.run(self, &mut SilentProbe, 0, &mut Vec::new())
            .map(|_| ())
    }

    pub fn hub(&self, rel: &str) -> PathBuf {
        self.store.folder(KEY).join(rel)
    }

    pub fn here(&self, rel: &str) -> PathBuf {
        self.client.join(rel)
    }
}

impl Link for World {
    fn tree(&mut self, _name: &str, known_head: u64) -> Result<TreeReply, String> {
        let clock = FrozenClock {
            boot_id: "b".into(),
            boot_ms: 1_000,
            wall_ms: 10_000,
        };
        self.store
            .tree(KEY, known_head, self.head, "hub", "hub", &clock)
    }

    fn pull(&mut self, _name: &str, paths: &[String], dest: &Path) -> Result<bool, String> {
        for path in paths {
            let to = dest.join(path);
            fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
            let mut from = self.hub(path);
            if self.vanish.as_ref() == Some(path) {
                // Staging holds the seeded local copy and nothing newer arrives.
                from = self.here(path);
            }
            if let Ok(target) = fs::read_link(&from) {
                std::os::unix::fs::symlink(target, to).map_err(|e| e.to_string())?;
            } else if fs::copy(&from, &to).is_err() {
                // The folder refused the mode; libreflect keeps the file all the same.
                fs::write(to, fs::read(from).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(self.vanish.is_some())
    }

    fn push(
        &mut self,
        _name: &str,
        changes: &[PushChange],
        src: &Path,
    ) -> Result<PushNeed, String> {
        let need = self.store.needed(KEY, changes);
        for change in changes {
            let Some(entry) = &change.new else { continue };
            if self.vanish.as_ref() == Some(&change.path) {
                fs::remove_file(src.join(&change.path)).map_err(|e| e.to_string())?;
                continue;
            }
            if need.contains(&change.path) {
                let bytes =
                    (entry.kind == Kind::File).then(|| fs::read(src.join(&change.path)).unwrap());
                self.store
                    .stage_bytes(KEY, &change.path, entry, bytes.as_deref())?;
            }
        }
        self.pending = changes.to_vec();
        Ok(PushNeed {
            token: [0; 16],
            need,
        })
    }

    fn commit(&mut self, _token: [u8; 16], paths: &[String]) -> Result<CommitReply, String> {
        let mut changes = self.pending.clone();
        changes.retain(|change| paths.contains(&change.path));
        let reply = self.store.commit(KEY, self.head, "client", &changes)?;
        if let CommitReply::Committed { head } = reply {
            self.head = head;
        }
        Ok(reply)
    }
}

pub fn write(path: PathBuf, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// Root reads through any mode, so a test that needs a refusal cannot run as root.
pub fn as_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

pub fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap()
}
