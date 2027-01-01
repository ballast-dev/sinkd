use std::fs;

use crate::harness::Hub;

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
