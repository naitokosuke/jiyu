use crate::doctor::{Finding, State};

/// Dev servers whose host check turned jiyu's name away (ADR 0014).
///
/// The guide page says this in the browser, but the browser is often not
/// where the user is: an agent holds the URL, the request came from a test,
/// or the tab was opened before the dev server started and reloaded into a
/// white screen. Then the URL simply does not work and this report is the
/// only place left that can say why.
///
/// It is also the one finding `--fix` cannot take on, because jiyu never
/// edits a project's files. So the change itself is printed here rather
/// than pointed at: sending the user to the page for it would ask for the
/// browser this finding exists because they did not open.
pub(super) fn host_check_findings(servers: &jiyu_api::Servers) -> Vec<Finding> {
    servers
        .running
        .iter()
        .filter_map(|server| {
            let check = server.rejected.as_ref()?;
            let host = server.url.strip_prefix("https://").unwrap_or(&server.url);
            let change = jiyu_core::compat::by_framework(&check.framework).map_or_else(
                || format!("change {}", check.file),
                |known| known.change_for(host),
            );
            Some(Finding {
                title: "Host check",
                state: State::Failing,
                detail: format!(
                    "{}'s host check turned {} away; {change}:\n{}",
                    check.framework, server.url, check.diff
                ),
                fix: None,
            })
        })
        .collect()
}

/// Dev servers that refused a WebSocket handshake for jiyu's name (#129).
///
/// This one has no guide page behind it and never will: a handshake that
/// is turned away has no page to replace, and what the browser is told is
/// that the socket closed. The console shows a status and nothing else. So
/// this report is not a second place to read it — it is the only place.
///
/// What it can say is narrower than the host check's line. jiyu knows the
/// shape of the failure and not the framework, because a refusal carries
/// no body to recognize one from, so the finding states what it saw and
/// then points at origin allowlists, which is the check every framework
/// that has one does here. Rails is named because it is the one verified
/// against a real dev server (`playground/rails`).
pub(super) fn upgrade_findings(servers: &jiyu_api::Servers) -> Vec<Finding> {
    servers
        .running
        .iter()
        .filter_map(|server| {
            let refused = server.refused_upgrade?;
            let host = server.url.strip_prefix("https://").unwrap_or(&server.url);
            let tld = host.trim_end_matches('.').rsplit('.').next().unwrap_or_default();
            Some(Finding {
                title: "WebSocket",
                state: State::Failing,
                detail: format!(
                    "the dev server answered a WebSocket handshake for {} with {} instead of 101; \
                     a framework that checks the Origin of a WebSocket separately from the Host \
                     does this, because its development default names http://localhost:<port> and \
                     no https name. In Rails it is config.action_cable.allowed_request_origins:\n\
                     \x20Rails.application.configure do\n\
                     +  config.action_cable.allowed_request_origins = [/\\Ahttps:\\/\\/([a-z0-9-]+\\.)+{tld}\\z/]\n\
                     \x20end\n\
                     If the path is one this dev server does not serve, it answers the same way \
                     and there is nothing to add.",
                    server.url, refused.status
                ),
                fix: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::checks::running;

    #[test]
    fn a_dev_server_that_turned_the_name_away_is_named_with_the_change_to_make() {
        let mut servers = jiyu_api::Servers {
            running: vec![running("https://main.shop.localhost")],
            ..jiyu_api::Servers::default()
        };
        assert!(
            host_check_findings(&servers).is_empty(),
            "nothing is said about a dev server that answers"
        );

        servers.running[0].rejected = Some(jiyu_api::HostCheck {
            framework: "Vite".into(),
            file: "vite.config.ts (or .js, .mjs)".into(),
            diff: "-    allowedHosts: [...],\n+    allowedHosts: [..., '.localhost'],".into(),
        });
        let findings = host_check_findings(&servers);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].state, State::Failing);
        // jiyu never edits a project's files, so `--fix` has nothing to do.
        assert_eq!(findings[0].fix, None);
        let detail = &findings[0].detail;
        assert!(detail.contains("Vite"), "{detail}");
        assert!(detail.contains("https://main.shop.localhost"), "{detail}");
        assert!(detail.contains("vite.config.ts"), "{detail}");
        assert!(detail.contains("allowedHosts: [..., '.localhost']"), "{detail}");
    }

    #[test]
    fn the_host_check_line_says_what_its_diff_does_for_every_framework_and_tld() {
        for known in jiyu_core::compat::KNOWN {
            for host in ["main.shop.localhost", "main.shop.test"] {
                let mut server = running(&format!("https://{host}"));
                server.rejected = Some(jiyu_api::HostCheck {
                    framework: known.framework.to_owned(),
                    file: known.file.to_owned(),
                    diff: known.diff_for(host),
                });
                let servers = jiyu_api::Servers {
                    running: vec![server],
                    ..jiyu_api::Servers::default()
                };
                let findings = host_check_findings(&servers);
                let (line, diff) = findings[0]
                    .detail
                    .split_once('\n')
                    .expect("a diff under the line");
                assert_eq!(diff, known.diff_for(host));
                let entry = known.entry_for(host);
                assert!(
                    line.ends_with(&format!(
                        "; add `{entry}` to `{}` in {}:",
                        known.setting, known.file
                    )),
                    "{line}"
                );
                let added = diff.lines().find(|l| l.starts_with('+')).expect("an added line");
                assert!(added.contains(&entry), "{entry} in {added}");
                if host == "main.shop.test" {
                    assert!(!line.contains(".localhost"), "{line}");
                }
            }
        }
    }

    #[test]
    fn the_rails_host_check_line_names_the_regex_in_config_hosts() {
        let host = "web.main.shop.test";
        let rails = jiyu_core::compat::by_framework("Rails").expect("Rails is known");
        let mut server = running(&format!("https://{host}"));
        server.rejected = Some(jiyu_api::HostCheck {
            framework: rails.framework.to_owned(),
            file: rails.file.to_owned(),
            diff: rails.diff_for(host),
        });
        let servers = jiyu_api::Servers {
            running: vec![server],
            ..jiyu_api::Servers::default()
        };
        let detail = &host_check_findings(&servers)[0].detail;
        assert!(
            detail.starts_with(
                "Rails's host check turned https://web.main.shop.test away; add `/.*\\.test/` to \
                 `config.hosts` in config/environments/development.rb:\n"
            ),
            "{detail}"
        );
        assert!(
            detail.ends_with("+  config.hosts << /.*\\.test/\n end"),
            "{detail}"
        );
    }

    #[test]
    fn a_framework_this_build_does_not_know_is_pointed_at_its_file() {
        let mut servers = jiyu_api::Servers {
            running: vec![running("https://main.shop.localhost")],
            ..jiyu_api::Servers::default()
        };
        servers.running[0].rejected = Some(jiyu_api::HostCheck {
            framework: "Next.js".into(),
            file: "next.config.js".into(),
            diff: "+  allowedDevOrigins: ['*.localhost'],".into(),
        });
        let detail = &host_check_findings(&servers)[0].detail;
        assert!(detail.contains("away; change next.config.js:\n"), "{detail}");
    }

    #[test]
    fn a_dev_server_that_refused_a_websocket_is_named_with_what_to_look_at() {
        let mut servers = jiyu_api::Servers {
            running: vec![running("https://rails.main.shop.localhost")],
            ..jiyu_api::Servers::default()
        };
        assert!(
            upgrade_findings(&servers).is_empty(),
            "nothing is said about a dev server whose WebSockets work"
        );

        // What Action Cable answers, measured against Rails 7.2.3.
        servers.running[0].refused_upgrade = Some(jiyu_api::UpgradeRefused { status: 404 });
        let findings = upgrade_findings(&servers);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].state, State::Failing);
        // jiyu never edits a project's files, so `--fix` has nothing to do.
        assert_eq!(findings[0].fix, None);
        let detail = &findings[0].detail;
        assert!(detail.contains("https://rails.main.shop.localhost"), "{detail}");
        // The shape it saw, rather than a framework it cannot know.
        assert!(detail.contains("404"), "{detail}");
        assert!(detail.contains("Origin"), "{detail}");
        assert!(
            detail.contains(
                r"config.action_cable.allowed_request_origins = [/\Ahttps:\/\/([a-z0-9-]+\.)+localhost\z/]"
            ),
            "{detail}"
        );
        assert!(
            !detail.contains(r"/https:\/\/.*\."),
            "an origin matched anywhere in the string lets https://a.localhost.attacker.example in: {detail}"
        );
    }

    #[test]
    fn the_websocket_line_names_the_tld_of_the_dev_server() {
        let mut servers = jiyu_api::Servers {
            running: vec![running("https://rails.main.shop.test")],
            ..jiyu_api::Servers::default()
        };
        servers.running[0].refused_upgrade = Some(jiyu_api::UpgradeRefused { status: 404 });
        let detail = &upgrade_findings(&servers)[0].detail;
        assert!(
            detail.contains(
                r"config.action_cable.allowed_request_origins = [/\Ahttps:\/\/([a-z0-9-]+\.)+test\z/]"
            ),
            "{detail}"
        );
        assert!(!detail.contains(".localhost"), "{detail}");
    }
}
