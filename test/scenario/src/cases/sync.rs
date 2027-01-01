use std::fs::{self, File};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::harness::{http, Hub, Options, PASSWORD};

#[test]
fn client_push_lands_on_server() {
    let hub = Hub::start();
    let anchor = hub.dir("anchor");
    let mut cli = hub.client("cli", anchor.to_str().unwrap());
    hub.start_clients(&mut [&mut cli]);
    cli.write("hello.txt", "hello-from-client\n");
    hub.wait("file did not arrive", &[&cli], || hub.has("hello.txt"));
    hub.settle(&[&cli]);
    assert_eq!(
        hub.text("hello.txt").as_deref(),
        Some("hello-from-client\n")
    );
}

/// Every other test would still pass on the periodic scan alone.
#[test]
fn file_events_alone_deliver_a_change() {
    let hub = Hub::start();
    let options = Options {
        rescan: 3600,
        ..Options::default()
    };
    let mut cli = hub.client_with("cli", "~/sync", &options);
    hub.start_clients(&mut [&mut cli]);
    cli.write("event.txt", "seen\n");
    hub.wait("the file event was lost", &[&cli], || hub.has("event.txt"));

    // A scan must not raise events of its own, or the client never idles.
    thread::sleep(Duration::from_secs(2));
    let before = cli.passes();
    thread::sleep(Duration::from_secs(2));
    assert_eq!(cli.passes(), before, "an idle client kept syncing");
}

#[test]
fn encrypted_push_lands_on_server() {
    let hub = Hub::start();
    let options = Options {
        encryption: true,
        ..Options::default()
    };
    let mut cli = hub.client_with("cli", "~/sync", &options);
    hub.start_clients(&mut [&mut cli]);
    cli.write("secret.txt", "sealed-payload\n");
    hub.wait("encrypted file did not arrive", &[&cli], || {
        hub.text("secret.txt").as_deref() == Some("sealed-payload\n")
    });
}

#[test]
fn ignore_skips_push_and_pull() {
    let hub = Hub::start();
    let options = Options {
        ignore: &["skip/", "something/", "!something/thing/"],
        ..Options::default()
    };
    let mut cli = hub.client_with("cli", "~/sync", &options);
    hub.start_clients(&mut [&mut cli]);
    cli.write("skip/secret.txt", "nope\n");
    cli.write("something/other/hidden.txt", "no\n");
    cli.write("something/thing/back.txt", "back\n");
    cli.write("keep/visible.txt", "ok\n");
    hub.wait("sync did not finish", &[&cli], || {
        hub.has("visible.txt") && hub.has("back.txt")
    });
    hub.settle(&[&cli]);
    assert!(!hub.has("secret.txt"), "ignored dir was sent");
    assert!(
        !hub.has("hidden.txt"),
        "ignored sibling of a re-included dir was sent"
    );
}

#[test]
fn pull_delete_keeps_receiver_ignored() {
    let hub = Hub::start();
    let options = Options {
        ignore: &["build/"],
        ..Options::default()
    };
    let mut alice = hub.client_with("alice", "~/sync", &options);
    let mut bob = hub.client_with("bob", "~/sync", &options);
    hub.start_clients(&mut [&mut alice]);
    alice.write("build/local.bin", "alice-only\n");
    alice.write("tracked.txt", "v1\n");
    hub.wait("alice push", &[&alice], || hub.has("tracked.txt"));
    hub.settle(&[&alice]);
    assert!(!hub.has("local.bin"), "ignored build/ was pushed");
    alice.stop();

    // Bob has no basis, so his first sync pulls the hub copy.
    hub.start_clients(&mut [&mut bob]);
    bob.write("bob.txt", "b\n");
    hub.wait("bob first pull", &[&bob], || {
        bob.read("tracked.txt").is_some() && hub.has("bob.txt")
    });
    hub.settle(&[&bob]);
    bob.remove("tracked.txt");
    hub.wait("bob delete did not reach the store", &[&bob], || {
        !hub.has("tracked.txt")
    });
    bob.stop();

    // Alice is behind. The merge takes the hub delete and keeps her ignored file.
    hub.start_clients(&mut [&mut alice]);
    hub.wait("alice did not pull the delete", &[&alice], || {
        alice.read("tracked.txt").is_none()
    });
    assert_eq!(
        alice.read("build/local.bin").as_deref(),
        Some("alice-only\n"),
        "pull with delete removed an ignored local file\n{}",
        hub.report(&[&alice, &bob])
    );
}

/// Bob edits while stopped. Alice then writes a newer version. When Bob comes
/// back, his edit must still be on the hub or saved as a conflict.
#[test]
fn offline_edit_is_not_lost() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("note.txt", "v1\n");
    hub.wait("alice push", &[&alice], || hub.has("note.txt"));
    alice.stop();

    hub.start_clients(&mut [&mut bob]);
    hub.wait("bob did not get v1", &[&bob], || {
        bob.read("note.txt").as_deref() == Some("v1\n")
    });
    bob.stop();
    bob.write("note.txt", "bob-offline\n");

    hub.start_clients(&mut [&mut alice]);
    // Alice's edit must be the newer one, and mtimes compare by the second.
    thread::sleep(Duration::from_millis(1100));
    alice.write("note.txt", "alice-later\n");
    hub.wait("alice edit did not reach the hub", &[&alice], || {
        hub.text("note.txt").as_deref() == Some("alice-later\n")
    });
    alice.stop();

    hub.start_clients(&mut [&mut bob]);
    hub.settle(&[&bob]);
    let offline = Some("bob-offline\n");
    assert!(
        hub.text("note.txt").as_deref() == offline
            || bob.read("note.txt").as_deref() == offline
            || bob.kept_conflict("bob-offline"),
        "bob's offline edit was lost\n{}",
        hub.report(&[&alice, &bob])
    );
}

#[test]
fn two_clients_two_rules() {
    let hub = Hub::start();
    let first = Options {
        ignore: &["a_skip/"],
        ..Options::default()
    };
    let second = Options {
        ignore: &["b_skip/"],
        ..Options::default()
    };
    let mut c1 = hub.client_with("c1", "~/one", &first);
    let mut c2 = hub.client_with("c2", "~/two", &second);
    hub.start_clients(&mut [&mut c1, &mut c2]);
    for i in 0..20 {
        c1.write(&format!("a_skip/one-hidden-{i}.txt"), "x");
        c1.write(&format!("b_skip/one-sent-{i}.txt"), "x");
        c2.write(&format!("b_skip/two-hidden-{i}.txt"), "x");
        c2.write(&format!("a_skip/two-sent-{i}.txt"), "x");
    }
    hub.wait("both pushes", &[&c1, &c2], || {
        (0..20)
            .all(|i| hub.has(&format!("one-sent-{i}.txt")) && hub.has(&format!("two-sent-{i}.txt")))
    });
    hub.settle(&[&c1, &c2]);
    for i in 0..20 {
        assert!(!hub.has(&format!("one-hidden-{i}.txt")), "c1 rules leaked");
        assert!(!hub.has(&format!("two-hidden-{i}.txt")), "c2 rules leaked");
    }
}

#[test]
fn edits_and_deletes_fan_out() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice, &mut bob]);
    alice.write("a.txt", "hello\n");
    hub.wait("bob did not get the file", &[&alice, &bob], || {
        bob.read("a.txt").as_deref() == Some("hello\n")
    });
    bob.write("a.txt", "edited\n");
    hub.wait("the edit did not come back", &[&alice, &bob], || {
        hub.text("a.txt").as_deref() == Some("edited\n")
            && alice.read("a.txt").as_deref() == Some("edited\n")
    });
    bob.remove("a.txt");
    hub.wait("the delete did not fan out", &[&alice, &bob], || {
        !hub.has("a.txt") && alice.read("a.txt").is_none()
    });
}

/// Bob sleeps through Alice's edit and wakes holding a newer one.
#[test]
fn stale_push_is_saved_as_a_conflict() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice, &mut bob]);
    alice.write("c.txt", "base\n");
    hub.wait("bob did not get the file", &[&alice, &bob], || {
        bob.read("c.txt").as_deref() == Some("base\n")
    });
    hub.settle(&[&bob]);
    bob.pause();
    alice.write("c.txt", "alice-wins\n");
    hub.wait("alice edit did not reach the hub", &[&alice], || {
        hub.text("c.txt").as_deref() == Some("alice-wins\n")
    });
    bob.write("c.txt", "bob-local\n");
    File::options()
        .write(true)
        .open(bob.dir.join("c.txt"))
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    bob.resume();
    hub.wait("the newer edit did not win", &[&alice, &bob], || {
        bob.read("c.txt").as_deref() == Some("bob-local\n")
            && hub.text("c.txt").as_deref() == Some("bob-local\n")
            && bob.kept_conflict("alice-wins")
    });
}

#[test]
fn late_joiner_gets_the_hub_copy() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut carol = hub.client("carol", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("from-hub.txt", "from-hub\n");
    hub.wait("alice push", &[&alice], || hub.has("from-hub.txt"));
    hub.start_clients(&mut [&mut carol]);
    carol.write("carol-only.txt", "carol\n");
    hub.wait("carol did not merge", &[&alice, &carol], || {
        carol.read("from-hub.txt").is_some()
            && carol.read("carol-only.txt").is_some()
            && hub.has("carol-only.txt")
    });
}

#[test]
fn hub_restart_keeps_syncing() {
    let mut hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("restart.txt", "after\n");
    hub.wait("alice push", &[&alice], || hub.has("restart.txt"));
    hub.restart();
    let anchors = fs::metadata(hub.sync.join(".sinkd/anchors.toml")).expect("anchors.toml");
    assert!(anchors.len() > 0);
    let login = http(
        hub.web,
        "POST",
        "/api/login",
        None,
        Some(&format!(r#"{{"password":"{PASSWORD}"}}"#)),
    );
    assert_eq!(login.status, 200, "{}", login.text());
    let dash = http(
        hub.web,
        "GET",
        "/api/dashboard",
        Some(&login.cookie()),
        None,
    );
    assert_eq!(dash.status, 200, "{}", dash.text());
    alice.write("restart.txt", "after2\n");
    hub.wait("no push after the restart", &[&alice], || {
        hub.text("restart.txt").as_deref() == Some("after2\n")
    });
}

#[test]
fn gitignore_travels_with_the_folder() {
    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    let mut bob = hub.client("bob", "~/sync");
    hub.start_clients(&mut [&mut alice, &mut bob]);
    let both = |name: &str, needle: &str| {
        hub.text(name).is_some_and(|text| text.contains(needle))
            && bob.read(name).is_some_and(|text| text.contains(needle))
    };

    alice.write(".gitignore", "build/\n!build/keep/\n");
    hub.wait("the ignore file did not arrive", &[&alice, &bob], || {
        both(".gitignore", "build/")
    });
    alice.write("build/x.txt", "x\n");
    alice.write("build/keep/y.txt", "y\n");
    hub.wait(
        "the re-included file did not arrive",
        &[&alice, &bob],
        || hub.has("y.txt") && bob.read("build/keep/y.txt").is_some(),
    );
    hub.settle(&[&alice, &bob]);
    assert!(!hub.has("x.txt"), "ignored file reached the hub");
    assert!(
        bob.read("build/x.txt").is_none(),
        "ignored file reached bob"
    );

    // A pulled delete must leave the receiver's own ignored files.
    bob.write("build/bob.txt", "bob\n");
    alice.write("tracked.txt", "t\n");
    hub.wait("bob did not get the file", &[&alice, &bob], || {
        bob.read("tracked.txt").is_some()
    });
    alice.remove("tracked.txt");
    hub.wait("the delete did not fan out", &[&alice, &bob], || {
        !hub.has("tracked.txt") && bob.read("tracked.txt").is_none()
    });
    hub.settle(&[&alice, &bob]);
    assert_eq!(bob.read("build/bob.txt").as_deref(), Some("bob\n"));
    assert!(!hub.has("bob.txt"), "ignored file reached the hub");

    alice.write(".gitignore", "build/\n!build/keep/\nsync_skip/\n");
    hub.wait("the new rule did not arrive", &[&alice, &bob], || {
        both(".gitignore", "sync_skip/")
    });
    for i in 1..=5 {
        alice.write(&format!("sync_skip/sync-hidden-{i}.txt"), "h\n");
        alice.write(&format!("sync-sent-{i}.txt"), "s\n");
    }
    hub.wait("the burst did not arrive", &[&alice, &bob], || {
        (1..=5).all(|i| hub.has(&format!("sync-sent-{i}.txt")))
    });
    hub.settle(&[&alice]);
    for i in 1..=5 {
        assert!(!hub.has(&format!("sync-hidden-{i}.txt")), "rule leaked");
    }
}

/// A hub that lost its store must not be read as "everything was deleted".
#[test]
fn wiped_hub_does_not_delete_local_files() {
    let mut hub = Hub::start();
    let mut alice = hub.client("alice", "~/sync");
    hub.start_clients(&mut [&mut alice]);
    alice.write("wipe-keep.txt", "keep-me\n");
    hub.wait("alice push", &[&alice], || hub.has("wipe-keep.txt"));
    alice.stop();
    hub.stop();
    fs::remove_dir_all(hub.sync.join("tony")).unwrap();
    fs::remove_dir_all(hub.sync.join(".sinkd")).unwrap();
    hub.restart();
    hub.start_clients(&mut [&mut alice]);
    hub.settle(&[&alice]);
    assert_eq!(alice.read("wipe-keep.txt").as_deref(), Some("keep-me\n"));
}
