use std::fs;

use crate::harness::{Hub, Options};

#[test]
fn get_copies_a_file_and_a_folder() {
    let hub = Hub::start();
    let mut cli = hub.client("cli", "~/sync");
    hub.start_clients(&mut [&mut cli]);
    cli.write("hello.txt", "hello\n");
    cli.write("pics/a.txt", "pic\n");
    hub.wait("push", &[&cli], || hub.has("hello.txt") && hub.has("a.txt"));
    cli.stop();
    let out = hub.dir("saved");
    let file = out.join("saved.txt");
    let pics = out.join("saved-pics");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client =
            sinkd_client::HubClient::open(Some(&cli.config), &cli.state, Some("127.0.0.1".into()))
                .await
                .unwrap();
        let anchors = client.anchors().await.unwrap();
        let key = anchors[0].key.clone();
        for (path, out) in [("hello.txt", &file), ("pics", &pics)] {
            client
                .get(key.clone(), path.into(), out, |_, _| {}, None)
                .await
                .unwrap_or_else(|e| panic!("get {path} failed: {e}\n{}", hub.report(&[&cli])));
        }
        let _ = client.close().await;
    });
    assert_eq!(fs::read_to_string(&file).unwrap(), "hello\n");
    assert_eq!(fs::read_to_string(pics.join("a.txt")).unwrap(), "pic\n");
}

#[test]
fn ls_add_and_rm() {
    let hub = Hub::start();
    let mut cli = hub.client("cli", "~/sync");
    hub.start_clients(&mut [&mut cli]);
    let listed = cli.run(&["ls"]);
    assert!(listed.contains("~/sync"), "{listed}");

    let docs = cli.home.join("docs");
    fs::create_dir_all(&docs).unwrap();
    fs::write(docs.join("from-cli.txt"), "cli\n").unwrap();
    let docs_arg = docs.to_str().unwrap();
    cli.run(&["add", docs_arg]);
    hub.wait("the added folder did not sync", &[&cli], || {
        hub.has("from-cli.txt")
    });
    cli.run(&["rm", docs_arg]);
    assert!(docs.join("from-cli.txt").exists(), "rm deleted local files");
}

#[test]
fn control_characters_are_escaped_on_terminals() {
    let hub = Hub::start();
    let options = Options {
        user: "eve\u{1b}[31m",
        ..Options::default()
    };
    let named = hub.unpaired("named", "~/sync", &options);
    let _ = hub.pair(&named, "424242", "password1", &hub.fingerprint());
    let log = hub.output();
    assert!(log.contains("eve"), "{log}");
    assert!(!log.contains('\u{1b}'), "{log:?}");

    let mut cli = hub.client("cli", "~/sync");
    let out = cli
        .command()
        .args(["rm", "no\u{1b}[31msuch"])
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(shown.contains("such"), "{shown}");
    assert!(!shown.contains('\u{1b}'), "{shown:?}");

    let config = fs::read_to_string(&cli.config).unwrap();
    let config = config.replace("\"~/sync\"", "\"~/odd\\u001b[31m\"");
    fs::write(&cli.config, config).unwrap();
    fs::create_dir_all(cli.home.join("odd\u{1b}[31m")).unwrap();
    cli.spawn();
    hub.wait("watching line", &[&cli], || {
        fs::read_to_string(&cli.log).is_ok_and(|log| log.contains("watching"))
    });
    let log = fs::read_to_string(&cli.log).unwrap();
    let line = log.lines().find(|line| line.contains("watching")).unwrap();
    assert!(!line.contains('\u{1b}'), "{line:?}");
}

#[test]
fn a_pair_code_that_cannot_be_saved_is_reported() {
    let hub = Hub::start();
    hub.dir("srv-state/pair_code");
    let _cli = hub.client("cli", "~/sync");
    let log = hub.output();
    assert!(log.contains("pair code file"), "{log}");
}
