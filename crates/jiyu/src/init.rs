//! `jiyu init`, and `jiyu daemon start` / `stop`.
//!
//! Every step says what it will do and asks first; Enter takes the
//! recommended choice (requirements: `jiyu init`). Steps that need an
//! authorization dialog or a password run here, right after the user's
//! command, never from the daemon (ADR 0005).

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use jiyu_platform::notify::Permission;
use jiyu_platform::service::{self, Agent, Ports};
use jiyu_platform::trust;

use jiyu_core::health::Item;

use crate::choices::Choices;
use crate::{ca, cli, client, notifications};

/// How long to wait for the daemon to answer after launchd starts it.
const START_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn init(assume_yes: bool) -> anyhow::Result<ExitCode> {
    let ask = Asker::new(assume_yes);
    println!("jiyu init sets up this machine once. Each step asks first; press Enter to accept.\n");

    // 1. The CA and trusting it.
    let dir = ca::dir()?;
    ca::ensure(&dir)?;
    let root = jiyu_pki::ca::root_path(&dir);
    if trust::is_trusted(&root)? {
        println!("✓ jiyu's root CA is trusted.");
        Choices::set(&[Item::Trust], false)?;
    } else if ask.yes(
        "Trust jiyu's root CA in the System keychain? It can only vouch for names under \
         .localhost and .local and for loopback addresses. sudo will ask for your password.",
    )? {
        Choices::set(&[Item::Trust], false)?;
        trust::register(&root)?;
        if trust::is_trusted(&root)? {
            println!("✓ jiyu's root CA is trusted.");
        } else {
            println!("! macOS does not report the CA as trusted yet; run `jiyu trust` again later.");
        }
    } else {
        // Remembered, so jiyu shows it as your choice and does not push you to fix it.
        Choices::set(&[Item::Trust], true)?;
        println!("- Skipped. Browsers will warn about jiyu's certificates until you run `jiyu trust`.");
    }

    // 2. Starting at login, on the standard ports.
    let socket = jiyu_platform::paths::control_socket()?;
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
    if client::status(&socket).await.is_ok() && !service::is_loaded() {
        println!("! A jiyu daemon started by hand is running. Stop it (Ctrl+C) and run `jiyu init` again.");
        return Ok(ExitCode::FAILURE);
    }
    if ask.yes(
        "Start jiyu at login, serving https://<name>.localhost on ports 80 and 443? \
         launchd opens the ports for jiyu, so no password is needed.",
    )? {
        Choices::set(&[Item::Autostart, Item::StandardPorts], false)?;
        let ports = install_agent(&home, &socket).await?;
        match ports {
            Ports::Loopback | Ports::Ipv4Only => {
                println!("✓ jiyu starts at login and serves on ports 80 and 443.")
            }
            Ports::None => println!(
                "! jiyu starts at login, but launchd could not open ports 80 and 443 (another program may use them).\n  \
                 It serves on 8480 and 8443 for now; `jiyu doctor` shows what is using the ports."
            ),
        }
        if ports == Ports::Ipv4Only {
            println!("  launchd could not open ::1, so names that resolve to IPv6 first may not connect.");
        }
    } else {
        Choices::set(&[Item::Autostart, Item::StandardPorts], true)?;
        println!("- Skipped. Run `jiyu daemon run` yourself when you want jiyu.");
        return Ok(ExitCode::SUCCESS);
    }

    // 3. Notifications.
    notifications_step(&ask)?;

    // 4. What is already running.
    println!();
    match client::servers(&socket).await {
        Ok(servers) if !servers.running.is_empty() => {
            println!("Dev servers already running got these URLs:");
            print!("{}", cli::ls(&servers, false));
        }
        _ => {}
    }
    println!("That's all. Start your dev servers as usual; each gets its URL within a few seconds.");
    Ok(ExitCode::SUCCESS)
}

/// Asks macOS, through jiyu.app, to let jiyu notify.
fn notifications_step(ask: &Asker) -> anyhow::Result<()> {
    match notifications::query(false)? {
        None => {
            println!("! jiyu.app is missing, so jiyu cannot show notifications; run `jiyu doctor --fix`.")
        }
        Some(Permission::Allowed) => {
            Choices::set(&[Item::Notifications], false)?;
            println!("✓ jiyu shows a notification when a dev server gets a new URL.");
        }
        Some(Permission::Denied) => println!(
            "! Notifications from jiyu are turned off. Turn them on in System Settings > Notifications > jiyu."
        ),
        Some(Permission::NotDetermined) => {
            if ask.yes(
                "Show a notification when a dev server gets a new URL? Clicking it copies the URL. \
                 macOS will ask you to allow notifications from jiyu.",
            )? {
                Choices::set(&[Item::Notifications], false)?;
                println!("  Answer macOS's prompt in the top right corner of the screen.");
                match notifications::query(true)? {
                    Some(Permission::Allowed) => {
                        println!("✓ jiyu shows a notification when a dev server gets a new URL.")
                    }
                    Some(Permission::Denied) => println!(
                        "- Notifications stay off. Turn them on later in System Settings > Notifications > jiyu."
                    ),
                    _ => println!("  No answer yet; macOS keeps the prompt until you answer it."),
                }
            } else {
                Choices::set(&[Item::Notifications], true)?;
                println!("- Skipped. `jiyu ls` and `jiyu watch` still show new URLs.");
            }
        }
    }
    Ok(())
}

/// Writes the LaunchAgent and loads it, asking launchd for the standard
/// ports on both loopbacks first, then IPv4 only, then none. Returns what
/// worked.
pub(crate) async fn install_agent(home: &Path, socket: &Path) -> anyhow::Result<Ports> {
    let plist = service::plist_path(home);
    std::fs::create_dir_all(plist.parent().expect("the plist has a directory"))?;
    let state = jiyu_platform::paths::state_dir()?;
    std::fs::create_dir_all(&state)?;
    let log = state.join("daemon.log");

    if service::is_loaded() {
        stop_agent()?;
    }
    // The daemon runs as jiyu.app, so its notifications come from jiyu (ADR 0019).
    let program = notifications::install_bundle()?;
    let mut last_error = String::new();
    for ports in [Ports::Loopback, Ports::Ipv4Only, Ports::None] {
        let agent = Agent {
            program: program.clone(),
            ports,
            log: log.clone(),
            environment: environment(),
        };
        std::fs::write(&plist, agent.plist())?;
        match service::bootstrap(&plist)? {
            Ok(()) => {
                wait_for_daemon(socket).await?;
                return Ok(ports);
            }
            Err(err) => {
                tracing::debug!(?ports, %err, "loading the LaunchAgent failed");
                last_error = err;
            }
        }
    }
    anyhow::bail!("launchd refused to load {}: {last_error}", plist.display())
}

pub async fn start() -> anyhow::Result<ExitCode> {
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
    let plist = service::plist_path(&home);
    if !plist.exists() {
        eprintln!("jiyu is not set up to start at login yet. Run `jiyu init`.");
        return Ok(ExitCode::FAILURE);
    }
    if service::is_loaded() {
        println!("The jiyu daemon is already running.");
        return Ok(ExitCode::SUCCESS);
    }
    if let Err(err) = service::bootstrap(&plist)? {
        anyhow::bail!("launchd refused to start jiyu: {err}");
    }
    wait_for_daemon(&jiyu_platform::paths::control_socket()?).await?;
    println!("The jiyu daemon is running.");
    Ok(ExitCode::SUCCESS)
}

/// Stops the daemon. It still starts at the next login.
pub fn stop() -> anyhow::Result<ExitCode> {
    if !service::is_loaded() {
        println!("The jiyu daemon started at login is not running.");
        return Ok(ExitCode::SUCCESS);
    }
    stop_agent()?;
    println!("Stopped. jiyu starts again at your next login, or with `jiyu daemon start`.");
    Ok(ExitCode::SUCCESS)
}

fn stop_agent() -> anyhow::Result<()> {
    if let Err(err) = service::bootout()? {
        anyhow::bail!("launchd refused to stop jiyu: {err}");
    }
    Ok(())
}

async fn wait_for_daemon(socket: &Path) -> anyhow::Result<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if client::status(socket).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let log = jiyu_platform::paths::state_dir()?.join("daemon.log");
    anyhow::bail!("the jiyu daemon did not start; see {}", log.display())
}

/// Variables the daemon needs to see as this shell does. A LaunchAgent does
/// not inherit the shell's environment (docs/design/README.md).
fn environment() -> Vec<(String, String)> {
    ["XDG_DATA_HOME", "XDG_STATE_HOME"]
        .into_iter()
        .filter_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|v| v.starts_with('/'))
                .map(|v| (key.to_owned(), v))
        })
        .collect()
}

pub(crate) struct Asker {
    pub assume_yes: bool,
}

impl Asker {
    /// For a terminal, asks; otherwise, or with `--yes`, takes the default.
    pub fn new(assume_yes: bool) -> Self {
        Self {
            assume_yes: assume_yes || !std::io::stdin().is_terminal(),
        }
    }

    /// Asks a yes/no question; Enter means yes.
    pub fn yes(&self, question: &str) -> anyhow::Result<bool> {
        self.ask(question, true)
    }

    /// Asks a yes/no question; Enter means no. For turning on something the
    /// user turned down before, which must not happen without an explicit
    /// answer (requirements: jiyu doctor).
    pub fn explicit_yes(&self, question: &str) -> anyhow::Result<bool> {
        self.ask(question, false)
    }

    fn ask(&self, question: &str, default: bool) -> anyhow::Result<bool> {
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        if self.assume_yes {
            let answer = if default { "y" } else { "n" };
            println!("{question} {hint} {answer}");
            return Ok(default);
        }
        print!("{question} {hint} ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        Ok(match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => true,
            "n" | "no" => false,
            _ => default,
        })
    }
}
