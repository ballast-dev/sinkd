//! A client only talks to the hub, not to anything else holding a trusted certificate.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sinkd_core::{ensure_server_identity, issue_client, open_session, Role};

const KEY: &str = "sinkd/test/rpc";

fn client_files(hub: &Path, dir: &Path, id: &str) -> (PathBuf, PathBuf, PathBuf) {
    let (ca, cert, key, _) = issue_client(hub, id).unwrap();
    fs::create_dir_all(dir).unwrap();
    let paths = (dir.join("ca.pem"), dir.join("cert.pem"), dir.join("key.pem"));
    fs::write(&paths.0, ca).unwrap();
    fs::write(&paths.1, cert).unwrap();
    fs::write(&paths.2, key).unwrap();
    paths
}

/// Whether a paired client gets an answer from something serving with `cert`.
async fn answered(tmp: &Path, cert: &Path, key: &Path) -> bool {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let hub = open_session(
        &tmp.join("hub/ca.pem"),
        cert,
        key,
        Role::Server {
            bind: "127.0.0.1",
            port,
        },
    )
    .await
    .unwrap();
    let queryable = hub.declare_queryable(KEY).await.unwrap();
    let serve = tokio::spawn(async move {
        while let Ok(query) = queryable.recv_async().await {
            query.reply(KEY, "ok").await.unwrap();
        }
    });
    let (ca, cert, key) = client_files(&tmp.join("hub"), &tmp.join("client"), "client");
    let client = open_session(
        &ca,
        &cert,
        &key,
        Role::Client {
            host: "127.0.0.1",
            port,
        },
    )
    .await
    .unwrap();
    let mut got = false;
    for _ in 0..10 {
        let replies = client
            .get(KEY)
            .timeout(Duration::from_millis(500))
            .await
            .unwrap();
        if replies.recv_async().await.is_ok_and(|r| r.result().is_ok()) {
            got = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    client.close().await.unwrap();
    serve.abort();
    hub.close().await.unwrap();
    got
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hub_is_answered() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = ensure_server_identity(&tmp.path().join("hub")).unwrap();
    assert!(answered(tmp.path(), &hub.cert_pem, &hub.key_pem).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_is_not_taken_for_the_hub() {
    let tmp = tempfile::tempdir().unwrap();
    ensure_server_identity(&tmp.path().join("hub")).unwrap();
    let (_, cert, key) = client_files(&tmp.path().join("hub"), &tmp.path().join("other"), "other");
    assert!(!answered(tmp.path(), &cert, &key).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_from_an_earlier_hub_version_is_renewed() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("hub");
    let first = ensure_server_identity(&state).unwrap();
    // What earlier versions wrote: the right name, but no common name.
    let ca_key = rcgen::KeyPair::from_pem(&fs::read_to_string(state.join("ca.key")).unwrap()).unwrap();
    let ca = rcgen::CertificateParams::from_ca_cert_pem(&fs::read_to_string(&first.ca_pem).unwrap())
        .unwrap()
        .self_signed(&ca_key)
        .unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let old = rcgen::CertificateParams::new(vec!["sinkd-server".to_string()])
        .unwrap()
        .signed_by(&key, &ca, &ca_key)
        .unwrap();
    fs::write(&first.cert_pem, old.pem()).unwrap();
    fs::write(&first.key_pem, key.serialize_pem()).unwrap();

    let renewed = ensure_server_identity(&state).unwrap();
    assert_eq!(renewed.id, first.id);
    assert!(answered(tmp.path(), &renewed.cert_pem, &renewed.key_pem).await);
}
