#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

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
    /// Trust jiyu's root CA in the OS trust store
    Trust,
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
                Ok(()) => 0,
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
    match cli.command {
        Command::NotificationPermission { request } => jiyu::notifications::permission_command(request),
        Command::Trust => trust(),
        Command::CaCert => {
            let dir = jiyu::ca::dir()?;
            jiyu::ca::ensure(&dir)?;
            // Only the certificate; the keys never leave the data directory.
            print!("{}", std::fs::read_to_string(jiyu_pki::ca::root_path(&dir))?);
            Ok(ExitCode::SUCCESS)
        }
        Command::CaEnv { shell } => {
            use jiyu::ssr::{self, Shell};
            let name = shell.or_else(|| std::env::var("SHELL").ok()).unwrap_or_default();
            let shell = Shell::from_name(&name).unwrap_or(Shell::Bash);
            let files = ssr::Files::locate()?;
            ssr::ensure(&files)?;
            print!("{}", ssr::ca_env(&files, shell));
            Ok(ExitCode::SUCCESS)
        }
        Command::Run { command } => jiyu::ssr::run(&command),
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
        Command::Open => open().await,
        Command::Watch => watch().await,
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

/// `jiyu open`: the URL for the current directory, or one chosen from a list.
async fn open() -> anyhow::Result<ExitCode> {
    let servers = client::servers(&jiyu_platform::paths::control_socket()?).await?;
    let here = jiyu_detect::git::place(&std::env::current_dir()?);
    let url = match cli::url(&servers, &here, false) {
        UrlChoice::Urls(urls) => urls.into_iter().next(),
        UrlChoice::Ambiguous(urls) => choose(&urls)?,
        // Nothing runs here: offer every running URL (requirements: jiyu open).
        UrlChoice::StoppedOnly(_) | UrlChoice::Nothing => {
            let all: Vec<String> = servers.running.iter().map(|s| s.url.clone()).collect();
            if all.is_empty() {
                eprintln!("No dev servers are running.");
                return Ok(ExitCode::FAILURE);
            }
            eprintln!("No dev server is running here.");
            choose(&all)?
        }
    };
    let Some(url) = url else {
        return Ok(ExitCode::FAILURE);
    };
    jiyu_platform::desktop::open(&url)?;
    println!("{url}");
    Ok(ExitCode::SUCCESS)
}

/// Asks the user to pick one of `urls` by number.
fn choose(urls: &[String]) -> anyhow::Result<Option<String>> {
    use std::io::{BufRead, IsTerminal, Write};
    for (i, url) in urls.iter().enumerate() {
        eprintln!("  {}. {url}", i + 1);
    }
    if !std::io::stdin().is_terminal() {
        eprintln!("Run this in a terminal to choose one.");
        return Ok(None);
    }
    eprint!("Open which? [1-{}] ", urls.len());
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(answer
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| urls.get(i).cloned()))
}

/// `jiyu watch`: the current list, then each change as it happens. In a
/// terminal, a URL can be chosen by its number to copy or open it.
async fn watch() -> anyhow::Result<ExitCode> {
    use std::io::{BufRead, IsTerminal};

    let socket = jiyu_platform::paths::control_socket()?;
    let mut picks = cli::Picks::default();
    let servers = client::servers(&socket).await?;
    print!("{}", cli::watch_list(&servers, &mut picks));

    let (line_tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
    if std::io::stdin().is_terminal() {
        println!("\n{}", cli::WATCH_HELP);
        // A plain thread, so a pending read never holds up the exit.
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if line_tx.send(line).is_err() {
                    return;
                }
            }
        });
    } else {
        drop(line_tx);
    }
    println!("Watching for changes (Ctrl+C to stop)…");

    let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let stream_socket = socket.clone();
    let stream =
        tokio::spawn(
            async move { client::events(&stream_socket, |event| event_tx.send(event).is_ok()).await },
        );
    let mut reading = true;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => println!("{}", cli::watch_event_line(&event, &mut picks)),
                None => break,
            },
            line = lines.recv(), if reading => match line {
                Some(line) => {
                    if let Some(command) = cli::watch_command(&line) {
                        pick(command, &mut picks, &socket).await?;
                    }
                }
                None => reading = false,
            },
        }
    }
    stream.await??;
    eprintln!("The jiyu daemon closed the connection.");
    Ok(ExitCode::FAILURE)
}

/// Carries out what the user typed in `jiyu watch`.
async fn pick(
    command: cli::WatchCommand,
    picks: &mut cli::Picks,
    socket: &std::path::Path,
) -> anyhow::Result<()> {
    use cli::WatchCommand;
    let chosen = |number: usize| {
        let url = picks.get(number).map(str::to_owned);
        if url.is_none() {
            println!("No URL has the number {number}.");
        }
        url
    };
    match command {
        WatchCommand::Copy(number) => {
            if let Some(url) = chosen(number) {
                let url = url.as_str();
                match jiyu_platform::desktop::copy(url) {
                    Ok(()) => println!("Copied {url}"),
                    Err(err) => println!("Copying failed: {err}"),
                }
            }
        }
        WatchCommand::Open(number) => {
            if let Some(url) = chosen(number) {
                let url = url.as_str();
                match jiyu_platform::desktop::open(url) {
                    Ok(()) => println!("Opened {url}"),
                    Err(err) => println!("Opening failed: {err}"),
                }
            }
        }
        WatchCommand::List => {
            let servers = client::servers(socket).await?;
            print!("{}", cli::watch_list(&servers, picks));
        }
        WatchCommand::Help => println!("{}", cli::WATCH_HELP),
    }
    Ok(())
}
