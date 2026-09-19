//! Desktop notifications for new URLs and for parts of jiyu that stopped
//! working (requirements: URL の受け取り方, 縮退と修復).

use std::sync::Arc;
use std::time::Duration;

use jiyu_core::health::{Item, Notice};
use jiyu_platform::notify::Permission;
use tokio::sync::mpsc;

use super::state;

/// How often the permission to notify is checked.
pub const PERMISSION_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// What one notification says, and what clicking it copies.
#[derive(Debug, PartialEq, Eq)]
pub struct Message {
    pub title: String,
    pub body: String,
    pub copy: String,
}

/// One notification per URL, even when several arrive together, so a click
/// copies exactly one URL that can be pasted into a browser.
pub fn for_url(url: &str) -> Message {
    Message {
        title: url.to_owned(),
        body: "Click to copy the URL.".to_owned(),
        copy: url.to_owned(),
    }
}

pub fn for_notice(notice: &Notice) -> Message {
    let fix = notice.item.fix();
    Message {
        title: format!("jiyu: {} stopped working", state::item_name(notice.item)),
        body: format!("{}\nClick to copy `{fix}`, which fixes it.", notice.cause),
        copy: fix.to_owned(),
    }
}

/// Sends a notification for each new URL and for each notice,
/// unless the config turns notifications off.
pub async fn run(
    mut urls: mpsc::UnboundedReceiver<String>,
    mut notices: mpsc::UnboundedReceiver<Notice>,
    config: Arc<crate::config::Live>,
) {
    let send = |message: Message| {
        let on = config.get().notifications;
        async move {
            if on {
                send(message).await;
            } else {
                tracing::info!(title = %message.title, "not notified: turned off in the config");
            }
        }
    };
    loop {
        tokio::select! {
            Some(url) = urls.recv() => send(for_url(&url)).await,
            Some(notice) = notices.recv() => {
                // Nothing can announce that notifications stopped working.
                if notice.item != Item::Notifications {
                    send(for_notice(&notice)).await;
                }
            }
            else => return,
        }
    }
}

async fn send(message: Message) {
    let title = message.title.clone();
    let sent = tokio::task::spawn_blocking(move || {
        jiyu_platform::notify::send(&message.title, &message.body, &message.copy)
    })
    .await;
    match sent {
        Ok(Ok(())) => tracing::info!(%title, "notified"),
        Ok(Err(err)) => tracing::info!(%title, %err, "not notified"),
        Err(err) => tracing::warn!(%err, "notifying panicked"),
    }
}

/// The permission to notify as a row of the degradation table.
pub fn check(permission: std::io::Result<Permission>) -> jiyu_core::health::Check {
    use jiyu_core::health::Check;
    let failing = |cause: &str| Check::Failing {
        cause: cause.to_owned(),
    };
    match permission {
        Ok(Permission::Allowed) => Check::Ok,
        Ok(Permission::Denied) => failing("notifications from jiyu are turned off in System Settings"),
        Ok(Permission::NotDetermined) => failing("jiyu has not asked to show notifications yet"),
        Err(err) => failing(&format!("checking the notification permission failed: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_is_the_title_and_the_only_thing_copied() {
        let message = for_url("https://main.shop.localhost");
        assert_eq!(message.title, "https://main.shop.localhost");
        assert_eq!(message.copy, "https://main.shop.localhost");
    }

    #[test]
    fn a_lost_part_copies_its_fix() {
        let message = for_notice(&Notice {
            item: Item::Trust,
            cause: "browsers do not trust jiyu's root CA and will warn".into(),
        });
        assert_eq!(message.title, "jiyu: trust stopped working");
        assert_eq!(message.copy, "jiyu trust");
    }
}
