//! What each command of the CLI does. `main` parses the arguments and
//! dispatches here; the formatting lives in [`crate::cli`].
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use crate::cli::{self, UrlChoice};
use crate::client;
use crate::ssr::{self, Shell};

/// `jiyu ls`: the degradation table and the running dev servers.
pub async fn ls(all: bool, json: bool) -> anyhow::Result<ExitCode> {
    let servers = client::servers(&jiyu_platform::paths::control_socket()?).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&servers)?);
    } else {
        print!("{}", cli::ls(&servers, all));
    }
    Ok(ExitCode::SUCCESS)
}

/// `jiyu register`: ties a port to this directory, or lists the ties
/// (ADR 0024).
pub async fn register(port: Option<u16>) -> anyhow::Result<ExitCode> {
    let Some(port) = port else {
        return Ok(list_registered(&ties().await));
    };
    let dir = here()?;
    change_ties(jiyu_api::PortChange::Tie {
        port,
        dir: dir.clone(),
    })
    .await?;
    println!("Port {port} is tied to {}.", dir.display());
    match wait_for_url(port).await {
        Some(url) => println!("{url}"),
        None => println!(
            "Nothing listens on {port} yet. Its URL appears when something does; \
             `jiyu url` prints it."
        ),
    }
    Ok(ExitCode::SUCCESS)
}

/// `jiyu unregister`: unties a port, or every port tied to this directory.
pub async fn unregister(port: Option<u16>, all: bool) -> anyhow::Result<ExitCode> {
    let before = ties().await;
    let dir = here()?;
    let here_now: Vec<u16> = before
        .ports
        .iter()
        .filter(|entry| entry.dir == dir)
        .map(|entry| entry.port)
        .collect();
    let change = match (port, all) {
        (Some(port), _) => {
            if before.get(port).is_none() {
                eprintln!("Port {port} is not tied to any directory.");
                return Ok(ExitCode::FAILURE);
            }
            jiyu_api::PortChange::Untie { port }
        }
        (None, true) => jiyu_api::PortChange::UntieAll { dir: dir.clone() },
        (None, false) => match here_now.as_slice() {
            [] => {
                eprintln!("No port is tied to {}.", dir.display());
                return Ok(ExitCode::FAILURE);
            }
            [only] => jiyu_api::PortChange::Untie { port: *only },
            several => {
                eprintln!(
                    "Ports {} are tied to {}; name one, or pass --all.",
                    several.iter().map(u16::to_string).collect::<Vec<_>>().join(", "),
                    dir.display()
                );
                return Ok(ExitCode::FAILURE);
            }
        },
    };
    let after = change_ties(change).await?;
    for entry in &before.ports {
        if !after.iter().any(|left| left.port == entry.port) {
            println!(
                "Port {} is no longer tied to {}.",
                entry.port,
                entry.dir.display()
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The ties as they stand: from the daemon when it runs, from the file when
/// it does not.
async fn ties() -> crate::registered::Ports {
    let ports = match jiyu_platform::paths::control_socket() {
        Ok(socket) => client::ports(&socket).await.ok(),
        Err(_) => None,
    };
    match ports {
        Some(ports) => crate::registered::Ports {
            ports: ports
                .into_iter()
                .map(|tied| crate::registered::Entry {
                    port: tied.port,
                    dir: tied.dir,
                })
                .collect(),
        },
        None => crate::registered::load(),
    }
}

/// Asks the daemon to change the ties, so that one writer owns the file
/// and two commands at once cannot lose each other's work (ADR 0024).
///
/// With no daemon to ask, the file is written here: a tie made before
/// `jiyu daemon start` still counts.
async fn change_ties(change: jiyu_api::PortChange) -> anyhow::Result<Vec<jiyu_api::TiedPort>> {
    let socket = jiyu_platform::paths::control_socket()?;
    if let Ok(ports) = client::tie_ports(&socket, &change).await {
        return Ok(ports);
    }
    let mut ports = crate::registered::load();
    match change {
        jiyu_api::PortChange::Tie { port, dir } => {
            ports.add(port, dir);
        }
        jiyu_api::PortChange::Untie { port } => {
            ports.remove(port);
        }
        jiyu_api::PortChange::UntieAll { dir } => {
            ports.remove_all_in(&dir);
        }
    }
    crate::registered::save(&ports)?;
    Ok(ports
        .ports
        .iter()
        .map(|entry| jiyu_api::TiedPort {
            port: entry.port,
            dir: entry.dir.clone(),
        })
        .collect())
}

fn list_registered(ports: &crate::registered::Ports) -> ExitCode {
    if ports.ports.is_empty() {
        println!(
            "No port is tied to a directory. `jiyu register <port>` ties one, for a dev \
             server jiyu cannot see by itself."
        );
        return ExitCode::SUCCESS;
    }
    println!("Ports tied by hand, which get a URL whatever started them:");
    for entry in &ports.ports {
        println!("  {}\t{}", entry.port, entry.dir.display());
    }
    println!("`jiyu unregister <port>` unties one.");
    ExitCode::SUCCESS
}

/// The directory the user is in, as jiyu will read it back.
fn here() -> anyhow::Result<std::path::PathBuf> {
    let dir = std::env::current_dir()?;
    Ok(std::fs::canonicalize(&dir).unwrap_or(dir))
}

/// The URL of the server on `port`, once the daemon has found it. Gives up
/// quietly: the tie holds whether or not something is listening now.
async fn wait_for_url(port: u16) -> Option<String> {
    let socket = jiyu_platform::paths::control_socket().ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        if let Ok(servers) = client::servers(&socket).await
            && let Some(server) = servers.running.iter().find(|s| s.port == port)
        {
            return Some(server.url.clone());
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

/// `jiyu url`: the URL of the dev server in the current worktree.
pub async fn url(all: bool) -> anyhow::Result<ExitCode> {
    let servers = client::servers(&jiyu_platform::paths::control_socket()?).await?;
    // An agent that reads this URL would hold one that reaches nothing, so
    // it gets the reason and a failure instead (#106).
    //
    // Whatever took the reach away, including a degradation that leaves the
    // URLs working in Chrome, Firefox and Edge: what reads `jiyu url` is an
    // agent or a script, and what it makes its requests with is none of the
    // three (#193).
    if let Some(blocked) = cli::unreachable(&servers) {
        eprintln!("{}", blocked.with_cause);
        return Ok(ExitCode::FAILURE);
    }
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
            print_urls(&urls);
            Ok(ExitCode::FAILURE)
        }
        UrlChoice::Ambiguous(urls) => {
            eprintln!("Several dev servers run here; run this in one's directory, or pass --all:");
            print_urls(&urls);
            Ok(ExitCode::FAILURE)
        }
        UrlChoice::Nothing => {
            eprintln!("No dev server is running here.");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn print_urls(urls: &[String]) {
    for url in urls {
        eprintln!("  {url}");
    }
}

/// `jiyu ca-cert`: the root certificate, to trust it on another device.
pub fn ca_cert() -> anyhow::Result<ExitCode> {
    let dir = crate::ca::dir()?;
    crate::ca::ensure(&dir)?;
    // Only the certificate; the keys never leave the data directory.
    print!("{}", std::fs::read_to_string(jiyu_pki::ca::root_path(&dir))?);
    Ok(ExitCode::SUCCESS)
}

/// `jiyu ca-env`: shell code that sets the CA variables for SSR, and the
/// proxy bypass list that keeps jiyu's names out of a configured proxy.
///
/// This is the shape a user opts into for their own shell, so it is also
/// the answer for the clients jiyu did not start: `eval` it and curl
/// reaches jiyu's names from that shell without a startup file changing.
///
/// `export` is for the whole shell and outlives the directory it was run
/// in, so the variables that replace the CA list are fenced to the
/// directories they are meant for, as the hook fences them (ADR 0009).
/// Outside those, what was left out is said on stderr rather than in the
/// output: the output is `eval`ed, and a user who ran the command
/// deliberately in a repository jiyu has not named yet would otherwise be
/// left to work out why Python still refuses the certificate (#187).
pub fn ca_env(shell: Option<String>) -> anyhow::Result<ExitCode> {
    let name = shell.or_else(|| std::env::var("SHELL").ok()).unwrap_or_default();
    let shell = Shell::from_name(&name).unwrap_or(Shell::Bash);
    let files = ssr::Files::locate()?;
    ssr::ensure(&files)?;
    // The directory and the environment read here are the shell's own,
    // inherited through this process: this is the shell's child, so what it
    // sees is what the output is about to change.
    let here = std::env::current_dir().unwrap_or_default();
    let assigned = files.assigned_url_in(&here);
    let changes = files.changes(assigned, |name| std::env::var(name).ok());
    let bypass = ssr::proxy::bypass_here(crate::daemon::state::TLD);
    print!("{}", ssr::ca_env(&changes, shell, bypass.as_deref()));
    if !assigned {
        let left_out = ssr::REPLACING.join(", ");
        eprintln!(
            "jiyu: no URL has been assigned in this directory, so {left_out} are left as they are: \
             they replace the CA list for every command in this shell, not just jiyu's names."
        );
        eprintln!(
            "jiyu: Node, Bun and Deno already trust jiyu here. Start a dev server in this \
             directory once, and Python, Ruby and curl follow from then on."
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn trust(renew: bool) -> anyhow::Result<ExitCode> {
    use jiyu_platform::trust;

    let dir = crate::ca::dir()?;
    if renew {
        return renew_ca(&dir).await;
    }
    crate::ca::ensure(&dir)?;
    let root = jiyu_pki::ca::root_path(&dir);
    if trust::is_trusted(&root)? {
        println!("jiyu's root CA is already trusted.");
        return Ok(ExitCode::SUCCESS);
    }
    // Said before the sentence about sudo, which this OS has nothing to ask
    // it for (requirements: 動作環境).
    if !trust::is_supported() {
        print!("{}", crate::ca::report(&crate::ca::Trusted::Unsupported, &root));
        return Ok(ExitCode::FAILURE);
    }

    println!("Adding jiyu's root CA to the System keychain as a trusted root.");
    println!(
        "It can only vouch for {}.",
        jiyu_pki::ca::permitted_scope(&[crate::daemon::state::TLD])
    );
    println!("Writing to the System keychain needs sudo, which will ask for your password.");
    // This command is the user asking for the trust directly, so a refusal
    // is its own failure and says so in the exit code — while still handing
    // over what to do by hand, which is what a `?` here never did (#186).
    let outcome = crate::ca::register(&root);
    print!("{}", crate::ca::report(&outcome, &root));
    if outcome.is_trusted() {
        println!("Browsers now accept jiyu's HTTPS URLs without a warning.");
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

/// `jiyu trust --renew`: makes a new CA and trusts it, taking the old one
/// out of the keychain first.
///
/// For a CA made by an older jiyu, which could vouch for `.local` and for
/// every address in 127.0.0.0/8. Nothing else needs it: the CA lasts ten
/// years and leaf certificates are made as they are needed.
async fn renew_ca(dir: &std::path::Path) -> anyhow::Result<ExitCode> {
    use jiyu_platform::trust;

    let root = jiyu_pki::ca::root_path(dir);
    println!("Making a new CA that vouches only for jiyu's own names, and trusting it.");
    println!("The old one is taken out of the System keychain first; sudo will ask for your password.");
    if !trust::installed(jiyu_pki::ca::ROOT_NAME).is_empty()
        && let Err(err) = trust::unregister(Some(&root), jiyu_pki::ca::ROOT_NAME)
    {
        eprintln!("Removing the old CA failed: {err:#}");
        return Ok(ExitCode::FAILURE);
    }
    for file in ["root.pem", "intermediate.pem", "intermediate.key", "permitted"] {
        match std::fs::remove_file(dir.join(file)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(anyhow::anyhow!("removing the old {file}: {err}"));
            }
            _ => {}
        }
    }
    crate::ca::ensure(dir)?;
    let outcome = crate::ca::register(&root);
    print!("{}", crate::ca::report(&outcome, &root));
    // The new CA is the one jiyu serves from whether or not the keychain
    // took it, so what the daemon does with it is said either way.
    println!("{}", daemon_takes_up_the_new_ca().await);
    if outcome.is_trusted() {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

/// What is true of the daemon now that the CA under it has been replaced.
///
/// The daemon looks at the CA while it runs and takes up a new one by
/// itself, so there is nothing left for the user to do — but only a daemon
/// built from this jiyu does that, and none of it applies when no daemon is
/// running. The command says which of those it is rather than printing an
/// instruction that may be needless, which is how it came to ask for a
/// restart nobody performed (#72).
async fn daemon_takes_up_the_new_ca() -> String {
    let Ok(socket) = jiyu_platform::paths::control_socket() else {
        return "It is used by the next daemon that starts.".to_owned();
    };
    match client::status(&socket).await {
        Ok(status) if status.daemon_version == env!("CARGO_PKG_VERSION") => {
            "The running daemon takes it up within a few seconds; nothing else to do.".to_owned()
        }
        Ok(status) => format!(
            "The running daemon is jiyu {}, not this one, so it may keep serving the old CA; \
             restart it with `jiyu daemon stop && jiyu daemon start` if URLs stay untrusted.",
            status.daemon_version
        ),
        Err(_) => "No daemon is running; the next one to start uses it.".to_owned(),
    }
}

/// `jiyu open`: the URL for the current directory, or one chosen from a list.
pub async fn open() -> anyhow::Result<ExitCode> {
    let servers = client::servers(&jiyu_platform::paths::control_socket()?).await?;
    // Opening a browser at a name that resolves to nothing tells the user
    // less than saying why there is nothing to open (#106).
    if let Some(blocked) = cli::unreachable(&servers) {
        eprintln!("{}", blocked.with_cause);
        // Only when no client reaches the URL. Chrome, Firefox and Edge
        // resolve these names themselves, so a browser is the one client
        // that still reaches it while the machine's resolver does not, and
        // refusing to open one would take away the way of working ADR 0003
        // degrades to — which 「一つの機能の縮退がほかの機能の稼働を妨げな
        // い」 forbids. Which browser this opens is the OS's choice and not
        // jiyu's, so the reason is printed either way (#193).
        if blocked.reach == jiyu_core::health::Reach::Nobody {
            return Ok(ExitCode::FAILURE);
        }
    }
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
pub async fn watch() -> anyhow::Result<ExitCode> {
    use std::io::{BufRead, IsTerminal};

    let socket = jiyu_platform::paths::control_socket()?;
    let mut picks = cli::Picks::default();
    // The list `jiyu watch` opens with, and the one `l` prints, are the
    // `jiyu ls` list and say the same things — the branch each worktree is
    // on now among them, which the daemon reads as it answers. What follows
    // is a stream of events, and a branch switched under a running server is
    // not one: the daemon never learns of it, so there would be nothing to
    // raise the event from but a poll. `l` is how the user asks again.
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
