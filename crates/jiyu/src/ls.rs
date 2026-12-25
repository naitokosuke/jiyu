use std::fmt::Write;

use jiyu_api::{ExcludedServer, RunningServer, Servers, Whose};
use jiyu_core::health::Reach;

use crate::cli::{Row, coresident, place_cells, shared_line, sharing, table, title_of, unreachable};
use crate::setup::printable;
use crate::watch::Picks;

pub fn ls(servers: &Servers, all: bool) -> String {
    ls_numbered(servers, all, None)
}

/// One line per declared port that is not simply jiyu's. A held one with
/// nothing beside it says nothing here: it is working, and `jiyu doctor`
/// is where working things are listed.
fn reserved_trouble(servers: &Servers) -> Vec<String> {
    servers
        .reserved
        .iter()
        .filter_map(|reserved| {
            let port = reserved.port;
            let project = printable(&reserved.project);
            match &reserved.standing {
                jiyu_api::Standing::Held => coresident(servers, port).map(|other| {
                    format!(
                        "port {port} is held for `{project}`, and {} (pid {}) is listening on it \
                         too, so that server has no URL and nothing reaches it  \
                         → stop it listening on every interface (Vite: `server.host`, `--host`)",
                        printable(&other.process_name),
                        other.pid
                    )
                }),
                jiyu_api::Standing::Taken { by: Some(holder) } => Some(format!(
                    "port {port} for `{project}` is held by {} (pid {}), not by jiyu  \
                     → run `jiyu port --take {port}` to take it",
                    printable(&holder.process_name),
                    holder.pid
                )),
                jiyu_api::Standing::Taken { by: None } => Some(format!(
                    "port {port} for `{project}` belongs to another user on this machine  \
                     → run `jiyu doctor` to see what can be said about it"
                )),
                jiyu_api::Standing::Free => Some(format!(
                    "port {port} for `{project}` is free now, and jiyu does not hold it  \
                     → run `jiyu port --take {port}` to hold it"
                )),
                jiyu_api::Standing::Lost { to } => Some(format!(
                    "port {port} is declared by `{project}` and by `{shown}`, and `{shown}` {}  \
                     → give `{project}` a number of its own in its approved project config's \
                     `[unified_origin] origin` or `[projects.{project}.rewrite] origin` \
                     in your own config",
                    if crate::cli::held_for(servers, port, to) {
                        "has it"
                    } else {
                        "declared it first"
                    },
                    shown = printable(to),
                )),
            }
        })
        .collect()
}

pub(crate) fn ls_numbered(servers: &Servers, all: bool, mut picks: Option<&mut Picks>) -> String {
    let mut out = String::new();
    let problems: Vec<_> = servers.health.iter().filter(|h| !h.ok && !h.declined).collect();
    for problem in &problems {
        let cause = problem.cause.as_deref().unwrap_or("not working");
        let _ = write!(out, "! {}: {cause}", title_of(&problem.item));
        if let Some(fix) = &problem.fix {
            let _ = write!(out, "  → run `{fix}`");
        }
        out.push('\n');
    }
    // Beside the degradation table rather than in it: a unified origin is
    // one project's own setting, and only the ports jiyu could not hold
    // are worth a line (ADR 0008).
    let unheld = reserved_trouble(servers);
    for line in &unheld {
        let _ = writeln!(out, "! {line}");
    }
    for project in &servers.reapprove {
        let _ = writeln!(
            out,
            "! {} changed since it was approved, so what it sets that needs approval is off  \
             → run `jiyu setup` in {}",
            printable(&project.file),
            printable(&project.root)
        );
    }
    for project in &servers.unapproved {
        let _ = writeln!(
            out,
            "! {} sets what needs approval, so it is off until you approve it  \
             → run `jiyu setup` in {}",
            printable(&project.file),
            printable(&project.root)
        );
    }
    if !problems.is_empty()
        || !unheld.is_empty()
        || !servers.reapprove.is_empty()
        || !servers.unapproved.is_empty()
    {
        out.push('\n');
    }
    let blocked = unreachable(servers);
    if let Some(blocked) = &blocked {
        let said = if blocked.at_the_head {
            &blocked.consequence
        } else {
            &blocked.with_cause
        };
        let _ = writeln!(out, "{said}");
    }
    let shared = sharing(servers);
    if let Some(network) = shared {
        let _ = writeln!(out, "{}", shared_line(network, crate::daemon::starts::now()));
        out.push('\n');
    }
    if blocked.as_ref().is_none_or(|b| b.reach != Reach::Nobody) {
        if blocked.is_some() {
            out.push('\n');
        }
        if servers.running.is_empty() {
            out.push_str("No dev servers are running.\n");
        }
        let mut rows = Vec::new();
        for server in &servers.running {
            let url = match picks.as_deref_mut() {
                Some(picks) => format!("[{}] {}", picks.number(&server.url), server.url),
                None => server.url.clone(),
            };
            let mut row = Row::new(
                [url]
                    .into_iter()
                    .chain(place_cells(&server.place))
                    .chain([format!("port {}", server.port), format!("pid {}", server.pid)]),
            );
            if let Some(more) = more_processes(server) {
                row.notes.push(more);
            }
            if let (Some(_), Some(url)) = (shared, &server.network_url) {
                row.notes.push(format!("shared as {url}"));
            }
            if let Some(other) = &server.collides_with {
                row.notes.push(format!("({} is taken)", first_label(other)));
            }
            if let Some(now) = &server.branch_now {
                row.notes.push(branch_now(now));
            }
            if let Some(check) = &server.rejected {
                row.notes.push(format!(
                    "! {} turned this name away  → run `jiyu doctor`",
                    check.framework
                ));
            }
            if let Some(refused) = server.refused_upgrade {
                row.notes.push(format!(
                    "! WebSocket refused ({})  → run `jiyu doctor`",
                    refused.status
                ));
            }
            rows.push(row);
        }
        out.push_str(&table(&rows));
    }
    if !all {
        return out;
    }

    if !servers.stopped.is_empty() {
        out.push_str("\nStopped:\n");
        let rows: Vec<Row> = servers
            .stopped
            .iter()
            .map(|name| Row::new([name.url.clone()].into_iter().chain(place_cells(&name.place))))
            .collect();
        out.push_str(&table(&rows));
    }
    if !servers.excluded.is_empty() {
        out.push_str("\nNot assigned:\n");
        let rows: Vec<Row> = servers
            .excluded
            .iter()
            .filter(|server| server.whose == Whose::User)
            .map(|server| {
                let mut row = Row::new([
                    format!("port {}", server.port),
                    format!("pid {}", server.pid),
                    printable(&server.process_name),
                ]);
                row.notes.push(server.reason.clone());
                row
            })
            .collect();
        out.push_str(&table(&rows));
        if let Some(line) = not_shown(&servers.excluded) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn not_shown(excluded: &[ExcludedServer]) -> Option<String> {
    let count = |whose| excluded.iter().filter(|server| server.whose == whose).count();
    let (own, system) = (count(Whose::Jiyu), count(Whose::System));
    let parts: Vec<String> = [
        (own, format!("{own} of jiyu's own")),
        (system, format!("{system} outside your home and Git repositories")),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(_, part)| part)
    .collect();
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "+{} not shown: {}  → `jiyu ls --json` lists them",
        own + system,
        parts.join(", ")
    ))
}

fn more_processes(server: &RunningServer) -> Option<String> {
    match server.pids.len().saturating_sub(1) {
        0 => None,
        1 => Some("(+1 more process)".to_owned()),
        more => Some(format!("(+{more} more processes)")),
    }
}

/// The list says `(api is taken)` rather than the URL that has it: the rest
/// of that URL is the same as this line's own, which is a few characters to
/// the left, and the line is read at a glance (#163).
fn first_label(url: &str) -> &str {
    let host = url.split_once("://").map_or(url, |(_, host)| host);
    host.split('.').next().unwrap_or(host)
}

fn branch_now(now: &jiyu_api::BranchNow) -> String {
    match now {
        jiyu_api::BranchNow::Branch { name } => format!("(now on {})", printable(name)),
        jiyu_api::BranchNow::Detached => "(now detached)".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use jiyu_api::StoppedName;
    use jiyu_core::health::Item;

    use super::*;
    use crate::cli::fixtures::{broken, monorepo, place, running};

    fn shared_monorepo(network: jiyu_api::Network) -> Servers {
        let mut servers = monorepo();
        servers.running[0].network_url = Some("https://main-shop.local".to_owned());
        servers.running[1].network_url = Some("https://api-main-shop.local".to_owned());
        servers.network = Some(network);
        servers
    }

    #[test]
    fn ls_says_the_urls_are_shared_and_puts_each_shared_url_on_its_row() {
        let out = ls(
            &shared_monorepo(jiyu_api::Network {
                addresses: vec!["192.168.1.5".to_owned()],
                changed: None,
            }),
            false,
        );
        assert!(
            out.starts_with(
                "Shared on the local network at 192.168.1.5; a device that trusts `jiyu ca-cert --lan`"
            ),
            "{out}"
        );
        let main = out
            .lines()
            .find(|l| l.starts_with("https://main.shop.localhost"))
            .unwrap();
        assert!(main.ends_with("shared as https://main-shop.local"), "{main}");

        assert!(
            !ls(&monorepo(), false).contains("shared"),
            "nothing is said while it is off"
        );
    }

    #[test]
    fn ls_does_not_call_the_urls_shared_while_sharing_fails() {
        let mut servers = shared_monorepo(jiyu_api::Network::default());
        servers.health = vec![jiyu_api::HealthStatus {
            item: Item::Network.name().to_owned(),
            ok: false,
            cause: Some("macOS has not let jiyu use the local network".to_owned()),
            fix: Some(Item::Network.fix().to_owned()),
            declined: false,
            lost: false,
        }];
        let out = ls(&servers, false);
        assert!(
            out.starts_with("! Local network: macOS has not let jiyu use the local network"),
            "{out}"
        );
        assert!(!out.contains("Shared on"), "{out}");
        assert!(!out.contains("shared as"), "{out}");
    }

    #[test]
    fn sharing_stops_only_while_its_row_fails_and_was_not_declined() {
        let mut servers = shared_monorepo(jiyu_api::Network::default());
        servers.health = vec![broken(Item::Network, true)];
        assert!(sharing(&servers).is_some(), "a declined row is not a failure");
        servers.health[0].declined = false;
        servers.health[0].ok = true;
        assert!(sharing(&servers).is_some(), "a working row is not a failure");
        servers.health[0].ok = false;
        assert!(sharing(&servers).is_none());
    }

    fn reserved(port: u16, project: &str, standing: jiyu_api::Standing) -> jiyu_api::ReservedPort {
        jiyu_api::ReservedPort {
            port,
            project: project.into(),
            standing,
        }
    }

    #[test]
    fn a_held_port_says_nothing_and_the_rest_say_what_to_do() {
        let servers = Servers {
            reserved: vec![
                reserved(3000, "shop", jiyu_api::Standing::Held),
                reserved(
                    4000,
                    "docs",
                    jiyu_api::Standing::Taken {
                        by: Some(jiyu_api::Holder {
                            pid: 812,
                            process_name: "caddy".into(),
                        }),
                    },
                ),
                reserved(
                    3000,
                    "admin",
                    jiyu_api::Standing::Lost {
                        to: "shop".to_owned(),
                    },
                ),
            ],
            ..Servers::default()
        };
        let out = ls(&servers, false);
        assert!(
            !out.contains("3000 for `shop`"),
            "a held port is not a problem: {out}"
        );
        assert!(out.contains("caddy (pid 812)"), "{out}");
        assert!(out.contains("jiyu port --take 4000"), "{out}");
        assert!(out.contains("`admin` and by `shop`, and `shop` has it"), "{out}");
        assert!(
            out.contains(
                "its approved project config's `[unified_origin] origin` or \
                 `[projects.admin.rewrite] origin` in your own config"
            ),
            "{out}"
        );
    }

    #[test]
    fn a_lost_port_names_the_first_project_as_its_holder_only_when_jiyu_holds_it() {
        let servers = Servers {
            reserved: vec![
                reserved(
                    3000,
                    "shop",
                    jiyu_api::Standing::Taken {
                        by: Some(jiyu_api::Holder {
                            pid: 812,
                            process_name: "node".into(),
                        }),
                    },
                ),
                reserved(
                    3000,
                    "admin",
                    jiyu_api::Standing::Lost {
                        to: "shop".to_owned(),
                    },
                ),
            ],
            ..Servers::default()
        };
        let out = ls(&servers, false);
        assert!(out.contains("held by node (pid 812), not by jiyu"), "{out}");
        assert!(!out.contains("`shop` has it"), "{out}");
        assert!(
            out.contains("`admin` and by `shop`, and `shop` declared it first"),
            "{out}"
        );
    }

    #[test]
    fn a_project_to_approve_alone_still_sets_the_list_apart() {
        let project = || jiyu_api::Reapprove {
            root: "/src/shop".into(),
            file: "/src/shop/jiyu.toml".into(),
        };
        let reapprove = Servers {
            reapprove: vec![project()],
            ..Servers::default()
        };
        assert_eq!(
            ls(&reapprove, false),
            "! /src/shop/jiyu.toml changed since it was approved, so what it sets that needs \
             approval is off  → run `jiyu setup` in /src/shop\n\nNo dev servers are running.\n"
        );
        let unapproved = Servers {
            unapproved: vec![project()],
            ..Servers::default()
        };
        assert_eq!(
            ls(&unapproved, false),
            "! /src/shop/jiyu.toml sets what needs approval, so it is off until you approve it  \
             → run `jiyu setup` in /src/shop\n\nNo dev servers are running.\n"
        );
    }

    #[test]
    fn nothing_declared_leaves_the_list_as_it_was() {
        assert_eq!(ls(&Servers::default(), false), "No dev servers are running.\n");
    }

    /// The failure ADR 0008 exists to make visible: the dev server bound
    /// the number anyway, believes it listens, and nothing reaches it.
    #[test]
    fn a_server_beside_a_held_port_is_named_in_the_plain_list() {
        let servers = Servers {
            reserved: vec![reserved(3000, "shop", jiyu_api::Standing::Held)],
            excluded: vec![ExcludedServer {
                pid: 77,
                port: 3000,
                process_name: "node".into(),
                reason: "listening on the port held for the unified origin of `shop`".into(),
                whose: Whose::User,
            }],
            ..Servers::default()
        };
        let out = ls(&servers, false);
        assert!(out.contains("node (pid 77)"), "{out}");
        assert!(out.contains("server.host"), "the way out is on the line: {out}");
    }

    #[test]
    fn ls_and_watch_call_each_part_what_jiyu_doctor_calls_it() {
        for item in Item::ALL {
            let servers = Servers {
                health: vec![broken(item, false)],
                ..monorepo()
            };
            let head = format!("! {}: ", item.title());
            assert!(ls(&servers, false).starts_with(&head), "{}", item.title());
            let problem = crate::watch::event_line(&jiyu_api::Event::Problem {
                item: item.name().to_owned(),
                cause: "broken".into(),
            });
            assert!(problem.starts_with(&head), "{problem}");
            let recovered = crate::watch::event_line(&jiyu_api::Event::Recovered {
                item: item.name().to_owned(),
            });
            assert_eq!(recovered, format!("✓ {} works again", item.title()));
        }
    }

    #[test]
    fn ls_starts_with_problems_but_not_declined_items() {
        let health = |item: &str, declined: bool| jiyu_api::HealthStatus {
            item: item.into(),
            ok: false,
            cause: Some(format!("{item} is broken")),
            fix: (!declined).then(|| "jiyu trust".to_owned()),
            declined,
            lost: false,
        };
        let servers = Servers {
            health: vec![health("trust", false), health("start at login", true)],
            ..monorepo()
        };
        let out = ls(&servers, false);
        assert!(out.starts_with("! Trust: trust is broken  → run `jiyu trust`\n\nhttps://"));
        assert!(!out.contains("! Daemon:"), "{out}");
        assert!(!out.contains("start at login is broken"), "{out}");
    }

    #[test]
    fn ls_says_jiyu_has_no_url_to_give_while_the_standard_ports_are_missing() {
        let out = ls(
            &Servers {
                health: vec![broken(Item::StandardPorts, false)],
                ..monorepo()
            },
            false,
        );
        assert!(!out.contains("https://"), "{out}");
        assert!(out.contains("ports 80 and 443"), "{out}");
        assert!(out.contains("The names it has already given are kept"), "{out}");
        assert!(!out.contains("No dev servers are running"), "{out}");

        // Turning the ports down in `jiyu init` keeps the item out of the
        // problems at the top, but the URLs are gone all the same — and
        // the cause comes with the consequence, because nothing above it
        // carries the cause on this screen.
        let declined = ls(
            &Servers {
                health: vec![broken(Item::StandardPorts, true)],
                ..monorepo()
            },
            false,
        );
        assert!(!declined.contains("https://"), "{declined}");
        assert!(declined.contains("ports 80 and 443"), "{declined}");

        assert!(ls(&monorepo(), false).contains("https://"));
    }

    #[test]
    fn ls_says_who_reaches_the_urls_while_the_names_do_not_resolve() {
        let out = ls(
            &Servers {
                health: vec![broken(Item::NameResolution, false)],
                ..monorepo()
            },
            false,
        );
        assert!(
            out.contains("https://"),
            "the URLs are still worth listing: {out}"
        );
        assert!(
            out.contains("Only Chrome, Firefox, and Edge reach these URLs"),
            "{out}"
        );
        // The row is at the head already, so the consequence does not say
        // the cause over again: the clients that get nothing are named
        // once on this screen.
        assert_eq!(out.matches("Safari, curl, and SSR").count(), 1, "{out}");
    }

    #[test]
    fn ls_puts_urls_first_and_shows_more_with_all() {
        let mut servers = monorepo();
        servers.excluded.push(ExcludedServer {
            pid: 9,
            port: 5432,
            process_name: "postgres".into(),
            reason: "known non-HTTP service (postgres)".into(),
            whose: Whose::User,
        });

        let short = ls(&servers, false);
        assert!(short.starts_with("https://main.shop.localhost      shop  main  port 5173"));
        assert!(!short.contains("postgres"));
        assert!(ls(&servers, true).contains("Not assigned:\nport 5432  pid 9  postgres"));
    }

    #[test]
    fn ls_lines_up_each_sections_columns_and_puts_the_notes_after_them() {
        let mut servers = monorepo();
        servers
            .running
            .push(running("https://docs.localhost", "/src/docs"));
        servers.running[2].place.worktree = None;
        servers.running[0].pid = 8519;
        servers.running[0].branch_now = Some(jiyu_api::BranchNow::Branch { name: "fix".into() });
        servers.running[1].port = 4000;
        servers.running[1].pids = vec![1, 2];
        servers.stopped = vec![StoppedName {
            url: "https://old.shop.localhost".into(),
            place: place("/src/shop"),
            last_used: 1,
        }];
        servers.excluded = vec![
            ExcludedServer {
                pid: 8519,
                port: 3001,
                process_name: "node".into(),
                reason: "not started by a dev command (ran: node server.js)".into(),
                whose: Whose::User,
            },
            ExcludedServer {
                pid: 9,
                port: 5432,
                process_name: "postgres".into(),
                reason: "known non-HTTP service (postgres)".into(),
                whose: Whose::User,
            },
        ];
        assert_eq!(
            ls(&servers, true),
            "https://main.shop.localhost      shop       main  port 5173  pid 8519  (now on fix)\n\
             https://api.main.shop.localhost  shop       main  port 4000  pid 1     (+1 more process)\n\
             https://docs.localhost           /src/docs        port 5173  pid 1\n\
             \n\
             Stopped:\n\
             https://old.shop.localhost  shop  main\n\
             \n\
             Not assigned:\n\
             port 3001  pid 8519  node      not started by a dev command (ran: node server.js)\n\
             port 5432  pid 9     postgres  known non-HTTP service (postgres)\n"
        );
    }

    fn excluded(pid: u32, port: u16, process_name: &str, reason: &str, whose: Whose) -> ExcludedServer {
        ExcludedServer {
            pid,
            port,
            process_name: process_name.into(),
            reason: reason.into(),
            whose,
        }
    }

    #[test]
    fn ls_all_folds_jiyus_own_listeners_and_system_services_into_one_line() {
        let mut servers = monorepo();
        servers.excluded = vec![
            excluded(
                717,
                49152,
                "rapportd",
                "not started by a dev command",
                Whose::System,
            ),
            excluded(
                737,
                5000,
                "ControlCenter",
                "not started by a dev command",
                Whose::System,
            ),
            excluded(1014, 443, "jiyu", "the jiyu daemon itself", Whose::Jiyu),
            excluded(1014, 8481, "jiyu", "the jiyu daemon itself", Whose::Jiyu),
            excluded(1014, 80, "jiyu", "the jiyu daemon itself", Whose::Jiyu),
            excluded(4242, 3001, "node", "not started by a dev command", Whose::User),
        ];

        let out = ls(&servers, true);
        let section = out.split_once("Not assigned:\n").expect("the section is there").1;
        assert_eq!(
            section,
            "port 3001  pid 4242  node  not started by a dev command\n\
             +5 not shown: 3 of jiyu's own, 2 outside your home and Git repositories  \
             → `jiyu ls --json` lists them\n"
        );
    }

    #[test]
    fn ls_all_says_what_it_left_out_when_nothing_else_is_unassigned() {
        let mut servers = monorepo();
        servers.excluded = vec![excluded(1014, 443, "jiyu", "the jiyu daemon itself", Whose::Jiyu)];
        assert!(
            ls(&servers, true)
                .ends_with("\nNot assigned:\n+1 not shown: 1 of jiyu's own  → `jiyu ls --json` lists them\n")
        );

        servers.excluded = vec![excluded(9, 5000, "ControlCenter", "x", Whose::System)];
        assert!(ls(&servers, true).ends_with(
            "\nNot assigned:\n+1 not shown: 1 outside your home and Git repositories  \
             → `jiyu ls --json` lists them\n"
        ));
    }

    #[test]
    fn ls_says_which_name_a_suffixed_url_could_not_have() {
        let mut servers = monorepo();
        servers.running[1].url = "https://api-2.main.shop.localhost".into();
        servers.running[1].collides_with = Some("https://api.main.shop.localhost".into());

        let out = ls(&servers, false);
        assert!(out.contains("https://api-2.main.shop.localhost"), "{out}");
        assert!(out.contains("(api is taken)"), "{out}");
        assert!(!out.contains("renamed"), "{out}");
        // Only the first label differs, and the rest of the name is on the
        // same line already.
        assert!(
            !out.contains("(https://api.main.shop.localhost is taken)"),
            "{out}"
        );
        assert!(!ls(&monorepo(), false).contains("is taken"));
    }

    #[test]
    fn ls_says_when_several_processes_hold_one_port() {
        let mut servers = monorepo();
        servers.running[0].pids = vec![8519, 8623];
        servers.running[0].pid = 8519;
        servers.running[1].pids = vec![1, 2, 3];

        let out = ls(&servers, false);
        assert!(out.contains("port 5173  pid 8519  (+1 more process)\n"), "{out}");
        assert!(out.contains("(+2 more processes)\n"), "{out}");
        assert!(!ls(&monorepo(), false).contains("more process"));
    }

    #[test]
    fn ls_says_when_the_dev_server_turned_the_name_away() {
        let mut servers = monorepo();
        servers.running[0].rejected = Some(jiyu_api::HostCheck {
            framework: "Vite".into(),
            file: "vite.config.ts (or .js, .mjs)".into(),
            diff: "+    allowedHosts: [..., '.localhost'],".into(),
        });
        let out = ls(&servers, false);
        assert!(
            out.contains("! Vite turned this name away  → run `jiyu doctor`"),
            "{out}"
        );
        assert!(
            !out.contains("allowedHosts"),
            "the diff belongs in the report: {out}"
        );
    }

    #[test]
    fn ls_says_when_the_dev_server_refused_a_websocket() {
        let mut servers = monorepo();
        servers.running[0].refused_upgrade = Some(jiyu_api::UpgradeRefused { status: 404 });
        let out = ls(&servers, false);
        assert!(
            out.contains("! WebSocket refused (404)  → run `jiyu doctor`"),
            "{out}"
        );
    }

    #[test]
    fn ls_says_when_the_worktree_is_on_another_branch() {
        let mut servers = monorepo();
        servers.running[0].branch_now = Some(jiyu_api::BranchNow::Branch {
            name: "fix/cart".into(),
        });
        servers.running[1].branch_now = Some(jiyu_api::BranchNow::Detached);

        let out = ls(&servers, false);
        assert!(
            out.contains("shop  main  port 5173  pid 1  (now on fix/cart)\n"),
            "{out}"
        );
        assert!(out.contains("(now detached)\n"), "{out}");
    }

    #[test]
    fn stopped_names_are_listed_under_all_and_not_otherwise() {
        let servers = Servers {
            running: vec![running("https://main.shop.localhost", "/src/shop")],
            stopped: vec![StoppedName {
                url: "https://old.shop.localhost".into(),
                place: place("/src/shop"),
                last_used: 0,
            }],
            ..Servers::default()
        };

        let plain = ls(&servers, false);
        assert!(!plain.contains("Stopped"), "{plain}");
        assert!(!plain.contains("old.shop.localhost"), "{plain}");

        let all = ls(&servers, true);
        assert!(all.contains("Stopped:"), "{all}");
        assert!(all.contains("https://old.shop.localhost"), "{all}");
    }

    #[test]
    fn a_port_another_user_holds_points_at_doctor() {
        let servers = Servers {
            reserved: vec![reserved(4000, "docs", jiyu_api::Standing::Taken { by: None })],
            ..Servers::default()
        };
        let out = ls(&servers, false);
        assert!(
            out.contains("port 4000 for `docs` belongs to another user on this machine"),
            "{out}"
        );
        assert!(out.contains("run `jiyu doctor`"), "{out}");
    }

    #[test]
    fn names_from_the_file_system_reach_the_terminal_escaped() {
        let odd = "x\u{1b}[2J\ry";
        let mut servers = monorepo();
        servers.running[0].place.repo = Some(odd.into());
        servers.running[0].place.branch = Some(odd.into());
        servers.running[0].branch_now = Some(jiyu_api::BranchNow::Branch { name: odd.into() });
        servers.running[1].place.worktree = None;
        servers.running[1].place.dir = odd.into();
        servers.stopped = vec![StoppedName {
            url: "https://old.shop.localhost".into(),
            place: jiyu_api::Place {
                worktree: None,
                repo: None,
                branch: None,
                dir: odd.into(),
            },
            last_used: 0,
        }];
        servers.excluded = vec![excluded(9, 3001, odd, "x", Whose::User)];
        servers.reserved = vec![
            reserved(
                4000,
                odd,
                jiyu_api::Standing::Taken {
                    by: Some(jiyu_api::Holder {
                        pid: 812,
                        process_name: odd.into(),
                    }),
                },
            ),
            reserved(4000, "docs", jiyu_api::Standing::Lost { to: odd.into() }),
        ];
        servers.reapprove = vec![jiyu_api::Reapprove {
            root: odd.into(),
            file: odd.into(),
        }];
        servers.unapproved = servers.reapprove.clone();
        let out = ls(&servers, true);
        assert!(!out.contains('\u{1b}'), "{out:?}");
        assert!(!out.contains('\r'), "{out:?}");
        assert!(out.contains("x\\u{1b}[2J\\u{d}y"), "{out:?}");
    }

    #[test]
    fn names_in_any_script_are_printed_as_they_are() {
        let mut servers = monorepo();
        servers.running[0].place.repo = Some("ショップ".into());
        servers.running[0].place.branch = Some("機能/検索".into());
        servers.running[1].place.worktree = None;
        servers.running[1].place.dir = "/src/café".into();
        servers.excluded = vec![excluded(9, 3001, "サーバー", "x", Whose::User)];
        let out = ls(&servers, true);
        for name in ["ショップ", "機能/検索", "/src/café", "サーバー"] {
            assert!(out.contains(name), "{name} in {out}");
        }
        assert!(!out.contains("\\u{"), "{out}");
    }

    #[test]
    fn characters_that_change_how_a_name_looks_stay_escaped() {
        let mut servers = monorepo();
        servers.running[0].place.repo = Some("shop\u{202e}abc".into());
        servers.running[0].place.branch = Some("main\u{200b}\u{2028}\u{85}".into());
        let out = ls(&servers, true);
        assert!(out.contains("shop\\u{202e}abc"), "{out:?}");
        assert!(out.contains("main\\u{200b}\\u{2028}\\u{85}"), "{out:?}");
        assert!(
            !out.contains(['\u{202e}', '\u{200b}', '\u{2028}', '\u{85}']),
            "{out:?}"
        );
    }
}
