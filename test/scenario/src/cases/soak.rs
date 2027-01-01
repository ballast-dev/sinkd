use std::thread;
use std::time::Duration;

use crate::harness::{files, Hub};

/// Random edits on two devices. Every written body must survive, and the folders end identical.
/// Ignored by default. `cargo test -p scenario --test two_node -- --ignored --nocapture`
#[test]
#[ignore = "seeded soak; run with --ignored --nocapture"]
fn soak_keeps_every_edit() {
    let seed = std::env::var("SINKD_SOAK_SEED")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        });
    println!("soak seed {seed}");
    let mut rng = seed | 1;
    let mut next = || {
        rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        rng
    };

    let hub = Hub::start();
    let mut alice = hub.client("alice", "~/notes");
    let mut bob = hub.client("bob", "~/notes");
    hub.start_clients(&mut [&mut alice, &mut bob]);

    let mut written = Vec::new();
    for step in 0..24 {
        let who = if next() % 2 == 0 { &alice } else { &bob };
        let body = format!("seed {seed} step {step} {}\n", next());
        who.write(&format!("f{step}.txt"), &body);
        written.push(body);
        if step % 6 == 5 {
            bob.stop();
            thread::sleep(Duration::from_millis(400));
            hub.start_clients(&mut [&mut bob]);
        }
        thread::sleep(Duration::from_millis(200));
    }

    bob.stop();
    alice.write("same.txt", &format!("alice {seed}\n"));
    bob.write("same.txt", &format!("bob {seed}\n"));
    written.push(format!("alice {seed}\n"));
    written.push(format!("bob {seed}\n"));
    hub.start_clients(&mut [&mut bob]);

    hub.wait("soak settled", &[&alice, &bob], || {
        let left = files(&alice.dir);
        !left.is_empty() && left == files(&bob.dir)
    });

    let mut seen = String::new();
    for root in [
        &alice.dir,
        &bob.dir,
        &alice.home.join("sinkd/_conflicts_"),
        &bob.home.join("sinkd/_conflicts_"),
    ] {
        for bytes in files(root).into_values() {
            seen.push_str(&String::from_utf8_lossy(&bytes));
            seen.push('\n');
        }
    }
    for body in &written {
        assert!(seen.contains(body.trim()), "lost edit {body:?}\n{seen}");
    }
}
