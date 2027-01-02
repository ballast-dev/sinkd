//! Edits are not lost, cut off, half listed, or held up. These run against real processes.

use std::fs::{self, File};
use std::thread;
use std::time::{Duration, Instant};

use sinkd_client::HubClient;

use crate::harness::{files, Hub, Options};

fn bodies(root: &std::path::Path) -> String {
    live_bodies(root)
}

/// Staging under `.sinkd/` is not a surviving live copy.
fn live_bodies(root: &std::path::Path) -> String {
    files(root)
        .into_iter()
        .filter(|(path, _)| !path.split('/').any(|part| part == ".sinkd"))
        .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A failed pull must not drop a local edit that was moved aside.
#[test]
fn failed_pull_keeps_local_edit() {
    let mut hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("note.txt", "base\n");
    hub.wait("alice push", &[&alice], || hub.has("note.txt"));
    hub.settle(&[&alice]);
    alice.stop();
    alice.write("note.txt", "local-edit\n");
    hub.stop();
    alice.spawn_only();
    thread::sleep(Duration::from_secs(2));
    alice.stop();
    hub.restart();
    hub.start_clients(&mut [&mut alice]);
    hub.settle(&[&alice]);
    let seen = format!(
        "{}\n{}\n{}",
        live_bodies(&alice.dir),
        live_bodies(&hub.sync),
        live_bodies(&alice.home.join("sinkd/_conflicts_"))
    );
    assert!(
        seen.contains("local-edit"),
        "local edit disappeared after a failed pull\n{seen}\n{}",
        hub.report(&[&alice])
    );
}

/// A later push must not delete a file another device just added.
#[test]
fn later_push_keeps_the_other_devices_file() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice, &mut bob]);
    alice.write("shared.txt", "shared\n");
    hub.wait("shared file", &[&alice, &bob], || {
        bob.read("shared.txt").as_deref() == Some("shared\n")
    });
    hub.settle(&[&alice, &bob]);
    bob.pause();
    alice.write("alice-new.txt", "from-alice\n");
    hub.wait("alice new file", &[&alice], || hub.has("alice-new.txt"));
    bob.write("bob-new.txt", "from-bob\n");
    bob.resume();
    hub.wait("both new files survive", &[&alice, &bob], || {
        hub.has("alice-new.txt") && hub.has("bob-new.txt")
    });
    hub.settle(&[&alice, &bob]);
    assert!(
        hub.has("alice-new.txt"),
        "alice file was deleted\n{}",
        hub.report(&[&alice, &bob])
    );
    assert!(
        alice.read("alice-new.txt").is_some() || bob.read("alice-new.txt").is_some(),
        "alice file vanished from both clients\n{}",
        hub.report(&[&alice, &bob])
    );
}

/// A save after the scan and before the pull must survive.
#[test]
fn edit_during_pull_is_kept() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    for i in 0..40 {
        alice.write(&format!("bulk/{i}.bin"), &"x".repeat(64 * 1024));
    }
    hub.wait("bulk landed", &[&alice], || hub.has("bulk/0.bin"));
    hub.start_clients(&mut [&mut bob]);
    bob.write("race.txt", "before\n");
    thread::sleep(Duration::from_millis(50));
    bob.write("race.txt", "during-pull\n");
    hub.wait("bob finished", &[&bob], || bob.read("bulk/0.bin").is_some());
    hub.settle(&[&alice, &bob]);
    let seen = format!(
        "{}\n{}\n{}",
        bob.read("race.txt").unwrap_or_default(),
        hub.text("race.txt").unwrap_or_default(),
        bodies(&bob.home.join("sinkd/_conflicts_"))
    );
    assert!(
        seen.contains("during-pull"),
        "edit made during the pull was lost\n{seen}\n{}",
        hub.report(&[&alice, &bob])
    );
}

/// A dropped transfer must not leave a cut-off live file.
#[test]
fn cut_transfer_does_not_clobber_live_file() {
    let mut hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("big.bin", &"a".repeat(64 * 1024 * 1024));
    hub.wait("big file", &[&alice], || hub.has("big.bin"));
    hub.settle(&[&alice]);
    let mut bob = hub.client("bob", "~/sync");
    bob.write("big.bin", &"b".repeat(64 * 1024 * 1024));
    bob.spawn_only();
    let live_path = bob.dir.join("big.bin");
    let full = 64 * 1024 * 1024;
    let started = Instant::now();
    let mut saw_transfer = false;
    while started.elapsed() < Duration::from_secs(15) {
        let live_len = fs::metadata(&live_path).map_or(0, |meta| meta.len());
        let partial = partial_present(&bob.dir);
        if live_len != full as u64 || partial {
            saw_transfer = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    hub.stop();
    thread::sleep(Duration::from_millis(200));
    let live = fs::read(&live_path).unwrap_or_default();
    bob.stop();
    assert!(saw_transfer, "transfer never started\n{}", hub.report(&[&bob]));
    assert!(
        live == b"b".repeat(full) || live == b"a".repeat(full),
        "live file was left truncated ({} bytes)\n{}",
        live.len(),
        hub.report(&[&bob])
    );
}

fn partial_present(root: &std::path::Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".reflect-part") {
                return true;
            }
            if path.starts_with(root.join(".sinkd").join("stage"))
                && entry.metadata().is_ok_and(|meta| meta.len() > 0)
            {
                return true;
            }
        }
    }
    false
}

/// Pause must not skip the pull and still push.
#[test]
fn pause_does_not_push_over_hub() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice, &mut bob]);
    alice.write("p.txt", "one\n");
    hub.wait("seed", &[&alice, &bob], || bob.read("p.txt").as_deref() == Some("one\n"));
    hub.settle(&[&alice, &bob]);
    bob.pause_sync();
    alice.write("p.txt", "from-alice\n");
    hub.wait("alice edit", &[&alice], || hub.text("p.txt").as_deref() == Some("from-alice\n"));
    bob.write("other.txt", "bob-other\n");
    thread::sleep(Duration::from_secs(2));
    assert_eq!(
        hub.text("p.txt").as_deref(),
        Some("from-alice\n"),
        "paused client pushed over the hub copy\n{}",
        hub.report(&[&alice, &bob])
    );
    bob.resume_sync();
    hub.wait("bob caught up", &[&alice, &bob], || {
        bob.read("p.txt").as_deref() == Some("from-alice\n") && hub.has("other.txt")
    });
}

/// A listing taken during a push must not show a half-written folder.
#[test]
fn list_during_push_is_complete() {
    const NEW: usize = 30;
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("keep.txt", "keep\n");
    hub.wait("keep", &[&alice], || hub.has("keep.txt"));
    hub.settle(&[&alice]);
    // A rescan between two writes would send the files in two pushes.
    alice.pause_sync();
    for i in 0..NEW {
        alice.write(&format!("n{i}.bin"), &"z".repeat(128 * 1024));
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client = HubClient::open(Some(&alice.config), &alice.state, Some("127.0.0.1".into()))
            .await
            .unwrap();
        let key = client.anchors().await.unwrap()[0].key.clone();
        // How many of the new files one listing shows.
        let listed = async || {
            let listing = client.list(&key, "").await.unwrap();
            let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
            let new = names.iter().filter(|name| name.starts_with('n')).count();
            assert!(
                names.contains(&"keep.txt") && (new == 0 || new == NEW),
                "hub listed a folder halfway through a push: {names:?}\n{}",
                hub.report(&[&alice])
            );
            new
        };
        assert_eq!(listed().await, 0, "pushed while paused");
        alice.resume_sync();
        let start = Instant::now();
        while listed().await < NEW {
            assert!(
                start.elapsed() < Duration::from_secs(45),
                "the push never showed up\n{}",
                hub.report(&[&alice])
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = client.close().await;
    });
}

/// Same-size edits in the same second must still sync.
#[test]
fn same_size_same_second_edit_syncs() {
    let hub = Hub::start();
    let options = Options {
        rescan: 3600,
        ..Options::default()
    };
    let mut alice = hub.client_with("alice", "~/sync", &options);
    hub.start_clients(&mut [&mut alice]);
    alice.write("same.txt", "aaaa\n");
    hub.wait("first body", &[&alice], || hub.text("same.txt").as_deref() == Some("aaaa\n"));
    let path = alice.dir.join("same.txt");
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "bbbb\n").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    hub.wait("same-size edit", &[&alice], || {
        hub.text("same.txt").as_deref() == Some("bbbb\n")
    });
}

/// A slow scan on one folder must not stall another device.
#[test]
fn scan_does_not_block_other_devices() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/one");
    let mut bob = hub.client("bob", "~/two");
    hub.start_clients(&mut [&mut alice, &mut bob]);
    let state = hub.sync.parent().expect("hub root").join("srv-state");
    fs::write(state.join("scan-hold"), "tony/one 25000\n").unwrap();
    for i in 0..200 {
        alice.write(&format!("f{i}.txt"), "a\n");
    }
    let started = Instant::now();
    bob.write("quick.txt", "bob\n");
    hub.wait("bob push while alice scans", &[&alice, &bob], || hub.has("quick.txt"));
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "bob waited too long while alice scanned\n{}",
        hub.report(&[&alice, &bob])
    );
}

/// A write during a transfer must sync without waiting for the rescan.
#[test]
fn event_during_transfer_is_not_dropped() {
    let hub = Hub::start();
    let options = Options {
        rescan: 3600,
        ..Options::default()
    };
    let mut alice = hub.client_with("alice", "~/sync", &options);
    hub.start_clients(&mut [&mut alice]);
    alice.write("seed.bin", &"s".repeat(1024 * 1024));
    hub.wait("seed", &[&alice], || hub.has("seed.bin"));
    hub.settle(&[&alice]);
    alice.write("during.bin", &"d".repeat(32 * 1024 * 1024));
    let staged = hub.sync.join("tony/sync/.sinkd/stage/during.bin");
    let started = Instant::now();
    while !staged.exists() && started.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        staged.exists(),
        "transfer never reached hub staging\n{}",
        hub.report(&[&alice])
    );
    alice.write("late.txt", "late-event\n");
    hub.wait("late event", &[&alice], || hub.has("late.txt"));
}

/// A first scan longer than one request waits is not shown as a failure.
#[test]
fn a_slow_first_scan_is_waited_out() {
    let hub = Hub::start();
    let hold = hub.dir("srv-state").join("scan-hold");
    fs::write(&hold, "tony/sync 30000\n").unwrap();
    let mut alice = hub.client("alice", "~/sync");
    alice.write("a.txt", "a\n");
    alice.spawn();
    let started = std::time::Instant::now();
    while !hub.has("a.txt") {
        let rows = alice.anchors().unwrap_or_default();
        assert!(
            rows.iter().all(|row| row["error"] != "hub busy"),
            "{}",
            hub.report(&[&alice])
        );
        if started.elapsed() > Duration::from_secs(5) {
            let _ = fs::remove_file(&hold);
        }
        assert!(
            started.elapsed() < Duration::from_secs(90),
            "{}",
            hub.report(&[&alice])
        );
        thread::sleep(Duration::from_millis(200));
    }
}
