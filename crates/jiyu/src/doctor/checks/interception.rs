use super::older_daemon;
use crate::doctor::{Finding, State};
use jiyu_core::health::Item;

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
        title: Item::Interception.title(),
        state,
        detail,
        fix,
    };
    let Some(row) = row else {
        return older_daemon(Item::Interception.title());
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_daemon_without_the_interception_row_is_older_than_this_jiyu() {
        let older = interception_finding(None, None);
        assert_eq!(older.state, State::Unknown);
        assert_eq!(older.fix, None);
        assert!(older.detail.contains("older than this jiyu"), "{}", older.detail);
    }

    #[test]
    fn every_interception_standing_reads_as_its_own_line() {
        let ok = interception_finding(Some(&interception_row(true, false)), None);
        assert_eq!(
            ok.detail,
            "listening on 127.0.0.1:8481 for the browser `jiyu browser` starts"
        );
        assert_eq!(ok.fix, None);

        let other = jiyu_api::Standing::Taken { by: None };
        let unseen = interception_finding(Some(&interception_row(false, true)), Some(&other));
        assert_eq!(unseen.state, State::Declined);
        assert_eq!(
            unseen.detail,
            "port 8481 is held by a program of another user on this machine, which costs nothing until an \
             approved jiyu.toml declares `intercept`; only an administrator can see whose \
             (sudo lsof -nP -iTCP:8481 -sTCP:LISTEN)"
        );

        let free = interception_finding(
            Some(&interception_row(false, true)),
            Some(&jiyu_api::Standing::Free),
        );
        assert_eq!(free.state, State::Declined, "nothing declared, nothing lost");

        for standing in [
            jiyu_api::Standing::Held,
            jiyu_api::Standing::Lost {
                to: "shop".to_owned(),
            },
        ] {
            let finding = interception_finding(Some(&interception_row(false, false)), Some(&standing));
            assert_eq!(
                finding.detail, "port 8481 is held by another program",
                "{standing:?}"
            );
        }
    }
}
