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
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().command {
        Command::Daemon {
            command: DaemonCommand::Run,
        } => {
            jiyu::daemon::run().await?;
            Ok(ExitCode::SUCCESS)
        }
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
