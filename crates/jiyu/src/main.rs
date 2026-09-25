#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "jiyu",
    version,
    about = "Stable, named HTTPS URLs for every dev server you run"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List running dev servers and their URLs
    Ls {
        /// Also show stopped URLs and processes that got no URL
        #[arg(long)]
        all: bool,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Open the URL of the dev server in the current worktree in the browser
    Open,
    /// Follow URLs and problems as they come and go
    Watch,
    /// Print the URL of the dev server in the current worktree
    Url {
        /// Print every running URL in the current worktree
        #[arg(long)]
        all: bool,
    },
    /// Check what works and what does not, and how to fix it
    Doctor {
        /// Fix what can be fixed, asking before each step
        #[arg(long)]
        fix: bool,
        /// With --fix, accept every recommended fix without asking
        #[arg(long)]
        yes: bool,
    },
    /// Set up this machine once: trust the CA and start jiyu at login
    Init {
        /// Accept every recommended choice without asking
        #[arg(long)]
        yes: bool,
    },
    /// Tie a port to this directory, for a dev server jiyu cannot see by itself
    Register {
        /// The port; without it, the ties made so far are listed
        port: Option<u16>,
    },
    /// Untie a port from this directory
    Unregister {
        /// The port; without it, the one tied here
        port: Option<u16>,
        /// Untie every port tied to this directory
        #[arg(long)]
        all: bool,
    },
    /// Show what the daemon wrote
    Logs {
        /// Keep showing what it writes next
        #[arg(short, long)]
        follow: bool,
        /// How many lines of the end to show first
        #[arg(short = 'n', long)]
        lines: Option<usize>,
    },
    /// Take back what `jiyu init` set up on this machine
    Uninstall {
        /// Accept every recommended choice without asking
        #[arg(long)]
        yes: bool,
    },
    /// Trust jiyu's root CA in the OS trust store
    Trust {
        /// Make a new CA first, for one made by an older jiyu that vouches
        /// for more names than jiyu uses
        #[arg(long)]
        renew: bool,
    },
    /// Print jiyu's root CA certificate, to trust it on another device
    CaCert,
    /// Print shell code that sets the CA variables for SSR runtimes
    CaEnv {
        /// zsh, bash, or fish; the login shell by default
        #[arg(long)]
        shell: Option<String>,
    },
    /// Run a command with the CA variables for SSR runtimes set
    Run {
        /// The command, after `--`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Manage the resident daemon
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Print the permission to notify; run from jiyu.app by `jiyu init`
    #[command(hide = true)]
    NotificationPermission {
        /// Ask the user first if macOS has not yet
        #[arg(long)]
        request: bool,
    },
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Run the daemon in the foreground
    Run,
    /// Start the daemon set up by `jiyu init`
    Start,
    /// Stop the daemon; it still starts at the next login
    Stop,
    /// Load the `LaunchAgent` again, so launchd opens ports 80 and 443 for
    /// the daemon it starts; run by launchd for the daemon itself
    #[command(hide = true)]
    Reload,
}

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

/// Carries out the parsed command. Each arm is one function in
/// [`jiyu::commands`], or the module that owns the command.
async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    use jiyu::commands;

    match cli.command {
        Command::Ls { all, json } => commands::ls(all, json).await,
        Command::Open => commands::open().await,
        Command::Watch => commands::watch().await,
        Command::Url { all } => commands::url(all).await,
        Command::Doctor { fix, yes } => jiyu::doctor::run(fix, yes).await,
        Command::Init { yes } => jiyu::init::init(yes).await,
        Command::Register { port } => commands::register(port).await,
        Command::Unregister { port, all } => commands::unregister(port, all).await,
        Command::Logs { follow, lines } => jiyu::logs::run(follow, lines).await,
        Command::Uninstall { yes } => jiyu::uninstall::uninstall(yes).await,
        Command::Trust { renew } => commands::trust(renew).await,
        Command::CaCert => commands::ca_cert(),
        Command::CaEnv { shell } => commands::ca_env(shell),
        Command::Run { command } => jiyu::ssr::run(&command).await,
        Command::Daemon { command } => match command {
            DaemonCommand::Run => Ok(ExitCode::from(jiyu::daemon::run().await?)),
            DaemonCommand::Start => jiyu::init::start().await,
            DaemonCommand::Stop => jiyu::init::stop(),
            DaemonCommand::Reload => jiyu::init::reload().await,
        },
        Command::NotificationPermission { request } => jiyu::notifications::permission_command(request),
    }
}
