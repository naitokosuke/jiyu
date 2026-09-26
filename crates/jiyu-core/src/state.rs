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

use crate::health::{Check, Health, Item, Notice};
use crate::name::{Name, Origin};
use crate::ports::Ports;
use crate::registry::{Registry, Running};
use crate::routes::{Route, Routes};
use crate::server::{Placement, ServerId, Upstream};
use crate::table::{Key, Process, Record};
use crate::view::{
    Event, ExcludedServer, HealthStatus, Place, PortChange, RunningServer, Servers, StoppedName, TiedPort,
};

/// TLD of every assigned name (ADR 0002). Configurable later.
pub const TLD: &str = "localhost";

#[derive(Debug)]
pub enum Msg {
    /// A server answers HTTP or HTTPS.
    Up {
        id: ServerId,
        /// Boxed because it is far the largest thing said to the core, and
        /// every message in the channel is as big as the largest.
        seen: Box<Seen>,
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
    /// the ties so that the file has one writer. Answered with the ties
    /// that remain ([`Answer::Ports`]).
    Ports { change: PortChange },
    /// What the user accepted or turned down. A part they turned down stops
    /// being announced at once, rather than at the next restart.
    Declined { items: Vec<Item>, declined: bool },
    /// `jiyu run` wants the name of the dev server it is about to start
    /// (#148). The core owns the table, so it is the only thing that can
    /// hold a name and be sure nothing else takes it meanwhile.
    Reserve {
        /// The mark the run is about to leave outside its process (ADR 0025).
        mark: Process,
        /// The command the run was given, which is what says which of the
        /// dev servers in a directory it is about to become (#148).
        command: String,
        /// Where the command runs, read before the message was sent: Git is
        /// too slow to ask while the core holds every other decision.
        placement: Box<Placement>,
    },
}

/// What the core answers to a message that asked something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The ties that remain after a [`Msg::Ports`].
    Ports(Vec<TiedPort>),
    /// The name held for a [`Msg::Reserve`], or nothing where the table is
    /// full of running servers.
    Reserved(Option<crate::view::Reserved>),
}

/// Everything one step of the core does to the world, as values
/// (docs/design/README.md, コアの一歩). The step returns them and the loop
/// around it carries them out; a test compares them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// The table changed and must be saved.
    pub persist: bool,
    /// The ties changed and must be saved and re-read by detection.
    pub ports_changed: bool,
    /// What the user turned down changed.
    pub choices_changed: bool,
    pub events: Vec<Event>,
    pub announcements: Vec<Announcement>,
    pub notices: Vec<Notice>,
    pub answer: Option<Answer>,
}

/// Why a dev server gets no URL while jiyu does not have the standard
/// ports, as `jiyu ls --all` shows it.
pub const NO_STANDARD_PORTS: &str =
    "jiyu does not have ports 80 and 443, so a URL for it would reach nothing";

/// A listening dev server, as the detector saw it.
#[derive(Debug)]
pub struct Seen {
    pub placement: Placement,
    pub upstream: Upstream,
    pub process_name: String,
    /// Which process this is: its pid and the microsecond it started, where
    /// the platform can say. The table records it beside the name, so that
    /// the next daemon knows a dev server that never stopped from one that
    /// started (#135).
    pub process: Option<Process>,
    /// The mark of the `jiyu run` that started it, where one did (ADR 0025).
    /// The name that run was promised is waiting under this mark (#148).
    pub run: Option<Process>,
}

/// A URL assigned for the first time, to be opened and announced (ADR 0018).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announcement {
    pub url: String,
    pub host: String,
    pub upstream: Upstream,
}
pub struct State {
    registry: Registry,
    excluded: BTreeMap<ServerId, (String, String)>,
    /// Dev servers that would have a URL if jiyu had the standard ports
    /// (ADR 0006).
    ///
    /// The detector reports a server once, when it appears (ADR 0007), so
    /// the core keeps what it was told: the ports coming back have to name
    /// these servers without the user restarting anything they are running
    /// (requirements: 使用ポート).
    withheld: BTreeMap<ServerId, Seen>,
    health: Health,
    /// Ports tied to a directory by hand.
    ports: Ports,
    /// Whether the process a name is held for still wears its pid. The one
    /// question a step asks of the world, and it is answered from outside
    /// the core, as the name table's places are (docs/design/README.md).
    alive: fn(Process) -> bool,
}

impl State {
    /// The state a daemon starts with, and the answer to the one question
    /// its steps ask of the world.
    pub fn new(registry: Registry, health: Health, ports: Ports, alive: fn(Process) -> bool) -> Self {
        Self {
            registry,
            excluded: BTreeMap::new(),
            withheld: BTreeMap::new(),
            health,
            ports,
            alive,
        }
    }

    /// The registry, for a caller that publishes what the step changed.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The degradation table, for the same.
    pub fn health(&self) -> &Health {
        &self.health
    }

    /// The ports tied by hand, for the same.
    pub fn ports(&self) -> &Ports {
        &self.ports
    }

    /// One step of the core: applies `msg` to the state and returns what
    /// that does to the world (docs/design/README.md, コアの一歩).
    pub fn step(&mut self, msg: Msg, now: u64) -> Effects {
        let mut effects = Effects::default();
        match msg {
            Msg::Ports { change } => {
                apply(&mut self.ports, change);
                effects.answer = Some(Answer::Ports(tied(&self.ports)));
                effects.ports_changed = true;
            }
            Msg::Declined { items, declined } => {
                self.health.set_declined(&items, declined);
                effects.choices_changed = true;
            }
            Msg::Reserve {
                mark,
                command,
                placement,
            } => {
                // A name is held even while jiyu is missing the standard
                // ports and hands out no URLs (ADR 0006). The dev server
                // this run starts is named the moment the ports come back
                // ([`State::assign_withheld`]), and the name it was
                // promised is the one it should get then — while what reads
                // `JIYU_URL` writes the origin once, at startup, and never
                // again: `public/hot` is written when Vite starts (#148).
                //
                // The promises of runs that ended without ever listening go
                // now, as the marks themselves are swept by the next run
                // (ADR 0025): a name is held for exactly as long as there is
                // a process to give it to.
                let dropped = self.registry.sweep_reserved(self.alive);
                for record in &dropped {
                    tracing::debug!(url = %url_of(record), "the run this URL was held for ended without listening");
                }
                let reserved = match self.registry.reserve(mark, command, *placement, now) {
                    Ok(reserved) => reserved,
                    Err(full) => {
                        tracing::warn!(pid = mark.pid, %full, "held no URL for a run that is starting");
                        effects.answer = Some(Answer::Reserved(None));
                        return effects;
                    }
                };
                let url = url(&reserved.name);
                tracing::info!(%url, pid = mark.pid, "held a URL for a run that is starting");
                // Neither the held row nor a swept one is on disk, so the
                // file changes only where making room took a kept name.
                effects.persist = !reserved.reclaimed.is_empty();
                for record in reserved.reclaimed {
                    tracing::info!(url = %url_of(&record), "reclaimed a stopped URL over the limit");
                    effects.events.push(Event::Reclaimed { url: url_of(&record) });
                }
                effects.answer = Some(Answer::Reserved(Some(crate::view::Reserved {
                    host: reserved.name.host(TLD),
                    url,
                })));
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
                // The standard ports coming back is what makes a URL worth
                // handing out again, and the dev servers refused a name
                // meanwhile are still running: nothing would report them a
                // second time (ADR 0007), so the core names them here.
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
                            url = %url(&stopped.running.name),
                            pid = id.pid,
                            "one process of this server stopped; others still hold its port"
                        );
                    }
                    Some(stopped) => {
                        let url = url(&stopped.running.name);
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
            } => {
                tracing::debug!(pid = id.pid, port = id.port, %process_name, %reason, "not assigning a URL");
                self.withheld.remove(&id);
                self.excluded.insert(id, (process_name, reason));
            }
            Msg::Reclaim { keys } => {
                let reclaimed = self.registry.reclaim(|key| keys.contains(key));
                for record in &reclaimed {
                    tracing::info!(url = %url_of(record), "reclaimed a URL whose worktree, branch, or directory is gone");
                    effects.events.push(Event::Reclaimed { url: url_of(record) });
                }
                effects.persist = !reclaimed.is_empty();
            }
        }
        effects
    }

    /// Gives `id` its name, keeping the one it already had. Returns whether
    /// the table changed and must be saved.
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
        let url = url(&assigned.name);
        // A process that joined a server already holding this port is the
        // same server: its URL was already handed out and already serving,
        // so there is nothing to announce and nothing happened to report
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
                    host: assigned.name.host(TLD),
                    upstream,
                });
            }
        } else {
            tracing::info!(%url, pid = id.pid, port = id.port, "server is back");
        }
        for record in assigned.reclaimed {
            tracing::info!(url = %url_of(&record), "reclaimed a stopped URL over the limit");
            effects.events.push(Event::Reclaimed { url: url_of(&record) });
        }
        effects.events.push(Event::Assigned {
            url,
            first: assigned.first,
        });
        up.changed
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
    fn assign_withheld(&mut self, now: u64, effects: &mut Effects) -> bool {
        let mut saved = false;
        for (id, server) in std::mem::take(&mut self.withheld) {
            saved |= self.assign(id, server, false, now, effects);
        }
        saved
    }

    /// Every kept name: running ones lead to their dev server, stopped ones
    /// to the guide page.
    pub fn routes(&self) -> Routes {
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

    /// One row per running dev server, however many processes hold its port.
    ///
    /// The registry keeps one record per listening process, and a dev server
    /// that reloads by forking has several of them: `uvicorn --reload` runs
    /// a reloader that holds the socket and a worker that inherited it,
    /// gunicorn a master and its workers. They are one server — one key, one
    /// URL, one upstream — and the list is a list of dev servers, which an
    /// agent counts as much as a person reads (#130). Two dev servers in one
    /// directory are still two, because they are on two ports and the port
    /// is their key's slot (ADR 0017).
    ///
    /// The pid shown is the process that has held the port longest, which is
    /// the supervisor: it was there before its workers and is still there
    /// after a reload, so the number does not change under the reader, and
    /// it is the one to act on — killing a worker only makes the supervisor
    /// fork another. It is not the process that serves the requests, which
    /// nothing here can tell from the outside anyway: both hold the
    /// listening socket, and the kernel hands the connection to whichever
    /// calls `accept`. The rest ride along in `pids` for a reader that wants
    /// them all.
    fn running_servers(&self) -> Vec<RunningServer> {
        let mut by_server: BTreeMap<&Key, Vec<(&ServerId, &Running)>> = BTreeMap::new();
        for (id, running) in self.registry.running() {
            by_server.entry(&running.key).or_default().push((id, running));
        }
        // Every name the table has, so that a suffixed URL can say which
        // name is using the plain one it was built from. Read here rather
        // than derived from the row: a row's name never changes, so the
        // difference between the two says nothing about what happened to
        // this URL, only about what else is in the table — and what else is
        // in the table can go, when the row holding the plain name is
        // reclaimed (#163). Gathered once rather than per row: the table
        // holds five hundred names and the list is built on every message
        // (docs/requirements.md, 規模).
        let taken: HashSet<&Name> = self
            .registry
            .table()
            .iter()
            .map(|(_, entry)| &entry.name)
            .collect();
        by_server
            .into_values()
            .map(|mut processes| {
                // Oldest first, and by pid where two were first seen in the
                // same second, which is the usual case at startup: a
                // supervisor forks its worker at once, and the worker's pid
                // is the later one.
                processes.sort_by_key(|(id, running)| (running.since, id.pid));
                let (id, running) = processes[0];
                let base = &self
                    .registry
                    .table()
                    .get(&running.key)
                    .expect("a running key is in the table")
                    .base;
                let mut pids: Vec<u32> = processes.iter().map(|(id, _)| id.pid).collect();
                pids.sort_unstable();
                RunningServer {
                    url: url(&running.name),
                    collides_with: (base != &running.name && taken.contains(base)).then(|| url(base)),
                    // The branch a worktree is on now is not something the
                    // core can be told — no process starts or stops when it
                    // changes — and the proxy is what saw the host check and
                    // the refused handshake. So the control API fills all
                    // three in as it answers (#95, #104, #129, #185).
                    branch_now: None,
                    rejected: None,
                    refused_upgrade: None,
                    place: place(&running.key, Some(&running.origin), base),
                    pid: id.pid,
                    pids,
                    // Every process under one key holds the port in that
                    // key's slot, so there is only one port to report.
                    port: id.port,
                    process_name: running.process_name.clone(),
                }
            })
            .collect()
    }

    pub fn view(&self) -> Servers {
        let running = self.running_servers();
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
        }
    }
}

fn apply(ports: &mut Ports, change: PortChange) {
    match change {
        PortChange::Tie { port, dir } => {
            ports.add(port, dir);
        }
        PortChange::Untie { port } => {
            ports.remove(port);
        }
        PortChange::UntieAll { dir } => {
            ports.remove_all_in(&dir);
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

    /// Every mark a test makes is one of its own, so nothing a test holds
    /// a name for is ever swept for having died.
    pub(super) fn state() -> State {
        State::new(
            Registry::new(Table::new()),
            Health::default(),
            Ports::default(),
            |_| true,
        )
    }

    /// The effects of several steps, gathered as they went: what a test
    /// that watches a sequence compares against.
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
    fn only_new_urls_of_servers_started_later_are_announced() {
        let mut state = state();
        let mut log = Log::default();
        log.take(state.step(up(1, "main"), 1));
        assert_eq!(log.announcements.len(), 1);
        assert_eq!(log.announcements[0].url, "https://main.shop.localhost");
        assert_eq!(log.announcements[0].host, "main.shop.localhost");

        // The same URL again, after a restart, is not announced.
        log.take(state.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 3001 },
            },
            2,
        ));
        log.take(state.step(up(2, "main"), 3));
        assert_eq!(log.announcements.len(), 1);

        // A new URL for a server already running when the daemon started is not either.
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

    /// The whole of #148 through the core: `jiyu run` is told a URL before
    /// it starts anything, that URL is in the list from that moment, and
    /// the dev server that turns up wearing the run's mark answers on it.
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

        // Nothing listens yet, so the name leads to the guide page and is
        // listed as a name with no server behind it.
        let view = state.view();
        assert!(view.running.is_empty());
        assert_eq!(view.stopped.len(), 1);
        assert_eq!(view.stopped[0].url, held.url);
        assert_eq!(state.routes().get(&held.host), Some(Route::Stopped));
        assert!(holding.announcements.is_empty(), "nothing answers on it yet");

        // `pnpm dev` finishes building and Vite listens, several processes
        // below the run and on whatever port it found free.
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

    /// `jiyu run` asking for its name, and what the step did besides answer.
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
        let effects = state.step(
            Msg::Reserve {
                mark,
                command: command.to_owned(),
                placement: Box::new(seen.placement),
            },
            now,
        );
        let Some(Answer::Reserved(Some(reserved))) = effects.answer.clone() else {
            panic!("the core answered with a name: {effects:?}");
        };
        (reserved, effects)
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
    }

    /// `uvicorn --reload` holds its port with a reloader and the worker it
    /// forked, and both are the user's processes listening on it. They are
    /// one dev server under one URL, so the list says it once, with the pid
    /// of the process that has held the port longest and the rest beside it
    /// for a machine reader (#130).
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

        // The last process goes and the name is kept as stopped, as for any
        // other dev server.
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

    /// Two dev servers in one directory are two servers, told apart by their
    /// ports (ADR 0017), and collapsing the processes of one server must not
    /// collapse them (#130).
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

    /// A dev server that restarts for real is one row before and after, with
    /// the pid that is there now.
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

    /// One dev server on `port`, held by `pid`, whose worktree has `branch`
    /// checked out at the moment it is seen.
    /// One worktree of one repository, on `branch`: what every test here
    /// names its dev servers from.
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

    /// A URL without a port number reaches nothing while jiyu is on the
    /// fallback ports, so it is not given out, opened, or announced — and
    /// the names already in the table are left where they are (#106).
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
        // Nothing to save: the table is not touched while no URL is given out.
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

    /// Whoever frees the ports does not then have to restart the dev
    /// servers: the core names them itself (#106).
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

    /// Only the standard ports coming back releases the servers held while
    /// they were gone. Another part of jiyu recovering says nothing about
    /// whether a URL would reach anything, and a URL without a port number
    /// still reaches nothing (ADR 0006).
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

    /// `collides_with` is for a name that carries a suffix because another
    /// row holds the plain one. A row that got the plain name itself holds
    /// it, so it collides with nothing — saying otherwise would point every
    /// unsuffixed URL at itself (#163).
    #[test]
    fn a_url_that_got_the_plain_name_collides_with_nothing() {
        let mut state = state();
        state.step(up_on(1, 3001, "main"), 1);
        let running = state.view().running;
        assert_eq!(running[0].url, "https://main.shop.localhost");
        assert_eq!(running[0].collides_with, None);

        // A second server in the same directory takes the suffix, and it is
        // the one that names what it collides with.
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

    /// The ties are the core's to change, so that two `jiyu register`
    /// commands at once cannot each write over what the other wrote
    /// (ADR 0024). Every change answers with the ties that remain, which
    /// is what the CLI prints.
    #[test]
    fn tying_and_untying_ports_answers_with_what_remains() {
        let mut state = state();
        let ties = |effects: Effects| match effects.answer {
            Some(Answer::Ports(ties)) => ties
                .into_iter()
                .map(|tie| (tie.port, display(&tie.dir)))
                .collect::<Vec<_>>(),
            other => panic!("a change to the ties answers with them, not {other:?}"),
        };

        let effects = state.step(
            Msg::Ports {
                change: PortChange::Tie {
                    port: 5173,
                    dir: PathBuf::from("/src/shop"),
                },
            },
            1,
        );
        assert!(effects.ports_changed);
        assert_eq!(ties(effects), [(5173, "/src/shop".to_owned())]);

        let effects = state.step(
            Msg::Ports {
                change: PortChange::Tie {
                    port: 3000,
                    dir: PathBuf::from("/src/blog"),
                },
            },
            2,
        );
        assert_eq!(
            ties(effects),
            [(3000, "/src/blog".to_owned()), (5173, "/src/shop".to_owned())],
            "in port order"
        );

        let effects = state.step(
            Msg::Ports {
                change: PortChange::Untie { port: 5173 },
            },
            3,
        );
        assert_eq!(ties(effects), [(3000, "/src/blog".to_owned())]);

        let effects = state.step(
            Msg::Ports {
                change: PortChange::UntieAll {
                    dir: PathBuf::from("/src/blog"),
                },
            },
            4,
        );
        assert_eq!(ties(effects), []);
    }

    /// The file system a place is on is read while the place is there and
    /// kept on the row, because it is what the question "deleted, or
    /// unmounted?" is answered against later: a directory that is gone
    /// from a device that is still mounted was deleted, and one whose
    /// nearest existing ancestor is on another device went with its drive
    /// (#209). Nothing can read it once the drive is gone, so a row that
    /// never recorded it cannot tell the two apart.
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

    /// A part the user turned down is their choice: the table shows it as
    /// declined, and it is not pushed to be fixed (requirements: 縮退と修復).
    /// Taking the choice back puts it among the problems again, and both
    /// take effect while jiyu runs rather than at the next start.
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
                .health
                .into_iter()
                .find(|row| row.item == Item::Notifications.name())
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

    /// Three branches over three ports, so that a generated sequence comes
    /// back to rows it has already made rather than making a new one every
    /// step. The properties below are about a row being revisited.
    const BRANCHES: [&str; 3] = ["main", "dev", "fix"];

    /// What the property test can say to the core. One variant per message
    /// the core answers without a channel; `Reserve` and `Ports` carry a
    /// reply and belong to the tests that read the answer.
    #[derive(Clone, Debug)]
    enum Op {
        Up {
            pid: u32,
            port: u16,
            branch: usize,
        },
        Down {
            pid: u32,
            port: u16,
        },
        Excluded {
            pid: u32,
            port: u16,
        },
        /// Reclaim the key of the `nth` row the table keeps, where it has
        /// that many. Picking from the table rather than generating a key
        /// keeps the sequence reclaiming rows that exist.
        Reclaim {
            nth: usize,
        },
        StandardPorts {
            ok: bool,
        },
        /// A degradation that is not the standard ports. It is here so that
        /// a sequence says something about health without saying anything
        /// about whether URLs may be handed out: only the standard ports
        /// coming back releases the servers held while they were gone.
        Trust {
            ok: bool,
        },
        /// `jiyu run` holding a name before its dev server listens
        /// (#148), and the port it then turns up on.
        Reserve {
            pid: u32,
            branch: usize,
        },
        /// Tying a port to a directory by hand, and untying it (ADR 0024).
        Tie {
            port: u16,
            dir: usize,
        },
        Untie {
            port: u16,
        },
        /// A part of jiyu the user turned down, or took back
        /// (`jiyu init`, `jiyu doctor`). A part turned down stops being
        /// announced at once rather than at the next restart.
        Declined {
            trust: bool,
            declined: bool,
        },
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

    /// Turns one `Op` into the message for it, reading the table where the
    /// message names a row that has to exist.
    fn msg(op: &Op, state: &State) -> Msg {
        match *op {
            Op::Up { pid, port, branch } => up_on(pid, port, BRANCHES[branch]),
            Op::Down { pid, port } => Msg::Down {
                id: ServerId { pid, port },
            },
            Op::Excluded { pid, port } => Msg::Excluded {
                id: ServerId { pid, port },
                process_name: "node".into(),
                reason: "the test said so".into(),
            },
            Op::Reclaim { nth } => Msg::Reclaim {
                keys: state
                    .registry
                    .table()
                    .kept_records()
                    .get(nth)
                    .map(|record| vec![record.key.clone()])
                    .unwrap_or_default(),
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
            Op::Reserve { pid, branch } => Msg::Reserve {
                mark: Process {
                    pid,
                    started_at: u64::from(pid),
                },
                command: "pnpm dev".into(),
                placement: Box::new(placement(BRANCHES[branch])),
            },
            Op::Tie { port, dir } => Msg::Ports {
                change: PortChange::Tie {
                    port,
                    dir: PathBuf::from(format!("/src/{}", BRANCHES[dir])),
                },
            },
            Op::Untie { port } => Msg::Ports {
                change: PortChange::Untie { port },
            },
            Op::Declined { trust, declined } => Msg::Declined {
                items: vec![if trust { Item::Trust } else { Item::Notifications }],
                declined,
            },
        }
    }

    proptest! {
        /// `Effects::persist` is the core's word that what is kept on disk
        /// changed. A step that changed a kept row and did not say so loses
        /// it at the next restart — the promise 「デーモンの再起動で名前は
        /// 変わらない」 of ADR 0017 is only as good as this flag. A step
        /// that says so and changed nothing writes the file for nothing.
        ///
        /// So it is not "persist implies a change" but an equivalence, and
        /// it is checked after every step of every sequence rather than at
        /// the end: a flag that is right only in total is wrong.
        ///
        /// Stating it this way is what found #219, where every server
        /// named answered "the table changed", one named twice among them.
        #[test]
        fn persist_says_exactly_when_the_kept_rows_changed(ops in prop::collection::vec(op(), 0..24)) {
            let mut state = super::tests::state();
            for (i, op) in ops.iter().enumerate() {
                let before = state.registry.table().kept_records();
                let msg = msg(op, &state);
                let effects = state.step(msg, u64::try_from(i).unwrap() + 1);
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

        /// 「一名一行」 (ADR 0017): no two rows hold the same name.
        ///
        /// The name table proves this of itself over generated operations.
        /// What this adds is the core above it: the key comes from a real
        /// placement, and a sequence brings the same dev server up on a
        /// port a stopped row still holds, which is where a second row
        /// with one name would come from.
        ///
        /// It is stated of the name and not of the key on purpose. A row
        /// keeps its name while it exists, but 「枠の付け替えは行を動かす
        /// が、名前は保つ」: a dev server that comes back on another port
        /// carries its row, and its old key is then free for a new row
        /// under a new name. Keying this on place-and-slot reads that move
        /// as a rename, which it is not.
        #[test]
        fn no_two_rows_hold_one_name(ops in prop::collection::vec(op(), 0..24)) {
            let mut state = super::tests::state();
            for (i, op) in ops.iter().enumerate() {
                let msg = msg(op, &state);
                state.step(msg, u64::try_from(i).unwrap() + 1);
                let mut by_name: BTreeMap<String, Key> = BTreeMap::new();
                for record in state.registry.table().kept_records() {
                    let host = url_of(&record);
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
                    by_name.insert(host, record.key.clone());
                }
            }
        }
    }
}
