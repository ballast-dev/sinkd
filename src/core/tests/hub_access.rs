//! Who may talk to the hub, and what a paired device may say there.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sinkd_core::{ensure_server_identity, issue_client, open_session, Role};
use tokio::time::{sleep, timeout};

const RPC: &str = "sinkd/test/rpc";
const HEADS: &str = "sinkd/test/events/head";
const WAIT: Duration = Duration::from_millis(500);

async fn hub(state: &Path) -> (zenoh::Session, u16) {
    let identity = ensure_server_identity(state).unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let role = Role::Server {
        bind: "127.0.0.1",
        port,
    };
    let session = open_session(
        &identity.ca_pem,
        &identity.cert_pem,
        &identity.key_pem,
        role,
    )
    .await
    .unwrap();
    (session, port)
}

fn device_files(state: &Path, dir: &Path) -> [PathBuf; 3] {
    let (ca, cert, key, _) = issue_client(state, "device").unwrap();
    fs::create_dir_all(dir).unwrap();
    let paths = ["ca.pem", "cert.pem", "key.pem"].map(|name| dir.join(name));
    for (path, pem) in paths.iter().zip([ca, cert, key]) {
        fs::write(path, pem).unwrap();
    }
    paths
}

async fn connect(files: &[PathBuf; 3], port: u16) -> Result<zenoh::Session, String> {
    let role = Role::Client {
        host: "127.0.0.1",
        port,
    };
    open_session(&files[0], &files[1], &files[2], role).await
}

/// Whether anything answers `RPC` for this session.
async fn answered(session: &zenoh::Session) -> bool {
    for _ in 0..4 {
        let replies = session.get(RPC).timeout(WAIT).await.unwrap();
        if replies.recv_async().await.is_ok_and(|r| r.result().is_ok()) {
            return true;
        }
        sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn serve(session: &zenoh::Session) {
    let queryable = session.declare_queryable(RPC).await.unwrap();
    tokio::spawn(async move {
        while let Ok(query) = queryable.recv_async().await {
            query.reply(RPC, "ok").await.unwrap();
        }
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn only_certificates_from_the_hub_ca_connect() {
    let tmp = tempfile::tempdir().unwrap();
    let (hub, port) = hub(&tmp.path().join("hub")).await;
    serve(&hub).await;
    ensure_server_identity(&tmp.path().join("other")).unwrap();
    let ours = device_files(&tmp.path().join("hub"), &tmp.path().join("ours"));
    let theirs = device_files(&tmp.path().join("other"), &tmp.path().join("theirs"));

    let paired = connect(&ours, port).await.unwrap();
    assert!(answered(&paired).await);

    // A certificate from another CA, whichever hub CA the client trusts.
    let foreign_cert = [ours[0].clone(), theirs[1].clone(), theirs[2].clone()];
    // A good certificate, but a client that trusts only some other CA.
    let foreign_ca = [theirs[0].clone(), ours[1].clone(), ours[2].clone()];
    for files in [foreign_cert, foreign_ca] {
        if let Ok(session) = connect(&files, port).await {
            assert!(!answered(&session).await);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_cannot_act_as_the_hub() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("hub");
    let (hub, port) = hub(&state).await;
    let rogue = connect(&device_files(&state, &tmp.path().join("rogue")), port)
        .await
        .unwrap();
    let device = connect(&device_files(&state, &tmp.path().join("device")), port)
        .await
        .unwrap();
    let heads = device.declare_subscriber(HEADS).await.unwrap();

    let _queryable = rogue.declare_queryable(RPC).await.unwrap();
    sleep(WAIT).await;
    rogue.put(HEADS, "rogue").await.unwrap();

    assert!(!answered(&device).await, "a device received queries");
    assert!(
        timeout(WAIT, heads.recv_async()).await.is_err(),
        "a device published a head"
    );

    // The same two from the hub do arrive.
    serve(&hub).await;
    sleep(WAIT).await;
    hub.put(HEADS, "hub").await.unwrap();
    assert!(answered(&device).await);
    let sample = timeout(WAIT, heads.recv_async()).await.unwrap().unwrap();
    assert_eq!(sample.payload().to_bytes().as_ref(), b"hub");
}
