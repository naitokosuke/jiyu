//! jiyu's app bundle and the permission to notify, from the CLI's side
//! (ADR 0019).
//!
//! The CLI is not in the bundle, so it cannot ask the notification center
//! itself. It runs the bundle's copy of jiyu with a hidden subcommand,
//! `jiyu notification-permission`, and reads the answer.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "notification-permission prints its answer for jiyu init to read"
)]

use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, bail};
use jiyu_platform::bundle;
use jiyu_platform::notify::{self, Permission};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

const SETTINGS_URL: &str = "x-apple.systempreferences:com.apple.Notifications-Settings.extension";

pub fn bundle_path() -> anyhow::Result<PathBuf> {
    Ok(bundle::path(&jiyu_platform::paths::data_dir()?))
}

/// The jiyu the bundle is built from, and which the daemon then watches
/// for the next version to arrive (ADR 0019).
///
/// Deliberately not canonicalized. `brew upgrade` writes the new jiyu into
/// a new Cellar directory and re-points `/opt/homebrew/bin/jiyu` at it, so
/// the canonical path names the copy that is being replaced — a file that
/// will never change again and that Homebrew may remove outright. The path
/// the user runs is the one that goes on meaning "jiyu", so that is the
/// one to record. Reading it follows the symbolic link, so the digest is
/// the same either way and only the name kept differs.
///
/// `current_exe` can be relative when jiyu was invoked that way, and the
/// daemon reads the path back much later from another working directory.
/// Such a path is resolved here, symbolic links and all, because a
/// relative name that means nothing later is worse than a canonical one.
fn source_binary() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe().context("finding the running jiyu binary")?;
    Ok(if exe.is_absolute() {
        exe
    } else {
        exe.canonicalize()
            .with_context(|| format!("resolving {}", exe.display()))?
    })
}

pub fn install_bundle() -> anyhow::Result<PathBuf> {
    let binary = source_binary()?;
    let path = bundle_path()?;
    let apps = path.parent().expect("the bundle has a directory");
    std::fs::create_dir_all(apps).with_context(|| format!("creating {}", apps.display()))?;
    bundle::install(&binary, &path, env!("CARGO_PKG_VERSION"))
        .with_context(|| format!("building {}", path.display()))?;
    Ok(bundle::executable(&path))
}

/// Builds the bundle again when it no longer holds a copy of this binary,
/// so that the daemon launchd starts from it is the jiyu that is asking
/// (ADR 0019). Returns whether it built one.
pub fn refresh_bundle() -> anyhow::Result<bool> {
    let binary = source_binary()?;
    let path = bundle_path()?;
    let apps = path.parent().expect("the bundle has a directory");
    std::fs::create_dir_all(apps).with_context(|| format!("creating {}", apps.display()))?;
    bundle::install_if_stale(&binary, &path, env!("CARGO_PKG_VERSION"))
        .with_context(|| format!("building {}", path.display()))
}

/// Whether jiyu.app holds a copy of this binary, so that a daemon launchd
/// started from it is this jiyu. `None` when there is no bundle to compare
/// with, which `jiyu doctor` reports on its own line.
pub fn bundle_is_current() -> anyhow::Result<Option<bool>> {
    #[cfg(target_os = "linux")]
    {
        let copy = jiyu_platform::systemd::binary_path(&jiyu_platform::paths::data_dir()?);
        if !copy.is_file() {
            return Ok(None);
        }
        Ok(Some(jiyu_platform::systemd::is_copy_of(
            &copy,
            &source_binary()?,
        )?))
    }
    #[cfg(not(target_os = "linux"))]
    bundle_in_jiyu_app_is_current()
}

#[cfg(not(target_os = "linux"))]
fn bundle_in_jiyu_app_is_current() -> anyhow::Result<Option<bool>> {
    let path = bundle_path()?;
    if !bundle::executable(&path).is_file() {
        return Ok(None);
    }
    let binary = source_binary()?;
    Ok(Some(bundle::is_built_from(&path, &binary)?))
}

/// The permission to notify, asked through the bundle. With `request`,
/// macOS asks the user first if it has not yet.
///
/// `None` means the bundle is not installed.
pub fn query(request: bool) -> anyhow::Result<Option<Permission>> {
    let exe = bundle::executable(&bundle_path()?);
    if !exe.is_file() {
        return Ok(None);
    }
    let mut command = Command::new(&exe);
    command.arg("notification-permission");
    if request {
        command.arg("--request");
    }
    let output = command
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("running {}", exe.display()))?;
    let answer = String::from_utf8_lossy(&output.stdout);
    match parse(answer.trim()) {
        Some(permission) if output.status.success() => Ok(Some(permission)),
        _ => bail!("{} did not report the notification permission", exe.display()),
    }
}

pub fn open_settings() -> anyhow::Result<()> {
    jiyu_platform::desktop::open(SETTINGS_URL)?;
    Ok(())
}

pub fn permission_command(request: bool) -> anyhow::Result<ExitCode> {
    if !notify::available() {
        bail!(
            "`jiyu notification-permission` only works in the copy of jiyu inside jiyu.app, which runs it itself"
        );
    }
    if request && notify::permission()? == Permission::NotDetermined {
        // An unanswered prompt still records the answer later. On macOS 27
        // the request can fail with "not allowed" while the prompt is still
        // shown and answered, so the permission read afterwards decides.
        if let Err(err) = notify::request_permission(ANSWER_TIMEOUT) {
            tracing::debug!(%err, "requesting the notification permission failed");
        }
    }
    println!("{}", name(notify::permission()?));
    Ok(ExitCode::SUCCESS)
}

fn name(permission: Permission) -> &'static str {
    match permission {
        Permission::Allowed => "allowed",
        Permission::Denied => "denied",
        Permission::NotDetermined => "not-determined",
    }
}

fn parse(answer: &str) -> Option<Permission> {
    [Permission::Allowed, Permission::Denied, Permission::NotDetermined]
        .into_iter()
        .find(|p| name(*p) == answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_round_trips() {
        for permission in [Permission::Allowed, Permission::Denied, Permission::NotDetermined] {
            assert_eq!(parse(name(permission)), Some(permission));
        }
        assert_eq!(parse("maybe"), None);
    }
}
