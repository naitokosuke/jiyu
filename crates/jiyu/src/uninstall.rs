//! `jiyu uninstall`: takes back what `jiyu init` put on this machine.
//!
//!
//! The user's settings are kept unless they ask for them to go: they are
//! theirs, and reinstalling with them in place is the common case.
#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::Context;
use jiyu_core::tld::Tld;
use jiyu_platform::service;
use jiyu_platform::{resolver, trust};

use crate::init::Asker;
use crate::{ca, client, ssr};

const STOP_TIMEOUT: Duration = Duration::from_secs(5);

const STOP_POLL: Duration = Duration::from_millis(50);

pub async fn uninstall(assume_yes: bool) -> anyhow::Result<ExitCode> {
    let ask = Asker::new(assume_yes);
    println!("jiyu uninstall takes back what jiyu init set up. Each step asks first.\n");
    let home = crate::home()?;

    let mut failed = false;
    agent_step(&ask, &home, &mut failed).await?;
    ca_step(&ask, &mut failed)?;
    resolver_step(&ask, &mut failed)?;
    if let Err(err) = crate::hosts::remove_step(&ask, &jiyu_platform::hosts::HostsFile::system()) {
        failed = true;
        println!(
            "! Removing them failed: {err:#}\n  Deleting the lines that end in `{}` from {} does \
             the same by hand.",
            jiyu_platform::hosts::MARK,
            jiyu_platform::hosts::PATH
        );
    }
    hooks_step(&ask, &home, &mut failed)?;
    let files_gone = files_step(&ask)?;
    settings_step(&ask)?;

    if files_gone {
        println!("\n{}", open_shells_note());
    }
    println!("\n{}", ending(failed));
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn ending(failed: bool) -> &'static str {
    if failed {
        "Not everything was taken back: the lines marked ! above say what is left and how to \
         remove it by hand. The jiyu binary itself is where you put it; remove it as you \
         installed it."
    } else {
        "Done. The jiyu binary itself is where you put it; remove it as you installed it."
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Daemon {
    at_login: bool,
    by_hand: bool,
    pid: Option<u32>,
}

async fn agent_step(ask: &Asker, home: &Path, failed: &mut bool) -> anyhow::Result<()> {
    let plist = service::definition_path(home);
    let loaded = service::is_loaded();
    // launchd knows nothing about a daemon started by hand, so the control
    // socket is asked too. Without this, uninstall said "nothing to remove"
    // while jiyu kept serving (#173). A socket path this machine could
    // never bind is one no daemon of jiyu's ever answered, and the rest of
    // the uninstall still has things to take back.
    let socket = jiyu_platform::paths::control_socket().ok();
    let answering = match &socket {
        Some(socket) => client::status(socket).await.ok(),
        None => None,
    };
    let found = Daemon {
        at_login: plist.exists() || loaded,
        by_hand: answering.is_some() && !loaded,
        pid: answering.filter(|_| !loaded).and_then(|status| status.pid),
    };
    let Some(question) = agent_question(found) else {
        println!("- jiyu is not running and does not start at login; nothing to remove.");
        return Ok(());
    };
    if !ask.yes(&question)? {
        println!("{}", agent_kept(found));
        return Ok(());
    }
    if found.at_login {
        if loaded && let Some(err) = self::failed(service::bootout(), service::is_loaded) {
            println!("! Stopping the {} job failed: {err}", service::MANAGER);
        }
        // The one-shot job that loads the agent again for the daemon
        // (`crate::daemon::retake`) has run and exited, and launchd holds it
        // until the next login. Its plist goes with the rest of jiyu's files.
        if service::reload_is_loaded()
            && let Some(err) = self::failed(service::bootout_reload(), service::reload_is_loaded)
        {
            println!("! Removing jiyu's reload job from launchd failed: {err}");
        }
        if let Err(err) = service::unregister().unwrap_or_else(|err| Err(err.to_string())) {
            println!("! Taking jiyu out of the services that start at login failed: {err}");
        }
        if plist.exists() {
            fs::remove_file(&plist).with_context(|| format!("removing {}", plist.display()))?;
        }
        #[cfg(target_os = "linux")]
        remove_daemon_copy()?;
        println!("✓ jiyu no longer starts at login.");
    }
    if found.at_login && (service::is_loaded() || service::reload_is_loaded()) {
        *failed = true;
    }
    // `by_hand` is only set when the socket answered, so there is one here.
    if let Some(socket) = socket.filter(|_| found.by_hand)
        && !stop_by_hand(&socket, found.pid).await
    {
        *failed = true;
    }
    Ok(())
}

fn failed(done: std::io::Result<Result<(), String>>, still_loaded: impl FnOnce() -> bool) -> Option<String> {
    match done {
        Ok(Ok(())) => None,
        Ok(Err(refused)) => still_loaded().then_some(refused),
        Err(err) => Some(err.to_string()),
    }
}

#[cfg(target_os = "linux")]
fn remove_daemon_copy() -> anyhow::Result<()> {
    if let Err(err) = jiyu_platform::systemd::forget().unwrap_or_else(|err| Err(err.to_string())) {
        println!("! systemd could not reload its units: {err}");
    }
    let copy = jiyu_platform::systemd::binary_path(&jiyu_platform::paths::data_dir()?);
    if jiyu_platform::systemd::remove_binary(&copy).with_context(|| format!("removing {}", copy.display()))? {
        println!(
            "✓ Removed {}, and with it the permission to bind ports 80 and 443.",
            copy.display()
        );
    }
    Ok(())
}

fn agent_question(found: Daemon) -> Option<String> {
    Some(match (found.at_login, found.by_hand) {
        (true, true) => "Stop jiyu, including the daemon you started by hand, \
                         and stop it from starting at login?"
            .to_owned(),
        (true, false) => "Stop jiyu and stop it from starting at login?".to_owned(),
        (false, true) => match found.pid {
            Some(pid) => format!("Stop the jiyu daemon you started by hand (pid {pid})?"),
            None => "Stop the jiyu daemon you started by hand?".to_owned(),
        },
        (false, false) => return None,
    })
}

/// What saying no left behind. Saying "jiyu still starts at login" to
/// someone who never asked for that would be an answer to a question they
/// did not ask.
fn agent_kept(found: Daemon) -> String {
    match (found.at_login, found.by_hand) {
        (true, true) => "- Kept. jiyu still starts at login, and the daemon you started by hand \
                         is still running."
            .to_owned(),
        (true, false) => "- Kept. jiyu still starts at login.".to_owned(),
        _ => "- Kept. The jiyu daemon you started by hand is still running.".to_owned(),
    }
}

/// Stops a daemon launchd cannot be asked for, by signalling the process
/// the control socket named.
///
/// The daemon has no endpoint that stops it, and giving it one would let
/// anything that reaches the socket stop jiyu. `SIGTERM` is the same way in
/// through the same permission check the socket has: the process is this
/// user's own.
async fn stop_by_hand(socket: &Path, pid: Option<u32>) -> bool {
    let Some(pid) = pid else {
        println!(
            "! A jiyu daemon is running but is older than this jiyu and does not say \
             which process it is. Stop it where you started it."
        );
        return false;
    };
    if let Err(err) = service::terminate(pid) {
        println!("! Stopping the jiyu daemon you started by hand (pid {pid}) failed: {err}");
        return false;
    }
    if stopped(socket).await {
        println!("✓ Stopped the jiyu daemon you started by hand (pid {pid}).");
        true
    } else {
        println!("! The jiyu daemon (pid {pid}) was asked to stop and has not; `kill {pid}` asks again.");
        false
    }
}

async fn stopped(socket: &Path) -> bool {
    let deadline = Instant::now() + STOP_TIMEOUT;
    while Instant::now() < deadline {
        if client::status(socket).await.is_err() {
            return true;
        }
        tokio::time::sleep(STOP_POLL).await;
    }
    false
}

/// What to say about the shells that are already open, once jiyu's files
/// are gone.
///
/// The variables that replace a runtime's default CAs point at the bundle
/// `files_step` has just removed, and a shell only re-reads them when it
/// changes directory — which the terminal the user typed `jiyu uninstall`
/// in is not about to do. While one of them names a file that is not
/// there, curl refuses *every* HTTPS request with `(77) error setting
/// certificate verify locations`, jiyu's names or not (#173).
///
/// The hook now puts them back at the next prompt, so for most shells this
/// is only the reassurance that it did. It is still said, because a shell
/// that sourced an older hook, one started with `jiyu run`, or a long-lived
/// process that inherited the variables gets no prompt at all.
fn open_shells_note() -> String {
    let named = ssr::REPLACING.join(", ");
    let arguments = ssr::REPLACING.join(" ");
    format!(
        "Shells that are open still have {named} pointing at the bundle just removed, \
         and HTTPS fails in them while they do.\n  \
         jiyu's hook puts them back at the next prompt; where there is no prompt to come, \
         `unset {arguments}` or a new shell does the same."
    )
}

fn ca_step(ask: &Asker, failed: &mut bool) -> anyhow::Result<()> {
    // What the keychain holds decides, not what is left on disk: removing
    // jiyu's files first, or saying no to this step once, must not leave a
    // trusted certificate behind that nothing mentions again.
    let installed = match trust::installed(jiyu_pki::ca::ROOT_NAME) {
        Ok(installed) => installed,
        Err(err) => {
            println!("{}", ca::removal_failed(&err));
            return Ok(());
        }
    };
    if installed.is_empty() {
        println!("- No trust store holds jiyu's root CA; nothing to untrust.");
        return Ok(());
    }
    let how_many = match installed.len() {
        1 => "jiyu's root CA".to_owned(),
        n => format!("{n} jiyu root CAs (older ones from before it was re-made)"),
    };
    if !ask.yes(&format!(
        "Stop trusting {how_many} and take them out of the System keychain? \
         sudo will ask for your password."
    ))? {
        println!("- Kept. The System keychain still trusts jiyu's CA.");
        return Ok(());
    }
    match trust::unregister(jiyu_pki::ca::ROOT_NAME) {
        Ok(()) => println!("✓ jiyu's root CA is out of the System keychain."),
        Err(err) => {
            *failed = true;
            println!("{}", ca::removal_failed(&err));
        }
    }
    Ok(())
}

fn resolver_step(ask: &Asker, failed: &mut bool) -> anyhow::Result<()> {
    let ours = |tld: Tld| resolver::points_at(tld.as_str(), crate::daemon::dns::PORT);
    take_resolver_files(ask, failed, ours, |tld| resolver::remove(tld.as_str()))
}

fn take_resolver_files<E: std::fmt::Display>(
    ask: &Asker,
    failed: &mut bool,
    ours: impl Fn(Tld) -> bool,
    mut remove: impl FnMut(Tld) -> Result<(), E>,
) -> anyhow::Result<()> {
    let found: Vec<Tld> = Tld::ALL.into_iter().filter(|tld| ours(*tld)).collect();
    if found.is_empty() {
        println!("- No resolver file of jiyu's; nothing to remove.");
    }
    for tld in found {
        let file = resolver::path(tld.as_str());
        if !ask.yes(&format!(
            "Remove {}, so *.{tld} stops being sent to jiyu's DNS? sudo will ask for your password.",
            file.display()
        ))? {
            println!(
                "- Kept. *.{tld} is still sent to jiyu's DNS, which answers again \
                 the next time a jiyu daemon runs."
            );
            continue;
        }
        match remove(tld) {
            Ok(()) => println!("✓ Removed {}.", file.display()),
            Err(err) => {
                *failed = true;
                println!(
                    "! Removing it failed: {err}\n  `sudo rm {}` does the same by hand.",
                    file.display()
                );
            }
        }
    }
    Ok(())
}

fn hooks_step(ask: &Asker, home: &Path, failed: &mut bool) -> anyhow::Result<()> {
    let installed: Vec<ssr::Shell> = ssr::Shell::ALL
        .into_iter()
        .filter(|shell| ssr::is_installed(home, *shell))
        .collect();
    if installed.is_empty() {
        println!("- No shell startup file has jiyu's line; nothing to remove.");
        return Ok(());
    }
    let names: Vec<&str> = installed.iter().map(|s| s.name()).collect();
    if !ask.yes(&format!(
        "Take jiyu's line out of {}'s startup file?",
        names.join(", ")
    ))? {
        println!("- Kept. SSR runtimes started from those shells still trust jiyu's CA.");
        return Ok(());
    }
    take_lines_out(home, installed, failed)
}

fn take_lines_out(home: &Path, shells: Vec<ssr::Shell>, failed: &mut bool) -> anyhow::Result<()> {
    for shell in shells {
        match ssr::uninstall(home, shell)? {
            ssr::Removed::Removed(path) => println!("✓ Removed jiyu's line from {}.", path.display()),
            ssr::Removed::NotThere => {}
            ssr::Removed::Managed { path, target } => {
                *failed = true;
                println!(
                    "! {} is managed by another tool ({}); remove jiyu's line from its source.",
                    path.display(),
                    target.display()
                );
            }
        }
    }
    Ok(())
}

/// Removes the directories jiyu writes to: the CA, the app bundle, the CA
/// bundle for SSR, the log, the URLs kept for stopped servers, the
/// approvals of project configs, and the profile and the CA of the browser
/// `jiyu browser` starts.
///
/// Returns whether anything went, because the CA bundle is among it and
/// the shells that are open are still pointing at it ([`open_shells_note`]).
fn files_step(ask: &Asker) -> anyhow::Result<bool> {
    let dirs: Vec<std::path::PathBuf> = [
        jiyu_platform::paths::data_dir()?,
        jiyu_platform::paths::state_dir()?,
    ]
    .into_iter()
    .filter(|dir| dir.exists())
    .collect();
    if dirs.is_empty() {
        println!("- jiyu's files are already gone.");
        return Ok(false);
    }
    let shown: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    let browser_open = jiyu_platform::browser::profile_in_use(&crate::browser::profile_dir()?);
    if !ask.yes(&files_question(&shown, browser_open))? {
        println!("- Kept.");
        return Ok(false);
    }
    for dir in dirs {
        fs::remove_dir_all(&dir).map_err(|err| anyhow::anyhow!("removing {}: {err}", dir.display()))?;
        println!("✓ Removed {}.", dir.display());
    }
    Ok(true)
}

fn files_question(dirs: &[String], browser_open: bool) -> String {
    let mut question = format!(
        "Remove jiyu's files ({})? This takes the CA, the URLs kept for stopped servers, the \
         approvals of project configs, and the profile of the browser `jiyu browser` starts \
         with it.",
        dirs.join(", ")
    );
    if browser_open {
        question.push_str(" That browser is still open; quit it first, or it writes its profile back.");
    }
    question
}

/// The settings are the user's own, so this one defaults to keeping them.
fn settings_step(ask: &Asker) -> anyhow::Result<()> {
    let dir = crate::config::dir()?;
    if crate::config::locate(&dir).path.is_none() {
        return Ok(());
    }
    if !ask.explicit_yes(&format!("Remove your settings in {} too?", dir.display()))? {
        println!("- Kept your settings in {}.", dir.display());
        return Ok(());
    }
    fs::remove_dir_all(&dir).map_err(|err| anyhow::anyhow!("removing {}: {err}", dir.display()))?;
    println!("✓ Removed {}.", dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_resolver_file_of_jiyus_is_taken_away_whatever_the_tld_in_effect() {
        let ask = Asker { assume_yes: true };
        let run = |ours: &[&str], refuse: &str| {
            let (mut failed, mut asked) = (false, Vec::new());
            let remove = |tld: Tld| {
                asked.push(tld.as_str());
                if tld.as_str() == refuse { Err("no") } else { Ok(()) }
            };
            take_resolver_files(&ask, &mut failed, |tld| ours.contains(&tld.as_str()), remove).unwrap();
            (asked, failed)
        };
        assert_eq!(run(&[], ""), (vec![], false));
        assert_eq!(run(&["test"], ""), (vec!["test"], false));
        assert_eq!(
            run(&["localhost", "test", "internal"], "localhost"),
            (vec!["localhost", "test", "internal"], true)
        );
    }

    #[test]
    fn a_startup_file_another_tool_manages_is_a_step_left_undone() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let line = format!("echo kept\n. ~/.jiyu/hook {}\n", ssr::MARKER);
        let managed = elsewhere.path().join("bashrc");
        fs::write(&managed, &line).unwrap();
        std::os::unix::fs::symlink(&managed, home.path().join(".bashrc")).unwrap();
        let mut failed = false;
        take_lines_out(home.path(), vec![ssr::Shell::Bash], &mut failed).unwrap();
        assert!(failed);
        assert_eq!(fs::read_to_string(&managed).unwrap(), line);

        fs::remove_file(home.path().join(".bashrc")).unwrap();
        fs::write(home.path().join(".bashrc"), &line).unwrap();
        let mut failed = false;
        take_lines_out(home.path(), vec![ssr::Shell::Bash], &mut failed).unwrap();
        assert!(!failed);
        assert_eq!(
            fs::read_to_string(home.path().join(".bashrc")).unwrap(),
            "echo kept\n"
        );
    }

    #[tokio::test]
    async fn a_daemon_that_does_not_say_which_process_it_is_is_not_stopped() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!stop_by_hand(&dir.path().join("jiyu.sock"), None).await);
    }

    #[test]
    fn the_last_line_says_whether_everything_was_taken_back() {
        assert!(ending(false).starts_with("Done."));
        let left = ending(true);
        assert!(!left.contains("Done."), "{left}");
        assert!(left.contains("marked !"), "{left}");
    }

    #[test]
    fn launchctl_refusing_is_a_failure_as_much_as_launchctl_not_running() {
        assert_eq!(failed(Ok(Ok(())), || true), None);
        assert_eq!(
            failed(
                Ok(Err("Boot-out failed: 5: Input/output error".to_owned())),
                || true
            )
            .as_deref(),
            Some("Boot-out failed: 5: Input/output error")
        );
        let not_run = std::io::Error::new(std::io::ErrorKind::NotFound, "running /bin/launchctl: not found");
        assert_eq!(
            failed(Err(not_run), || true).as_deref(),
            Some("running /bin/launchctl: not found")
        );
    }

    #[test]
    fn a_job_launchd_finished_removing_on_its_own_is_not_a_failure() {
        assert_eq!(
            failed(Ok(Err("Boot-out failed: 3: No such process".to_owned())), || {
                false
            }),
            None
        );
    }

    #[test]
    fn a_daemon_started_by_hand_is_offered_by_its_pid() {
        let found = Daemon {
            at_login: false,
            by_hand: true,
            pid: Some(4210),
        };
        assert_eq!(
            agent_question(found).unwrap(),
            "Stop the jiyu daemon you started by hand (pid 4210)?"
        );
        assert!(agent_kept(found).contains("still running"));
    }

    #[test]
    fn a_daemon_that_does_not_say_which_process_it_is_is_still_offered() {
        let found = Daemon {
            at_login: false,
            by_hand: true,
            pid: None,
        };
        assert_eq!(
            agent_question(found).unwrap(),
            "Stop the jiyu daemon you started by hand?"
        );
    }

    #[test]
    fn a_daemon_by_hand_and_one_at_login_are_both_named() {
        let found = Daemon {
            at_login: true,
            by_hand: true,
            pid: Some(4210),
        };
        let question = agent_question(found).unwrap();
        assert!(question.contains("by hand"), "{question}");
        assert!(question.contains("starting at login"), "{question}");
        let kept = agent_kept(found);
        assert!(kept.contains("starts at login"), "{kept}");
        assert!(kept.contains("still running"), "{kept}");
    }

    #[test]
    fn a_launchd_job_alone_is_asked_about_as_it_was() {
        let found = Daemon {
            at_login: true,
            by_hand: false,
            pid: None,
        };
        assert_eq!(
            agent_question(found).unwrap(),
            "Stop jiyu and stop it from starting at login?"
        );
        assert_eq!(agent_kept(found), "- Kept. jiyu still starts at login.");
    }

    #[test]
    fn the_browsers_profile_goes_with_the_files_and_an_open_one_is_named() {
        let data = jiyu_platform::paths::data_dir().unwrap();
        assert!(
            crate::browser::profile_dir().unwrap().starts_with(&data),
            "the profile is in what this step removes"
        );
        let dirs = [data.display().to_string()];
        let closed = files_question(&dirs, false);
        assert!(
            closed.contains("the profile of the browser `jiyu browser` starts"),
            "{closed}"
        );
        assert!(!closed.contains("still open"), "{closed}");
        let open = files_question(&dirs, true);
        assert!(
            open.contains("That browser is still open; quit it first"),
            "{open}"
        );
    }

    #[test]
    fn nothing_running_and_nothing_registered_is_asked_nothing() {
        assert_eq!(agent_question(Daemon::default()), None);
    }

    #[test]
    fn the_note_names_every_variable_and_a_command_that_clears_them() {
        let note = open_shells_note();
        for name in ssr::REPLACING {
            assert!(note.contains(name), "{name} is not in {note}");
        }
        assert!(
            note.contains(&format!("`unset {}`", ssr::REPLACING.join(" "))),
            "{note}"
        );
    }
}
