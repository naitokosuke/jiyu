use crate::doctor::{Finding, Fix, State};
use jiyu_core::health::Item;

pub(super) fn daemon_finding(
    daemon: Option<&jiyu_api::Status>,
    agent_loaded: bool,
    agent_installed: bool,
    unset: State,
) -> Finding {
    match (daemon, agent_loaded) {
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
            state: unset,
            detail: format!(
                "running by hand (jiyu {}){}; it will not start at login\n\
                 stop it with Ctrl-C where `jiyu daemon run` is running, \
                 then `jiyu doctor --fix` starts it at login",
                status.daemon_version,
                resources(status.usage)
            ),
            fix: None,
        },
        (None, _) => Finding {
            title: Item::Autostart.title(),
            state: unset,
            detail: if agent_installed {
                "not running; `jiyu daemon start` starts it".to_owned()
            } else {
                "not running and not set up to start at login".to_owned()
            },
            fix: Some(Fix::Agent),
        },
    }
}

pub(super) fn crash_loop_finding(crashing: &crate::daemon::starts::Crashing, now: u64) -> Finding {
    use crate::daemon::starts::{ago, seconds};

    Finding {
        title: Item::Autostart.title(),
        state: State::Failing,
        detail: format!(
            "crashing: {} starts in {}, the last {}; {} is no longer restarting it\n\
             `jiyu logs` has what it wrote before each of them",
            crashing.starts,
            seconds(crashing.within),
            ago(now.saturating_sub(crashing.last)),
            jiyu_platform::service::MANAGER,
        ),
        fix: Some(Fix::RestartDaemon),
    }
}

pub(super) fn daemon_binary_finding(
    status: &jiyu_api::Status,
    stale_bundle: bool,
    by_hand: bool,
) -> Option<Finding> {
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
    let detail = if by_hand {
        format!(
            "{detail}\n`jiyu doctor --fix` restarts only a daemon {} started: stop this one \
             with Ctrl-C where `jiyu daemon run` is running, and start it again",
            jiyu_platform::service::MANAGER
        )
    } else {
        detail
    };
    Some(Finding {
        title: "Daemon binary",
        state: State::Failing,
        detail,
        fix: (!by_hand).then_some(Fix::RestartDaemon),
    })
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
pub(super) fn resources(usage: Option<jiyu_api::Usage>) -> String {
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
    fn a_daemon_from_another_version_is_named() {
        let mine = env!("CARGO_PKG_VERSION");
        assert!(daemon_binary_finding(&status(mine, jiyu_api::API_VERSION), false, false).is_none());

        let older = daemon_binary_finding(&status("0.0.1-old", jiyu_api::API_VERSION), false, false)
            .expect("a finding");
        assert_eq!(older.state, State::Failing);
        assert!(older.detail.contains("0.0.1-old"), "{}", older.detail);
        assert!(older.detail.contains(mine), "{}", older.detail);
        assert_eq!(older.fix, Some(Fix::RestartDaemon));

        let api =
            daemon_binary_finding(&status(mine, jiyu_api::API_VERSION + 1), false, false).expect("a finding");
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

        let report = crate::doctor::report(&[finding]);
        assert_eq!(
            report,
            format!(
                "✗ Daemon           crashing: 3 starts in 24 seconds, the last 2 minutes ago; \
                 {} is no longer restarting it\n  `jiyu logs` has what it wrote before each of \
                 them\n  fix: jiyu doctor --fix\n",
                jiyu_platform::service::MANAGER
            )
        );
        assert_eq!(
            report.contains("launchd"),
            !cfg!(target_os = "linux"),
            "systemd restarts the daemon on Linux: {report}"
        );
        assert!(!report.contains("not running"), "stopped is a different problem");
    }

    #[test]
    fn a_daemon_from_another_build_of_the_same_version_is_named_too() {
        let mine = env!("CARGO_PKG_VERSION");
        let stale =
            daemon_binary_finding(&status(mine, jiyu_api::API_VERSION), true, false).expect("a finding");
        assert_eq!(stale.state, State::Failing);
        assert_eq!(stale.fix, Some(Fix::RestartDaemon));
        assert!(stale.detail.contains("another build"), "{}", stale.detail);
    }

    #[test]
    fn what_doctor_offers_for_each_state_of_the_daemon() {
        let mine = status(env!("CARGO_PKG_VERSION"), jiyu_api::API_VERSION);
        let old = status("0.0.1-old", jiyu_api::API_VERSION);

        let stopped = daemon_finding(None, true, true, State::Failing);
        assert_eq!((stopped.state, stopped.fix), (State::Failing, Some(Fix::Agent)));

        let at_login = daemon_finding(Some(&mine), true, true, State::Failing);
        assert_eq!((at_login.state, at_login.fix), (State::Ok, None));
        assert!(daemon_binary_finding(&mine, false, false).is_none());

        let restart = daemon_binary_finding(&old, false, false).expect("a finding");
        assert_eq!(restart.fix, Some(Fix::RestartDaemon));

        let by_hand = daemon_finding(Some(&mine), false, true, State::Failing);
        assert_eq!((by_hand.state, by_hand.fix), (State::Failing, None));
        assert!(by_hand.detail.contains("Ctrl-C"), "{}", by_hand.detail);
        let json = serde_json::to_value(crate::doctor::report_json(std::slice::from_ref(&by_hand))).unwrap();
        assert_eq!(json["findings"][0]["fix"], serde_json::Value::Null);
        assert!(
            by_hand.detail.starts_with("running by hand"),
            "{}",
            by_hand.detail
        );
        assert!(daemon_binary_finding(&mine, false, true).is_none());

        let old_by_hand = daemon_binary_finding(&old, false, true).expect("a finding");
        assert_eq!((old_by_hand.state, old_by_hand.fix), (State::Failing, None));
        assert!(old_by_hand.detail.contains("Ctrl-C"), "{}", old_by_hand.detail);
        assert!(!crate::doctor::report(&[old_by_hand]).contains("fix:"));
    }

    #[test]
    fn the_daemons_resources_are_said_in_whole_megabytes() {
        assert_eq!(resources(None), "");
        let usage = jiyu_api::Usage {
            uptime_seconds: 100.0,
            cpu_seconds: 1.5,
            resident_memory_bytes: 30 * 1024 * 1024 + 1,
            peak_memory_bytes: 42 * 1024 * 1024 + 1024 * 1024 - 1,
        };
        assert_eq!(
            resources(Some(usage)),
            ", using 1.50% of a core since it started and holding 30 MB of the 50 MB it is \
             allowed, 42 MB at its peak"
        );
        let older = jiyu_api::Usage {
            resident_memory_bytes: 0,
            ..usage
        };
        assert_eq!(
            resources(Some(older)),
            ", using 1.50% of a core since it started and holding 42 MB at its peak"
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
