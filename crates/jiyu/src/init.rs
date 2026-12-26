//! `jiyu init`, and `jiyu daemon start` / `stop`.
//!
//! Every step says what it will do and asks first; Enter takes the
//! recommended choice (requirements: `jiyu init`). Steps that need an
//! authorization dialog or a password run here, right after the user's
//! command, never from the daemon (ADR 0005).
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::Context;
use jiyu_platform::notify::Permission;
use jiyu_platform::service::{self, Ports};
use jiyu_platform::trust;

use jiyu_core::health::Item;

use crate::choices::Choices;
use crate::{ca, cli, client, notifications, ssr};

const START_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn init(assume_yes: bool) -> anyhow::Result<ExitCode> {
    let ask = Asker::new(assume_yes);
    println!("jiyu init sets up this machine once. Each step asks first; press Enter to accept.\n");

    let dir = ca::dir()?;
    ca::ensure(&dir, crate::tld::current())?;
    let root = jiyu_pki::ca::root_path(&dir);
    let store = TrustStore {
        supported: trust::is_supported(),
        // A `security` that cannot be run is a root that is not trusted,
        // and the step below says so in words. Leaving through here instead
        // would end the setup over the one part of it nothing else needs.
        trusted: trust::is_trusted(&root).unwrap_or(false),
        registers: crate::config::registers_trust(),
    };
    let checked = ca::checked(&dir, crate::tld::current());
    let scope = checked
        .as_ref()
        .map(|checked| checked.scope().said())
        .map_err(Clone::clone);
    let step = trust_step(
        &mut std::io::stdout(),
        &ask,
        &root,
        store,
        scope,
        &mut || match &checked {
            Ok(checked) => ca::register(checked, &root),
            Err(rejected) => rejected.clone(),
        },
    )?;
    if let Some(declined) = step.declined {
        Choices::set(&[Item::Trust], declined)?;
    }

    let home = crate::home()?;

    // Before the daemon is registered below, because the daemon reads the
    // resolver file when it starts (`crate::daemon::dns`).
    name_resolution_step(&ask)?;

    let hook_added = shell_hook_step(&ask, &home)?;

    let socket = jiyu_platform::paths::control_socket()?;
    if client::status(&socket).await.is_ok() && !service::is_loaded() {
        println!("! A jiyu daemon started by hand is running. Stop it (Ctrl+C) and run `jiyu init` again.");
        return Ok(ExitCode::FAILURE);
    }
    if ask.yes(&autostart_question())? {
        Choices::set(&[Item::Autostart, Item::StandardPorts], false)?;
        let ports = install_agent(&home, &socket).await?;
        match ports {
            Ports::Loopback | Ports::Ipv4Only => {
                println!("✓ jiyu starts at login and serves on ports 80 and 443.");
            }
            Ports::None if cfg!(target_os = "linux") => println!(
                "! jiyu starts at login, but has no ports 80 and 443.\n  \
                 It serves on 8480 and 8443 for now; `jiyu doctor` says why at any time."
            ),
            Ports::None => println!(
                "! jiyu starts at login, but launchd could not open ports 80 and 443: {}.\n  \
                 It serves on 8480 and 8443 for now; `jiyu doctor` says this again at any time.",
                crate::doctor::ports::explanation()
            ),
        }
        if ports == Ports::Ipv4Only {
            println!(
                "  {} could not open ::1, so names that resolve to IPv6 first may not connect.",
                if cfg!(target_os = "linux") {
                    "jiyu"
                } else {
                    service::MANAGER
                }
            );
        }
    } else {
        Choices::set(&[Item::Autostart, Item::StandardPorts], true)?;
        print!("{}", declined_start_said());
        return Ok(ExitCode::SUCCESS);
    }

    let notifies = notifications_step(&ask).await?;

    println!();
    match client::servers(&socket).await {
        Ok(servers) if !servers.running.is_empty() => {
            println!("Dev servers already running got these URLs:");
            print!("{}", urls(&servers));
        }
        _ => {}
    }
    let config = crate::config::dir()
        .ok()
        .and_then(|dir| crate::config::load(&dir).ok())
        .unwrap_or_default();
    print!(
        "{}",
        closing(
            config.open_in_browser,
            notifies && config.notifications,
            hook_added
        )
    );
    // Said last as well as where it happened, so that a run which finished
    // without the trust it asked for does not read as one where everything
    // worked (requirements: 縮退したまま成功したかのように振る舞わない).
    if !step.trusted && step.declined == Some(false) {
        println!(
            "Browsers warn about jiyu's certificates until its root CA is trusted; \
             `jiyu doctor` says how at any time."
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn autostart_question() -> String {
    let tld = crate::tld::current();
    if cfg!(target_os = "linux") {
        format!(
            "Start jiyu at login as a systemd user service, serving https://<name>.{tld} on ports \
             80 and 443? jiyu keeps its own copy of itself and lets only that copy bind ports \
             below 1024 (setcap cap_net_bind_service); sudo will ask for your password once."
        )
    } else {
        format!(
            "Start jiyu at login, serving https://<name>.{tld} on ports 80 and 443? \
             launchd opens the ports for jiyu, so no password is needed."
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct TrustStore {
    supported: bool,
    trusted: bool,
    registers: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct TrustStep {
    trusted: bool,
    /// What to record; `None` leaves the record alone, for a step the
    /// config decided rather than the user (ADR 0029).
    declined: Option<bool>,
}

fn trust_step(
    out: &mut impl Write,
    ask: &Asker,
    root: &Path,
    store: TrustStore,
    scope: Result<String, ca::Trusted>,
    register: &mut dyn FnMut() -> ca::Trusted,
) -> anyhow::Result<TrustStep> {
    if store.trusted {
        writeln!(out, "{}", ca::Trusted::Yes.said())?;
        return Ok(TrustStep {
            trusted: true,
            declined: Some(false),
        });
    }
    if !store.supported {
        // Not a failure, and not a question either: there is no keychain to
        // ask about and no password to ask for (requirements: 動作環境).
        write!(out, "{}", ca::report(&ca::Trusted::Unsupported, root))?;
        return Ok(TrustStep {
            trusted: false,
            declined: Some(false),
        });
    }
    if !store.registers {
        writeln!(
            out,
            "- Not registering jiyu's root CA, as `trust = false` in the config asks. \
             Browsers will warn about jiyu's certificates."
        )?;
        return Ok(TrustStep {
            trusted: false,
            declined: None,
        });
    }
    let scope = match scope {
        Ok(scope) => scope,
        Err(rejected) => {
            write!(out, "{}", ca::report(&rejected, root))?;
            return Ok(TrustStep {
                trusted: false,
                declined: Some(false),
            });
        }
    };
    if !ask.yes(&trust_question(&scope))? {
        // Remembered, so jiyu shows it as your choice and does not push you to fix it.
        writeln!(
            out,
            "- Skipped. Browsers will warn about jiyu's certificates until you run `jiyu trust`."
        )?;
        return Ok(TrustStep {
            trusted: false,
            declined: Some(true),
        });
    }
    let mut outcome = register();
    writeln!(out, "{}", outcome.said())?;
    // Asked before the steps by hand are printed, because the user is still
    // here and a password typed wrong is undone by typing it again.
    // Enter means no: a dialog answered with Cancel was answered, and
    // an unattended run has nobody to type a password anyway.
    if outcome.worth_asking_again() && ask.explicit_yes("Ask macOS once more?")? {
        outcome = register();
        writeln!(out, "{}", outcome.said())?;
    }
    write!(out, "{}", ca::advice(&outcome, root))?;
    Ok(TrustStep {
        trusted: outcome.is_trusted(),
        declined: Some(false),
    })
}

/// The scope comes from the CA itself rather than from a sentence written
/// out here, because this is the yes that the user cannot take back by
/// reading further: `ca/permitted` is written before the prompt but nobody
/// sees it until afterwards, so the prompt is the only account of the
/// mitigation ADR 0015 relies on (requirements: 権限境界, 既知の制約とリスク).
fn trust_question(scope: &str) -> String {
    format!(
        "Trust jiyu's root CA in the System keychain? It can only vouch for {scope}. \
         sudo will ask for your password."
    )
}

fn name_resolution_step(ask: &Asker) -> anyhow::Result<()> {
    let tld = crate::tld::current().as_str();
    let port = crate::daemon::dns::PORT;
    if crate::doctor::checks::resolves(tld) {
        Choices::set(&[Item::NameResolution], false)?;
        println!("✓ This machine resolves *.{tld} to loopback by itself; nothing to set up.");
        return Ok(());
    }
    if !jiyu_platform::resolver::is_supported() {
        println!(
            "! *.{tld} does not resolve here, and this OS has no /etc/resolver for jiyu to point \
             at its own DNS.\n  Chrome, Firefox, and Edge resolve the names themselves; Safari, \
             curl, and SSR need systemd-resolved, or `jiyu hosts add` once jiyu has given out \
             names."
        );
        return Ok(());
    }
    let file = jiyu_platform::resolver::path(tld);
    if jiyu_platform::resolver::points_at(tld, port) {
        Choices::set(&[Item::NameResolution], false)?;
        println!(
            "✓ {} already sends *.{tld} to jiyu's DNS; it answers once the daemon is running.",
            file.display()
        );
        return Ok(());
    }
    if let Err(refused) = jiyu_platform::resolver::may_write(tld, port) {
        println!("! *.{tld} does not resolve here: {refused}.");
        return Ok(());
    }
    if ask.yes(&format!(
        "*.{tld} does not resolve here. Write {} so those names go to jiyu's own DNS on \
         127.0.0.1 port {port}? It answers for .{tld} and nothing else, always with a loopback \
         address, and never forwards a query. sudo will ask for your password.",
        file.display()
    ))? {
        Choices::set(&[Item::NameResolution], false)?;
        jiyu_platform::resolver::install(tld, port)?;
        println!(
            "✓ {} sends *.{tld} to jiyu's DNS, which starts with the daemon.",
            file.display()
        );
    } else {
        // Remembered, so jiyu shows it as their choice rather than as a
        // fault to fix (requirements: 縮退と修復).
        Choices::set(&[Item::NameResolution], true)?;
        if crate::tld::current().browsers_resolve() {
            println!(
                "- Skipped. Chrome, Firefox, and Edge open jiyu's URLs anyway; Safari, curl, and SSR \
                 will not reach them until you run `jiyu doctor --fix`."
            );
        } else {
            println!("- Skipped. Nothing reaches jiyu's URLs until you run `jiyu doctor --fix`.");
        }
    }
    Ok(())
}

fn shell_hook_step(ask: &Asker, home: &Path) -> anyhow::Result<bool> {
    let shells = ssr::shells_in_use(home);
    if shells.is_empty() {
        println!(
            "- No zsh, bash, or fish setup found. For SSR, use `jiyu run -- <command>` or `jiyu ca-env`."
        );
        return Ok(false);
    }
    let missing: Vec<_> = shells
        .iter()
        .copied()
        .filter(|s| !ssr::is_installed(home, *s))
        .collect();
    if missing.is_empty() {
        Choices::set(&[Item::ShellHook], false)?;
        println!("✓ Dev servers started from your shells trust jiyu's CA for SSR.");
        return Ok(false);
    }
    let targets: Vec<String> = missing
        .iter()
        .map(|s| ssr::startup_file(home, *s).display().to_string())
        .collect();
    if ask.yes(&format!(
        "Add one line to {} so SSR in dev servers you start (Node.js, Bun, Deno, Python, Ruby, curl) \
         trusts jiyu's CA, and jiyu's own names skip a proxy configured in your environment? \
         Nothing changes for other certificates or other names.",
        targets.join(", ")
    ))? {
        Choices::set(&[Item::ShellHook], false)?;
        let lines = install_shell_hooks(home, &missing)?;
        if lines.all {
            println!(
                "✓ New shells set the CA variables and keep jiyu's names out of a proxy; \
                 terminals already open need a restart."
            );
        }
        Ok(lines.any)
    } else {
        Choices::set(&[Item::ShellHook], true)?;
        println!(
            "- Skipped. `jiyu run -- <command>` and `eval \"$(jiyu ca-env)\"` do the same when you need it."
        );
        Ok(false)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HookLines {
    pub any: bool,
    pub all: bool,
}

pub(crate) fn install_shell_hooks(home: &Path, shells: &[ssr::Shell]) -> anyhow::Result<HookLines> {
    let files = ssr::Files::locate()?;
    ssr::ensure(&files)?;
    files.write_hooks()?;
    add_hook_lines(&files, home, shells)
}

fn add_hook_lines(files: &ssr::Files, home: &Path, shells: &[ssr::Shell]) -> anyhow::Result<HookLines> {
    let mut lines = HookLines {
        any: false,
        all: true,
    };
    for shell in shells {
        match ssr::install(files, home, *shell)? {
            ssr::Installed::Added(path) => {
                lines.any = true;
                println!("  added a line to {}", path.display());
            }
            ssr::Installed::Managed { path, target, line } => {
                lines.all = false;
                let home_manager = shell.home_manager_option();
                println!(
                    "! {} lives in {}, so another tool manages it.\n  \
                     Add this line to its source (with home-manager, to {home_manager}):\n    {line}",
                    path.display(),
                    target.display(),
                );
            }
        }
    }
    Ok(lines)
}

async fn notifications_step(ask: &Asker) -> anyhow::Result<bool> {
    if !cfg!(target_os = "macos") {
        println!(
            "- jiyu shows no desktop notifications on this OS; `jiyu watch` shows new URLs as they come."
        );
        return Ok(false);
    }
    match notifications::query(false)? {
        None => {
            println!("! jiyu.app is missing, so jiyu cannot show notifications; run `jiyu doctor --fix`.");
            Ok(false)
        }
        Some(Permission::Allowed) => {
            crate::choices::record(&[Item::Notifications], false).await?;
            println!("✓ jiyu shows a notification when a dev server gets a new URL.");
            Ok(true)
        }
        Some(Permission::Denied) => {
            println!(
                "! Notifications from jiyu are turned off. Turn them on in System Settings > Notifications > jiyu."
            );
            Ok(false)
        }
        Some(Permission::NotDetermined) => {
            if ask.yes(
                "Show a notification when a dev server gets a new URL? Clicking it copies the URL. \
                 macOS will ask you to allow notifications from jiyu.",
            )? {
                crate::choices::record(&[Item::Notifications], false).await?;
                println!("  Answer macOS's prompt in the top right corner of the screen.");
                match notifications::query(true)? {
                    Some(Permission::Allowed) => {
                        println!("✓ jiyu shows a notification when a dev server gets a new URL.");
                        Ok(true)
                    }
                    Some(Permission::Denied) => {
                        println!(
                            "- Notifications stay off. Turn them on later in System Settings > Notifications > jiyu."
                        );
                        Ok(false)
                    }
                    _ => {
                        println!("  No answer yet; macOS keeps the prompt until you answer it.");
                        Ok(false)
                    }
                }
            } else {
                // The daemon is running by now and owns the file: written
                // here, the answer would be lost at its next save.
                crate::choices::record(&[Item::Notifications], true).await?;
                println!("- Skipped. `jiyu ls` and `jiyu watch` still show new URLs.");
                Ok(false)
            }
        }
    }
}

fn declined_start_said() -> String {
    format!(
        "- Skipped. Without {}, jiyu has no ports 80 and 443, so it gives out no URLs.\n  \
         Run `jiyu init` again, or `jiyu doctor --fix`, when you want jiyu.\n",
        service::MANAGER
    )
}

fn closing(opens: bool, notifies: bool, hook_added: bool) -> String {
    let mut out = format!(
        "That's all. Start a dev server as usual; within a few seconds jiyu gives it a URL{}{}.\n\
         `jiyu ls` lists the URLs, and `jiyu open` opens the one for the project you are in.\n",
        if opens {
            " and opens it in a background browser tab"
        } else {
            ""
        },
        if notifies { ", with a notification" } else { "" }
    );
    if hook_added {
        out.push_str("Restart terminals that were already open, so SSR in them trusts jiyu's CA.\n");
    }
    out
}

pub(crate) async fn install_agent(home: &Path, socket: &Path) -> anyhow::Result<Ports> {
    // Setting jiyu up is the user asking for a daemon, so the crashes of
    // whatever was here before are not held against the one about to start.
    crate::daemon::starts::clear();
    #[cfg(target_os = "linux")]
    let program = daemon_binary(true)?;
    #[cfg(not(target_os = "linux"))]
    let program = notifications::install_bundle()?;
    load_agent(home, socket, &program).await
}

#[cfg(target_os = "linux")]
fn daemon_binary(grant: bool) -> anyhow::Result<std::path::PathBuf> {
    use jiyu_platform::systemd;
    let exe = std::env::current_exe().context("finding the running jiyu binary")?;
    let copy = systemd::binary_path(&jiyu_platform::paths::data_dir()?);
    systemd::install_binary(&exe, &copy).with_context(|| format!("copying jiyu to {}", copy.display()))?;
    if grant && !systemd::binds_low_ports(&copy).unwrap_or(false) {
        println!(
            "  Letting {} bind ports 80 and 443 (setcap cap_net_bind_service=+ep); \
             sudo will ask for your password.",
            copy.display()
        );
        if let Err(err) = systemd::grant_low_ports(&copy)? {
            println!(
                "! {err}.\n  jiyu serves on 8480 and 8443 until `jiyu doctor --fix` tries again; \
                 setcap comes with libcap (libcap2-bin on Debian and Ubuntu)."
            );
        } else if !systemd::is_copy_of(&copy, &exe)? {
            anyhow::bail!(
                "{shown} changed while sudo ran, so the capability may be on another binary; \
                 check it with `getcap {shown}` and run `jiyu init` again",
                shown = copy.display()
            );
        }
    }
    Ok(copy)
}

#[cfg(target_os = "linux")]
pub(crate) async fn load_agent(home: &Path, socket: &Path, program: &Path) -> anyhow::Result<Ports> {
    let unit_path = service::definition_path(home);
    let units = unit_path.parent().expect("the unit has a directory");
    std::fs::create_dir_all(units).with_context(|| format!("creating {}", units.display()))?;
    let state = jiyu_platform::paths::state_dir()?;
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let unit = jiyu_platform::systemd::Unit {
        program: program.to_path_buf(),
        log: crate::logs::path()?,
        environment: environment(),
    };
    std::fs::write(&unit_path, unit.text()).with_context(|| format!("writing {}", unit_path.display()))?;
    if service::is_loaded() {
        stop_agent()?;
    }
    if let Err(err) = service::bootstrap(&unit_path)? {
        anyhow::bail!(
            "systemd refused to start {}: {err}; `jiyu doctor` checks what is in the way",
            unit_path.display()
        );
    }
    wait_for_daemon(socket).await?;
    Ok(if has_standard_ports(socket).await {
        Ports::Loopback
    } else {
        Ports::None
    })
}

#[cfg(target_os = "linux")]
async fn has_standard_ports(socket: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(servers) = client::servers(socket).await
            && let Some(row) = servers.health_of(Item::StandardPorts)
        {
            return row.ok;
        }
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Every route into this goes through launchd twice, because a plist is
/// read when the job is loaded and never afterwards: the job jiyu already
/// has is handed back before the new plist is asked for. That is what makes
/// this a daemon restart however it is reached — by `jiyu init`, by `jiyu
/// doctor --fix`, or by the daemon itself through the one-shot reloader
/// (`jiyu::daemon::retake`).
#[cfg(not(target_os = "linux"))]
pub(crate) async fn load_agent(home: &Path, socket: &Path, program: &Path) -> anyhow::Result<Ports> {
    let plist = service::definition_path(home);
    let agents = plist.parent().expect("the plist has a directory");
    std::fs::create_dir_all(agents).with_context(|| format!("creating {}", agents.display()))?;
    let state = jiyu_platform::paths::state_dir()?;
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let log = crate::logs::path()?;

    if service::is_loaded() {
        stop_agent()?;
    }
    let mut last_error = String::new();
    for ports in [Ports::Loopback, Ports::Ipv4Only, Ports::None] {
        let agent = service::Agent {
            program: program.to_path_buf(),
            ports,
            log: log.clone(),
            environment: environment(),
        };
        service::write_plist(&plist, &agent.plist())
            .with_context(|| format!("writing {}", plist.display()))?;
        match service::bootstrap(&plist)? {
            Ok(()) => {
                wait_for_daemon(socket).await?;
                // launchd gives its reason for refusing the sockets here
                // and nowhere else, while `jiyu doctor` runs much later,
                // against a daemon launchd started at some login. So the
                // reason is written down now or it is lost, and doctor is
                // back to guessing at what has the ports (#107).
                let refusal = (ports == Ports::None).then_some(last_error.as_str());
                if let Err(err) = crate::doctor::ports::record(refusal) {
                    tracing::warn!(
                        err = format!("{err:#}"),
                        "keeping launchd's reason for the ports failed"
                    );
                }
                return Ok(ports);
            }
            Err(err) => {
                tracing::debug!(?ports, %err, "loading the LaunchAgent failed");
                last_error = err;
            }
        }
    }
    anyhow::bail!(
        "launchd refused to load {}: {last_error}; `jiyu doctor` checks what is in the way",
        plist.display()
    )
}

/// It does not clear the record of starts. `jiyu init`, `jiyu daemon start`
/// and `jiyu doctor --fix` clear it because a person asking for a daemon is
/// a reason to try again; nothing here is a person, and a daemon that keeps
/// dying has to stay stopped (`jiyu::daemon::starts`).
pub async fn reload() -> anyhow::Result<ExitCode> {
    let home = crate::home()?;
    if !service::definition_path(&home).exists() {
        anyhow::bail!(
            "jiyu is not set up to start at login; there is no LaunchAgent to load again. Run `jiyu init`."
        );
    }
    let socket = jiyu_platform::paths::control_socket()?;
    // The binary launchd must run is the one launchd is running here: the
    // copy inside jiyu.app, which this job was given in its own plist.
    let program = std::env::current_exe()?;
    let ports = load_agent(&home, &socket, &program).await?;
    match ports {
        Ports::None => tracing::warn!(
            reason = %crate::doctor::ports::explanation(),
            "launchd would not open ports 80 and 443 after all; jiyu is serving on its fallback ports again"
        ),
        opened => tracing::info!(?opened, "jiyu has ports 80 and 443 again"),
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn start() -> anyhow::Result<ExitCode> {
    let home = crate::home()?;
    let plist = service::definition_path(&home);
    if !plist.exists() {
        eprintln!("jiyu is not set up to start at login yet. Run `jiyu init`.");
        return Ok(ExitCode::FAILURE);
    }
    let socket = jiyu_platform::paths::control_socket()?;
    let loaded = service::is_loaded();
    let answering = client::status(&socket).await.is_ok();
    match starting(loaded, answering) {
        Starting::AlreadyRunning => {
            println!("The jiyu daemon is already running.");
            return Ok(ExitCode::SUCCESS);
        }
        Starting::ByHand => {
            eprintln!(
                "A jiyu daemon started with `jiyu daemon run` is running, and {} cannot start one \
                 beside it; stop it with Ctrl-C where it runs, then run `jiyu daemon start` again.",
                service::MANAGER
            );
            return Ok(ExitCode::FAILURE);
        }
        Starting::Reload => stop_agent()?,
        Starting::Load => {}
    }
    // This is the user saying to try again, so a daemon that stopped itself
    // starts with a clean record rather than stopping again at once.
    crate::daemon::starts::clear();
    // launchd runs the copy of jiyu inside jiyu.app, not the jiyu on PATH
    // (ADR 0019). Nothing else replaces that copy, so without this a start
    // after an upgrade brings the old daemon back however often it is run.
    #[cfg(target_os = "linux")]
    {
        let grant = !Choices::load()?.declined.contains(&Item::StandardPorts);
        if let Err(err) = daemon_binary(grant) {
            eprintln!(
                "! jiyu's own copy could not be refreshed ({err:#}); the daemon starts on the one it has."
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    match notifications::refresh_bundle() {
        Ok(true) => println!("jiyu.app now holds this jiyu; the daemon starts on it."),
        Ok(false) => {}
        Err(err) => eprintln!(
            "! jiyu.app could not be built again ({err:#}); \
             the daemon starts on the jiyu it already holds."
        ),
    }
    if let Err(err) = service::bootstrap(&plist)? {
        anyhow::bail!(
            "{} refused to start jiyu: {err}; `jiyu doctor --fix` registers the daemon again",
            service::MANAGER
        );
    }
    wait_for_daemon(&socket).await?;
    println!("The jiyu daemon is running.");
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, PartialEq, Eq)]
enum Starting {
    AlreadyRunning,
    ByHand,
    Reload,
    Load,
}

fn starting(loaded: bool, answering: bool) -> Starting {
    match (loaded, answering) {
        (true, true) => Starting::AlreadyRunning,
        (false, true) => Starting::ByHand,
        (true, false) => Starting::Reload,
        (false, false) => Starting::Load,
    }
}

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
    let refused = service::bootout()?;
    booted_out(refused, service::is_loaded())
}

/// `launchctl bootout` fails when there is no job to boot out, and that is
/// a race rather than a problem: `is_loaded` and the bootout are two
/// commands, and launchd can finish tearing the job down between them.
/// Seen on this Mac, where `jiyu daemon stop` followed at once by `jiyu
/// daemon start` left the second refusing to start at all with
/// `Boot-out failed: 3: No such process`.
fn booted_out(refused: Result<(), String>, still_loaded: bool) -> anyhow::Result<()> {
    if let Err(err) = refused
        && still_loaded
    {
        anyhow::bail!(
            "{} refused to stop jiyu: {err}; `jiyu doctor` shows the state of its job",
            service::MANAGER
        );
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
    let log = crate::logs::path()?;
    anyhow::bail!(
        "the jiyu daemon did not answer within {} seconds of starting; `jiyu logs` shows what it wrote ({}), \
         and `jiyu doctor` checks the rest",
        START_TIMEOUT.as_secs(),
        log.display()
    )
}

pub(crate) fn environment() -> Vec<(String, String)> {
    ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"]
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
    pub(crate) fn new(assume_yes: bool) -> Self {
        Self {
            assume_yes: assume_yes || !std::io::stdin().is_terminal(),
        }
    }

    pub(crate) fn yes(&self, question: &str) -> anyhow::Result<bool> {
        self.ask(question, true)
    }

    /// Asks a yes/no question; Enter means no. For turning on something the
    /// user turned down before, which must not happen without an explicit
    /// answer (requirements: jiyu doctor).
    pub(crate) fn explicit_yes(&self, question: &str) -> anyhow::Result<bool> {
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
/// The running servers' URLs alone, for the end of `jiyu init`: it has
/// already said how each of its steps went, and the daemon's table can still
/// hold what it saw before them (#330).
pub fn urls(servers: &jiyu_api::Servers) -> String {
    let rows: Vec<cli::Row> = servers
        .running
        .iter()
        .map(|server| {
            cli::Row::new(
                [server.url.clone()]
                    .into_iter()
                    .chain(cli::place_cells(&server.place)),
            )
        })
        .collect();
    cli::table(&rows)
}

#[cfg(test)]
mod tests {
    use jiyu_api::Servers;

    use super::*;

    #[test]
    fn a_line_added_for_one_shell_counts_though_another_shell_is_managed_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(elsewhere.join("fish/conf.d")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join(".config")).unwrap();
        std::fs::write(home.join(".bashrc"), "alias ll='ls -l'\n").unwrap();
        let files = ssr::Files::new(&dir.path().join("data"));
        files.write_hooks().unwrap();

        let lines = add_hook_lines(&files, &home, &[ssr::Shell::Bash, ssr::Shell::Fish]).unwrap();

        assert_eq!(
            lines,
            HookLines {
                any: true,
                all: false
            }
        );
        assert!(ssr::is_installed(&home, ssr::Shell::Bash));
        assert!(!elsewhere.join("fish/conf.d/jiyu.fish").exists());
    }
    use crate::cli::fixtures::{broken, monorepo};

    const ROOT: &str = "/data/ca/root.pem";
    const SCOPE: &str = "names under .localhost and for the loopback addresses";

    fn unattended() -> Asker {
        Asker { assume_yes: true }
    }

    fn run_step(ask: &Asker, store: TrustStore, outcome: &ca::Trusted) -> (TrustStep, String, usize) {
        let mut said = Vec::new();
        let mut asked = 0;
        let step = trust_step(
            &mut said,
            ask,
            Path::new(ROOT),
            store,
            Ok(SCOPE.to_owned()),
            &mut || {
                asked += 1;
                outcome.clone()
            },
        )
        .expect("the setup carries on");
        (step, String::from_utf8(said).expect("the report is text"), asked)
    }

    #[test]
    fn no_refusal_from_the_os_ends_the_setup() {
        let store = TrustStore {
            supported: true,
            trusted: false,
            registers: true,
        };
        // Not `Unsupported`, which no macOS answers and which has its own
        // test below: there the question is never put at all.
        for outcome in [
            ca::Trusted::Refused("`sudo security add-trusted-cert` did not succeed (1)".to_owned()),
            ca::Trusted::Unavailable("running `security` failed: no such file".to_owned()),
            ca::Trusted::NotYet,
        ] {
            let (step, said, asked) = run_step(&unattended(), store, &outcome);
            assert_eq!(
                step,
                TrustStep {
                    trusted: false,
                    // The user said yes to the question and something else
                    // said no, so this is a fault to fix rather than their
                    // choice: `jiyu doctor` goes on reporting it.
                    declined: Some(false),
                },
                "{outcome:?}"
            );
            assert!(said.contains(ROOT), "{said}");
            assert!(said.contains("Keychain Access"), "{said}");
            // The dialog is not put up a second time where nobody is there
            // to answer it.
            assert_eq!(asked, 1, "{outcome:?}");
        }
    }

    #[test]
    fn an_os_without_a_trust_store_is_not_asked_and_does_not_fail() {
        let store = TrustStore {
            supported: false,
            trusted: false,
            registers: true,
        };
        let (step, said, asked) = run_step(&unattended(), store, &ca::Trusted::Unsupported);
        assert_eq!(
            step,
            TrustStep {
                trusted: false,
                declined: Some(false)
            }
        );
        assert_eq!(asked, 0);
        assert!(!said.contains('!'), "{said}");
        assert!(!said.contains("sudo"), "{said}");
        assert!(said.contains(ROOT), "{said}");
    }

    #[test]
    fn a_root_the_os_already_trusts_is_not_registered_again() {
        let store = TrustStore {
            supported: true,
            trusted: true,
            registers: true,
        };
        let (step, said, asked) = run_step(&unattended(), store, &ca::Trusted::Yes);
        assert!(step.trusted && step.declined == Some(false));
        assert_eq!(asked, 0);
        assert!(said.starts_with('✓'), "{said}");
    }

    #[test]
    fn the_setting_not_to_register_is_honoured_without_a_question() {
        let store = TrustStore {
            supported: true,
            trusted: false,
            registers: false,
        };
        let (step, said, asked) = run_step(&unattended(), store, &ca::Trusted::Yes);
        // Nothing recorded: taking the line out leaves no "no" behind.
        assert_eq!(
            step,
            TrustStep {
                trusted: false,
                declined: None
            }
        );
        assert_eq!(asked, 0);
        assert!(said.contains("trust = false"), "{said}");
        assert!(!said.contains("sudo"), "{said}");
    }

    #[test]
    fn declining_start_at_login_says_there_are_no_urls_and_how_to_turn_it_on() {
        let said = declined_start_said();
        assert!(said.contains("no ports 80 and 443"), "{said}");
        assert!(said.contains("no URLs"), "{said}");
        assert!(said.contains("`jiyu doctor --fix`"), "{said}");
        assert!(said.contains("`jiyu init`"), "{said}");
        assert!(!said.contains("daemon run"), "{said}");
        assert!(said.contains(service::MANAGER), "{said}");
    }

    #[test]
    fn the_closing_lines_say_how_to_see_the_first_url() {
        let said = closing(true, true, true);
        assert!(said.contains("`jiyu ls`"), "{said}");
        assert!(said.contains("`jiyu open`"), "{said}");
        assert!(
            said.contains("background browser tab, with a notification"),
            "{said}"
        );
        assert!(said.contains("Restart terminals"), "{said}");
        assert!(said.lines().count() <= 3, "{said}");

        let said = closing(true, false, false);
        assert!(!said.contains("notification"), "{said}");
        assert!(!said.contains("Restart terminals"), "{said}");
    }

    #[test]
    fn the_closing_lines_promise_no_tab_or_notification_the_config_turns_off() {
        let said = closing(false, false, false);
        assert!(
            said.starts_with(
                "That's all. Start a dev server as usual; within a few seconds jiyu gives it a URL.\n"
            ),
            "{said}"
        );
        assert!(!said.contains("browser tab"), "{said}");
        assert!(!said.contains("notification"), "{said}");

        let said = closing(false, true, false);
        assert!(said.contains("gives it a URL, with a notification."), "{said}");
        assert!(!said.contains("browser tab"), "{said}");
    }

    #[test]
    fn a_job_launchd_no_longer_holds_is_stopped_however_it_says_so() {
        let gone = Err("Boot-out failed: 3: No such process".to_owned());
        assert!(booted_out(gone.clone(), false).is_ok());

        let err = booted_out(gone, true).expect_err("a refusal that left the job loaded");
        assert!(err.to_string().contains("No such process"), "{err}");

        assert!(booted_out(Ok(()), false).is_ok());
    }

    #[test]
    fn start_leaves_a_running_daemon_alone_and_refuses_beside_one_run_by_hand() {
        assert_eq!(starting(true, true), Starting::AlreadyRunning);
        assert_eq!(starting(true, false), Starting::Reload);
        assert_eq!(starting(false, false), Starting::Load);
        assert_eq!(starting(false, true), Starting::ByHand);
    }

    #[test]
    fn a_root_jiyu_did_not_make_is_never_put_to_the_user_or_to_sudo() {
        let store = TrustStore {
            supported: true,
            trusted: false,
            registers: true,
        };
        let rejected = ca::Trusted::Rejected("the root has no name constraints".to_owned());
        let mut said = Vec::new();
        let step = trust_step(
            &mut said,
            &unattended(),
            Path::new(ROOT),
            store,
            Err(rejected),
            &mut || panic!("a rejected root reached the registration"),
        )
        .expect("the setup carries on");
        let said = String::from_utf8(said).unwrap();
        assert!(!step.trusted);
        assert_eq!(step.declined, Some(false));
        assert!(said.contains("no name constraints"), "{said}");
        assert!(!said.contains("add-trusted-cert"), "{said}");
    }

    #[test]
    fn the_trust_prompt_offers_nothing_the_ca_cannot_vouch_for() {
        let dir = tempfile::tempdir().unwrap();
        jiyu_pki::ca::generate(dir.path(), &["localhost"]).unwrap();
        let permitted = jiyu_pki::ca::permitted(dir.path()).expect("a new CA writes down its scope");

        let checked = ca::checked(dir.path(), crate::tld::Tld::LOCALHOST).expect("jiyu's own root");
        let question = trust_question(&checked.scope().said());
        let names: Vec<&str> = question
            .split_whitespace()
            .map(|word| word.trim_end_matches(['.', ',']))
            .filter(|word| word.starts_with('.') && word.len() > 1)
            .collect();
        assert!(!names.is_empty(), "the prompt names no scope at all: {question}");
        for name in names {
            let entry = format!("dns:{}", name.trim_start_matches('.'));
            assert!(
                permitted.lines().any(|line| line == entry),
                "the prompt offers {name}, which the CA cannot vouch for:\n{permitted}"
            );
        }
    }

    #[test]
    fn urls_leaves_the_problems_to_ls() {
        let servers = Servers {
            health: vec![broken(Item::Notifications, false)],
            ..monorepo()
        };
        let out = urls(&servers);
        assert_eq!(
            out,
            "https://main.shop.localhost      shop  main\n\
             https://api.main.shop.localhost  shop  main\n"
        );
        assert!(!out.contains('!'));
    }
}
