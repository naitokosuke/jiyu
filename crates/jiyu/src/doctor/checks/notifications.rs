use jiyu_core::health::Item;
use jiyu_platform::notify::Permission;

use crate::doctor::{Finding, Fix, State};
use crate::notifications;

/// Asked through jiyu.app, so it is right even when the daemon is not running.
pub(super) fn notifications_finding(state_for: impl Fn(bool, Item) -> State) -> Finding {
    let (ok, detail, fix) = match notifications::query(false) {
        Ok(Some(Permission::Allowed)) => (
            true,
            "jiyu shows a notification for each new URL".to_owned(),
            None,
        ),
        Ok(Some(Permission::Denied)) => (
            false,
            "turned off in System Settings > Notifications > jiyu".to_owned(),
            Some(Fix::Notifications),
        ),
        Ok(Some(Permission::NotDetermined)) => (
            false,
            "jiyu has not asked macOS to show notifications yet".to_owned(),
            Some(Fix::Notifications),
        ),
        Ok(None) => (
            false,
            "jiyu.app is missing, so jiyu cannot show notifications".to_owned(),
            Some(Fix::Agent),
        ),
        Err(err) => (false, format!("checking failed: {err:#}"), None),
    };
    Finding {
        title: Item::Notifications.title(),
        state: state_for(ok, Item::Notifications),
        detail,
        fix,
    }
}
