//! Desktop notifications for new URLs and for parts of jiyu that stopped
//! working (requirements: URL の受け取り方, 縮退と修復).

use std::path::PathBuf;

use jiyu_api::CorsRefusal;
use jiyu_core::cors::Notified;
use jiyu_core::health::{Item, Notice};
use jiyu_platform::notify::Permission;
use tokio::sync::mpsc;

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
    let does = if fix == "jiyu doctor" {
        "says what to do"
    } else {
        "fixes it"
    };
    Message {
        title: format!("jiyu: {} stopped working", notice.item.title()),
        body: format!("{}\nClick to copy `{fix}`, which {does}.", notice.cause),
        copy: fix.to_owned(),
    }
}

pub fn for_refusal(refusal: &CorsRefusal) -> Message {
    let api = refusal.api_url();
    let mut why = refusal.reason.explain(&refusal.origin, refusal.status);
    if let Some(first) = why.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    Message {
        title: format!("jiyu: CORS probably refused {api}"),
        body: format!("{why}.\nClick to copy `jiyu cors`, which says more."),
        copy: "jiyu cors".to_owned(),
    }
}

/// The project and API pairs already told about, kept on disk so that a
/// restart does not tell them again.
pub struct Told {
    path: PathBuf,
    notified: Notified,
}

impl Told {
    pub fn load(path: PathBuf) -> Self {
        Self {
            notified: crate::store::read_json_or_default(&path),
            path,
        }
    }

    async fn first(&mut self, refusal: &CorsRefusal) -> bool {
        if !self.notified.first(&refusal.project, &refusal.api) {
            return false;
        }
        let (path, notified) = (self.path.clone(), self.notified.clone());
        let saved = tokio::task::spawn_blocking(move || crate::store::write_json(&path, &notified)).await;
        match saved {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(
                %err,
                "saving which CORS refusals were told failed, so the next daemon may tell them again"
            ),
            Err(err) => {
                tracing::warn!(%err, file = %self.path.display(), "saving which CORS refusals were told panicked");
            }
        }
        true
    }
}

/// Sends a notification for each new URL, for each notice, and for each
/// project and API the proxy first suspects a CORS refusal of, unless the
/// config turns notifications off.
pub async fn run(
    mut urls: mpsc::UnboundedReceiver<String>,
    mut notices: mpsc::UnboundedReceiver<Notice>,
    mut refusals: mpsc::Receiver<CorsRefusal>,
    mut told: Told,
    config: crate::config::Watched,
) {
    let send = |message: Message| {
        let on = config.borrow().notifications;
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
            Some(refusal) = refusals.recv() => {
                if told.first(&refusal).await {
                    send(for_refusal(&refusal)).await;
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
        assert_eq!(message.title, "jiyu: Trust stopped working");
        assert_eq!(message.copy, "jiyu trust");
        assert!(message.body.ends_with("which fixes it."), "{}", message.body);
    }

    #[test]
    fn a_part_doctor_only_explains_is_not_said_to_be_fixed_by_it() {
        for item in [Item::Network, Item::Interception] {
            let message = for_notice(&Notice {
                item,
                cause: "0.0.0.0:80 could not be taken (Address already in use)".into(),
            });
            assert_eq!(message.copy, "jiyu doctor");
            assert!(!message.body.contains("fixes it"), "{}", message.body);
            assert!(
                message.body.ends_with("which says what to do."),
                "{}",
                message.body
            );
        }
    }

    #[test]
    fn only_an_allowed_permission_makes_the_notifications_row_work() {
        use jiyu_core::health::Check;

        assert_eq!(check(Ok(Permission::Allowed)), Check::Ok);
        let cause = |permission| match check(permission) {
            Check::Failing { cause } => cause,
            other => panic!("not a failure: {other:?}"),
        };
        assert_eq!(
            cause(Ok(Permission::Denied)),
            "notifications from jiyu are turned off in System Settings"
        );
        assert_eq!(
            cause(Ok(Permission::NotDetermined)),
            "jiyu has not asked to show notifications yet"
        );
        assert_eq!(
            cause(Err(std::io::Error::other("osascript exited with 1"))),
            "checking the notification permission failed: osascript exited with 1"
        );
    }

    fn refusal(api: &str, host: &str) -> CorsRefusal {
        CorsRefusal {
            project: "shop".into(),
            api: api.into(),
            host: host.into(),
            path: "/api/cart".into(),
            method: "GET".into(),
            origin: "https://main.shop.localhost".into(),
            status: 200,
            preflight: false,
            reason: jiyu_api::CorsReason::OtherOrigin,
            allowed: vec!["http://localhost:3000".into()],
            intercepted: false,
        }
    }

    #[test]
    fn a_refusal_names_the_api_and_copies_the_command_that_says_more() {
        let message = for_refusal(&refusal("api", "api.main.shop.localhost"));
        assert_eq!(
            message.title,
            "jiyu: CORS probably refused https://api.main.shop.localhost"
        );
        assert!(
            message
                .body
                .starts_with("The answer allows another origin than https://main.shop.localhost."),
            "{}",
            message.body
        );
        assert_eq!(message.copy, "jiyu cors");
        let behind = for_refusal(&refusal("/api", "main.shop.localhost"));
        assert_eq!(
            behind.title,
            "jiyu: CORS probably refused https://main.shop.localhost/api"
        );
    }

    #[tokio::test]
    async fn each_project_and_api_is_told_once_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cors-notified.json");
        let mut told = Told::load(path.clone());
        assert!(told.first(&refusal("api", "api.main.shop.localhost")).await);
        assert!(!told.first(&refusal("api", "api.fix-cart.shop.localhost")).await);
        assert!(told.first(&refusal("/api", "main.shop.localhost")).await);
        let intercepted = CorsRefusal {
            intercepted: true,
            ..refusal("api.dev.example.com", "api.dev.example.com")
        };
        assert!(told.first(&intercepted).await);

        let mut restarted = Told::load(path);
        assert!(!restarted.first(&refusal("api", "api.main.shop.localhost")).await);
        assert!(!restarted.first(&refusal("/api", "main.shop.localhost")).await);
        assert!(!restarted.first(&intercepted).await);
    }
}
