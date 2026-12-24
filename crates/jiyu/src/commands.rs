//! What each command of the CLI does. `main` parses the arguments and
//! dispatches here; the formatting lives in [`crate::cli`].
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use crate::client;
use crate::ssr::{self, Shell};
use crate::url::UrlChoice;
use crate::{cli, ls, url, watch};

async fn servers_of(socket: &std::path::Path) -> anyhow::Result<jiyu_api::Servers> {
    client::servers(socket).await.map_err(crate::silence::explained)
}

pub async fn ls(all: bool, json: bool) -> anyhow::Result<ExitCode> {
    let servers = servers_of(&jiyu_platform::paths::control_socket()?).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&servers)?);
    } else {
        print!("{}", ls::ls(&servers, all));
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn register(port: Option<u16>, json: bool) -> anyhow::Result<ExitCode> {
    let Some(port) = port else {
        let ports = ties().await?;
        if json {
            println!("{}", serde_json::to_string_pretty(&ports)?);
            return Ok(ExitCode::SUCCESS);
        }
        return Ok(list_registered(&ports));
    };
    let dir = here()?;
    change_ties(jiyu_api::PortChange::Tie {
        port,
        dir: dir.clone(),
    })
    .await?;
    println!("Port {port} is tied to {}.", dir.display());
    println!("{}", waited_said(port, &wait_for_url(port).await));
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, PartialEq, Eq)]
enum Waited {
    Url(String),
    NotAssigned(String),
    NothingListens,
    NoDaemon(String),
}

fn waited_said(port: u16, waited: &Waited) -> String {
    match waited {
        Waited::Url(url) => url.clone(),
        Waited::NotAssigned(reason) => format!(
            "The tie is saved, but port {port} gets no URL: {}.",
            reason.trim_end_matches('.')
        ),
        Waited::NothingListens => format!(
            "Nothing listens on {port} yet. Its URL appears when something does; \
             `jiyu url` prints it."
        ),
        Waited::NoDaemon(cause) => format!(
            "The tie is saved, but the jiyu daemon is not running, so port {port} gets no URL \
             until it starts.\n{cause}"
        ),
    }
}

pub async fn unregister(port: Option<u16>, all: bool) -> anyhow::Result<ExitCode> {
    let before = ties().await?;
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
                crate::report::error(format!(
                    "Port {port} is not tied to any directory; `jiyu register` lists the ports that are."
                ));
                return Ok(ExitCode::FAILURE);
            }
            jiyu_api::PortChange::Untie { port }
        }
        (None, _) if here_now.is_empty() => {
            crate::report::error(format!(
                "No port is tied to {}; `jiyu register` lists the ports that are, and where.",
                dir.display()
            ));
            return Ok(ExitCode::FAILURE);
        }
        (None, true) => jiyu_api::PortChange::UntieAll { dir: dir.clone() },
        (None, false) => match here_now.as_slice() {
            [only] => jiyu_api::PortChange::Untie { port: *only },
            several => {
                crate::report::error(format!(
                    "Ports {} are tied to {}; name one, or pass --all.",
                    several.iter().map(u16::to_string).collect::<Vec<_>>().join(", "),
                    dir.display()
                ));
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

async fn ties() -> anyhow::Result<crate::registered::Ports> {
    let socket = jiyu_platform::paths::control_socket()?;
    let asked = async {
        let ports = client::ports(&socket).await?;
        Ok(crate::registered::Ports {
            ports: ports.into_iter().map(Into::into).collect(),
        })
    };
    client::or_offline(asked, || Ok(crate::registered::load())).await
}

/// With no daemon to ask, the file is written here: a tie made before
/// `jiyu daemon start` still counts.
async fn change_ties(change: jiyu_api::PortChange) -> anyhow::Result<Vec<jiyu_api::TiedPort>> {
    let socket = jiyu_platform::paths::control_socket()?;
    client::or_offline(client::tie_ports(&socket, &change), || {
        let mut ports = crate::registered::load();
        ports.apply(change.clone());
        crate::registered::save(&ports)?;
        Ok(jiyu_core::state::tied(&ports))
    })
    .await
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

fn here() -> anyhow::Result<std::path::PathBuf> {
    let dir = std::env::current_dir()?;
    Ok(std::fs::canonicalize(&dir).unwrap_or(dir))
}

async fn wait_for_url(port: u16) -> Waited {
    let Ok(socket) = jiyu_platform::paths::control_socket() else {
        return Waited::NothingListens;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        let mut excluded = None;
        match client::servers(&socket).await {
            Ok(servers) => {
                if let Some(server) = servers.running.iter().find(|s| s.port == port) {
                    return Waited::Url(server.url.clone());
                }
                excluded = servers
                    .excluded
                    .into_iter()
                    .find(|s| s.port == port)
                    .map(|s| s.reason);
            }
            Err(err) if err.is::<client::NoAnswer>() => {
                return Waited::NoDaemon(crate::silence::Cause::read().say());
            }
            Err(_) => {}
        }
        if std::time::Instant::now() >= deadline {
            return excluded.map_or(Waited::NothingListens, Waited::NotAssigned);
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

const URL_UNAVAILABLE: u8 = 3;
const URL_NOT_HERE: u8 = 4;
const URL_AMBIGUOUS: u8 = 5;

pub async fn url(all: bool, wait: Option<u64>) -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let here = jiyu_detect::git::place(&std::env::current_dir()?);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait.unwrap_or(0).min(86_400));
    loop {
        let servers = match client::servers(&socket).await {
            Ok(servers) => servers,
            Err(err) if err.is::<client::NoAnswer>() => {
                crate::report::failure(&crate::silence::explained(err));
                return Ok(ExitCode::from(URL_UNAVAILABLE));
            }
            Err(err) => return Err(crate::silence::explained(err)),
        };
        // An agent that reads this URL would hold one that reaches nothing, so
        // it gets the reason and a failure instead (#106).
        if let Some(blocked) = cli::unreachable(&servers) {
            eprintln!("{}", blocked.with_cause);
            return Ok(ExitCode::from(URL_UNAVAILABLE));
        }
        let choice = url::url(&servers, &here, all);
        let waits = matches!(choice, UrlChoice::Nothing | UrlChoice::StoppedOnly(_));
        if !waits || std::time::Instant::now() >= deadline {
            return Ok(said_url(choice));
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

fn said_url(choice: UrlChoice) -> ExitCode {
    match choice {
        UrlChoice::Urls(urls) => {
            for url in urls {
                println!("{url}");
            }
            ExitCode::SUCCESS
        }
        UrlChoice::StoppedOnly(urls) => {
            // One of them is this directory's own whenever anything is
            // (`url::url`), and then it is the only one printed, so the line
            // above it says one URL rather than a list (#192).
            let kept = if urls.len() == 1 {
                "Its URL is kept while it is stopped:"
            } else {
                "These URLs are kept while they are stopped:"
            };
            eprintln!("No dev server is running here. {kept}");
            print_urls(&urls);
            ExitCode::from(URL_NOT_HERE)
        }
        UrlChoice::Ambiguous(urls) => {
            eprintln!("Several dev servers run here; run this in one's directory, or pass --all:");
            print_urls(&urls);
            ExitCode::from(URL_AMBIGUOUS)
        }
        UrlChoice::Nothing => {
            eprintln!(
                "No dev server is running here. Start one here, or run `jiyu ls` to see what runs elsewhere."
            );
            ExitCode::from(URL_NOT_HERE)
        }
    }
}

fn print_urls(urls: &[String]) {
    for url in urls {
        eprintln!("  {url}");
    }
}

pub fn ca_cert(lan: bool) -> anyhow::Result<ExitCode> {
    let dir = if lan {
        let dir = crate::ca::network_dir()?;
        crate::ca::ensure_network(&dir)?;
        dir
    } else {
        let dir = crate::ca::dir()?;
        crate::ca::ensure(&dir, crate::tld::current())?;
        dir
    };
    let root = jiyu_pki::ca::root_path(&dir);
    let pem =
        std::fs::read_to_string(&root).map_err(|err| anyhow::anyhow!("reading {}: {err}", root.display()))?;
    print!("{pem}");
    Ok(ExitCode::SUCCESS)
}

/// `export` is for the whole shell and outlives the directory it was run
/// in, so the variables that replace the CA list are fenced to the
/// directories they are meant for, as the hook fences them (ADR 0009).
/// Outside those, what was left out is said on stderr rather than in the
/// output: the output is `eval`ed, and a user who ran the command
/// deliberately in a repository jiyu has not named yet would otherwise be
/// left to work out why Python still refuses the certificate (#187).
pub fn ca_env(shell: Option<Shell>) -> anyhow::Result<ExitCode> {
    let shell = shell
        .or_else(|| Shell::from_name(&std::env::var("SHELL").unwrap_or_default()))
        .unwrap_or(Shell::Bash);
    let files = ssr::Files::locate()?;
    ssr::ensure(&files)?;
    let here = std::env::current_dir().unwrap_or_default();
    let assigned = files.assigned_url_in(&here);
    let changes = files.changes(assigned, |name| std::env::var(name).ok());
    let bypass = ssr::proxy::bypass_here(crate::tld::current().as_str());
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
    if !crate::config::registers_trust() {
        let dir = crate::config::dir()?;
        let file = crate::config::locate(&dir).path.unwrap_or(dir);
        crate::report::error(format!(
            "`trust = false` in {} keeps jiyu's root CA out of the trust store; \
             take the line out to let `jiyu trust` register it.",
            file.display()
        ));
        return Ok(ExitCode::FAILURE);
    }
    let code = register_root(renew).await?;
    // Asking for the trust takes back a "no" from `jiyu init` or
    // `jiyu untrust`, so that losing it later is a fault that is announced.
    // Recorded once the root is in, because recording is also what has the
    // daemon check the trust again for `jiyu ls`.
    crate::choices::record(&[jiyu_core::health::Item::Trust], false).await?;
    Ok(code)
}

async fn register_root(renew: bool) -> anyhow::Result<ExitCode> {
    use jiyu_platform::trust;

    let dir = crate::ca::dir()?;
    if renew {
        return renew_ca(&dir).await;
    }
    crate::ca::ensure(&dir, crate::tld::current())?;
    let root = jiyu_pki::ca::root_path(&dir);
    if trust::is_trusted(&root)? {
        println!("jiyu's root CA is already trusted.");
        return Ok(ExitCode::SUCCESS);
    }
    if !trust::is_supported() {
        print!("{}", crate::ca::report(&crate::ca::Trusted::Unsupported, &root));
        return Ok(ExitCode::FAILURE);
    }

    let checked = match crate::ca::checked(&dir, crate::tld::current()) {
        Ok(checked) => checked,
        Err(rejected) => {
            print!("{}", crate::ca::report(&rejected, &root));
            return Ok(ExitCode::FAILURE);
        }
    };

    println!("Adding jiyu's root CA to the System keychain as a trusted root.");
    println!("It can only vouch for {}.", checked.scope().said());
    println!("Writing to the System keychain needs sudo, which will ask for your password.");
    // This command is the user asking for the trust directly, so a refusal
    // is its own failure and says so in the exit code — while still handing
    // over what to do by hand, which is what a `?` here never did (#186).
    let outcome = crate::ca::register(&checked, &root);
    print!("{}", crate::ca::report(&outcome, &root));
    if outcome.is_trusted() {
        println!("Browsers now accept jiyu's HTTPS URLs without a warning.");
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

pub async fn untrust() -> anyhow::Result<ExitCode> {
    use jiyu_platform::trust;

    // Recorded before the root goes, so that the daemon's next check finds
    // the user's choice rather than a lost trust to announce.
    crate::choices::record(&[jiyu_core::health::Item::Trust], true).await?;
    let installed = trust::installed(jiyu_pki::ca::ROOT_NAME);
    if installed.as_ref().is_ok_and(|hashes| !hashes.is_empty()) {
        println!("Taking jiyu's root CA out of the System keychain; sudo will ask for your password.");
    }
    let (said, done) = crate::ca::untrust(installed.map(|hashes| hashes.len()), || {
        trust::unregister(jiyu_pki::ca::ROOT_NAME)
    });
    println!("{said}");
    // Again, now that the root is gone, so that the daemon checks the trust
    // at once and `jiyu ls` does not wait for the hourly check.
    crate::choices::record(&[jiyu_core::health::Item::Trust], true).await?;
    Ok(if done {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// For a CA made by an older jiyu, which could vouch for `.local` and for
/// every address in 127.0.0.0/8. Nothing else needs it: the CA lasts ten
/// years and leaf certificates are made as they are needed.
///
/// The new CA is for the TLD in effect: switching to another one is
/// `jiyu doctor --fix`'s, which also restarts the daemon (ADR 0032).
async fn renew_ca(dir: &std::path::Path) -> anyhow::Result<ExitCode> {
    let root = jiyu_pki::ca::root_path(dir);
    print!("{}", renewing_said(jiyu_platform::trust::is_supported()));
    let tld = crate::tld::in_effect(crate::tld::configured(), dir);
    if let Err(err) = crate::ca::replace(dir, tld, true) {
        crate::report::error(crate::report::said(&err));
        return Ok(ExitCode::FAILURE);
    }
    let outcome = match crate::ca::checked(dir, tld) {
        Ok(checked) => {
            println!("The new CA can only vouch for {}.", checked.scope().said());
            crate::ca::register(&checked, &root)
        }
        Err(rejected) => rejected,
    };
    print!("{}", crate::ca::report(&outcome, &root));
    if let Err(err) = ssr::Files::locate().and_then(|files| files.write_bundle()) {
        crate::report::error(format!(
            "{}; Python, Ruby and curl keep the old CA in repositories until the daemon restarts",
            crate::report::said(&err)
        ));
    }
    println!("{}", daemon_takes_up_the_new_ca().await);
    if outcome.is_trusted() {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

fn renewing_said(trust_store: bool) -> &'static str {
    if trust_store {
        "Making a new CA that vouches only for jiyu's own names, and trusting it.\n\
         The old one is taken out of the System keychain first; sudo will ask for your password.\n"
    } else {
        "Making a new CA that vouches only for jiyu's own names.\n"
    }
}

async fn daemon_takes_up_the_new_ca() -> String {
    let Ok(socket) = jiyu_platform::paths::control_socket() else {
        return "It is used by the next daemon that starts.".to_owned();
    };
    takes_up_the_new_ca(&socket).await
}

pub async fn takes_up_the_new_ca(socket: &std::path::Path) -> String {
    match client::status(socket).await {
        Ok(status) if status.daemon_version == env!("CARGO_PKG_VERSION") => {
            "The running daemon takes it up within a few seconds; nothing else to do.".to_owned()
        }
        Ok(status) => format!(
            "The running daemon is jiyu {}, not this one, so it may keep serving the old CA; \
             run `jiyu doctor --fix` to restart it if URLs stay untrusted.",
            status.daemon_version
        ),
        Err(_) => "No daemon is running; the next one to start uses it.".to_owned(),
    }
}

pub async fn open() -> anyhow::Result<ExitCode> {
    let Some(url) = url_here().await? else {
        return Ok(ExitCode::FAILURE);
    };
    let (printed, failed) = after_opening(&url, jiyu_platform::desktop::open(&url));
    println!("{printed}");
    match failed {
        None => Ok(ExitCode::SUCCESS),
        Some(said) => {
            crate::report::error(said);
            Ok(ExitCode::FAILURE)
        }
    }
}

fn after_opening(url: &str, opened: std::io::Result<()>) -> (&str, Option<String>) {
    let failed = opened
        .err()
        .map(|err| format!("No browser was opened ({err}); open the URL above yourself."));
    (url, failed)
}

/// The URL of this worktree that `jiyu open` and `jiyu browser` open, or
/// `None` once the user has been told why there is none.
pub(crate) async fn url_here() -> anyhow::Result<Option<String>> {
    let servers = servers_of(&jiyu_platform::paths::control_socket()?).await?;
    // Opening a browser at a name that resolves to nothing tells the user
    // less than saying why there is nothing to open (#106).
    if let Some(blocked) = cli::unreachable(&servers) {
        eprintln!("{}", blocked.with_cause);
        if blocked.reach == jiyu_core::health::Reach::Nobody {
            return Ok(None);
        }
    }
    let here = jiyu_detect::git::place(&std::env::current_dir()?);
    let Opening { said, what } = opening(url::url(&servers, &here, false));
    if let Some(said) = said {
        eprintln!("{said}");
    }
    match what {
        Open::Url(url) => Ok(Some(url)),
        Open::OneOf(urls) => choose(&urls),
        Open::Nothing => Ok(None),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Opening {
    said: Option<String>,
    what: Open,
}

#[derive(Debug, PartialEq, Eq)]
enum Open {
    Url(String),
    OneOf(Vec<String>),
    Nothing,
}

/// What is not offered any more is every running URL on the machine. That
/// list is as long as the user has repositories open — other projects, other
/// agents' worktrees — and none of its entries is the one they asked about;
/// 「複数ある場合は…対応するものがなければ一覧から選ばせる」 is about the
/// servers of この Worktree, which is [`UrlChoice::Ambiguous`].
fn opening(choice: UrlChoice) -> Opening {
    let said = |text: &str| Some(text.to_owned());
    match choice {
        UrlChoice::Urls(urls) => Opening {
            said: None,
            // `url::url` answers `Urls` with at least one URL; an empty one
            // is nothing to open and nothing to say about it either.
            what: urls.into_iter().next().map_or(Open::Nothing, Open::Url),
        },
        UrlChoice::Ambiguous(urls) => Opening {
            said: None,
            what: Open::OneOf(urls),
        },
        UrlChoice::StoppedOnly(urls) => Opening {
            said: said(
                "No dev server is running here. Its URL is kept, and opening it gives jiyu's \
                 page, which turns into the app by itself when the dev server answers.",
            ),
            what: match urls.as_slice() {
                [only] => Open::Url(only.clone()),
                _ => Open::OneOf(urls),
            },
        },
        UrlChoice::Nothing => Opening {
            said: said(
                "No dev server is running here, and no URL is kept for this directory.\n\
                 Start a dev server here, or run `jiyu ls` to see what runs elsewhere.",
            ),
            what: Open::Nothing,
        },
    }
}

fn choose(urls: &[String]) -> anyhow::Result<Option<String>> {
    use std::io::{IsTerminal, Write};
    for (i, url) in urls.iter().enumerate() {
        eprintln!("  {}. {url}", i + 1);
    }
    if !std::io::stdin().is_terminal() {
        eprintln!("Run this in a terminal to choose one.");
        return Ok(None);
    }
    eprint!("Open which? [1-{}] ", urls.len());
    std::io::stderr().flush()?;
    Ok(read_pick(urls)?.cloned())
}

/// The item of a list numbered from 1 that the line typed next names;
/// anything else names none.
pub(crate) fn read_pick<T>(items: &[T]) -> anyhow::Result<Option<&T>> {
    use std::io::BufRead;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(answer
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|n| items.get(n.checked_sub(1)?)))
}

pub async fn watch() -> anyhow::Result<ExitCode> {
    use std::io::{BufRead, IsTerminal};

    let socket = jiyu_platform::paths::control_socket()?;
    let mut picks = watch::Picks::default();
    // The list `jiyu watch` opens with, and the one `l` prints, are the
    // `jiyu ls` list and say the same things — the branch each worktree is
    // on now among them, which the daemon reads as it answers. What follows
    // is a stream of events, and a branch switched under a running server is
    // not one: the daemon never learns of it, so there would be nothing to
    // raise the event from but a poll. `l` is how the user asks again.
    let servers = servers_of(&socket).await?;
    print!("{}", watch::watch_list(&servers, &mut picks));

    let (line_tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
    if std::io::stdin().is_terminal() {
        println!("\n{}", watch::WATCH_HELP);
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
                Some(streamed) => print!("{}", watch_output(&streamed, &socket, &mut picks).await?),
                None => break,
            },
            line = lines.recv(), if reading => match line {
                Some(line) => {
                    if let Some(command) = watch::watch_command(&line) {
                        pick(command, &mut picks, &socket).await?;
                    }
                }
                None => reading = false,
            },
        }
    }
    stream_ended(stream.await?)?;
    crate::report::error(
        "The jiyu daemon closed the connection; `jiyu doctor` says whether it is still running.",
    );
    Ok(ExitCode::FAILURE)
}

fn stream_ended(ended: anyhow::Result<()>) -> anyhow::Result<()> {
    match ended {
        Err(err) if err.is::<hyper::Error>() => Ok(()),
        ended => ended,
    }
}

pub async fn watch_output(
    streamed: &jiyu_api::Streamed,
    socket: &std::path::Path,
    picks: &mut watch::Picks,
) -> anyhow::Result<String> {
    match streamed {
        jiyu_api::Streamed::Event(event) => Ok(format!("{}\n", watch::watch_event_line(event, picks))),
        jiyu_api::Streamed::Lagged(lagged) => {
            let servers = servers_of(socket).await?;
            Ok(format!(
                "{}\n{}",
                watch::lagged_line(*lagged),
                watch::watch_list(&servers, picks)
            ))
        }
    }
}

async fn pick(
    command: watch::WatchCommand,
    picks: &mut watch::Picks,
    socket: &std::path::Path,
) -> anyhow::Result<()> {
    use watch::WatchCommand;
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
            let servers = servers_of(socket).await?;
            print!("{}", watch::watch_list(&servers, picks));
        }
        WatchCommand::Help => println!("{}", watch::WATCH_HELP),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use jiyu_api::{Place, RunningServer, Servers};

    use super::*;

    #[test]
    fn the_url_is_printed_whether_or_not_a_browser_opened() {
        let url = "https://main.shop.localhost";
        assert_eq!(after_opening(url, Ok(())), (url, None));

        let missing = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "running xdg-open: No such file or directory (os error 2)",
        );
        let (printed, failed) = after_opening(url, Err(missing));
        assert_eq!(printed, url);
        let failed = failed.expect("a browser that did not open is said");
        assert!(failed.contains("No browser was opened"), "{failed}");
        assert!(failed.contains("xdg-open"), "{failed}");
    }

    #[test]
    fn renewing_names_the_keychain_and_sudo_only_where_there_is_a_trust_store() {
        let mac = renewing_said(true);
        assert!(mac.contains("and trusting it"), "{mac}");
        assert!(mac.contains("System keychain"), "{mac}");
        assert!(mac.contains("sudo"), "{mac}");

        let linux = renewing_said(false);
        assert!(linux.starts_with("Making a new CA"), "{linux}");
        assert!(!linux.contains("trusting"), "{linux}");
        assert!(!linux.contains("keychain"), "{linux}");
        assert!(!linux.contains("sudo"), "{linux}");
    }

    #[test]
    fn the_json_list_of_ties_has_each_port_and_its_directory() {
        let mut ports = crate::registered::Ports::default();
        ports.add(3000, PathBuf::from("/src/shop"));
        ports.add(8080, PathBuf::from("/src/api"));
        assert_eq!(
            serde_json::to_value(&ports).unwrap(),
            serde_json::json!({
                "ports": [
                    { "port": 3000, "dir": "/src/shop" },
                    { "port": 8080, "dir": "/src/api" },
                ]
            })
        );
        assert_eq!(
            serde_json::to_value(crate::registered::Ports::default()).unwrap(),
            serde_json::json!({ "ports": [] })
        );
    }

    fn running(worktree: Option<&Path>, branch: Option<&str>) -> Servers {
        let dir = worktree.map_or_else(|| PathBuf::from("/src/scratch"), Path::to_path_buf);
        Servers {
            running: vec![RunningServer {
                url: "https://fix-cart.shop.localhost".into(),
                collides_with: None,
                branch_now: None,
                rejected: None,
                refused_upgrade: None,
                network_url: None,
                place: Place {
                    worktree: worktree.map(|w| w.display().to_string()),
                    repo: Some("shop".into()),
                    branch: branch.map(str::to_owned),
                    dir: dir.display().to_string(),
                },
                pid: 1,
                pids: vec![1],
                port: 5173,
                process_name: "node".into(),
            }],
            ..Servers::default()
        }
    }

    #[test]
    fn a_tie_made_without_a_daemon_says_so_rather_than_that_nothing_listens() {
        let cause = crate::silence::Cause::NeverInstalled.say();
        let said = waited_said(4000, &Waited::NoDaemon(cause.clone()));
        assert!(said.contains("The tie is saved"), "{said}");
        assert!(said.contains("daemon is not running"), "{said}");
        assert!(said.contains("port 4000"), "{said}");
        assert!(said.ends_with(&cause), "{said}");
        assert!(!said.contains("Nothing listens"), "{said}");
        let said = waited_said(4000, &Waited::NothingListens);
        assert!(said.starts_with("Nothing listens on 4000 yet"), "{said}");
    }

    #[test]
    fn a_tie_on_a_port_listed_as_not_assigned_says_why_rather_than_that_nothing_listens() {
        let said = waited_said(443, &Waited::NotAssigned("the jiyu daemon itself".into()));
        assert_eq!(
            said,
            "The tie is saved, but port 443 gets no URL: the jiyu daemon itself."
        );
        let said = waited_said(3000, &Waited::NotAssigned("still checking.".into()));
        assert_eq!(
            said,
            "The tie is saved, but port 3000 gets no URL: still checking."
        );
    }

    #[tokio::test]
    async fn an_event_stream_the_daemon_cuts_off_reads_as_the_daemon_closing_it() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("jiyu.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head).await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                      transfer-encoding: chunked\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let ended = client::events(&socket, |_| true).await;
        assert!(ended.is_err(), "a cut-off stream is an error to hyper");
        stream_ended(ended).expect("and the daemon closing the connection to watch");

        let refused = client::events(&tmp.path().join("none.sock"), |_| true).await;
        assert!(
            stream_ended(refused).is_err(),
            "no daemon at all is still an error"
        );
    }

    #[tokio::test]
    async fn a_socket_nobody_answers_ends_the_wait_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("jiyu.sock");
        let started = std::time::Instant::now();
        let err = client::servers(&socket).await.unwrap_err();
        assert!(err.is::<client::NoAnswer>(), "{err:#}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn open_reaches_the_url_this_worktree_keeps_while_it_is_stopped() {
        let url = "https://ruby.worktree-shop.localhost";
        let kept = opening(UrlChoice::StoppedOnly(vec![url.into()]));
        assert_eq!(kept.what, Open::Url(url.into()));
        // What the tab holds, said before it opens: a page, not the app yet.
        let said = kept.said.expect("the user is told what they will see");
        assert!(said.contains("No dev server is running here."), "{said}");
        assert!(said.contains("jiyu's page"), "{said}");

        // Several kept names and none of them this directory's own: the user
        // picks, and still nothing opens unasked.
        let several = vec!["https://web.shop.localhost".to_owned(), url.to_owned()];
        assert_eq!(
            opening(UrlChoice::StoppedOnly(several.clone())).what,
            Open::OneOf(several)
        );
    }

    #[test]
    fn open_offers_no_other_worktrees_url() {
        // Built here rather than read from the machine this runs on: a test
        // that asked Git about a directory would answer differently on the
        // CI's Linux, which is how #162 broke there.
        let shop = jiyu_core::server::Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some("main".into()),
            dir: PathBuf::from("/src/shop"),
            origin: jiyu_core::name::Origin::Plain { dir: String::new() },
            device: None,
        };
        let elsewhere = running(Some(Path::new("/src/other")), Some("main"));
        let here = crate::url::url(&elsewhere, &shop, false);
        assert_eq!(here, UrlChoice::Nothing, "nothing of this worktree's is running");

        let nothing = opening(here);
        assert_eq!(nothing.what, Open::Nothing);
        let said = nothing.said.expect("why there is nothing to open");
        assert!(!said.contains("https://"), "no other worktree's URL: {said}");
        assert!(said.contains("`jiyu ls`"), "where the others are: {said}");
    }
}
