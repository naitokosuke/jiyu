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

pub fn refresh_bundle() -> anyhow::Result<bool> {
    let binary = source_binary()?;
    let path = bundle_path()?;
    let apps = path.parent().expect("the bundle has a directory");
    std::fs::create_dir_all(apps).with_context(|| format!("creating {}", apps.display()))?;
    bundle::install_if_stale(&binary, &path, env!("CARGO_PKG_VERSION"))
        .with_context(|| format!("building {}", path.display()))
}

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
    if request
        && notify::permission()? == Permission::NotDetermined
        && let Err(err) = notify::request_permission(ANSWER_TIMEOUT)
    {
        tracing::debug!(%err, "requesting the notification permission failed");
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
