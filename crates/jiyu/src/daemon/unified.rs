//! Keeps the proxy's unified origins in step with the dev servers running,
//! the approvals, and the project configs (ADR 0008, ADR 0035).
//!
//! A name is converted only while its worktree's config reads as it was
//! approved. The configs are read again when a dev server comes or goes,
//! when an approval changes, and when one of the files changes: a pull
//! that edits one starts and stops nothing, and the conversion has to stop
//! with it (requirements: プロジェクトの承認). Noticing that costs a
//! `stat` per running worktree every few seconds, as the settings file
//! does ([`super::follow_settings`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use jiyu_api::Servers;
use jiyu_core::unified::UnifiedOrigin;
use tokio::sync::watch;

use crate::approval::Approvals;

const EVERY: Duration = Duration::from_secs(3);

pub async fn follow(
    proxy: Arc<jiyu_proxy::Proxy>,
    mut view: watch::Receiver<Arc<Servers>>,
    mut approvals: watch::Receiver<Arc<Approvals>>,
) {
    loop {
        let servers = Arc::clone(&view.borrow_and_update());
        let approved = Arc::clone(&approvals.borrow_and_update());
        let watched = roots(&servers);
        let Ok((by_host, seen)) =
            tokio::task::spawn_blocking(move || (by_host(&servers, &approved), stamp(&watched))).await
        else {
            return;
        };
        proxy.set_unified(by_host);
        loop {
            tokio::select! {
                changed = view.changed() => if changed.is_err() { return } else { break },
                changed = approvals.changed() => if changed.is_err() { return } else { break },
                () = tokio::time::sleep(EVERY) => {
                    let watched = roots(&view.borrow());
                    let Ok(now) = tokio::task::spawn_blocking(move || stamp(&watched)).await else {
                        return;
                    };
                    if now != seen {
                        break;
                    }
                }
            }
        }
    }
}

/// Each running name whose worktree's approved config declares a unified
/// origin, with what it declares.
pub fn by_host(servers: &Servers, approvals: &Approvals) -> HashMap<String, UnifiedOrigin> {
    let mut by_root: HashMap<&str, Option<UnifiedOrigin>> = HashMap::new();
    let mut by_host = HashMap::new();
    for server in &servers.running {
        let root = root_of(server);
        let unified = by_root.entry(root).or_insert_with(|| {
            let file = crate::approval::approved(approvals, Path::new(root))?;
            let unified = crate::config::ProjectConfig::of(&file).unified_origin;
            unified.origin.is_some().then_some(unified)
        });
        if let (Some(unified), Some(host)) = (unified, jiyu_core::proxy::origin_host(&server.url)) {
            by_host.insert(host, unified.clone());
        }
    }
    by_host
}

fn root_of(server: &jiyu_api::RunningServer) -> &str {
    server.place.worktree.as_deref().unwrap_or(&server.place.dir)
}

fn roots(servers: &Servers) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = servers
        .running
        .iter()
        .map(|s| PathBuf::from(root_of(s)))
        .collect();
    roots.sort_unstable();
    roots.dedup();
    roots
}

type Stamp = Vec<Option<(u64, SystemTime)>>;

fn stamp(roots: &[PathBuf]) -> Stamp {
    roots
        .iter()
        .map(|root| {
            let path = crate::config::project_file(root).path?;
            let meta = std::fs::metadata(path).ok()?;
            Some((meta.len(), meta.modified().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiyu_core::approval::Approvals;

    fn running(url: &str, root: &Path) -> jiyu_api::RunningServer {
        serde_json::from_value(serde_json::json!({
            "url": url,
            "place": { "worktree": root, "repo": null, "branch": null, "dir": root },
            "pid": 1,
            "pids": [1],
            "port": 5173,
            "process_name": "node",
        }))
        .unwrap()
    }

    #[test]
    fn only_an_approved_config_converts_and_an_edit_turns_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let (main, fix) = (dir.path().join("main"), dir.path().join("fix"));
        let config = "[unified_origin]\norigin = \"http://localhost:3000\"\npaths = [\"/api\"]\n";
        for root in [&main, &fix] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("jiyu.toml"), config).unwrap();
        }
        let servers = Servers {
            running: vec![
                running("https://main.shop.localhost", &main),
                running("https://api.main.shop.localhost", &main),
                running("https://fix.shop.localhost", &fix),
            ],
            ..Servers::default()
        };
        let mut approvals = Approvals::default();
        assert!(
            by_host(&servers, &approvals).is_empty(),
            "nothing is approved yet"
        );

        approvals.approve(crate::approval::read(&main).unwrap().project, 1);
        let mut hosts: Vec<String> = by_host(&servers, &approvals).into_keys().collect();
        hosts.sort();
        assert_eq!(
            hosts,
            ["api.main.shop.localhost", "main.shop.localhost"],
            "every name of the approved worktree, and none of the other"
        );

        let roots = roots(&servers);
        let before = stamp(&roots);
        std::fs::write(main.join("jiyu.toml"), format!("{config}# edited\n")).unwrap();
        assert_ne!(stamp(&roots), before, "the edit is noticed");
        assert!(by_host(&servers, &approvals).is_empty(), "and turns it off");
    }
}
