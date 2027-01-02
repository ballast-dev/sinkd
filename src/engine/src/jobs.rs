//! Safe `libreflect` jobs.
//!
//! Each job owns its ignore `Rules` and hands them to libreflect as the filter's
//! `user` pointer. Filters are job-local, so jobs run concurrently without a lock.
//! On SEND the filter skips transfer; on RECEIVE it protects local ignored paths
//! from `delete`.

use std::ffi::{c_char, c_void, CStr, CString};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use sinkd_core::{Root, Rules};

use crate::bind as sys;

const OK: i32 = sys::reflect_code_REFLECT_OK.cast_signed();
const IDLE: i32 = sys::reflect_code_REFLECT_JOB_IDLE.cast_signed();
const RUNNING: i32 = sys::reflect_code_REFLECT_JOB_RUNNING.cast_signed();
const DEL_LIMIT: i32 = sys::reflect_code_REFLECT_ERR_DEL_LIMIT.cast_signed();
const VANISHED: i32 = sys::reflect_code_REFLECT_ERR_VANISHED.cast_signed();

// The filter runs on several libreflect threads at once.
const _: () = {
    const fn sync<T: Send + Sync>() {}
    sync::<Rules>();
};

static INIT: OnceLock<Result<(), String>> = OnceLock::new();

fn ensure_init() -> Result<(), String> {
    INIT.get_or_init(|| {
        let result = unsafe { sys::reflect_lib_init() };
        if code_of(result.code) == OK {
            Ok(())
        } else {
            Err(format!(
                "reflect_lib_init {} {}",
                code_of(result.code),
                message_of(&result)
            ))
        }
    })
    .clone()
}

fn code_of(code: sys::reflect_code) -> i32 {
    code.cast_signed()
}

fn message_of(result: &sys::reflect_result) -> String {
    if result.message.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(result.message) }
        .to_string_lossy()
        .into_owned()
}

fn explain(result: &sys::reflect_result, allowed: &[i32]) -> Result<(), String> {
    let code = code_of(result.code);
    if allowed.contains(&code) {
        return Ok(());
    }
    if code == DEL_LIMIT {
        return Err(format!(
            "reflect: delete limit reached: {}",
            message_of(result)
        ));
    }
    Err(format!("reflect {code}: {}", message_of(result)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub files: i32,
    pub bytes: i64,
    pub deleted: i32,
    /// Something disappeared from the source during the run. The rest was copied.
    pub vanished: bool,
}

fn stats_of(result: &sys::reflect_result) -> Stats {
    if result.stats.is_null() {
        return Stats {
            files: 0,
            bytes: 0,
            deleted: 0,
            vanished: code_of(result.code) == VANISHED,
        };
    }
    let stats = unsafe { &*result.stats };
    Stats {
        files: stats.xferred_files,
        bytes: stats.total_transferred_size,
        deleted: stats.deleted_files,
        vanished: code_of(result.code) == VANISHED,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Opts {
    pub delete: bool,
    pub update_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferSide {
    /// This process reads the tree and writes the protocol.
    Send,
    /// This process reads the protocol and writes the tree.
    Receive,
}

extern "C" fn on_progress(user: *mut c_void, bytes: u64, total: u64) {
    if user.is_null() {
        return;
    }
    let cb = unsafe { &*(user as *const Box<dyn Fn(u64, u64) + Send + Sync>) };
    cb(bytes, total);
}

extern "C" fn on_allow(user: *mut c_void, path: *const c_char, is_dir: i32) -> i32 {
    if path.is_null() || user.is_null() {
        return 1;
    }
    let text = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    let rel = text.trim_start_matches('/');
    if rel.is_empty() {
        return 1;
    }
    if rel.contains(".sinkd-conflict-") || rel == ".sinkd" || rel.starts_with(".sinkd/") {
        return 0;
    }
    let allow = unsafe { &*(user as *const PathAllow) };
    let rel = rel.strip_suffix(".reflect-part").unwrap_or(rel);
    if allow.paths.contains(rel) {
        return 1;
    }
    if is_dir != 0 {
        return i32::from(
            allow
                .paths
                .iter()
                .any(|path| path.starts_with(&format!("{rel}/"))),
        );
    }
    0
}

extern "C" fn on_filter(user: *mut c_void, path: *const c_char, is_dir: i32) -> i32 {
    if path.is_null() {
        return 1;
    }
    let text = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    let rel = text.trim_start_matches('/');
    if rel.contains(".sinkd-conflict-") {
        return 0;
    }
    if user.is_null() {
        return 1;
    }
    let rules = unsafe { &*(user as *const Rules) };
    // libreflect never descends an excluded directory, so one a later `!` reaches into must stay.
    let keep = if is_dir != 0 {
        rules.descend(rel)
    } else {
        !rules.ignored(rel, false)
    };
    i32::from(keep)
}

pub struct Job {
    raw: sys::reflect_job,
    // Held so the C strings and the filter's rules outlive reflect_job_cleanup.
    #[allow(dead_code)]
    kept: Vec<CString>,
    rules: Box<Rules>,
    allow: Option<Box<PathAllow>>,
    // The progress callback's pointer stays valid because this Box is not moved after it is armed.
    progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
    ready: bool,
}

struct PathAllow {
    paths: std::collections::BTreeSet<String>,
}

impl Job {
    fn blank(rules: Rules) -> Self {
        Self {
            raw: sys::reflect_job { words: [0; 8] },
            kept: Vec::new(),
            rules: Box::new(rules),
            allow: None,
            progress: None,
            ready: false,
        }
    }

    fn opts(options: Opts) -> sys::reflect_opts {
        let mut opts = unsafe { sys::reflect_default_opts() };
        opts.run.delete_mode = i32::from(options.delete);
        opts.run.update_only = i32::from(options.update_only);
        opts.tree.recurse = sys::reflect_recurse_REFLECT_RECURSE_ON;
        // Socket jobs use sinkd Rules. libreflect must not apply .gitignore itself.
        opts.filters.honor_gitignore = 0;
        opts
    }

    fn arm_callbacks(&mut self) -> Result<(), String> {
        let user = std::ptr::from_ref::<Rules>(&self.rules)
            .cast_mut()
            .cast::<c_void>();
        explain(
            &unsafe { sys::reflect_job_set_filter(&raw mut self.raw, Some(on_filter), user) },
            &[OK, IDLE, RUNNING],
        )
    }

    /// Fail the job rather than write through a link found at the destination.
    fn guard_dest(&mut self) -> Result<(), String> {
        explain(
            &unsafe { sys::reflect_job_set_dest_guard(&raw mut self.raw, 1) },
            &[OK, IDLE],
        )
    }

    fn allow_paths(&mut self, paths: &[String]) -> Result<(), String> {
        let mut set = std::collections::BTreeSet::new();
        for path in paths {
            set.insert(path.trim_matches('/').to_string());
            let mut prefix = String::new();
            for part in path.split('/') {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                set.insert(prefix.clone());
            }
        }
        self.allow = Some(Box::new(PathAllow { paths: set }));
        let user = std::ptr::from_ref(self.allow.as_ref().unwrap().as_ref())
            .cast_mut()
            .cast::<c_void>();
        explain(
            &unsafe { sys::reflect_job_set_filter(&raw mut self.raw, Some(on_allow), user) },
            &[OK, IDLE, RUNNING],
        )
    }

    /// `sources` are local trees. A directory gets a trailing slash so its contents land in `dest`.
    #[cfg(test)]
    pub fn open_paths(
        options: Opts,
        sources: &[impl AsRef<Path>],
        dest: &Path,
        rules: Rules,
    ) -> Result<Self, String> {
        ensure_init()?;
        let mut job = Self::blank(rules);
        let src = c_sources(sources)?;
        let dst = CString::new(dest.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let ptrs: Vec<*const c_char> = src.iter().map(|s| s.as_ptr()).collect();
        let opts = Self::opts(options);
        let result = unsafe {
            sys::reflect_job_init(
                &raw mut job.raw,
                &raw const opts,
                ptrs.as_ptr(),
                ptrs.len(),
                dst.as_ptr(),
            )
        };
        explain(&result, &[IDLE])?;
        job.kept = src;
        job.kept.push(dst);
        job.ready = true;
        job.arm_callbacks()?;
        job.guard_dest()?;
        Ok(job)
    }

    pub fn open_fd(
        options: Opts,
        side: TransferSide,
        dir: &Path,
        in_fd: i32,
        out_fd: i32,
        rules: Rules,
    ) -> Result<Self, String> {
        ensure_init()?;
        let mut job = Self::blank(rules);
        let mut opts = Self::opts(options);
        let result = match side {
            TransferSide::Send => {
                let src = c_sources(std::slice::from_ref(&dir))?;
                let ptrs: Vec<*const c_char> = src.iter().map(|s| s.as_ptr()).collect();
                let result = unsafe {
                    sys::reflect_job_init_fd(
                        &raw mut job.raw,
                        &raw const opts,
                        sys::reflect_fd_role_REFLECT_FD_SEND,
                        ptrs.as_ptr(),
                        ptrs.len(),
                        std::ptr::null(),
                        in_fd,
                        out_fd,
                    )
                };
                job.kept = src;
                result
            }
            TransferSide::Receive => {
                let dst =
                    CString::new(dir.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
                let partial = dir
                    .parent()
                    .unwrap_or(dir)
                    .join("partial");
                std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
                // Partial files must not be redirected out through a planted link.
                if std::fs::symlink_metadata(&partial).map_err(|e| e.to_string())?.is_symlink() {
                    return Err(format!("{} is a link", partial.display()));
                }
                let partial_c =
                    CString::new(partial.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
                opts.run.keep_partial = 1;
                opts.run.partial_dir = partial_c.as_ptr();
                let result = unsafe {
                    sys::reflect_job_init_fd(
                        &raw mut job.raw,
                        &raw const opts,
                        sys::reflect_fd_role_REFLECT_FD_RECEIVE,
                        std::ptr::null(),
                        0,
                        dst.as_ptr(),
                        in_fd,
                        out_fd,
                    )
                };
                job.kept.push(dst);
                job.kept.push(partial_c);
                result
            }
        };
        explain(&result, &[IDLE])?;
        job.ready = true;
        job.arm_callbacks()?;
        if matches!(side, Side::Receive) {
            job.guard_dest()?;
        }
        Ok(job)
    }

    /// `reflect_job_set_progress`. The callback may run on a library thread.
    pub fn on_progress(&mut self, cb: Box<dyn Fn(u64, u64) + Send + Sync>) -> Result<(), String> {
        self.progress = Some(cb);
        let user = std::ptr::from_ref(self.progress.as_ref().unwrap())
            .cast_mut()
            .cast();
        explain(
            &unsafe { sys::reflect_job_set_progress(&raw mut self.raw, Some(on_progress), user) },
            &[OK, IDLE, RUNNING],
        )
    }

    pub fn run(&mut self) -> Result<Stats, String> {
        let result = unsafe { sys::reflect_job_run(&raw mut self.raw) };
        explain(&result, &[OK, VANISHED])?;
        Ok(stats_of(&result))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.ready {
            unsafe { sys::reflect_job_cleanup(&raw mut self.raw) };
        }
    }
}

fn c_sources(sources: &[impl AsRef<Path>]) -> Result<Vec<CString>, String> {
    sources
        .iter()
        .map(|path| {
            let path = path.as_ref();
            let mut text = path.to_string_lossy().into_owned();
            if path.is_dir() && !text.ends_with('/') {
                text.push('/');
            }
            CString::new(text).map_err(|e| e.to_string())
        })
        .collect()
}

#[cfg(test)]
pub fn sync_paths(
    options: Opts,
    sources: &[impl AsRef<Path>],
    dest: &Path,
    rules: Rules,
) -> Result<Stats, String> {
    Job::open_paths(options, sources, dest, rules)?.run()
}

/// Cooperative cancel for one socket job. Safe to call from another thread.
#[derive(Clone, Default)]
pub struct Cancel {
    flag: Arc<AtomicBool>,
    job: Arc<AtomicUsize>,
    lock: Arc<Mutex<()>>,
}

impl Cancel {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        let _guard = self.lock.lock().ok();
        let ptr = self.job.load(Ordering::SeqCst);
        if ptr != 0 {
            unsafe {
                let _ = sys::reflect_job_cancel(ptr as *mut sys::reflect_job);
            }
        }
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    fn attach(&self, job: &mut Job) {
        let _guard = self.lock.lock().ok();
        self.job
            .store(std::ptr::from_mut(&mut job.raw) as usize, Ordering::SeqCst);
        if self.flag.load(Ordering::SeqCst) {
            unsafe {
                let _ = sys::reflect_job_cancel(&raw mut job.raw);
            }
        }
    }

    fn detach(&self) {
        let _guard = self.lock.lock().ok();
        self.job.store(0, Ordering::SeqCst);
    }
}

#[cfg(test)]
pub fn sync_socket(
    socket: &std::net::TcpStream,
    side: TransferSide,
    dir: &Path,
    options: Opts,
    rules: Rules,
    progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
) -> Result<Stats, String> {
    sync_socket_keyed(
        socket, side, dir, options, rules, progress, None, None, false,
    )
}

/// Seal the socket with AEGIS when `key` is set. `from_server` is true on the hub.
#[allow(clippy::too_many_arguments)]
pub fn sync_socket_keyed(
    socket: &std::net::TcpStream,
    side: TransferSide,
    dir: &Path,
    options: Opts,
    rules: Rules,
    progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
    cancel: Option<&Cancel>,
    key: Option<[u8; 16]>,
    from_server: bool,
) -> Result<Stats, String> {
    sync_socket_paths(
        socket, side, dir, options, rules, &[], progress, cancel, key, from_server,
    )
}

/// Remove what an earlier, unfinished receive left in the way of `path`: a link
/// at it or above it, or a file where a folder is needed.
fn clear_way(dest: &Root, path: &Path) -> std::io::Result<()> {
    let parents: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .filter(|parent| !parent.as_os_str().is_empty())
        .collect();
    for parent in parents.into_iter().rev() {
        match dest.metadata(parent) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return dest.remove_file(parent),
            Err(_) => return Ok(()),
        }
    }
    match dest.metadata(path) {
        Ok(meta) if meta.is_symlink() => dest.remove_file(path),
        _ => Ok(()),
    }
}

/// Make staging ready for a receive of `paths`, and copy each live file into it
/// so the transfer can delta against it. Files larger than 64 MiB are left for a
/// full transfer.
pub fn seed_delta(live: &Path, dest: &Path, paths: &[String]) -> Result<(), String> {
    const MAX: u64 = 64 * 1024 * 1024;
    let dest = Root::open(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    for path in paths {
        clear_way(&dest, Path::new(path)).map_err(|e| format!("{path}: {e}"))?;
    }
    let Ok(live) = Root::open(live) else {
        return Ok(());
    };
    for path in paths {
        let Ok(meta) = live.metadata(path) else {
            continue;
        };
        if !meta.is_file() || meta.size > MAX || dest.metadata(path).is_ok() {
            continue;
        }
        let copy = || -> std::io::Result<()> {
            if let Some(parent) = Path::new(path).parent() {
                dest.create_dir_all(parent)?;
            }
            let mut source = live.open_file(path)?;
            let mut target = dest.create_file(path)?;
            std::io::copy(&mut source, &mut target)?;
            target.set_permissions(source.metadata()?.permissions())
        };
        copy().map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(())
}

/// Transfer only `paths` when the list is non-empty. Empty means the whole tree.
#[allow(clippy::too_many_arguments)]
pub fn sync_socket_paths(
    socket: &std::net::TcpStream,
    side: TransferSide,
    dir: &Path,
    options: Opts,
    rules: Rules,
    paths: &[String],
    progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
    cancel: Option<&Cancel>,
    key: Option<[u8; 16]>,
    from_server: bool,
) -> Result<Stats, String> {
    let seal = match key {
        Some(key) => Some(Seal::open(socket, key, from_server)?),
        None => None,
    };
    let (in_fd, out_fd, close_out) = if let Some(seal) = &seal {
        (seal.plain_in, seal.plain_out, false)
    } else {
        let in_fd = socket.as_raw_fd();
        let out_fd = unsafe { libc::dup(in_fd) };
        if out_fd < 0 {
            return Err(format!("dup failed: {}", std::io::Error::last_os_error()));
        }
        (in_fd, out_fd, true)
    };
    let result = (|| {
        let mut job = Job::open_fd(options, side, dir, in_fd, out_fd, rules)?;
        if !paths.is_empty() {
            job.allow_paths(paths)?;
        }
        if let Some(progress) = progress {
            job.on_progress(progress)?;
        }
        if let Some(cancel) = cancel {
            cancel.attach(&mut job);
        }
        let ran = job.run();
        if let Some(cancel) = cancel {
            cancel.detach();
        }
        ran
    })();
    if close_out {
        unsafe { libc::close(out_fd) };
    }
    drop(seal);
    result
}

struct Seal {
    raw: sys::reflect_aegis,
    plain_in: i32,
    plain_out: i32,
}

impl Seal {
    fn open(
        socket: &std::net::TcpStream,
        key: [u8; 16],
        from_server: bool,
    ) -> Result<Self, String> {
        ensure_init()?;
        let mut raw = sys::reflect_aegis { words: [0; 8] };
        let mut plain_in = -1;
        let mut plain_out = -1;
        let result = unsafe {
            sys::reflect_aegis_open(
                &raw mut raw,
                socket.as_raw_fd(),
                key.as_ptr(),
                i32::from(from_server),
                &raw mut plain_in,
                &raw mut plain_out,
            )
        };
        explain(&result, &[OK])?;
        Ok(Self {
            raw,
            plain_in,
            plain_out,
        })
    }
}

impl Drop for Seal {
    fn drop(&mut self) {
        unsafe { sys::reflect_aegis_close(&raw mut self.raw) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn seed_delta_does_not_write_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (live, stage, outside) = (
            tmp.path().join("live"),
            tmp.path().join("stage"),
            tmp.path().join("outside"),
        );
        std::fs::create_dir_all(live.join("door")).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(live.join("door/new"), b"n").unwrap();
        std::os::unix::fs::symlink(&outside, stage.join("door")).unwrap();
        let _ = super::seed_delta(&live, &stage, &["door/new".into()]);
        assert!(!outside.join("new").exists());
    }

    #[test]
    fn receive_refuses_a_linked_partial_folder() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("stage")).unwrap();
        std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("outside"), tmp.path().join("partial")).unwrap();
        let job = super::Job::open_fd(
            super::Opts::default(),
            super::Side::Receive,
            &tmp.path().join("stage"),
            0,
            1,
            super::Rules::default(),
        );
        assert!(job.is_err());
    }

    use std::fs;
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::thread;

    use super::*;

    fn rules(root: &Path, lines: &[&str]) -> Rules {
        let lines: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        Rules::load(root, &lines)
    }

    fn write(path: PathBuf, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// Sender pushes `src` into `dst` over loopback TCP, both jobs in this process.
    fn fd_sync(
        src: &Path,
        dst: &Path,
        send_rules: Rules,
        recv_rules: Rules,
        delete: bool,
    ) -> (Stats, Stats) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let opts = Opts {
            delete,
            update_only: false,
        };
        let dst = dst.to_path_buf();
        let recv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            sync_socket(&sock, TransferSide::Receive, &dst, opts, recv_rules, None)
        });
        let sock = TcpStream::connect(addr).unwrap();
        let sent = sync_socket(&sock, TransferSide::Send, src, opts, send_rules, None).expect("send");
        drop(sock);
        let got = recv.join().unwrap().expect("receive");
        (sent, got)
    }

    #[test]
    #[ignore = "loopback encryption cost; run with --ignored --nocapture"]
    fn bench_seal_loopback() {
        let tmp = tempfile::tempdir().unwrap();
        let big = tmp.path().join("big");
        fs::create_dir(&big).unwrap();
        fs::write(big.join("blob.bin"), vec![7u8; 32 * 1024 * 1024]).unwrap();
        let many = tmp.path().join("many");
        fs::create_dir(&many).unwrap();
        for i in 0..500 {
            fs::write(many.join(format!("f{i}.txt")), format!("file {i}\n")).unwrap();
        }
        for (label, src) in [("32MiB", big.as_path()), ("500 files", many.as_path())] {
            let plain = time_sync(src, None);
            let sealed = time_sync(src, Some([3u8; 16]));
            let pct = if plain > 0.0 {
                ((sealed - plain) / plain) * 100.0
            } else {
                0.0
            };
            println!("{label}: plain {plain:.3}s sealed {sealed:.3}s ({pct:.1}% )");
        }
    }

    fn time_sync(src: &Path, key: Option<[u8; 16]>) -> f64 {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("out");
        fs::create_dir(&dst).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let opts = Opts::default();
        let recv_dst = dst.clone();
        let recv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            sync_socket_keyed(
                &sock,
                TransferSide::Receive,
                &recv_dst,
                opts,
                Rules::default(),
                None,
                None,
                key,
                true,
            )
        });
        let start = std::time::Instant::now();
        let sock = TcpStream::connect(addr).unwrap();
        sync_socket_keyed(
            &sock,
            TransferSide::Send,
            src,
            opts,
            Rules::default(),
            None,
            None,
            key,
            false,
        )
        .expect("send");
        drop(sock);
        recv.join().unwrap().expect("receive");
        start.elapsed().as_secs_f64()
    }

    #[test]
    fn sealed_fd_send_one_file() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("note.txt");
        fs::write(&src, "secret-bytes").unwrap();
        let dst = tmp.path().join("out");
        fs::create_dir(&dst).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let opts = Opts::default();
        let recv_dst = dst.clone();
        let key = [9u8; 16];
        let recv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            sync_socket_keyed(
                &sock,
                TransferSide::Receive,
                &recv_dst,
                opts,
                Rules::default(),
                None,
                None,
                Some(key),
                true,
            )
        });
        let sock = TcpStream::connect(addr).unwrap();
        sync_socket_keyed(
            &sock,
            TransferSide::Send,
            &src,
            opts,
            Rules::default(),
            None,
            None,
            Some(key),
            false,
        )
        .expect("send");
        drop(sock);
        recv.join().unwrap().expect("receive");
        assert_eq!(
            fs::read_to_string(dst.join("note.txt")).unwrap(),
            "secret-bytes"
        );
    }

    #[test]
    fn fd_send_one_file() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("note.txt");
        fs::write(&src, "abc").unwrap();
        let dst = tmp.path().join("out");
        fs::create_dir(&dst).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let opts = Opts::default();
        let recv_dst = dst.clone();
        let recv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            sync_socket(
                &sock,
                TransferSide::Receive,
                &recv_dst,
                opts,
                Rules::default(),
                None,
            )
        });
        let sock = TcpStream::connect(addr).unwrap();
        // shortcut: libreflect 0.2.5 never calls this on an fd job. The hook is still armed.
        sync_socket(
            &sock,
            TransferSide::Send,
            &src,
            opts,
            Rules::default(),
            Some(Box::new(|_bytes, _total| {})),
        )
        .expect("send");
        drop(sock);
        recv.join().unwrap().expect("receive");
        assert_eq!(fs::read(dst.join("note.txt")).unwrap(), b"abc");
    }

    #[test]
    fn local_mirror_copies_file() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        write(src.join("a.txt"), "hi");
        fs::create_dir_all(&dst).unwrap();
        let stats = sync_paths(
            Opts {
                delete: true,
                ..Opts::default()
            },
            &[&src],
            &dst,
            Rules::default(),
        )
        .unwrap();
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"hi");
        assert!(stats.files >= 1);
    }

    #[test]
    fn local_delete_protects_ignored_dest() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        write(src.join("keep.txt"), "k");
        write(src.join("build/y"), "y");
        write(dst.join("gone.txt"), "g");
        write(dst.join("build/x"), "x");
        let rules = rules(&src, &["build/"]);
        let stats = sync_paths(
            Opts {
                delete: true,
                ..Opts::default()
            },
            &[&src],
            &dst,
            rules,
        )
        .unwrap();
        assert!(dst.join("keep.txt").exists());
        assert!(!dst.join("gone.txt").exists(), "dest-only file not deleted");
        assert!(
            dst.join("build/x").exists(),
            "ignored dest file was deleted"
        );
        assert!(!dst.join("build/y").exists(), "ignored src file was sent");
        assert!(stats.deleted >= 1);
    }

    #[test]
    fn fd_pair_delete_in_one_process() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        write(src.join("sub/b.txt"), "stay");
        write(src.join("node_modules/pkg.js"), "skip");
        write(dst.join("a.txt"), "gone");
        write(dst.join("sub/b.txt"), "old");
        write(dst.join("node_modules/local.js"), "mine");
        let (_, got) = fd_sync(
            &src,
            &dst,
            rules(&src, &["node_modules/"]),
            rules(&dst, &["node_modules/"]),
            true,
        );
        assert!(!dst.join("a.txt").exists(), "fd receiver did not delete");
        assert_eq!(fs::read_to_string(dst.join("sub/b.txt")).unwrap(), "stay");
        assert!(
            dst.join("node_modules/local.js").exists(),
            "receiver ignored file was deleted"
        );
        assert!(
            !dst.join("node_modules/pkg.js").exists(),
            "sender ignored file was sent"
        );
        assert!(got.deleted >= 1, "deleted stat: {got:?}");
    }

    #[test]
    fn negation_reincludes_child() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        write(src.join("something/thing/a.txt"), "a");
        write(src.join("something/other/b.txt"), "b");
        write(src.join("top.txt"), "t");
        write(dst.join("something/local.txt"), "mine");
        write(dst.join("something/thing/stale.txt"), "old");
        let rules = rules(&src, &["something/", "!something/thing/"]);
        sync_paths(
            Opts {
                delete: true,
                ..Opts::default()
            },
            &[&src],
            &dst,
            rules,
        )
        .unwrap();
        assert!(dst.join("top.txt").exists());
        assert!(
            dst.join("something/local.txt").exists(),
            "ignored dest file under descended dir deleted"
        );
        assert!(
            !dst.join("something/thing/stale.txt").exists(),
            "re-included stale file kept"
        );
        assert!(
            dst.join("something/thing/a.txt").exists(),
            "re-included child missing"
        );
        assert!(
            !dst.join("something/other/b.txt").exists(),
            "excluded sibling sent"
        );
    }

    #[test]
    fn concurrent_jobs_keep_own_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().to_path_buf();
        let runs: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|skip| {
                let base = base.clone();
                thread::spawn(move || {
                    let src = base.join(format!("src-{skip}"));
                    let dst = base.join(format!("dst-{skip}"));
                    for dir in ["a", "b"] {
                        for i in 0..50 {
                            write(src.join(format!("{dir}/f{i}.txt")), "x");
                        }
                    }
                    fs::create_dir_all(&dst).unwrap();
                    let pat = format!("{skip}/");
                    fd_sync(&src, &dst, rules(&src, &[&pat]), rules(&dst, &[&pat]), true);
                    (skip, dst)
                })
            })
            .collect();
        for run in runs {
            let (skip, dst) = run.join().unwrap();
            let kept = if skip == "a" { "b" } else { "a" };
            assert!(!dst.join(skip).exists(), "{skip}/ leaked into its own job");
            for i in 0..50 {
                assert!(
                    dst.join(format!("{kept}/f{i}.txt")).exists(),
                    "{kept}/f{i} missing in job {skip}"
                );
            }
        }
    }

    /// Copies `from` to `to`, swapping `find` for the same number of bytes.
    fn relay(mut from: TcpStream, mut to: TcpStream, find: &[u8], put: &[u8]) -> usize {
        use std::io::{Read, Write};
        let mut held = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        let mut swapped = 0;
        while let Ok(n @ 1..) = from.read(&mut buf) {
            held.extend_from_slice(&buf[..n]);
            while let Some(at) = held.windows(find.len()).position(|w| w == find) {
                held[at..at + find.len()].copy_from_slice(put);
                swapped += 1;
            }
            let partial = (1..find.len())
                .rev()
                .find(|&len| held.ends_with(&find[..len]))
                .unwrap_or(0);
            if to.write_all(&held[..held.len() - partial]).is_err() {
                break;
            }
            held.drain(..held.len() - partial);
        }
        let _ = to.shutdown(std::net::Shutdown::Write);
        swapped
    }

    #[test]
    fn receive_keeps_names_inside_the_destination() {
        const SENT: &str = "___outside";
        const NAMED: &str = "../outside";
        // The hub and the client both receive through `sync_socket_paths`.
        for listed in [Vec::new(), vec![SENT.to_string()]] {
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("src");
            let dst = tmp.path().join("hub/stage");
            write(src.join(SENT), "body");
            fs::create_dir_all(&dst).unwrap();

            let receiver = TcpListener::bind("127.0.0.1:0").unwrap();
            let middle = TcpListener::bind("127.0.0.1:0").unwrap();
            let receiver_addr = receiver.local_addr().unwrap();
            let middle_addr = middle.local_addr().unwrap();
            let recv_dst = dst.clone();
            let paths = listed.clone();
            let recv = thread::spawn(move || {
                let (sock, _) = receiver.accept().unwrap();
                sync_socket_paths(
                    &sock,
                    Side::Receive,
                    &recv_dst,
                    Opts::default(),
                    Rules::default(),
                    &paths,
                    None,
                    None,
                    None,
                    true,
                )
            });
            let proxy = thread::spawn(move || {
                let (near, _) = middle.accept().unwrap();
                let far = TcpStream::connect(receiver_addr).unwrap();
                let (near_back, far_back) =
                    (near.try_clone().unwrap(), far.try_clone().unwrap());
                let back = thread::spawn(move || {
                    relay(far_back, near_back, NAMED.as_bytes(), SENT.as_bytes())
                });
                let swapped = relay(near, far, SENT.as_bytes(), NAMED.as_bytes());
                back.join().unwrap();
                swapped
            });
            let sock = TcpStream::connect(middle_addr).unwrap();
            let _ = sync_socket(
                &sock,
                Side::Send,
                &src,
                Opts::default(),
                Rules::default(),
                None,
            );
            drop(sock);
            let got = recv.join().unwrap();
            assert!(proxy.join().unwrap() > 0, "the name was never rewritten");
            assert!(
                !tmp.path().join("hub/outside").exists(),
                "written outside the destination, listed={listed:?}: {got:?}"
            );
            assert!(got.is_err(), "listed={listed:?}: {got:?}");
        }
    }

    /// A staging folder where `door` was left as a link out of it, and a source
    /// where `door` is a folder.
    fn doored(tmp: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let (src, stage, outside) = (tmp.join("src"), tmp.join("stage"), tmp.join("outside"));
        write(src.join("door/new"), "n");
        fs::create_dir_all(&stage).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, stage.join("door")).unwrap();
        (src, stage, outside)
    }

    fn try_receive(src: &Path, dst: &Path) -> Result<Stats, String> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let dst = dst.to_path_buf();
        let recv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            sync_socket(&sock, Side::Receive, &dst, Opts::default(), Rules::default(), None)
        });
        let sock = TcpStream::connect(addr).unwrap();
        let _ = sync_socket(&sock, Side::Send, src, Opts::default(), Rules::default(), None);
        drop(sock);
        recv.join().unwrap()
    }

    #[test]
    fn receive_does_not_write_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, stage, outside) = doored(tmp.path());
        let got = try_receive(&src, &stage);
        assert!(!outside.join("new").exists(), "{got:?}");
        assert!(got.is_err(), "{got:?}");
    }

    #[test]
    fn local_copy_does_not_write_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst, outside) = doored(tmp.path());
        let got = sync_paths(Opts::default(), &[&src], &dst, Rules::default());
        assert!(!outside.join("new").exists(), "{got:?}");
        assert!(got.is_err(), "{got:?}");
    }

    #[test]
    fn a_link_left_in_staging_does_not_fail_the_next_receive() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, stage, outside) = doored(tmp.path());
        seed_delta(&src, &stage, &["door/new".into()]).unwrap();
        try_receive(&src, &stage).unwrap();
        assert!(!outside.join("new").exists());
        assert_eq!(fs::read_to_string(stage.join("door/new")).unwrap(), "n");
    }

    /// Passes bytes on, and removes `gone` before the first reply reaches the sender.
    fn send_while_removing(src: &Path, dst: &Path, gone: PathBuf) -> (Result<Stats, String>, Result<Stats, String>) {
        use std::io::{Read, Write};
        let receiver = TcpListener::bind("127.0.0.1:0").unwrap();
        let middle = TcpListener::bind("127.0.0.1:0").unwrap();
        let receiver_addr = receiver.local_addr().unwrap();
        let middle_addr = middle.local_addr().unwrap();
        let dst = dst.to_path_buf();
        let recv = thread::spawn(move || {
            let (sock, _) = receiver.accept().unwrap();
            sync_socket(&sock, Side::Receive, &dst, Opts::default(), Rules::default(), None)
        });
        let proxy = thread::spawn(move || {
            let (mut near, _) = middle.accept().unwrap();
            let mut far = TcpStream::connect(receiver_addr).unwrap();
            let (mut near_back, mut far_back) =
                (near.try_clone().unwrap(), far.try_clone().unwrap());
            let back = thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = far_back.read(&mut buf) {
                    let _ = fs::remove_file(&gone);
                    if near_back.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = near_back.shutdown(std::net::Shutdown::Write);
            });
            let _ = std::io::copy(&mut near, &mut far);
            let _ = far.shutdown(std::net::Shutdown::Write);
            back.join().unwrap();
        });
        let sock = TcpStream::connect(middle_addr).unwrap();
        let sent = sync_socket(&sock, Side::Send, src, Opts::default(), Rules::default(), None);
        drop(sock);
        proxy.join().unwrap();
        (sent, recv.join().unwrap())
    }

    #[test]
    fn a_file_that_vanishes_mid_run_does_not_fail_either_side() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
        write(src.join("gone"), "g");
        write(src.join("kept"), "k");
        fs::create_dir_all(&dst).unwrap();
        let (sent, got) = send_while_removing(&src, &dst, src.join("gone"));
        sent.unwrap();
        got.unwrap();
        assert_eq!(fs::read_to_string(dst.join("kept")).unwrap(), "k");
        assert!(!dst.join("gone").exists());
    }
}
