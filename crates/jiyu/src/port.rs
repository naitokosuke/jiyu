#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::fmt::Write;
use std::process::ExitCode;

use jiyu_api::{Holder, ReservedPort, Servers, Standing, Take, Taking};

use crate::init::Asker;
use crate::setup::printable;
use crate::{client, silence};

pub async fn run(take: Option<u16>) -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let servers = client::servers(&socket).await.map_err(silence::explained)?;
    let Some(port) = take else {
        print!("{}", list(&servers));
        return Ok(ExitCode::SUCCESS);
    };
    let mut asked = None;
    let mut taking = client::take(&socket, &Take { port, stop: None }).await?;
    if let Taking::InUse { by: Some(by) } = &taking {
        let daemon = client::status(&socket).await.ok().and_then(|status| status.pid);
        if daemon == Some(by.pid) {
            println!("{}", the_daemons_own(port));
            return Ok(ExitCode::FAILURE);
        }
        println!("{}", before_asking(&servers, port, by));
        let question = format!(
            "Stop {} (pid {}) and take port {port}?",
            printable(&by.process_name),
            by.pid
        );
        if !Asker::new(false).explicit_yes(&question)? {
            println!(
                "Port {port} is left to {} (pid {}).",
                printable(&by.process_name),
                by.pid
            );
            return Ok(ExitCode::FAILURE);
        }
        asked = Some(by.clone());
        taking = client::take(
            &socket,
            &Take {
                port,
                stop: Some(by.pid),
            },
        )
        .await?;
    }
    let (ok, said) = outcome(port, &taking, asked.as_ref());
    println!("{said}");
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

pub fn list(servers: &Servers) -> String {
    if servers.reserved.is_empty() {
        return "No project's unified origin names a port. One is held once an approved \
                project config's `[unified_origin] origin` or `[projects.<name>.rewrite] origin` \
                in your own config names one, like \"http://localhost:3000\".\n"
            .to_owned();
    }
    let mut out = String::new();
    for row in &servers.reserved {
        let _ = writeln!(
            out,
            "port {}  {}  {}",
            row.port,
            row.project,
            standing(servers, row)
        );
        for server in &servers.running {
            let host = server.host();
            if jiyu_core::rewrite::project_of(host) == Some(row.project.as_str()) {
                let _ = writeln!(out, "    {}", server.url);
            }
        }
    }
    out
}

fn standing(servers: &Servers, row: &ReservedPort) -> String {
    match &row.standing {
        Standing::Held => match crate::cli::coresident(servers, row.port) {
            None => "held by jiyu".to_owned(),
            Some(other) => format!(
                "held by jiyu; {} (pid {}) listens on every interface beside it, and nothing reaches it",
                printable(&other.process_name),
                other.pid
            ),
        },
        Standing::Taken { by: Some(by) } => format!(
            "used by {} (pid {}), not by jiyu  → run `jiyu port --take {}`",
            printable(&by.process_name),
            by.pid,
            row.port
        ),
        Standing::Taken { by: None } => "used by a process of another user, not by jiyu".to_owned(),
        Standing::Free => format!(
            "free, and not held by jiyu  → run `jiyu port --take {}`",
            row.port
        ),
        Standing::Lost { to } if crate::cli::held_for(servers, row.port, to) => {
            format!("declared by `{to}` too, which holds it")
        }
        Standing::Lost { to } => format!("declared by `{to}` first"),
    }
}

fn the_daemons_own(port: u16) -> String {
    format!(
        "Port {port} is one the jiyu daemon itself listens on, so it cannot also be held for a \
         unified origin. Name another port in the project's `origin`."
    )
}

fn before_asking(servers: &Servers, port: u16, by: &Holder) -> String {
    let mut said = format!(
        "Port {port} is used by {} (pid {}).",
        printable(&by.process_name),
        by.pid
    );
    if let Some(server) = servers
        .running
        .iter()
        .find(|server| server.pids.contains(&by.pid) || server.pid == by.pid)
    {
        let _ = write!(said, " It is the dev server of {}.", server.url);
    }
    said.push_str("\nTaking the port asks it to stop, and whatever talks to it on that port is cut off.");
    said
}

fn outcome(port: u16, taking: &Taking, asked: Option<&Holder>) -> (bool, String) {
    match (taking, asked) {
        (Taking::Held, None) => (true, format!("jiyu holds port {port} now.")),
        (Taking::Held, Some(stopped)) => (
            true,
            format!(
                "{} (pid {}) stopped, and jiyu holds port {port} now. \
                 Start that dev server again if you need it; it keeps its URL.",
                printable(&stopped.process_name),
                stopped.pid
            ),
        ),
        (Taking::InUse { by: Some(by) }, Some(stopped)) if by.pid == stopped.pid => (
            false,
            format!(
                "{} (pid {}) was asked to stop and is still listening, so port {port} is left to it. \
                 Stop it, then run `jiyu port --take {port}` again.",
                printable(&by.process_name),
                by.pid
            ),
        ),
        (Taking::InUse { by: Some(by) }, _) => (
            false,
            format!(
                "Port {port} is used by {} (pid {}), so jiyu did not take it. \
                 Run `jiyu port --take {port}` again to be asked about it.",
                printable(&by.process_name),
                by.pid
            ),
        ),
        (Taking::InUse { by: None }, _) => (
            false,
            format!(
                "Port {port} is used by a process of another user, which jiyu cannot stop. \
                 `sudo lsof -nP -iTCP:{port} -sTCP:LISTEN` shows whose."
            ),
        ),
        (Taking::Undeclared, _) => (
            false,
            format!("No project's unified origin names port {port}; `jiyu port` lists the ones that do."),
        ),
    }
}

#[cfg(test)]
mod asking;

#[cfg(test)]
mod tests {
    use super::*;
    use jiyu_api::{ExcludedServer, Place, RunningServer};

    fn node() -> Holder {
        Holder {
            pid: 4121,
            process_name: "node".into(),
        }
    }

    fn running(url: &str, pid: u32, port: u16) -> RunningServer {
        RunningServer {
            url: url.into(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            network_url: None,
            place: Place {
                worktree: None,
                repo: None,
                branch: None,
                dir: "/src".into(),
            },
            pid,
            pids: vec![pid],
            port,
            process_name: "node".into(),
        }
    }

    fn row(port: u16, project: &str, standing: Standing) -> ReservedPort {
        ReservedPort {
            port,
            project: project.into(),
            standing,
        }
    }

    #[test]
    fn every_declared_port_says_who_has_it_and_which_urls_it_stands_for() {
        let servers = Servers {
            reserved: vec![
                row(3000, "shop", Standing::Held),
                row(4000, "docs", Standing::Taken { by: Some(node()) }),
                row(3000, "admin", Standing::Lost { to: "shop".into() }),
            ],
            running: vec![
                running("https://main.shop.localhost", 10, 5173),
                running("https://fix-cart.shop.localhost", 11, 5174),
                running("https://main.blog.localhost", 12, 5175),
            ],
            ..Servers::default()
        };
        assert_eq!(
            list(&servers),
            "port 3000  shop  held by jiyu\n    https://main.shop.localhost\n    https://fix-cart.shop.localhost\n\
             port 4000  docs  used by node (pid 4121), not by jiyu  → run `jiyu port --take 4000`\n\
             port 3000  admin  declared by `shop` too, which holds it\n"
        );
    }

    #[test]
    fn a_lost_port_says_the_first_project_holds_it_only_when_jiyu_does() {
        let servers = Servers {
            reserved: vec![
                row(3000, "shop", Standing::Free),
                row(3000, "admin", Standing::Lost { to: "shop".into() }),
            ],
            ..Servers::default()
        };
        assert_eq!(
            list(&servers),
            "port 3000  shop  free, and not held by jiyu  → run `jiyu port --take 3000`\n\
             port 3000  admin  declared by `shop` first\n"
        );
    }

    #[test]
    fn a_server_beside_a_held_port_is_named() {
        let servers = Servers {
            reserved: vec![row(3000, "shop", Standing::Held)],
            excluded: vec![ExcludedServer {
                pid: 77,
                port: 3000,
                process_name: "node".into(),
                reason: String::new(),
                whose: jiyu_api::Whose::User,
            }],
            ..Servers::default()
        };
        assert!(list(&servers).contains("node (pid 77) listens on every interface"));
    }

    #[test]
    fn the_urls_follow_the_tld_in_effect() {
        let servers = Servers {
            reserved: vec![row(3000, "shop", Standing::Held)],
            running: vec![running("https://main.shop.test", 10, 5173)],
            ..Servers::default()
        };
        assert_eq!(
            list(&servers),
            "port 3000  shop  held by jiyu\n    https://main.shop.test\n"
        );
    }

    #[test]
    fn a_port_that_came_free_says_how_to_hold_it() {
        let servers = Servers {
            reserved: vec![row(4000, "docs", Standing::Free)],
            ..Servers::default()
        };
        assert_eq!(
            list(&servers),
            "port 4000  docs  free, and not held by jiyu  → run `jiyu port --take 4000`\n"
        );
        assert!(
            crate::ls::ls(&servers, false).contains("jiyu port --take 4000"),
            "`jiyu ls` says it too"
        );
    }

    #[test]
    fn a_port_another_user_holds_is_said_to_be_theirs() {
        let servers = Servers {
            reserved: vec![row(4000, "docs", Standing::Taken { by: None })],
            ..Servers::default()
        };
        assert_eq!(
            list(&servers),
            "port 4000  docs  used by a process of another user, not by jiyu\n"
        );
    }

    #[test]
    fn a_port_the_daemon_listens_on_is_not_offered_to_be_taken() {
        let said = the_daemons_own(8443);
        assert!(said.contains("8443"), "{said}");
        assert!(!said.contains("--take"), "{said}");
    }

    #[test]
    fn nothing_declared_says_how_to_declare_one() {
        assert!(list(&Servers::default()).contains("[projects.<name>.rewrite] origin"));
    }

    #[test]
    fn nothing_declared_names_the_project_config_too() {
        assert!(list(&Servers::default()).contains("[unified_origin] origin"));
    }

    #[test]
    fn the_question_names_the_url_that_goes_with_the_process() {
        let servers = Servers {
            running: vec![running("https://main.docs.localhost", 4121, 4000)],
            ..Servers::default()
        };
        let said = before_asking(&servers, 4000, &node());
        assert!(
            said.starts_with("Port 4000 is used by node (pid 4121)."),
            "{said}"
        );
        assert!(said.contains("https://main.docs.localhost"), "{said}");
        assert!(said.contains("cut off"), "{said}");
    }

    #[test]
    fn a_process_name_cannot_move_the_cursor_or_hide_what_is_said() {
        let odd = Holder {
            pid: 9,
            process_name: "x\u{1b}[2J\ry".into(),
        };
        let said = [
            before_asking(&Servers::default(), 4000, &odd),
            outcome(4000, &Taking::Held, Some(&odd)).1,
            outcome(
                4000,
                &Taking::InUse {
                    by: Some(odd.clone()),
                },
                Some(&odd),
            )
            .1,
            outcome(
                4000,
                &Taking::InUse {
                    by: Some(odd.clone()),
                },
                None,
            )
            .1,
            standing(
                &Servers::default(),
                &row(
                    4000,
                    "docs",
                    Standing::Taken {
                        by: Some(odd.clone()),
                    },
                ),
            ),
        ];
        for said in said {
            assert!(!said.contains('\u{1b}') && !said.contains('\r'), "{said:?}");
            assert!(said.contains("x\\u{1b}[2J\\u{d}y (pid 9)"), "{said:?}");
        }
    }

    #[test]
    fn only_a_held_port_is_a_success() {
        assert!(outcome(4000, &Taking::Held, None).0);
        assert!(outcome(4000, &Taking::Held, Some(&node())).0);
        let (ok, said) = outcome(4000, &Taking::InUse { by: Some(node()) }, Some(&node()));
        assert!(!ok);
        assert!(said.contains("still listening"), "{said}");
        let other = Holder {
            pid: 9,
            process_name: "ruby".into(),
        };
        let (ok, said) = outcome(4000, &Taking::InUse { by: Some(other) }, Some(&node()));
        assert!(!ok);
        assert!(said.contains("ruby (pid 9), so jiyu did not take it"), "{said}");
        assert!(!outcome(4000, &Taking::InUse { by: None }, None).0);
        assert!(!outcome(4000, &Taking::Undeclared, None).0);
    }
}
