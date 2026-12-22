#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use clap::Parser;
use jiyu::args::{Cli, Command, DaemonCommand, HostsCommand};

use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    // The daemon leaves the main thread to the main dispatch queue, where
    // macOS may deliver clicks on notifications.
    #[cfg(target_os = "macos")]
    if matches!(
        cli.command,
        Command::Daemon {
            command: DaemonCommand::Run
        }
    ) {
        std::thread::spawn(|| {
            let code = match runtime().block_on(jiyu::daemon::run()) {
                // Zero after a stop; a failing status when the daemon is
                // handing over to a new binary, which is what makes
                // launchd start the successor (ADR 0019).
                Ok(code) => i32::from(code),
                Err(err) => {
                    eprintln!("Error: {err:?}");
                    1
                }
            };
            std::process::exit(code);
        });
        jiyu_platform::notify::run_main_queue();
    }
    runtime().block_on(run(cli))
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("building the tokio runtime")
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    use jiyu::commands;

    match cli.command {
        Command::Ls { all, json } => commands::ls(all, json).await,
        Command::Open => commands::open().await,
        Command::Watch => commands::watch().await,
        Command::Url { all } => commands::url(all).await,
        Command::Doctor { fix, yes } => jiyu::doctor::run(fix, yes).await,
        Command::Init { yes } => jiyu::init::init(yes).await,
        Command::Setup => jiyu::setup::setup().await,
        Command::Register { port } => commands::register(port).await,
        Command::Unregister { port, all } => commands::unregister(port, all).await,
        Command::Port { take } => jiyu::port::run(take).await,
        Command::Browser { url } => jiyu::browser::run(url).await,
        Command::Cors => jiyu::cors::run().await,
        Command::Logs { follow, lines } => jiyu::logs::run(follow, lines).await,
        Command::Uninstall { yes } => jiyu::uninstall::uninstall(yes).await,
        Command::SelfUpdate => jiyu::update::run().await,
        Command::Trust { renew } => commands::trust(renew).await,
        Command::Untrust => commands::untrust().await,
        Command::CaCert { lan } => commands::ca_cert(lan),
        Command::CaEnv { shell } => commands::ca_env(shell),
        Command::Run { command } => jiyu::ssr::run(&command).await,
        Command::Hosts { command } => match command {
            HostsCommand::Add => jiyu::hosts::add().await,
            HostsCommand::Remove => jiyu::hosts::remove(),
        },
        Command::Daemon { command } => match command {
            DaemonCommand::Run => Ok(ExitCode::from(jiyu::daemon::run().await?)),
            DaemonCommand::Start => jiyu::init::start().await,
            DaemonCommand::Stop => jiyu::init::stop(),
            DaemonCommand::Status => jiyu::daemon_status::run().await,
            DaemonCommand::Reload => jiyu::init::reload().await,
        },
        Command::NotificationPermission { request } => jiyu::notifications::permission_command(request),
    }
}
