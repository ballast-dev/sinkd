//! A file that disappears while it is being sent is skipped, not deleted.

mod world;

use world::{read, write, World};

#[test]
fn a_push_commits_what_arrived() {
    let mut world = World::new();
    write(world.here("a"), "one");
    write(world.here("b"), "one");
    world.pass().unwrap();
    write(world.here("a"), "two");
    write(world.here("b"), "two");
    world.vanish = Some("a".into());
    world.pass().unwrap();
    assert_eq!(read(world.hub("a")), "one");
    assert_eq!(read(world.hub("b")), "two");
    world.vanish = None;
    world.pass().unwrap();
    assert!(!world.hub("a").exists());
}

#[test]
fn a_pull_applies_what_arrived() {
    let mut world = World::new();
    write(world.here("a"), "one");
    world.pass().unwrap();
    write(world.hub("a"), "newer");
    write(world.hub("b"), "new");
    world.vanish = Some("a".into());
    world.pass().unwrap();
    assert_eq!(read(world.here("a")), "one");
    assert_eq!(read(world.here("b")), "new");
    world.vanish = None;
    world.pass().unwrap();
    assert_eq!(read(world.here("a")), "newer");
    assert_eq!(read(world.hub("a")), "newer");
}
