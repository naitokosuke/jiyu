//! The checks behind `jiyu doctor`: each returns one line of the report.
//!
//! They run in the CLI itself where they can, so `doctor` still says
//! something useful when the daemon is not running.

use std::fmt::Write as _;
use std::net::ToSocketAddrs;

use jiyu_core::health::Item;
use jiyu_platform::notify::Permission;
use jiyu_platform::service;
use jiyu_platform::trust;

use super::{Finding, Fix, State, clients};
use crate::choices::Choices;
use crate::{ca, client, notifications, ssr};

pub async fn diagnose() -> anyhow::Result<Vec<Finding>> {
    let declined = Choices::load()?.declined;
    let state_for = |ok: bool, item: Item| match (ok, declined.contains(&item)) {
        (true, _) => State::Ok,
        (false, true) => State::Declined,
        (false, false) => State::Failing,
    };
    let mut findings = Vec::new();

    let socket = jiyu_platform::paths::control_socket()?;
    let daemon = client::status(&socket).await.ok();
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
    let agent_installed = service::plist_path(&home).exists();
    let agent_loaded = service::is_loaded();

    // A daemon that keeps dying is neither running nor stopped, and both of
    // those answers send the user somewhere useless, so that case takes the
    // line rather than adding one beside it (#110). Only asked of a daemon
    // that does not answer: one that does is running, whatever it did
    // before, and `jiyu daemon start` clears the record anyway.
    let crashing = match daemon {
        Some(_) => None,
        None => crate::daemon::starts::recorded(),
    };
    findings.push(if let Some(crashing) = crashing {
        crash_loop_finding(&crashing, crate::daemon::starts::now())
    } else {
        match (&daemon, agent_loaded) {
            (Some(status), true) => Finding {
                title: "Daemon",
                state: State::Ok,
                detail: format!(
                    "running, started at login (jiyu {}){}; `jiyu logs` shows what it wrote",
                    status.daemon_version,
                    resources(status.usage)
                ),
                fix: None,
            },
            (Some(status), false) => Finding {
                title: "Daemon",
                state: state_for(false, Item::Autostart),
                detail: format!(
                    "running by hand (jiyu {}){}; it will not start at login",
                    status.daemon_version,
                    resources(status.usage)
                ),
                fix: Some(Fix::Agent),
            },
            (None, _) => Finding {
                title: "Daemon",
                state: state_for(false, Item::Autostart),
                detail: if agent_installed {
                    "not running; `jiyu daemon start` starts it".to_owned()
                } else {
                    "not running and not set up to start at login".to_owned()
                },
                fix: Some(Fix::Agent),
            },
        }
    });

    // Only the daemon launchd started runs jiyu.app's copy of jiyu; one
    // started by hand runs the binary it was invoked as, and nothing here
    // can compare that. A missing jiyu.app says nothing either: the
    // "Notifications" line already names it.
    let stale_bundle = agent_loaded && matches!(notifications::bundle_is_current(), Ok(Some(false)));
    if let Some(status) = &daemon
        && let Some(finding) = daemon_binary_finding(status, stale_bundle)
    {
        findings.push(finding);
    }

    // The daemon holds both the degradation table and what the proxy saw,
    // so one request answers the checks below that need either.
    let servers = match &daemon {
        Some(_) => client::servers(&socket).await.ok(),
        None => None,
    };
    let ports = servers.as_ref().map(|servers| {
        servers
            .health
            .iter()
            .find(|h| h.item == Item::StandardPorts.name())
            .cloned()
    });
    findings.push(match ports {
        // A daemon from before this check answers without it.
        Some(None) => Finding {
            title: "Standard ports",
            state: State::Unknown,
            detail: "unknown: the running daemon is older than this jiyu".to_owned(),
            fix: Some(Fix::RestartDaemon),
        },
        Some(Some(status)) => {
            let state = state_for(status.ok, Item::StandardPorts);
            // Only launchd is ever refused the ports. A daemon the user
            // started by hand never asked for them, so there is no holder
            // to name and the reason on file belongs to another daemon.
            let why = (!status.ok && agent_loaded).then(super::ports::explanation);
            ports_finding(status, state, why)
        }
        None => Finding {
            title: "Standard ports",
            state: State::Unknown,
            detail: "unknown while the daemon is not running".to_owned(),
            fix: None,
        },
    });

    let ca_dir = ca::dir()?;
    let root = jiyu_pki::ca::root_path(&ca_dir);
    let trusted = jiyu_pki::ca::exists(&ca_dir) && trust::is_trusted(&root)?;
    // A CA from an older jiyu can vouch for `.local` and for every address
    // in 127.0.0.0/8, which is far more than jiyu hands out. It keeps
    // working, so this is said rather than fixed under the user's feet.
    let narrow = jiyu_pki::ca::permits_only(&ca_dir, &[crate::daemon::state::TLD]);
    findings.push(trust_finding(
        trusted,
        narrow,
        trust::is_supported(),
        &root,
        state_for(trusted, Item::Trust),
    ));

    findings.push(clients_finding(&home, &root, daemon.is_some(), trusted, &declined).await);
    findings.push(shell_hook_finding(&home, &state_for));
    if let Some(finding) = runtimes_finding(trusted) {
        findings.push(finding);
    }
    let config_dir = crate::config::dir()?;
    findings.push(config_finding(&config_dir));
    if let Some(finding) = rewrite_finding(&config_dir) {
        findings.push(finding);
    }
    if let Some(servers) = &servers {
        findings.extend(host_check_findings(servers));
        findings.extend(upgrade_findings(servers));
    }
    findings.push(name_resolution(declined.contains(&Item::NameResolution)));
    if cfg!(target_os = "macos") {
        findings.push(notifications_finding(state_for));
    }
    Ok(findings)
}

/// A daemon that dies as fast as launchd can start it, and has therefore
/// stopped being started (requirements: 常駐と管理, `crate::daemon::starts`).
///
/// This is the failure a user has least to go on with. "not running" is
/// what `jiyu doctor` said before, and it sends them to `jiyu daemon start`,
/// which starts a daemon that dies again; "running" is what it said when
/// the report happened to catch one of the ten-second lives in between.
/// Neither mentions that jiyu has died eighty times since login, and the
/// panic that explains it is in the log that neither points at.
///
/// So the line says all three things: that it is crashing rather than
/// stopped, how often — because "three times in twenty seconds" is what
/// tells a crash loop from a machine that was asleep — and that `jiyu
/// logs` has the reason (#80). The way back rides on the same finding:
/// `Fix::RestartDaemon` boots the job out and loads it again, which is the
/// one thing that gets a stopped daemon started, and starting clears the
/// record so the next daemon is judged on its own.
fn crash_loop_finding(crashing: &crate::daemon::starts::Crashing, now: u64) -> Finding {
    use crate::daemon::starts::{ago, seconds};

    Finding {
        title: "Daemon",
        state: State::Failing,
        detail: format!(
            "crashing: {} starts in {}, the last {}; launchd is no longer restarting it\n\
             `jiyu logs` has what it wrote before each of them",
            crashing.starts,
            seconds(crashing.within),
            ago(now.saturating_sub(crashing.last)),
        ),
        fix: Some(Fix::RestartDaemon),
    }
}

/// Whether the daemon answering is the same jiyu as the one asking.
///
/// Upgrading replaces the binary; the daemon launchd started keeps running
/// the old one until it is restarted. Nothing else notices: the old daemon
/// answers every request, and settings or ties the new CLI writes may mean
/// nothing to it. `None` while they agree, which is the usual case.
///
/// The version alone cannot tell them apart while a working tree is built
/// over and over as 0.0.0, so `stale_bundle` carries the same question
/// asked of the files: jiyu.app, which launchd runs, was built from a
/// binary that is no longer the one here. Both are the same finding, with
/// the same remedy — the daemon is not this jiyu, restart it — and saying
/// it twice would only make the report longer.
fn daemon_binary_finding(status: &jiyu_api::Status, stale_bundle: bool) -> Option<Finding> {
    let cli = env!("CARGO_PKG_VERSION");
    let same_api = status.api_version == jiyu_api::API_VERSION;
    if status.daemon_version == cli && same_api && !stale_bundle {
        return None;
    }
    let detail = if same_api && status.daemon_version == cli {
        format!(
            "the running daemon is another build of jiyu {cli}, from before this binary was put \
             in place; restart it to run this one"
        )
    } else if same_api {
        format!(
            "the running daemon is jiyu {}, this is jiyu {cli}; restart it to run the new one",
            status.daemon_version
        )
    } else {
        format!(
            "the running daemon speaks control API v{} and this jiyu speaks v{}; \
             restart it, and if that does not help, the two binaries are too far apart",
            status.api_version,
            jiyu_api::API_VERSION
        )
    };
    Some(Finding {
        title: "Daemon binary",
        state: State::Failing,
        detail,
        fix: Some(Fix::RestartDaemon),
    })
}

/// The `Trust` row: whether the OS trusts jiyu's root CA, and what is left
/// for the user to do when it does not.
///
/// An untrusted root carries the steps to trust it by hand, the way the
/// `Clients` row carries its `certutil` line: `jiyu doctor --fix` can ask
/// the OS again, but on the machines where the asking is what fails —
/// a Mac whose MDM profile decides what the System keychain holds — the
/// command it would run is the only thing left to hand over (requirements:
/// 縮退からの復帰は `jiyu doctor --fix` に集め、手で直す手順もあわせて示す).
///
/// An OS with no trust store to register with says that instead, and offers
/// no fix: `--fix` there would ask `security` for something this OS has
/// never had (requirements: 動作環境). The machine's answers come in rather
/// than being read here, so the rows for a Mac that refuses and for a Linux
/// that cannot are both reachable from a test on either (#162, #186).
fn trust_finding(
    trusted: bool,
    narrow: bool,
    supported: bool,
    root: &std::path::Path,
    state: State,
) -> Finding {
    let detail = match (trusted, narrow) {
        (true, true) => "the System keychain trusts jiyu's root CA".to_owned(),
        (true, false) => "the System keychain trusts jiyu's root CA, which was made by an older \
                          jiyu and can vouch for .local names as well; `jiyu trust --renew` \
                          makes one that cannot"
            .to_owned(),
        (false, _) if !supported => format!(
            "this OS has no trust store jiyu can register with; browsers and curl warn about \
             jiyu's certificates, and {} is the root to take to the clients that need it",
            root.display()
        ),
        (false, _) => format!(
            "browsers and curl warn about jiyu's certificates\n{}",
            crate::ca::manual_steps(root)
        ),
    };
    Finding {
        title: "Trust",
        state,
        detail,
        fix: (!trusted && supported).then_some(Fix::Trust),
    }
}

/// What the clients an agent uses say when they are asked to fetch a jiyu
/// URL (ADR 0005, `super::clients`).
///
/// The name asked for is jiyu's own rather than an assigned URL: the daemon
/// answers every name under its TLD, so this works with no dev server
/// running, which is the state the report in #155 was taken in. The
/// certificate is the same one either way — one CA, one name constraint.
///
/// Nothing is asked while the daemon is down, because then every client
/// would fail for the reason already on the first line of the report, and
/// six process starts would be spent saying so.
///
/// This is where the environment is read — the CA variables, the proxy
/// variables, the working directory, Playwright's cache — and everything
/// below it is given what was found rather than looking again.
async fn clients_finding(
    home: &std::path::Path,
    ca_root: &std::path::Path,
    daemon_running: bool,
    trusted: bool,
    declined: &std::collections::BTreeSet<Item>,
) -> Finding {
    let url = format!("https://jiyu-doctor.{}", crate::daemon::state::TLD);
    if !daemon_running {
        return clients::not_running(&url);
    }
    // The same list the shell hook consults, so this line agrees with the
    // shell the user is standing in (ADR 0009).
    let in_repo = match (ssr::Files::locate(), std::env::current_dir()) {
        (Ok(files), Ok(dir)) => clients::inside_a_repo_with_a_url(&files.repos, &dir),
        _ => false,
    };
    // Both read before any client starts, and from this process, which is
    // the environment they would otherwise inherit: `proxy` is what a
    // client started from here would do with jiyu's names, and `bypass` is
    // what keeps the clients jiyu starts below from doing it (ADR 0026).
    // Asking through the proxy would put jiyu's own name on the wire to
    // learn what these two variables already say (#183).
    let proxy = ssr::proxy::in_the_way(crate::daemon::state::TLD);
    let bypass = ssr::proxy::bypass_here(crate::daemon::state::TLD);
    let asked = clients::ask_all(&url, bypass.as_deref()).await;
    let chose_this = declined.contains(&Item::Trust) || declined.contains(&Item::ShellHook);
    clients::finding(
        &url,
        &asked,
        chose_this,
        &clients::Surroundings {
            trusted,
            in_repo,
            // Read before the line is written, and from this process,
            // which is the environment the clients above inherited.
            variables_set: clients::variables_set_here(),
            browsers: clients::browsers_installed(home),
            ca_root: ca_root.to_owned(),
            proxy,
            tld: crate::daemon::state::TLD,
        },
    )
}

/// Whether the shells in use source the hook that sets SSR CA variables.
fn shell_hook_finding(home: &std::path::Path, state_for: &impl Fn(bool, Item) -> State) -> Finding {
    let shells = ssr::shells_in_use(home);
    let (installed, missing): (Vec<_>, Vec<_>) = shells.iter().partition(|s| ssr::is_installed(home, **s));
    let names = |shells: &[&ssr::Shell]| shells.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ");
    let ok = !shells.is_empty() && missing.is_empty();
    Finding {
        title: "SSR trust",
        state: state_for(ok, Item::ShellHook),
        detail: if shells.is_empty() {
            "no zsh, bash, or fish setup found; use `jiyu run` or `jiyu ca-env`".to_owned()
        } else if ok {
            format!("set by the hook in {}", names(&installed))
        } else {
            format!(
                "{} does not source jiyu's hook, so SSR there does not trust jiyu's CA",
                names(&missing)
            )
        },
        fix: (!ok && !shells.is_empty()).then_some(Fix::ShellHook),
    }
}

/// Runtimes on `PATH` whose SSR may not trust jiyu's CA through the
/// variables: too old, or not reading them at all. `None` if none is found.
fn runtimes_finding(trusted: bool) -> Option<Finding> {
    let runtimes = ssr::runtimes(trusted);
    if runtimes.is_empty() {
        return None;
    }
    let problems: Vec<&str> = runtimes.iter().filter_map(|r| r.problem.as_deref()).collect();
    Some(if problems.is_empty() {
        let names: Vec<String> = runtimes
            .iter()
            .map(|r| format!("{} {}", r.name, r.version))
            .collect();
        Finding {
            title: "SSR runtimes",
            state: State::Ok,
            detail: format!("{}: the CA variables reach them", names.join(", ")),
            fix: None,
        }
    } else {
        Finding {
            title: "SSR runtimes",
            state: State::Failing,
            detail: problems.join("; "),
            fix: None,
        }
    })
}

/// Whether the config file can be read, and which of its keys jiyu does
/// not read. The daemon keeps its last good config when the file cannot be
/// read at all, so an error here means edits are not in effect.
///
/// A key jiyu does not read is failing rather than a remark, because the
/// user wrote it to change something and it changed nothing: that is the
/// shape 縮退したまま成功したかのように振る舞わない is for. It arrives
/// here whole — the rest of the file is in effect (#169).
fn config_finding(dir: &std::path::Path) -> Finding {
    let located = crate::config::locate(dir);
    let (state, mut detail) = match (&located.path, crate::config::load(dir)) {
        (None, _) => (
            State::Ok,
            format!("no config file in {}; using the defaults", dir.display()),
        ),
        (Some(path), Ok(config)) => {
            let unknown = config.unknown_keys();
            if unknown.is_empty() {
                (State::Ok, format!("{} is in effect", path.display()))
            } else {
                let mut detail = format!("{} is in effect, except:", path.display());
                for key in unknown {
                    let _ = write!(detail, "\n{key}");
                }
                (State::Failing, detail)
            }
        }
        (Some(_), Err(err)) => (
            State::Failing,
            format!(
                "{}; the daemon keeps the last good config",
                format!("{err:#}").trim_end()
            ),
        ),
    };
    if let Some(ignored) = located.ignored {
        let _ = write!(
            detail,
            "; {} is ignored because config.toml is used",
            ignored.display()
        );
    }
    Finding {
        title: "Config",
        state,
        detail,
        fix: None,
    }
}

/// Which projects present another origin to their upstream, and whether
/// the requests that changes are in the log (requirements: 設定と可視化).
///
/// This is the one feature that makes a dev server see something the
/// browser did not send, so the report says where it is on. It is also
/// where a user finds out that the log of those requests exists: they are
/// not going to look for a setting they have never heard of, and the
/// report is what they run when a request went somewhere they did not
/// expect. Nothing is said for a machine that has no rewrite, which is
/// most of them.
fn rewrite_finding(dir: &std::path::Path) -> Option<Finding> {
    // A config that cannot be read is already one failing line above.
    let config = crate::config::load(dir).ok()?;
    let projects: Vec<&str> = config
        .projects
        .iter()
        .filter(|(_, project)| !project.rewrite.is_empty())
        .map(|(name, _)| name.as_str())
        .collect();
    if projects.is_empty() {
        return None;
    }
    let projects = projects.join(", ");
    Some(Finding {
        title: "Origin rewrite",
        state: State::Ok,
        detail: if config.logs.rewrites {
            format!("on for {projects}; `jiyu logs` shows each request it changes")
        } else {
            format!(
                "on for {projects}; `jiyu logs` shows the first request of each change, and \
                 `rewrites = true` under [logs] in the config shows every one"
            )
        },
        fix: None,
    })
}

/// Dev servers whose host check turned jiyu's name away (ADR 0014).
///
/// The guide page says this in the browser, but the browser is often not
/// where the user is: an agent holds the URL, the request came from a test,
/// or the tab was opened before the dev server started and reloaded into a
/// white screen. Then the URL simply does not work and this report is the
/// only place left that can say why.
///
/// It is also the one finding `--fix` cannot take on, because jiyu never
/// edits a project's files. So the change itself is printed here rather
/// than pointed at: sending the user to the page for it would ask for the
/// browser this finding exists because they did not open.
fn host_check_findings(servers: &jiyu_api::Servers) -> Vec<Finding> {
    servers
        .running
        .iter()
        .filter_map(|server| {
            let check = server.rejected.as_ref()?;
            Some(Finding {
                title: "Host check",
                state: State::Failing,
                detail: format!(
                    "{}'s host check turned {} away; add \".localhost\" to {}:\n{}",
                    check.framework, server.url, check.file, check.diff
                ),
                fix: None,
            })
        })
        .collect()
}

/// Dev servers that refused a WebSocket handshake for jiyu's name (#129).
///
/// This one has no guide page behind it and never will: a handshake that
/// is turned away has no page to replace, and what the browser is told is
/// that the socket closed. The console shows a status and nothing else. So
/// this report is not a second place to read it — it is the only place.
///
/// What it can say is narrower than the host check's line. jiyu knows the
/// shape of the failure and not the framework, because a refusal carries
/// no body to recognize one from, so the finding states what it saw and
/// then points at origin allowlists, which is the check every framework
/// that has one does here. Rails is named because it is the one verified
/// against a real dev server (`playground/rails`).
fn upgrade_findings(servers: &jiyu_api::Servers) -> Vec<Finding> {
    servers
        .running
        .iter()
        .filter_map(|server| {
            let refused = server.refused_upgrade?;
            Some(Finding {
                title: "WebSocket",
                state: State::Failing,
                detail: format!(
                    "the dev server answered a WebSocket handshake for {} with {} instead of 101; \
                     a framework that checks the Origin of a WebSocket separately from the Host \
                     does this, because its development default names http://localhost:<port> and \
                     no https name. In Rails it is config.action_cable.allowed_request_origins:\n\
                     \x20Rails.application.configure do\n\
                     +  config.action_cable.allowed_request_origins = [/https:\\/\\/.*\\.localhost/]\n\
                     \x20end\n\
                     If the path is one this dev server does not serve, it answers the same way \
                     and there is nothing to add.",
                    server.url, refused.status
                ),
                fix: None,
            })
        })
        .collect()
}

/// Asked through jiyu.app, so it is right even when the daemon is not running.
fn notifications_finding(state_for: impl Fn(bool, Item) -> State) -> Finding {
    let (ok, detail, fix) = match notifications::query(false) {
        Ok(Some(Permission::Allowed)) => (
            true,
            "jiyu shows a notification for each new URL".to_owned(),
            None,
        ),
        Ok(Some(Permission::Denied)) => (
            false,
            "turned off in System Settings > Notifications > jiyu".to_owned(),
            Some(Fix::Notifications),
        ),
        Ok(Some(Permission::NotDetermined)) => (
            false,
            "jiyu has not asked macOS to show notifications yet".to_owned(),
            Some(Fix::Notifications),
        ),
        Ok(None) => (
            false,
            "jiyu.app is missing, so jiyu cannot show notifications".to_owned(),
            Some(Fix::Agent),
        ),
        Err(err) => (false, format!("checking failed: {err:#}"), None),
    };
    Finding {
        title: "Notifications",
        state: state_for(ok, Item::Notifications),
        detail,
        fix,
    }
}

/// The standard ports, and, when they are missing, what has them.
///
/// `why` is the second half of the line rather than a finding of its own:
/// it is the reason this one is failing, and a user reading "jiyu is on
/// 8480 and 8443" wants the holder in the same breath (#107).
///
/// The cause the daemon reports leads with what the user loses — jiyu can
/// give out no URLs at all until the ports come back (ADR 0006, #106) — so
/// this line carries that first and the holder after it.
fn ports_finding(status: jiyu_api::HealthStatus, state: State, why: Option<String>) -> Finding {
    if status.ok {
        return Finding {
            title: "Standard ports",
            state,
            detail: "serving https://<name>.localhost on ports 80 and 443".to_owned(),
            fix: None,
        };
    }
    let mut detail = status.cause.unwrap_or_default();
    if let Some(why) = why.filter(|why| !why.is_empty()) {
        let _ = write!(detail, "; {why}");
    }
    Finding {
        title: "Standard ports",
        state,
        detail,
        fix: Some(Fix::Agent),
    }
}

/// What the daemon has used since it started, when it reports it
/// (requirements: 常駐時の資源).
///
/// This is the only place either number is read of the daemon a user is
/// actually running: nothing in the test suite starts one, and on macOS a
/// process cannot read another's usage, so the daemon reads its own and
/// answers with it here. The measurements in `crates/jiyu/tests/scale.rs`
/// hold the parts to their targets; this line holds the whole.
///
/// The resident set leads, because it is the reading the 50 MB is about.
/// The peak follows it rather than standing in for it: a high-water mark
/// never comes back down, so a daemon sitting well inside the target can
/// still report a peak from its first scan, when it read every process on
/// the machine. A daemon from before the resident set was reported sends
/// zero for it, and then only the peak is shown.
fn resources(usage: Option<jiyu_api::Usage>) -> String {
    let Some(usage) = usage else {
        return String::new();
    };
    let memory = if usage.resident_memory_bytes == 0 {
        format!("{} MB at its peak", megabytes(usage.peak_memory_bytes))
    } else {
        format!(
            "{} MB of the {MEMORY_TARGET_MB} MB it is allowed, {} MB at its peak",
            megabytes(usage.resident_memory_bytes),
            megabytes(usage.peak_memory_bytes)
        )
    };
    format!(
        ", using {:.2}% of a core since it started and holding {memory}",
        usage.cpu_share(),
    )
}

/// The resident set an idle daemon is allowed (requirements: 常駐時の資源).
const MEMORY_TARGET_MB: u64 = 50;

fn megabytes(bytes: u64) -> u64 {
    bytes / 1024 / 1024
}

/// Whether a name under `tld` resolves to loopback on this machine.
///
/// This asks the question rather than the OS's version, which is the only
/// way to get it right: `*.localhost` is resolved natively by macOS 26 and
/// later and by a Linux with systemd-resolved, by jiyu's own DNS where a
/// resolver file points at it, and by nothing at all elsewhere. A version
/// test would answer for the first case and be wrong the moment anything
/// moves (ADR 0003).
///
/// It goes through `getaddrinfo`, which is what Safari, curl, and every
/// SSR runtime use; the browsers that resolve `.localhost` in their own
/// code are not asked and do not need to be.
pub fn resolves(tld: &str) -> bool {
    let resolved: Vec<_> = (format!("jiyu-doctor.{tld}"), 443)
        .to_socket_addrs()
        .map(std::iter::Iterator::collect)
        .unwrap_or_default();
    !resolved.is_empty() && resolved.iter().all(|a| a.ip().is_loopback())
}

/// Whether the names jiyu hands out resolve, and what jiyu can do about it
/// when they do not (ADR 0003).
///
/// Where the machine does not resolve them by itself, the way out is a
/// resolver file pointing at jiyu's own DNS, which `--fix` can write. That
/// is a macOS path: `/etc/resolver` is where macOS looks and there is no
/// equivalent elsewhere, so on Linux this line says what would make the
/// names work rather than offering a fix jiyu does not have.
pub fn name_resolution(declined: bool) -> Finding {
    let tld = crate::daemon::state::TLD;
    let ours = jiyu_platform::resolver::points_at(tld, crate::daemon::dns::PORT);
    name_resolution_finding(resolves(tld), ours, declined)
}

/// The line itself, given what the machine answers. Split out because the
/// machine jiyu is developed on resolves these names natively, so the
/// failing half of this — the half the whole feature is for — would
/// otherwise be reachable by no test here.
fn name_resolution_finding(resolves: bool, ours: bool, declined: bool) -> Finding {
    let tld = crate::daemon::state::TLD;
    let helper = jiyu_platform::resolver::path(tld);
    if resolves {
        return Finding {
            title: "Name resolution",
            state: State::Ok,
            // Two facts rather than one cause: with the file in place the
            // names would also resolve on a machine that does it natively,
            // and which of the two answered is not something this can see.
            detail: if ours {
                format!(
                    "*.{tld} resolves to loopback, and {} sends those names to jiyu's own DNS",
                    helper.display()
                )
            } else {
                format!("*.{tld} resolves to loopback")
            },
            fix: None,
        };
    }
    let lost = format!("*.{tld} does not resolve to loopback; Safari and curl cannot reach jiyu's names");
    if !jiyu_platform::resolver::is_supported() {
        return Finding {
            title: "Name resolution",
            state: State::Failing,
            detail: format!(
                "{lost}. Chrome, Firefox, and Edge resolve them on their own; for the rest, \
                 this OS needs systemd-resolved or the names in /etc/hosts"
            ),
            fix: None,
        };
    }
    // The file is there and the names still do not resolve, which means
    // jiyu's DNS is not answering: the daemon takes it up at its start,
    // and it was started before the file was written, or not at all. Both
    // are mended by the restart `--fix` does anyway.
    let detail = if ours {
        format!(
            "{lost}; {} points at jiyu's DNS, which is not answering, so the daemon has to be \
             started again",
            helper.display()
        )
    } else {
        format!("{lost}; {} would send them to jiyu's own DNS", helper.display())
    };
    Finding {
        title: "Name resolution",
        state: if declined { State::Declined } else { State::Failing },
        detail,
        fix: Some(Fix::NameResolution),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(version: &str, api: u32) -> jiyu_api::Status {
        jiyu_api::Status {
            daemon_version: version.to_owned(),
            api_version: api,
            usage: None,
            pid: None,
        }
    }

    /// An untrusted root sent the user to `jiyu doctor --fix` and nowhere
    /// else, which on the machines where the asking itself fails is the
    /// command that just failed. The row carries the steps by hand as well,
    /// with the path to the certificate in them (#186, requirements:
    /// 手で直す手順もあわせて示す).
    #[test]
    fn an_untrusted_root_says_how_to_trust_it_by_hand() {
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, true, true, root, State::Failing);
        assert!(finding.detail.contains("/data/ca/root.pem"), "{}", finding.detail);
        assert!(finding.detail.contains("add-trusted-cert"), "{}", finding.detail);
        assert!(finding.detail.contains("Keychain Access"), "{}", finding.detail);
        assert_eq!(finding.fix, Some(Fix::Trust));

        // A root the OS trusts has nothing to hand over.
        let ok = trust_finding(true, true, true, root, State::Ok);
        assert_eq!(ok.detail, "the System keychain trusts jiyu's root CA");
        assert_eq!(ok.fix, None);
    }

    /// Linux: no trust store to register with, so no `security` command to
    /// offer and no fix to offer either — `jiyu doctor --fix` there would
    /// ask for something this OS has never had (requirements: 動作環境).
    /// Said from a test on either OS, because reading the machine is what
    /// broke this suite on the CI's Linux once (#162).
    #[test]
    fn an_os_without_a_trust_store_is_offered_no_fix() {
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, true, false, root, State::Failing);
        assert_eq!(finding.fix, None);
        assert!(!finding.detail.contains("sudo"), "{}", finding.detail);
        assert!(finding.detail.contains("no trust store"), "{}", finding.detail);
        assert!(finding.detail.contains("/data/ca/root.pem"), "{}", finding.detail);
    }

    /// Upgrading replaces the binary, but launchd keeps running the daemon
    /// it started. Nothing else notices, so doctor has to.
    #[test]
    fn a_daemon_from_another_version_is_named() {
        let mine = env!("CARGO_PKG_VERSION");
        assert!(daemon_binary_finding(&status(mine, jiyu_api::API_VERSION), false).is_none());

        let older =
            daemon_binary_finding(&status("0.0.1-old", jiyu_api::API_VERSION), false).expect("a finding");
        assert_eq!(older.state, State::Failing);
        assert!(older.detail.contains("0.0.1-old"), "{}", older.detail);
        assert!(older.detail.contains(mine), "{}", older.detail);
        assert_eq!(older.fix, Some(Fix::RestartDaemon));

        let api = daemon_binary_finding(&status(mine, jiyu_api::API_VERSION + 1), false).expect("a finding");
        assert!(api.detail.contains("control API"), "{}", api.detail);
    }

    /// "not running" and "running" are both wrong for a daemon that is
    /// dying as fast as launchd starts it, and both send the user the wrong
    /// way. The line has to say that it is crashing, how often, and where
    /// the reason is — and, since jiyu has stopped starting it, how to get
    /// it back (#110).
    #[test]
    fn a_daemon_that_keeps_dying_is_called_crashing_rather_than_stopped() {
        let crashing = crate::daemon::starts::Crashing {
            starts: 3,
            within: 24,
            last: 10_000,
        };
        let finding = crash_loop_finding(&crashing, 10_120);
        assert_eq!(finding.title, "Daemon");
        assert_eq!(finding.state, State::Failing);

        let report = super::super::report(&[finding]);
        assert_eq!(
            report,
            "✗ Daemon           crashing: 3 starts in 24 seconds, the last 2 minutes ago; \
             launchd is no longer restarting it\n  `jiyu logs` has what it wrote before each of \
             them\n  fix: jiyu doctor --fix\n"
        );
        assert!(!report.contains("not running"), "stopped is a different problem");
    }

    /// Both sides of a working tree call themselves the same version, so
    /// the files have to be compared as well; otherwise a daemon left over
    /// from an earlier build looks healthy, which is how this went unseen.
    #[test]
    fn a_daemon_from_another_build_of_the_same_version_is_named_too() {
        let mine = env!("CARGO_PKG_VERSION");
        let stale = daemon_binary_finding(&status(mine, jiyu_api::API_VERSION), true).expect("a finding");
        assert_eq!(stale.state, State::Failing);
        assert_eq!(stale.fix, Some(Fix::RestartDaemon));
        assert!(stale.detail.contains("another build"), "{}", stale.detail);
    }

    /// The user this is for is the one who never opened the URL in a
    /// browser, so the report has to carry the whole answer: which
    /// framework, which URL, which file, and the change to make.
    #[test]
    fn a_dev_server_that_turned_the_name_away_is_named_with_the_change_to_make() {
        let mut servers = jiyu_api::Servers {
            running: vec![running("https://main.shop.localhost")],
            ..jiyu_api::Servers::default()
        };
        assert!(
            host_check_findings(&servers).is_empty(),
            "nothing is said about a dev server that answers"
        );

        servers.running[0].rejected = Some(jiyu_api::HostCheck {
            framework: "Vite".into(),
            file: "vite.config.ts (or .js, .mjs)".into(),
            diff: "-    allowedHosts: [...],\n+    allowedHosts: [..., '.localhost'],".into(),
        });
        let findings = host_check_findings(&servers);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].state, State::Failing);
        // jiyu never edits a project's files, so `--fix` has nothing to do.
        assert_eq!(findings[0].fix, None);
        let detail = &findings[0].detail;
        assert!(detail.contains("Vite"), "{detail}");
        assert!(detail.contains("https://main.shop.localhost"), "{detail}");
        assert!(detail.contains("vite.config.ts"), "{detail}");
        assert!(detail.contains("allowedHosts: [..., '.localhost']"), "{detail}");
    }

    /// Here there is no browser to fall back on at all: a refused
    /// handshake shows the user a closed socket and nothing else, so what
    /// this report says is all there is (#129).
    #[test]
    fn a_dev_server_that_refused_a_websocket_is_named_with_what_to_look_at() {
        let mut servers = jiyu_api::Servers {
            running: vec![running("https://rails.main.shop.localhost")],
            ..jiyu_api::Servers::default()
        };
        assert!(
            upgrade_findings(&servers).is_empty(),
            "nothing is said about a dev server whose WebSockets work"
        );

        // What Action Cable answers, measured against Rails 7.2.3.
        servers.running[0].refused_upgrade = Some(jiyu_api::UpgradeRefused { status: 404 });
        let findings = upgrade_findings(&servers);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].state, State::Failing);
        // jiyu never edits a project's files, so `--fix` has nothing to do.
        assert_eq!(findings[0].fix, None);
        let detail = &findings[0].detail;
        assert!(detail.contains("https://rails.main.shop.localhost"), "{detail}");
        // The shape it saw, rather than a framework it cannot know.
        assert!(detail.contains("404"), "{detail}");
        assert!(detail.contains("Origin"), "{detail}");
        assert!(
            detail.contains("config.action_cable.allowed_request_origins"),
            "{detail}"
        );
    }

    fn running(url: &str) -> jiyu_api::RunningServer {
        jiyu_api::RunningServer {
            url: url.to_owned(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            place: jiyu_api::Place {
                worktree: None,
                repo: None,
                branch: None,
                dir: "/src/shop".into(),
            },
            pid: 1,
            pids: vec![1],
            port: 5173,
            process_name: "node".into(),
        }
    }

    fn ports(ok: bool) -> jiyu_api::HealthStatus {
        jiyu_api::HealthStatus {
            item: "standard ports".to_owned(),
            ok,
            cause: (!ok).then(|| {
                "launchd did not hand over ports 80 and 443, so jiyu can give out no URLs; \
                 it serves on 8480 and 8443 meanwhile"
                    .to_owned()
            }),
            fix: None,
            declined: false,
            lost: false,
        }
    }

    /// What has the ports is the reason this line is failing, so it rides
    /// on the same line rather than becoming one of its own (#107).
    #[test]
    fn the_standard_ports_line_carries_what_has_them() {
        let why = "ports 80 and 443 held by caddy (pid 4210), a process of yours".to_owned();
        let named = ports_finding(ports(false), State::Failing, Some(why.clone()));
        assert_eq!(named.detail, format!("{}; {why}", ports(false).cause.unwrap()));
        // What the user loses comes first: no URL works until the ports are
        // back (#106).
        assert!(named.detail.contains("can give out no URLs"), "{}", named.detail);
        assert_eq!(named.fix, Some(Fix::Agent));

        // A daemon started by hand never asked launchd for the ports, so
        // there is nothing to explain and the cause stands alone.
        let alone = ports_finding(ports(false), State::Failing, None);
        assert_eq!(alone.detail, ports(false).cause.unwrap());

        // Nothing is appended to a line that is not failing.
        let working = ports_finding(ports(true), State::Ok, Some(why));
        assert!(!working.detail.contains("caddy"), "{}", working.detail);
    }

    /// Where the names do not resolve, this line used to end at `fix:
    /// None`: jiyu told the user it could not work and offered nothing to
    /// do about it (#121). It now names the file that would make them
    /// resolve, and `--fix` writes it.
    #[test]
    fn a_machine_that_cannot_resolve_the_names_is_offered_the_resolver_file() {
        let finding = name_resolution_finding(false, false, false);
        assert_eq!(finding.state, State::Failing);
        assert!(finding.detail.contains("does not resolve"), "{}", finding.detail);
        if cfg!(target_os = "macos") {
            assert_eq!(finding.fix, Some(Fix::NameResolution));
            assert!(
                finding.detail.contains("/etc/resolver/localhost"),
                "{}",
                finding.detail
            );
            assert!(super::super::report(&[finding]).contains("fix: jiyu doctor --fix"));
        } else {
            // There is no /etc/resolver to write, so the line says what
            // would make the names work rather than offering a fix jiyu
            // does not have.
            assert_eq!(finding.fix, None);
            assert!(finding.detail.contains("systemd-resolved"), "{}", finding.detail);
        }
    }

    /// The resolver file is in place and the names still do not resolve,
    /// which is what a daemon that started before the file was written
    /// looks like: its DNS is not listening. The line has to say that,
    /// because "write the file" is not the thing left to do.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_resolver_file_with_nothing_answering_is_called_out_as_that() {
        let finding = name_resolution_finding(false, true, false);
        assert_eq!(finding.state, State::Failing);
        assert!(finding.detail.contains("not answering"), "{}", finding.detail);
        assert_eq!(finding.fix, Some(Fix::NameResolution));

        // Turned down in `jiyu init`: the user's choice, not a failure,
        // and `--fix` asks before turning it on (requirements: 縮退と修復).
        let declined = name_resolution_finding(false, false, true);
        assert_eq!(declined.state, State::Declined);
        assert!(super::super::report(&[declined]).contains("you turned this down"));
    }

    /// When jiyu's own DNS is what makes the names resolve, the line says
    /// so: the user has a file under `/etc` that nothing else explains.
    #[test]
    fn a_working_machine_says_whether_jiyu_is_what_makes_it_work() {
        let native = name_resolution_finding(true, false, false);
        assert_eq!(native.state, State::Ok);
        assert_eq!(native.fix, None);
        assert!(!native.detail.contains("/etc/resolver"), "{}", native.detail);

        let through_jiyu = name_resolution_finding(true, true, false);
        assert_eq!(through_jiyu.state, State::Ok);
        assert!(
            through_jiyu.detail.contains("jiyu's own DNS"),
            "{}",
            through_jiyu.detail
        );
    }

    /// A user who has a rewrite has to be told from here that the requests
    /// it changes can be put in the log; they will not go looking for a
    /// setting nobody has mentioned.
    #[test]
    fn a_configured_rewrite_is_reported_with_the_way_to_see_what_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(rewrite_finding(dir.path()).is_none(), "nothing to say by default");

        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[projects.shop.rewrite]\norigin = \"http://localhost:1111\"\n",
        )
        .unwrap();
        let off = rewrite_finding(dir.path()).expect("a finding");
        assert_eq!(off.state, State::Ok);
        assert!(off.detail.contains("shop"), "{}", off.detail);
        assert!(off.detail.contains("rewrites = true"), "{}", off.detail);

        std::fs::write(
            &path,
            "[logs]\nrewrites = true\n\n[projects.shop.rewrite]\norigin = \"http://localhost:1111\"\n",
        )
        .unwrap();
        let on = rewrite_finding(dir.path()).expect("a finding");
        assert!(on.detail.contains("jiyu logs"), "{}", on.detail);
        assert!(!on.detail.contains("rewrites = true"), "{}", on.detail);
    }

    /// The report is where a key jiyu does not read stops being silent, and
    /// it has to say which key and where that setting stands — the daemon
    /// went on with the rest of the file, so nothing else will say it
    /// (#169).
    #[test]
    fn a_key_the_config_carries_and_jiyu_does_not_read_is_named_here() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "notifications = false\n").unwrap();
        let read = config_finding(dir.path());
        assert_eq!(read.state, State::Ok);
        assert!(read.detail.contains("is in effect"), "{}", read.detail);

        std::fs::write(&path, "tld = \"test\"\nopen_in_brwser = false\n").unwrap();
        let named = config_finding(dir.path());
        assert_eq!(named.state, State::Failing);
        assert!(named.detail.contains("is in effect, except"), "{}", named.detail);
        assert!(
            named.detail.contains("`tld` is not built yet"),
            "{}",
            named.detail
        );
        assert!(
            named
                .detail
                .contains("`open_in_brwser` is not a setting jiyu has"),
            "{}",
            named.detail
        );
        // What the daemon does with the file is unchanged, so the line must
        // not repeat the wording for a file it threw away.
        assert!(!named.detail.contains("last good config"), "{}", named.detail);
    }
}
