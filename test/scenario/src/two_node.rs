//! Server and clients run as separate processes, the way they ship.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

struct Stop(Child);

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn target_triple() -> &'static str {
    if cfg!(all(
        target_arch = "x86_64",
        target_os = "linux",
        target_env = "musl"
    )) {
        "x86_64-unknown-linux-musl"
    } else if cfg!(all(
        target_arch = "aarch64",
        target_os = "linux",
        target_env = "musl"
    )) {
        "aarch64-unknown-linux-musl"
    } else if cfg!(all(
        target_arch = "x86_64",
        target_os = "linux",
        target_env = "gnu"
    )) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(
        target_arch = "aarch64",
        target_os = "linux",
        target_env = "gnu"
    )) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin"
    } else {
        panic!("no target triple for this build")
    }
}

fn bin(name: &str) -> PathBuf {
    // .cargo/config.toml defaults to x86_64 musl. A bare cargo build on the
    // macOS runner looks for that target and fails.
    let triple = target_triple();
    let mut path = PathBuf::from(std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| {
        let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        root.pop();
        root.pop();
        root.join("target").to_string_lossy().into_owned()
    }));
    path.extend([triple, "debug", name]);
    static BUILT: OnceLock<()> = OnceLock::new();
    BUILT.get_or_init(|| {
        // Rebuild every run. An older sinkd never sent the watch list, so
        // admin delete-while-syncing could not see a live client.
        let status = Command::new("cargo")
            .args([
                "build",
                "-p",
                "sinkd",
                "-p",
                "sinkd-srv",
                "--target",
                triple,
            ])
            .status()
            .expect("cargo build");
        assert!(status.success(), "cargo build sinkd bins");
    });
    assert!(path.exists(), "missing {}", path.display());
    path
}

fn spawn_env(bin: &Path, args: &[&str], log: &Path, env: &[(&str, &str)]) -> Stop {
    spawn_env_cwd(bin, args, log, env, None)
}

fn spawn_env_cwd(
    bin: &Path,
    args: &[&str],
    log: &Path,
    env: &[(&str, &str)],
    cwd: Option<&Path>,
) -> Stop {
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdout(Stdio::from(file.try_clone().unwrap()))
        .stderr(Stdio::from(file));
    for (key, value) in env {
        cmd.env(key, value);
    }
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", bin.display()));
    Stop(child)
}

struct Reply {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn cookie(&self) -> String {
        self.headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("set-cookie")
                    .then(|| value.trim().split(';').next().unwrap_or("").to_string())
            })
            .expect("session cookie")
    }

    fn header(&self, name: &str) -> String {
        let prefix = format!("{}:", name.to_ascii_lowercase());
        self.headers
            .lines()
            .find_map(|line| {
                let lower = line.to_ascii_lowercase();
                lower
                    .strip_prefix(&prefix)
                    .map(|value| value.trim().to_string())
            })
            .unwrap_or_default()
    }
}

fn http(port: u16, method: &str, path: &str, cookie: Option<&str>, json: Option<&str>) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    if let Some(cookie) = cookie {
        let _ = write!(req, "Cookie: {cookie}\r\n");
    }
    if let Some(json) = json {
        let _ = write!(
            req,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            json.len()
        );
    }
    req.push_str("\r\n");
    if let Some(json) = json {
        req.push_str(json);
    }
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http headers");
    let headers = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = headers
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let mut body = raw[split + 4..].to_vec();
    if headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body = dechunk(&body);
    }
    Reply {
        status,
        headers,
        body,
    }
}

fn dechunk(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = raw;
    loop {
        let split = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .expect("chunk size");
        let size =
            usize::from_str_radix(std::str::from_utf8(&rest[..split]).unwrap().trim(), 16).unwrap();
        rest = &rest[split + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
    out
}

fn count_lines(path: &Path, needle: &str) -> usize {
    let Ok(file) = fs::File::open(path) else {
        return 0;
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|line| line.contains(needle))
        .count()
}

fn wait_lines(path: &Path, needle: &str, at_least: usize, limit: Duration) {
    let start = Instant::now();
    while start.elapsed() < limit {
        let text = fs::read_to_string(path).unwrap_or_default();
        if text.matches(needle).count() >= at_least {
            return;
        }
        assert!(!text.contains("Address already in use"), "{text}");
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "timed out waiting for {needle} in {}:\n{}",
        path.display(),
        fs::read_to_string(path).unwrap_or_default()
    );
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().and_then(|s| s.to_str()) == Some(name) && path.is_file() {
                return Some(path);
            }
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    None
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

struct Hub {
    root: tempfile::TempDir,
    sync: PathBuf,
    log: PathBuf,
    zenoh: u16,
    pair: u16,
    web: u16,
    code: String,
    cli: PathBuf,
    _server: Stop,
}

struct Client {
    log: PathBuf,
    args: Vec<String>,
    cli: PathBuf,
    home: PathBuf,
    xdg_config: PathBuf,
    child: Option<Stop>,
}

impl Client {
    fn env(&self) -> [(&str, &str); 3] {
        [
            ("HOME", self.home.to_str().expect("home path")),
            ("USER", "tony"),
            (
                "XDG_CONFIG_HOME",
                self.xdg_config.to_str().expect("xdg config path"),
            ),
        ]
    }
}

impl Hub {
    /// Uses `base` through `base + 3` for zenoh, data, pair, and the admin site.
    fn start(base: u16, code: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let sync = root.path().join("sync");
        let log = root.path().join("srv.log");
        let (zenoh, data, pair, web) = (base, base + 1, base + 2, base + 3);
        let p = |name: &str| root.path().join(name).to_string_lossy().into_owned();
        let sync_s = sync.to_string_lossy().into_owned();
        let state = p("srv-state");
        let runtime = p("srv-run");
        let zenoh_s = zenoh.to_string();
        let data_s = data.to_string();
        let pair_s = pair.to_string();
        let web_s = web.to_string();
        let args = [
            "--bind",
            "127.0.0.1",
            "--sync-root",
            &sync_s,
            "--state-dir",
            &state,
            "--runtime-dir",
            &runtime,
            "--zenoh-port",
            &zenoh_s,
            "--data-port",
            &data_s,
            "--pair-port",
            &pair_s,
            "--web-port",
            &web_s,
            "--web-tls",
            "off",
            "--pair-code",
            code,
        ];
        let mut server = None;
        for _ in 0..50 {
            let _ = fs::remove_file(&log);
            let child = spawn_env(
                &bin("sinkd-srv"),
                &args,
                &log,
                &[("SINKD_ADMIN_PASSWORD", "password1")],
            );
            let start = Instant::now();
            loop {
                let text = fs::read_to_string(&log).unwrap_or_default();
                // Pair listens after the web line, so wait until both are up.
                if text.contains("web http") && text.contains("zenoh tls") {
                    server = Some(child);
                    break;
                }
                if text.contains("Address already in use")
                    || start.elapsed() > Duration::from_secs(20)
                {
                    drop(child);
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if server.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let server = server.unwrap_or_else(|| {
            panic!(
                "hub did not start:\n{}",
                fs::read_to_string(&log).unwrap_or_default()
            )
        });
        Self {
            root,
            sync,
            log,
            zenoh,
            pair,
            web,
            code: code.into(),
            cli: bin("sinkd"),
            _server: server,
        }
    }

    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Pairs a client named `name` with one anchor and its ignore list. Not started yet.
    /// Each client gets its own HOME so `~/…` anchors expand on that machine only.
    fn client(&self, name: &str, anchor: &Path, ignore: &[&str]) -> Client {
        self.client_with(name, anchor, ignore, false)
    }

    fn client_with(&self, name: &str, anchor: &Path, ignore: &[&str], encryption: bool) -> Client {
        let home = self.dir(&format!("{name}-home"));
        let xdg_config = home.join(".config");
        let state = self.dir(&format!("{name}-state"));
        let run = self.dir(&format!("{name}-run"));
        let cfg = self.root.path().join(format!("{name}.toml"));
        let list = ignore
            .iter()
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(", ");
        fs::write(
            &cfg,
            format!(
                "zenoh_port = {}\npair_port = {}\nencryption = {encryption}\n[[anchors]]\npath = \"{}\"\nignore = [{list}]\n",
                self.zenoh,
                self.pair,
                anchor.to_string_lossy()
            ),
        )
        .unwrap();
        let pair_log = self.root.path().join(format!("{name}-pair.log"));
        let out = fs::File::create(&pair_log).unwrap();
        let home_s = home.to_string_lossy().into_owned();
        let fingerprint =
            fs::read_to_string(self.root.path().join("srv-state/fingerprint")).unwrap_or_default();
        let status = Command::new(&self.cli)
            .args([
                "--config",
                &cfg.to_string_lossy(),
                "--state-dir",
                &state.to_string_lossy(),
                "pair",
                "127.0.0.1",
                "--code",
                &self.code,
                "--user",
                "tony",
                "--fingerprint",
                fingerprint.trim(),
            ])
            .args(["--pair-port", &self.pair.to_string()])
            .env("HOME", &home_s)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("USER", "tony")
            .env("SINKD_PASSWORD", "password1")
            .stdout(Stdio::from(out.try_clone().unwrap()))
            .stderr(Stdio::from(out))
            .status()
            .unwrap();
        assert!(
            status.success(),
            "pair failed:\n{}",
            fs::read_to_string(&pair_log).unwrap_or_default()
        );
        Client {
            log: self.root.path().join(format!("{name}.log")),
            args: vec![
                "--config".into(),
                cfg.to_string_lossy().into_owned(),
                "--state-dir".into(),
                state.to_string_lossy().into_owned(),
                "--runtime-dir".into(),
                run.to_string_lossy().into_owned(),
                "--server".into(),
                "127.0.0.1".into(),
            ],
            cli: self.cli.clone(),
            home,
            xdg_config,
            child: None,
        }
    }

    fn logs(&self, clients: &[&Client]) -> String {
        let mut out = format!(
            "server:\n{}",
            fs::read_to_string(&self.log).unwrap_or_default()
        );
        for client in clients {
            let _ = write!(
                out,
                "\n{}:\n{}",
                client.log.display(),
                fs::read_to_string(&client.log).unwrap_or_default()
            );
        }
        out
    }

    fn wait(&self, what: &str, clients: &[&Client], mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() <= Duration::from_secs(45),
                "{what}\n{}",
                self.logs(clients)
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn has(&self, name: &str) -> bool {
        find_file(&self.sync, name).is_some()
    }
}

impl Client {
    fn start(&mut self) {
        let seen = count_lines(&self.log, "watching");
        let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        let env = self.env();
        self.child = Some(spawn_env_cwd(
            &self.cli,
            &args,
            &self.log,
            &env,
            Some(&self.home),
        ));
        wait_lines(&self.log, "watching", seen + 1, Duration::from_secs(20));
    }

    fn stop(&mut self) {
        self.child = None;
    }
}

/// The anchor id is a hash of the absolute path, so two clients share a folder
/// only when they take turns on the same directory. Bob edits while stopped.
/// Alice then writes a newer version. When Bob comes back, his edit must still
/// be on the hub or saved as a conflict. The first pull is update-only, so a
/// newer hub file replaces Bob's copy and the later scan marks the tree clean.
#[test]
fn offline_edit_is_not_lost() {
    let hub = Hub::start(17507, "494949");
    let anchor = hub.dir("anchor");
    let alice_dir = hub.root.path().join("anchor-alice");
    let mut alice = hub.client("alice", &anchor, &[]);
    alice.start();
    write(&anchor.join("note.txt"), "v1\n");
    hub.wait("alice push", &[&alice], || hub.has("note.txt"));
    alice.stop();
    fs::rename(&anchor, &alice_dir).unwrap();

    fs::create_dir_all(&anchor).unwrap();
    let mut bob = hub.client("bob", &anchor, &[]);
    bob.start();
    hub.wait("bob did not get v1", &[&bob], || {
        fs::read_to_string(anchor.join("note.txt")).ok().as_deref() == Some("v1\n")
    });
    bob.stop();
    write(&anchor.join("note.txt"), "bob-offline\n");
    let bob_dir = hub.root.path().join("anchor-bob");
    fs::rename(&anchor, &bob_dir).unwrap();

    fs::rename(&alice_dir, &anchor).unwrap();
    alice.start();
    hub.wait("alice did not see v1", &[&alice], || {
        fs::read_to_string(anchor.join("note.txt")).ok().as_deref() == Some("v1\n")
    });
    thread::sleep(Duration::from_secs(1));
    write(&anchor.join("note.txt"), "alice-later\n");
    hub.wait("alice edit did not reach the hub", &[&alice], || {
        find_file(&hub.sync, "note.txt")
            .and_then(|path| fs::read_to_string(path).ok())
            .as_deref()
            == Some("alice-later\n")
    });
    alice.stop();
    fs::rename(&anchor, &alice_dir).unwrap();

    fs::rename(&bob_dir, &anchor).unwrap();
    bob.start();
    hub.wait("bob did not settle after coming back", &[&bob], || {
        let note = fs::read_to_string(anchor.join("note.txt")).unwrap_or_default();
        note == "alice-later\n" || note == "bob-offline\n"
    });
    thread::sleep(Duration::from_secs(2));

    let hub_note = find_file(&hub.sync, "note.txt")
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let bob_note = fs::read_to_string(anchor.join("note.txt")).unwrap_or_default();
    let saved = find_conflict(&hub.root.path().join("bob-state"), "bob-offline")
        || find_conflict(&anchor, "bob-offline")
        || find_conflict(&bob.home, "bob-offline");
    assert!(
        hub_note == "bob-offline\n" || bob_note == "bob-offline\n" || saved,
        "bob's offline edit was lost\nhub={hub_note:?} bob={bob_note:?}\n{}",
        hub.logs(&[&alice, &bob])
    );
}

fn find_conflict(root: &Path, needle: &str) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if (name.contains("sinkd-conflict") || path.to_string_lossy().contains("_conflicts_"))
                && fs::read_to_string(&path).is_ok_and(|text| text.contains(needle))
            {
                return true;
            }
        }
    }
    false
}

/// `~/notes` is the same hub folder even when the homes differ.
#[test]
fn tilde_notes_match_across_homes() {
    let hub = Hub::start(17517, "505050");
    let mut desktop = hub.client("desktop", Path::new("~/notes"), &[]);
    let mut laptop = hub.client("laptop", Path::new("~/notes"), &[]);
    fs::create_dir_all(desktop.home.join("notes")).unwrap();
    fs::create_dir_all(laptop.home.join("notes")).unwrap();
    desktop.start();
    laptop.start();
    write(&desktop.home.join("notes/from-desktop.txt"), "desktop\n");
    hub.wait(
        "laptop did not get the desktop file",
        &[&desktop, &laptop],
        || {
            fs::read_to_string(laptop.home.join("notes/from-desktop.txt"))
                .ok()
                .as_deref()
                == Some("desktop\n")
        },
    );
}

#[test]
fn client_push_lands_on_server() {
    let hub = Hub::start(17447, "424242");
    let anchor = hub.dir("anchor");
    let mut cli = hub.client("cli", &anchor, &[]);
    cli.start();
    write(&anchor.join("hello.txt"), "hello-from-client\n");
    hub.wait("file did not arrive", &[&cli], || hub.has("hello.txt"));
    let found = find_file(&hub.sync, "hello.txt").unwrap();
    assert_eq!(fs::read_to_string(found).unwrap(), "hello-from-client\n");
}

#[test]
fn encrypted_push_lands_on_server() {
    let hub = Hub::start(17537, "525252");
    let anchor = hub.dir("anchor");
    let mut cli = hub.client_with("cli", &anchor, &[], true);
    cli.start();
    write(&anchor.join("secret.txt"), "sealed-payload\n");
    hub.wait("encrypted file did not arrive", &[&cli], || {
        hub.has("secret.txt")
    });
    let found = find_file(&hub.sync, "secret.txt").unwrap();
    assert_eq!(fs::read_to_string(found).unwrap(), "sealed-payload\n");
}

#[test]
fn ignore_skips_push_and_pull() {
    let hub = Hub::start(17457, "434343");
    let anchor = hub.dir("anchor");
    let mut cli = hub.client(
        "cli",
        &anchor,
        &["skip/", "something/", "!something/thing/"],
    );
    cli.start();
    write(&anchor.join("skip/secret.txt"), "nope\n");
    write(&anchor.join("something/other/hidden.txt"), "no\n");
    write(&anchor.join("something/thing/back.txt"), "back\n");
    write(&anchor.join("keep/visible.txt"), "ok\n");
    hub.wait("sync did not finish", &[&cli], || {
        hub.has("visible.txt") && hub.has("back.txt")
    });
    assert!(!hub.has("secret.txt"), "ignored dir was sent");
    assert!(
        !hub.has("hidden.txt"),
        "ignored sibling of a re-included dir was sent"
    );
}

/// The anchor id is a hash of the path, so two clients share one anchor by taking
/// turns on the same directory.
#[test]
fn pull_delete_keeps_receiver_ignored() {
    let hub = Hub::start(17467, "454545");
    let anchor = hub.dir("anchor");
    let a_dir = hub.root.path().join("anchor-a");
    let mut alice = hub.client("alice", &anchor, &["build/"]);
    alice.start();
    write(&anchor.join("build/local.bin"), "alice-only\n");
    write(&anchor.join("tracked.txt"), "v1\n");
    hub.wait("alice push", &[&alice], || hub.has("tracked.txt"));
    assert!(!hub.has("local.bin"), "ignored build/ was pushed");
    alice.stop();
    fs::rename(&anchor, &a_dir).unwrap();

    fs::create_dir_all(&anchor).unwrap();
    let mut bob = hub.client("bob", &anchor, &["build/"]);
    bob.start();
    // Bob has no basis, so his first push pulls the hub copy first.
    write(&anchor.join("bob.txt"), "b\n");
    hub.wait("bob first pull", &[&bob], || {
        anchor.join("tracked.txt").exists() && hub.has("bob.txt")
    });
    // Let the first pull and its manifest settle before deleting.
    thread::sleep(Duration::from_secs(1));
    fs::remove_file(anchor.join("tracked.txt")).unwrap();
    hub.wait("bob delete did not reach the store", &[&bob], || {
        !hub.has("tracked.txt")
    });
    bob.stop();
    fs::remove_dir_all(&anchor).unwrap();
    fs::rename(&a_dir, &anchor).unwrap();

    // Alice is behind. The merge takes the hub delete and keeps her ignored file.
    alice.start();
    write(&anchor.join("nudge.txt"), "n\n");
    hub.wait("alice did not pull the delete", &[&alice, &bob], || {
        !anchor.join("tracked.txt").exists()
    });
    assert_eq!(
        fs::read_to_string(anchor.join("build/local.bin")).unwrap(),
        "alice-only\n",
        "pull with delete removed an ignored local file\n{}",
        hub.logs(&[&alice, &bob])
    );
}

#[test]
fn two_clients_two_rules() {
    let hub = Hub::start(17477, "464646");
    let one = hub.dir("one");
    let two = hub.dir("two");
    let mut c1 = hub.client("c1", &one, &["a_skip/"]);
    let mut c2 = hub.client("c2", &two, &["b_skip/"]);
    c1.start();
    c2.start();
    for i in 0..20 {
        write(&one.join(format!("a_skip/one-hidden-{i}.txt")), "x");
        write(&one.join(format!("b_skip/one-sent-{i}.txt")), "x");
        write(&two.join(format!("b_skip/two-hidden-{i}.txt")), "x");
        write(&two.join(format!("a_skip/two-sent-{i}.txt")), "x");
    }
    hub.wait("both pushes", &[&c1, &c2], || {
        (0..20)
            .all(|i| hub.has(&format!("one-sent-{i}.txt")) && hub.has(&format!("two-sent-{i}.txt")))
    });
    for i in 0..20 {
        assert!(
            !hub.has(&format!("one-hidden-{i}.txt")),
            "c1 rules leaked\n{}",
            hub.logs(&[&c1, &c2])
        );
        assert!(
            !hub.has(&format!("two-hidden-{i}.txt")),
            "c2 rules leaked\n{}",
            hub.logs(&[&c1, &c2])
        );
    }
}

#[test]
fn get_copies_a_file_and_a_folder() {
    let hub = Hub::start(17487, "474747");
    let anchor = hub.dir("anchor");
    let mut cli = hub.client("cli", &anchor, &[]);
    cli.start();
    write(&anchor.join("hello.txt"), "hello\n");
    write(&anchor.join("pics/a.txt"), "pic\n");
    hub.wait("push", &[&cli], || hub.has("hello.txt") && hub.has("a.txt"));
    cli.stop();
    let config = PathBuf::from(flag(&cli.args, "--config"));
    let state = PathBuf::from(flag(&cli.args, "--state-dir"));
    let file = hub.root.path().join("saved.txt");
    let pics = hub.root.path().join("saved-pics");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client = sinkd_client::HubClient::open(Some(&config), &state, Some("127.0.0.1".into()))
            .await
            .unwrap();
        let anchors = client.anchors().await.unwrap();
        let key = anchors[0].key.clone();
        for (path, out) in [("hello.txt", &file), ("pics", &pics)] {
            client
                .get(key.clone(), path.into(), out, |_, _| {}, None)
                .await
                .unwrap_or_else(|e| panic!("get {path} failed: {e}\n{}", hub.logs(&[&cli])));
        }
        let _ = client.close().await;
    });
    assert_eq!(fs::read_to_string(&file).unwrap(), "hello\n");
    assert_eq!(fs::read_to_string(pics.join("a.txt")).unwrap(), "pic\n");
}

#[test]
fn admin_lists_previews_and_deletes_hub_copy() {
    let hub = Hub::start(17497, "484848");
    let page = http(hub.web, "GET", "/", None, None);
    assert_eq!(page.status, 200, "{}", page.text());
    assert!(page.text().contains("sinkd"), "{}", page.text());
    let session = http(hub.web, "GET", "/api/session", None, None);
    assert_eq!(session.status, 200, "{}", session.text());
    let session: serde_json::Value = serde_json::from_str(&session.text()).unwrap();
    assert_eq!(session["setup"], false);
    assert_eq!(session["authed"], false);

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
        Some(r#"{"password":"password1"}"#),
    );
    assert_eq!(login.status, 200, "{}", login.text());
    let cookie = login.cookie();
    let session = http(hub.web, "GET", "/api/session", Some(&cookie), None);
    let session: serde_json::Value = serde_json::from_str(&session.text()).unwrap();
    assert_eq!(session["authed"], true);

    let pair = http(hub.web, "POST", "/api/pair", Some(&cookie), None);
    assert_eq!(pair.status, 200, "{}", pair.text());
    let pair: serde_json::Value = serde_json::from_str(&pair.text()).unwrap();
    assert_eq!(pair["code"].as_str().unwrap().len(), 6);
    assert!(pair["uri"].as_str().unwrap().starts_with("sinkd://"));

    let anchor = hub.dir("anchor");
    let mut cli = hub.client("cli", &anchor, &[]);
    cli.start();
    write(&anchor.join("hello.txt"), "hello-from-client\n");
    write(&anchor.join("pics/a.txt"), "pic\n");
    fs::write(anchor.join("shot.png"), PNG).unwrap();
    hub.wait("files did not arrive", &[&cli], || {
        hub.has("hello.txt") && hub.has("shot.png") && hub.has("a.txt")
    });

    let dash = http(hub.web, "GET", "/api/dashboard", Some(&cookie), None);
    assert_eq!(dash.status, 200, "{}", dash.text());
    let dash: serde_json::Value = serde_json::from_str(&dash.text()).unwrap();
    let key = dash["anchors"][0]["key"]
        .as_str()
        .expect("anchor key")
        .to_string();
    assert!(dash["anchors"][0]["path"]
        .as_str()
        .unwrap()
        .contains("anchor"));
    assert!(
        !dash["anchors"][0]["syncing"].as_array().unwrap().is_empty(),
        "watch list missing: {}\n{}",
        dash,
        hub.logs(&[&cli])
    );
    assert_eq!(dash["devices"][0]["online"], true);

    let listed = http(
        hub.web,
        "GET",
        &format!("/api/files?path={key}"),
        Some(&cookie),
        None,
    );
    assert_eq!(listed.status, 200, "{}", listed.text());
    assert!(listed.text().contains("hello.txt"), "{}", listed.text());
    assert!(listed.text().contains("shot.png"), "{}", listed.text());
    assert!(listed.text().contains("pics"), "{}", listed.text());
    let nested = http(
        hub.web,
        "GET",
        &format!("/api/files?path={key}/pics"),
        Some(&cookie),
        None,
    );
    assert_eq!(nested.status, 200, "{}", nested.text());
    assert!(nested.text().contains("a.txt"), "{}", nested.text());

    let raw = http(
        hub.web,
        "GET",
        &format!("/api/files/raw?path={key}/hello.txt"),
        Some(&cookie),
        None,
    );
    assert_eq!(raw.status, 200, "{}", raw.text());
    assert_eq!(raw.body, b"hello-from-client\n");
    assert!(raw.header("content-disposition").contains("attachment"));

    let preview = http(
        hub.web,
        "GET",
        &format!("/api/files/raw?path={key}/shot.png&inline=true"),
        Some(&cookie),
        None,
    );
    assert_eq!(preview.status, 200, "{}", preview.text());
    assert_eq!(preview.header("content-type"), "image/png");
    assert_eq!(preview.body, PNG);

    let blocked = http(
        hub.web,
        "GET",
        &format!("/api/files/raw?path={key}/hello.txt&inline=true"),
        Some(&cookie),
        None,
    );
    assert_eq!(blocked.status, 400, "{}", blocked.text());

    let busy = http(
        hub.web,
        "DELETE",
        &format!("/api/anchors?key={key}"),
        Some(&cookie),
        None,
    );
    assert_eq!(busy.status, 400, "{}", busy.text());
    assert!(busy.text().contains("still syncing"), "{}", busy.text());

    cli.stop();
    let still = http(
        hub.web,
        "DELETE",
        &format!("/api/anchors?key={key}"),
        Some(&cookie),
        None,
    );
    assert_eq!(still.status, 400, "{}", still.text());

    let config = PathBuf::from(flag(&cli.args, "--config"));
    let state = PathBuf::from(flag(&cli.args, "--state-dir"));
    let name = dash["anchors"][0]["path"]
        .as_str()
        .expect("anchor path")
        .to_string();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client = sinkd_client::HubClient::open(Some(&config), &state, Some("127.0.0.1".into()))
            .await
            .unwrap();
        client.drop_anchor(name.clone(), false).await.unwrap();
        let _ = client.close().await;
    });
    let gone = http(
        hub.web,
        "DELETE",
        &format!("/api/anchors?key={key}"),
        Some(&cookie),
        None,
    );
    assert_eq!(gone.status, 200, "{}", gone.text());
    hub.wait("hub copy remained", &[&cli], || !hub.has("hello.txt"));

    let logout = http(hub.web, "POST", "/api/logout", Some(&cookie), None);
    assert_eq!(logout.status, 200, "{}", logout.text());
    let denied = http(hub.web, "GET", "/api/dashboard", Some(&cookie), None);
    assert_eq!(denied.status, 401, "{}", denied.text());
}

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

    let hub = Hub::start(17527, "515151");
    let mut alice = hub.client("alice", Path::new("~/notes"), &[]);
    let mut bob = hub.client("bob", Path::new("~/notes"), &[]);
    alice.start();
    bob.start();
    let alice_notes = alice.home.join("notes");
    let bob_notes = bob.home.join("notes");

    let mut written = Vec::new();
    for step in 0..24 {
        let who = if next() % 2 == 0 {
            &alice_notes
        } else {
            &bob_notes
        };
        let name = format!("f{step}.txt");
        let body = format!("seed {seed} step {step} {}\n", next());
        fs::create_dir_all(who).unwrap();
        fs::write(who.join(&name), &body).unwrap();
        written.push(body);
        if step % 6 == 5 {
            bob.stop();
            thread::sleep(Duration::from_millis(400));
            bob.start();
        }
        thread::sleep(Duration::from_millis(200));
    }

    bob.stop();
    fs::create_dir_all(&alice_notes).unwrap();
    fs::create_dir_all(&bob_notes).unwrap();
    fs::write(alice_notes.join("same.txt"), format!("alice {seed}\n")).unwrap();
    fs::write(bob_notes.join("same.txt"), format!("bob {seed}\n")).unwrap();
    written.push(format!("alice {seed}\n"));
    written.push(format!("bob {seed}\n"));
    thread::sleep(Duration::from_millis(50));
    bob.start();

    hub.wait("soak settled", &[&alice, &bob], || {
        same_files(&alice_notes, &bob_notes)
    });

    let mut seen = String::new();
    for root in [
        &alice_notes,
        &bob_notes,
        &alice.home.join("sinkd/_conflicts_"),
        &bob.home.join("sinkd/_conflicts_"),
    ] {
        collect_text(root, &mut seen);
    }
    for body in &written {
        assert!(seen.contains(body.trim()), "lost edit {body:?}\n{seen}");
    }
}

fn same_files(a: &Path, b: &Path) -> bool {
    let left = file_map(a);
    let right = file_map(b);
    !left.is_empty() && left == right
}

fn file_map(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(bytes) = fs::read(&path) {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, bytes);
            }
        }
    }
    walk(root, root, &mut out);
    out
}

fn collect_text(root: &Path, out: &mut String) {
    for bytes in file_map(root).into_values() {
        out.push_str(&String::from_utf8_lossy(&bytes));
        out.push('\n');
    }
}

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x00, 0x03, 0x00, 0x01, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

fn flag<'a>(args: &'a [String], name: &str) -> &'a str {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map_or_else(|| panic!("missing {name}"), |pair| pair[1].as_str())
}
