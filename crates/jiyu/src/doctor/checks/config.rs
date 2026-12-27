use std::fmt::Write as _;

use crate::doctor::{Finding, State};

/// A key jiyu does not read is failing rather than a remark, because the
/// user wrote it to change something and it changed nothing: that is the
/// shape 縮退したまま成功したかのように振る舞わない is for. It arrives
/// here whole — the rest of the file is in effect (#169).
pub(super) fn config_finding(dir: &std::path::Path) -> Finding {
    let located = crate::config::locate(dir);
    let mut ignored = located
        .ignored
        .as_ref()
        .map(|ignored| format!("{} is ignored because config.toml is used", ignored.display()));
    let (state, mut detail) = match (&located.path, crate::config::load(dir)) {
        (None, _) => (
            State::Ok,
            format!("no config file in {}; using the defaults", dir.display()),
        ),
        (Some(path), Ok(config)) => {
            let unknown = config.unknown_keys();
            if unknown.is_empty() {
                (State::Ok, format!("{} is in effect", path.display()))
            } else {
                let mut detail = match ignored.take() {
                    Some(ignored) => format!("{ignored}; {} is in effect, except:", path.display()),
                    None => format!("{} is in effect, except:", path.display()),
                };
                for key in unknown {
                    let _ = write!(detail, "\n{key}");
                }
                (State::Failing, detail)
            }
        }
        (Some(_), Err(err)) => (
            State::Failing,
            format!(
                "{}; the daemon keeps the last good config",
                format!("{err:#}").trim_end()
            ),
        ),
    };
    if let Some(ignored) = ignored {
        let _ = write!(detail, "; {ignored}");
    }
    Finding {
        title: "Config",
        state,
        detail,
        fix: None,
    }
}

/// Which projects present another origin to their upstream, and whether
/// the requests that changes are in the log (requirements: 設定と可視化).
///
/// This is the one feature that makes a dev server see something the
/// browser did not send, so the report says where it is on. It is also
/// where a user finds out that the log of those requests exists: they are
/// not going to look for a setting they have never heard of, and the
/// report is what they run when a request went somewhere they did not
/// expect. Nothing is said for a machine that has no rewrite, which is
/// most of them.
pub(super) fn rewrite_finding(dir: &std::path::Path) -> Option<Finding> {
    // A config that cannot be read is already one failing line above.
    let config = crate::config::load(dir).ok()?;
    let projects: Vec<&str> = config
        .projects
        .iter()
        .filter(|(_, project)| !project.rewrite.is_empty())
        .map(|(name, _)| name.as_str())
        .collect();
    if projects.is_empty() {
        return None;
    }
    let projects = projects.join(", ");
    Some(Finding {
        title: "Origin rewrite",
        state: State::Ok,
        detail: if config.logs.rewrites {
            format!("on for {projects}; `jiyu logs` shows each request it changes")
        } else {
            format!(
                "on for {projects}; `jiyu logs` shows the first request of each change, and \
                 `rewrites = true` under [logs] in the config shows every one"
            )
        },
        fix: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_rewrite_is_reported_with_the_way_to_see_what_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(rewrite_finding(dir.path()).is_none(), "nothing to say by default");

        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[projects.shop.rewrite]\norigin = \"http://localhost:1111\"\n",
        )
        .unwrap();
        let off = rewrite_finding(dir.path()).expect("a finding");
        assert_eq!(off.state, State::Ok);
        assert!(off.detail.contains("shop"), "{}", off.detail);
        assert!(off.detail.contains("rewrites = true"), "{}", off.detail);

        std::fs::write(
            &path,
            "[logs]\nrewrites = true\n\n[projects.shop.rewrite]\norigin = \"http://localhost:1111\"\n",
        )
        .unwrap();
        let on = rewrite_finding(dir.path()).expect("a finding");
        assert!(on.detail.contains("jiyu logs"), "{}", on.detail);
        assert!(!on.detail.contains("rewrites = true"), "{}", on.detail);
    }

    #[test]
    fn a_key_the_config_carries_and_jiyu_does_not_read_is_named_here() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "notifications = false\n").unwrap();
        let read = config_finding(dir.path());
        assert_eq!(read.state, State::Ok);
        assert!(read.detail.contains("is in effect"), "{}", read.detail);

        std::fs::write(&path, "tld = \"test\"\nopen_in_brwser = false\n").unwrap();
        let named = config_finding(dir.path());
        assert_eq!(named.state, State::Failing);
        assert!(named.detail.contains("is in effect, except"), "{}", named.detail);
        assert!(!named.detail.contains("`tld`"), "{}", named.detail);
        assert!(
            named
                .detail
                .contains("`open_in_brwser` is not a setting jiyu has"),
            "{}",
            named.detail
        );
        // What the daemon does with the file is unchanged, so the line must
        // not repeat the wording for a file it threw away.
        assert!(!named.detail.contains("last good config"), "{}", named.detail);
    }

    #[test]
    fn a_config_that_does_not_parse_is_failing_and_the_last_good_one_kept() {
        let dir = tempfile::tempdir().unwrap();
        let none = config_finding(dir.path());
        assert_eq!(none.state, State::Ok);
        assert!(none.detail.contains("using the defaults"), "{}", none.detail);

        std::fs::write(dir.path().join("config.toml"), "tld = [\n").unwrap();
        let broken = config_finding(dir.path());
        assert_eq!(broken.state, State::Failing);
        assert!(
            broken.detail.ends_with("; the daemon keeps the last good config"),
            "{}",
            broken.detail
        );
    }

    #[test]
    fn the_ignored_json_config_is_not_read_as_part_of_the_last_unknown_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "open_in_brwser = false\n").unwrap();
        std::fs::write(dir.path().join("config.json"), "{}").unwrap();
        let finding = config_finding(dir.path());
        assert_eq!(finding.state, State::Failing);
        let lines: Vec<&str> = finding.detail.lines().collect();
        assert!(
            lines[0].contains("config.json is ignored because config.toml is used"),
            "{}",
            finding.detail
        );
        assert!(lines[0].ends_with("is in effect, except:"), "{}", finding.detail);
        assert_eq!(lines.len(), 2, "{}", finding.detail);
        assert!(
            lines[1].starts_with("`open_in_brwser` is not a setting jiyu has")
                && !lines[1].contains("config.json"),
            "{}",
            finding.detail
        );
    }

    #[test]
    fn a_json_config_beside_a_toml_one_is_said_to_be_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "").unwrap();
        std::fs::write(dir.path().join("config.json"), "{}").unwrap();
        let finding = config_finding(dir.path());
        assert_eq!(finding.state, State::Ok);
        assert!(
            finding
                .detail
                .ends_with("config.json is ignored because config.toml is used"),
            "{}",
            finding.detail
        );
    }

    #[test]
    fn the_rewrite_line_names_every_project_with_a_rewrite_in_order_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[projects.zoo.rewrite]\norigin = \"http://localhost:1111\"\n\n\
             [projects.plain]\n\n\
             [projects.admin.rewrite]\norigin = \"http://localhost:2222\"\n",
        )
        .unwrap();
        let finding = rewrite_finding(dir.path()).expect("a finding");
        assert!(
            finding.detail.starts_with("on for admin, zoo;"),
            "{}",
            finding.detail
        );
        assert!(!finding.detail.contains("plain"), "{}", finding.detail);

        std::fs::write(&path, "[projects.shop.rewrite\n").unwrap();
        assert!(
            rewrite_finding(dir.path()).is_none(),
            "the config line already says it does not parse"
        );
    }
}
