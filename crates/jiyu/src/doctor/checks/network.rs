use std::fmt::Write as _;

use jiyu_core::health::Item;

use super::{no_daemon, older_daemon};
use crate::doctor::{Finding, Fix, State};

/// Shown whether it is on or off: on, it says the URLs are shared and
/// lists them (requirements: 同一ネットワークへの公開); off, it is the
/// setting's choice.
pub fn network_finding(lan: Option<bool>, servers: Option<&jiyu_api::Servers>) -> Finding {
    let finding = |state, detail: String, fix| Finding {
        title: "Local network",
        state,
        detail,
        fix,
    };
    if lan == Some(false) {
        return finding(
            State::Declined,
            "not shared; `lan = true` in the config shares every URL on the local network".to_owned(),
            None,
        );
    }
    let Some(servers) = servers else {
        if lan.is_none() {
            return finding(
                State::Unknown,
                "unknown while the config does not parse and the daemon is not running".to_owned(),
                None,
            );
        }
        return no_daemon("Local network");
    };
    let Some(row) = servers.health_of(Item::Network) else {
        return older_daemon("Local network");
    };
    if row.declined {
        if lan.is_none() {
            return finding(
                State::Declined,
                "not shared by the daemon, which keeps the last config it could read; the config does not parse now"
                    .to_owned(),
                None,
            );
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::checks::running;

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
        let finding = network_finding(Some(true), Some(&servers));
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

        let off = network_finding(Some(false), Some(&servers));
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
        let finding = network_finding(Some(true), Some(&servers));
        assert_eq!(finding.state, State::Failing);
        assert_eq!(finding.fix, Some(Fix::LocalNetwork));

        let taken = jiyu_api::Servers {
            health: vec![network_row(false, Some("0.0.0.0:443 could not be taken"))],
            ..jiyu_api::Servers::default()
        };
        assert_eq!(
            network_finding(Some(true), Some(&taken)).fix,
            None,
            "the settings do not help there"
        );
    }

    #[test]
    fn a_daemon_without_the_rows_is_told_apart_from_no_daemon_at_all() {
        let none = network_finding(Some(true), None);
        assert_eq!(none.state, State::Unknown);
        assert_eq!(none.fix, None);
        assert!(none.detail.contains("not running"), "{}", none.detail);

        let rowless = network_finding(Some(true), Some(&jiyu_api::Servers::default()));
        assert_eq!(rowless.state, State::Unknown);
        assert_eq!(rowless.fix, None);
        assert!(
            rowless.detail.contains("older than this jiyu"),
            "{}",
            rowless.detail
        );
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
        let finding = network_finding(Some(true), Some(&servers));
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
            network_finding(Some(true), Some(&shared)).detail,
            "shared on the local network"
        );
    }

    #[test]
    fn a_config_that_does_not_parse_leaves_the_answer_to_the_daemon() {
        let none = network_finding(None, None);
        assert_eq!(none.state, State::Unknown);
        assert!(none.detail.contains("does not parse"), "{}", none.detail);

        let shared = jiyu_api::Servers {
            health: vec![network_row(true, None)],
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(None, Some(&shared));
        assert_eq!(finding.state, State::Ok, "the daemon still shares the URLs");
        assert_eq!(finding.detail, "shared on the local network");

        let off = jiyu_api::Servers {
            health: vec![jiyu_api::HealthStatus {
                declined: true,
                ..network_row(false, None)
            }],
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(None, Some(&off));
        assert_eq!(finding.state, State::Declined);
        assert!(
            finding.detail.contains("last config it could read"),
            "{}",
            finding.detail
        );

        let failing = jiyu_api::Servers {
            health: vec![network_row(false, Some("0.0.0.0:443 could not be taken"))],
            ..jiyu_api::Servers::default()
        };
        assert_eq!(network_finding(None, Some(&failing)).state, State::Failing);
    }
}
