//! Who owns the sinkd process: a systemd unit, launchd, or this window.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    /// `systemctl --user`. The socket is in `$XDG_RUNTIME_DIR`.
    User,
    /// `sinkd@$USER`. The socket is `/run/sinkd-$USER/sinkd.sock`.
    System,
    Launchd,
    /// Nothing is installed. This window starts `sinkd` itself.
    Direct,
}

impl Manager {
    pub fn tag(self) -> &'static str {
        match self {
            Manager::User | Manager::System => "systemd",
            Manager::Launchd => "launchd",
            Manager::Direct => "",
        }
    }

    pub fn detail(self) -> String {
        match self {
            Manager::User => "User service sinkd. Log: journalctl --user -u sinkd".into(),
            Manager::System => {
                let user = user();
                format!(
                    "System service sinkd@{user}. Stopping asks for your password. Log: journalctl -u sinkd@{user}"
                )
            }
            Manager::Launchd => "launchd job dev.ballast.sinkd".into(),
            Manager::Direct => {
                "Started by this window. It keeps running after the window closes.".into()
            }
        }
    }
}

pub fn detect() -> Manager {
    if unit_present(&["--user", "is-enabled", "sinkd.service"])
        || unit_present(&["--user", "is-active", "sinkd.service"])
    {
        return Manager::User;
    }
    let unit = format!("sinkd@{}.service", user());
    if unit_present(&["is-enabled", &unit]) || unit_present(&["is-active", &unit]) {
        return Manager::System;
    }
    if cfg!(target_os = "macos") && launchd_loaded() {
        return Manager::Launchd;
    }
    Manager::Direct
}

pub fn running(manager: Manager) -> bool {
    if sockets().any(|path| connected(&path)) {
        return true;
    }
    match manager {
        Manager::User => systemctl_ok(&["--user", "is-active", "--quiet", "sinkd.service"]),
        Manager::System => {
            let unit = format!("sinkd@{}.service", user());
            systemctl_ok(&["is-active", "--quiet", &unit])
        }
        Manager::Launchd | Manager::Direct => false,
    }
}

pub fn set(manager: Manager, on: bool) -> Result<(), String> {
    let verb = if on { "start" } else { "stop" };
    match manager {
        Manager::User => systemctl(&["--user", verb, "sinkd.service"]),
        Manager::System => {
            let unit = format!("sinkd@{}.service", user());
            systemctl(&[verb, &unit]).map_err(|error| {
                format!("{error}. Needs admin rights: sudo systemctl {verb} {unit}")
            })
        }
        Manager::Launchd => {
            if on {
                let id = format!("gui/{}/dev.ballast.sinkd", uid());
                run("launchctl", &["kickstart", &id])
            } else {
                crate::daemon::stop()
            }
        }
        Manager::Direct => {
            if on {
                crate::daemon::start()
            } else {
                crate::daemon::stop()
            }
        }
    }
}

pub fn restart(manager: Manager) -> Result<(), String> {
    match manager {
        Manager::User => systemctl(&["--user", "restart", "sinkd.service"]),
        Manager::System => {
            let unit = format!("sinkd@{}.service", user());
            systemctl(&["restart", &unit]).map_err(|error| {
                format!("{error}. Needs admin rights: sudo systemctl restart {unit}")
            })
        }
        Manager::Launchd | Manager::Direct => {
            // stop() only writes the control socket. start() treats a still-open
            // socket as success, so wait until the old process is actually gone.
            if crate::daemon::running() {
                crate::daemon::stop()?;
                if !wait_running(false) {
                    return Err("sinkd did not stop".into());
                }
            }
            if manager == Manager::Launchd {
                set(manager, true)?;
            } else {
                crate::daemon::start()?;
            }
            if wait_running(true) {
                Ok(())
            } else {
                Err("sinkd did not start".into())
            }
        }
    }
}

fn user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".into())
}

fn uid() -> u32 {
    // Avoid the libc crate. id -u is enough on the machines this runs on.
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn sockets() -> impl Iterator<Item = PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let system = PathBuf::from(format!("/run/sinkd-{}", user())).join("sinkd.sock");
    let temp = std::env::temp_dir().join("sinkd.sock");
    [
        runtime.map(|dir| dir.join("sinkd.sock")),
        Some(system),
        Some(temp),
    ]
    .into_iter()
    .flatten()
}

fn connected(path: &std::path::Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

fn wait_running(want: bool) -> bool {
    for _ in 0..50 {
        if crate::daemon::running() == want {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    crate::daemon::running() == want
}

fn unit_present(args: &[&str]) -> bool {
    let Ok(out) = Command::new("systemctl").args(args).output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    matches!(text, "enabled" | "active" | "activating" | "deactivating")
}

fn systemctl_ok(args: &[&str]) -> bool {
    Command::new("systemctl")
        .args(args)
        .status()
        .is_ok_and(|status| status.success())
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    run("systemctl", args)
}

fn launchd_loaded() -> bool {
    let id = format!("gui/{}/dev.ballast.sinkd", uid());
    Command::new("launchctl")
        .args(["print", &id])
        .status()
        .is_ok_and(|status| status.success())
}

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    if err.is_empty() {
        Err(format!("{program} {} failed", args.join(" ")))
    } else {
        Err(err.to_string())
    }
}
