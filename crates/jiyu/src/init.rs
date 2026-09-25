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

use jiyu_platform::notify::Permission;
use jiyu_platform::service::{self, Agent, Ports};
use jiyu_platform::trust;

use jiyu_core::health::Item;

use crate::choices::Choices;
use crate::{ca, cli, client, notifications, ssr};

/// How long to wait for the daemon to answer after launchd starts it.
const START_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn init(assume_yes: bool) -> anyhow::Result<ExitCode> {
    let ask = Asker::new(assume_yes);
    println!("jiyu init sets up this machine once. Each step asks first; press Enter to accept.\n");

    // 1. The CA and trusting it.
    let dir = ca::dir()?;
    ca::ensure(&dir)?;
    let root = jiyu_pki::ca::root_path(&dir);
    let store = TrustStore {
        supported: trust::is_supported(),
        // A `security` that cannot be run is a root that is not trusted,
        // and the step below says so in words. Leaving through here instead
        // would end the setup over the one part of it nothing else needs.
        trusted: trust::is_trusted(&root).unwrap_or(false),
    };
    let step = trust_step(&mut std::io::stdout(), &ask, &root, store, &mut || {
        ca::register(&root)
    })?;
    Choices::set(&[Item::Trust], step.declined)?;

    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;

    // 2. Name resolution, where this machine does not do it by itself.
    // Before the daemon is registered below, because the daemon reads the
    // resolver file when it starts (`crate::daemon::dns`).
    name_resolution_step(&ask)?;

    // 3. CA variables for SSR, through the shell hook.
    shell_hook_step(&ask, &home)?;

    // 4. Starting at login, on the standard ports.
    let socket = jiyu_platform::paths::control_socket()?;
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
                println!("✓ jiyu starts at login and serves on ports 80 and 443.");
            }
            Ports::None => println!(
                "! jiyu starts at login, but launchd could not open ports 80 and 443: {}.\n  \
                 It serves on 8480 and 8443 for now; `jiyu doctor` says this again at any time.",
                crate::doctor::ports::explanation()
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

    // 5. Notifications.
    notifications_step(&ask).await?;

    // 6. What is already running.
    println!();
    match client::servers(&socket).await {
        Ok(servers) if !servers.running.is_empty() => {
            println!("Dev servers already running got these URLs:");
            print!("{}", cli::ls(&servers, false));
        }
        _ => {}
    }
    println!("That's all. Start your dev servers as usual; each gets its URL within a few seconds.");
    // Said last as well as where it happened, so that a run which finished
    // without the trust it asked for does not read as one where everything
    // worked (requirements: 縮退したまま成功したかのように振る舞わない).
    if !step.trusted {
        println!(
            "Browsers warn about jiyu's certificates until its root CA is trusted; \
             `jiyu doctor` says how at any time."
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// What the machine says about jiyu's root CA before anything is asked of
/// it.
#[derive(Clone, Copy, Debug)]
struct TrustStore {
    /// Whether this OS has a trust store jiyu knows how to register with.
    supported: bool,
    /// Whether it already trusts the root.
    trusted: bool,
}

/// What came of the first step, for the steps and the closing lines after it.
#[derive(Debug, PartialEq, Eq)]
struct TrustStep {
    trusted: bool,
    /// Whether the user turned the registration down, which is the one
    /// answer jiyu remembers as their choice and stops asking about
    /// (requirements: 縮退と修復).
    ///
    /// A registration that was asked for and refused is not this. The exit
    /// status cannot tell a cancelled dialog from an MDM policy, and
    /// guessing "declined" would take the Trust row out of what `jiyu
    /// doctor` reports as failing and out of what `--fix` offers — on the
    /// managed Mac, exactly where the user most needs both. So a refusal
    /// stays a fault to fix, and the route to "my choice" stays the answer
    /// `n` at the question above, which `jiyu init` can be run again to give.
    declined: bool,
}

/// The one step of `jiyu init` whose answer can come from something other
/// than the user, and the one that used to end the run (#186).
///
/// Nothing here stops the setup. An untrusted CA costs a browser warning,
/// not a URL, while the steps after this one — the resolver file, the shell
/// hook, the `LaunchAgent` with ports 80 and 443 — are what makes jiyu work
/// at all, so a first run that half-worked and said which half is worth
/// more than one that stopped (requirements: HTTPS と証明書, 縮退と修復).
///
/// What the machine says comes in rather than being read here, and so does
/// the registration, because registering writes to the System keychain: no
/// test may do that, so the three ways it says no are reachable by no other
/// route.
fn trust_step(
    out: &mut impl Write,
    ask: &Asker,
    root: &Path,
    store: TrustStore,
    register: &mut dyn FnMut() -> ca::Trusted,
) -> anyhow::Result<TrustStep> {
    if store.trusted {
        writeln!(out, "{}", ca::Trusted::Yes.said())?;
        return Ok(TrustStep {
            trusted: true,
            declined: false,
        });
    }
    if !store.supported {
        // Not a failure, and not a question either: there is no keychain to
        // ask about and no password to ask for (requirements: 動作環境).
        write!(out, "{}", ca::report(&ca::Trusted::Unsupported, root))?;
        return Ok(TrustStep {
            trusted: false,
            declined: false,
        });
    }
    if !ask.yes(&trust_question())? {
        // Remembered, so jiyu shows it as your choice and does not push you to fix it.
        writeln!(
            out,
            "- Skipped. Browsers will warn about jiyu's certificates until you run `jiyu trust`."
        )?;
        return Ok(TrustStep {
            trusted: false,
            declined: true,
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
        declined: false,
    })
}

/// The question asked before the widest trust jiyu ever asks for.
///
/// The scope comes from the CA itself rather than from a sentence written
/// out here, because this is the yes that the user cannot take back by
/// reading further: `ca/permitted` is written before the prompt but nobody
/// sees it until afterwards, so the prompt is the only account of the
/// mitigation ADR 0015 relies on (requirements: 権限境界, 既知の制約とリスク).
fn trust_question() -> String {
    format!(
        "Trust jiyu's root CA in the System keychain? It can only vouch for {}. \
         sudo will ask for your password.",
        jiyu_pki::ca::permitted_scope(&[crate::daemon::state::TLD])
    )
}

/// Sets up name resolution, but only on a machine that needs it (ADR 0003).
///
/// What decides is whether the names resolve here, asked by resolving one
/// — not which OS this is. macOS 26 and later, a Linux with
/// systemd-resolved, and anything else that has learned to turn
/// `*.localhost` into loopback all answer yes, and none of them is asked
/// for a password (requirements: 権限境界). A version test would have to
/// be rewritten every time one of them changes, and would be wrong until
/// it was.
///
/// Where the answer is no, the machine gets `/etc/resolver/<tld>`, which
/// sends those names to jiyu's own DNS and nowhere else. Writing it is the
/// one privileged part, and it happens here, in a step the user just asked
/// for.
fn name_resolution_step(ask: &Asker) -> anyhow::Result<()> {
    let tld = crate::daemon::state::TLD;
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
             curl, and SSR need systemd-resolved or the names in /etc/hosts."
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
        println!(
            "- Skipped. Chrome, Firefox, and Edge open jiyu's URLs anyway; Safari, curl, and SSR \
             will not reach them until you run `jiyu doctor --fix`."
        );
    }
    Ok(())
}

/// Adds the hook line to the startup files of the shells in use, so SSR
/// runtimes started from them trust jiyu's CA (ADR 0009) and jiyu's names
/// skip a configured proxy (ADR 0026). The question names both, because
/// this is the one place the user is asked to let jiyu into a startup file.
fn shell_hook_step(ask: &Asker, home: &Path) -> anyhow::Result<()> {
    let shells = ssr::shells_in_use(home);
    if shells.is_empty() {
        println!(
            "- No zsh, bash, or fish setup found. For SSR, use `jiyu run -- <command>` or `jiyu ca-env`."
        );
        return Ok(());
    }
    let missing: Vec<_> = shells
        .iter()
        .copied()
        .filter(|s| !ssr::is_installed(home, *s))
        .collect();
    if missing.is_empty() {
        Choices::set(&[Item::ShellHook], false)?;
        println!("✓ Dev servers started from your shells trust jiyu's CA for SSR.");
        return Ok(());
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
        if install_shell_hooks(home, &missing)? {
            println!(
                "✓ New shells set the CA variables and keep jiyu's names out of a proxy; \
                 terminals already open need a restart."
            );
        }
    } else {
        Choices::set(&[Item::ShellHook], true)?;
        println!(
            "- Skipped. `jiyu run -- <command>` and `eval \"$(jiyu ca-env)\"` do the same when you need it."
        );
    }
    Ok(())
}

/// Adds the hook line where jiyu may write it. Returns false if some
/// startup file is managed by another tool and the user must add the line.
pub(crate) fn install_shell_hooks(home: &Path, shells: &[ssr::Shell]) -> anyhow::Result<bool> {
    let files = ssr::Files::locate()?;
    ssr::ensure(&files)?;
    files.write_hooks()?;
    let mut all_added = true;
    for shell in shells {
        match ssr::install(&files, home, *shell)? {
            ssr::Installed::Added(path) => println!("  added a line to {}", path.display()),
            ssr::Installed::Managed { path, target, line } => {
                all_added = false;
                let home_manager = match shell {
                    ssr::Shell::Zsh => "programs.zsh.envExtra",
                    ssr::Shell::Bash => "programs.bash.bashrcExtra",
                    ssr::Shell::Fish => "xdg.configFile.\"fish/conf.d/jiyu.fish\".text",
                };
                println!(
                    "! {} lives in {}, so another tool manages it.\n  \
                     Add this line to its source (with home-manager, to {home_manager}):\n    {line}",
                    path.display(),
                    target.display(),
                );
            }
        }
    }
    Ok(all_added)
}

/// Asks macOS, through jiyu.app, to let jiyu notify.
async fn notifications_step(ask: &Asker) -> anyhow::Result<()> {
    match notifications::query(false)? {
        None => {
            println!("! jiyu.app is missing, so jiyu cannot show notifications; run `jiyu doctor --fix`.");
        }
        Some(Permission::Allowed) => {
            crate::choices::record(&[Item::Notifications], false).await?;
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
                crate::choices::record(&[Item::Notifications], false).await?;
                println!("  Answer macOS's prompt in the top right corner of the screen.");
                match notifications::query(true)? {
                    Some(Permission::Allowed) => {
                        println!("✓ jiyu shows a notification when a dev server gets a new URL.");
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

/// Writes the `LaunchAgent` and loads it, asking launchd for the standard
/// ports on both loopbacks first, then IPv4 only, then none. Returns what
/// worked.
pub(crate) async fn install_agent(home: &Path, socket: &Path) -> anyhow::Result<Ports> {
    // Setting jiyu up is the user asking for a daemon, so the crashes of
    // whatever was here before are not held against the one about to start.
    crate::daemon::starts::clear();
    // The daemon runs as jiyu.app, so its notifications come from jiyu (ADR 0019).
    let program = notifications::install_bundle()?;
    load_agent(home, socket, &program).await
}

/// Writes the `LaunchAgent` for `program` and hands it to launchd, asking
/// for the standard ports on both loopbacks first, then IPv4 only, then
/// none, and waits for the daemon that comes up to answer.
///
/// Every route into this goes through launchd twice, because a plist is
/// read when the job is loaded and never afterwards: the job jiyu already
/// has is handed back before the new plist is asked for. That is what makes
/// this a daemon restart however it is reached — by `jiyu init`, by `jiyu
/// doctor --fix`, or by the daemon itself through the one-shot reloader
/// (`jiyu::daemon::retake`).
pub(crate) async fn load_agent(home: &Path, socket: &Path, program: &Path) -> anyhow::Result<Ports> {
    let plist = service::plist_path(home);
    std::fs::create_dir_all(plist.parent().expect("the plist has a directory"))?;
    let state = jiyu_platform::paths::state_dir()?;
    std::fs::create_dir_all(&state)?;
    let log = state.join("daemon.log");

    if service::is_loaded() {
        stop_agent()?;
    }
    let mut last_error = String::new();
    for ports in [Ports::Loopback, Ports::Ipv4Only, Ports::None] {
        let agent = Agent {
            program: program.to_path_buf(),
            ports,
            log: log.clone(),
            environment: environment(),
        };
        std::fs::write(&plist, agent.plist())?;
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
    anyhow::bail!("launchd refused to load {}: {last_error}", plist.display())
}

/// `jiyu daemon reload`: hands the daemon's plist to launchd again, so that
/// launchd binds ports 80 and 443 and gives them to the daemon it starts
/// (ADR 0006).
///
/// This is not for a person to run; it is what the one-shot job launchd
/// runs for the daemon does (`jiyu::daemon::retake`). It stops the daemon
/// that asked for it, which is the price of the plist being read only when
/// the job is loaded, and it is careful about two things the user's own
/// commands do differently.
///
/// It does not clear the record of starts. `jiyu init`, `jiyu daemon start`
/// and `jiyu doctor --fix` clear it because a person asking for a daemon is
/// a reason to try again; nothing here is a person, and a daemon that keeps
/// dying has to stay stopped (`jiyu::daemon::starts`).
///
/// It does not build jiyu.app again either. The bundle is whatever the last
/// `jiyu init` or handover left there, and the binary inside it is the one
/// running this, so there is nothing to bring — while signing the bundle
/// takes long enough to be felt, and this runs where nobody is waiting to
/// be told why it is slow.
pub async fn reload() -> anyhow::Result<ExitCode> {
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
    if !service::plist_path(&home).exists() {
        anyhow::bail!("jiyu is not set up to start at login; there is no LaunchAgent to load again");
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
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
    let plist = service::plist_path(&home);
    if !plist.exists() {
        eprintln!("jiyu is not set up to start at login yet. Run `jiyu init`.");
        return Ok(ExitCode::FAILURE);
    }
    let socket = jiyu_platform::paths::control_socket()?;
    if service::is_loaded() {
        if client::status(&socket).await.is_ok() {
            println!("The jiyu daemon is already running.");
            return Ok(ExitCode::SUCCESS);
        }
        // launchd still holds the job and nothing is answering, which is
        // where a daemon that stopped itself after crashing over and over
        // ends up (`daemon::starts`), and where any exit that was not a
        // `jiyu daemon stop` does. `bootstrap` refuses a job launchd
        // already has, so the job is handed back before it is asked for
        // again — otherwise this command tells the user their daemon is
        // running when it is not, and the crash loop has no way back.
        stop_agent()?;
    }
    // This is the user saying to try again, so a daemon that stopped itself
    // starts with a clean record rather than stopping again at once.
    crate::daemon::starts::clear();
    // launchd runs the copy of jiyu inside jiyu.app, not the jiyu on PATH
    // (ADR 0019). Nothing else replaces that copy, so without this a start
    // after an upgrade brings the old daemon back however often it is run.
    // Only when the copy is not this binary: signing the bundle takes long
    // enough to be felt, and a start that has nothing to bring should stay
    // a start.
    match notifications::refresh_bundle() {
        Ok(true) => println!("jiyu.app now holds this jiyu; the daemon starts on it."),
        Ok(false) => {}
        // The daemon is still worth starting on the copy that is there.
        Err(err) => eprintln!(
            "! jiyu.app could not be built again ({err:#}); \
             the daemon starts on the jiyu it already holds."
        ),
    }
    if let Err(err) = service::bootstrap(&plist)? {
        anyhow::bail!("launchd refused to start jiyu: {err}");
    }
    wait_for_daemon(&socket).await?;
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
    let refused = service::bootout()?;
    booted_out(refused, service::is_loaded())
}

/// Whether the job is out of launchd's hands, which is all this asks for.
///
/// `launchctl bootout` fails when there is no job to boot out, and that is
/// a race rather than a problem: `is_loaded` and the bootout are two
/// commands, and launchd can finish tearing the job down between them.
/// Seen on this Mac, where `jiyu daemon stop` followed at once by `jiyu
/// daemon start` left the second refusing to start at all with
/// `Boot-out failed: 3: No such process`.
///
/// So what decides is whether the job is still there afterwards, not what
/// launchd said. A refusal that left it loaded is a real failure and is
/// reported with launchd's own words.
fn booted_out(refused: Result<(), String>, still_loaded: bool) -> anyhow::Result<()> {
    if let Err(err) = refused
        && still_loaded
    {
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

/// Variables the daemon needs to see as this shell does. A `LaunchAgent` does
/// not inherit the shell's environment (docs/design/README.md).
///
/// The daemon hands these on to the one-shot job that loads its
/// `LaunchAgent` again (`crate::daemon::retake`), so that the plist written
/// there says what the plist written here says.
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
    /// For a terminal, asks; otherwise, or with `--yes`, takes the default.
    pub(crate) fn new(assume_yes: bool) -> Self {
        Self {
            assume_yes: assume_yes || !std::io::stdin().is_terminal(),
        }
    }

    /// Asks a yes/no question; Enter means yes.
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

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/data/ca/root.pem";

    /// An unattended run: `jiyu init --yes`, and any run whose stdin is not
    /// a terminal. The trust question is answered yes by the default, and
    /// there is nobody to type a password — which is `jiyu init --yes` in a
    /// container, one of the cases ADR 0005 names.
    fn unattended() -> Asker {
        Asker { assume_yes: true }
    }

    fn run_step(ask: &Asker, store: TrustStore, outcome: &ca::Trusted) -> (TrustStep, String, usize) {
        let mut said = Vec::new();
        let mut asked = 0;
        let step = trust_step(&mut said, ask, Path::new(ROOT), store, &mut || {
            asked += 1;
            outcome.clone()
        })
        .expect("the setup carries on");
        (step, String::from_utf8(said).expect("the report is text"), asked)
    }

    /// Every way the OS says no used to end `jiyu init` at its first step,
    /// taking the resolver file, the shell hook, the `LaunchAgent` with
    /// ports 80 and 443 and the notifications with it — so a cancelled
    /// dialog or three wrong passwords left a machine with a CA on disk and
    /// no daemon, which is less jiyu than answering `n` would have given
    /// (#186).
    ///
    /// These are made here rather than met: the real ones need a write to
    /// the System keychain, which is the one thing no test may do.
    #[test]
    fn no_refusal_from_the_os_ends_the_setup() {
        let store = TrustStore {
            supported: true,
            trusted: false,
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
                    declined: false,
                },
                "{outcome:?}"
            );
            // What failed, what still works, and the way to do it by hand.
            assert!(said.contains(ROOT), "{said}");
            assert!(said.contains("Keychain Access"), "{said}");
            // The dialog is not put up a second time where nobody is there
            // to answer it.
            assert_eq!(asked, 1, "{outcome:?}");
        }
    }

    /// Linux, where `trust::register` answers "not supported on this OS"
    /// (requirements: 動作環境). Nothing is asked, because there is no
    /// keychain to ask about and no password to ask for, and nothing reads
    /// as a failure.
    #[test]
    fn an_os_without_a_trust_store_is_not_asked_and_does_not_fail() {
        let store = TrustStore {
            supported: false,
            trusted: false,
        };
        let (step, said, asked) = run_step(&unattended(), store, &ca::Trusted::Unsupported);
        assert_eq!(
            step,
            TrustStep {
                trusted: false,
                declined: false
            }
        );
        assert_eq!(asked, 0);
        assert!(!said.contains('!'), "{said}");
        assert!(!said.contains("sudo"), "{said}");
        assert!(said.contains(ROOT), "{said}");
    }

    /// A machine already set up: the OS is not asked again.
    #[test]
    fn a_root_the_os_already_trusts_is_not_registered_again() {
        let store = TrustStore {
            supported: true,
            trusted: true,
        };
        let (step, said, asked) = run_step(&unattended(), store, &ca::Trusted::Yes);
        assert!(step.trusted && !step.declined);
        assert_eq!(asked, 0);
        assert!(said.starts_with('✓'), "{said}");
    }

    /// `jiyu daemon stop` followed at once by `jiyu daemon start` made the
    /// second one bail with `Boot-out failed: 3: No such process`, leaving
    /// the daemon stopped — the command that exists to bring it back was
    /// the one that could not. What is asked for is that launchd no longer
    /// holds the job, and it did not.
    #[test]
    fn a_job_launchd_no_longer_holds_is_stopped_however_it_says_so() {
        let gone = Err("Boot-out failed: 3: No such process".to_owned());
        assert!(booted_out(gone.clone(), false).is_ok());

        // Still there afterwards: launchd meant it, and so does jiyu.
        let err = booted_out(gone, true).expect_err("a refusal that left the job loaded");
        assert!(err.to_string().contains("No such process"), "{err}");

        assert!(booted_out(Ok(()), false).is_ok());
    }

    /// The prompt is what the user answers; `ca/permitted` is what the CA
    /// they are being asked about can actually do, and it is written before
    /// the prompt but read by nobody until afterwards. Every name the
    /// prompt offers has to be in that file — the sentence that offered
    /// `.local` until now fails here.
    #[test]
    fn the_trust_prompt_offers_nothing_the_ca_cannot_vouch_for() {
        let dir = tempfile::tempdir().unwrap();
        jiyu_pki::ca::generate(dir.path(), &[crate::daemon::state::TLD]).unwrap();
        let permitted = jiyu_pki::ca::permitted(dir.path()).expect("a new CA writes down its scope");

        let question = trust_question();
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
}
