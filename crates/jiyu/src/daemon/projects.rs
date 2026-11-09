//! What approved project configs set, kept in step with the running
//! servers, the approvals and the files themselves (ADR 0038).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use jiyu_api::Servers;
use jiyu_core::rewrite::{Approved, ApprovedByHost};
use tokio::sync::watch;

use crate::approval::Approvals;

/// The same interval as the global settings: an edit to a file is nothing
/// the daemon sees happen, so it is found by looking.
const EVERY: Duration = Duration::from_secs(3);

/// Only the content approved is read, so a file changed since says
/// nothing until it is approved again.
pub fn approved_by_host(servers: &Servers, approvals: &Approvals) -> ApprovedByHost {
    let mut by_root: HashMap<&str, Option<Approved>> = HashMap::new();
    let mut by_host = BTreeMap::new();
    for server in &servers.running {
        let root = server.place.worktree.as_deref().unwrap_or(&server.place.dir);
        let approved = by_root.entry(root).or_insert_with(|| {
            let file = crate::approval::approved(approvals, Path::new(root))?;
            Some(crate::config::project_settings(&file.path, &file.text).approved())
        });
        if let Some(approved) = approved {
            let host = server.url.strip_prefix("https://").unwrap_or(&server.url);
            by_host.insert(host.to_owned(), approved.clone());
        }
    }
    ApprovedByHost::new(by_host)
}

pub async fn follow(
    proxy: Arc<jiyu_proxy::Proxy>,
    mut servers: watch::Receiver<Arc<Servers>>,
    mut approvals: watch::Receiver<Arc<Approvals>>,
) {
    loop {
        let running = Arc::clone(&servers.borrow_and_update());
        let approved = Arc::clone(&approvals.borrow_and_update());
        match tokio::task::spawn_blocking(move || approved_by_host(&running, &approved)).await {
            Ok(table) => proxy.set_approved(table),
            Err(err) => tracing::warn!(%err, "reading the approved project configs panicked"),
        }
        tokio::select! {
            changed = servers.changed() => if changed.is_err() { return },
            changed = approvals.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(EVERY) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use jiyu_api::{Place, RunningServer};

    use super::*;

    fn running(url: &str, root: &Path) -> RunningServer {
        RunningServer {
            url: url.to_owned(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            network_url: None,
            place: Place {
                worktree: Some(root.display().to_string()),
                repo: None,
                branch: None,
                dir: root.display().to_string(),
            },
            pid: 1,
            pids: vec![1],
            port: 5173,
            process_name: "node".to_owned(),
        }
    }

    #[test]
    fn only_an_approved_config_reaches_the_names_of_its_worktree() {
        let shop = tempfile::tempdir().unwrap();
        let config = shop.path().join("jiyu.toml");
        std::fs::write(&config, "[cors]\nallow = [\"api\"]\n").unwrap();
        let blog = tempfile::tempdir().unwrap();
        let servers = Servers {
            running: vec![
                running("https://main.shop.localhost", shop.path()),
                running("https://api.main.shop.localhost", shop.path()),
                running("https://blog.localhost", blog.path()),
            ],
            ..Servers::default()
        };
        let mut approvals = Approvals::default();
        assert_eq!(approved_by_host(&servers, &approvals), ApprovedByHost::default());

        approvals.approve(crate::approval::read(shop.path()).unwrap().project, 1);
        let table = approved_by_host(&servers, &approvals);
        assert!(table.allows_cors("api.main.shop.localhost", "api"));
        assert!(table.allows_cors("main.shop.localhost", "api"));
        assert!(!table.allows_cors("blog.localhost", "api"));

        std::fs::write(&config, "[cors]\nallow = [\"api\", \"auth\"]\n").unwrap();
        assert_eq!(
            approved_by_host(&servers, &approvals),
            ApprovedByHost::default(),
            "changed since it was approved"
        );
    }
}
