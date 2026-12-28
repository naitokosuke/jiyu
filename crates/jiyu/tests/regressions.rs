//! Past fixes to what the CLI prints, each held as a property over
//! generated inputs so that the bug cannot come back in a shape the fix's
//! own example did not have.

use jiyu::init;
use jiyu_api::{HealthStatus, Place, RunningServer, Servers};
use jiyu_core::health::Item;
use proptest::prelude::*;

const URLS: [&str; 4] = [
    "https://main.shop.localhost",
    "https://api.main.shop.localhost",
    "https://blog.localhost",
    "https://main.shop-2.localhost",
];

fn running(url: &str) -> RunningServer {
    RunningServer {
        url: url.to_owned(),
        collides_with: None,
        branch_now: None,
        rejected: None,
        refused_upgrade: None,
        network_url: None,
        place: Place {
            worktree: Some("/src/shop".into()),
            repo: Some("shop".into()),
            branch: Some("main".into()),
            dir: "/src/shop".into(),
        },
        pid: 1,
        pids: vec![1],
        port: 5173,
        process_name: "node".into(),
    }
}

fn broken(item: Item, declined: bool) -> HealthStatus {
    HealthStatus {
        item: item.name().to_owned(),
        ok: false,
        cause: Some(format!("cause of {}", item.name())),
        fix: (!declined).then(|| item.fix().to_owned()),
        declined,
        lost: false,
    }
}

proptest! {
    /// #332: `jiyu init` ends with the running servers' URLs and nothing
    /// else, whatever the daemon's health table still holds: one line per
    /// running server, in order, each starting with its URL.
    #[test]
    fn urls_says_the_running_urls_and_nothing_else(
        urls in proptest::sample::subsequence(URLS.to_vec(), 0..=URLS.len()),
        health in proptest::collection::vec((0..Item::ALL.len(), any::<bool>()), 0..4),
    ) {
        let servers = Servers {
            running: urls.iter().map(|url| running(url)).collect(),
            health: health.iter().map(|&(item, declined)| broken(Item::ALL[item], declined)).collect(),
            ..Servers::default()
        };
        let out = init::urls(&servers);
        let lines: Vec<_> = out.lines().collect();
        prop_assert_eq!(lines.len(), urls.len(), "{}", out);
        for (line, url) in lines.iter().zip(&urls) {
            prop_assert!(line.starts_with(&format!("{url}  ")), "{}", out);
        }
        for status in &servers.health {
            prop_assert!(!out.contains(status.cause.as_deref().unwrap_or_default()), "{}", out);
        }
    }
}
