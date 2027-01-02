//! A conflict the local side wins.

mod world;

use std::fs;
use std::time::SystemTime;

use world::{read, write, World};

#[test]
fn a_won_conflict_leaves_nothing_in_staging() {
    let mut world = World::new();
    write(world.here("a"), "one");
    world.pass().unwrap();
    write(world.hub("a"), "theirs");
    // The hub's edit is the older one.
    fs::File::options()
        .write(true)
        .open(world.hub("a"))
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    write(world.here("a"), "mine");
    world.pass().unwrap();
    assert_eq!(read(world.hub("a")), "mine");
    assert!(!world.here(".sinkd").exists());
}
