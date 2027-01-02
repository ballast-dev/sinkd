use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use sinkd_core::{expand, load_server, notify, runtime_dir, socket_path, ServerOverrides};

#[derive(Parser)]
#[command(
    name = "sinkd-srv",
    version,
    propagate_version = true,
    about = "Sinkd sync server. Stays in the foreground."
)]
struct Cli {
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    runtime_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    sync_root: Option<PathBuf>,
    #[arg(long, global = true)]
    bind: Option<String>,
    #[arg(long, global = true)]
    zenoh_port: Option<u16>,
    #[arg(long, global = true)]
    data_port: Option<u16>,
    #[arg(long, global = true)]
    pair_port: Option<u16>,
    /// Fixed pair code, for scripts. Leave unset so the server prints a random code.
    #[arg(long, global = true)]
    pair_code: Option<String>,
    #[arg(long, global = true)]
    web_port: Option<u16>,
    #[arg(long, global = true)]
    web_bind: Option<String>,
    /// `on` (default) or `off`. Off is for a reverse proxy that already terminates TLS.
    #[arg(long, global = true)]
    web_tls: Option<String>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    Stop,
    Reload,
    /// Set a user's password. Reads the password from stdin or SINKD_PASSWORD.
    Passwd {
        user: String,
    },
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format(|buf, record| {
            use std::io::Write as _;
            let time = buf.timestamp();
            let text = sinkd_core::printable(&record.args().to_string());
            writeln!(
                buf,
                "[{time} {:<5} {}] {text}",
                record.level(),
                record.target()
            )
        })
        .init();
    let cli = Cli::parse();
    let runtime = cli.runtime_dir.clone().unwrap_or_else(runtime_dir);
    let state = cli
        .state_dir
        .clone()
        .unwrap_or_else(|| sinkd_core::state_dir("sinkd-srv"));
    let result = match cli.cmd {
        Some(Cmd::Stop) => notify(&socket_path(&runtime, "sinkd-srv.sock"), "stop"),
        Some(Cmd::Reload) => notify(&socket_path(&runtime, "sinkd-srv.sock"), "reload"),
        Some(Cmd::Passwd { user }) => {
            let password = std::env::var("SINKD_PASSWORD").unwrap_or_else(|_| {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line
            });
            sinkd_core::set_password(&state, &user, password.trim())
        }
        None => {
            let web_tls = match cli.web_tls.as_deref() {
                None => None,
                Some("on") => Some(true),
                Some("off") => Some(false),
                Some(other) => {
                    eprintln!(
                        "sinkd-srv: --web-tls must be on or off, got {}",
                        sinkd_core::printable(other)
                    );
                    return ExitCode::FAILURE;
                }
            };
            let settings = load_server(
                cli.config.as_deref(),
                ServerOverrides {
                    sync_root: cli.sync_root.map(|p| expand(&p.to_string_lossy())),
                    bind: cli.bind,
                    zenoh_port: cli.zenoh_port,
                    data_port: cli.data_port,
                    pair_port: cli.pair_port,
                    state_dir: cli.state_dir,
                    runtime_dir: Some(runtime),
                    fixed_pair_code: cli.pair_code,
                    web_port: cli.web_port,
                    web_bind: cli.web_bind,
                    web_tls,
                },
            );
            match settings {
                Ok(settings) => {
                    let rt = tokio::runtime::Runtime::new().expect("runtime");
                    rt.block_on(sinkd_server::run(settings))
                }
                Err(e) => Err(e),
            }
        }
    };
    if let Err(e) = result {
        let lines: Vec<_> = e.lines().map(sinkd_core::printable).collect();
        eprintln!("sinkd-srv: {}", lines.join("\n"));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
