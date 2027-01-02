//! Drive the real engine with one hub and 2 to 4 clients.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use sinkd_engine::{
    ClientPass, CommitReply, FrozenClock, HubStore, Link, PushChange, PushNeed, SilentProbe,
    TreeReply,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        self.0
    }

    fn usize(&mut self, n: usize) -> usize {
        (self.next() as usize) % n.max(1)
    }
}

struct World {
    hub_root: PathBuf,
    store: HubStore,
    head: u64,
    id: String,
    clients: Vec<ClientWorld>,
    clock: FrozenClock,
    written: Vec<String>,
    steps: Vec<String>,
    pending: Vec<PushChange>,
}

struct ClientWorld {
    name: String,
    root: PathBuf,
    state: PathBuf,
    known_head: u64,
    paused: bool,
}

struct MemLink<'a> {
    world: &'a mut World,
    client: usize,
    cut: bool,
}

impl Link for MemLink<'_> {
    fn tree(&mut self, name: &str, known_head: u64) -> Result<TreeReply, String> {
        if self.cut {
            return Err("cut".into());
        }
        let key = format!("tony/{name}");
        self.world.store.tree(
            &key,
            known_head,
            self.world.head,
            &self.world.id,
            "hub",
            &self.world.clock,
        )
    }

    fn pull(&mut self, name: &str, paths: &[String], dest: &Path) -> Result<bool, String> {
        if self.cut {
            return Err("cut".into());
        }
        let src = self.world.store.folder(&format!("tony/{name}"));
        for path in paths {
            copy_entry(&src.join(path), &dest.join(path))?;
        }
        Ok(false)
    }

    fn push(&mut self, name: &str, changes: &[PushChange], src: &Path) -> Result<PushNeed, String> {
        if self.cut {
            return Err("cut".into());
        }
        let key = format!("tony/{name}");
        let need = self.world.store.needed(&key, changes);
        self.world.pending = changes.to_vec();
        for change in changes {
            if change.new.is_none() {
                continue;
            }
            if !need.iter().any(|path| path == &change.path) {
                continue;
            }
            let entry = change.new.as_ref().unwrap();
            let from = src.join(&change.path);
            let bytes = if entry.kind == sinkd_engine::Kind::File {
                Some(fs::read(&from).map_err(|e| e.to_string())?)
            } else {
                None
            };
            if entry.kind == sinkd_engine::Kind::Symlink {
                let _ = from;
            }
            self.world
                .store
                .stage_bytes(&key, &change.path, entry, bytes.as_deref())?;
        }
        Ok(PushNeed {
            token: [7; 16],
            need,
        })
    }

    fn commit(&mut self, _token: [u8; 16], paths: &[String]) -> Result<CommitReply, String> {
        if self.cut {
            return Err("cut".into());
        }
        let client = &self.world.clients[self.client];
        let key = format!("tony/{}", client.name);
        let changes: Vec<PushChange> = self
            .world
            .pending
            .iter()
            .filter(|change| paths.iter().any(|path| path == &change.path))
            .cloned()
            .collect();
        match self
            .world
            .store
            .commit(&key, self.world.head, "client", &changes)?
        {
            CommitReply::Committed { head } => {
                self.world.head = head;
                Ok(CommitReply::Committed { head })
            }
            other @ CommitReply::Rejected { .. } => Ok(other),
        }
    }
}

fn copy_entry(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let meta = from.symlink_metadata().map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(from).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(to);
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, to).map_err(|e| e.to_string())?;
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(to).map_err(|e| e.to_string())?;
        return Ok(());
    }
    fs::copy(from, to).map_err(|e| e.to_string())?;
    Ok(())
}

impl World {
    fn new(tmp: &Path, clients: usize) -> Self {
        let hub_root = tmp.join("hub");
        let hub_state = tmp.join("hub-state");
        fs::create_dir_all(&hub_root).unwrap();
        fs::create_dir_all(&hub_state).unwrap();
        let mut world = Self {
            store: HubStore::new(hub_root.clone(), hub_state),
            hub_root,
            head: 0,
            id: "hub-id".into(),
            clients: Vec::new(),
            clock: FrozenClock {
                boot_id: "sim".into(),
                boot_ms: 1_000,
                wall_ms: 10_000,
            },
            written: Vec::new(),
            steps: Vec::new(),
            pending: Vec::new(),
        };
        for i in 0..clients {
            let name = "sync".to_string();
            let root = tmp.join(format!("c{i}"));
            let state = tmp.join(format!("c{i}-state"));
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(&state).unwrap();
            world.clients.push(ClientWorld {
                name,
                root,
                state,
                known_head: 0,
                paused: false,
            });
        }
        world
    }

    fn pass(&mut self, client: usize, cut: bool) {
        if self.clients[client].paused {
            return;
        }
        let root = self.clients[client].root.clone();
        let state = self.clients[client].state.clone();
        let name = self.clients[client].name.clone();
        let known = self.clients[client].known_head;
        let clock = self.clock.clone();
        let conflicts = root.join("_conflicts_");
        let pass = ClientPass {
            root,
            state,
            anchor_key: format!("tony/{name}"),
            name,
            rules: sinkd_core::Rules::default(),
            conflicts,
            host: "sim".into(),
            clock: &clock,
            hub_id_path: self.clients[client].state.join("hub-id"),
        };
        let mut probe = SilentProbe;
        let mut displaced = Vec::new();
        let mut link = MemLink {
            world: self,
            client,
            cut,
        };
        match pass.run(&mut link, &mut probe, known, &mut displaced) {
            Ok(_) => self.clients[client].known_head = self.head,
            Err(err) => self.steps.push(format!("pass error client {client}: {err}")),
        }
    }
}

fn run_seed(seed: u64, steps: usize) -> Result<(), String> {
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut rng = Rng::new(seed);
    let n = 2 + rng.usize(3);
    let mut world = World::new(tmp.path(), n);
    for step in 0..steps {
        world.clock.boot_ms += 50;
        world.clock.wall_ms += 50;
        let client = rng.usize(world.clients.len());
        let action = rng.usize(9);
        let path = format!("f{step}.txt");
        world.steps.push(format!("step {step} client {client} action {action} {path}"));
        match action {
            0..=2 => {
                let body = format!("seed {seed} step {step} {}\n", rng.next());
                let file = world.clients[client].root.join(&path);
                fs::write(&file, &body).map_err(|e| e.to_string())?;
                if action == 2 {
                    if let Ok(mtime) = fs::metadata(&file).and_then(|m| m.modified()) {
                        let _ = fs::File::options()
                            .write(true)
                            .open(&file)
                            .and_then(|f| f.set_modified(mtime));
                    }
                }
                world.written.push(body);
            }
            3 => {
                let from = world.clients[client].root.join(&path);
                if from.exists() {
                    let to = world.clients[client].root.join(format!("r{step}.txt"));
                    let _ = fs::rename(from, to);
                }
            }
            4 => {
                let _ = fs::remove_file(world.clients[client].root.join(&path));
            }
            5 => {
                let file = world.clients[client].root.join(&path);
                let _ = fs::remove_file(&file);
                let _ = fs::create_dir(&file);
            }
            6 => {
                let _ = fs::create_dir(world.clients[client].root.join(format!("d{step}")));
            }
            7 => {
                #[cfg(unix)]
                {
                    let _ = std::os::unix::fs::symlink(
                        "f0.txt",
                        world.clients[client].root.join(format!("l{step}")),
                    );
                }
            }
            _ => {
                let file = world.clients[client].root.join(&path);
                if file.is_file() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o755));
                    }
                }
            }
        }
        let fault = rng.usize(8);
        match fault {
            0 => world.pass(client, true),
            1 => {
                world.clients[client].paused = true;
            }
            2 => {
                world.clients[client].paused = false;
                world.pass(client, false);
            }
            3 => {
                world.clock.wall_ms += 5_000;
                world.pass(client, false);
            }
            4 => {
                // A rebuilt hub: the folders and what it remembered about them.
                let _ = fs::remove_dir_all(&world.hub_root);
                fs::create_dir_all(&world.hub_root).unwrap();
                let _ = fs::remove_dir_all(&world.store.state_dir);
                world.head = 0;
                world.id = format!("hub-{seed}-{step}");
                world.pass(client, false);
            }
            _ => world.pass(client, false),
        }
        if rng.usize(3) == 0 {
            let other = rng.usize(world.clients.len());
            world.pass(other, false);
        }
    }
    for _ in 0..6 {
        for i in 0..world.clients.len() {
            world.clients[i].paused = false;
            world.pass(i, false);
        }
    }
    check(&world, seed)
}

fn check(world: &World, seed: u64) -> Result<(), String> {
    let mut seen = String::new();
    let mut maps = Vec::new();
    maps.push(bodies(&world.store.folder("tony/sync")));
    for client in &world.clients {
        maps.push(bodies(&client.root));
        seen.push_str(&read_tree(&client.root.join("_conflicts_")));
        seen.push_str(&read_tree(&client.root));
    }
    seen.push_str(&read_tree(&world.store.folder("tony/sync")));
    for body in &world.written {
        if !seen.contains(body.trim()) {
            let mut dump = String::new();
            for (label, root) in std::iter::once(("hub".to_string(), world.store.folder("tony/sync")))
                .chain(world.clients.iter().enumerate().map(|(i, c)| (format!("c{i}"), c.root.clone())))
            {
                let path = root.join("f0.txt");
                let _ = writeln!(
                    dump,
                    "{label} f0 exists={} symlink={} dir={} content={:?} link={:?}",
                    path.exists(),
                    path.is_symlink(),
                    path.is_dir(),
                    fs::read(&path).ok(),
                    fs::read_link(&path).ok()
                );
            }
            return Err(format!(
                "seed {seed} lost {body:?}\n{dump}steps:\n{}",
                world.steps.join("\n")
            ));
        }
    }
    let hub = maps[0].clone();
    for (i, map) in maps.iter().enumerate().skip(1) {
        if map != &hub {
            let only_hub: Vec<_> = hub.keys().filter(|k| !map.contains_key(*k)).cloned().collect();
            let only_client: Vec<_> = map.keys().filter(|k| !hub.contains_key(*k)).cloned().collect();
            let differ: Vec<_> = hub
                .iter()
                .filter(|(k, v)| map.get(*k).is_some_and(|other| other != *v))
                .map(|(k, _)| k.clone())
                .collect();
            return Err(format!(
                "seed {seed} client {} diverged only_hub={only_hub:?} only_client={only_client:?} differ={differ:?}\nsteps:\n{}",
                i - 1,
                world.steps.join("\n")
            ));
        }
    }
    Ok(())
}

fn bodies(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    collect(root, root, &mut out);
    out
}

fn collect(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == ".sinkd" || name == "_conflicts_" {
            continue;
        }
        if path.is_dir() && !path.is_symlink() {
            collect(root, &path, out);
            continue;
        }
        if let Ok(rel) = path.strip_prefix(root) {
            if let Ok(bytes) = fs::read(&path) {
                out.insert(rel.to_string_lossy().into_owned(), bytes);
            } else if path.is_symlink() {
                out.insert(
                    rel.to_string_lossy().into_owned(),
                    fs::read_link(&path).map_or_default(|t| {
                        t.to_string_lossy().into_owned().into_bytes()
                    }),
                );
            }
        }
    }
}

fn read_tree(root: &Path) -> String {
    let mut out = String::new();
    for bytes in bodies(root).into_values() {
        out.push_str(&String::from_utf8_lossy(&bytes));
        out.push('\n');
    }
    out
}

#[test]
fn one_write_lands_on_hub() {
    let tmp = tempfile::tempdir().unwrap();
    let mut world = World::new(tmp.path(), 2);
    fs::write(world.clients[0].root.join("f0.txt"), b"hello\n").unwrap();
    world.pass(0, false);
    let hub = world.store.folder("tony/sync").join("f0.txt");
    assert_eq!(fs::read(&hub).unwrap(), b"hello\n", "steps {:?}", world.steps);
    world.pass(1, false);
    assert_eq!(
        fs::read(world.clients[1].root.join("f0.txt")).unwrap(),
        b"hello\n"
    );
}

#[test]
fn fixed_seeds_converge() {
    let seeds = match std::env::var("SINKD_SIM_SEEDS") {
        Ok(text) if std::env::var("SINKD_SIM_RANDOM").ok().as_deref() == Some("1") => {
            let count = text.parse::<u64>().unwrap_or(1000);
            let mut rng = Rng::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64),
            );
            (0..count).map(|_| rng.next()).collect()
        }
        Ok(text) => text
            .split(',')
            .filter_map(|part| part.parse().ok())
            .collect::<Vec<u64>>(),
        Err(_) => vec![1, 2, 3, 7, 11, 42],
    };
    let steps = std::env::var("SINKD_SIM_STEPS")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(24);
    for seed in seeds {
        if let Err(err) = run_seed(seed, steps) {
            panic!("{err}");
        }
    }
}
