//! Links inside a synced folder are content. Nothing is read or written through one.

mod world;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use sinkd_engine::{hash_bytes, CommitReply, Entry, PushChange};
use world::{write, World, KEY};

/// A hub folder with a link `door` that leads to `outside`, which holds `victim`.
fn with_door() -> (World, PathBuf) {
    let world = World::new();
    let outside = world.tmp.path().join("outside");
    write(outside.join("victim"), "v");
    fs::create_dir_all(world.store.folder(KEY)).unwrap();
    symlink(&outside, world.hub("door")).unwrap();
    (world, outside)
}

#[test]
fn a_commit_does_not_write_through_a_link() {
    let (world, outside) = with_door();
    let change = PushChange {
        path: "door/new".into(),
        base: None,
        new: Some(Entry::file(hash_bytes(b"n"), 1, false)),
        age_ms: 0,
    };
    let _ = world
        .store
        .stage_bytes(KEY, "door/new", change.new.as_ref().unwrap(), Some(b"n"));
    let reply = world.store.commit(KEY, 0, "c", &[change]);
    assert!(!matches!(reply, Ok(CommitReply::Committed { .. })));
    assert!(!outside.join("new").exists());
}

#[test]
fn a_commit_does_not_delete_through_a_link() {
    let (world, outside) = with_door();
    let change = PushChange {
        path: "door/victim".into(),
        base: Some(hash_bytes(b"v")),
        new: None,
        age_ms: 0,
    };
    let _ = world.store.commit(KEY, 0, "c", &[change]);
    assert!(outside.join("victim").exists());
}

#[test]
fn a_losing_link_is_saved_as_a_link() {
    let mut world = World::new();
    write(world.here("keep"), "k");
    symlink("old-target", world.here("s")).unwrap();
    world.pass().unwrap();
    world.pass().unwrap();
    fs::remove_file(world.hub("s")).unwrap();
    write(world.hub("s"), "from the hub");
    world.head += 1;
    fs::remove_file(world.here("s")).unwrap();
    symlink("new-target", world.here("s")).unwrap();
    // The hub edit is newer, so the local link loses.
    fs::File::open(world.hub("s"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(20))
        .unwrap();
    world.pass().unwrap();
    let saved = world.state.join("conflicts/client");
    let copy = fs::read_dir(saved).unwrap().next().unwrap().unwrap().path();
    assert_eq!(fs::read_link(copy).unwrap(), PathBuf::from("new-target"));
}

#[test]
fn an_ignore_file_that_is_a_link_is_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path().join("elsewhere"), "a.txt\n");
    fs::create_dir(tmp.path().join("root")).unwrap();
    symlink("../elsewhere", tmp.path().join("root/.gitignore")).unwrap();
    let rules = sinkd_core::Rules::load(&tmp.path().join("root"), &[]);
    assert!(!rules.ignored("a.txt", false));
}
