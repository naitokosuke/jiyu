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

use jiyu_platform::service;
use jiyu_platform::trust;

use crate::init::Asker;
use crate::{ca, ssr};

pub fn uninstall(assume_yes: bool) -> anyhow::Result<ExitCode> {
    let ask = Asker::new(assume_yes);
    println!("jiyu uninstall takes back what jiyu init set up. Each step asks first.\n");
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown"))?;

    agent_step(&ask, &home)?;
    ca_step(&ask)?;
    resolver_step(&ask)?;
    hooks_step(&ask, &home)?;
    files_step(&ask)?;
    settings_step(&ask)?;

    println!("\nDone. The jiyu binary itself is where you put it; remove it as you installed it.");
    Ok(ExitCode::SUCCESS)
}

/// Stops the daemon and takes the `LaunchAgent` away, so nothing starts at
/// the next login.
fn agent_step(ask: &Asker, home: &Path) -> anyhow::Result<()> {
    let plist = service::plist_path(home);
    if !plist.exists() && !service::is_loaded() {
        println!("- jiyu does not start at login; nothing to remove.");
        return Ok(());
    }
    if !ask.yes("Stop jiyu and stop it from starting at login?")? {
        println!("- Kept. jiyu still starts at login.");
        return Ok(());
    }
    if service::is_loaded()
        && let Err(err) = service::bootout()
    {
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
    Ok(())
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
        println!("- Kept. *.{tld} still resolves through jiyu while its daemon runs.");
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
fn files_step(ask: &Asker) -> anyhow::Result<()> {
    let dirs: Vec<std::path::PathBuf> = [
        jiyu_platform::paths::data_dir()?,
        jiyu_platform::paths::state_dir()?,
    ]
    .into_iter()
    .filter(|dir| dir.exists())
    .collect();
    if dirs.is_empty() {
        println!("- jiyu's files are already gone.");
        return Ok(());
    }
    let shown: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    if !ask.yes(&format!(
        "Remove jiyu's files ({})? This takes the CA and the URLs kept for stopped servers with it.",
        shown.join(", ")
    ))? {
        println!("- Kept.");
        return Ok(());
    }
    for dir in dirs {
        fs::remove_dir_all(&dir).map_err(|err| anyhow::anyhow!("removing {}: {err}", dir.display()))?;
        println!("✓ Removed {}.", dir.display());
    }
    Ok(())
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
