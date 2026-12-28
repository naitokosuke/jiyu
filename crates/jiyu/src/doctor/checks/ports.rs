use crate::doctor::{Finding, Fix, State};
use jiyu_core::health::Item;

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
pub(super) fn reserved_findings(servers: &jiyu_api::Servers) -> Vec<Finding> {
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
                    "port {} is declared by `{}` and by `{to}`, and `{to}` {}; give `{}` a \
                     number of its own in its approved project config's `[unified_origin] origin` \
                     or `[projects.{}.rewrite] origin` in your own config",
                    reserved.port,
                    reserved.project,
                    if crate::cli::held_for(servers, reserved.port, to) {
                        "has it"
                    } else {
                        "declared it first"
                    },
                    reserved.project,
                    reserved.project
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

/// The standard ports, and, when they are missing, what has them.
///
/// `why` is the second half of the line rather than a finding of its own:
/// it is the reason this one is failing, and a user reading "jiyu is on
/// 8480 and 8443" wants the holder in the same breath (#107).
///
/// The cause the daemon reports leads with what the user loses — jiyu can
/// give out no URLs at all until the ports come back (ADR 0006, #106) — so
/// this line carries that first and the holder after it.
pub(super) fn ports_finding(status: jiyu_api::HealthStatus, state: State, tld: crate::tld::Tld) -> Finding {
    if status.ok {
        return Finding {
            title: Item::StandardPorts.title(),
            state,
            detail: format!("serving https://<name>.{tld} on ports 80 and 443"),
            fix: None,
        };
    }
    Finding {
        title: Item::StandardPorts.title(),
        state,
        detail: status.cause.unwrap_or_default(),
        fix: Some(Fix::Agent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(findings[3].detail.contains(".rewrite"), "{findings:?}");
        assert!(
            findings[3].detail.contains("`[unified_origin] origin`"),
            "{findings:?}"
        );
        // None of the three is `--fix`'s: taking a port cuts off whatever
        // is talking to the process that has it.
        assert!(findings.iter().all(|f| f.fix.is_none()));
    }

    #[test]
    fn a_lost_port_names_the_first_project_as_its_holder_only_when_jiyu_holds_it() {
        let servers = jiyu_api::Servers {
            reserved: vec![
                jiyu_api::ReservedPort {
                    port: 3000,
                    project: "shop".into(),
                    standing: jiyu_api::Standing::Free,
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
        assert!(!findings[1].detail.contains("`shop` has it"), "{findings:?}");
        assert!(
            findings[1]
                .detail
                .contains("`admin` and by `shop`, and `shop` declared it first"),
            "{findings:?}"
        );
        assert!(
            findings[1].detail.contains(
                "its approved project config's `[unified_origin] origin` or \
                 `[projects.admin.rewrite] origin` in your own config"
            ),
            "{findings:?}"
        );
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
                whose: jiyu_api::Whose::User,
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
        let named = ports_finding(failing, State::Failing, crate::tld::Tld::LOCALHOST);
        assert_eq!(named.detail, cause);
        // What the user loses comes first: no URL works until the ports are
        // back (#106).
        assert!(named.detail.contains("can give out no URLs"), "{}", named.detail);
        assert_eq!(named.fix, Some(Fix::Agent));

        // A row that is not failing says what it serves, whatever its cause.
        let working = ports_finding(ports(true), State::Ok, crate::tld::Tld::LOCALHOST);
        assert!(!working.detail.contains("caddy"), "{}", working.detail);
        assert_eq!(
            working.detail,
            "serving https://<name>.localhost on ports 80 and 443"
        );
    }

    #[test]
    fn the_working_standard_ports_line_names_the_tld_in_effect() {
        let working = ports_finding(ports(true), State::Ok, "test".parse().unwrap());
        assert_eq!(working.detail, "serving https://<name>.test on ports 80 and 443");
    }
}
