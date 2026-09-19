//! The core: the only owner of the daemon's state (docs/design/README.md).
//!
//! It handles one message at a time, so decisions that look at the whole
//! table (numbered suffixes, reclaiming) never race. After every message it
//! publishes the view for the control API and the records to persist.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use jiyu_api::{ExcludedServer, Place, RunningServer, Servers, StoppedName};
use jiyu_core::name::{Name, Origin};
use jiyu_core::registry::Registry;
use jiyu_core::server::{Placement, ServerId, Upstream};
use jiyu_core::table::{Key, Record};
use jiyu_proxy::{Route, Routes, SharedRoutes};
use tokio::sync::{mpsc, watch};

/// TLD of every assigned name (ADR 0002). Configurable later.
pub const TLD: &str = "localhost";

#[derive(Debug)]
pub enum Msg {
    /// A server answers HTTP or HTTPS.
    Up {
        id: ServerId,
        placement: Placement,
        upstream: Upstream,
        process_name: String,
    },
    /// A server stopped listening.
    Down { id: ServerId },
    /// A listening process gets no URL.
    Excluded {
        id: ServerId,
        process_name: String,
        reason: String,
    },
    /// These keys' worktrees, branches, or directories were deleted.
    Reclaim { keys: Vec<Key> },
}

pub struct Handles {
    pub tx: mpsc::Sender<Msg>,
    /// Route snapshot the proxy reads on every request.
    pub routes: SharedRoutes,
    pub view: watch::Receiver<Arc<Servers>>,
    pub records: watch::Receiver<Vec<Record>>,
}

pub fn spawn(registry: Registry) -> Handles {
    let (tx, rx) = mpsc::channel(256);
    let state = State {
        registry,
        excluded: BTreeMap::new(),
    };
    let routes = jiyu_proxy::routes::shared(state.routes());
    let (view_tx, view) = watch::channel(Arc::new(state.view()));
    let (records_tx, records) = watch::channel(state.registry.table().records());
    tokio::spawn(state.run(rx, routes.clone(), view_tx, records_tx));
    Handles {
        tx,
        routes,
        view,
        records,
    }
}

struct State {
    registry: Registry,
    excluded: BTreeMap<ServerId, (String, String)>,
}

impl State {
    async fn run(
        mut self,
        mut rx: mpsc::Receiver<Msg>,
        routes: SharedRoutes,
        view_tx: watch::Sender<Arc<Servers>>,
        records_tx: watch::Sender<Vec<Record>>,
    ) {
        while let Some(msg) = rx.recv().await {
            let persist = self.handle(msg, now());
            // Routing first; saving to disk must not delay it.
            routes.publish(self.routes());
            view_tx.send_replace(Arc::new(self.view()));
            if persist {
                records_tx.send_replace(self.registry.table().records());
            }
        }
    }

    /// Applies `msg`. Returns whether the table changed and must be saved.
    fn handle(&mut self, msg: Msg, now: u64) -> bool {
        match msg {
            Msg::Up {
                id,
                placement,
                upstream,
                process_name,
            } => {
                self.excluded.remove(&id);
                let assigned = self.registry.up(id, placement, upstream, process_name, now);
                let url = url(&assigned.name);
                if assigned.first {
                    tracing::info!(%url, pid = id.pid, port = id.port, "assigned a new URL");
                } else {
                    tracing::info!(%url, pid = id.pid, port = id.port, "server is back");
                }
                for record in assigned.reclaimed {
                    tracing::info!(url = %url_of(&record), "reclaimed a stopped URL over the limit");
                }
                true
            }
            Msg::Down { id } => {
                self.excluded.remove(&id);
                match self.registry.down(id, now) {
                    Some(running) => {
                        tracing::info!(url = %url(&running.name), "server stopped");
                        true
                    }
                    None => false,
                }
            }
            Msg::Excluded {
                id,
                process_name,
                reason,
            } => {
                tracing::debug!(pid = id.pid, port = id.port, %process_name, %reason, "not assigning a URL");
                self.excluded.insert(id, (process_name, reason));
                false
            }
            Msg::Reclaim { keys } => {
                let reclaimed = self.registry.reclaim(|key| keys.contains(key));
                for record in &reclaimed {
                    tracing::info!(url = %url_of(record), "reclaimed a URL whose worktree, branch, or directory is gone");
                }
                !reclaimed.is_empty()
            }
        }
    }

    /// Every kept name: running ones lead to their dev server, stopped ones
    /// to the guide page.
    fn routes(&self) -> Routes {
        let running = self.registry.running().map(|(id, running)| {
            let route = Route::Running {
                upstream: running.upstream,
                pid: id.pid,
            };
            (running.name.host(TLD), route)
        });
        let stopped = self
            .registry
            .table()
            .iter()
            .filter(|(_, entry)| !entry.running)
            .map(|(_, entry)| (entry.name.host(TLD), Route::Stopped));
        stopped.chain(running).collect()
    }

    fn view(&self) -> Servers {
        let running = self
            .registry
            .running()
            .map(|(id, running)| {
                let base = &self
                    .registry
                    .table()
                    .get(&running.key)
                    .expect("a running key is in the table")
                    .base;
                RunningServer {
                    url: url(&running.name),
                    renamed_from: (base != &running.name).then(|| url(base)),
                    place: place(&running.key, Some(&running.origin), base),
                    pid: id.pid,
                    port: id.port,
                    process_name: running.process_name.clone(),
                }
            })
            .collect();
        let stopped = self
            .registry
            .table()
            .iter()
            .filter(|(_, entry)| !entry.running)
            .map(|(key, entry)| StoppedName {
                url: url(&entry.name),
                place: place(key, None, &entry.base),
                last_used: entry.last_used,
            })
            .collect();
        let excluded = self
            .excluded
            .iter()
            .map(|(id, (process_name, reason))| ExcludedServer {
                pid: id.pid,
                port: id.port,
                process_name: process_name.clone(),
                reason: reason.clone(),
            })
            .collect();
        Servers {
            running,
            stopped,
            excluded,
        }
    }
}

pub fn url(name: &Name) -> String {
    format!("https://{}", name.host(TLD))
}

fn url_of(record: &Record) -> String {
    url(&record.entry.name)
}

/// Where a name belongs. Stopped names keep no origin, so for a name inside
/// Git the repository is read back from its last label, which is the
/// normalized repository name.
fn place(key: &Key, origin: Option<&Origin>, base: &Name) -> Place {
    let repo = match origin {
        Some(Origin::Git { repo, .. }) => Some(repo.clone()),
        Some(Origin::Plain { .. }) => None,
        None => key.worktree.as_ref().and(base.labels().last().cloned()),
    };
    Place {
        worktree: key.worktree.as_deref().map(display),
        repo,
        branch: key.branch.clone(),
        dir: display(&key.dir),
    }
}

fn display(path: &Path) -> String {
    path.display().to_string()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jiyu_core::server::Scheme;
    use jiyu_core::table::{DEFAULT_LIMIT, Table};

    use super::*;

    fn state() -> State {
        State {
            registry: Registry::new(Table::new(DEFAULT_LIMIT)),
            excluded: BTreeMap::new(),
        }
    }

    fn up(pid: u32, branch: &str) -> Msg {
        Msg::Up {
            id: ServerId {
                pid,
                port: 3000 + pid as u16,
            },
            placement: Placement {
                worktree: Some(PathBuf::from("/src/shop")),
                branch: Some(branch.into()),
                dir: PathBuf::from("/src/shop"),
                origin: Origin::Git {
                    repo: "shop".into(),
                    branch: Some(branch.into()),
                    worktree_dir: "shop".into(),
                    subdir: None,
                },
            },
            upstream: Upstream {
                addr: ([127, 0, 0, 1], 3000).into(),
                scheme: Scheme::Http,
            },
            process_name: "node".into(),
        }
    }

    #[test]
    fn view_shows_running_renamed_stopped_and_excluded() {
        let mut state = state();
        state.handle(up(1, "fix/cart"), 1);
        state.handle(up(2, "fix_cart"), 1);
        state.handle(up(3, "main"), 1);
        state.handle(
            Msg::Down {
                id: ServerId { pid: 3, port: 3003 },
            },
            2,
        );
        let excluded = Msg::Excluded {
            id: ServerId { pid: 9, port: 5432 },
            process_name: "postgres".into(),
            reason: "known non-HTTP service (postgres)".into(),
        };
        assert!(!state.handle(excluded, 2));

        let view = state.view();
        let urls: Vec<_> = view.running.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://fix-cart.shop.localhost",
                "https://fix-cart-2.shop.localhost"
            ]
        );
        assert_eq!(
            view.running[1].renamed_from.as_deref(),
            Some("https://fix-cart.shop.localhost")
        );
        assert_eq!(view.running[0].place.repo.as_deref(), Some("shop"));
        assert_eq!(view.stopped.len(), 1);
        assert_eq!(view.stopped[0].url, "https://main.shop.localhost");
        assert_eq!(view.stopped[0].place.repo.as_deref(), Some("shop"));
        assert_eq!(view.excluded[0].process_name, "postgres");
    }

    #[test]
    fn down_for_an_unknown_server_changes_nothing_to_save() {
        let mut state = state();
        assert!(!state.handle(
            Msg::Down {
                id: ServerId { pid: 1, port: 1 }
            },
            1
        ));
    }
}
