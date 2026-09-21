//! The checks the daemon repeats while it runs, and how it reports them to
//! the degradation table (requirements: 縮退と修復).

use std::path::PathBuf;
use std::time::Duration;

use jiyu_core::health::{Check, Item};
use tokio::sync::mpsc;

use super::{notifier, state};

/// How often the OS trust store is asked about jiyu's root (docs/design/README.md).
const TRUST_CHECK_INTERVAL: Duration = Duration::from_hours(1);

/// Checks whether the OS trusts the root and reports it to the degradation
/// table. The daemon never registers it: that needs an authorization, which
/// may only follow a user's command (ADR 0005).
///
/// The check repeats, so trust lost to an OS update is noticed while the
/// daemon runs (docs/design/README.md).
pub async fn check_trust(root: PathBuf, core: mpsc::Sender<state::Msg>) {
    let mut tick = tokio::time::interval(TRUST_CHECK_INTERVAL);
    loop {
        tick.tick().await;
        let root = root.clone();
        let check = match tokio::task::spawn_blocking(move || jiyu_platform::trust::is_trusted(&root)).await {
            Ok(Ok(true)) => Check::Ok,
            Ok(Ok(false)) => failing("browsers do not trust jiyu's root CA and will warn"),
            Ok(Err(err)) => failing(&format!("checking trust failed: {err}")),
            Err(err) => failing(&format!("checking trust failed: {err}")),
        };
        if !send(&core, Item::Trust, check).await {
            return;
        }
    }
}

/// Checks whether the user lets jiyu notify, repeating so that a change in
/// System Settings is noticed.
pub async fn check_notifications(core: mpsc::Sender<state::Msg>) {
    let mut tick = tokio::time::interval(notifier::PERMISSION_CHECK_INTERVAL);
    loop {
        tick.tick().await;
        let check = match tokio::task::spawn_blocking(jiyu_platform::notify::permission).await {
            Ok(permission) => notifier::check(permission),
            Err(err) => failing(&format!("checking the notification permission failed: {err}")),
        };
        if !send(&core, Item::Notifications, check).await {
            return;
        }
    }
}

/// How often the parts that another command can change are looked at
/// again. `jiyu doctor --fix` installs the `LaunchAgent` or adds the shell
/// hook while the daemon runs, and the table has to catch up without
/// waiting for a restart.
const SETUP_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// Watches the parts of the setup that live outside the daemon: whether it
/// is registered to start at login, and whether the shells in use source
/// the hook that gives SSR jiyu's CA.
///
/// Both were reported once at startup or not at all, so `jiyu ls` could
/// say a part was broken that had been fixed minutes earlier, and the
/// shell hook never appeared in the table at all.
pub async fn watch_setup(core: mpsc::Sender<state::Msg>) {
    let mut tick = tokio::time::interval(SETUP_CHECK_INTERVAL);
    loop {
        tick.tick().await;
        let Ok(checks) = tokio::task::spawn_blocking(setup_checks).await else {
            return;
        };
        for (item, check) in checks {
            if !send(&core, item, check).await {
                return;
            }
        }
    }
}

/// What the OS says about the two parts above, right now.
fn setup_checks() -> Vec<(Item, Check)> {
    let mut checks = vec![(
        Item::Autostart,
        if jiyu_platform::service::is_loaded() {
            Check::Ok
        } else {
            failing("jiyu is not registered to start at login")
        },
    )];
    if let Some(home) = std::env::home_dir() {
        let shells = crate::ssr::shells_in_use(&home);
        let missing: Vec<&'static str> = shells
            .iter()
            .filter(|shell| !crate::ssr::is_installed(&home, **shell))
            .map(|shell| shell.name())
            .collect();
        let check = if shells.is_empty() || missing.is_empty() {
            Check::Ok
        } else {
            failing(&format!(
                "{} does not source jiyu's hook, so SSR there does not trust jiyu's CA",
                missing.join(", ")
            ))
        };
        checks.push((Item::ShellHook, check));
    }
    checks
}

/// Reports one check, ignoring a core that has stopped.
pub async fn report(core: &mpsc::Sender<state::Msg>, item: Item, check: Check) {
    send(core, item, check).await;
}

pub fn failing(cause: &str) -> Check {
    Check::Failing {
        cause: cause.to_owned(),
    }
}

/// Sends one check to the core. False once the core has stopped, which ends
/// the loops above.
async fn send(core: &mpsc::Sender<state::Msg>, item: Item, check: Check) -> bool {
    core.send(state::Msg::Health { item, check }).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell hook was checked by `jiyu doctor` and never reported to
    /// the core, so `jiyu ls` could not show it however broken it was.
    #[test]
    fn the_setup_checks_cover_starting_at_login_and_the_shell_hook() {
        let items: Vec<Item> = setup_checks().into_iter().map(|(item, _)| item).collect();
        assert!(items.contains(&Item::Autostart));
        if std::env::home_dir().is_some() {
            assert!(items.contains(&Item::ShellHook));
        }
    }
}
