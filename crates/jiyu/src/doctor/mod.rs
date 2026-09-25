//! `jiyu doctor [--fix]`: what works, what does not, and how to fix it
//! (requirements: jiyu doctor, 縮退と修復).
//!
//! The checks run in the CLI itself where they can, so `doctor` still says
//! something useful when the daemon is not running.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::cell::Cell;
use std::future::Future;
use std::process::ExitCode;

use std::fmt::Write as _;

use jiyu_core::health::Item;
use jiyu_platform::notify::Permission;

pub mod checks;
pub mod clients;
pub mod ports;

use checks::diagnose;

use jiyu_platform::service::Ports;

use crate::init::{Asker, install_agent};
use crate::{ca, notifications, ssr};

/// One line of the report.
#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub title: &'static str,
    pub state: State,
    pub detail: String,
    /// What `--fix` would do, if anything.
    pub fix: Option<Fix>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Ok,
    Failing,
    /// Not working because the user turned it down in `jiyu init`.
    Declined,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    Trust,
    /// Install or reload the `LaunchAgent`, which also brings back ports 80 and 443.
    Agent,
    /// Ask macOS to let jiyu notify, or open the settings if it was turned off.
    Notifications,
    /// Add the hook line to the shells that lack it.
    ShellHook,
    /// Write the resolver file that sends jiyu's TLD to its own DNS, and
    /// restart the daemon so that the DNS is there to answer (ADR 0003).
    NameResolution,
    /// Stop the daemon and start it again. `jiyu daemon start` builds
    /// jiyu.app again from the binary that is asking when it holds another
    /// one, so this does move the daemon onto the new jiyu (ADR 0019).
    RestartDaemon,
}

pub async fn run(fix: bool, assume_yes: bool) -> anyhow::Result<ExitCode> {
    let findings = diagnose().await?;
    print!("{}", report(&findings));

    if fix {
        let ask = Asker::new(assume_yes);
        let agent_done = Cell::new(false);
        apply_all(&findings, &ask, |what| apply(what, &agent_done)).await?;
        println!();
        let after = diagnose().await?;
        print!("{}", report(&after));
        return Ok(exit_code(&after));
    }
    Ok(exit_code(&findings))
}

/// Asks about every finding that has a fix, and applies the ones the user
/// wants.
///
/// One repair that fails does not take the rest with it. Trust is not
/// special in this: it is only the first fix that can fail on a machine
/// that is otherwise fine, and the shell hook, the resolver file and the
/// notifications that come after it are what a user whose keychain just
/// refused needs most (#186, requirements: 縮退からの復帰は `jiyu doctor
/// --fix` に集め). Nothing is taken on trust either — the report printed
/// after this is a second diagnosis, and it is what decides the exit code.
///
/// The applying is passed in so that a failing fix can be made here, where
/// making one for real means writing to the System keychain.
async fn apply_all<F, Fut>(findings: &[Finding], ask: &Asker, mut apply: F) -> anyhow::Result<()>
where
    F: FnMut(Fix) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    for finding in findings {
        let (Some(what), State::Failing | State::Declined) = (finding.fix, finding.state) else {
            continue;
        };
        let question = format!("Fix \"{}\"?", finding.title);
        // Something the user turned down is only turned on when they say so.
        let go = if finding.state == State::Declined {
            ask.explicit_yes(&format!("{question} You turned this down in `jiyu init`."))?
        } else {
            ask.yes(&question)?
        };
        if !go {
            continue;
        }
        if let Err(err) = apply(what).await {
            eprintln!("! \"{}\" could not be fixed: {err:#}", finding.title);
        }
    }
    Ok(())
}

/// Applies one fix. An error is this fix failing, not the run.
async fn apply(what: Fix, agent_done: &Cell<bool>) -> anyhow::Result<()> {
    match what {
        Fix::Trust => {
            crate::choices::record(&[Item::Trust], false).await?;
            let root = jiyu_pki::ca::root_path(&ca::dir()?);
            // Reported rather than raised: an OS that refuses the keychain
            // has not broken anything jiyu can fix here, and the way to do
            // it by hand is what is left to say (requirements: 縮退と修復).
            print!("{}", ca::report(&ca::register(&root), &root));
        }
        Fix::Agent if !agent_done.get() => {
            crate::choices::record(&[Item::Autostart, Item::StandardPorts], false).await?;
            let home =
                std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
            let opened = install_agent(&home, &jiyu_platform::paths::control_socket()?).await?;
            if opened == Ports::None {
                // install_agent has just written down launchd's own
                // reason, so this is the same sentence the report
                // below carries, not a guess at it (#107).
                println!(
                    "  launchd could not open ports 80 and 443: {}",
                    ports::explanation()
                );
            }
            agent_done.set(true);
        }
        Fix::Agent => {}
        Fix::ShellHook => {
            crate::choices::record(&[Item::ShellHook], false).await?;
            let home =
                std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;
            let missing: Vec<_> = ssr::shells_in_use(&home)
                .into_iter()
                .filter(|s| !ssr::is_installed(&home, *s))
                .collect();
            crate::init::install_shell_hooks(&home, &missing)?;
        }
        Fix::NameResolution => {
            crate::choices::record(&[Item::NameResolution], false).await?;
            let tld = crate::daemon::state::TLD;
            let port = crate::daemon::dns::PORT;
            println!(
                "  writing {} so *.{tld} goes to jiyu's own DNS on 127.0.0.1 port {port}; \
                 sudo will ask for your password.",
                jiyu_platform::resolver::path(tld).display()
            );
            jiyu_platform::resolver::install(tld, port)?;
            // The daemon reads that file once, when it starts, and
            // the one running now started before it existed. So
            // the file alone resolves nothing until the daemon
            // comes back (`jiyu::daemon::dns`).
            if jiyu_platform::service::is_loaded() {
                crate::init::stop()?;
                crate::init::start().await?;
            } else {
                println!("  jiyu's DNS comes up with the daemon; `jiyu daemon start` starts it.");
            }
        }
        Fix::RestartDaemon => {
            crate::init::stop()?;
            crate::init::start().await?;
        }
        Fix::Notifications => {
            crate::choices::record(&[Item::Notifications], false).await?;
            // macOS asks only once; after a "Don't Allow", only
            // System Settings can turn notifications on.
            if notifications::query(true)? == Some(Permission::Denied) {
                println!("  Turn on \"Allow notifications\" for jiyu in the settings that opened.");
                notifications::open_settings()?;
            }
        }
    }
    Ok(())
}

pub fn report(findings: &[Finding]) -> String {
    let mut out = String::new();
    for f in findings {
        let mark = match f.state {
            State::Ok => "✓",
            State::Failing => "✗",
            State::Declined => "-",
            State::Unknown => "?",
        };
        // One line per finding, so the report can be read at a glance.
        // The one finding the user has to apply by hand — the change to
        // make in a project's own config — carries that change under its
        // line, indented like the fix line below (ADR 0014).
        let mut lines = f.detail.lines();
        let _ = writeln!(out, "{mark} {:<16} {}", f.title, lines.next().unwrap_or_default());
        for line in lines {
            let _ = writeln!(out, "  {line}");
        }
        match (f.state, f.fix) {
            (State::Failing, Some(_)) => out.push_str("  fix: jiyu doctor --fix\n"),
            (State::Declined, Some(_)) => {
                out.push_str("  you turned this down in `jiyu init`; `jiyu doctor --fix` turns it on\n");
            }
            _ => {}
        }
    }
    out
}

fn exit_code(findings: &[Finding]) -> ExitCode {
    if findings.iter().any(|f| f.state == State::Failing) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(state: State, fix: Option<Fix>) -> Finding {
        Finding {
            title: "Trust",
            state,
            detail: "detail".into(),
            fix,
        }
    }

    /// The fix that fails used to end `jiyu doctor --fix`, and Trust is the
    /// fourth of the fixes: the shell hook, the resolver file and the
    /// notifications never got their turn on a machine whose keychain
    /// refused — the machine that needs them most, because they are what is
    /// left of jiyu without trust (#186).
    ///
    /// The order here is the order `diagnose` builds, so what this asks is
    /// what a user with a refusing keychain gets.
    #[tokio::test]
    async fn a_fix_that_fails_does_not_take_the_ones_after_it_with_it() {
        let findings = [
            Finding {
                title: "Trust",
                state: State::Failing,
                detail: "browsers and curl warn about jiyu's certificates".into(),
                fix: Some(Fix::Trust),
            },
            finding(State::Failing, Some(Fix::ShellHook)),
            finding(State::Failing, Some(Fix::NameResolution)),
            finding(State::Failing, Some(Fix::Notifications)),
            // Turned down in `jiyu init`, so it is not turned on without an
            // explicit yes, which an unattended run does not give.
            finding(State::Declined, Some(Fix::RestartDaemon)),
        ];
        let tried = std::cell::RefCell::new(Vec::new());
        let ask = Asker { assume_yes: true };
        apply_all(&findings, &ask, |what| {
            tried.borrow_mut().push(what);
            async move {
                if what == Fix::Trust {
                    anyhow::bail!("`sudo security add-trusted-cert` did not succeed (exit status: 1)");
                }
                Ok(())
            }
        })
        .await
        .expect("the run itself does not fail");
        assert_eq!(
            tried.into_inner(),
            [
                Fix::Trust,
                Fix::ShellHook,
                Fix::NameResolution,
                Fix::Notifications
            ]
        );
    }

    #[test]
    fn failing_items_point_at_the_fix() {
        let out = report(&[finding(State::Failing, Some(Fix::Trust))]);
        assert!(out.starts_with("✗ Trust"));
        assert!(out.contains("fix: jiyu doctor --fix"));
        assert_eq!(exit_code(&[finding(State::Failing, None)]), ExitCode::FAILURE);
    }

    #[test]
    fn declined_items_are_shown_as_a_choice_and_do_not_fail() {
        let findings = [finding(State::Declined, Some(Fix::Trust))];
        let out = report(&findings);
        assert!(out.starts_with("- Trust"));
        assert!(out.contains("you turned this down"));
        assert!(!out.contains("fix:"));
        assert_eq!(exit_code(&findings), ExitCode::SUCCESS);
    }

    /// The change to make in a project's own config is a diff, and jiyu
    /// cannot apply it, so the report shows it under the line rather than
    /// sending the user somewhere else for it (ADR 0014).
    #[test]
    fn a_finding_that_needs_more_than_a_line_keeps_the_rest_under_it() {
        let out = report(&[Finding {
            title: "Host check",
            state: State::Failing,
            detail: "Vite's host check turned it away:\n-  allowedHosts: [...],\n+  allowedHosts: [..., '.localhost'],".into(),
            fix: None,
        }]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "✗ Host check       Vite's host check turned it away:");
        assert_eq!(lines[1], "  -  allowedHosts: [...],");
        assert_eq!(lines[2], "  +  allowedHosts: [..., '.localhost'],");
    }

    #[test]
    fn this_machine_resolves_localhost_names_to_loopback() {
        // macOS 26 and later, systemd-resolved, and glibc with nss-myhostname do this.
        if cfg!(target_os = "macos") {
            assert_eq!(checks::name_resolution(false).state, State::Ok);
        }
    }
}
