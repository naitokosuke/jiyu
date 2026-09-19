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
