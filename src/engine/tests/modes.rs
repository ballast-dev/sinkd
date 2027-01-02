//! A filesystem that refuses `chmod` keeps the file and the agreed exec bit.
//!
//! Needs root and `bindfs`; passes without checking otherwise.

mod world;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use world::{read, write, World, KEY};

/// Every file under `at` looks executable, and `chmod` is refused.
struct FixedModes(PathBuf);

impl FixedModes {
    fn mount(back: &Path, at: PathBuf) -> Option<Self> {
        if unsafe { libc::geteuid() } != 0 {
            return None;
        }
        fs::create_dir_all(back).unwrap();
        fs::create_dir_all(&at).unwrap();
        let mounted = Command::new("bindfs")
            .args(["--chmod-deny", "--perms=a+x"])
            .args([back, &at])
            .status()
            .ok()?
            .success();
        mounted.then_some(Self(at))
    }
}

impl Drop for FixedModes {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(&self.0).status();
    }
}

#[test]
fn a_client_that_cannot_chmod_still_receives() {
    let mut world = World::new();
    let back = world.tmp.path().join("back");
    let Some(_mount) = FixedModes::mount(&back, world.client.clone()) else {
        return;
    };
    write(world.hub("plain"), "one");
    world.head = 1;
    world.pass().unwrap();
    assert_eq!(read(world.here("plain")), "one");
    write(world.here("plain"), "three");
    world.pass().unwrap();
    world.pass().unwrap();
    assert_eq!(read(world.hub("plain")), "three");
    assert!(!world.store.live_map(KEY).unwrap()["plain"].exec);
}
