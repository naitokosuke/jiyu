//! The core: the only owner of the daemon's state (docs/design/README.md).
//!
//! It handles one message at a time, so decisions that look at the whole
//! table (numbered suffixes, reclaiming) never race. After every message it
//! publishes the view for the control API and the records to persist.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use jiyu_api::{Event, ExcludedServer, HealthStatus, Place, RunningServer, Servers, StoppedName};
use jiyu_core::health::{Check, Health, History, Item, Notice};
use jiyu_core::name::{Name, Origin};
use jiyu_core::registry::Registry;
use jiyu_core::server::{Placement, ServerId, Upstream};
use jiyu_core::table::{Key, Record};
use jiyu_proxy::{Route, Routes, SharedRoutes};
use tokio::sync::{broadcast, mpsc, watch};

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
        /// False for servers already running when the daemon started; their
        /// URLs are listed, not announced (ADR 0018).
        announce: bool,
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
    /// The result of checking a part of jiyu that can degrade.
    Health { item: Item, check: Check },
}

/// A URL assigned for the first time, to be opened and announced (ADR 0018).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announcement {
    pub url: String,
    pub host: String,
    pub upstream: Upstream,
}

pub struct Handles {
    pub tx: mpsc::Sender<Msg>,
    /// Route snapshot the proxy reads on every request.
    pub routes: SharedRoutes,
    pub view: watch::Receiver<Arc<Servers>>,
    pub records: watch::Receiver<Vec<Record>>,
    pub health_history: watch::Receiver<BTreeMap<Item, History>>,
    /// Everything that happens, for `jiyu watch`. A slow subscriber may miss
    /// events and should read the view again (docs/design/README.md).
    pub events: broadcast::Sender<Event>,
    /// First assignments, which must not be missed.
    pub announcements: mpsc::UnboundedReceiver<Announcement>,
    /// Parts of jiyu that worked and stopped, to be notified once.
    pub notices: mpsc::UnboundedReceiver<Notice>,
}

pub fn spawn(registry: Registry, health: Health) -> Handles {
    let (tx, rx) = mpsc::channel(256);
    let state = State {
        registry,
        excluded: BTreeMap::new(),
        health,
        events: Vec::new(),
        announcements: Vec::new(),
        notices: Vec::new(),
    };
    let routes = jiyu_proxy::routes::shared(state.routes());
    let (view_tx, view) = watch::channel(Arc::new(state.view()));
    let (records_tx, records) = watch::channel(state.registry.table().records());
    let (history_tx, health_history) = watch::channel(state.health.history().clone());
    let (events, _) = broadcast::channel(256);
    let (announce_tx, announcements) = mpsc::unbounded_channel();
    let (notice_tx, notices) = mpsc::unbounded_channel();
    let publish = Publish {
        routes: routes.clone(),
        view: view_tx,
        records: records_tx,
        history: history_tx,
        events: events.clone(),
        announcements: announce_tx,
        notices: notice_tx,
    };
    tokio::spawn(state.run(rx, publish));
    Handles {
        tx,
        routes,
        view,
        records,
        health_history,
        events,
        announcements,
        notices,
    }
}

/// Where the core publishes what it holds.
struct Publish {
    routes: SharedRoutes,
    view: watch::Sender<Arc<Servers>>,
    records: watch::Sender<Vec<Record>>,
    history: watch::Sender<BTreeMap<Item, History>>,
    events: broadcast::Sender<Event>,
    announcements: mpsc::UnboundedSender<Announcement>,
    notices: mpsc::UnboundedSender<Notice>,
}

struct State {
    registry: Registry,
    excluded: BTreeMap<ServerId, (String, String)>,
    health: Health,
    /// Produced while handling a message, sent after it.
    events: Vec<Event>,
    announcements: Vec<Announcement>,
    notices: Vec<Notice>,
}

impl State {
    async fn run(mut self, mut rx: mpsc::Receiver<Msg>, publish: Publish) {
        while let Some(msg) = rx.recv().await {
            let health_changed = matches!(msg, Msg::Health { .. });
            let persist = self.handle(msg, now());
            // Routing first; saving to disk must not delay it.
            publish.routes.publish(self.routes());
            publish.view.send_replace(Arc::new(self.view()));
            for announcement in self.announcements.drain(..) {
                let _ = publish.announcements.send(announcement);
            }
            for notice in self.notices.drain(..) {
                let _ = publish.notices.send(notice);
            }
            for event in self.events.drain(..) {
                // No subscriber is fine.
                let _ = publish.events.send(event);
            }
            if persist {
                publish.records.send_replace(self.registry.table().records());
            }
            if health_changed {
                publish.history.send_if_modified(|history| {
                    let changed = history != self.health.history();
                    *history = self.health.history().clone();
                    changed
                });
            }
        }
    }

    /// Applies `msg`. Returns whether the table changed and must be saved.
    fn handle(&mut self, msg: Msg, now: u64) -> bool {
        match msg {
            Msg::Health { item, check } => {
                let was_ok = self.health.is_ok(item);
                let failing_cause = match &check {
                    Check::Failing { cause } => Some(cause.clone()),
                    Check::Ok => None,
                };
                if let Some(notice) = self.health.report(item, check) {
                    tracing::warn!(
                        ?item,
                        cause = %notice.cause,
                        fix = item.fix(),
                        "a part of jiyu that worked has stopped working"
                    );
                    self.notices.push(notice);
                }
                let name = item_name(item).to_owned();
                match (was_ok, failing_cause) {
                    (Some(false), None) => self.events.push(Event::Recovered { item: name }),
                    (None | Some(true), Some(cause)) => {
                        self.events.push(Event::Problem { item: name, cause });
                    }
                    _ => {}
                }
                false
            }
            Msg::Up {
                id,
                placement,
                upstream,
                process_name,
                announce,
            } => {
                self.excluded.remove(&id);
                let assigned = self.registry.up(id, placement, upstream, process_name, now);
                let url = url(&assigned.name);
                if assigned.first {
                    tracing::info!(%url, pid = id.pid, port = id.port, "assigned a new URL");
                    if announce {
                        self.announcements.push(Announcement {
                            url: url.clone(),
                            host: assigned.name.host(TLD),
                            upstream,
                        });
                    }
                } else {
                    tracing::info!(%url, pid = id.pid, port = id.port, "server is back");
                }
                for record in assigned.reclaimed {
                    tracing::info!(url = %url_of(&record), "reclaimed a stopped URL over the limit");
                    self.events.push(Event::Reclaimed { url: url_of(&record) });
                }
                self.events.push(Event::Assigned {
                    url,
                    first: assigned.first,
                });
                true
            }
            Msg::Down { id } => {
                self.excluded.remove(&id);
                match self.registry.down(id, now) {
                    Some(running) => {
                        let url = url(&running.name);
                        tracing::info!(%url, "server stopped");
                        self.events.push(Event::Stopped { url });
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
                    self.events.push(Event::Reclaimed { url: url_of(record) });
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
        let health = self
            .health
            .statuses()
            .into_iter()
            .map(|s| HealthStatus {
                item: item_name(s.item).to_owned(),
                ok: s.ok,
                cause: s.cause,
                fix: s.fix,
                declined: s.declined,
                lost: s.lost,
            })
            .collect();
        Servers {
            running,
            stopped,
            excluded,
            health,
        }
    }
}

/// How an item is named to the user.
pub fn item_name(item: Item) -> &'static str {
    match item {
        Item::Trust => "trust",
        Item::StandardPorts => "standard ports",
        Item::Autostart => "start at login",
        Item::Notifications => "notifications",
        Item::ShellHook => "shell hook",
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
            health: Health::default(),
            events: Vec::new(),
            announcements: Vec::new(),
            notices: Vec::new(),
        }
    }

    #[test]
    fn only_new_urls_of_servers_started_later_are_announced() {
        let mut state = state();
        state.handle(up(1, "main"), 1);
        assert_eq!(state.announcements.len(), 1);
        assert_eq!(state.announcements[0].url, "https://main.shop.localhost");
        assert_eq!(state.announcements[0].host, "main.shop.localhost");

        // The same URL again, after a restart, is not announced.
        state.handle(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        );
        state.handle(up(2, "main"), 3);
        assert_eq!(state.announcements.len(), 1);

        // A new URL for a server already running when the daemon started is not either.
        let Msg::Up {
            id,
            placement,
            upstream,
            process_name,
            ..
        } = up(3, "fix")
        else {
            unreachable!()
        };
        state.handle(
            Msg::Up {
                id,
                placement,
                upstream,
                process_name,
                announce: false,
            },
            4,
        );
        assert_eq!(state.announcements.len(), 1);
    }

    #[test]
    fn events_follow_what_happened() {
        let mut state = state();
        state.handle(up(1, "main"), 1);
        state.handle(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        );
        let failing = Check::Failing {
            cause: "untrusted".into(),
        };
        state.handle(
            Msg::Health {
                item: Item::Trust,
                check: failing,
            },
            3,
        );
        state.handle(
            Msg::Health {
                item: Item::Trust,
                check: Check::Ok,
            },
            4,
        );
        assert_eq!(
            state.events,
            [
                Event::Assigned {
                    url: "https://main.shop.localhost".into(),
                    first: true
                },
                Event::Stopped {
                    url: "https://main.shop.localhost".into()
                },
                Event::Problem {
                    item: "trust".into(),
                    cause: "untrusted".into()
                },
                Event::Recovered { item: "trust".into() },
            ]
        );
    }

    #[test]
    fn the_view_carries_the_degradation_table() {
        let mut state = state();
        state.handle(
            Msg::Health {
                item: Item::Trust,
                check: Check::Failing {
                    cause: "not trusted".into(),
                },
            },
            1,
        );
        let health = state.view().health;
        assert_eq!(health.len(), 1);
        assert_eq!(health[0].item, "trust");
        assert_eq!(health[0].fix.as_deref(), Some("jiyu trust"));
    }

    fn up(pid: u32, branch: &str) -> Msg {
        Msg::Up {
            id: ServerId {
                pid,
                port: 3000 + u16::try_from(pid).unwrap(),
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
            announce: true,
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
