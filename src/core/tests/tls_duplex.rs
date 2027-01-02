//! Traffic in both directions at once must not break the link. Fails with
//! zenoh releases up to 1.10.2, which let reads and writes race.

use std::fs;
use std::net::TcpListener;
use std::time::Duration;

use sinkd_core::{ensure_server_identity, issue_client, open_session, Role};

const KEY: &str = "sinkd/test/duplex";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_query_is_answered_under_two_way_traffic() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("hub");
    let identity = ensure_server_identity(&state).unwrap();
    let (ca, cert, key, _) = issue_client(&state, "client").unwrap();
    let dir = tmp.path().join("client");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("ca.pem"), ca).unwrap();
    fs::write(dir.join("cert.pem"), cert).unwrap();
    fs::write(dir.join("key.pem"), key).unwrap();

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let hub = open_session(
        &state.join("ca.pem"),
        &identity.cert_pem,
        &identity.key_pem,
        Role::Server {
            bind: "127.0.0.1",
            port,
        },
    )
    .await
    .unwrap();
    let queryable = hub.declare_queryable(KEY).await.unwrap();
    tokio::spawn(async move {
        while let Ok(query) = queryable.recv_async().await {
            let payload = query.payload().unwrap().to_bytes().into_owned();
            query.reply(KEY, payload).await.unwrap();
        }
    });
    let client = open_session(
        &dir.join("ca.pem"),
        &dir.join("cert.pem"),
        &dir.join("key.pem"),
        Role::Client {
            host: "127.0.0.1",
            port,
        },
    )
    .await
    .unwrap();

    for round in 0..40 {
        let mut asked = tokio::task::JoinSet::new();
        for i in 0..100_usize {
            let client = client.clone();
            asked.spawn(async move {
                let replies = client
                    .get(KEY)
                    .payload(vec![0_u8; 1 + i * 97])
                    .timeout(Duration::from_secs(10))
                    .await
                    .unwrap();
                replies.recv_async().await.is_ok_and(|r| r.result().is_ok())
            });
        }
        let lost = asked.join_all().await.into_iter().filter(|ok| !ok).count();
        assert_eq!(lost, 0, "round {round}: queries went unanswered");
    }
    client.close().await.unwrap();
    hub.close().await.unwrap();
}
