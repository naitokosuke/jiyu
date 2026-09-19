use std::process::ExitCode;

use clap::{Parser, Subcommand};
use jiyu::cli::{self, UrlChoice};
use jiyu::client;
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
    /// Trust jiyu's root CA in the OS trust store
    Trust,
    /// Print jiyu's root CA certificate, to trust it on another device
    CaCert,
    /// Manage the resident daemon
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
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
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().command {
        Command::Trust => trust(),
        Command::CaCert => {
            let dir = jiyu::ca::dir()?;
            jiyu::ca::ensure(&dir)?;
            // Only the certificate; the keys never leave the data directory.
            print!("{}", std::fs::read_to_string(jiyu_pki::ca::root_path(&dir))?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Init { yes } => jiyu::init::init(yes).await,
        Command::Doctor { fix, yes } => jiyu::doctor::run(fix, yes).await,
        Command::Daemon { command } => match command {
            DaemonCommand::Run => {
                jiyu::daemon::run().await?;
                Ok(ExitCode::SUCCESS)
            }
            DaemonCommand::Start => jiyu::init::start().await,
            DaemonCommand::Stop => jiyu::init::stop(),
        },
        Command::Ls { all, json } => {
            let servers = client::servers(&jiyu_platform::paths::control_socket()?).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&servers)?);
            } else {
                print!("{}", cli::ls(&servers, all));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Url { all } => {
            let servers = client::servers(&jiyu_platform::paths::control_socket()?).await?;
            let here = jiyu_detect::git::place(&std::env::current_dir()?);
            match cli::url(&servers, &here, all) {
                UrlChoice::Urls(urls) => {
                    for url in urls {
                        println!("{url}");
                    }
                    Ok(ExitCode::SUCCESS)
                }
                UrlChoice::StoppedOnly(urls) => {
                    eprintln!("No dev server is running here. Its URL is kept while it is stopped:");
                    for url in urls {
                        eprintln!("  {url}");
                    }
                    Ok(ExitCode::FAILURE)
                }
                UrlChoice::Ambiguous(urls) => {
                    eprintln!("Several dev servers run here; run this in one's directory, or pass --all:");
                    for url in urls {
                        eprintln!("  {url}");
                    }
                    Ok(ExitCode::FAILURE)
                }
                UrlChoice::Nothing => {
                    eprintln!("No dev server is running here.");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
    }
}

/// `jiyu trust`: registers the root CA, then checks that the OS trusts it.
fn trust() -> anyhow::Result<ExitCode> {
    use jiyu_platform::trust;

    let dir = jiyu::ca::dir()?;
    jiyu::ca::ensure(&dir)?;
    let root = jiyu_pki::ca::root_path(&dir);
    if trust::is_trusted(&root)? {
        println!("jiyu's root CA is already trusted.");
        return Ok(ExitCode::SUCCESS);
    }

    println!("Adding jiyu's root CA to the System keychain as a trusted root.");
    println!("It can only vouch for names under .localhost and .local, and for loopback addresses.");
    println!("Writing to the System keychain needs sudo, which will ask for your password.");
    trust::register(&root)?;

    if trust::is_trusted(&root)? {
        println!("Trusted. Browsers now accept jiyu's HTTPS URLs without a warning.");
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("macOS accepted the change but does not report the CA as trusted yet.");
        eprintln!("Check Keychain Access, or add {} by hand.", root.display());
        Ok(ExitCode::FAILURE)
    }
}
