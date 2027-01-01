use std::fs;

use crate::harness::{http, Hub, PASSWORD};

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x00, 0x03, 0x00, 0x01, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

#[test]
fn admin_lists_previews_and_deletes_hub_copy() {
    let hub = Hub::start();
    let page = http(hub.web, "GET", "/", None, None);
    assert_eq!(page.status, 200, "{}", page.text());
    assert!(page.text().contains("sinkd"), "{}", page.text());
    let session = http(hub.web, "GET", "/api/session", None, None);
    assert_eq!(session.status, 200, "{}", session.text());
    assert_eq!(session.json()["setup"], false);
    assert_eq!(session.json()["authed"], false);

    let denied = http(hub.web, "GET", "/api/dashboard", None, None);
    assert_eq!(denied.status, 401, "{}", denied.text());
    let wrong = http(
        hub.web,
        "POST",
        "/api/login",
        None,
        Some(r#"{"password":"wrong-password"}"#),
    );
    assert_eq!(wrong.status, 401, "{}", wrong.text());
    let login = http(
        hub.web,
        "POST",
        "/api/login",
        None,
        Some(&format!(r#"{{"password":"{PASSWORD}"}}"#)),
    );
    assert_eq!(login.status, 200, "{}", login.text());
    let cookie = login.cookie();
    let get = |path: &str| http(hub.web, "GET", path, Some(&cookie), None);
    let delete = |path: &str| http(hub.web, "DELETE", path, Some(&cookie), None);
    assert_eq!(get("/api/session").json()["authed"], true);

    let pair = http(hub.web, "POST", "/api/pair", Some(&cookie), None);
    assert_eq!(pair.status, 200, "{}", pair.text());
    assert_eq!(pair.json()["code"].as_str().unwrap().len(), 6);
    assert!(pair.json()["uri"].as_str().unwrap().starts_with("sinkd://"));

    // An absolute anchor, so the hub key carries the whole path.
    let anchor = hub.dir("anchor");
    let mut cli = hub.client("cli", anchor.to_str().unwrap());
    hub.start_clients(&mut [&mut cli]);
    cli.write("hello.txt", "hello-from-client\n");
    cli.write("pics/a.txt", "pic\n");
    fs::write(cli.dir.join("shot.png"), PNG).unwrap();
    hub.wait("files did not arrive", &[&cli], || {
        hub.has("hello.txt") && hub.has("shot.png") && hub.has("a.txt")
    });
    // The client resends its watch list on a later scan if the first send failed.
    hub.wait("the hub never got the watch list", &[&cli], || {
        get("/api/dashboard").json()["anchors"][0]["syncing"]
            .as_array()
            .is_some_and(|hosts| !hosts.is_empty())
    });

    let dash = get("/api/dashboard").json();
    let key = dash["anchors"][0]["key"]
        .as_str()
        .expect("anchor key")
        .to_string();
    let name = dash["anchors"][0]["path"]
        .as_str()
        .expect("anchor path")
        .to_string();
    assert!(name.contains("anchor"));
    assert_eq!(dash["devices"][0]["online"], true);
    assert!(
        dash["devices"][0]["host"]
            .as_str()
            .is_some_and(|host| !host.is_empty()),
        "{dash}"
    );

    let listed = get(&format!("/api/files?path={key}"));
    assert_eq!(listed.status, 200, "{}", listed.text());
    for file in ["hello.txt", "shot.png", "pics"] {
        assert!(listed.text().contains(file), "{}", listed.text());
    }
    let nested = get(&format!("/api/files?path={key}/pics"));
    assert_eq!(nested.status, 200, "{}", nested.text());
    assert!(nested.text().contains("a.txt"), "{}", nested.text());

    let raw = get(&format!("/api/files/raw?path={key}/hello.txt"));
    assert_eq!(raw.status, 200, "{}", raw.text());
    assert_eq!(raw.body, b"hello-from-client\n");
    assert!(raw.header("content-disposition").contains("attachment"));

    let preview = get(&format!("/api/files/raw?path={key}/shot.png&inline=true"));
    assert_eq!(preview.status, 200, "{}", preview.text());
    assert_eq!(preview.header("content-type"), "image/png");
    assert_eq!(preview.body, PNG);

    let blocked = get(&format!("/api/files/raw?path={key}/hello.txt&inline=true"));
    assert_eq!(blocked.status, 400, "{}", blocked.text());

    let busy = delete(&format!("/api/anchors?key={key}"));
    assert_eq!(busy.status, 400, "{}", busy.text());
    assert!(busy.text().contains("still syncing"), "{}", busy.text());

    cli.stop();
    let still = delete(&format!("/api/anchors?key={key}"));
    assert_eq!(still.status, 400, "{}", still.text());

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client =
            sinkd_client::HubClient::open(Some(&cli.config), &cli.state, Some("127.0.0.1".into()))
                .await
                .unwrap();
        client.drop_anchor(name.clone(), false).await.unwrap();
        let _ = client.close().await;
    });
    let gone = delete(&format!("/api/anchors?key={key}"));
    assert_eq!(gone.status, 200, "{}", gone.text());
    hub.wait("hub copy remained", &[&cli], || !hub.has("hello.txt"));

    let logout = http(hub.web, "POST", "/api/logout", Some(&cookie), None);
    assert_eq!(logout.status, 200, "{}", logout.text());
    let denied = get("/api/dashboard");
    assert_eq!(denied.status, 401, "{}", denied.text());
}
