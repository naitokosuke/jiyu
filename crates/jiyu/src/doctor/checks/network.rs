use std::fmt::Write as _;

use jiyu_core::health::Item;

use super::{no_daemon, older_daemon};
use crate::doctor::{Finding, Fix, State};

/// Shown whether it is on or off: on, it says the URLs are shared and
/// lists them (requirements: 同一ネットワークへの公開); off, it is the
/// setting's choice.
pub fn network_finding(lan: Option<bool>, servers: Option<&jiyu_api::Servers>) -> Finding {
    let finding = |state, detail: String, fix| Finding {
        title: Item::Network.title(),
        state,
        detail,
        fix,
    };
    let off = || {
        finding(
            State::Declined,
            "not shared; `lan = true` in the config shares every URL on the local network".to_owned(),
            None,
        )
    };
    if lan == Some(false) {
        return off();
    }
    let Some(servers) = servers else {
        return no_daemon(Item::Network.title());
    };
    let Some(row) = servers.health_of(Item::Network) else {
        return older_daemon(Item::Network.title());
    };
    if row.declined && lan.is_none() {
        return finding(
            State::Declined,
            "not shared by the daemon, which keeps the last config it could read; the config does not parse now"
                .to_owned(),
            None,
        );
    }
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
    fn with_the_config_unreadable_the_daemons_own_row_decides() {
        let sharing = jiyu_api::Servers {
            health: vec![network_row(true, None)],
            network: Some(jiyu_api::Network {
                addresses: vec!["192.168.1.5".to_owned()],
                changed: None,
            }),
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(None, Some(&sharing));
        assert_eq!(finding.state, State::Ok);
        assert!(finding.detail.contains("192.168.1.5"), "{}", finding.detail);

        let turned_off = jiyu_api::Servers {
            health: vec![jiyu_api::HealthStatus {
                declined: true,
                ..network_row(false, None)
            }],
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(None, Some(&turned_off));
        assert_eq!(finding.state, State::Declined);
        assert!(finding.detail.starts_with("not shared"), "{}", finding.detail);
        assert!(
            finding.detail.contains("last config it could read"),
            "{}",
            finding.detail
        );
        assert!(!finding.detail.contains("lan = true"), "{}", finding.detail);

        assert_eq!(network_finding(None, None).state, State::Unknown);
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
    fn only_servers_with_a_network_url_are_listed_in_order_and_off_needs_no_daemon() {
        let servers = jiyu_api::Servers {
            running: vec![
                jiyu_api::RunningServer {
                    network_url: Some("https://b-shop.local".to_owned()),
                    ..running("https://b.shop.localhost")
                },
                running("https://local-only.shop.localhost"),
                jiyu_api::RunningServer {
                    network_url: Some("https://a-shop.local".to_owned()),
                    ..running("https://a.shop.localhost")
                },
            ],
            health: vec![network_row(true, None)],
            ..jiyu_api::Servers::default()
        };
        let finding = network_finding(Some(true), Some(&servers));
        assert_eq!(
            finding.detail,
            "shared on the local network\n\
             https://b-shop.local  for https://b.shop.localhost\n\
             https://a-shop.local  for https://a.shop.localhost"
        );

        let off = network_finding(Some(false), None);
        assert_eq!(off.state, State::Declined, "the setting's choice, daemon or not");
    }
}
