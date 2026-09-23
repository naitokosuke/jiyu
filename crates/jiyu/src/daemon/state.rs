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
use jiyu_core::routes::{Route, Routes};
use jiyu_core::server::{Placement, ServerId, Upstream};
use jiyu_core::table::{Key, Record};
use jiyu_proxy::SharedRoutes;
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
    /// Tie a port to a directory, or untie one (ADR 0024). The core owns
    /// the ties so that the file has one writer.
    Ports {
        change: jiyu_api::PortChange,
        /// The ties that remain, for the command that asked.
        answer: tokio::sync::oneshot::Sender<Vec<jiyu_api::TiedPort>>,
    },
    /// What the user accepted or turned down. A part they turned down stops
    /// being announced at once, rather than at the next restart.
    Declined { items: Vec<Item>, declined: bool },
}

/// Why a dev server gets no URL while jiyu does not have the standard
/// ports, as `jiyu ls --all` shows it.
pub const NO_STANDARD_PORTS: &str =
    "jiyu does not have ports 80 and 443, so a URL for it would reach nothing";

/// A dev server found while jiyu had no URL to give it (ADR 0006).
///
/// The detector reports a server once, when it appears (ADR 0007), so the
/// core keeps what it was told: the ports coming back have to name these
/// servers without the user restarting anything they are running
/// (requirements: 使用ポート).
struct Withheld {
    placement: Placement,
    upstream: Upstream,
    process_name: String,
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
    /// The ports tied by hand, for detection to read and for one task to
    /// keep on disk.
    pub tied_ports: watch::Receiver<Arc<crate::registered::Ports>>,
    pub choices: watch::Receiver<std::collections::BTreeSet<Item>>,
    /// Everything that happens, for `jiyu watch`. A slow subscriber may miss
    /// events and should read the view again (docs/design/README.md).
    pub events: broadcast::Sender<Event>,
    /// First assignments, which must not be missed.
    pub announcements: mpsc::UnboundedReceiver<Announcement>,
    /// Parts of jiyu that worked and stopped, to be notified once.
    pub notices: mpsc::UnboundedReceiver<Notice>,
}

pub fn spawn(registry: Registry, health: Health) -> Handles {
    spawn_with(registry, health, crate::registered::Ports::default())
}

pub fn spawn_with(registry: Registry, health: Health, ports: crate::registered::Ports) -> Handles {
    let (tx, rx) = mpsc::channel(256);
    let state = State {
        registry,
        excluded: BTreeMap::new(),
        withheld: BTreeMap::new(),
        health,
        ports,
        ports_changed: false,
        choices_changed: false,
        events: Vec::new(),
        announcements: Vec::new(),
        notices: Vec::new(),
    };
    let routes = jiyu_proxy::routes::shared(state.routes());
    let (view_tx, view) = watch::channel(Arc::new(state.view()));
    let (records_tx, records) = watch::channel(state.registry.table().records());
    let (history_tx, health_history) = watch::channel(state.health.history().clone());
    let (ports_tx, tied_ports) = watch::channel(Arc::new(state.ports.clone()));
    let (choices_tx, choices) = watch::channel(state.health.declined().clone());
    let (events, _) = broadcast::channel(256);
    let (announce_tx, announcements) = mpsc::unbounded_channel();
    let (notice_tx, notices) = mpsc::unbounded_channel();
    let publish = Publish {
        routes: routes.clone(),
        view: view_tx,
        records: records_tx,
        history: history_tx,
        ports: ports_tx,
        choices: choices_tx,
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
        tied_ports,
        choices,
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
    /// The ties and the declined items, for detection to read and for one
    /// task to write to disk.
    ports: watch::Sender<Arc<crate::registered::Ports>>,
    choices: watch::Sender<std::collections::BTreeSet<Item>>,
    events: broadcast::Sender<Event>,
    announcements: mpsc::UnboundedSender<Announcement>,
    notices: mpsc::UnboundedSender<Notice>,
}

struct State {
    registry: Registry,
    excluded: BTreeMap<ServerId, (String, String)>,
    /// Dev servers that would have a URL if jiyu had the standard ports.
    withheld: BTreeMap<ServerId, Withheld>,
    health: Health,
    /// Ports tied to a directory by hand, and whether they changed while
    /// this message was handled.
    ports: crate::registered::Ports,
    ports_changed: bool,
    choices_changed: bool,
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
            if health_changed || self.choices_changed {
                publish.history.send_if_modified(|history| {
                    let changed = history != self.health.history();
                    *history = self.health.history().clone();
                    changed
                });
            }
            if std::mem::take(&mut self.choices_changed) {
                publish.choices.send_replace(self.health.declined().clone());
            }
            if std::mem::take(&mut self.ports_changed) {
                publish.ports.send_replace(Arc::new(self.ports.clone()));
            }
        }
    }

    /// Applies `msg`. Returns whether the table changed and must be saved.
    fn handle(&mut self, msg: Msg, now: u64) -> bool {
        match msg {
            Msg::Ports { change, answer } => {
                apply(&mut self.ports, change);
                let _ = answer.send(tied(&self.ports));
                self.ports_changed = true;
                false
            }
            Msg::Declined { items, declined } => {
                self.health.set_declined(&items, declined);
                self.choices_changed = true;
                false
            }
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
                // The standard ports coming back is what makes a URL worth
                // handing out again, and the dev servers refused a name
                // meanwhile are still running: nothing would report them a
                // second time (ADR 0007), so the core names them here.
                item == Item::StandardPorts && self.assigns_urls() && self.assign_withheld(now)
            }
            Msg::Up {
                id,
                placement,
                upstream,
                process_name,
                announce,
            } => {
                self.excluded.remove(&id);
                if !self.assigns_urls() {
                    tracing::info!(
                        pid = id.pid,
                        port = id.port,
                        "no URL for this server: jiyu does not have ports 80 and 443"
                    );
                    self.withheld.insert(
                        id,
                        Withheld {
                            placement,
                            upstream,
                            process_name,
                        },
                    );
                    return false;
                }
                self.assign(id, placement, upstream, process_name, announce, now)
            }
            Msg::Down { id } => {
                self.excluded.remove(&id);
                self.withheld.remove(&id);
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
                self.withheld.remove(&id);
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

    /// Gives `id` its name, keeping the one it already had. Returns whether
    /// the table changed and must be saved.
    fn assign(
        &mut self,
        id: ServerId,
        placement: Placement,
        upstream: Upstream,
        process_name: String,
        announce: bool,
        now: u64,
    ) -> bool {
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

    /// Whether a URL handed out now would reach anything.
    ///
    /// Without ports 80 and 443 it would not: the URL carries no port
    /// number, and nothing delivers it to the port the proxy fell back to
    /// (ADR 0006). Handing one out anyway, opening it in a browser and
    /// raising a notification for it is worse than saying jiyu has no URL
    /// to give (requirements: 既知の制約とリスク). The degradation table is
    /// where the answer already lives, so the core reads it there rather
    /// than being told the same thing twice.
    ///
    /// A user who turned the standard ports down in `jiyu init` counts the
    /// same. That choice is about what jiyu may ask of the machine, not
    /// about being handed URLs that cannot work.
    fn assigns_urls(&self) -> bool {
        self.health.is_ok(Item::StandardPorts) != Some(false)
    }

    /// Names every server held back while the standard ports were missing.
    ///
    /// None of them is announced: they were all running before jiyu could
    /// name them, which is the case ADR 0018 lists rather than announces,
    /// and a browser tab for each at once is not what the user asked for.
    fn assign_withheld(&mut self, now: u64) -> bool {
        let mut saved = false;
        for (id, server) in std::mem::take(&mut self.withheld) {
            saved |= self.assign(
                id,
                server.placement,
                server.upstream,
                server.process_name,
                false,
                now,
            );
        }
        saved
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
                    // Whoever prints the list reads the worktree for this,
                    // so that the daemon never polls for it (#95).
                    branch_now: None,
                    // The proxy is what saw the host check, so the control
                    // API fills this in as it answers (#104).
                    rejected: None,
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
        // A server held back for want of the standard ports belongs with the
        // ones jiyu decided not to name: it is listening, it has no URL, and
        // the list is where the reason is said per process.
        let withheld = self.withheld.iter().map(|(id, server)| ExcludedServer {
            pid: id.pid,
            port: id.port,
            process_name: server.process_name.clone(),
            reason: NO_STANDARD_PORTS.to_owned(),
        });
        let excluded = self
            .excluded
            .iter()
            .map(|(id, (process_name, reason))| ExcludedServer {
                pid: id.pid,
                port: id.port,
                process_name: process_name.clone(),
                reason: reason.clone(),
            })
            .chain(withheld)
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

/// Applies one change to the ties.
fn apply(ports: &mut crate::registered::Ports, change: jiyu_api::PortChange) {
    match change {
        jiyu_api::PortChange::Tie { port, dir } => {
            ports.add(port, dir);
        }
        jiyu_api::PortChange::Untie { port } => {
            ports.remove(port);
        }
        jiyu_api::PortChange::UntieAll { dir } => {
            ports.remove_all_in(&dir);
        }
    }
}

pub(crate) fn tied(ports: &crate::registered::Ports) -> Vec<jiyu_api::TiedPort> {
    ports
        .ports
        .iter()
        .map(|entry| jiyu_api::TiedPort {
            port: entry.port,
            dir: entry.dir.clone(),
        })
        .collect()
}

/// How an item is named to the user.
pub fn item_name(item: Item) -> &'static str {
    match item {
        Item::Trust => "trust",
        Item::StandardPorts => "standard ports",
        Item::Autostart => "start at login",
        Item::Notifications => "notifications",
        Item::ShellHook => "shell hook",
        Item::NameResolution => "name resolution",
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
        .map_or(0, |d| d.as_secs())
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
            withheld: BTreeMap::new(),
            health: Health::default(),
            ports: crate::registered::Ports::default(),
            ports_changed: false,
            choices_changed: false,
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

    /// A URL without a port number reaches nothing while jiyu is on the
    /// fallback ports, so it is not given out, opened, or announced — and
    /// the names already in the table are left where they are (#106).
    #[test]
    fn no_url_is_given_out_while_the_standard_ports_are_missing() {
        let mut state = state();
        state.handle(standard_ports(Check::Ok), 1);
        state.handle(up(1, "main"), 1);
        state.handle(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        );
        state.announcements.clear();
        state.events.clear();

        state.handle(
            standard_ports(health_failing("launchd did not hand over ports 80 and 443")),
            3,
        );
        // Nothing to save: the table is not touched while no URL is given out.
        assert!(!state.handle(up(2, "fix"), 4));
        assert!(state.announcements.is_empty(), "no URL is announced or opened");
        assert!(
            !state.events.iter().any(|e| matches!(e, Event::Assigned { .. })),
            "{:?}",
            state.events
        );

        let view = state.view();
        assert!(view.running.is_empty(), "no URL is listed");
        assert_eq!(view.excluded.len(), 1);
        assert_eq!(view.excluded[0].pid, 2);
        assert_eq!(view.excluded[0].reason, NO_STANDARD_PORTS);
        // The name given before the ports went missing is the user's and
        // stays in the table (ADR 0017).
        assert_eq!(view.stopped.len(), 1);
        assert_eq!(view.stopped[0].url, "https://main.shop.localhost");
    }

    /// Whoever frees the ports does not then have to restart the dev
    /// servers: the core names them itself (#106).
    #[test]
    fn the_ports_coming_back_names_the_servers_held_back() {
        let mut state = state();
        state.handle(standard_ports(health_failing("no ports 80 and 443")), 1);
        state.handle(up(1, "main"), 2);
        assert!(state.view().running.is_empty());

        assert!(state.handle(standard_ports(Check::Ok), 3), "the table is saved");
        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(view.running[0].url, "https://main.shop.localhost");
        assert!(view.excluded.is_empty());
        // The server was running before jiyu could name it, so its URL is
        // listed rather than opened in a browser (ADR 0018).
        assert!(state.announcements.is_empty(), "{:?}", state.announcements);
    }

    fn standard_ports(check: Check) -> Msg {
        Msg::Health {
            item: Item::StandardPorts,
            check,
        }
    }

    fn health_failing(cause: &str) -> Check {
        Check::Failing {
            cause: cause.to_owned(),
        }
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
