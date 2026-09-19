//! `jiyu doctor [--fix]`: what works, what does not, and how to fix it
//! (requirements: jiyu doctor, 縮退と修復).
//!
//! The checks run in the CLI itself where they can, so `doctor` still says
//! something useful when the daemon is not running.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::fmt::Write as _;
use std::net::ToSocketAddrs;
use std::process::ExitCode;

use jiyu_core::health::Item;
use jiyu_platform::notify::Permission;
use jiyu_platform::service::{self, Ports};
use jiyu_platform::trust;

use crate::choices::Choices;
use crate::init::{Asker, install_agent};
use crate::{ca, client, notifications, ssr};

/// One line of the report.
#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub title: &'static str,
    pub state: State,
    pub detail: String,
    /// What `--fix` would do, if anything.
    pub fix: Option<Fix>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Ok,
    Failing,
    /// Not working because the user turned it down in `jiyu init`.
    Declined,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    Trust,
    /// Install or reload the `LaunchAgent`, which also brings back ports 80 and 443.
    Agent,
    /// Ask macOS to let jiyu notify, or open the settings if it was turned off.
    Notifications,
    /// Add the hook line to the shells that lack it.
    ShellHook,
}

pub async fn run(fix: bool, assume_yes: bool) -> anyhow::Result<ExitCode> {
    let findings = diagnose().await?;
    print!("{}", report(&findings));

    if fix {
        let ask = Asker::new(assume_yes);
        let mut agent_done = false;
        for finding in &findings {
            let (Some(what), State::Failing | State::Declined) = (finding.fix, finding.state) else {
                continue;
            };
            let question = format!("Fix \"{}\"?", finding.title);
            // Something the user turned down is only turned on when they say so.
            let go = if finding.state == State::Declined {
                ask.explicit_yes(&format!("{question} You turned this down in `jiyu init`."))?
            } else {
                ask.yes(&question)?
            };
            if !go {
                continue;
            }
            match what {
                Fix::Trust => {
                    Choices::set(&[Item::Trust], false)?;
                    let root = jiyu_pki::ca::root_path(&ca::dir()?);
                    trust::register(&root)?;
                }
                Fix::Agent if !agent_done => {
                    Choices::set(&[Item::Autostart, Item::StandardPorts], false)?;
                    let home = std::env::home_dir()
                        .ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
                    let ports = install_agent(&home, &jiyu_platform::paths::control_socket()?).await?;
                    if ports == Ports::None {
                        println!(
                            "  launchd could not open ports 80 and 443; another program may be using them."
                        );
                    }
                    agent_done = true;
                }
                Fix::Agent => {}
                Fix::ShellHook => {
                    Choices::set(&[Item::ShellHook], false)?;
                    let home = std::env::home_dir()
                        .ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
                    let missing: Vec<_> = ssr::shells_in_use(&home)
                        .into_iter()
                        .filter(|s| !ssr::is_installed(&home, *s))
                        .collect();
                    crate::init::install_shell_hooks(&home, &missing)?;
                }
                Fix::Notifications => {
                    Choices::set(&[Item::Notifications], false)?;
                    // macOS asks only once; after a "Don't Allow", only
                    // System Settings can turn notifications on.
                    if notifications::query(true)? == Some(Permission::Denied) {
                        println!("  Turn on \"Allow notifications\" for jiyu in the settings that opened.");
                        notifications::open_settings()?;
                    }
                }
            }
        }
        println!();
        let after = diagnose().await?;
        print!("{}", report(&after));
        return Ok(exit_code(&after));
    }
    Ok(exit_code(&findings))
}

async fn diagnose() -> anyhow::Result<Vec<Finding>> {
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

    findings.push(match (&daemon, agent_loaded) {
        (Some(status), true) => Finding {
            title: "Daemon",
            state: State::Ok,
            detail: format!("running, started at login (jiyu {})", status.daemon_version),
            fix: None,
        },
        (Some(status), false) => Finding {
            title: "Daemon",
            state: state_for(false, Item::Autostart),
            detail: format!(
                "running by hand (jiyu {}); it will not start at login",
                status.daemon_version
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
    });

    // The daemon knows whether launchd handed it the ports.
    let ports = match &daemon {
        Some(_) => client::servers(&socket)
            .await
            .ok()
            .map(|servers| servers.health.into_iter().find(|h| h.item == "standard ports")),
        None => None,
    };
    findings.push(match ports {
        // A daemon from before this check answers without it.
        Some(None) => Finding {
            title: "Standard ports",
            state: State::Unknown,
            detail: "the running daemon is older than this jiyu; restart it with \
                     `jiyu daemon stop && jiyu daemon start`"
                .to_owned(),
            fix: None,
        },
        Some(Some(status)) => {
            let state = state_for(status.ok, Item::StandardPorts);
            ports_finding(status, state)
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
    findings.push(Finding {
        title: "Trust",
        state: state_for(trusted, Item::Trust),
        detail: if trusted {
            "the System keychain trusts jiyu's root CA".to_owned()
        } else {
            "browsers and curl warn about jiyu's certificates".to_owned()
        },
        fix: (!trusted).then_some(Fix::Trust),
    });

    findings.push(shell_hook_finding(&home, &state_for));
    if let Some(finding) = runtimes_finding(trusted) {
        findings.push(finding);
    }
    findings.push(config_finding(&crate::config::dir()?));
    findings.push(name_resolution());
    if cfg!(target_os = "macos") {
        findings.push(notifications_finding(state_for));
    }
    Ok(findings)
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

/// Whether the config file can be read. The daemon keeps its last good
/// config when it cannot, so an error here means edits are not in effect.
fn config_finding(dir: &std::path::Path) -> Finding {
    let located = crate::config::locate(dir);
    let (state, mut detail) = match (&located.path, crate::config::load(dir)) {
        (None, _) => (
            State::Ok,
            format!("no config file in {}; using the defaults", dir.display()),
        ),
        (Some(path), Ok(_)) => (State::Ok, format!("{} is in effect", path.display())),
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

/// Whether `*.localhost` resolves to loopback without any setup (ADR 0003).
fn name_resolution() -> Finding {
    let resolved: Vec<_> = ("jiyu-doctor.localhost", 443)
        .to_socket_addrs()
        .map(std::iter::Iterator::collect)
        .unwrap_or_default();
    let ok = !resolved.is_empty() && resolved.iter().all(|a| a.ip().is_loopback());
    Finding {
        title: "Name resolution",
        state: if ok { State::Ok } else { State::Failing },
        detail: if ok {
            "*.localhost resolves to loopback".to_owned()
        } else {
            "*.localhost does not resolve to loopback; Safari and curl cannot reach jiyu's names".to_owned()
        },
        fix: None,
    }
}

pub fn report(findings: &[Finding]) -> String {
    let mut out = String::new();
    for f in findings {
        let mark = match f.state {
            State::Ok => "✓",
            State::Failing => "✗",
            State::Declined => "-",
            State::Unknown => "?",
        };
        let _ = writeln!(out, "{mark} {:<16} {}", f.title, f.detail);
        match (f.state, f.fix) {
            (State::Failing, Some(_)) => out.push_str("  fix: jiyu doctor --fix\n"),
            (State::Declined, Some(_)) => {
                out.push_str("  you turned this down in `jiyu init`; `jiyu doctor --fix` turns it on\n");
            }
            _ => {}
        }
    }
    out
}

fn exit_code(findings: &[Finding]) -> ExitCode {
    if findings.iter().any(|f| f.state == State::Failing) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(state: State, fix: Option<Fix>) -> Finding {
        Finding {
            title: "Trust",
            state,
            detail: "detail".into(),
            fix,
        }
    }

    #[test]
    fn failing_items_point_at_the_fix() {
        let out = report(&[finding(State::Failing, Some(Fix::Trust))]);
        assert!(out.starts_with("✗ Trust"));
        assert!(out.contains("fix: jiyu doctor --fix"));
        assert_eq!(exit_code(&[finding(State::Failing, None)]), ExitCode::FAILURE);
    }

    #[test]
    fn declined_items_are_shown_as_a_choice_and_do_not_fail() {
        let findings = [finding(State::Declined, Some(Fix::Trust))];
        let out = report(&findings);
        assert!(out.starts_with("- Trust"));
        assert!(out.contains("you turned this down"));
        assert!(!out.contains("fix:"));
        assert_eq!(exit_code(&findings), ExitCode::SUCCESS);
    }

    #[test]
    fn this_machine_resolves_localhost_names_to_loopback() {
        // macOS 26 and later, systemd-resolved, and glibc with nss-myhostname do this.
        if cfg!(target_os = "macos") {
            assert_eq!(name_resolution().state, State::Ok);
        }
    }
}
