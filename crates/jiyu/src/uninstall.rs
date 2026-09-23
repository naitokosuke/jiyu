//! `jiyu uninstall`: takes back what `jiyu init` put on this machine.
//!
//! The steps mirror `jiyu init` and run in the reverse order, each asking
//! first. Anything already gone is reported as nothing to remove, so an
//! uninstall after a half-finished install still gets to the end.
//!
//! The user's settings are kept unless they ask for them to go: they are
//! theirs, and reinstalling with them in place is the common case.
#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use jiyu_platform::service;
use jiyu_platform::trust;

use crate::init::Asker;
use crate::{ca, client, ssr};

/// How long a daemon that was asked to stop is given. It closes its
/// listeners and removes its control socket on SIGTERM: on this Mac a
/// foreground daemon's socket was gone within the first 50ms poll. Five
/// seconds leaves room for one finishing a request.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the control socket is asked whether the daemon has gone.
const STOP_POLL: Duration = Duration::from_millis(50);

pub async fn uninstall(assume_yes: bool) -> anyhow::Result<ExitCode> {
    let ask = Asker::new(assume_yes);
    println!("jiyu uninstall takes back what jiyu init set up. Each step asks first.\n");
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;

    // The daemon goes first, before `files_step` removes the CA it is
    // issuing certificates from and the URLs it is serving.
    agent_step(&ask, &home).await?;
    ca_step(&ask)?;
    resolver_step(&ask)?;
    hooks_step(&ask, &home)?;
    let files_gone = files_step(&ask)?;
    settings_step(&ask)?;

    if files_gone {
        println!("\n{}", open_shells_note());
    }
    println!("\nDone. The jiyu binary itself is where you put it; remove it as you installed it.");
    Ok(ExitCode::SUCCESS)
}

/// What is left of the daemon: what launchd holds, and what answers the
/// control socket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Daemon {
    /// launchd has jiyu's job, or its plist is waiting for the next login.
    at_login: bool,
    /// A daemon answers the control socket while launchd holds no job of
    /// jiyu's, which means the user started it themselves with `jiyu daemon
    /// run` — the way `jiyu init` offers to whoever turns down autostart.
    by_hand: bool,
    /// Which process that daemon is. A daemon older than the field jiyu
    /// reports it in leaves this empty, and then it can only be named.
    pid: Option<u32>,
}

/// Stops the daemon — launchd's, or one the user started by hand — and
/// takes the `LaunchAgent` away, so nothing starts at the next login.
async fn agent_step(ask: &Asker, home: &Path) -> anyhow::Result<()> {
    let plist = service::plist_path(home);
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
        if loaded && let Err(err) = service::bootout() {
            println!("! Stopping the launchd job failed: {err}");
        }
        // The one-shot job that loads the agent again for the daemon
        // (`crate::daemon::retake`) has run and exited, and launchd holds it
        // until the next login. Its plist goes with the rest of jiyu's files.
        if service::reload_is_loaded()
            && let Err(err) = service::bootout_reload()
        {
            println!("! Removing jiyu's reload job from launchd failed: {err}");
        }
        if plist.exists() {
            fs::remove_file(&plist)?;
        }
        println!("✓ jiyu no longer starts at login.");
    }
    // `by_hand` is only set when the socket answered, so there is one here.
    if let Some(socket) = socket.filter(|_| found.by_hand) {
        stop_by_hand(&socket, found.pid).await;
    }
    Ok(())
}

/// What to ask for what was found, or nothing when there is nothing to stop.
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
async fn stop_by_hand(socket: &Path, pid: Option<u32>) {
    let Some(pid) = pid else {
        println!(
            "! A jiyu daemon is running but is older than this jiyu and does not say \
             which process it is. Stop it where you started it."
        );
        return;
    };
    if let Err(err) = service::terminate(pid) {
        println!("! Stopping the jiyu daemon you started by hand (pid {pid}) failed: {err}");
        return;
    }
    if stopped(socket).await {
        println!("✓ Stopped the jiyu daemon you started by hand (pid {pid}).");
    } else {
        println!("! The jiyu daemon (pid {pid}) was asked to stop and has not; `kill {pid}` asks again.");
    }
}

/// Whether the daemon stopped answering within [`STOP_TIMEOUT`].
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

/// Takes the root CA out of the System keychain, with its trust setting.
fn ca_step(ask: &Asker) -> anyhow::Result<()> {
    let dir = ca::dir()?;
    let root = jiyu_pki::ca::root_path(&dir);
    // What the keychain holds decides, not what is left on disk: removing
    // jiyu's files first, or saying no to this step once, must not leave a
    // trusted certificate behind that nothing mentions again.
    let installed = trust::installed(jiyu_pki::ca::ROOT_NAME);
    if installed.is_empty() {
        println!("- The System keychain holds no jiyu CA; nothing to untrust.");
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
    match trust::unregister(Some(&root), jiyu_pki::ca::ROOT_NAME) {
        Ok(()) => println!("✓ jiyu's root CA is out of the System keychain."),
        Err(err) => println!(
            "! Removing it failed: {err}\n  \
             Keychain Access can remove \"{}\" from the System keychain by hand.",
            jiyu_pki::ca::ROOT_NAME
        ),
    }
    Ok(())
}

/// Takes away the resolver file that sends jiyu's TLD to its own DNS
/// (requirements: `jiyu uninstall` lists 名前解決の補助設定 among what it
/// must take back).
///
/// The file is under `/etc`, so removing it needs a password, and it is
/// asked for like every other privileged step. What is there decides: a
/// resolver file for the same domain that points somewhere else belongs to
/// another tool, and jiyu leaves it alone.
fn resolver_step(ask: &Asker) -> anyhow::Result<()> {
    let tld = crate::daemon::state::TLD;
    let file = jiyu_platform::resolver::path(tld);
    if !jiyu_platform::resolver::points_at(tld, crate::daemon::dns::PORT) {
        println!("- No resolver file of jiyu's for *.{tld}; nothing to remove.");
        return Ok(());
    }
    if !ask.yes(&format!(
        "Remove {}, so *.{tld} stops being sent to jiyu's DNS? sudo will ask for your password.",
        file.display()
    ))? {
        // Not "while its daemon runs": `agent_step` stopped it a moment
        // ago, and the file that is kept is one that now points at nothing
        // (#173).
        println!(
            "- Kept. *.{tld} is still sent to jiyu's DNS, which answers again \
             the next time a jiyu daemon runs."
        );
        return Ok(());
    }
    match jiyu_platform::resolver::remove(tld) {
        Ok(()) => println!("✓ Removed {}.", file.display()),
        Err(err) => println!(
            "! Removing it failed: {err}\n  `sudo rm {}` does the same by hand.",
            file.display()
        ),
    }
    Ok(())
}

/// Takes the hook line out of the shell startup files that have it.
fn hooks_step(ask: &Asker, home: &Path) -> anyhow::Result<()> {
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
    for shell in installed {
        match ssr::uninstall(home, shell)? {
            ssr::Removed::Removed(path) => println!("✓ Removed jiyu's line from {}.", path.display()),
            ssr::Removed::NotThere => {}
            ssr::Removed::Managed { path, target } => println!(
                "! {} is managed by another tool ({}); remove jiyu's line from its source.",
                path.display(),
                target.display()
            ),
        }
    }
    Ok(())
}

/// Removes the directories jiyu writes to: the CA, the app bundle, the CA
/// bundle for SSR, the log, and the URLs kept for stopped servers.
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
    if !ask.yes(&format!(
        "Remove jiyu's files ({})? This takes the CA and the URLs kept for stopped servers with it.",
        shown.join(", ")
    ))? {
        println!("- Kept.");
        return Ok(false);
    }
    for dir in dirs {
        fs::remove_dir_all(&dir).map_err(|err| anyhow::anyhow!("removing {}: {err}", dir.display()))?;
        println!("✓ Removed {}.", dir.display());
    }
    Ok(true)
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

    /// A user who turned down starting at login followed `jiyu init`'s own
    /// advice and ran `jiyu daemon run`. launchd holds nothing of jiyu's,
    /// so the step used to say "nothing to remove" while the daemon kept
    /// serving on 8480, 8443 and 8453 (#173).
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

    /// A daemon from before jiyu reported its pid answers the socket and
    /// says nothing else. It is still offered, because the only thing worse
    /// than not stopping it is reporting it as absent.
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

    /// Both at once: the plist waits for the next login, and the user
    /// started a daemon by hand in the meantime.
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
    fn nothing_running_and_nothing_registered_is_asked_nothing() {
        assert_eq!(agent_question(Daemon::default()), None);
    }

    /// The note names every variable it is about, and gives the command
    /// that clears them — which is why the names appear a second time,
    /// separated by spaces rather than by commas.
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
