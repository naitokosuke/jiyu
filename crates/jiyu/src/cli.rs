use std::fmt::Write;

use jiyu_api::{Place, Servers};
use jiyu_core::health::{Item, Reach};
use unicode_width::UnicodeWidthStr;

use crate::setup::printable;

/// Whoever else is listening on a held number. macOS lets a later
/// `SO_REUSEADDR` bind sit beside the reservation, and Node sets that flag
/// by default, so `vite --host` believes it has the port while every
/// loopback connection still lands on jiyu (ADR 0008). Nothing tells that
/// server anything is wrong, which is why jiyu has to.
pub fn coresident(servers: &Servers, port: u16) -> Option<&jiyu_api::ExcludedServer> {
    servers.excluded.iter().find(|server| server.port == port)
}

pub fn held_for(servers: &Servers, port: u16, project: &str) -> bool {
    servers
        .reserved
        .iter()
        .any(|row| row.port == port && row.project == project && row.standing == jiyu_api::Standing::Held)
}

/// The URLs are shared only while the row for it is not failing; a failing
/// one is at the head of the list with its cause instead.
pub fn sharing(servers: &Servers) -> Option<&jiyu_api::Network> {
    let failing = servers
        .health_of(Item::Network)
        .is_some_and(|row| !row.ok && !row.declined);
    servers.network.as_ref().filter(|_| !failing)
}

pub fn shared_line(network: &jiyu_api::Network, now: u64) -> String {
    let mut line = if network.addresses.is_empty() {
        "Shared on the local network, but this machine is on none right now".to_owned()
    } else {
        format!(
            "Shared on the local network at {}; a device that trusts `jiyu ca-cert --lan` opens \
             these without a warning",
            network.addresses.join(", ")
        )
    };
    if let Some(changed) = &network.changed {
        let _ = write!(
            line,
            " (the address was {} until {})",
            changed.from.join(", "),
            crate::daemon::starts::ago(now.saturating_sub(changed.at))
        );
    }
    line
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreachable {
    pub reach: Reach,
    pub consequence: String,
    pub with_cause: String,
    pub at_the_head: bool,
}

/// The question is asked of the degradation table, and each row answers
/// for itself ([`Item::reach_when_broken`]). It used to be asked of a list
/// of item names kept here, holding one name; `name resolution` joined the
/// table two days before the list was found to be a list, and until then
/// `jiyu ls` printed every URL of a machine that resolved none of them and
/// `jiyu url` handed an agent one and exited 0 (#193).
///
/// The browsers that resolve names themselves do it for `.localhost` only,
/// so under another TLD (ADR 0032) the names they would reach are none.
pub fn unreachable(servers: &Servers) -> Option<Unreachable> {
    let browsers_resolve = servers
        .running
        .iter()
        .map(|s| &s.url)
        .chain(servers.stopped.iter().map(|s| &s.url))
        .all(|url| url.ends_with(".localhost"));
    let (reach, row) = servers
        .health
        .iter()
        .filter(|h| !h.ok)
        .filter_map(|h| Item::from_name(&h.item).map(|item| (item.reach_when_broken(), h)))
        .map(|(reach, h)| match reach {
            Reach::OwnResolverBrowsers if !browsers_resolve => (Reach::Nobody, h),
            reach => (reach, h),
        })
        .max_by_key(|(reach, _)| *reach)?;
    let cause = row.cause.as_deref().unwrap_or("not working");
    let item = &row.item;
    let consequence = match reach {
        Reach::Everyone => return None,
        Reach::OwnResolverBrowsers => format!(
            "Only Chrome, Firefox, and Edge reach these URLs while {item} is not working: they \
             resolve the names themselves, and nothing else here does. `jiyu doctor` says what \
             would make them resolve again."
        ),
        Reach::Nobody => format!(
            "jiyu has no URL to give while {item} is not working: every URL it could hand out \
             now would reach nothing. The names it has already given are kept. `jiyu doctor` \
             says what is wrong."
        ),
    };
    Some(Unreachable {
        reach,
        with_cause: format!("{consequence}\n{}: {cause}", title_of(item)),
        consequence,
        at_the_head: !row.declined,
    })
}

pub(crate) fn title_of(item: &str) -> &str {
    match Item::from_name(item) {
        Some(part) => part.title(),
        None => item,
    }
}

pub(crate) fn place_cells(place: &Place) -> [String; 2] {
    match (&place.worktree, &place.branch) {
        (Some(_), branch) => [
            printable(place.repo.as_deref().unwrap_or("-")),
            printable(branch.as_deref().unwrap_or("(detached)")),
        ],
        (None, _) => [printable(&place.dir), String::new()],
    }
}

pub(crate) struct Row {
    cells: Vec<String>,
    pub(crate) notes: Vec<String>,
}

impl Row {
    pub(crate) fn new(cells: impl IntoIterator<Item = String>) -> Self {
        Self {
            cells: cells.into_iter().collect(),
            notes: Vec::new(),
        }
    }
}

pub(crate) fn table(rows: &[Row]) -> String {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (column, cell) in row.cells.iter().enumerate() {
            let width = cell.width();
            match widths.get_mut(column) {
                Some(widest) => *widest = (*widest).max(width),
                None => widths.push(width),
            }
        }
    }
    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        for (column, cell) in row.cells.iter().enumerate() {
            if column > 0 {
                line.push_str("  ");
            }
            line.push_str(cell);
            let pad = widths[column].saturating_sub(cell.width());
            line.extend(std::iter::repeat_n(' ', pad));
        }
        for note in &row.notes {
            line.push_str("  ");
            line.push_str(note);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
pub(crate) mod fixtures {
    use jiyu_api::{Place, RunningServer, Servers};
    use jiyu_core::health::Item;

    pub(crate) fn place(dir: &str) -> Place {
        Place {
            worktree: Some("/src/shop".into()),
            repo: Some("shop".into()),
            branch: Some("main".into()),
            dir: dir.into(),
        }
    }

    pub(crate) fn running(url: &str, dir: &str) -> RunningServer {
        RunningServer {
            url: url.into(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            network_url: None,
            place: place(dir),
            pid: 1,
            pids: vec![1],
            port: 5173,
            process_name: "node".into(),
        }
    }

    pub(crate) fn monorepo() -> Servers {
        Servers {
            running: vec![
                running("https://main.shop.localhost", "/src/shop"),
                running("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        }
    }

    pub(crate) fn broken(item: Item, declined: bool) -> jiyu_api::HealthStatus {
        let cause = match item {
            Item::StandardPorts => "launchd did not hand over ports 80 and 443, so jiyu can give out no URLs",
            Item::NameResolution => {
                "*.localhost does not resolve to loopback; Safari, curl, and SSR reach no URL of \
                 jiyu's"
            }
            _ => "not working",
        };
        jiyu_api::HealthStatus {
            item: item.name().to_owned(),
            ok: false,
            cause: Some(cause.to_owned()),
            fix: (!declined).then(|| item.fix().to_owned()),
            declined,
            lost: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{broken, monorepo, running};
    use super::*;
    use crate::ls::ls;

    #[test]
    fn a_table_lines_up_by_the_columns_a_terminal_gives_each_name() {
        let row =
            |repo: &str, branch: &str| Row::new([repo.to_owned(), branch.to_owned(), "port 1".to_owned()]);
        assert_eq!(
            table(&[
                row("お店", "main"),
                row("shop", "修正-カート"),
                row("cafe\u{301}", "ｶｰﾄ"),
            ]),
            "お店  main         port 1\n\
             shop  修正-カート  port 1\n\
             cafe\u{301}  ｶｰﾄ          port 1\n"
        );
    }

    #[test]
    fn ls_says_the_address_changed() {
        let network = jiyu_api::Network {
            addresses: vec!["192.168.1.9".to_owned()],
            changed: Some(jiyu_api::AddressChange {
                from: vec!["192.168.1.5".to_owned()],
                at: 1_000,
            }),
        };
        let line = shared_line(&network, 1_000 + 300);
        assert!(line.contains("at 192.168.1.9"), "{line}");
        assert!(line.contains("was 192.168.1.5 until 5 minutes ago"), "{line}");
    }

    #[test]
    fn under_another_tld_names_that_do_not_resolve_reach_nobody() {
        let servers = Servers {
            running: vec![running("https://main.shop.test", "/src/shop")],
            health: vec![broken(Item::NameResolution, false)],
            ..Servers::default()
        };
        let blocked = unreachable(&servers).expect("the names do not resolve");
        assert_eq!(blocked.reach, Reach::Nobody);
        assert!(!ls(&servers, false).contains("Chrome"));
    }

    #[test]
    fn every_row_that_costs_the_urls_their_reach_stops_jiyu_handing_one_out() {
        assert_eq!(unreachable(&monorepo()), None, "a healthy table hands out URLs");
        for item in Item::ALL {
            let servers = Servers {
                health: vec![broken(item, false)],
                ..monorepo()
            };
            let blocked = unreachable(&servers);
            match item.reach_when_broken() {
                // `jiyu url` prints the URL and exits 0, which is what
                // 「一つの機能の縮退がほかの機能の稼働を妨げない」 asks.
                Reach::Everyone => assert_eq!(blocked, None, "{}", item.name()),
                // `jiyu url` prints this and fails instead: what reads it
                // is an agent, and an agent is none of the three browsers.
                reach => {
                    let blocked = blocked.unwrap_or_else(|| {
                        panic!(
                            "{} failing means no URL of jiyu's reaches what reads `jiyu url`, so \
                             it must not print one and exit 0 (#193)",
                            item.name(),
                        )
                    });
                    assert_eq!(blocked.reach, reach);
                    assert!(blocked.with_cause.contains(item.name()), "{blocked:?}");
                }
            }
        }
    }

    #[test]
    fn the_worst_failing_row_is_the_one_the_list_speaks_for() {
        let servers = Servers {
            health: vec![
                broken(Item::NameResolution, false),
                broken(Item::StandardPorts, false),
                broken(Item::Trust, false),
            ],
            ..monorepo()
        };
        let blocked = unreachable(&servers).expect("the ports are gone");
        assert_eq!(blocked.reach, Reach::Nobody);
        assert!(!ls(&servers, false).contains("https://"));
    }

    #[test]
    fn a_row_this_jiyu_does_not_know_takes_no_url_away() {
        let servers = Servers {
            health: vec![jiyu_api::HealthStatus {
                item: "quantum entanglement".into(),
                ok: false,
                cause: Some("spooky".into()),
                fix: None,
                declined: false,
                lost: false,
            }],
            ..monorepo()
        };
        assert_eq!(unreachable(&servers), None);
        assert!(ls(&servers, false).contains("https://"));
    }

    #[test]
    fn sharing_on_no_network_says_so() {
        let line = shared_line(&jiyu_api::Network::default(), 0);
        assert_eq!(
            line,
            "Shared on the local network, but this machine is on none right now"
        );
    }
}
