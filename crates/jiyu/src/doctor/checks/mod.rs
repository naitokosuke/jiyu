//! The checks behind `jiyu doctor`: each returns one line of the report.

mod clients;
mod config;
mod daemon;
mod dev_servers;
mod interception;
mod name_resolution;
mod network;
mod notifications;
mod ports;
mod shell_hook;
mod tld;
mod trust;

use std::io::IsTerminal;

use jiyu_core::health::Item;
use jiyu_platform::service;

use super::{Finding, Fix, State};
use crate::choices::Choices;
use crate::{ca, client, ssr};

use clients::clients_finding;
use config::{config_finding, rewrite_finding};
use daemon::{crash_loop_finding, daemon_binary_finding, resources};
use dev_servers::{host_check_findings, upgrade_findings};
pub use interception::interception_finding;
pub use name_resolution::{name_resolution, resolves};
pub use network::network_finding;
use notifications::notifications_finding;
use ports::{ports_finding, reserved_findings};
use shell_hook::{runtimes_finding, shell_hook_finding};
use tld::tld_finding;
use trust::{trust_finding, turned_off_trust_finding};

pub async fn diagnose(live: bool) -> anyhow::Result<Vec<Finding>> {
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
    let mut findings = Findings::new(live);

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
                title: Item::Autostart.title(),
                state: State::Ok,
                detail: format!(
                    "running, started at login (jiyu {}){}; `jiyu logs` shows what it wrote",
                    status.daemon_version,
                    resources(status.usage)
                ),
                fix: None,
            },
            (Some(status), false) => Finding {
                title: Item::Autostart.title(),
                state: state_for(false, Item::Autostart),
                detail: format!(
                    "running by hand (jiyu {}){}; it will not start at login",
                    status.daemon_version,
                    resources(status.usage)
                ),
                fix: Some(Fix::Agent),
            },
            (None, _) => Finding {
                title: Item::Autostart.title(),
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

    let stale_bundle = agent_loaded && matches!(crate::notifications::bundle_is_current(), Ok(Some(false)));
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
        Some(None) => older_daemon(Item::StandardPorts.title()),
        Some(Some(status)) => {
            let state = state_for(status.ok, Item::StandardPorts);
            ports_finding(status, state)
        }
        None => no_daemon(Item::StandardPorts.title()),
    });

    let ca_dir = ca::dir()?;
    let configured = crate::tld::configured();
    let tld = crate::tld::in_effect(configured, &ca_dir);
    if let Some(finding) = tld_finding(configured, tld, !declined.contains(&Item::Trust)) {
        findings.push(finding);
    }
    let root = jiyu_pki::ca::root_path(&ca_dir);
    let trusted = jiyu_pki::ca::exists(&ca_dir) && jiyu_platform::trust::is_trusted(&root)?;
    let wider = trust::wider_scope(&ca_dir, tld);
    findings.push(if trusted || registers {
        trust_finding(
            trusted,
            wider.as_deref(),
            jiyu_platform::trust::is_supported(),
            &root,
            state_for(trusted, Item::Trust),
        )
    } else {
        turned_off_trust_finding()
    });

    let asking = {
        let running = daemon.is_some();
        let (home, root, declined) = (home.clone(), root.clone(), declined.clone());
        tokio::spawn(async move { clients_finding(tld, &home, &root, running, trusted, &declined).await })
    };
    findings.wait(
        "Clients",
        format!("asking {}", crate::doctor::clients::names()),
        asking,
    );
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
    findings.finish().await
}

enum Slot {
    Ready(Finding),
    Waiting {
        title: &'static str,
        doing: String,
        handle: tokio::task::JoinHandle<Finding>,
    },
}

struct Findings {
    slots: Vec<Slot>,
    shown: usize,
    live: bool,
    progress: bool,
}

impl Findings {
    fn new(live: bool) -> Self {
        Self {
            slots: Vec::new(),
            shown: 0,
            live,
            progress: false,
        }
    }

    fn push(&mut self, finding: Finding) {
        self.slots.push(Slot::Ready(finding));
        self.show();
    }

    fn extend(&mut self, findings: impl IntoIterator<Item = Finding>) {
        for finding in findings {
            self.push(finding);
        }
    }

    fn wait(&mut self, title: &'static str, doing: String, handle: tokio::task::JoinHandle<Finding>) {
        self.slots.push(Slot::Waiting { title, doing, handle });
        self.show();
    }

    fn show(&mut self) {
        while let Some(Slot::Ready(finding)) = self.slots.get(self.shown) {
            if self.live {
                print!("{}", super::report(std::slice::from_ref(finding)));
            }
            self.shown += 1;
        }
        if let Some(Slot::Waiting { title, doing, .. }) = self.slots.get(self.shown)
            && self.live
            && !self.progress
            && std::io::stderr().is_terminal()
        {
            eprint!("… {title:<16} {doing}");
            self.progress = true;
        }
    }

    async fn finish(mut self) -> anyhow::Result<Vec<Finding>> {
        while let Some(Slot::Waiting { handle, .. }) = self.slots.get_mut(self.shown) {
            let finding = handle.await?;
            if std::mem::take(&mut self.progress) {
                eprint!("\r\x1b[2K");
            }
            self.slots[self.shown] = Slot::Ready(finding);
            self.show();
        }
        Ok(self
            .slots
            .into_iter()
            .filter_map(|slot| match slot {
                Slot::Ready(finding) => Some(finding),
                Slot::Waiting { .. } => None,
            })
            .collect())
    }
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

#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;

    fn named(title: &'static str) -> Finding {
        Finding {
            title,
            state: State::Ok,
            detail: String::new(),
            fix: None,
        }
    }

    #[tokio::test]
    async fn a_slow_check_keeps_its_place_among_the_quick_ones() {
        let mut findings = Findings::new(false);
        findings.push(named("Daemon"));
        findings.wait(
            "Clients",
            "asking curl".to_owned(),
            tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                named("Clients")
            }),
        );
        findings.wait(
            "Quick",
            "asking nobody".to_owned(),
            tokio::spawn(async { named("Quick") }),
        );
        findings.push(named("Config"));
        findings.extend([named("Name resolution")]);
        let found = findings.finish().await.unwrap();
        let titles: Vec<_> = found.iter().map(|f| f.title).collect();
        let order = ["Daemon", "Clients", "Quick", "Config", "Name resolution"];
        assert_eq!(titles, order);
    }
}
