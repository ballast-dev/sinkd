//! Process-level faults the simulator cannot cover: real kills, resume, and bursts.

use std::fs;
use std::io::Read;
use std::thread;
use std::time::Duration;

use crate::harness::{Hub, Options};

fn blob(tag: u8, n: usize) -> String {
    String::from_utf8(vec![tag; n]).unwrap()
}

fn staging_busy(root: &std::path::Path) -> bool {
    root.join(".sinkd").exists()
}

#[test]
fn hard_kill_client_mid_transfer_keeps_live_file() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("keep.txt", "keep\n");
    hub.wait("seed", &[&alice], || hub.has("keep.txt"));
    hub.settle(&[&alice]);
    let body = blob(b'a', 2 * 1024 * 1024);
    alice.write("big.bin", &body);
    hub.wait("transfer started", &[&alice], || {
        staging_busy(&alice.dir) || hub.has("big.bin")
    });
    alice.stop();
    thread::sleep(Duration::from_millis(200));
    hub.start_clients(&mut [&mut alice]);
    hub.wait("file arrived after restart", &[&alice], || {
        hub.text("big.bin").as_deref() == Some(body.as_str())
    });
    assert_eq!(alice.read("keep.txt").as_deref(), Some("keep\n"));
}

#[test]
fn hard_kill_hub_mid_transfer_keeps_live_file() {
    let mut hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice, &mut bob]);
    let first = blob(b'a', 2 * 1024 * 1024);
    alice.write("big.bin", &first);
    hub.wait("alice push", &[&alice, &bob], || {
        bob.read("big.bin").as_deref() == Some(first.as_str())
    });
    hub.settle(&[&alice, &bob]);
    let second = blob(b'b', 2 * 1024 * 1024);
    alice.write("big.bin", &second);
    hub.wait("bob pull started", &[&bob], || staging_busy(&bob.dir));
    hub.stop();
    thread::sleep(Duration::from_millis(200));
    let live = bob.read("big.bin").unwrap_or_default();
    assert!(
        live == first || live == second,
        "live file was truncated: {} bytes",
        live.len()
    );
    hub.restart();
    hub.start_clients(&mut [&mut alice, &mut bob]);
    hub.wait("bob got the new copy", &[&alice, &bob], || {
        bob.read("big.bin").as_deref() == Some(second.as_str())
    });
}

#[test]
fn cut_transfer_resumes_or_restarts_cleanly() {
    let mut hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    let body = blob(b'r', 2 * 1024 * 1024);
    alice.write("resume.bin", &body);
    hub.wait("transfer started", &[&alice], || {
        staging_busy(&alice.dir) || hub.has("resume.bin")
    });
    hub.stop();
    thread::sleep(Duration::from_millis(200));
    hub.restart();
    hub.start_clients(&mut [&mut alice]);
    hub.wait("resume finished", &[&alice], || {
        hub.text("resume.bin").as_deref() == Some(body.as_str())
    });
}

#[test]
fn client_started_before_hub_still_syncs() {
    let mut hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.stop();
    alice.write("early.txt", "before-hub\n");
    alice.spawn_only();
    thread::sleep(Duration::from_secs(1));
    hub.restart();
    hub.wait("early file arrived", &[&alice], || hub.has("early.txt"));
    assert_eq!(hub.text("early.txt").as_deref(), Some("before-hub\n"));
}

#[test]
fn frozen_hub_does_not_lose_the_edit() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    let body = blob(b'f', 1024 * 1024);
    alice.write("frozen.bin", &body);
    hub.wait("transfer started", &[&alice], || {
        staging_busy(&alice.dir) || hub.has("frozen.bin")
    });
    hub.freeze();
    thread::sleep(Duration::from_secs(2));
    hub.thaw();
    hub.wait("frozen hub finished", &[&alice], || {
        hub.text("frozen.bin").as_deref() == Some(body.as_str())
    });
}

#[test]
fn thousand_file_burst_lands() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    for i in 0..1000 {
        alice.write(&format!("burst/{i}.txt"), &format!("{i}\n"));
    }
    hub.wait("burst arrived", &[&alice], || {
        (0..1000).all(|i| hub.has(&format!("burst/{i}.txt")))
    });
}

#[test]
fn delete_on_events_alone() {
    let hub = Hub::start();
    let options = Options {
        rescan: 3600,
        ..Options::default()
    };
    let mut alice = hub.client_with("alice", "~/sync", &options);
    let mut bob = hub.client_with("bob", "~/sync", &options);
    hub.start_clients(&mut [&mut alice, &mut bob]);
    alice.write("gone.txt", "bye\n");
    hub.wait("seed", &[&alice, &bob], || bob.read("gone.txt").is_some());
    hub.settle(&[&alice, &bob]);
    alice.remove("gone.txt");
    hub.wait("delete reached bob", &[&alice, &bob], || {
        bob.read("gone.txt").is_none() && !hub.has("gone.txt")
    });
}

#[test]
fn rename_on_events_alone() {
    let hub = Hub::start();
    let options = Options {
        rescan: 3600,
        ..Options::default()
    };
    let mut alice = hub.client_with("alice", "~/sync", &options);
    let mut bob = hub.client_with("bob", "~/sync", &options);
    hub.start_clients(&mut [&mut alice, &mut bob]);
    alice.write("old.txt", "moved\n");
    hub.wait("seed", &[&alice, &bob], || bob.read("old.txt").is_some());
    hub.settle(&[&alice, &bob]);
    fs::rename(alice.dir.join("old.txt"), alice.dir.join("new.txt")).unwrap();
    hub.wait("rename reached bob", &[&alice, &bob], || {
        bob.read("new.txt").as_deref() == Some("moved\n") && bob.read("old.txt").is_none()
    });
}

#[test]
fn hub_bounds_data_connections() {
    let hub = Hub::start();
    let _held: Vec<_> = (0..64).map(|_| hub.data_socket()).collect();
    let mut extra = hub.data_socket();
    extra
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let closed = extra.read(&mut [0_u8; 1]);
    assert!(matches!(closed, Ok(0)), "{closed:?}");
}
