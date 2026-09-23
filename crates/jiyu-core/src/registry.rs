//! Running dev servers tied to their names in the assignment table.

use std::collections::BTreeMap;

use crate::name::{Name, Origin};
use crate::server::{Placement, ServerId, Upstream};
use crate::table::{Assigned, Key, Process, Record, Slot, Table};

/// A dev server that is running and has a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub key: Key,
    pub name: Name,
    pub origin: Origin,
    pub upstream: Upstream,
    pub process_name: String,
    /// Which process this is, where the platform can say; the table records
    /// it beside the name so that the next daemon knows this server by it
    /// (#135).
    pub process: Option<Process>,
    /// When this process was first seen listening, in seconds since the
    /// Unix epoch.
    ///
    /// Several processes can hold one port — a reloader and the worker it
    /// forked — and this is what tells the supervisor from its workers:
    /// the supervisor was there first and is still there after a reload
    /// (#130).
    pub since: u64,
}

/// What came of a dev server being seen listening.
pub struct Up {
    pub assigned: Assigned,
    /// Another process of the same server was already listening on this
    /// port, so its URL was serving before this one appeared and nothing
    /// changed for the user.
    pub joined: bool,
}

/// What came of a listening process going away.
pub struct Stopped {
    pub running: Running,
    /// No other process of the same server is left listening, so the URL
    /// has stopped serving and its name is kept as stopped.
    pub last: bool,
}

/// A name held for a run that has not listened yet (#148).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reservation {
    /// The row holding the name: the one this command used last time, or
    /// the one made for this run.
    key: Key,
    /// A name was made for this run rather than found. It is the first time
    /// this URL exists, and the dev server that comes to wear it is what is
    /// announced (ADR 0018) — the promise itself is not, because nothing
    /// answers on it yet.
    first: bool,
    /// The command the run was given, recorded on whichever row its dev
    /// server ends up with, so that the next run of it is recognised
    /// ([`Entry::run`]).
    command: String,
}

/// What is behind a listening dev server: which process it is, and which
/// `jiyu run` put it there.
///
/// The two are read from the same lineage at the same moment, and both say
/// which server this is rather than what it is, so they travel together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Behind {
    /// The listening process, where the platform can say which it is. The
    /// table records it beside the name, so that the next daemon knows this
    /// server by it (#135).
    pub process: Option<Process>,
    /// The mark of the `jiyu run` that started it, where one did
    /// (ADR 0025). The name that run was promised waits under this mark
    /// until the port it was made for turns up (#148).
    pub run: Option<Process>,
}

/// What came of `jiyu run` asking for a name before it started a command.
pub struct Reserved {
    pub name: Name,
    /// Stopped names reclaimed to stay within the limit.
    pub reclaimed: Vec<Record>,
}

#[derive(Debug)]
pub struct Registry {
    table: Table,
    running: BTreeMap<ServerId, Running>,
    /// Names promised to a run before its dev server listens, by the mark
    /// that run left outside its process (ADR 0025, #148).
    ///
    /// It lives here rather than in the table because it is this daemon's
    /// promise to a process this daemon can still ask about. The rows it
    /// holds are in the table, where everything else that decides a name
    /// can see them.
    reserved: BTreeMap<Process, Reservation>,
}

impl Registry {
    /// Starts from a table loaded from disk. Nothing is running yet, whatever
    /// the table says, because the servers it saw belong to a previous run.
    ///
    /// The processes each row records are kept: a dev server that outlived
    /// the daemon before this one is still listening, and that is how it is
    /// recognised rather than named again ([`Registry::up`], #135).
    pub fn new(mut table: Table) -> Self {
        table.stop_all();
        Self {
            table,
            running: BTreeMap::new(),
            reserved: BTreeMap::new(),
        }
    }

    pub fn table(&self) -> &Table {
        &self.table
    }

    pub fn running(&self) -> impl Iterator<Item = (&ServerId, &Running)> {
        self.running.iter()
    }

    /// Records that `id` answers HTTP and gives it a name. Calling this again
    /// for a server that is already running changes nothing.
    pub fn up(
        &mut self,
        id: ServerId,
        behind: Behind,
        placement: Placement,
        upstream: Upstream,
        process_name: String,
        now: u64,
    ) -> Up {
        let Behind { process, run } = behind;
        if let Some(running) = self.running.get(&id) {
            return Up {
                assigned: Assigned {
                    name: running.name.clone(),
                    first: false,
                    reclaimed: Vec::new(),
                },
                joined: true,
            };
        }

        let here = Key {
            slot: Slot::Port(id.port),
            worktree: placement.worktree,
            branch: placement.branch,
            dir: placement.dir,
        };
        // A dev server that was already listening when this daemon started
        // is not a dev server that started. The branch above is the one its
        // worktree is on at this moment, which is not the one it was on when
        // the server started, and the URL changes when the dev server is
        // started again, not when the daemon is (requirements: URL の割り当て,
        // ADR 0017, #135). The table knows this process, so its row is that
        // server's row and is taken as it stands — the branch in the key is
        // still the one the server started on, and `jiyu ls` says which
        // branch the worktree is on now.
        //
        // What it does not reach is a process no daemon ever recorded: a
        // forking server that replaced its worker while no daemon was
        // watching brings back a process jiyu has never seen. That worker
        // takes a row of its own, so the port shows twice in the list until
        // its supervisor stops — but the supervisor is recognised, so the
        // URL the user has goes on reaching the server, which is what the
        // requirement is about.
        let key = match process.and_then(|process| self.table.held_by(process, id.port)) {
            Some(known) => known.clone(),
            None => here,
        };
        // A second process on the same port, in the same place, is the same
        // server seen twice: a reloader and its worker share the socket, so
        // they share the key and therefore the URL (#130).
        let joined = self.holders(&key).next().is_some();
        // The name this run was promised is waiting under its mark, and this
        // is the port that promise was made for. One run can start two dev
        // servers, and only the first of them wears the name: the promise is
        // taken here and the second is named as any other server is (#148).
        let held = run.and_then(|mark| self.reserved.remove(&mark));
        // A port that already has a row keeps it. That row is the URL this
        // port has been answering on across restarts, which is the promise
        // ADR 0017 makes to whoever wrote it down, and it outranks a name
        // held a few seconds ago for a server that had no port yet.
        let promised = held.as_ref().filter(|_| self.table.get(&key).is_none());
        // The same server on another port, or from before jiyu kept ports,
        // takes its old row with it rather than a new name.
        if self.table.get(&key).is_none()
            && let Some(old) = promised
                .map(|held| held.key.clone())
                .or_else(|| self.free_row_here(&key, &placement.origin.base_name()))
        {
            self.table.rekey(&old, key.clone());
        }
        let mut assigned = self.table.assign(key.clone(), &placement.origin, process, now);
        // A promised row is already in the table, so assigning finds it and
        // calls the name old. It is new if the promise made it, and this is
        // the moment ADR 0018 announces — the promise itself was not, with
        // nothing answering on it yet.
        assigned.first |= promised.is_some_and(|held| held.first);
        if let Some(held) = held {
            // Whichever row this server ended up with is the row that
            // command answers on, which is how the next run of it is
            // recognised — including the run whose promise this port's own
            // row has just overridden, so that it is right from now on.
            self.table.remember_run(&key, &held.command);
            self.drop_unused(&held.key, &key);
        }
        let running = Running {
            key,
            name: assigned.name.clone(),
            origin: placement.origin,
            upstream,
            process_name,
            process,
            since: now,
        };
        self.running.insert(id, running);
        Up { assigned, joined }
    }

    /// Holds a name for the process `jiyu run` is about to become, so that
    /// the command it starts is told its own URL before it listens (#148).
    ///
    /// The name is the one this command answered on the last time it was
    /// run here, and a new name when it has not been run here before. What
    /// it is never is a name some other row is answering on: the port is
    /// what tells two dev servers in one directory apart, and there is no
    /// port yet, so a name taken on a guess would be a URL in a bookmark
    /// moved to the other application (ADR 0017, [`Entry::run`]).
    ///
    /// `mark` is what the run left outside its process (ADR 0025), and it is
    /// what the dev server is recognised by when it finally listens, however
    /// far below the run it turns out to be.
    pub fn reserve(&mut self, mark: Process, command: String, placement: Placement, now: u64) -> Reserved {
        let here = Key {
            slot: Slot::Run(mark),
            worktree: placement.worktree,
            branch: placement.branch,
            dir: placement.dir,
        };
        let base = placement.origin.base_name();
        if let Some(old) = self.last_run_of(&here, &base, &command) {
            let name = self
                .table
                .get(&old)
                .expect("a row this command used is in the table")
                .name
                .clone();
            self.reserved.insert(
                mark,
                Reservation {
                    key: old,
                    first: false,
                    command,
                },
            );
            return Reserved {
                name,
                reclaimed: Vec::new(),
            };
        }
        let assigned = self.table.reserve(&here, &placement.origin, &command, now);
        self.reserved.insert(
            mark,
            Reservation {
                key: here,
                first: assigned.first,
                command,
            },
        );
        Reserved {
            name: assigned.name,
            reclaimed: assigned.reclaimed,
        }
    }

    /// Removes a row made to hold a name that was not used after all.
    ///
    /// It happens when the port the run turned up on had a row of its own,
    /// which outranks the promise. What was held is then a name nothing
    /// will ever answer on, and its run is still going, so nothing would
    /// sweep it for as long as that dev server lives.
    fn drop_unused(&mut self, held: &Key, used: &Key) {
        if held != used && matches!(held.slot, Slot::Run(_)) {
            self.table.reclaim(|key| key == held);
        }
    }

    /// Drops the promises whose process has ended, and with them the rows
    /// made to hold their names; the rows they only borrowed are left as the
    /// stopped names they were.
    ///
    /// A promise lives exactly as long as the mark it was made against. The
    /// marks are swept by the next `jiyu run` (ADR 0025) and so is this, at
    /// the next reservation: a command that dies while building leaves a
    /// name behind for as long as it leaves a mark behind, and no longer.
    pub fn sweep_reserved(&mut self, mut alive: impl FnMut(Process) -> bool) -> Vec<Record> {
        let ended: Vec<Process> = self
            .reserved
            .keys()
            .copied()
            .filter(|mark| !alive(*mark))
            .collect();
        let mut dropped = Vec::new();
        for mark in ended {
            let Some(held) = self.reserved.remove(&mark) else {
                continue;
            };
            if matches!(held.key.slot, Slot::Run(_)) {
                dropped.extend(self.table.reclaim(|key| key == &held.key));
            }
        }
        dropped
    }

    /// Records that `id` stopped. Once its last process is gone, its name is
    /// kept as stopped.
    ///
    /// A dev server that reloads by forking loses a process at every reload
    /// while its port never stops being held, so the name it answers on is
    /// only stopped when nothing is left listening on it (#130).
    pub fn down(&mut self, id: ServerId, now: u64) -> Option<Stopped> {
        let running = self.running.remove(&id)?;
        // This process holds nothing now, so the row stops saying it does;
        // what is left is the processes a later daemon would still find
        // listening (#135).
        if let Some(process) = running.process {
            self.table.release(&running.key, process);
        }
        let last = self.holders(&running.key).next().is_none();
        if last {
            self.table.stop(&running.key, now);
        }
        Some(Stopped { running, last })
    }

    /// The processes listening for the server at `key`.
    fn holders(&self, key: &Key) -> impl Iterator<Item = (&ServerId, &Running)> {
        self.running.iter().filter(move |(_, r)| &r.key == key)
    }

    /// Reclaims the stopped names whose keys match `gone`. Names of running
    /// servers are kept even if their directory disappeared, because the
    /// server still answers on them.
    pub fn reclaim(&mut self, mut gone: impl FnMut(&Key) -> bool) -> Vec<Record> {
        let running: Vec<Key> = self.running.values().map(|r| r.key.clone()).collect();
        self.table.reclaim(|key| !running.contains(key) && gone(key))
    }

    /// The row of a server that is this one, seen at another port: same
    /// place, same name before collisions were resolved, and in use by
    /// nothing running and nothing promised.
    ///
    /// The name is what identifies it. Two servers in one directory that
    /// answer to the same name are the case the port is there to tell
    /// apart, so the most recently used row wins and the other keeps its
    /// own. A row a run has been promised counts as in use, or the second
    /// of two runs started before either listens would be handed the name
    /// the first is already carrying in its environment (#148).
    fn free_row_here(&self, key: &Key, base: &Name) -> Option<Key> {
        self.free_rows_here(key, base)
            .max_by_key(|(_, entry)| entry.last_used)
            .map(|(old, _)| old.clone())
    }

    /// The row `command` last answered on in this place.
    ///
    /// This is the one thing that says, before any port exists, which of
    /// the dev servers in a directory a run is about to become: the user
    /// starts each of them with a command of its own, and starts it again
    /// with the same one. A row that no run has been recorded for is not
    /// this run's — it may be the other server's, waiting for the port it
    /// has always had ([`Entry::run`], #148).
    fn last_run_of(&self, key: &Key, base: &Name, command: &str) -> Option<Key> {
        self.free_rows_here(key, base)
            .filter(|(_, entry)| entry.run.as_deref() == Some(command))
            .max_by_key(|(_, entry)| entry.last_used)
            .map(|(old, _)| old.clone())
    }

    /// The rows of this place, by the name they were built from, that
    /// nothing running and nothing promised is using.
    fn free_rows_here<'a>(
        &'a self,
        key: &'a Key,
        base: &'a Name,
    ) -> impl Iterator<Item = (&'a Key, &'a crate::table::Entry)> {
        let running: Vec<&Key> = self.running.values().map(|r| &r.key).collect();
        let promised: Vec<&Key> = self.reserved.values().map(|held| &held.key).collect();
        self.table.iter().filter(move |(old, entry)| {
            old.worktree == key.worktree
                && old.branch == key.branch
                && old.dir == key.dir
                && &entry.base == base
                && !running.contains(old)
                && !promised.contains(old)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::server::Scheme;
    use crate::table::DEFAULT_LIMIT;

    fn placement(dir: &str) -> Placement {
        on_branch(dir, "main")
    }

    /// Where a server runs, as the detector reads it: `branch` is whatever
    /// the worktree has checked out at that moment.
    fn on_branch(dir: &str, branch: &str) -> Placement {
        Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some(branch.into()),
            dir: PathBuf::from(dir),
            origin: Origin::Git {
                repo: "shop".into(),
                branch: Some(branch.into()),
                worktree_dir: "shop".into(),
                subdir: (dir != "/src/shop").then(|| dir.rsplit('/').next().unwrap().into()),
            },
        }
    }

    /// A process, as the platform reads it: the pid and the microsecond it
    /// started.
    fn process(pid: u32, started_at: u64) -> Process {
        Process { pid, started_at }
    }

    fn upstream(port: u16) -> Upstream {
        Upstream {
            addr: ([127, 0, 0, 1], port).into(),
            scheme: Scheme::Http,
        }
    }

    fn id(pid: u32, port: u16) -> ServerId {
        ServerId { pid, port }
    }

    /// A dev server with no `jiyu run` behind it, which is what these tests
    /// are about unless they say otherwise.
    fn alone(process: Option<Process>) -> Behind {
        Behind { process, run: None }
    }

    /// A dev server the `jiyu run` wearing `mark` started.
    fn under(mark: Process, process: Process) -> Behind {
        Behind {
            process: Some(process),
            run: Some(mark),
        }
    }

    fn up(registry: &mut Registry, id: ServerId, dir: &str, now: u64) -> Assigned {
        registry
            .up(
                id,
                alone(Some(process(id.pid, u64::from(id.pid)))),
                placement(dir),
                upstream(id.port),
                "node".into(),
                now,
            )
            .assigned
    }

    /// `jiyu run -- <command>` in `dir`, asking for the name of the dev
    /// server it is about to start.
    fn reserve(registry: &mut Registry, mark: Process, command: &str, dir: &str, now: u64) -> Reserved {
        registry.reserve(mark, command.to_owned(), placement(dir), now)
    }

    /// A dev server that a `jiyu run` wearing `mark` started, however far
    /// below that run it turns out to be.
    fn up_under(registry: &mut Registry, id: ServerId, mark: Process, dir: &str, now: u64) -> Up {
        registry.up(
            id,
            under(mark, process(id.pid, u64::from(id.pid))),
            placement(dir),
            upstream(id.port),
            "node".into(),
            now,
        )
    }

    fn host(name: &Name) -> String {
        name.host("localhost")
    }

    #[test]
    fn a_restarted_server_gets_its_name_back_quietly() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let first = up(&mut registry, id(1, 5173), "/src/shop", 1);
        assert!(first.first);

        registry.down(id(1, 5173), 2);
        let again = up(&mut registry, id(2, 5174), "/src/shop", 3);
        assert!(!again.first);
        assert_eq!(again.name, first.name);
    }

    #[test]
    fn two_servers_in_one_directory_get_two_names() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let a = up(&mut registry, id(1, 3000), "/src/shop/apps/api", 1);
        let b = up(&mut registry, id(2, 3001), "/src/shop/apps/api", 1);
        assert_eq!(host(&a.name), "api.main.shop.localhost");
        assert_eq!(host(&b.name), "api-2.main.shop.localhost");
    }

    /// Two servers in one directory used to be told apart by which came up
    /// first, so starting them again in the other order swapped their URLs
    /// — the API answering on the web app's name, with the cookies that go
    /// with it, and no notice because neither name was new.
    #[test]
    fn two_servers_in_one_directory_keep_their_own_names_whatever_the_order() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let web = up(&mut registry, id(1, 5173), "/src/shop", 1);
        let api = up(&mut registry, id(2, 3000), "/src/shop", 1);
        assert_ne!(web.name, api.name);

        registry.down(id(1, 5173), 2);
        registry.down(id(2, 3000), 2);

        // The API happens to answer first this time.
        let api_again = up(&mut registry, id(3, 3000), "/src/shop", 3);
        let web_again = up(&mut registry, id(4, 5173), "/src/shop", 3);
        assert_eq!(api_again.name, api.name, "the API kept its own URL");
        assert_eq!(web_again.name, web.name, "and so did the web app");
        assert!(!api_again.first && !web_again.first);
    }

    /// A dev server whose port was taken moves to the next one. It is the
    /// same server in the same place, so it keeps its URL.
    #[test]
    fn a_server_that_comes_back_on_another_port_keeps_its_name() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let first = up(&mut registry, id(1, 5173), "/src/shop", 1);
        registry.down(id(1, 5173), 2);

        let moved = up(&mut registry, id(2, 5174), "/src/shop", 3);
        assert_eq!(moved.name, first.name);
        assert!(!moved.first);
        assert_eq!(
            registry.table().len(),
            1,
            "the old row moved, it was not left behind"
        );
    }

    /// A reloader and the worker it forked hold one port between them, so
    /// they are one server: the second process to appear joins the first
    /// rather than getting its own name, and the name is only stopped when
    /// the last of them goes (#130).
    #[test]
    fn a_forking_dev_server_is_one_server_until_its_last_process_stops() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let reloader = registry.up(
            id(1, 8100),
            alone(Some(process(1, 1))),
            placement("/src/shop"),
            upstream(8100),
            "python".into(),
            1,
        );
        assert!(reloader.assigned.first && !reloader.joined);
        let worker = registry.up(
            id(2, 8100),
            alone(Some(process(2, 2))),
            placement("/src/shop"),
            upstream(8100),
            "python".into(),
            1,
        );
        assert!(worker.joined, "the worker joins the server that is already there");
        assert_eq!(worker.assigned.name, reloader.assigned.name);
        assert_eq!(registry.table().len(), 1);

        // A reload replaces the worker. The port never stops being held, so
        // the name is not stopped in between.
        let gone = registry.down(id(2, 8100), 2).expect("the worker was running");
        assert!(!gone.last);
        assert!(registry.table().iter().all(|(_, entry)| entry.running));

        let again = registry.up(
            id(3, 8100),
            alone(Some(process(3, 3))),
            placement("/src/shop"),
            upstream(8100),
            "python".into(),
            3,
        );
        assert!(again.joined && !again.assigned.first);

        registry.down(id(3, 8100), 4);
        let last = registry.down(id(1, 8100), 4).expect("the reloader was running");
        assert!(last.last);
        assert!(registry.table().iter().all(|(_, entry)| !entry.running));
    }

    /// The daemon restarting is not the dev server restarting. A server that
    /// never stopped keeps its URL, even though its worktree has moved to
    /// another branch since and the new daemon reads that branch — which is
    /// what gave one Python server three names in a morning (#135).
    #[test]
    fn a_server_that_never_stopped_keeps_its_url_across_a_daemon_restart() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let first = registry
            .up(
                id(87372, 8932),
                alone(Some(process(87372, 1_789_000_000_000_000))),
                on_branch("/src/shop", "main"),
                upstream(8932),
                "python".into(),
                1,
            )
            .assigned;
        assert_eq!(host(&first.name), "main.shop.localhost");

        // The daemon is replaced — an upgrade does this by itself (ADR 0019)
        // — and the worktree has moved to another branch meanwhile. The
        // server did not stop: the same process is still listening.
        let mut next = Registry::new(Table::from_records(registry.table().records(), DEFAULT_LIMIT));
        let again = next
            .up(
                id(87372, 8932),
                alone(Some(process(87372, 1_789_000_000_000_000))),
                on_branch("/src/shop", "fix/one-row-per-server"),
                upstream(8932),
                "python".into(),
                2,
            )
            .assigned;
        assert_eq!(host(&again.name), "main.shop.localhost", "the URL is the promise");
        assert!(!again.first, "nothing was assigned, so nothing is announced");
        assert_eq!(next.table().len(), 1, "no second row was left behind");
    }

    /// The other half of the rule: a dev server that really is started again,
    /// on a worktree that has moved to another branch, is named for the
    /// branch it started on (requirements: URL の割り当て). The pid comes
    /// round again here, which is why the start time is recorded with it.
    #[test]
    fn a_server_started_again_on_another_branch_gets_that_branch() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        registry.up(
            id(87372, 8932),
            alone(Some(process(87372, 1_789_000_000_000_000))),
            on_branch("/src/shop", "main"),
            upstream(8932),
            "python".into(),
            1,
        );
        registry.down(id(87372, 8932), 2);

        // The user switches branch and starts it again. The new process
        // happens to wear the pid the old one had.
        let mut next = Registry::new(Table::from_records(registry.table().records(), DEFAULT_LIMIT));
        let started = next
            .up(
                id(87372, 8932),
                alone(Some(process(87372, 1_789_000_009_000_000))),
                on_branch("/src/shop", "fix/title-rewrite"),
                upstream(8932),
                "python".into(),
                3,
            )
            .assigned;
        assert_eq!(host(&started.name), "fix-title-rewrite.shop.localhost");
        assert!(started.first, "a name of its own, so it is announced");
        assert_eq!(next.table().len(), 2, "the old name is kept as stopped");
    }

    /// A forking dev server holds its port with several processes, and which
    /// of them a new daemon sees first is not decided by anything. Whichever
    /// it is finds the name, and the other joins it rather than taking a
    /// second name for the same port (#130, #135).
    #[test]
    fn a_forking_server_keeps_one_url_across_a_daemon_restart_whichever_process_is_seen_first() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        for (pid, started_at) in [(1, 10), (2, 20)] {
            registry.up(
                id(pid, 8100),
                alone(Some(process(pid, started_at))),
                on_branch("/src/shop", "main"),
                upstream(8100),
                "python".into(),
                1,
            );
        }

        // The worker, not the reloader, is the first one the new daemon
        // hears about.
        let mut next = Registry::new(Table::from_records(registry.table().records(), DEFAULT_LIMIT));
        let mut names = Vec::new();
        for (pid, started_at) in [(2, 20), (1, 10)] {
            let up = next.up(
                id(pid, 8100),
                alone(Some(process(pid, started_at))),
                on_branch("/src/shop", "fix/cart"),
                upstream(8100),
                "python".into(),
                2,
            );
            names.push(host(&up.assigned.name));
        }
        assert_eq!(names, ["main.shop.localhost", "main.shop.localhost"]);
        assert_eq!(next.table().len(), 1);
    }

    /// Two dev servers that used one port at different times are two
    /// servers. Handing the first one's name to the second would be worse
    /// than a name that changes, so the row is found by the process that
    /// holds it and not by the port it holds.
    #[test]
    fn a_stopped_servers_name_is_not_handed_to_the_next_server_on_its_port() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        registry.up(
            id(1, 3000),
            alone(Some(process(1, 10))),
            on_branch("/src/shop", "main"),
            upstream(3000),
            "node".into(),
            1,
        );
        registry.down(id(1, 3000), 2);
        registry.up(
            id(2, 3000),
            alone(Some(process(2, 20))),
            on_branch("/src/shop", "fix/cart"),
            upstream(3000),
            "node".into(),
            3,
        );

        // The daemon is replaced while the second server is still running.
        let mut next = Registry::new(Table::from_records(registry.table().records(), DEFAULT_LIMIT));
        let again = next
            .up(
                id(2, 3000),
                alone(Some(process(2, 20))),
                on_branch("/src/shop", "main"),
                upstream(3000),
                "node".into(),
                4,
            )
            .assigned;
        assert_eq!(
            host(&again.name),
            "fix-cart.shop.localhost",
            "its own name, not the one the first server left on this port"
        );
    }

    /// Where the platform cannot say when a process started, nothing is
    /// recorded and nothing is recognised: the branch read now names the
    /// server, as it did before.
    #[test]
    fn without_a_start_time_nothing_is_recorded_beside_the_name() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        registry.up(
            id(1, 3000),
            alone(None),
            on_branch("/src/shop", "main"),
            upstream(3000),
            "node".into(),
            1,
        );
        assert!(
            registry
                .table()
                .iter()
                .all(|(_, entry)| entry.processes.is_empty()),
            "no process to record"
        );
    }

    #[test]
    fn repeated_up_is_ignored() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        up(&mut registry, id(1, 3000), "/src/shop", 1);
        let again = up(&mut registry, id(1, 3000), "/src/shop", 2);
        assert!(!again.first);
        assert_eq!(registry.running().count(), 1);
    }

    #[test]
    fn a_loaded_table_starts_with_nothing_running() {
        let mut before = Registry::new(Table::new(DEFAULT_LIMIT));
        up(&mut before, id(1, 3000), "/src/shop", 1);
        let loaded = Registry::new(Table::from_records(before.table().records(), DEFAULT_LIMIT));
        assert!(loaded.table().iter().all(|(_, entry)| !entry.running));
    }

    #[test]
    fn running_names_survive_a_reclaim() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        up(&mut registry, id(1, 3000), "/src/shop", 1);
        up(&mut registry, id(2, 3001), "/src/shop/apps/api", 1);
        registry.down(id(2, 3001), 2);

        let reclaimed = registry.reclaim(|_| true);
        assert_eq!(reclaimed.len(), 1);
        assert_eq!(reclaimed[0].key.dir, PathBuf::from("/src/shop/apps/api"));
        assert_eq!(registry.table().len(), 1);
    }

    /// The whole of #148: the name a run is told before it starts is the
    /// name its dev server answers on, and it is still the first assignment
    /// when that server finally listens — the page that publishes the URL
    /// has it from the start, and the notification still arrives.
    #[test]
    fn the_name_a_run_is_told_is_the_one_its_dev_server_gets() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let mark = process(8100, 1_789_000_000_000_000);
        let told = reserve(&mut registry, mark, "pnpm dev", "/src/shop/laravel", 1);
        assert_eq!(host(&told.name), "laravel.main.shop.localhost");

        // `pnpm dev` builds first, so Vite listens seconds later and several
        // processes below the run.
        let up = up_under(&mut registry, id(9001, 5174), mark, "/src/shop/laravel", 9);
        assert_eq!(up.assigned.name, told.name);
        assert!(up.assigned.first, "the URL is new, so it is announced");
        assert_eq!(registry.table().len(), 1, "the held row moved to its port");
    }

    /// The reason the name cannot be worked out before the port is seen:
    /// two servers in one directory differ by nothing else, and the second
    /// gets a suffix. Holding the name is what settles it in advance, so
    /// two runs started before either listens cannot be told the same URL.
    #[test]
    fn two_runs_in_one_directory_are_told_two_names() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let first = process(1, 10);
        let second = process(2, 20);
        let one = reserve(&mut registry, first, "pnpm dev", "/src/shop/laravel", 1);
        let two = reserve(
            &mut registry,
            second,
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            1,
        );
        assert_eq!(host(&one.name), "laravel.main.shop.localhost");
        assert_eq!(host(&two.name), "laravel-2.main.shop.localhost");

        // Whichever opens a socket first, each wears the name it was told.
        let later = up_under(&mut registry, id(22, 5175), second, "/src/shop/laravel", 5);
        let earlier = up_under(&mut registry, id(11, 5174), first, "/src/shop/laravel", 6);
        assert_eq!(later.assigned.name, two.name);
        assert_eq!(earlier.assigned.name, one.name);
        assert_eq!(registry.table().len(), 2);
    }

    /// A run that starts two dev servers has one name to give. The first to
    /// listen wears it; the second is named the way any other server is,
    /// rather than being handed a URL another server already answers on.
    #[test]
    fn a_run_that_starts_two_servers_gives_its_name_to_the_first() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let mark = process(1, 10);
        let told = reserve(&mut registry, mark, "composer dev", "/src/shop", 1);

        let first = up_under(&mut registry, id(11, 8001), mark, "/src/shop", 2);
        let second = up_under(&mut registry, id(12, 5174), mark, "/src/shop", 3);
        assert_eq!(first.assigned.name, told.name);
        assert_ne!(second.assigned.name, told.name);
        assert_eq!(host(&second.assigned.name), "main-2.shop.localhost");
    }

    /// Starting the same dev server again is what keeps a URL (ADR 0017),
    /// and asking for its name in advance must not be what breaks that: the
    /// second run of a command is told the name the first one answered on,
    /// not a numbered one.
    #[test]
    fn the_next_run_of_a_command_is_told_the_name_the_last_one_answered_on() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let first = process(1, 10);
        let before = reserve(&mut registry, first, "pnpm dev", "/src/shop/laravel", 1);
        up_under(&mut registry, id(2, 5174), first, "/src/shop/laravel", 2);
        registry.down(id(2, 5174), 3);

        let again = process(4, 40);
        let told = reserve(&mut registry, again, "pnpm dev", "/src/shop/laravel", 4);
        assert_eq!(told.name, before.name);

        // The port it comes back on is not the one it had, which is the
        // ordinary case for a dev server whose port was taken.
        let up = up_under(&mut registry, id(5, 5175), again, "/src/shop/laravel", 5);
        assert_eq!(up.assigned.name, before.name);
        assert!(!up.assigned.first, "the URL existed, so nothing is announced");
        assert_eq!(registry.table().len(), 1, "one row, moved to the new port");
    }

    /// Measured on a real Mac while reviewing #148. A Laravel application's
    /// two dev servers are in one directory, under one name before
    /// collisions are resolved, and one of them had been answering on
    /// `laravel.…` on port 8001. Holding a name for the other on a guess
    /// took that row with it, and the URL in the bookmark started answering
    /// the other application — the one thing ADR 0017 promises will not
    /// happen.
    #[test]
    fn a_held_name_leaves_the_url_another_port_answers_on_where_it_is() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let kept = up(&mut registry, id(1, 8001), "/src/shop/laravel", 1);
        registry.down(id(1, 8001), 2);
        assert_eq!(host(&kept.name), "laravel.main.shop.localhost");

        // Vite's run asks first. Nothing decides which of two terminals the
        // user starts first, so nothing may turn on it.
        let vite = process(2, 20);
        let php = process(3, 30);
        let vite_told = reserve(&mut registry, vite, "pnpm dev", "/src/shop/laravel", 3);
        reserve(
            &mut registry,
            php,
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            3,
        );
        assert_ne!(
            vite_told.name, kept.name,
            "a kept URL is not handed to whichever run happens to ask first"
        );

        let vite_up = up_under(&mut registry, id(4, 5174), vite, "/src/shop/laravel", 4);
        let php_up = up_under(&mut registry, id(5, 8001), php, "/src/shop/laravel", 5);
        assert_eq!(
            vite_up.assigned.name, vite_told.name,
            "the run was told the truth"
        );
        assert_eq!(
            php_up.assigned.name, kept.name,
            "port 8001 keeps the URL it has been answering on"
        );

        // Both rows now know the command that started them, so the round
        // after this one tells both runs the name they answer on, whichever
        // of them asks first.
        registry.down(id(4, 5174), 6);
        registry.down(id(5, 8001), 6);
        let php_next = reserve(
            &mut registry,
            process(6, 60),
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            7,
        );
        let vite_next = reserve(&mut registry, process(7, 70), "pnpm dev", "/src/shop/laravel", 7);
        assert_eq!(php_next.name, kept.name);
        assert_eq!(vite_next.name, vite_told.name);
        assert_eq!(registry.table().len(), 2, "no name was made for either");
    }

    /// A promise lives as long as the mark it was made against (ADR 0025).
    /// A build that fails leaves a name behind for no server, so the next
    /// reservation sweeps it — and a name the run only borrowed stays where
    /// it was, because that one is the user's from before.
    #[test]
    fn a_name_held_for_a_run_that_never_listened_goes_with_the_run() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let started = process(1, 10);
        let kept = reserve(&mut registry, started, "ruby server.rb", "/src/shop", 1);
        up_under(&mut registry, id(2, 8001), started, "/src/shop", 1);
        registry.down(id(2, 8001), 2);

        let borrowed = process(3, 30);
        let made = process(4, 40);
        assert_eq!(
            reserve(&mut registry, borrowed, "ruby server.rb", "/src/shop", 3).name,
            kept.name
        );
        reserve(&mut registry, made, "pnpm dev", "/src/shop/laravel", 3);
        assert_eq!(registry.table().len(), 2);

        let dropped = registry.sweep_reserved(|_| false);
        assert_eq!(dropped.len(), 1, "only the row the promise made");
        assert_eq!(dropped[0].key.dir, PathBuf::from("/src/shop/laravel"));
        assert_eq!(registry.table().len(), 1);
        assert_eq!(
            registry.table().iter().next().unwrap().1.name,
            kept.name,
            "the name that was already the user's is left alone"
        );
    }

    /// A server nobody promised anything to must not walk off with a name a
    /// run is carrying in its environment, even from the same directory.
    #[test]
    fn a_server_started_outside_a_run_does_not_take_a_held_name() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let started = process(1, 10);
        let kept = reserve(&mut registry, started, "ruby server.rb", "/src/shop", 1);
        up_under(&mut registry, id(2, 8001), started, "/src/shop", 1);
        registry.down(id(2, 8001), 2);

        let mark = process(3, 30);
        assert_eq!(
            reserve(&mut registry, mark, "ruby server.rb", "/src/shop", 3).name,
            kept.name
        );

        let other = up(&mut registry, id(4, 9000), "/src/shop", 4);
        assert_ne!(other.name, kept.name);

        let promised = up_under(&mut registry, id(5, 8001), mark, "/src/shop", 5);
        assert_eq!(promised.assigned.name, kept.name);
    }

    /// The regression this file exists to hold: a name is never held on a
    /// guess. A stopped row answering on `main.…` came from somewhere —
    /// another dev server in the same directory, or the same one before
    /// `jiyu run` was put in front of it — and a run that cannot show it
    /// started that server takes a number instead.
    #[test]
    fn a_held_name_is_never_one_a_kept_row_already_has() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let kept = up(&mut registry, id(1, 8001), "/src/shop", 1);
        registry.down(id(1, 8001), 2);

        let told = reserve(&mut registry, process(2, 20), "pnpm dev", "/src/shop", 3);
        assert_eq!(host(&kept.name), "main.shop.localhost");
        assert_eq!(host(&told.name), "main-2.shop.localhost");
        assert_eq!(
            registry.table().get(&key_at(8001)).expect("still there").name,
            kept.name,
            "the kept row was not renamed"
        );
    }

    fn key_at(port: u16) -> Key {
        Key {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some("main".into()),
            dir: PathBuf::from("/src/shop"),
            slot: Slot::Port(port),
        }
    }
}
