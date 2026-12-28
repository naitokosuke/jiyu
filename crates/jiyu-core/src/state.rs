//! The core: the only owner of the daemon's state (docs/design/README.md).
//!
//! It handles one message at a time, so decisions that look at the whole
//! table (numbered suffixes, reclaiming) never race. One step is a function
//! of the state and the message: it touches nothing outside itself and
//! returns what it decided as values ([`Effects`]), which the loop around
//! it — `jiyu::daemon::state`, the only part that holds a channel, a clock
//! or the OS — carries out.
//!
//! The one question the step asks of the world is whether a process is
//! still the one wearing its pid, and it receives the answer as
//! [`State::new`]'s `alive`, the way the name table receives a place's
//! existence.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::approval::{Approvals, Project, Standing};
use crate::health::{Check, Health, Item, Notice};
use crate::name::{Name, Origin};
use crate::ports::Ports;
use crate::registry::{Registry, Running};
use crate::routes::{Route, Routes};
use crate::server::{Placement, ServerId, Upstream};
use crate::table::{Key, Process, Record};
use crate::tld::Tld;
use crate::view::{
    Event, ExcludedServer, HealthStatus, Place, PortChange, RunningServer, Servers, StoppedName, TiedPort,
    Whose,
};

#[derive(Debug)]
pub enum Msg {
    Up {
        id: ServerId,
        /// Boxed because it is far the largest thing said to the core, and
        /// every message in the channel is as big as the largest.
        seen: Box<Seen>,
        /// False for servers already running when the daemon started; their
        /// URLs are listed, not announced (ADR 0018).
        announce: bool,
    },
    Down {
        id: ServerId,
    },
    Excluded {
        id: ServerId,
        process_name: String,
        reason: String,
        whose: Whose,
    },
    Reclaim {
        keys: Vec<Key>,
    },
    Health {
        item: Item,
        check: Check,
    },
    Declined {
        items: Vec<Item>,
        declined: bool,
    },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub persist: bool,
    pub choices_changed: bool,
    pub events: Vec<Event>,
    pub announcements: Vec<Announcement>,
    pub notices: Vec<Notice>,
}

pub const NO_STANDARD_PORTS: &str =
    "jiyu does not have ports 80 and 443, so a URL for it would reach nothing";

#[derive(Clone, Debug)]
pub struct Seen {
    pub placement: Placement,
    pub upstream: Upstream,
    pub process_name: String,
    pub process: Option<Process>,
    pub run: Option<Process>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announcement {
    pub url: String,
    pub host: String,
    pub upstream: Upstream,
}

#[derive(Clone)]
pub struct State {
    registry: Registry,
    excluded: BTreeMap<ServerId, (String, String, Whose)>,
    /// The detector reports a server once, when it appears (ADR 0007), so
    /// the core keeps what it was told: the ports coming back have to name
    /// these servers without the user restarting anything they are running
    /// (requirements: 使用ポート).
    withheld: BTreeMap<ServerId, Seen>,
    health: Health,
    ports: Ports,
    approvals: Approvals,
    alive: fn(Process) -> bool,
    tld: Tld,
}

impl State {
    pub fn new(
        registry: Registry,
        health: Health,
        ports: Ports,
        approvals: Approvals,
        alive: fn(Process) -> bool,
    ) -> Self {
        Self {
            registry,
            excluded: BTreeMap::new(),
            withheld: BTreeMap::new(),
            health,
            ports,
            approvals,
            alive,
            tld: Tld::default(),
        }
    }

    #[must_use]
    pub fn with_tld(mut self, tld: Tld) -> Self {
        self.tld = tld;
        self
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn health(&self) -> &Health {
        &self.health
    }

    pub fn ports(&self) -> &Ports {
        &self.ports
    }

    pub fn approvals(&self) -> &Approvals {
        &self.approvals
    }

    pub fn change_ports(&mut self, change: PortChange) -> Vec<TiedPort> {
        self.ports.apply(change);
        tied(&self.ports)
    }

    pub fn approve(&mut self, project: &Project, rewritten_from: Option<&str>, now: u64) -> Standing {
        if self
            .approvals
            .apply(project.clone(), rewritten_from.map(str::to_owned), now)
        {
            tracing::info!(root = %project.root.display(), "approved the project config");
        }
        self.approvals.standing(project)
    }

    pub fn reserve(
        &mut self,
        mark: Process,
        command: String,
        placement: Placement,
        now: u64,
    ) -> (Result<crate::view::Reserved, crate::view::NotReserved>, Effects) {
        let tld = self.tld;
        let mut effects = Effects::default();
        if !self.assigns_urls() {
            tracing::warn!(
                pid = mark.pid,
                "held no URL for a run that is starting: jiyu does not have ports 80 and 443"
            );
            return (Err(crate::view::NotReserved::NoStandardPorts), effects);
        }
        self.sweep_reserved(None);
        let reserved = match self.registry.reserve(mark, command, placement, now) {
            Ok(reserved) => reserved,
            Err(full) => {
                tracing::warn!(pid = mark.pid, %full, "held no URL for a run that is starting");
                return (Err(crate::view::NotReserved::TableFull), effects);
            }
        };
        let url = url(tld, &reserved.name);
        tracing::info!(%url, pid = mark.pid, "held a URL for a run that is starting");
        // Neither the held row nor a swept one is on disk, so the
        // file changes only where making room took a kept name.
        effects.persist = !reserved.reclaimed.is_empty();
        announce_reclaimed(tld, &reserved.reclaimed, Reclaimed::OverTheLimit, &mut effects);
        let answer = crate::view::Reserved {
            host: reserved.name.host(tld.as_str()),
            url,
        };
        (Ok(answer), effects)
    }

    pub fn step(&mut self, msg: Msg, now: u64) -> Effects {
        let tld = self.tld;
        let mut effects = Effects::default();
        match msg {
            Msg::Declined { items, declined } => {
                self.health.set_declined(&items, declined);
                effects.choices_changed = true;
            }
            Msg::Health { item, check } => {
                let was_ok = self.health.is_ok(item);
                let failing_cause = match &check {
                    Check::Failing { cause } | Check::TurnedOff { cause } => Some(cause.clone()),
                    Check::Ok => None,
                };
                if let Some(notice) = self.health.report(item, check) {
                    tracing::warn!(
                        item = item.title(),
                        cause = %notice.cause,
                        fix = item.fix(),
                        "a part of jiyu that worked has stopped working"
                    );
                    effects.notices.push(notice);
                }
                let name = item.name().to_owned();
                match (was_ok, failing_cause) {
                    (Some(false), None) => effects.events.push(Event::Recovered { item: name }),
                    (None | Some(true), Some(cause)) => {
                        effects.events.push(Event::Problem { item: name, cause });
                    }
                    _ => {}
                }
                if item == Item::StandardPorts && self.assigns_urls() {
                    effects.persist = self.assign_withheld(now, &mut effects);
                }
            }
            Msg::Up { id, seen, announce } => {
                self.excluded.remove(&id);
                if !self.assigns_urls() {
                    tracing::info!(
                        pid = id.pid,
                        port = id.port,
                        "no URL for this server: jiyu does not have ports 80 and 443"
                    );
                    self.withheld.insert(id, *seen);
                    return effects;
                }
                self.sweep_reserved(seen.run);
                effects.persist = self.assign(id, *seen, announce, now, &mut effects);
            }
            Msg::Down { id } => {
                self.excluded.remove(&id);
                self.withheld.remove(&id);
                match self.registry.down(id, now) {
                    // Another process of the same server still holds the
                    // port, so the URL never stopped answering and saying
                    // it stopped would be false (#130).
                    Some(stopped) if !stopped.last => {
                        tracing::debug!(
                            url = %url(tld, &stopped.running.name),
                            pid = id.pid,
                            "one process of this server stopped; others still hold its port"
                        );
                    }
                    Some(stopped) => {
                        let url = url(tld, &stopped.running.name);
                        tracing::info!(%url, "server stopped");
                        effects.events.push(Event::Stopped { url });
                        effects.persist = true;
                    }
                    None => {}
                }
            }
            Msg::Excluded {
                id,
                process_name,
                reason,
                whose,
            } => {
                tracing::debug!(pid = id.pid, port = id.port, %process_name, %reason, "not assigning a URL");
                self.withheld.remove(&id);
                self.excluded.insert(id, (process_name, reason, whose));
            }
            Msg::Reclaim { keys } => {
                let reclaimed = self.registry.reclaim(|key| keys.contains(key));
                announce_reclaimed(tld, &reclaimed, Reclaimed::PlaceGone, &mut effects);
                effects.persist = !reclaimed.is_empty();
            }
        }
        effects
    }

    fn sweep_reserved(&mut self, carried: Option<Process>) {
        let tld = self.tld;
        let alive = self.alive;
        let withheld = &self.withheld;
        let ended = self.registry.sweep_reserved(|mark| {
            alive(mark) || carried == Some(mark) || withheld.values().any(|seen| seen.run == Some(mark))
        });
        for record in ended {
            tracing::debug!(url = %url_of(tld, &record), "the run this URL was held for ended without listening");
        }
    }

    fn assign(&mut self, id: ServerId, seen: Seen, announce: bool, now: u64, effects: &mut Effects) -> bool {
        let upstream = seen.upstream;
        let behind = crate::registry::Behind {
            process: seen.process,
            run: seen.run,
        };
        let up = match self
            .registry
            .up(id, behind, seen.placement, upstream, seen.process_name, now)
        {
            Ok(up) => up,
            Err(full) => {
                tracing::warn!(pid = id.pid, port = id.port, %full, "not assigning a URL");
                return false;
            }
        };
        let assigned = up.assigned;
        let tld = self.tld;
        let url = url(tld, &assigned.name);
        // (#130). Whether the row is saved is the registry's to say: the
        // table moved for a process it had not recorded, and did not for
        // one reported twice (#219).
        if up.joined {
            tracing::debug!(%url, pid = id.pid, port = id.port, "another process of this server is listening too");
            return up.changed;
        }
        if assigned.first {
            tracing::info!(%url, pid = id.pid, port = id.port, "assigned a new URL");
            if announce {
                effects.announcements.push(Announcement {
                    url: url.clone(),
                    host: assigned.name.host(tld.as_str()),
                    upstream,
                });
            }
        } else {
            tracing::info!(%url, pid = id.pid, port = id.port, "server is back");
        }
        announce_reclaimed(tld, &assigned.reclaimed, Reclaimed::OverTheLimit, effects);
        effects.events.push(Event::Assigned {
            url,
            first: assigned.first,
        });
        up.changed
    }

    /// Without ports 80 and 443 it would not: the URL carries no port
    /// number, and nothing delivers it to the port the proxy fell back to
    /// (ADR 0006). Handing one out anyway, opening it in a browser and
    /// raising a notification for it is worse than saying jiyu has no URL
    /// to give (requirements: 既知の制約とリスク). The degradation table is
    /// where the answer already lives, so the core reads it there rather
    /// than being told the same thing twice.
    fn assigns_urls(&self) -> bool {
        self.health.is_ok(Item::StandardPorts) != Some(false)
    }

    /// None of them is announced: they were all running before jiyu could
    /// name them, which is the case ADR 0018 lists rather than announces,
    /// and a browser tab for each at once is not what the user asked for.
    fn assign_withheld(&mut self, now: u64, effects: &mut Effects) -> bool {
        self.sweep_reserved(None);
        let mut saved = false;
        for (id, server) in std::mem::take(&mut self.withheld) {
            saved |= self.assign(id, server, false, now, effects);
        }
        saved
    }

    pub fn routes(&self) -> Routes {
        let tld = self.tld;
        let running = self.registry.running().map(|(id, running)| {
            let route = Route::Running {
                upstream: running.upstream,
                pid: id.pid,
            };
            (running.name.host(tld.as_str()), route)
        });
        let stopped = self
            .registry
            .table()
            .iter()
            .filter(|(_, entry)| !entry.running)
            .map(|(_, entry)| (entry.name.host(tld.as_str()), Route::Stopped));
        stopped.chain(running).collect()
    }

    fn running_servers(&self) -> Vec<RunningServer> {
        let tld = self.tld;
        let mut by_server: BTreeMap<&Key, Vec<(&ServerId, &Running)>> = BTreeMap::new();
        for (id, running) in self.registry.running() {
            by_server.entry(&running.key).or_default().push((id, running));
        }
        let table = self.registry.table();
        let taken: std::cell::OnceCell<HashSet<&Name>> = std::cell::OnceCell::new();
        let mut running_rows: Vec<(&Key, &Name)> = table
            .iter()
            .filter(|(_, entry)| entry.running)
            .map(|(key, entry)| (key, &entry.base))
            .collect();
        running_rows.sort_by(|a, b| a.0.cmp(b.0));
        let base_of = |key: &Key| match running_rows.binary_search_by(|(row, _)| (*row).cmp(key)) {
            Ok(at) => running_rows[at].1,
            Err(_) => &table.get(key).expect("a running key is in the table").base,
        };
        by_server
            .into_values()
            .map(|mut processes| {
                processes.sort_by_key(|(id, running)| (running.since, id.pid));
                let (id, running) = processes[0];
                let base = base_of(&running.key);
                let mut pids: Vec<u32> = processes.iter().map(|(id, _)| id.pid).collect();
                pids.sort_unstable();
                RunningServer {
                    url: url(tld, &running.name),
                    collides_with: (base != &running.name
                        && taken
                            .get_or_init(|| table.iter().map(|(_, entry)| &entry.name).collect())
                            .contains(base))
                    .then(|| url(tld, base)),
                    branch_now: None,
                    rejected: None,
                    refused_upgrade: None,
                    network_url: None,
                    place: place(&running.key, Some(&running.origin), base),
                    pid: id.pid,
                    pids,
                    port: id.port,
                    process_name: running.process_name.clone(),
                }
            })
            .collect()
    }

    pub fn view(&self) -> Servers {
        let tld = self.tld;
        let running = self.running_servers();
        let stopped = self
            .registry
            .table()
            .iter()
            .filter(|(_, entry)| !entry.running)
            .map(|(key, entry)| StoppedName {
                url: url(tld, &entry.name),
                place: place(key, None, &entry.base),
                last_used: entry.last_used,
            })
            .collect();
        let withheld = self.withheld.iter().map(|(id, server)| ExcludedServer {
            pid: id.pid,
            port: id.port,
            process_name: server.process_name.clone(),
            reason: NO_STANDARD_PORTS.to_owned(),
            whose: Whose::User,
        });
        let excluded = self
            .excluded
            .iter()
            .map(|(id, (process_name, reason, whose))| ExcludedServer {
                pid: id.pid,
                port: id.port,
                process_name: process_name.clone(),
                reason: reason.clone(),
                whose: *whose,
            })
            .chain(withheld)
            .collect();
        let health = self
            .health
            .statuses()
            .into_iter()
            .map(|s| HealthStatus {
                item: s.item.name().to_owned(),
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
            // Settled once at the daemon's start, outside the core, and
            // put on the answer where it is written (`jiyu::daemon::api`).
            reserved: Vec::new(),
            // Read off the project files when the list is asked for, as the
            // checked-out branch is (`jiyu::daemon::api`).
            reapprove: Vec::new(),
            unapproved: Vec::new(),
            // Kept by the part that shares the names, which owns the
            // sockets and the announcements (`jiyu::daemon::network`).
            network: None,
        }
    }
}

pub fn tied(ports: &Ports) -> Vec<TiedPort> {
    ports
        .ports
        .iter()
        .map(|entry| TiedPort {
            port: entry.port,
            dir: entry.dir.clone(),
        })
        .collect()
}

impl From<TiedPort> for crate::ports::Entry {
    fn from(tied: TiedPort) -> Self {
        Self {
            port: tied.port,
            dir: tied.dir,
        }
    }
}

pub fn url(tld: Tld, name: &Name) -> String {
    let mut url = String::from("https://");
    name.push_host(&mut url, tld.as_str());
    url
}

fn url_of(tld: Tld, record: &Record) -> String {
    url(tld, &record.entry.name)
}

/// Why the names were taken back, for the log. tracing takes only a
/// literal message, so the caller picks one rather than passing text.
#[derive(Clone, Copy)]
enum Reclaimed {
    OverTheLimit,
    PlaceGone,
}

fn announce_reclaimed(tld: Tld, records: &[Record], why: Reclaimed, effects: &mut Effects) {
    for record in records {
        let url = url_of(tld, record);
        match why {
            Reclaimed::OverTheLimit => tracing::info!(%url, "reclaimed a stopped URL over the limit"),
            Reclaimed::PlaceGone => {
                tracing::info!(%url, "reclaimed a URL whose worktree, branch, or directory is gone");
            }
        }
        let why = match why {
            Reclaimed::OverTheLimit => crate::view::Reclaim::OverTheLimit,
            Reclaimed::PlaceGone => crate::view::Reclaim::PlaceGone,
        };
        effects.events.push(Event::Reclaimed { url, why: Some(why) });
    }
}

/// Git the repository is read back from its last label, which is the
/// normalized repository name.
fn place(key: &Key, origin: Option<&Origin>, base: &Name) -> Place {
    let repo = match origin {
        Some(Origin::Git { repo, .. }) => Some(repo.clone()),
        Some(Origin::Plain { .. }) => None,
        None => key.place.worktree.as_ref().and(base.labels().last().cloned()),
    };
    Place {
        worktree: key.place.worktree.as_deref().map(display),
        repo,
        branch: key.place.branch.clone(),
        dir: display(&key.place.dir),
    }
}

fn display(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::server::Scheme;
    use crate::table::Table;

    use super::*;

    pub(super) fn state() -> State {
        State::new(
            Registry::new(Table::new()),
            Health::default(),
            Ports::default(),
            Approvals::default(),
            |_| true,
        )
    }

    #[derive(Default)]
    struct Log {
        events: Vec<Event>,
        announcements: Vec<Announcement>,
    }

    impl Log {
        fn take(&mut self, effects: Effects) -> Effects {
            self.events.extend(effects.events.iter().cloned());
            self.announcements.extend(effects.announcements.iter().cloned());
            effects
        }
    }

    #[test]
    fn ties_sent_over_the_api_come_back_as_the_same_entries() {
        let mut ports = Ports::default();
        ports.add(3000, PathBuf::from("/src/shop"));
        ports.add(8080, PathBuf::from("/src/blog"));

        let back: Vec<crate::ports::Entry> = tied(&ports).into_iter().map(Into::into).collect();
        assert_eq!(back, ports.ports);
    }

    #[test]
    fn every_name_ends_in_the_tld_the_core_was_given() {
        let mut state = state().with_tld("test".parse().unwrap());
        let mut log = Log::default();
        log.take(state.step(up(1, "main"), 1));
        assert_eq!(log.announcements[0].url, "https://main.shop.test");
        assert_eq!(log.announcements[0].host, "main.shop.test");
        assert_eq!(state.view().running[0].url, "https://main.shop.test");
        assert!(state.routes().get("main.shop.test").is_some());
        assert!(state.routes().get("main.shop.localhost").is_none());
    }

    #[test]
    fn only_new_urls_of_servers_started_later_are_announced() {
        let mut state = state();
        let mut log = Log::default();
        log.take(state.step(up(1, "main"), 1));
        assert_eq!(log.announcements.len(), 1);
        assert_eq!(log.announcements[0].url, "https://main.shop.localhost");
        assert_eq!(log.announcements[0].host, "main.shop.localhost");

        log.take(state.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        ));
        log.take(state.step(up(2, "main"), 3));
        assert_eq!(log.announcements.len(), 1);

        let Msg::Up { id, seen, .. } = up(3, "fix") else {
            unreachable!()
        };
        log.take(state.step(
            Msg::Up {
                id,
                seen,
                announce: false,
            },
            4,
        ));
        assert_eq!(log.announcements.len(), 1);
    }

    #[test]
    fn events_follow_what_happened() {
        let mut state = state();
        let mut log = Log::default();
        log.take(state.step(up(1, "main"), 1));
        log.take(state.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        ));
        let failing = Check::Failing {
            cause: "untrusted".into(),
        };
        log.take(state.step(
            Msg::Health {
                item: Item::Trust,
                check: failing,
            },
            3,
        ));
        log.take(state.step(
            Msg::Health {
                item: Item::Trust,
                check: Check::Ok,
            },
            4,
        ));
        assert_eq!(
            log.events,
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
    fn a_reclaimed_url_says_why_it_was_taken_back() {
        let reasons = |log: &Log| -> Vec<Option<crate::view::Reclaim>> {
            log.events
                .iter()
                .filter_map(|event| match event {
                    Event::Reclaimed { why, .. } => Some(*why),
                    _ => None,
                })
                .collect()
        };

        let mut gone = state();
        let mut log = Log::default();
        log.take(gone.step(up(1, "main"), 1));
        log.take(gone.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        ));
        let keys = gone
            .registry
            .table()
            .kept_records()
            .iter()
            .map(|record| record.key.clone())
            .collect();
        log.take(gone.step(Msg::Reclaim { keys }, 3));
        assert_eq!(reasons(&log), [Some(crate::view::Reclaim::PlaceGone)]);

        let mut full = state();
        let mut log = Log::default();
        let capacity = u32::try_from(full.registry.table().capacity()).unwrap();
        for pid in 1..=capacity + 1 {
            let port = 3000 + u16::try_from(pid).unwrap();
            log.take(full.step(up_on(pid, port, &format!("b{pid}")), u64::from(pid) * 2));
            log.take(full.step(
                Msg::Down {
                    id: ServerId { pid, port },
                },
                u64::from(pid) * 2 + 1,
            ));
        }
        assert_eq!(reasons(&log), [Some(crate::view::Reclaim::OverTheLimit)]);
    }

    #[test]
    fn an_approval_is_kept_by_the_core_and_answered_with_where_it_stands() {
        let mut state = state();
        let shop = Project {
            root: PathBuf::from("/src/shop"),
            repository: None,
            digest: "a".into(),
        };
        let rewritten = Project {
            digest: "b".into(),
            ..shop.clone()
        };

        let unapproved = state.approve(&rewritten, Some("a"), 1);
        assert_eq!(unapproved, Standing::Unapproved);
        assert!(state.approvals().approvals.is_empty());

        assert_eq!(state.approve(&shop, None, 2), Standing::Approved);
        assert!(state.approvals().approves(&shop));
        assert_eq!(state.approve(&rewritten, Some("a"), 3), Standing::Approved);
    }

    #[test]
    fn the_view_carries_the_degradation_table() {
        let mut state = state();
        state.step(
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
        up_on(pid, 3000 + u16::try_from(pid).unwrap(), branch)
    }

    #[test]
    fn a_url_held_for_a_run_is_listed_and_then_answered_by_its_dev_server() {
        let mut state = state();
        let mark = Process {
            pid: 7000,
            started_at: 1_789_000_000_000_000,
        };
        let (held, holding) = reserve(&mut state, mark, "pnpm dev", "main", 1);
        assert_eq!(held.url, "https://main.shop.localhost");
        assert_eq!(held.host, "main.shop.localhost");

        let view = state.view();
        assert!(view.running.is_empty());
        assert_eq!(view.stopped.len(), 1);
        assert_eq!(view.stopped[0].url, held.url);
        assert_eq!(state.routes().get(&held.host), Some(Route::Stopped));
        assert!(holding.announcements.is_empty(), "nothing answers on it yet");

        let mut seen = up_on(9001, 5174, "main");
        if let Msg::Up { seen, .. } = &mut seen {
            seen.run = Some(mark);
        }
        let listening = state.step(seen, 9);

        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(view.running[0].url, held.url, "the URL the run was given");
        assert!(view.stopped.is_empty(), "one row, moved to its port");
        assert_eq!(
            listening
                .announcements
                .iter()
                .map(|a| a.url.as_str())
                .collect::<Vec<_>>(),
            [held.url.as_str()],
            "the URL is new, so it is announced once — when it starts answering"
        );
    }

    fn reserve(
        state: &mut State,
        mark: Process,
        command: &str,
        branch: &str,
        now: u64,
    ) -> (crate::view::Reserved, Effects) {
        let Msg::Up { seen, .. } = up_on(mark.pid, 3000, branch) else {
            unreachable!("up_on builds an Up")
        };
        let (reserved, effects) = state.reserve(mark, command.to_owned(), seen.placement, now);
        let Ok(reserved) = reserved else {
            panic!("the core answered with a name: {effects:?}");
        };
        (reserved, effects)
    }

    #[test]
    fn a_run_that_ended_without_listening_leaves_its_name_to_the_next_server() {
        let mut state = State::new(
            Registry::new(Table::new()),
            Health::default(),
            Ports::default(),
            Approvals::default(),
            |process| process.pid != 7000,
        );
        let mark = Process {
            pid: 7000,
            started_at: 1_789_000_000_000_000,
        };
        let (held, _) = reserve(&mut state, mark, "pnpm dev", "main", 1);
        assert_eq!(held.url, "https://main.shop.localhost");

        state.step(up_on(9001, 5173, "main"), 9);
        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(
            view.running[0].url, held.url,
            "the run is gone, so its name is free rather than taken by a row nothing will answer on"
        );
        assert!(view.stopped.is_empty(), "{:?}", view.stopped);
    }

    fn ended_runs() -> State {
        State::new(
            Registry::new(Table::new()),
            Health::default(),
            Ports::default(),
            Approvals::default(),
            |process| process.pid != 7000,
        )
    }

    fn url_on(state: &State, port: u16) -> String {
        let view = state.view();
        let server = view.running.iter().find(|server| server.port == port);
        server.map_or_default(|server| server.url.clone())
    }

    #[test]
    fn a_server_withheld_with_an_ended_runs_mark_still_gets_the_name_it_was_promised() {
        let mut state = ended_runs();
        let mark = Process {
            pid: 7000,
            started_at: 1_789_000_000_000_000,
        };
        let (held, _) = reserve(&mut state, mark, "pnpm dev", "main", 1);
        state.step(standard_ports(health_failing("443 is taken")), 2);
        state.step(up_on(9001, 5173, "main"), 3);
        let mut marked = up_on(9002, 5174, "main");
        if let Msg::Up { seen, .. } = &mut marked {
            seen.run = Some(mark);
        }
        state.step(marked, 4);
        state.step(standard_ports(Check::Ok), 5);

        assert_eq!(
            url_on(&state, 5174),
            held.url,
            "the run's own server keeps its name"
        );
        assert_ne!(url_on(&state, 5173), held.url);
    }

    #[test]
    fn a_run_still_starting_keeps_its_name_from_another_server_in_its_place() {
        let mut state = ended_runs();
        let mark = Process {
            pid: 7001,
            started_at: 1_789_000_000_000_000,
        };
        let (held, _) = reserve(&mut state, mark, "pnpm dev", "main", 1);
        state.step(up_on(9001, 5173, "main"), 2);
        assert_ne!(
            url_on(&state, 5173),
            held.url,
            "the run is alive, so its name waits for it"
        );
    }

    #[test]
    fn a_withheld_server_without_the_mark_takes_the_name_of_a_run_that_ended() {
        let mut state = ended_runs();
        let mark = Process {
            pid: 7000,
            started_at: 1_789_000_000_000_000,
        };
        let (held, _) = reserve(&mut state, mark, "pnpm dev", "main", 1);
        state.step(standard_ports(health_failing("443 is taken")), 2);
        state.step(up_on(9001, 5173, "main"), 3);
        state.step(standard_ports(Check::Ok), 4);

        assert_eq!(
            url_on(&state, 5173),
            held.url,
            "nothing carries the mark any more"
        );
        assert!(state.view().stopped.is_empty(), "{:?}", state.view().stopped);
    }

    #[test]
    fn view_shows_running_suffixed_stopped_and_excluded() {
        let mut state = state();
        state.step(up(1, "fix/cart"), 1);
        state.step(up(2, "fix_cart"), 1);
        state.step(up(3, "main"), 1);
        state.step(
            Msg::Down {
                id: ServerId { pid: 3, port: 3003 },
            },
            2,
        );
        let excluded = Msg::Excluded {
            id: ServerId { pid: 9, port: 5432 },
            process_name: "postgres".into(),
            reason: "known non-HTTP service (postgres)".into(),
            whose: Whose::System,
        };
        assert!(!state.step(excluded, 2).persist);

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
            view.running[1].collides_with.as_deref(),
            Some("https://fix-cart.shop.localhost")
        );
        assert_eq!(view.running[0].place.repo.as_deref(), Some("shop"));
        assert_eq!(view.stopped.len(), 1);
        assert_eq!(view.stopped[0].url, "https://main.shop.localhost");
        assert_eq!(view.stopped[0].place.repo.as_deref(), Some("shop"));
        assert_eq!(view.excluded[0].process_name, "postgres");
        assert_eq!(view.excluded[0].whose, Whose::System);
    }

    #[test]
    fn a_dev_server_whose_processes_share_one_port_is_listed_once() {
        let mut state = state();
        state.step(up_on(8519, 8100, "main"), 1);
        state.step(up_on(8623, 8100, "main"), 1);

        let view = state.view();
        assert_eq!(view.running.len(), 1, "{:?}", view.running);
        let server = &view.running[0];
        assert_eq!(server.url, "https://main.shop.localhost");
        assert_eq!(server.pid, 8519, "the reloader, which outlives its workers");
        assert_eq!(server.pids, [8519, 8623], "--json carries both");
        assert_eq!(server.port, 8100);

        // A reload replaces the worker. Nothing stopped, nothing is
        // announced again, and the pid on the line does not move.
        let worker_gone = state.step(
            Msg::Down {
                id: ServerId {
                    pid: 8623,
                    port: 8100,
                },
            },
            2,
        );
        assert!(!worker_gone.persist);
        let worker_back = state.step(up_on(8944, 8100, "main"), 3);
        assert!(worker_gone.events.is_empty(), "{:?}", worker_gone.events);
        assert!(worker_back.events.is_empty(), "{:?}", worker_back.events);
        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(view.running[0].pid, 8519);
        assert_eq!(view.running[0].pids, [8519, 8944]);
        assert!(view.stopped.is_empty(), "the URL never stopped serving");

        state.step(
            Msg::Down {
                id: ServerId {
                    pid: 8944,
                    port: 8100,
                },
            },
            4,
        );
        assert!(
            state
                .step(
                    Msg::Down {
                        id: ServerId {
                            pid: 8519,
                            port: 8100,
                        },
                    },
                    4,
                )
                .persist
        );
        let view = state.view();
        assert!(view.running.is_empty());
        assert_eq!(view.stopped.len(), 1);
    }

    #[test]
    fn two_dev_servers_on_two_ports_stay_two_rows() {
        let mut state = state();
        state.step(up_on(1, 3000, "main"), 1);
        state.step(up_on(2, 3001, "main"), 1);

        let view = state.view();
        assert_eq!(view.running.len(), 2);
        assert_eq!(view.running[0].pids, [1]);
        assert_eq!(view.running[1].pids, [2]);
    }

    #[test]
    fn a_restarted_dev_server_is_one_row_with_the_pid_it_has_now() {
        let mut state = state();
        state.step(up_on(1, 3000, "main"), 1);
        state.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 3000 },
            },
            2,
        );
        state.step(up_on(2, 3000, "main"), 3);

        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(view.running[0].pid, 2);
        assert_eq!(view.running[0].pids, [2]);
        assert!(view.stopped.is_empty());
    }

    pub(super) fn placement(branch: &str) -> Placement {
        Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some(branch.into()),
            dir: PathBuf::from("/src/shop"),
            origin: Origin::Git {
                repo: "shop".into(),
                branch: Some(branch.into()),
                worktree_dir: "shop".into(),
                subdir: None,
            },
            device: None,
        }
    }

    pub(super) fn up_on(pid: u32, port: u16, branch: &str) -> Msg {
        Msg::Up {
            id: ServerId { pid, port },
            seen: Box::new(Seen {
                placement: placement(branch),
                upstream: Upstream {
                    addr: ([127, 0, 0, 1], port).into(),
                    scheme: Scheme::Http,
                },
                process_name: "node".into(),
                // Every test process here starts at its own microsecond, as
                // two real processes do.
                process: Some(Process {
                    pid,
                    started_at: u64::from(pid),
                }),
                run: None,
            }),
            announce: true,
        }
    }

    #[test]
    fn no_url_is_given_out_while_the_standard_ports_are_missing() {
        let mut state = state();
        state.step(standard_ports(Check::Ok), 1);
        state.step(up(1, "main"), 1);
        state.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        );
        state.step(
            standard_ports(health_failing("launchd did not hand over ports 80 and 443")),
            3,
        );
        let refused = state.step(up(2, "fix"), 4);
        assert!(!refused.persist);
        assert!(refused.announcements.is_empty(), "no URL is announced or opened");
        assert!(
            !refused.events.iter().any(|e| matches!(e, Event::Assigned { .. })),
            "{:?}",
            refused.events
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

    #[test]
    fn the_ports_coming_back_names_the_servers_held_back() {
        let mut state = state();
        state.step(standard_ports(health_failing("no ports 80 and 443")), 1);
        state.step(up(1, "main"), 2);
        assert!(state.view().running.is_empty());

        let back = state.step(standard_ports(Check::Ok), 3);
        assert!(back.persist, "the table is saved");
        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(view.running[0].url, "https://main.shop.localhost");
        assert!(view.excluded.is_empty());
        // The server was running before jiyu could name it, so its URL is
        // listed rather than opened in a browser (ADR 0018).
        assert!(back.announcements.is_empty(), "{:?}", back.announcements);
    }

    pub(super) fn standard_ports(check: Check) -> Msg {
        Msg::Health {
            item: Item::StandardPorts,
            check,
        }
    }

    pub(super) fn health_failing(cause: &str) -> Check {
        Check::Failing {
            cause: cause.to_owned(),
        }
    }

    #[test]
    fn down_for_an_unknown_server_changes_nothing_to_save() {
        let mut state = state();
        assert!(
            !state
                .step(
                    Msg::Down {
                        id: ServerId { pid: 1, port: 1 },
                    },
                    1,
                )
                .persist
        );
    }

    #[test]
    fn a_table_full_of_running_servers_assigns_no_url_announces_nothing_and_holds_no_name_for_a_run() {
        let mut state = state();
        let limit = u32::try_from(crate::table::DEFAULT_LIMIT).unwrap();
        for pid in 1..=limit {
            state.step(up_on(pid, 3000, &format!("b{pid}")), u64::from(pid));
        }
        assert_eq!(state.view().running.len(), crate::table::DEFAULT_LIMIT);

        let over = limit + 1;
        let mut log = Log::default();
        let effects = log.take(state.step(up_on(over, 3000, "one-too-many"), u64::from(over)));
        assert!(!effects.persist, "{effects:?}");
        assert!(log.announcements.is_empty(), "{:?}", log.announcements);
        assert!(log.events.is_empty(), "{:?}", log.events);
        assert!(state.routes().get("one-too-many.shop.localhost").is_none());
        assert_eq!(state.view().running.len(), crate::table::DEFAULT_LIMIT);

        let (answer, effects) = state.reserve(
            Process {
                pid: over + 1,
                started_at: u64::from(over + 1),
            },
            "pnpm dev".into(),
            placement("held"),
            u64::from(over) + 1,
        );
        assert_eq!(answer, Err(crate::view::NotReserved::TableFull), "{effects:?}");
        assert!(!effects.persist, "{effects:?}");
        assert!(state.routes().get("held.shop.localhost").is_none());
    }

    #[test]
    fn a_run_is_held_no_url_while_jiyu_does_not_have_the_standard_ports() {
        let mut state = state();
        let mark = Process {
            pid: 7001,
            started_at: 1_789_000_000_000_000,
        };
        state.step(standard_ports(health_failing("443 is taken")), 1);
        let (answer, effects) = state.reserve(mark, "pnpm dev".into(), placement("main"), 2);
        assert_eq!(answer, Err(crate::view::NotReserved::NoStandardPorts));
        assert!(!effects.persist, "{effects:?}");
        let view = state.view();
        assert!(view.running.is_empty() && view.stopped.is_empty(), "{view:?}");

        state.step(standard_ports(Check::Ok), 3);
        let (held, _) = reserve(&mut state, mark, "pnpm dev", "main", 4);
        assert_eq!(held.url, "https://main.shop.localhost");
    }

    #[test]
    fn the_ports_reported_broken_again_does_not_hand_out_the_urls_held_back() {
        let mut state = state();
        state.step(standard_ports(health_failing("something took them")), 1);
        state.step(up_on(1, 3001, "main"), 2);
        assert!(state.view().running.is_empty(), "held back");

        let effects = state.step(standard_ports(health_failing("still gone")), 3);
        assert!(!effects.persist);
        assert!(
            state.view().running.is_empty(),
            "a URL was handed out by the ports being reported broken"
        );
        assert!(
            effects.announcements.is_empty(),
            "and nothing was announced for one"
        );
    }

    #[test]
    fn another_part_recovering_does_not_hand_out_the_urls_held_back() {
        let mut state = state();
        state.step(standard_ports(health_failing("something took them")), 1);
        state.step(up_on(1, 3001, "main"), 2);
        assert!(state.view().running.is_empty(), "held back");

        // Trust was never reported as broken, and it recovering is not the
        // ports coming back.
        let effects = state.step(
            Msg::Health {
                item: Item::Trust,
                check: Check::Ok,
            },
            3,
        );
        assert!(!effects.persist);
        assert!(
            state.view().running.is_empty(),
            "a URL was handed out by something that was not the ports coming back"
        );

        let effects = state.step(standard_ports(Check::Ok), 4);
        assert!(effects.persist);
        assert_eq!(state.view().running.len(), 1);
    }

    #[test]
    fn a_url_that_got_the_plain_name_collides_with_nothing() {
        let mut state = state();
        state.step(up_on(1, 3001, "main"), 1);
        let running = state.view().running;
        assert_eq!(running[0].url, "https://main.shop.localhost");
        assert_eq!(running[0].collides_with, None);

        state.step(up_on(2, 3002, "main"), 2);
        let running = state.view().running;
        let suffixed = running
            .iter()
            .find(|row| row.url == "https://main-2.shop.localhost")
            .expect("a second server here is suffixed");
        assert_eq!(
            suffixed.collides_with.as_deref(),
            Some("https://main.shop.localhost")
        );
        let plain = running
            .iter()
            .find(|row| row.url == "https://main.shop.localhost")
            .expect("the first server keeps the plain name");
        assert_eq!(plain.collides_with, None);
    }

    #[test]
    fn tying_and_untying_ports_answers_with_what_remains() {
        let mut state = state();
        let change = |state: &mut State, change: PortChange| {
            state
                .change_ports(change)
                .into_iter()
                .map(|tie| (tie.port, display(&tie.dir)))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            change(
                &mut state,
                PortChange::Tie {
                    port: 5173,
                    dir: PathBuf::from("/src/shop"),
                }
            ),
            [(5173, "/src/shop".to_owned())]
        );
        assert_eq!(
            state.ports().get(5173).map(|entry| display(&entry.dir)),
            Some("/src/shop".to_owned())
        );
        assert_eq!(
            change(
                &mut state,
                PortChange::Tie {
                    port: 3000,
                    dir: PathBuf::from("/src/blog"),
                }
            ),
            [(3000, "/src/blog".to_owned()), (5173, "/src/shop".to_owned())],
            "in port order"
        );
        assert_eq!(
            change(&mut state, PortChange::Untie { port: 5173 }),
            [(3000, "/src/blog".to_owned())]
        );
        assert_eq!(
            change(
                &mut state,
                PortChange::UntieAll {
                    dir: PathBuf::from("/src/blog"),
                }
            ),
            []
        );
    }

    #[test]
    fn the_device_a_place_is_on_is_recorded_with_its_name() {
        let mut state = state();
        let Msg::Up {
            id,
            mut seen,
            announce,
        } = up_on(1, 3001, "main")
        else {
            unreachable!("up_on makes an Up")
        };
        seen.placement.device = Some(42);
        state.step(Msg::Up { id, seen, announce }, 1);

        let records = state.registry.table().kept_records();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].entry.device,
            Some(42),
            "the row carries the device its place was on"
        );
    }

    #[test]
    fn turning_a_part_down_and_taking_it_back_shows_at_once() {
        let mut state = state();
        // It worked once, so breaking makes it a part that was lost — the
        // kind that is announced. Turning it down makes it the user's
        // choice instead, and taking the choice back makes it lost again.
        state.step(
            Msg::Health {
                item: Item::Notifications,
                check: Check::Ok,
            },
            0,
        );
        state.step(
            Msg::Health {
                item: Item::Notifications,
                check: health_failing("macOS has not been asked yet"),
            },
            1,
        );
        let row = |state: &State| {
            state
                .view()
                .health_of(Item::Notifications)
                .cloned()
                .expect("the item was checked, so it is in the table")
        };
        assert!(!row(&state).declined);
        assert!(row(&state).lost, "it worked, and then it did not");
        assert_eq!(row(&state).fix.as_deref(), Some(Item::Notifications.fix()));

        let effects = state.step(
            Msg::Declined {
                items: vec![Item::Notifications],
                declined: true,
            },
            2,
        );
        assert!(effects.choices_changed);
        assert!(row(&state).declined);
        assert!(
            !row(&state).lost,
            "a part the user turned down is their choice, not something lost"
        );
        assert_eq!(
            row(&state).fix,
            None,
            "a part the user turned down is not pushed to be fixed"
        );

        let effects = state.step(
            Msg::Declined {
                items: vec![Item::Notifications],
                declined: false,
            },
            3,
        );
        assert!(effects.choices_changed);
        assert!(!row(&state).declined);
        assert!(
            row(&state).lost,
            "taking the choice back makes it something lost again"
        );
        assert_eq!(row(&state).fix.as_deref(), Some(Item::Notifications.fix()));
    }
}

#[cfg(test)]
mod properties {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use proptest::prelude::*;

    use super::tests::{health_failing, placement, standard_ports, up_on};
    use super::*;

    const BRANCHES: [&str; 3] = ["main", "dev", "fix"];

    #[derive(Clone, Debug)]
    enum Op {
        Up { pid: u32, port: u16, branch: usize },
        Down { pid: u32, port: u16 },
        Excluded { pid: u32, port: u16 },
        Reclaim { nth: usize },
        StandardPorts { ok: bool },
        Trust { ok: bool },
        Reserve { pid: u32, branch: usize },
        Tie { port: u16, dir: usize },
        Untie { port: u16 },
        Declined { trust: bool, declined: bool },
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (1u32..=3, 0usize..3).prop_map(|(pid, branch)| Op::Up {
                pid,
                port: 3000 + u16::try_from(pid).unwrap(),
                branch,
            }),
            (1u32..=3).prop_map(|pid| Op::Down {
                pid,
                port: 3000 + u16::try_from(pid).unwrap(),
            }),
            (1u32..=3).prop_map(|pid| Op::Excluded {
                pid,
                port: 3000 + u16::try_from(pid).unwrap(),
            }),
            (0usize..4).prop_map(|nth| Op::Reclaim { nth }),
            any::<bool>().prop_map(|ok| Op::StandardPorts { ok }),
            any::<bool>().prop_map(|ok| Op::Trust { ok }),
            (1u32..=3, 0usize..3).prop_map(|(pid, branch)| Op::Reserve { pid, branch }),
            (3000u16..=3003, 0usize..3).prop_map(|(port, dir)| Op::Tie { port, dir }),
            (3000u16..=3003).prop_map(|port| Op::Untie { port }),
            (any::<bool>(), any::<bool>()).prop_map(|(trust, declined)| Op::Declined { trust, declined }),
        ]
    }

    fn take(op: &Op, state: &mut State, now: u64) -> Effects {
        let msg = match *op {
            Op::Up { pid, port, branch } => up_on(pid, port, BRANCHES[branch]),
            Op::Down { pid, port } => Msg::Down {
                id: ServerId { pid, port },
            },
            Op::Excluded { pid, port } => Msg::Excluded {
                id: ServerId { pid, port },
                process_name: "node".into(),
                reason: "the test said so".into(),
                whose: Whose::User,
            },
            Op::Reclaim { nth } => Msg::Reclaim {
                keys: state
                    .registry
                    .table()
                    .kept_records()
                    .get(nth)
                    .map_or_default(|record| vec![record.key.clone()]),
            },
            Op::StandardPorts { ok } => standard_ports(if ok {
                Check::Ok
            } else {
                health_failing("the test took them")
            }),
            Op::Trust { ok } => Msg::Health {
                item: Item::Trust,
                check: if ok {
                    Check::Ok
                } else {
                    health_failing("the test untrusted the CA")
                },
            },
            Op::Reserve { pid, branch } => {
                let mark = Process {
                    pid,
                    started_at: u64::from(pid),
                };
                return state
                    .reserve(mark, "pnpm dev".into(), placement(BRANCHES[branch]), now)
                    .1;
            }
            Op::Tie { port, dir } => {
                state.change_ports(PortChange::Tie {
                    port,
                    dir: PathBuf::from(format!("/src/{}", BRANCHES[dir])),
                });
                return Effects::default();
            }
            Op::Untie { port } => {
                state.change_ports(PortChange::Untie { port });
                return Effects::default();
            }
            Op::Declined { trust, declined } => Msg::Declined {
                items: vec![if trust { Item::Trust } else { Item::Notifications }],
                declined,
            },
        };
        state.step(msg, now)
    }

    proptest! {
        #[test]
        fn persist_says_exactly_when_the_kept_rows_changed(ops in prop::collection::vec(op(), 0..24)) {
            let mut state = super::tests::state();
            for (i, op) in ops.iter().enumerate() {
                let before = state.registry.table().kept_records();
                let effects = take(op, &mut state, u64::try_from(i).unwrap() + 1);
                let after = state.registry.table().kept_records();
                prop_assert_eq!(
                    effects.persist,
                    before != after,
                    "step {} of {:?} said persist={} for a table that {}",
                    i,
                    ops,
                    effects.persist,
                    if before == after {
                        "did not change"
                    } else {
                        "changed"
                    },
                );
            }
        }

        #[test]
        fn no_two_rows_hold_one_name(ops in prop::collection::vec(op(), 0..24)) {
            let mut state = super::tests::state();
            for (i, op) in ops.iter().enumerate() {
                take(op, &mut state, u64::try_from(i).unwrap() + 1);
                let mut by_name: BTreeMap<String, Key> = BTreeMap::new();
                for record in state.registry.table().kept_records() {
                    let host = url_of(state.tld, &record);
                    if let Some(other) = by_name.get(&host) {
                        prop_assert!(
                            false,
                            "step {} of {:?} left {} on two rows: {:?} and {:?}",
                            i,
                            ops,
                            host,
                            other,
                            record.key,
                        );
                    }
                    by_name.insert(host, record.key);
                }
            }
        }
    }
}
