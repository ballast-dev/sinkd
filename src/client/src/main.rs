use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use sinkd_client::{
    load_client, pause_running, reload_running, resume_running, run, status_running, stop_running,
    ClientOverrides,
};
use sinkd_core::{expand, runtime_dir, state_dir, user_name};
use sinkd_reflect::{sync_ssh, Opts};

#[derive(Parser)]
#[command(
    name = "sinkd",
    version,
    propagate_version = true,
    about = "Watch folders and sync them to a sinkd server"
)]
struct Cli {
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    runtime_dir: Option<PathBuf>,
    /// Implies `run` when no subcommand is given.
    #[arg(long, global = true)]
    server: Option<String>,
    #[arg(long, global = true)]
    anchor: Vec<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Exchange keys with a running server. Type the code, or pass a `sinkd://` link.
    Pair {
        host: String,
        #[arg(long)]
        code: Option<String>,
        #[arg(long)]
        pair_port: Option<u16>,
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        fingerprint: Option<String>,
    },
    /// Folders on this device and on the hub.
    Ls,
    /// Start syncing a folder on this device.
    Add {
        path: PathBuf,
    },
    /// Stop syncing a folder on this device. `--hub` also deletes the hub copy.
    Rm {
        path: PathBuf,
        #[arg(long)]
        hub: bool,
    },
    Stop,
    Reload,
    Pause,
    Resume,
    /// Print one JSON status line from the running client.
    Status,
    /// One-shot copy over SSH using libreflect. `remote` is user@host:/path/.
    Ssh {
        remote: String,
        #[arg(long)]
        anchor: PathBuf,
        #[arg(long)]
        delete: bool,
    },
}

fn unpaired(err: &str) -> bool {
    err.starts_with("no server set") || err.contains("not paired yet")
}

// true to try again, false when the operator hits Ctrl-C.
async fn pause_for_pair(err: &str) -> bool {
    log::info!("{err}");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => false,
        () = tokio::time::sleep(Duration::from_secs(30)) => true,
    }
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    let runtime = cli.runtime_dir.clone().unwrap_or_else(runtime_dir);
    let state = cli.state_dir.clone().unwrap_or_else(|| state_dir("sinkd"));
    let result = match cli.cmd {
        Some(Cmd::Pair {
            host,
            code,
            pair_port,
            user,
            fingerprint,
        }) => {
            let rt = tokio::runtime::Runtime::new().expect("runtime");
            match sinkd_client::parse_pair_target(&host, 7449, code) {
                Ok((host, uri_port, code)) => {
                    let port = pair_port.unwrap_or(uri_port);
                    let tried = user
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map_or_else(user_name, str::to_string);
                    rt.block_on(sinkd_client::pair_with(
                        &state,
                        &host,
                        port,
                        sinkd_client::PairRequest {
                            code,
                            user,
                            password: None,
                            fingerprint,
                            switch_user: false,
                            code_file: None,
                            reserved: None,
                        },
                        cli.config.as_deref(),
                    ))
                    .map(|_| ())
                    .map_err(|error| {
                        if error == "name is taken" {
                            format!(
                                "{tried} is already on the hub. Pass --user with a different name."
                            )
                        } else {
                            error
                        }
                    })
                }
                Err(error) => Err(error),
            }
        }
        Some(Cmd::Ls) => sinkd_client::list_folders(cli.config.as_deref(), &state),
        Some(Cmd::Add { path }) => {
            sinkd_client::add_folder(cli.config.as_deref(), &state, &runtime, &path)
        }
        Some(Cmd::Rm { path, hub }) => {
            sinkd_client::remove_folder(cli.config.as_deref(), &state, &runtime, &path, hub)
        }
        Some(Cmd::Stop) => stop_running(&runtime),
        Some(Cmd::Reload) => reload_running(&runtime),
        Some(Cmd::Pause) => pause_running(&runtime),
        Some(Cmd::Resume) => resume_running(&runtime),
        Some(Cmd::Status) => status_running(&runtime).map(|text| println!("{text}")),
        Some(Cmd::Ssh {
            remote,
            anchor,
            delete,
        }) => {
            let rules = sinkd_core::Rules::load(&anchor, &[]);
            sync_ssh(
                &anchor,
                &remote,
                Opts {
                    delete,
                    update_only: false,
                },
                rules,
            )
            .map(|_| ())
        }
        None => {
            let anchors: Vec<_> = cli
                .anchor
                .iter()
                .map(|p| expand(&p.to_string_lossy()))
                .collect();
            let rt = tokio::runtime::Runtime::new().expect("runtime");
            rt.block_on(async {
                loop {
                    let loaded = load_client(
                        cli.config.as_deref(),
                        ClientOverrides {
                            server: cli.server.clone(),
                            anchors: anchors.clone(),
                            state_dir: Some(state.clone()),
                            runtime_dir: Some(runtime.clone()),
                            ..ClientOverrides::default()
                        },
                    );
                    match loaded {
                        Err(e) if unpaired(&e) => {
                            if !pause_for_pair(&e).await {
                                return Ok(());
                            }
                        }
                        Err(e) => return Err(e),
                        Ok(settings) => match run(settings).await {
                            Err(e) if unpaired(&e) => {
                                if !pause_for_pair(&e).await {
                                    return Ok(());
                                }
                            }
                            other => return other,
                        },
                    }
                }
            })
        }
    };
    if let Err(e) = result {
        eprintln!("sinkd: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
