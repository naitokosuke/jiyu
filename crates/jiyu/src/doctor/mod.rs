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

#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub title: &'static str,
    pub state: State,
    pub detail: String,
    pub fix: Option<Fix>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Ok,
    Failing,
    Declined,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    Trust,
    Agent,
    Notifications,
    ShellHook,
    /// Write the resolver file that sends jiyu's TLD to its own DNS, and
    /// restart the daemon so that the DNS is there to answer (ADR 0003).
    NameResolution,
    /// Make a CA for the configured TLD in place of the one in effect, take
    /// away the resolver file of the old one, and restart the daemon onto
    /// the new one (ADR 0032).
    Tld(crate::tld::Tld),
    /// Stop the daemon and start it again. `jiyu daemon start` builds
    /// jiyu.app again from the binary that is asking when it holds another
    /// one, so this does move the daemon onto the new jiyu (ADR 0019).
    RestartDaemon,
    /// Open the settings where macOS lets jiyu use the local network. Only
    /// the user can turn it on there.
    LocalNetwork,
}

pub async fn run(fix: bool, assume_yes: bool, json: bool) -> anyhow::Result<ExitCode> {
    if json {
        let findings = diagnose(false).await?;
        println!("{}", serde_json::to_string_pretty(&report_json(&findings))?);
        return Ok(exit_code(&findings));
    }
    let before = !fix && before_init().await;
    let findings = diagnose(!before).await?;
    if before {
        print!("{}", report_before_init(&findings));
        return Ok(exit_code(&findings));
    }

    if fix {
        let ask = Asker::new(assume_yes);
        let agent_done = Cell::new(false);
        apply_all(&findings, &ask, |what| apply(what, &agent_done)).await?;
        println!();
        let after = diagnose(true).await?;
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
            ask.explicit_yes(&format!("{question} You turned this down."))?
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

async fn apply(what: Fix, agent_done: &Cell<bool>) -> anyhow::Result<()> {
    match what {
        Fix::Trust => {
            crate::choices::record(&[Item::Trust], false).await?;
            let dir = ca::dir()?;
            let root = jiyu_pki::ca::root_path(&dir);
            // Reported rather than raised: an OS that refuses the keychain
            // has not broken anything jiyu can fix here, and the way to do
            // it by hand is what is left to say (requirements: 縮退と修復).
            print!(
                "{}",
                ca::report(&checked_and_registered(&dir, crate::tld::current(), &root), &root)
            );
        }
        Fix::Agent if !agent_done.get() => {
            if running().await == Running::ByHand {
                agent_done.set(true);
                anyhow::bail!(
                    "the daemon running now was started with `jiyu daemon run`, and {} cannot \
                     start one beside it; stop it with Ctrl-C where it runs, then run `jiyu doctor --fix` again",
                    jiyu_platform::service::MANAGER
                );
            }
            crate::choices::record(&[Item::Autostart, Item::StandardPorts], false).await?;
            let home = crate::home()?;
            let opened = install_agent(&home, &jiyu_platform::paths::control_socket()?).await?;
            if opened == Ports::None && cfg!(target_os = "macos") {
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
            let home = crate::home()?;
            let missing: Vec<_> = ssr::shells_in_use(&home)
                .into_iter()
                .filter(|s| !ssr::is_installed(&home, *s))
                .collect();
            crate::init::install_shell_hooks(&home, &missing)?;
        }
        Fix::NameResolution => {
            crate::choices::record(&[Item::NameResolution], false).await?;
            // The configured one, which the check was made for.
            let tld = crate::tld::configured();
            let port = crate::daemon::dns::PORT;
            jiyu_platform::resolver::may_write(tld.as_str(), port)?;
            println!(
                "  writing {} so *.{tld} goes to jiyu's own DNS on 127.0.0.1 port {port}; \
                 sudo will ask for your password.",
                jiyu_platform::resolver::path(tld.as_str()).display()
            );
            jiyu_platform::resolver::install(tld.as_str(), port)?;
            // The daemon reads that file once, when it starts, and
            // the one running now started before it existed. So
            // the file alone resolves nothing until the daemon
            // comes back (`jiyu::daemon::dns`).
            restart_daemon("jiyu's DNS comes up with the daemon").await?;
        }
        Fix::Tld(tld) => {
            switch_tld(tld)?;
            restart_daemon("the daemon uses the new TLD once it starts").await?;
        }
        Fix::RestartDaemon => {
            let _ = crate::init::stop()?;
            let _ = crate::init::start().await?;
        }
        Fix::LocalNetwork => {
            println!(
                "  Turn on jiyu under Local Network in the settings that opened; jiyu announces \
                 the names again by itself within seconds."
            );
            jiyu_platform::desktop::open(jiyu_platform::mdns::PERMISSION_SETTINGS_URL)?;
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

fn checked_and_registered(
    dir: &std::path::Path,
    tld: crate::tld::Tld,
    root: &std::path::Path,
) -> ca::Trusted {
    match ca::checked(dir, tld) {
        Ok(checked) => {
            println!("  jiyu's root CA can only vouch for {}.", checked.scope().said());
            ca::register(&checked, root)
        }
        Err(rejected) => rejected,
    }
}

async fn restart_daemon(otherwise: &str) -> anyhow::Result<()> {
    match running().await {
        Running::AtLogin => {
            let _ = crate::init::stop()?;
            let _ = crate::init::start().await?;
        }
        Running::ByHand => {
            println!("  {otherwise}; stop the one `jiyu daemon run` started with Ctrl-C and start it again.");
        }
        Running::No => println!("  {otherwise}; `jiyu daemon start` starts it."),
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Running {
    AtLogin,
    ByHand,
    No,
}

async fn running() -> Running {
    let loaded = jiyu_platform::service::is_loaded();
    let answering = !loaded
        && match jiyu_platform::paths::control_socket() {
            Ok(socket) => crate::client::status(&socket).await.is_ok(),
            Err(_) => false,
        };
    running_from(loaded, answering)
}

fn running_from(loaded: bool, answering: bool) -> Running {
    match (loaded, answering) {
        (true, _) => Running::AtLogin,
        (false, true) => Running::ByHand,
        (false, false) => Running::No,
    }
}

/// The new CA is trusted unless the user chose an untrusted one, and the
/// resolver file of the old TLD goes, since jiyu's DNS stops answering for
/// it (ADR 0032).
fn switch_tld(tld: crate::tld::Tld) -> anyhow::Result<()> {
    let dir = ca::dir()?;
    let old = crate::tld::in_effect(tld, &dir);
    let trusts =
        crate::config::registers_trust() && !crate::choices::Choices::load()?.declined.contains(&Item::Trust);
    println!(
        "  making a CA that vouches for .{tld} in place of the one for .{old}{}",
        if trusts {
            "; trusting it needs sudo, which will ask for your password"
        } else {
            ", left untrusted as you chose"
        }
    );
    ca::replace(&dir, tld, trusts)?;
    if trusts {
        let root = jiyu_pki::ca::root_path(&dir);
        print!("{}", ca::report(&checked_and_registered(&dir, tld, &root), &root));
    }
    let port = crate::daemon::dns::PORT;
    if jiyu_platform::resolver::points_at(old.as_str(), port) {
        println!(
            "  removing {}, which sent *.{old} to jiyu's DNS; sudo will ask for your password.",
            jiyu_platform::resolver::path(old.as_str()).display()
        );
        jiyu_platform::resolver::remove(old.as_str())?;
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
            (State::Failing, Some(_)) => {
                let _ = writeln!(out, "  fix: {FIX_COMMAND}");
            }
            (State::Declined, Some(_)) => {
                out.push_str("  you turned this down; `jiyu doctor --fix` turns it on\n");
            }
            _ => {}
        }
    }
    out
}

const FIX_COMMAND: &str = "jiyu doctor --fix";

#[derive(Debug, serde::Serialize)]
pub struct JsonReport<'a> {
    findings: Vec<JsonFinding<'a>>,
}

#[derive(Debug, serde::Serialize)]
struct JsonFinding<'a> {
    title: &'a str,
    state: &'static str,
    detail: &'a str,
    fix: Option<&'static str>,
}

pub fn report_json(findings: &[Finding]) -> JsonReport<'_> {
    let findings = findings
        .iter()
        .map(|f| JsonFinding {
            title: f.title,
            state: match f.state {
                State::Ok => "ok",
                State::Failing => "broken",
                State::Declined => "declined",
                State::Unknown => "unknown",
            },
            detail: &f.detail,
            fix: match (f.state, f.fix) {
                (State::Failing | State::Declined, Some(_)) => Some(FIX_COMMAND),
                _ => None,
            },
        })
        .collect();
    JsonReport { findings }
}

async fn before_init() -> bool {
    let answers = match jiyu_platform::paths::control_socket() {
        Ok(socket) => crate::client::status(&socket).await.is_ok(),
        Err(_) => false,
    };
    !answers && crate::silence::never_set_up()
}

fn report_before_init(findings: &[Finding]) -> String {
    let mut out = format!("{}\n\n", crate::silence::NOT_SET_UP);
    for f in findings {
        let mark = match f.state {
            State::Ok => "✓",
            State::Failing | State::Unknown => "·",
            State::Declined => "-",
        };
        let first = f.detail.lines().next().unwrap_or_default();
        let _ = writeln!(out, "{mark} {:<16} {first}", f.title);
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

    #[test]
    fn the_json_report_keeps_each_lines_title_state_detail_and_fix() {
        let findings = [
            Finding {
                title: "Daemon",
                state: State::Ok,
                detail: "running, started at login (jiyu 0.1.0)".into(),
                fix: None,
            },
            Finding {
                title: "Trust",
                state: State::Failing,
                detail: "browsers and curl warn about jiyu's certificates".into(),
                fix: Some(Fix::Trust),
            },
            Finding {
                title: "Notifications",
                state: State::Declined,
                detail: "turned off in jiyu init".into(),
                fix: Some(Fix::Notifications),
            },
            Finding {
                title: "Standard ports",
                state: State::Unknown,
                detail: "unknown: the running daemon is older than this jiyu".into(),
                fix: Some(Fix::RestartDaemon),
            },
            Finding {
                title: "Host check",
                state: State::Failing,
                detail: "Vite turned https://main.shop.localhost away\n+ allowedHosts: ['.localhost']".into(),
                fix: None,
            },
        ];
        assert_eq!(
            serde_json::to_value(report_json(&findings)).unwrap(),
            serde_json::json!({
                "findings": [
                    {
                        "title": "Daemon",
                        "state": "ok",
                        "detail": "running, started at login (jiyu 0.1.0)",
                        "fix": null,
                    },
                    {
                        "title": "Trust",
                        "state": "broken",
                        "detail": "browsers and curl warn about jiyu's certificates",
                        "fix": "jiyu doctor --fix",
                    },
                    {
                        "title": "Notifications",
                        "state": "declined",
                        "detail": "turned off in jiyu init",
                        "fix": "jiyu doctor --fix",
                    },
                    {
                        "title": "Standard ports",
                        "state": "unknown",
                        "detail": "unknown: the running daemon is older than this jiyu",
                        "fix": null,
                    },
                    {
                        "title": "Host check",
                        "state": "broken",
                        "detail": "Vite turned https://main.shop.localhost away\n+ allowedHosts: ['.localhost']",
                        "fix": null,
                    },
                ]
            })
        );
    }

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

    #[tokio::test]
    async fn only_failing_or_declined_findings_with_a_fix_are_offered_one() {
        let findings = [
            finding(State::Ok, Some(Fix::Trust)),
            finding(State::Unknown, Some(Fix::RestartDaemon)),
            finding(State::Failing, None),
            finding(State::Declined, None),
        ];
        let tried = std::cell::RefCell::new(Vec::new());
        apply_all(&findings, &Asker { assume_yes: true }, |what| {
            tried.borrow_mut().push(what);
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert!(tried.into_inner().is_empty());
    }

    #[test]
    fn working_and_unknown_items_are_marked_and_offered_nothing() {
        let findings = [
            finding(State::Ok, None),
            finding(State::Unknown, Some(Fix::RestartDaemon)),
        ];
        let out = report(&findings);
        assert_eq!(out, "✓ Trust            detail\n? Trust            detail\n");
        assert_eq!(exit_code(&findings), ExitCode::SUCCESS);
    }

    #[test]
    fn only_a_daemon_launchd_holds_is_restarted() {
        assert_eq!(running_from(true, false), Running::AtLogin);
        assert_eq!(running_from(true, true), Running::AtLogin);
        assert_eq!(running_from(false, true), Running::ByHand);
        assert_eq!(running_from(false, false), Running::No);
    }

    #[tokio::test]
    async fn an_unknown_finding_is_never_offered_a_fix() {
        let findings = [
            finding(State::Unknown, Some(Fix::RestartDaemon)),
            finding(State::Ok, Some(Fix::RestartDaemon)),
            finding(State::Failing, Some(Fix::RestartDaemon)),
        ];
        let tried = std::cell::RefCell::new(Vec::new());
        let ask = Asker { assume_yes: true };
        apply_all(&findings, &ask, |what| {
            tried.borrow_mut().push(what);
            async { Ok(()) }
        })
        .await
        .expect("the run itself does not fail");
        assert_eq!(tried.into_inner(), [Fix::RestartDaemon]);
    }

    #[test]
    fn failing_items_point_at_the_fix() {
        let out = report(&[finding(State::Failing, Some(Fix::Trust))]);
        assert!(out.starts_with("✗ Trust"));
        assert!(out.contains("fix: jiyu doctor --fix"));
        assert_eq!(exit_code(&[finding(State::Failing, None)]), ExitCode::FAILURE);
    }

    #[test]
    fn a_machine_never_set_up_is_sent_to_init_without_the_steps_by_hand() {
        let findings = [Finding {
            title: "Trust",
            state: State::Failing,
            detail: "browsers and curl warn about jiyu's certificates\n  /usr/bin/sudo /usr/bin/security add-trusted-cert".into(),
            fix: Some(Fix::Trust),
        }];
        let out = report_before_init(&findings);
        assert!(
            out.lines()
                .next()
                .is_some_and(|line| line.contains("`jiyu init`")),
            "{out}"
        );
        assert!(out.contains("browsers and curl warn"), "{out}");
        assert!(!out.contains("add-trusted-cert"), "{out}");
        assert!(!out.contains("doctor --fix"), "{out}");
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
            assert_eq!(
                checks::name_resolution(crate::tld::Tld::LOCALHOST, false, None).state,
                State::Ok
            );
        }
    }
}
