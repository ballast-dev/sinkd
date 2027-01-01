use crate::harness::{http, Hub, Options, PASSWORD};

#[test]
fn one_user_cannot_see_anothers_folder() {
    let hub = Hub::start();
    let sam_options = Options {
        user: "sam",
        ..Options::default()
    };
    let mut alice = hub.client("alice", "~/sync");
    let mut sam = hub.client_with("sam", "~/sync", &sam_options);
    hub.start_clients(&mut [&mut alice, &mut sam]);
    alice.write("owned.txt", "tony-secret\n");
    sam.write("sam-only.txt", "sam-only\n");
    hub.wait("both pushes", &[&alice, &sam], || {
        hub.has("owned.txt") && hub.has("sam-only.txt")
    });
    hub.settle(&[&alice, &sam]);
    assert!(alice.read("sam-only.txt").is_none());
    assert!(sam.read("owned.txt").is_none());
    let listed = sam.run(&["ls"]);
    assert!(
        !listed.contains("alice-home"),
        "sam listed tony's folder:\n{listed}"
    );

    let login = http(
        hub.web,
        "POST",
        "/api/login",
        None,
        Some(&format!(r#"{{"user":"sam","password":"{PASSWORD}"}}"#)),
    );
    assert_eq!(login.status, 200, "{}", login.text());
    let cookie = login.cookie();
    let get = |path: &str| http(hub.web, "GET", path, Some(&cookie), None);
    let home = get("/api/home").json();
    let key = home["anchors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|anchor| {
            anchor["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("/sam-home/sync"))
        })
        .and_then(|anchor| anchor["key"].as_str())
        .unwrap_or_else(|| panic!("sam's folder missing: {home}"));
    let files = get(&format!("/api/files?path={key}"));
    assert!(files.text().contains("sam-only.txt"), "{}", files.text());
    let other = get("/api/files?path=tony/sync");
    assert!(other.status >= 400, "sam opened tony's files");
    let dashboard = get("/api/dashboard");
    assert!(dashboard.status >= 400, "sam opened the dashboard");
}
