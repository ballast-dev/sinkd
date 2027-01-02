//! A path that cannot be read or found is kept as it is on both sides.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use sinkd_engine::{
    index_path, ClientPass, CommitJournal, CommitOp, CommitReply, FrozenClock, HubStore, Kind,
    Link, PushChange, PushNeed, SilentProbe, TreeReply,
};

const KEY: &str = "tony/sync";

struct World {
    _tmp: tempfile::TempDir,
    store: HubStore,
    head: u64,
    client: PathBuf,
    state: PathBuf,
    pending: Vec<PushChange>,
}

impl World {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let client = tmp.path().join("client");
        fs::create_dir_all(&client).unwrap();
        Self {
            store: HubStore::new(tmp.path().join("hub"), tmp.path().join("hub-state")),
            head: 0,
            state: tmp.path().join("client-state"),
            client,
            pending: Vec::new(),
            _tmp: tmp,
        }
    }

    fn pass(&mut self) -> Result<(), String> {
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

    fn hub(&self, rel: &str) -> PathBuf {
        self.store.folder(KEY).join(rel)
    }

    fn here(&self, rel: &str) -> PathBuf {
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

    fn pull(&mut self, _name: &str, paths: &[String], dest: &Path) -> Result<(), String> {
        for path in paths {
            let to = dest.join(path);
            fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::copy(self.hub(path), to).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn push(&mut self, _name: &str, changes: &[PushChange], src: &Path) -> Result<PushNeed, String> {
        let need = self.store.needed(KEY, changes);
        for change in changes {
            let Some(entry) = &change.new else { continue };
            if need.contains(&change.path) {
                let bytes = (entry.kind == Kind::File)
                    .then(|| fs::read(src.join(&change.path)).unwrap());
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

    fn commit(&mut self, _token: [u8; 16], _paths: &[String]) -> Result<CommitReply, String> {
        let reply = self.store.commit(KEY, self.head, "client", &self.pending)?;
        if let CommitReply::Committed { head } = reply {
            self.head = head;
        }
        Ok(reply)
    }
}

fn write(path: PathBuf, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap()
}

/// Two files agreed on both sides.
fn synced() -> World {
    let mut world = World::new();
    write(world.here("d/a.txt"), "a");
    write(world.here("b.txt"), "b");
    world.pass().unwrap();
    world.pass().unwrap();
    assert_eq!(read(world.hub("d/a.txt")), "a");
    world
}

#[test]
fn unreadable_folder_is_kept_and_the_rest_syncs() {
    let mut world = synced();
    write(world.here("new.txt"), "new");
    mode(&world.here("d"), 0o000);
    let passed = world.pass();
    mode(&world.here("d"), 0o755);
    passed.unwrap();
    assert_eq!(read(world.hub("d/a.txt")), "a");
    assert_eq!(read(world.hub("new.txt")), "new");
}

#[test]
fn unreadable_file_is_not_replaced() {
    let mut world = synced();
    write(world.hub("b.txt"), "newer on the hub");
    world.head += 1;
    mode(&world.here("b.txt"), 0o000);
    let passed = world.pass();
    mode(&world.here("b.txt"), 0o644);
    passed.unwrap();
    assert_eq!(read(world.here("b.txt")), "b");
    assert_eq!(read(world.hub("b.txt")), "newer on the hub");
}

#[test]
fn unreadable_hub_folder_deletes_nothing_here() {
    let mut world = synced();
    mode(&world.hub("d"), 0o000);
    world.head += 1;
    let _ = world.pass();
    mode(&world.hub("d"), 0o755);
    assert_eq!(read(world.here("d/a.txt")), "a");
}

#[test]
fn new_unreadable_hub_file_fails_the_tree() {
    let mut world = synced();
    write(world.hub("odd.txt"), "x");
    mode(&world.hub("odd.txt"), 0o000);
    world.head += 1;
    let passed = world.pass();
    mode(&world.hub("odd.txt"), 0o644);
    assert!(passed.is_err());
}

#[test]
fn unreadable_ignore_file_freezes_its_folder() {
    let mut world = synced();
    write(world.here("d/.gitignore"), "a.txt\n");
    mode(&world.here("d/.gitignore"), 0o000);
    fs::remove_file(world.here("d/a.txt")).unwrap();
    let passed = world.pass();
    mode(&world.here("d/.gitignore"), 0o644);
    passed.unwrap();
    assert_eq!(read(world.hub("d/a.txt")), "a");
}

#[test]
fn missing_folder_stops_the_pass() {
    let mut world = synced();
    fs::remove_dir_all(&world.client).unwrap();
    assert!(world.pass().is_err());
    assert_eq!(read(world.hub("b.txt")), "b");
    assert!(!world.client.exists());
}

#[test]
fn missing_hub_folder_deletes_nothing_here() {
    let mut world = synced();
    fs::remove_dir_all(world.store.folder(KEY)).unwrap();
    world.head += 1;
    assert!(world.pass().is_err());
    assert_eq!(read(world.here("b.txt")), "b");
}

#[test]
fn unusable_index_fails_the_pass() {
    let mut world = synced();
    let index = index_path(&world.state, KEY);
    fs::write(&index, [0xff; 16]).unwrap();
    assert!(world.pass().is_err());
    mode(&index, 0o000);
    let passed = world.pass();
    mode(&index, 0o644);
    assert!(passed.is_err());
}

#[test]
fn folder_with_an_unnamed_file_is_not_removed() {
    let mut world = synced();
    let odd = world.here("d").join(OsStr::from_bytes(b"odd-\xff"));
    fs::write(&odd, "only copy").unwrap();
    fs::remove_dir_all(world.hub("d")).unwrap();
    world.head += 1;
    world.pass().unwrap();
    world.pass().unwrap();
    assert_eq!(read(odd), "only copy");
}

#[test]
fn link_target_that_is_not_text_is_not_sent() {
    let mut world = synced();
    std::os::unix::fs::symlink(OsStr::from_bytes(b"odd-\xff"), world.here("link")).unwrap();
    world.pass().unwrap();
    assert!(world.hub("link").symlink_metadata().is_err());
    assert!(world.here("link").symlink_metadata().is_ok());
}

fn replay(world: &World, path: &str, delete: bool) -> Result<(), String> {
    let journal = CommitJournal {
        anchor_key: KEY.into(),
        head: 1,
        writer: "c".into(),
        ops: vec![CommitOp {
            path: path.into(),
            staged: None,
            delete,
        }],
    };
    journal
        .store(&world.store.state_dir.join("commit").join(KEY))
        .unwrap();
    world.store.recover(KEY)
}

#[test]
fn commit_reports_what_it_could_not_apply() {
    let world = synced();
    assert!(replay(&world, "never-sent.txt", false).is_err());
    assert!(replay(&world, &"n".repeat(300), true).is_err());
    assert_eq!(read(world.hub("b.txt")), "b");
}

#[test]
fn a_deleted_folder_is_removed_on_the_hub() {
    let mut world = synced();
    fs::remove_dir_all(world.here("d")).unwrap();
    world.pass().unwrap();
    assert!(!world.hub("d").exists());
}
