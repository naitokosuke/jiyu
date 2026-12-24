use std::fmt::Write as _;

use jiyu_core::health::Item;

use crate::doctor::{Finding, Fix, State};
use crate::ssr;

/// A startup file another tool manages is one `--fix` cannot write either,
/// so for that shell the line to add is said here rather than offered as a
/// fix that would only say it again (#329).
pub(super) fn shell_hook_finding(
    home: &std::path::Path,
    files: &ssr::Files,
    state_for: &impl Fn(bool, Item) -> State,
) -> Finding {
    hook_finding(home, files, &ssr::shells_in_use(home), state_for)
}

fn hook_finding(
    home: &std::path::Path,
    files: &ssr::Files,
    shells: &[ssr::Shell],
    state_for: &impl Fn(bool, Item) -> State,
) -> Finding {
    let (installed, missing): (Vec<&ssr::Shell>, Vec<&ssr::Shell>) =
        shells.iter().partition(|s| ssr::is_installed(home, **s));
    let names = |shells: &[&ssr::Shell]| shells.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ");
    let ok = !shells.is_empty() && missing.is_empty();
    let managed: Vec<_> = missing
        .iter()
        .filter_map(|shell| ssr::managed(home, **shell).map(|target| (**shell, target)))
        .collect();
    let detail = if shells.is_empty() {
        "no zsh, bash, or fish setup found; use `jiyu run` or `jiyu ca-env`".to_owned()
    } else if ok {
        format!("set by the hook in {}", names(&installed))
    } else {
        let missing_names: Vec<&str> = missing.iter().map(|s| s.name()).collect();
        let mut detail = ssr::not_sourced(&missing_names);
        for (shell, target) in &managed {
            let _ = write!(
                detail,
                "\n{} lives in {}, so another tool manages it; add this line to its source \
                 (with home-manager, to {}):\n  {}",
                ssr::startup_file(home, *shell).display(),
                target.display(),
                shell.home_manager_option(),
                ssr::startup_line(files, *shell),
            );
        }
        detail
    };
    Finding {
        title: Item::ShellHook.title(),
        state: state_for(ok, Item::ShellHook),
        detail,
        fix: (missing.len() > managed.len()).then_some(Fix::ShellHook),
    }
}

pub(super) fn runtimes_finding(trusted: bool) -> Option<Finding> {
    finding_for(&ssr::runtimes(trusted))
}

fn finding_for(runtimes: &[ssr::Runtime]) -> Option<Finding> {
    if runtimes.is_empty() {
        return None;
    }
    let problems: Vec<&str> = runtimes.iter().filter_map(|r| r.problem.as_deref()).collect();
    Some(if problems.is_empty() {
        let names = |trust_store: bool| {
            runtimes
                .iter()
                .filter(|r| r.trust_store == trust_store)
                .map(|r| format!("{} {}", r.name, r.version))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let detail = [
            (names(false), "the CA variables reach them"),
            (
                names(true),
                "no CA variable reaches them; jiyu's CA is in the OS trust store",
            ),
        ]
        .into_iter()
        .filter(|(names, _)| !names.is_empty())
        .map(|(names, how)| format!("{names}: {how}"))
        .collect::<Vec<_>>()
        .join("; ");
        Finding {
            title: "SSR runtimes",
            state: State::Ok,
            detail,
            fix: None,
        }
    } else {
        Finding {
            title: "SSR runtimes",
            state: State::Failing,
            detail: problems.join("; "),
            fix: None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_startup_file_another_tool_manages_gets_the_line_rather_than_the_fix() {
        let home = tempfile::tempdir().unwrap();
        let files = ssr::Files::new(&home.path().join("data"));
        let store = home.path().join("store-zshenv");
        std::fs::write(&store, "export EDITOR=vi\n").unwrap();
        std::os::unix::fs::symlink(&store, home.path().join(".zshenv")).unwrap();
        let state_for = |ok: bool, _: Item| if ok { State::Ok } else { State::Failing };

        let finding = hook_finding(home.path(), &files, &[ssr::Shell::Zsh], &state_for);
        assert_eq!(finding.state, State::Failing);
        assert_eq!(finding.fix, None, "--fix cannot write a managed file either");
        assert!(
            finding.detail.contains("programs.zsh.envExtra"),
            "{}",
            finding.detail
        );
        assert!(finding.detail.contains(ssr::MARKER), "{}", finding.detail);
        assert!(finding.detail.contains("store-zshenv"), "{}", finding.detail);

        // A shell whose file jiyu can write keeps the fix, and gets no line.
        std::fs::write(home.path().join(".bashrc"), "").unwrap();
        let finding = hook_finding(
            home.path(),
            &files,
            &[ssr::Shell::Zsh, ssr::Shell::Bash],
            &state_for,
        );
        assert_eq!(finding.fix, Some(Fix::ShellHook));
        assert!(!finding.detail.contains("bashrcExtra"), "{}", finding.detail);
    }

    #[test]
    fn several_shells_without_the_hook_are_named_with_a_plural_verb() {
        let home = tempfile::tempdir().unwrap();
        let files = ssr::Files::new(&home.path().join("data"));
        std::fs::write(home.path().join(".bashrc"), "").unwrap();
        let state_for = |ok: bool, _: Item| if ok { State::Ok } else { State::Failing };
        let finding = hook_finding(
            home.path(),
            &files,
            &[ssr::Shell::Bash, ssr::Shell::Fish],
            &state_for,
        );
        assert_eq!(
            finding.detail,
            "bash, fish do not source jiyu's hook, so SSR there does not trust jiyu's CA"
        );
    }

    #[test]
    fn a_runtime_that_reads_only_the_trust_store_is_not_said_to_get_the_variables() {
        let runtime = |name, version: &str, trust_store| ssr::Runtime {
            name,
            version: version.to_owned(),
            problem: None,
            trust_store,
        };
        let finding = finding_for(&[
            runtime("Bun", "1.3.2", false),
            runtime("Go", "1.26.7", true),
            runtime("Java", "openjdk 21", true),
        ])
        .unwrap();
        assert_eq!(finding.state, State::Ok);
        assert_eq!(
            finding.detail,
            "Bun 1.3.2: the CA variables reach them; \
             Go 1.26.7, Java openjdk 21: no CA variable reaches them; jiyu's CA is in the OS trust store"
        );

        let finding = finding_for(&[runtime("Bun", "1.3.2", false)]).unwrap();
        assert_eq!(finding.detail, "Bun 1.3.2: the CA variables reach them");
        assert_eq!(finding_for(&[]), None);
    }

    #[test]
    fn no_shell_to_hook_is_not_called_working() {
        let home = tempfile::tempdir().unwrap();
        let files = ssr::Files::new(&home.path().join("data"));
        let state_for = |ok: bool, _: Item| if ok { State::Ok } else { State::Failing };
        let finding = hook_finding(home.path(), &files, &[], &state_for);
        assert_eq!(finding.state, State::Failing);
        assert_eq!(
            finding.detail,
            "no zsh, bash, or fish setup found; use `jiyu run` or `jiyu ca-env`"
        );
    }

    #[test]
    fn every_shell_with_the_hook_is_ok_and_one_with_it_is_never_called_missing() {
        let home = tempfile::tempdir().unwrap();
        let files = ssr::Files::new(&home.path().join("data"));
        let state_for = |ok: bool, _: Item| if ok { State::Ok } else { State::Failing };
        let hooked = format!("{}\n", ssr::MARKER);
        std::fs::write(home.path().join(".bashrc"), &hooked).unwrap();
        let fish = ssr::startup_file(home.path(), ssr::Shell::Fish);
        std::fs::create_dir_all(fish.parent().unwrap()).unwrap();
        std::fs::write(&fish, &hooked).unwrap();

        let finding = hook_finding(
            home.path(),
            &files,
            &[ssr::Shell::Bash, ssr::Shell::Fish],
            &state_for,
        );
        assert_eq!(finding.state, State::Ok);
        assert_eq!(finding.detail, "set by the hook in bash, fish");
        assert_eq!(finding.fix, None);

        std::fs::write(home.path().join(".bashrc"), "").unwrap();
        let finding = hook_finding(
            home.path(),
            &files,
            &[ssr::Shell::Fish, ssr::Shell::Bash],
            &state_for,
        );
        assert_eq!(finding.state, State::Failing);
        assert!(
            finding.detail.starts_with("bash does not source"),
            "{}",
            finding.detail
        );
        assert!(!finding.detail.contains("fish"), "{}", finding.detail);
    }
}
