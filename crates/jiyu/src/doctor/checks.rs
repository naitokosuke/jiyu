//! The checks behind `jiyu doctor`: each returns one line of the report.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::net::ToSocketAddrs;

use jiyu_core::health::Item;
use jiyu_platform::notify::Permission;
use jiyu_platform::service;
use jiyu_platform::trust;

use super::{Finding, Fix, State, clients};
use crate::choices::Choices;
use crate::tld::Tld;
use crate::{ca, client, notifications, ssr};

pub async fn diagnose() -> anyhow::Result<Vec<Finding>> {
    let mut declined = Choices::load()?.declined;
    let registers = crate::config::registers_trust();
    if !registers {
        declined.insert(Item::Trust);
    }
    let state_for = |ok: bool, item: Item| match (ok, declined.contains(&item)) {
        (true, _) => State::Ok,
        (false, true) => State::Declined,
        (false, false) => State::Failing,
    };
    let mut findings = Vec::new();

    let socket = jiyu_platform::paths::control_socket()?;
    let daemon = client::status(&socket).await.ok();
    let home = crate::home()?;
    let agent_installed = service::plist_path(&home).exists();
    let agent_loaded = service::is_loaded();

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

    let stale_bundle = agent_loaded && matches!(notifications::bundle_is_current(), Ok(Some(false)));
    if let Some(status) = &daemon
        && let Some(finding) = daemon_binary_finding(status, stale_bundle)
    {
        findings.push(finding);
    }

    let servers = match &daemon {
        Some(_) => client::servers(&socket).await.ok(),
        None => None,
    };
    let ports = servers
        .as_ref()
        .map(|servers| servers.health_of(Item::StandardPorts).cloned());
    findings.push(match ports {
        Some(None) => older_daemon("Standard ports"),
        Some(Some(status)) => {
            let state = state_for(status.ok, Item::StandardPorts);
            ports_finding(status, state)
        }
        None => no_daemon("Standard ports"),
    });

    let ca_dir = ca::dir()?;
    let configured = crate::tld::configured();
    let tld = crate::tld::in_effect(configured, &ca_dir);
    if let Some(finding) = tld_finding(configured, tld, !declined.contains(&Item::Trust)) {
        findings.push(finding);
    }
    let root = jiyu_pki::ca::root_path(&ca_dir);
    let trusted = jiyu_pki::ca::exists(&ca_dir) && trust::is_trusted(&root)?;
    let narrow = jiyu_pki::ca::permits_only(&ca_dir, &[tld.as_str()]);
    findings.push(if trusted || registers {
        trust_finding(
            trusted,
            narrow,
            trust::is_supported(),
            &root,
            state_for(trusted, Item::Trust),
        )
    } else {
        turned_off_trust_finding()
    });

    findings.push(clients_finding(tld, &home, &root, daemon.is_some(), trusted, &declined).await);
    findings.push(shell_hook_finding(&home, &ssr::Files::locate()?, &state_for));
    if let Some(finding) = runtimes_finding(trusted) {
        findings.push(finding);
    }
    let config_dir = crate::config::dir()?;
    findings.push(config_finding(&config_dir));
    if let Some(finding) = rewrite_finding(&config_dir) {
        findings.push(finding);
    }
    if let Some(servers) = &servers {
        findings.extend(reserved_findings(servers));
        findings.extend(host_check_findings(servers));
        findings.extend(upgrade_findings(servers));
    }
    // The configured TLD rather than the one in effect: while the two
    // differ, this says what the names need once `--fix` has switched.
    findings.push(name_resolution(
        configured,
        declined.contains(&Item::NameResolution),
        servers.as_ref().map(crate::hosts::assigned).as_ref(),
    ));
    if cfg!(target_os = "macos") {
        findings.push(notifications_finding(state_for));
    }
    let lan = crate::config::load(&config_dir).is_ok_and(|config| config.lan);
    findings.push(network_finding(lan, servers.as_ref()));
    if let Some(servers) = &servers {
        let row = servers.health_of(Item::Interception);
        let now = match row {
            Some(row) if !row.ok => {
                let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, crate::browser::PORT));
                Some(crate::daemon::reserve::held_now(crate::browser::PORT, &[addr]).await)
            }
            _ => None,
        };
        findings.push(interception_finding(row, now.as_ref()));
    }
    Ok(findings)
}

/// The port the browser `jiyu browser` starts is pointed at, and, while
/// another program has it, which one (ADR 0042). The holder is looked up
/// here, as the reserved ports' is, because the one the daemon met may
/// have exited since.
pub fn interception_finding(
    row: Option<&jiyu_api::HealthStatus>,
    now: Option<&jiyu_api::Standing>,
) -> Finding {
    let port = crate::browser::PORT;
    let finding = |state, detail: String, fix| Finding {
        title: "Interception",
        state,
        detail,
        fix,
    };
    let Some(row) = row else {
        return older_daemon("Interception");
    };
    if row.ok {
        return finding(
            State::Ok,
            format!("listening on 127.0.0.1:{port} for the browser `jiyu browser` starts"),
            None,
        );
    }
    let cost = if row.declined {
        "which costs nothing until an approved jiyu.toml declares `intercept`"
    } else {
        "so the browser `jiyu browser` starts has no way through jiyu and nothing is intercepted"
    };
    let detail = match now {
        Some(jiyu_api::Standing::Taken { by: Some(holder) }) => format!(
            "port {port} is held by {} (pid {}), {cost}; quit it (`kill {}`) and jiyu takes the \
             port within seconds",
            holder.process_name, holder.pid, holder.pid
        ),
        Some(jiyu_api::Standing::Taken { by: None }) => format!(
            "port {port} is held by a program of another user on this machine, {cost}; only an \
             administrator can see whose (sudo lsof -nP -iTCP:{port} -sTCP:LISTEN)"
        ),
        Some(jiyu_api::Standing::Free) => {
            format!("port {port} is free now, and jiyu takes it within seconds")
        }
        _ => row.cause.clone().unwrap_or_default(),
    };
    let state = if row.declined {
        State::Declined
    } else {
        State::Failing
    };
    finding(state, detail, None)
}

/// Shown whether it is on or off: on, it says the URLs are shared and
/// lists them (requirements: 同一ネットワークへの公開); off, it is the
/// setting's choice.
pub fn network_finding(lan: bool, servers: Option<&jiyu_api::Servers>) -> Finding {
    let finding = |state, detail: String, fix| Finding {
        title: "Local network",
        state,
        detail,
        fix,
    };
    if !lan {
        return finding(
            State::Declined,
            "not shared; `lan = true` in the config shares every URL on the local network".to_owned(),
            None,
        );
    }
    let Some(servers) = servers else {
        return no_daemon("Local network");
    };
    let Some(row) = servers.health_of(Item::Network) else {
        return older_daemon("Local network");
    };
    if row.declined {
        return finding(
            State::Unknown,
            "the daemon has not read `lan = true` yet; it does within seconds".to_owned(),
            None,
        );
    }
    if !row.ok {
        let cause = row.cause.clone().unwrap_or_default();
        let fix = cause.contains("Local Network").then_some(Fix::LocalNetwork);
        return finding(State::Failing, cause, fix);
    }
    let mut detail = servers.network.as_ref().map_or_else(
        || "shared on the local network".to_owned(),
        |network| crate::cli::shared_line(network, crate::daemon::starts::now()),
    );
    for server in &servers.running {
        if let Some(url) = &server.network_url {
            let _ = write!(detail, "\n{url}  for {}", server.url);
        }
    }
    finding(State::Ok, detail, None)
}

/// A daemon from before the check answers without the row it reads, and a
/// restart puts this jiyu's daemon in its place.
fn older_daemon(title: &'static str) -> Finding {
    Finding {
        title,
        state: State::Unknown,
        detail: "unknown: the running daemon is older than this jiyu".to_owned(),
        fix: Some(Fix::RestartDaemon),
    }
}

fn no_daemon(title: &'static str) -> Finding {
    Finding {
        title,
        state: State::Unknown,
        detail: "unknown while the daemon is not running".to_owned(),
        fix: None,
    }
}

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
        (false, _) if state == State::Declined => {
            "browsers and curl warn about jiyu's certificates, as you chose".to_owned()
        }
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

/// No fix to offer: registering is what the setting asks jiyu not to do
/// (ADR 0029).
fn turned_off_trust_finding() -> Finding {
    Finding {
        title: "Trust",
        state: State::Declined,
        detail: "not registered, as `trust = false` in the config asks; browsers and curl warn \
                 about jiyu's certificates"
            .to_owned(),
        fix: None,
    }
}

/// Only while the config asks for a TLD the CA cannot vouch for: the
/// switch waits for a new CA, and making one is `--fix`'s (ADR 0032).
fn tld_finding(configured: Tld, in_effect: Tld, trusts: bool) -> Option<Finding> {
    if configured == in_effect {
        return None;
    }
    let trusted = if trusts { ", trusts it" } else { "" };
    Some(Finding {
        title: "TLD",
        state: State::Failing,
        detail: format!(
            "the config asks for .{configured}, but jiyu's CA vouches only for .{in_effect}, so \
             every URL still ends in .{in_effect}; `--fix` makes a CA for .{configured}{trusted} \
             and restarts the daemon, and the names jiyu has given out move to .{configured}"
        ),
        fix: Some(Fix::Tld(configured)),
    })
}

async fn clients_finding(
    tld: Tld,
    home: &std::path::Path,
    ca_root: &std::path::Path,
    daemon_running: bool,
    trusted: bool,
    declined: &std::collections::BTreeSet<Item>,
) -> Finding {
    let url = format!("https://jiyu-doctor.{tld}");
    if !daemon_running {
        return clients::not_running(&url);
    }
    let in_repo = match (ssr::Files::locate(), std::env::current_dir()) {
        (Ok(files), Ok(dir)) => clients::inside_a_repo_with_a_url(&files.repos, &dir),
        _ => false,
    };
    let proxy = ssr::proxy::in_the_way(tld.as_str());
    let bypass = ssr::proxy::bypass_here(tld.as_str());
    let asked = clients::ask_all(&url, bypass.as_deref()).await;
    let chose_this = declined.contains(&Item::Trust) || declined.contains(&Item::ShellHook);
    clients::finding(
        &url,
        &asked,
        chose_this,
        &clients::Surroundings {
            trusted,
            in_repo,
            variables_set: clients::variables_set_here(),
            browsers: clients::browsers_installed(home),
            ca_root: ca_root.to_owned(),
            proxy,
            tld: tld.as_str(),
        },
    )
}

/// A startup file another tool manages is one `--fix` cannot write either,
/// so for that shell the line to add is said here rather than offered as a
/// fix that would only say it again (#329).
fn shell_hook_finding(
    home: &std::path::Path,
    files: &ssr::Files,
    state_for: &impl Fn(bool, Item) -> State,
) -> Finding {
    hook_finding(home, files, &ssr::shells_in_use(home), state_for)
}

fn hook_finding(
    home: &std::path::Path,
    files: &ssr::Files,
    shells: &[ssr::Shell],
    state_for: &impl Fn(bool, Item) -> State,
) -> Finding {
    let (installed, missing): (Vec<&ssr::Shell>, Vec<&ssr::Shell>) =
        shells.iter().partition(|s| ssr::is_installed(home, **s));
    let names = |shells: &[&ssr::Shell]| shells.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ");
    let ok = !shells.is_empty() && missing.is_empty();
    let managed: Vec<_> = missing
        .iter()
        .filter_map(|shell| ssr::managed(home, **shell).map(|target| (**shell, target)))
        .collect();
    let detail = if shells.is_empty() {
        "no zsh, bash, or fish setup found; use `jiyu run` or `jiyu ca-env`".to_owned()
    } else if ok {
        format!("set by the hook in {}", names(&installed))
    } else {
        let mut detail = format!(
            "{} does not source jiyu's hook, so SSR there does not trust jiyu's CA",
            names(&missing)
        );
        for (shell, target) in &managed {
            let _ = write!(
                detail,
                "\n{} lives in {}, so another tool manages it; add this line to its source \
                 (with home-manager, to {}):\n  {}",
                ssr::startup_file(home, *shell).display(),
                target.display(),
                shell.home_manager_option(),
                ssr::startup_line(files, *shell),
            );
        }
        detail
    };
    Finding {
        title: "SSR trust",
        state: state_for(ok, Item::ShellHook),
        detail,
        fix: (missing.len() > managed.len()).then_some(Fix::ShellHook),
    }
}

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
/// The port each project's unified origin is declared on (ADR 0008;
/// requirements: 予約ポート).
///
/// A held port is reported as working rather than left out: the user wrote
/// a number in their settings and the answer to "is it mine?" is the point
/// of the line. The two ways it can fail are the two the requirements name
/// — somebody else has it, and two projects wanted it — and `--fix` takes
/// on neither: taking a port from a running process is `jiyu port --take`,
/// which the user runs after reading the pid here, and two projects naming
/// one number is a thing only they can settle.
fn reserved_findings(servers: &jiyu_api::Servers) -> Vec<Finding> {
    servers
        .reserved
        .iter()
        .map(|reserved| {
            let beside = crate::cli::coresident(servers, reserved.port);
            let detail = match (&reserved.standing, beside) {
                (jiyu_api::Standing::Held, None) => format!(
                    "port {} held for `{}`, so no dev server takes it",
                    reserved.port, reserved.project
                ),
                (jiyu_api::Standing::Held, Some(other)) => format!(
                    "port {} is held for `{}`, and {} (pid {}) is listening on it too; \
                     connections to loopback reach jiyu, so that server has no URL and nothing \
                     reaches it. Stop it listening on every interface (Vite: `server.host`, \
                     `--host`), and it moves to a free port and gets one.",
                    reserved.port, reserved.project, other.process_name, other.pid
                ),
                (jiyu_api::Standing::Taken { by: Some(holder) }, _) => format!(
                    "port {} is held by {} (pid {}), not by jiyu, so `{}` presents an origin that \
                     reaches that process; `jiyu port --take {}` takes it, which cuts off whatever \
                     is talking to it",
                    reserved.port, holder.process_name, holder.pid, reserved.project, reserved.port
                ),
                (jiyu_api::Standing::Taken { by: None }, _) => format!(
                    "port {} is taken and nothing of yours listens on it, so it belongs to another \
                     user on this machine; only an administrator can see whose \
                     (sudo lsof -nP -iTCP:{} -sTCP:LISTEN)",
                    reserved.port, reserved.port
                ),
                (jiyu_api::Standing::Free, _) => format!(
                    "port {} was taken when jiyu started and is free now, so `{}` presents an \
                     origin nothing answers; jiyu does not take it by itself, and \
                     `jiyu port --take {}` holds it",
                    reserved.port, reserved.project, reserved.port
                ),
                (jiyu_api::Standing::Lost { to }, _) => format!(
                    "port {} is declared by `{}` and by `{to}`, and `{to}` has it; give `{}` a \
                     number of its own in `projects.{}.rewrite`",
                    reserved.port, reserved.project, reserved.project, reserved.project
                ),
            };
            let held = matches!(reserved.standing, jiyu_api::Standing::Held) && beside.is_none();
            Finding {
                title: "Reserved port",
                state: if held { State::Ok } else { State::Failing },
                detail,
                fix: None,
            }
        })
        .collect()
}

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
fn ports_finding(status: jiyu_api::HealthStatus, state: State) -> Finding {
    if status.ok {
        return Finding {
            title: "Standard ports",
            state,
            detail: "serving https://<name>.localhost on ports 80 and 443".to_owned(),
            fix: None,
        };
    }
    Finding {
        title: "Standard ports",
        state,
        detail: status.cause.unwrap_or_default(),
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
        .map_or_default(std::iter::Iterator::collect);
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
///
/// `assigned` is every name jiyu has given out, when the daemon answered.
pub fn name_resolution(tld: Tld, declined: bool, assigned: Option<&BTreeSet<String>>) -> Finding {
    let ours = jiyu_platform::resolver::points_at(tld.as_str(), crate::daemon::dns::PORT);
    let registered = jiyu_platform::hosts::HostsFile::system()
        .registered()
        .unwrap_or_default();
    let lacking =
        assigned.and_then(|assigned| crate::hosts::lacking(&registered, assigned.iter().map(String::as_str)));
    name_resolution_finding(tld, resolves(tld.as_str()), ours, declined, lacking.as_deref())
}

/// The line itself, given what the machine answers. Split out because the
/// machine jiyu is developed on resolves these names natively, so the
/// failing half of this — the half the whole feature is for — would
/// otherwise be reachable by no test here.
///
/// `jiyu hosts add` is named only where the other two ways have nothing
/// left to offer: on an OS without `/etc/resolver`, and where the user
/// turned the resolver file down (ADR 0003).
fn name_resolution_finding(
    tld: Tld,
    resolves: bool,
    ours: bool,
    declined: bool,
    lacking: Option<&[String]>,
) -> Finding {
    let helper = jiyu_platform::resolver::path(tld.as_str());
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
    match lacking {
        Some([]) => {
            return Finding {
                title: "Name resolution",
                state: State::Ok,
                detail: format!(
                    "*.{tld} does not resolve to loopback by itself, and {} has every name jiyu \
                     has given out",
                    jiyu_platform::hosts::PATH
                ),
                fix: None,
            };
        }
        Some(lacking) => {
            return Finding {
                title: "Name resolution",
                state: State::Failing,
                detail: crate::hosts::lacking_cause(tld, lacking),
                fix: None,
            };
        }
        None => {}
    }
    let lost = format!(
        "*.{tld} does not resolve to loopback; {} cannot reach jiyu's names",
        crate::hosts::left_out(tld)
    );
    if !jiyu_platform::resolver::is_supported() {
        return Finding {
            title: "Name resolution",
            state: State::Failing,
            detail: if tld.browsers_resolve() {
                format!(
                    "{lost}. Chrome, Firefox, and Edge resolve them on their own; for the rest, \
                     this OS needs systemd-resolved, or `jiyu hosts add` to write the names into \
                     /etc/hosts"
                )
            } else {
                format!("{lost}. `jiyu hosts add` writes the names into /etc/hosts")
            },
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
    } else if declined {
        format!(
            "{lost}; {} would send them to jiyu's own DNS, or `jiyu hosts add` writes the names \
             into /etc/hosts",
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
            browser_proxy: None,
        }
    }

    #[test]
    fn a_startup_file_another_tool_manages_gets_the_line_rather_than_the_fix() {
        let home = tempfile::tempdir().unwrap();
        let files = ssr::Files::new(&home.path().join("data"));
        let store = home.path().join("store-zshenv");
        std::fs::write(&store, "export EDITOR=vi\n").unwrap();
        std::os::unix::fs::symlink(&store, home.path().join(".zshenv")).unwrap();
        let state_for = |ok: bool, _: Item| if ok { State::Ok } else { State::Failing };

        let finding = hook_finding(home.path(), &files, &[ssr::Shell::Zsh], &state_for);
        assert_eq!(finding.state, State::Failing);
        assert_eq!(finding.fix, None, "--fix cannot write a managed file either");
        assert!(
            finding.detail.contains("programs.zsh.envExtra"),
            "{}",
            finding.detail
        );
        assert!(finding.detail.contains(ssr::MARKER), "{}", finding.detail);
        assert!(finding.detail.contains("store-zshenv"), "{}", finding.detail);

        // A shell whose file jiyu can write keeps the fix, and gets no line.
        std::fs::write(home.path().join(".bashrc"), "").unwrap();
        let finding = hook_finding(
            home.path(),
            &files,
            &[ssr::Shell::Zsh, ssr::Shell::Bash],
            &state_for,
        );
        assert_eq!(finding.fix, Some(Fix::ShellHook));
        assert!(!finding.detail.contains("bashrcExtra"), "{}", finding.detail);
    }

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

    #[test]
    fn a_trust_the_user_turned_down_is_shown_without_the_steps_to_undo_it() {
        // `jiyu init` and `jiyu untrust` both end here, so the line names
        // neither (requirements: 縮退と修復).
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, true, true, root, State::Declined);
        assert!(finding.detail.contains("warn"), "{}", finding.detail);
        assert!(!finding.detail.contains("add-trusted-cert"), "{}", finding.detail);
        assert!(!finding.detail.contains("Keychain Access"), "{}", finding.detail);
        let said = super::super::report(&[finding]);
        assert!(said.contains("you turned this down"), "{said}");
        assert!(!said.contains("jiyu init"), "{said}");
    }

    #[test]
    fn the_setting_not_to_register_is_shown_without_offering_to_register() {
        let finding = turned_off_trust_finding();
        assert!(finding.detail.contains("trust = false"), "{}", finding.detail);
        let said = super::super::report(&[finding]);
        assert!(said.starts_with("- Trust"), "{said}");
        assert!(!said.contains("--fix"), "{said}");
        assert!(!said.contains("sudo"), "{said}");
    }

    #[test]
    fn an_os_without_a_trust_store_is_offered_no_fix() {
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, true, false, root, State::Failing);
        assert_eq!(finding.fix, None);
        assert!(!finding.detail.contains("sudo"), "{}", finding.detail);
        assert!(finding.detail.contains("no trust store"), "{}", finding.detail);
        assert!(finding.detail.contains("/data/ca/root.pem"), "{}", finding.detail);
    }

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

    #[test]
    fn a_daemon_from_another_build_of_the_same_version_is_named_too() {
        let mine = env!("CARGO_PKG_VERSION");
        let stale = daemon_binary_finding(&status(mine, jiyu_api::API_VERSION), true).expect("a finding");
        assert_eq!(stale.state, State::Failing);
        assert_eq!(stale.fix, Some(Fix::RestartDaemon));
        assert!(stale.detail.contains("another build"), "{}", stale.detail);
    }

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
            network_url: None,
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

    #[test]
    fn a_declared_port_is_reported_whether_or_not_jiyu_got_it() {
        let servers = jiyu_api::Servers {
            reserved: vec![
                jiyu_api::ReservedPort {
                    port: 3000,
                    project: "shop".into(),
                    standing: jiyu_api::Standing::Held,
                },
                jiyu_api::ReservedPort {
                    port: 4000,
                    project: "docs".into(),
                    standing: jiyu_api::Standing::Taken {
                        by: Some(jiyu_api::Holder {
                            pid: 812,
                            process_name: "caddy".into(),
                        }),
                    },
                },
                jiyu_api::ReservedPort {
                    port: 5000,
                    project: "api".into(),
                    standing: jiyu_api::Standing::Taken { by: None },
                },
                jiyu_api::ReservedPort {
                    port: 3000,
                    project: "admin".into(),
                    standing: jiyu_api::Standing::Lost { to: "shop".into() },
                },
            ],
            ..jiyu_api::Servers::default()
        };
        let findings = reserved_findings(&servers);
        let states: Vec<State> = findings.iter().map(|f| f.state).collect();
        assert_eq!(
            states,
            [State::Ok, State::Failing, State::Failing, State::Failing]
        );
        // The pid and the process name the requirement asks for, and the
        // one command that takes the port, said together.
        assert!(findings[1].detail.contains("caddy (pid 812)"), "{findings:?}");
        assert!(
            findings[1].detail.contains("jiyu port --take 4000"),
            "{findings:?}"
        );
        // Another user's: nothing of this user's listens there, so the
        // line says that rather than naming nobody.
        assert!(findings[2].detail.contains("another user"), "{findings:?}");
        assert!(findings[3].detail.contains("`shop` has it"), "{findings:?}");
        // None of the three is `--fix`'s: taking a port cuts off whatever
        // is talking to the process that has it.
        assert!(findings.iter().all(|f| f.fix.is_none()));
    }

    #[test]
    fn a_server_that_bound_a_held_port_anyway_turns_the_line_red() {
        let servers = jiyu_api::Servers {
            reserved: vec![jiyu_api::ReservedPort {
                port: 3000,
                project: "shop".into(),
                standing: jiyu_api::Standing::Held,
            }],
            excluded: vec![jiyu_api::ExcludedServer {
                pid: 77,
                port: 3000,
                process_name: "node".into(),
                reason: "listening on the port held for the unified origin of `shop`".into(),
            }],
            ..jiyu_api::Servers::default()
        };
        let findings = reserved_findings(&servers);
        assert_eq!(findings[0].state, State::Failing);
        assert!(findings[0].detail.contains("node (pid 77)"), "{findings:?}");
        assert!(findings[0].detail.contains("server.host"), "{findings:?}");
    }

    #[test]
    fn the_standard_ports_line_carries_what_has_them() {
        let why = "ports 80 and 443 held by caddy (pid 4210), a process of yours";
        let mut failing = ports(false);
        let cause = format!("{}; {why}", failing.cause.take().unwrap());
        failing.cause = Some(cause.clone());
        let named = ports_finding(failing, State::Failing);
        assert_eq!(named.detail, cause);
        // What the user loses comes first: no URL works until the ports are
        // back (#106).
        assert!(named.detail.contains("can give out no URLs"), "{}", named.detail);
        assert_eq!(named.fix, Some(Fix::Agent));

        // A row that is not failing says what it serves, whatever its cause.
        let working = ports_finding(ports(true), State::Ok);
        assert!(!working.detail.contains("caddy"), "{}", working.detail);
    }

    #[test]
    fn a_machine_that_cannot_resolve_the_names_is_offered_the_resolver_file() {
        let finding = name_resolution_finding(Tld::LOCALHOST, false, false, false, None);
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

    #[cfg(target_os = "macos")]
    #[test]
    fn a_resolver_file_with_nothing_answering_is_called_out_as_that() {
        let finding = name_resolution_finding(Tld::LOCALHOST, false, true, false, None);
        assert_eq!(finding.state, State::Failing);
        assert!(finding.detail.contains("not answering"), "{}", finding.detail);
        assert_eq!(finding.fix, Some(Fix::NameResolution));

        // Turned down in `jiyu init`: the user's choice, not a failure,
        // and `--fix` asks before turning it on (requirements: 縮退と修復).
        let declined = name_resolution_finding(Tld::LOCALHOST, false, false, true, None);
        assert_eq!(declined.state, State::Declined);
        assert!(super::super::report(&[declined]).contains("you turned this down"));
    }

    #[test]
    fn a_tld_the_ca_cannot_vouch_for_waits_for_the_fix() {
        let test: Tld = "test".parse().unwrap();
        assert_eq!(tld_finding(Tld::LOCALHOST, Tld::LOCALHOST, true), None);

        let pending = tld_finding(test, Tld::LOCALHOST, true).expect("a switch to make");
        assert_eq!(pending.state, State::Failing);
        assert_eq!(pending.fix, Some(Fix::Tld(test)));
        assert!(pending.detail.contains("asks for .test"), "{}", pending.detail);
        assert!(
            pending.detail.contains("still ends in .localhost"),
            "{}",
            pending.detail
        );
        assert!(pending.detail.contains("trusts it"), "{}", pending.detail);

        // Untrusted by the user's choice: the new CA is made, not trusted.
        let untrusted = tld_finding(test, Tld::LOCALHOST, false).expect("a switch to make");
        assert!(!untrusted.detail.contains("trusts it"), "{}", untrusted.detail);

        // Resolution is checked for the TLD asked for, not the one in effect.
        let finding = name_resolution_finding(test, false, false, false, None);
        assert!(finding.detail.starts_with("*.test"), "{}", finding.detail);
        assert!(!finding.detail.contains("Chrome"), "{}", finding.detail);
        if cfg!(target_os = "macos") {
            assert!(
                finding.detail.contains("/etc/resolver/test"),
                "{}",
                finding.detail
            );
        }
    }

    #[test]
    fn a_working_machine_says_whether_jiyu_is_what_makes_it_work() {
        let native = name_resolution_finding(Tld::LOCALHOST, true, false, false, None);
        assert_eq!(native.state, State::Ok);
        assert_eq!(native.fix, None);
        assert!(!native.detail.contains("/etc/resolver"), "{}", native.detail);

        let through_jiyu = name_resolution_finding(Tld::LOCALHOST, true, true, false, None);
        assert_eq!(through_jiyu.state, State::Ok);
        assert!(
            through_jiyu.detail.contains("jiyu's own DNS"),
            "{}",
            through_jiyu.detail
        );
    }

    #[test]
    fn the_hosts_file_is_named_only_where_the_other_ways_have_failed() {
        let hosts = "`jiyu hosts add`";

        // Names that resolve, or, where there is /etc/resolver, a resolver
        // file still to write or to wake.
        let supported = jiyu_platform::resolver::is_supported();
        for (resolves, ours) in [(true, false), (true, true), (false, true), (false, false)] {
            let finding = name_resolution_finding(Tld::LOCALHOST, resolves, ours, false, None);
            assert_eq!(
                finding.detail.contains(hosts),
                !resolves && !supported,
                "{}",
                finding.detail
            );
        }

        // The resolver file turned down: what is left is the hosts file.
        let declined = name_resolution_finding(Tld::LOCALHOST, false, false, true, None);
        assert!(declined.detail.contains(hosts), "{}", declined.detail);

        // jiyu's lines are there and hold every name.
        let covered = name_resolution_finding(Tld::LOCALHOST, false, false, true, Some(&[]));
        assert_eq!(covered.state, State::Ok);
        assert!(covered.detail.contains("/etc/hosts"), "{}", covered.detail);

        // A name given out since the last `jiyu hosts add`.
        let lacking = ["new.shop.localhost".to_owned()];
        let behind = name_resolution_finding(Tld::LOCALHOST, false, false, false, Some(&lacking));
        assert_eq!(behind.state, State::Failing);
        assert!(behind.detail.contains("new.shop.localhost"), "{}", behind.detail);
        assert!(behind.detail.contains(hosts), "{}", behind.detail);
    }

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
        assert!(!named.detail.contains("`tld`"), "{}", named.detail);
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

    fn network_row(ok: bool, cause: Option<&str>) -> jiyu_api::HealthStatus {
        jiyu_api::HealthStatus {
            item: Item::Network.name().to_owned(),
            ok,
            cause: cause.map(str::to_owned),
            fix: (!ok).then(|| Item::Network.fix().to_owned()),
            declined: false,
            lost: false,
        }
    }

    #[test]
    fn sharing_on_the_network_lists_the_shared_urls_while_it_is_on() {
        let servers = jiyu_api::Servers {
            running: vec![jiyu_api::RunningServer {
                network_url: Some("https://main-shop.local".to_owned()),
                ..running("https://main.shop.localhost")
            }],
            health: vec![network_row(true, None)],
            network: Some(jiyu_api::Network {
                addresses: vec!["192.168.1.5".to_owned()],
                changed: None,
            }),
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(true, Some(&servers));
        assert_eq!(finding.state, State::Ok);
        assert!(
            finding
                .detail
                .starts_with("Shared on the local network at 192.168.1.5"),
            "{}",
            finding.detail
        );
        assert!(
            finding
                .detail
                .contains("https://main-shop.local  for https://main.shop.localhost"),
            "{}",
            finding.detail
        );

        let off = network_finding(false, Some(&servers));
        assert_eq!(off.state, State::Declined);
        assert!(off.detail.contains("lan = true"), "{}", off.detail);
    }

    #[test]
    fn no_permission_to_use_the_network_is_fixed_in_the_settings() {
        let servers = jiyu_api::Servers {
            health: vec![network_row(
                false,
                Some(
                    "macOS has not let jiyu use the local network (System Settings, Privacy & Security, Local Network)",
                ),
            )],
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(true, Some(&servers));
        assert_eq!(finding.state, State::Failing);
        assert_eq!(finding.fix, Some(Fix::LocalNetwork));

        let taken = jiyu_api::Servers {
            health: vec![network_row(false, Some("0.0.0.0:443 could not be taken"))],
            ..jiyu_api::Servers::default()
        };
        assert_eq!(
            network_finding(true, Some(&taken)).fix,
            None,
            "the settings do not help there"
        );
    }

    fn interception_row(ok: bool, declined: bool) -> jiyu_api::HealthStatus {
        jiyu_api::HealthStatus {
            item: Item::Interception.name().to_owned(),
            ok,
            cause: (!ok).then(|| "port 8481 is held by another program".to_owned()),
            fix: (!ok && !declined).then(|| Item::Interception.fix().to_owned()),
            declined,
            lost: false,
        }
    }

    #[test]
    fn a_held_interception_port_names_its_holder_and_how_to_free_it() {
        let node = jiyu_api::Standing::Taken {
            by: Some(jiyu_api::Holder {
                pid: 4121,
                process_name: "node".to_owned(),
            }),
        };
        let held = interception_finding(Some(&interception_row(false, false)), Some(&node));
        assert_eq!(held.state, State::Failing);
        assert!(
            held.detail
                .starts_with("port 8481 is held by node (pid 4121), so the browser"),
            "{}",
            held.detail
        );
        assert!(held.detail.contains("`kill 4121`"), "{}", held.detail);

        let undeclared = interception_finding(Some(&interception_row(false, true)), Some(&node));
        assert_eq!(
            undeclared.state,
            State::Declined,
            "nothing is intercepted to lose"
        );
        assert!(
            undeclared.detail.contains("node (pid 4121)"),
            "{}",
            undeclared.detail
        );
        assert!(
            undeclared.detail.contains("costs nothing"),
            "{}",
            undeclared.detail
        );

        let other = jiyu_api::Standing::Taken { by: None };
        let unseen = interception_finding(Some(&interception_row(false, false)), Some(&other));
        assert!(
            unseen.detail.contains("sudo lsof -nP -iTCP:8481"),
            "{}",
            unseen.detail
        );

        let ok = interception_finding(Some(&interception_row(true, false)), None);
        assert_eq!(ok.state, State::Ok);
    }

    #[test]
    fn an_interception_port_freed_since_says_jiyu_takes_it_and_otherwise_the_daemons_cause() {
        let free = interception_finding(
            Some(&interception_row(false, false)),
            Some(&jiyu_api::Standing::Free),
        );
        assert_eq!(free.state, State::Failing);
        assert_eq!(
            free.detail,
            "port 8481 is free now, and jiyu takes it within seconds"
        );

        let unasked = interception_finding(Some(&interception_row(false, false)), None);
        assert_eq!(unasked.detail, "port 8481 is held by another program");
    }

    #[test]
    fn a_daemon_without_the_rows_is_told_apart_from_no_daemon_at_all() {
        let older = interception_finding(None, None);
        assert_eq!(older.state, State::Unknown);
        assert_eq!(older.fix, Some(Fix::RestartDaemon));
        assert!(older.detail.contains("older than this jiyu"), "{}", older.detail);

        let none = network_finding(true, None);
        assert_eq!(none.state, State::Unknown);
        assert_eq!(none.fix, None);
        assert!(none.detail.contains("not running"), "{}", none.detail);

        let rowless = network_finding(true, Some(&jiyu_api::Servers::default()));
        assert_eq!(rowless.state, State::Unknown);
        assert_eq!(rowless.fix, Some(Fix::RestartDaemon));
    }

    #[test]
    fn sharing_turned_on_since_the_daemon_read_the_config_waits_for_it() {
        let servers = jiyu_api::Servers {
            health: vec![jiyu_api::HealthStatus {
                declined: true,
                ..network_row(false, None)
            }],
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(true, Some(&servers));
        assert_eq!(finding.state, State::Unknown);
        assert!(
            finding.detail.contains("has not read `lan = true` yet"),
            "{}",
            finding.detail
        );

        let shared = jiyu_api::Servers {
            health: vec![network_row(true, None)],
            ..jiyu_api::Servers::default()
        };
        assert_eq!(
            network_finding(true, Some(&shared)).detail,
            "shared on the local network"
        );
    }

    #[test]
    fn a_config_that_does_not_parse_is_failing_and_the_last_good_one_kept() {
        let dir = tempfile::tempdir().unwrap();
        let none = config_finding(dir.path());
        assert_eq!(none.state, State::Ok);
        assert!(none.detail.contains("using the defaults"), "{}", none.detail);

        std::fs::write(dir.path().join("config.toml"), "tld = [\n").unwrap();
        let broken = config_finding(dir.path());
        assert_eq!(broken.state, State::Failing);
        assert!(
            broken.detail.ends_with("; the daemon keeps the last good config"),
            "{}",
            broken.detail
        );
    }

    #[test]
    fn a_json_config_beside_a_toml_one_is_said_to_be_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "").unwrap();
        std::fs::write(dir.path().join("config.json"), "{}").unwrap();
        let finding = config_finding(dir.path());
        assert_eq!(finding.state, State::Ok);
        assert!(
            finding
                .detail
                .ends_with("config.json is ignored because config.toml is used"),
            "{}",
            finding.detail
        );
    }

    fn usage(resident_memory_bytes: u64) -> jiyu_api::Usage {
        jiyu_api::Usage {
            uptime_seconds: 100.0,
            cpu_seconds: 1.0,
            resident_memory_bytes,
            peak_memory_bytes: 40 * 1024 * 1024,
        }
    }

    #[test]
    fn the_daemons_usage_leads_with_the_resident_set_against_its_target() {
        assert_eq!(resources(None), "");
        assert_eq!(
            resources(Some(usage(12 * 1024 * 1024))),
            ", using 1.00% of a core since it started and holding 12 MB of the 50 MB it is allowed, 40 MB at its peak"
        );
        assert_eq!(
            resources(Some(usage(0))),
            ", using 1.00% of a core since it started and holding 40 MB at its peak",
            "a daemon from before the resident set was reported"
        );
    }
}
