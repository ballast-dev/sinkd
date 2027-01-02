//! One hub and any number of clients, each a real process. Waits read what a
//! client reports over its control socket, and a timeout prints that report.

use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(45);
const PAIR_CODE: &str = "424242";
pub const PASSWORD: &str = "password1";
const LOG_LEVELS: &str = "info,sinkd=debug,sinkd_client=debug,sinkd_server=debug,sinkd_core=debug";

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

fn read(path: &Path) -> String {
    String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned()
}

fn append(path: &Path) -> Stdio {
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    Stdio::from(file)
}

fn hub_name_matches(path: &str, name: &str) -> bool {
    if name.contains('/') {
        path == name || path.ends_with(&format!("/{name}"))
    } else {
        Path::new(path)
            .file_name()
            .is_some_and(|file| file == name)
    }
}

/// Every regular file under `root`, by path relative to it.
pub fn files(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = fs::read(&path) {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                out.insert(rel.to_string_lossy().into_owned(), bytes);
            }
        }
    }
    out
}

/// Ports nothing is listening on. Another process can still take one before
/// the hub binds it, so the caller retries.
fn free_ports() -> [u16; 4] {
    let held: [TcpListener; 4] =
        std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").expect("free port"));
    held.map(|listener| listener.local_addr().expect("local addr").port())
}

pub struct Hub {
    root: tempfile::TempDir,
    pub sync: PathBuf,
    pub web: u16,
    zenoh: u16,
    data: u16,
    pair: u16,
    log: PathBuf,
    server: Option<Stop>,
}

impl Hub {
    pub fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut hub = Self {
            sync: root.path().join("sync"),
            log: root.path().join("srv.log"),
            root,
            zenoh: 0,
            data: 0,
            pair: 0,
            web: 0,
            server: None,
        };
        for _ in 0..10 {
            [hub.zenoh, hub.data, hub.pair, hub.web] = free_ports();
            let _ = fs::remove_file(&hub.log);
            if hub.boot() {
                return hub;
            }
        }
        panic!("hub did not start:\n{}", read(&hub.log));
    }

    /// False when the process exits or never listens.
    fn boot(&mut self) -> bool {
        let ready = |text: &str, needle: &str| text.matches(needle).count();
        let before = read(&self.log);
        let (web_seen, zenoh_seen) = (ready(&before, "web http"), ready(&before, "zenoh tls"));
        let mut child = Stop(
            Command::new(bin("sinkd-srv"))
                .args(["--bind", "127.0.0.1", "--web-tls", "off"])
                .args(["--pair-code", PAIR_CODE])
                .arg("--sync-root")
                .arg(&self.sync)
                .arg("--state-dir")
                .arg(self.root.path().join("srv-state"))
                .arg("--runtime-dir")
                .arg(self.root.path().join("srv-run"))
                .args(["--zenoh-port", &self.zenoh.to_string()])
                .args(["--data-port", &self.data.to_string()])
                .args(["--pair-port", &self.pair.to_string()])
                .args(["--web-port", &self.web.to_string()])
                .env("SINKD_ADMIN_PASSWORD", PASSWORD)
                .env("RUST_LOG", LOG_LEVELS)
                .stdout(append(&self.log))
                .stderr(append(&self.log))
                .spawn()
                .expect("spawn sinkd-srv"),
        );
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            let text = read(&self.log);
            // Pair listens after the web line, so wait until both are up.
            if ready(&text, "web http") > web_seen && ready(&text, "zenoh tls") > zenoh_seen {
                self.server = Some(child);
                return true;
            }
            if child.0.try_wait().expect("hub status").is_some() {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    pub fn stop(&mut self) {
        self.server = None;
    }

    /// What the hub has printed so far.
    pub fn output(&self) -> String {
        read(&self.log)
    }

    /// A raw connection to the file byte port.
    pub fn data_socket(&self) -> TcpStream {
        TcpStream::connect(("127.0.0.1", self.data)).expect("data port")
    }

    /// Freezes the hub process mid-transfer.
    pub fn freeze(&self) {
        self.hub_signal("-STOP");
    }

    pub fn thaw(&self) {
        self.hub_signal("-CONT");
    }

    fn hub_signal(&self, signal: &str) {
        let pid = self.server.as_ref().expect("running hub").0.id();
        let status = Command::new("kill")
            .args([signal, &pid.to_string()])
            .status()
            .expect("kill");
        assert!(status.success(), "kill {signal} hub");
    }

    /// Starts the hub again on the same ports and directories.
    pub fn restart(&mut self) {
        self.stop();
        for _ in 0..50 {
            if self.boot() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("hub did not restart:\n{}", read(&self.log));
    }

    /// An empty directory beside the hub's own, removed with it.
    pub fn dir(&self, name: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Pairs `name`, syncing `anchor`, as user `tony` unless the options say
    /// otherwise. Not started yet.
    /// Each client has its own HOME, so two clients with `~/sync` share a hub
    /// folder while keeping separate copies on disk.
    pub fn client(&self, name: &str, anchor: &str) -> Client {
        self.client_with(name, anchor, &Options::default())
    }

    pub fn client_with(&self, name: &str, anchor: &str, options: &Options) -> Client {
        let client = self.unpaired(name, anchor, options);
        if let Err(output) = self.pair(&client, PAIR_CODE, PASSWORD, &self.fingerprint()) {
            panic!("pair {name} failed:\n{output}");
        }
        client
    }

    pub fn fingerprint(&self) -> String {
        read(&self.root.path().join("srv-state/fingerprint"))
            .trim()
            .to_string()
    }

    /// Runs `sinkd pair` for `client`. `Err` carries what it printed.
    pub fn pair(
        &self,
        client: &Client,
        code: &str,
        password: &str,
        fingerprint: &str,
    ) -> Result<(), String> {
        let out = client
            .command()
            .args(["pair", "127.0.0.1", "--code", code, "--user", client.user])
            .args(["--fingerprint", fingerprint])
            .args(["--pair-port", &self.pair.to_string()])
            .env("SINKD_PASSWORD", password)
            .output()
            .unwrap();
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ))
        }
    }

    /// A client with its config written but no keys from the hub.
    pub fn unpaired(&self, name: &str, anchor: &str, options: &Options) -> Client {
        let home = self.dir(&format!("{name}-home"));
        let dir = anchor
            .strip_prefix("~/")
            .map_or_else(|| PathBuf::from(anchor), |rest| home.join(rest));
        fs::create_dir_all(&dir).unwrap();
        let config = self.root.path().join(format!("{name}.toml"));
        let ignore = options
            .ignore
            .iter()
            .map(|rule| format!("\"{rule}\""))
            .collect::<Vec<_>>()
            .join(", ");
        fs::write(
            &config,
            format!(
                "zenoh_port = {}\npair_port = {}\nencryption = {}\n[[anchors]]\npath = \"{anchor}\"\nignore = [{ignore}]\n",
                self.zenoh, self.pair, options.encryption
            ),
        )
        .unwrap();
        Client {
            name: name.into(),
            user: options.user,
            xdg_config: home.join(".config"),
            state: self.dir(&format!("{name}-state")),
            run: self.dir(&format!("{name}-run")),
            log: self.root.path().join(format!("{name}.log")),
            rescan: options.rescan,
            home,
            dir,
            config,
            child: None,
        }
    }

    /// Starts each client and waits until its first sync pass succeeded.
    pub fn start_clients(&self, clients: &mut [&mut Client]) {
        for client in clients {
            client.spawn();
            self.wait(
                &format!("{} did not finish its first sync", client.name),
                &[client],
                || {
                    client.anchors().is_some_and(|rows| {
                        rows.iter()
                            .all(|row| row["passes"].as_u64() > Some(0) && row["error"].is_null())
                    })
                },
            );
        }
    }

    /// Returns once each client has run a whole sync pass that began after
    /// this call. Use it before asserting that something did not sync.
    pub fn settle(&self, clients: &[&Client]) {
        let passes = |client: &Client| -> Vec<u64> {
            client
                .anchors()
                .unwrap_or_default()
                .iter()
                .filter_map(|row| row["passes"].as_u64())
                .collect()
        };
        let before: Vec<_> = clients.iter().map(|client| passes(client)).collect();
        assert!(
            before.iter().all(|counts| !counts.is_empty()),
            "settle needs running clients\n{}",
            self.report(clients)
        );
        // One pass may already be under way, so wait for the one after it.
        // A long rescan leaves an idle client with no further pass; quiet idle counts.
        let start = Instant::now();
        let mut quiet_since = None;
        self.wait("clients did not settle", clients, || {
            let advanced = clients.iter().zip(&before).all(|(client, before)| {
                let now = passes(client);
                now.len() == before.len()
                    && now.iter().zip(before).all(|(now, old)| *now >= old + 2)
            });
            if advanced {
                return true;
            }
            let idle = clients.iter().all(|client| {
                client.anchors().is_some_and(|rows| {
                    rows.iter()
                        .all(|row| row["stage"].is_null() && row["error"].is_null())
                })
            });
            if idle && start.elapsed() >= Duration::from_millis(1200) {
                let since = quiet_since.get_or_insert_with(Instant::now);
                since.elapsed() >= Duration::from_millis(800)
            } else {
                quiet_since = None;
                false
            }
        });
    }

    pub fn wait(&self, what: &str, clients: &[&Client], mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() <= LIMIT, "{what}\n{}", self.report(clients));
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Everything needed to see where a client or the hub stopped.
    pub fn report(&self, clients: &[&Client]) -> String {
        let mut out = String::new();
        for client in clients {
            let status = sinkd_client::status_running(&client.run)
                .unwrap_or_else(|e| format!("no status: {e}"));
            let _ = writeln!(
                out,
                "== {} status: {status}\n== {} log:\n{}",
                client.name,
                client.name,
                read(&client.log)
            );
        }
        let _ = writeln!(out, "== server log:\n{}\n== hub files:", read(&self.log));
        for (path, bytes) in files(&self.sync) {
            let _ = writeln!(out, "{path} ({} bytes)", bytes.len());
        }
        out
    }

    /// Text of the first hub file called `name`.
    /// A name with a slash matches that relative path; otherwise the file name.
    pub fn text(&self, name: &str) -> Option<String> {
        files(&self.sync)
            .into_iter()
            .filter(|(path, _)| !path.split('/').any(|part| part == ".sinkd"))
            .find(|(path, _)| hub_name_matches(path, name))
            .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn has(&self, name: &str) -> bool {
        self.text(name).is_some()
    }
}

pub struct Options {
    pub user: &'static str,
    pub ignore: &'static [&'static str],
    pub encryption: bool,
    /// Seconds between the client's own scans.
    pub rescan: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            user: "tony",
            ignore: &[],
            encryption: false,
            rescan: 2,
        }
    }
}

pub struct Client {
    name: String,
    user: &'static str,
    /// The synced folder on this client.
    pub dir: PathBuf,
    pub home: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
    run: PathBuf,
    xdg_config: PathBuf,
    pub log: PathBuf,
    rescan: u64,
    child: Option<Stop>,
}

impl Client {
    pub fn command(&self) -> Command {
        let mut command = Command::new(bin("sinkd"));
        command
            .arg("--config")
            .arg(&self.config)
            .arg("--state-dir")
            .arg(&self.state)
            .arg("--runtime-dir")
            .arg(&self.run)
            .args(["--server", "127.0.0.1"])
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("USER", self.user)
            .env("SINKD_PASSWORD", PASSWORD)
            .env("SINKD_RESCAN_SECS", self.rescan.to_string())
            .env("RUST_LOG", LOG_LEVELS)
            .current_dir(&self.home);
        command
    }

    pub fn spawn(&mut self) {
        self.spawn_only();
    }

    /// Start the daemon without waiting for the first pass.
    pub fn spawn_only(&mut self) {
        let child = self
            .command()
            .stdout(append(&self.log))
            .stderr(append(&self.log))
            .spawn()
            .expect("spawn sinkd");
        self.child = Some(Stop(child));
    }

    pub fn stop(&mut self) {
        self.child = None;
    }

    /// Freezes the process, as a suspended laptop would.
    pub fn pause(&self) {
        self.signal("-STOP");
    }

    pub fn resume(&self) {
        self.signal("-CONT");
    }

    /// Returns once the client is paused with no sync pass running. `sinkd
    /// pause` comes back before the daemon acts on it, and a pass already
    /// scanning finishes that scan before it holds, so a running pass is let go
    /// and the pause tried again.
    pub fn pause_sync(&self) {
        let start = Instant::now();
        loop {
            self.set_paused("pause", true);
            let idle = self
                .anchors()
                .is_some_and(|rows| rows.iter().all(|row| row["stage"].is_null()));
            if idle {
                return;
            }
            assert!(
                start.elapsed() <= LIMIT,
                "{} never paused between passes",
                self.name
            );
            self.resume_sync();
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn resume_sync(&self) {
        self.set_paused("resume", false);
    }

    fn set_paused(&self, command: &str, paused: bool) {
        self.run(&[command]);
        let start = Instant::now();
        while self
            .status()
            .is_none_or(|status| status["paused"] != paused)
        {
            assert!(start.elapsed() <= LIMIT, "{} did not {command}", self.name);
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn signal(&self, signal: &str) {
        let pid = self.child.as_ref().expect("running client").0.id();
        let status = Command::new("kill")
            .args([signal, &pid.to_string()])
            .status()
            .expect("kill");
        assert!(status.success(), "kill {signal} {}", self.name);
    }

    /// Runs `sinkd <args>` for this client and returns what it printed.
    pub fn run(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "sinkd {args:?} failed:\n{text}");
        text
    }

    /// Sync passes finished so far, over all anchors.
    pub fn passes(&self) -> u64 {
        self.anchors()
            .expect("client status")
            .iter()
            .filter_map(|row| row["passes"].as_u64())
            .sum()
    }

    fn status(&self) -> Option<serde_json::Value> {
        let line = sinkd_client::status_running(&self.run).ok()?;
        serde_json::from_str(&line).ok()
    }

    /// The anchor rows of `sinkd status`, once the client answers.
    pub fn anchors(&self) -> Option<Vec<serde_json::Value>> {
        self.status()?["anchors"]
            .as_array()
            .filter(|rows| !rows.is_empty())
            .cloned()
    }

    pub fn write(&self, rel: &str, body: &str) {
        let path = self.dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    pub fn read(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.dir.join(rel)).ok()
    }

    pub fn remove(&self, rel: &str) {
        fs::remove_file(self.dir.join(rel)).unwrap();
    }

    /// True when a saved conflict copy holds `needle`.
    pub fn kept_conflict(&self, needle: &str) -> bool {
        files(&self.home.join("sinkd/_conflicts_"))
            .values()
            .any(|bytes| String::from_utf8_lossy(bytes).contains(needle))
    }
}

pub struct Response {
    pub status: u16,
    headers: String,
    pub body: Vec<u8>,
}

impl Response {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("json body")
    }

    pub fn cookie(&self) -> String {
        let value = self.header("set-cookie");
        let cookie = value.split(';').next().unwrap_or("");
        assert!(!cookie.is_empty(), "no session cookie");
        cookie.to_string()
    }

    pub fn header(&self, name: &str) -> String {
        self.headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map_or_else(String::new, |(_, value)| value.trim().to_string())
    }
}

/// One request to the admin site on `port`.
pub fn http(
    port: u16,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    json: Option<&str>,
) -> Response {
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
    Response {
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
