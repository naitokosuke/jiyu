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

#[derive(Debug)]
pub struct Registry {
    table: Table,
    running: BTreeMap<ServerId, Running>,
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
        process: Option<Process>,
        placement: Placement,
        upstream: Upstream,
        process_name: String,
        now: u64,
    ) -> Up {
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
        // The same server on another port, or from before jiyu kept ports,
        // takes its old row with it rather than a new name.
        if self.table.get(&key).is_none()
            && let Some(old) = self.moved_here(&key, &placement.origin.base_name())
        {
            self.table.rekey(&old, key.clone());
        }
        let assigned = self.table.assign(key.clone(), &placement.origin, process, now);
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
    /// place, same name before collisions were resolved, and not in use by
    /// anything running.
    ///
    /// The name is what identifies it. Two servers in one directory that
    /// answer to the same name are the case the port is there to tell
    /// apart, so the most recently used row wins and the other keeps its
    /// own.
    fn moved_here(&self, key: &Key, base: &Name) -> Option<Key> {
        let running: Vec<&Key> = self.running.values().map(|r| &r.key).collect();
        self.table
            .iter()
            .filter(|(old, entry)| {
                old.worktree == key.worktree
                    && old.branch == key.branch
                    && old.dir == key.dir
                    && &entry.base == base
                    && !running.contains(old)
            })
            .max_by_key(|(_, entry)| entry.last_used)
            .map(|(old, _)| old.clone())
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

    fn up(registry: &mut Registry, id: ServerId, dir: &str, now: u64) -> Assigned {
        registry
            .up(
                id,
                Some(process(id.pid, u64::from(id.pid))),
                placement(dir),
                upstream(id.port),
                "node".into(),
                now,
            )
            .assigned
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
            Some(process(1, 1)),
            placement("/src/shop"),
            upstream(8100),
            "python".into(),
            1,
        );
        assert!(reloader.assigned.first && !reloader.joined);
        let worker = registry.up(
            id(2, 8100),
            Some(process(2, 2)),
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
            Some(process(3, 3)),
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
                Some(process(87372, 1_789_000_000_000_000)),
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
                Some(process(87372, 1_789_000_000_000_000)),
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
            Some(process(87372, 1_789_000_000_000_000)),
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
                Some(process(87372, 1_789_000_009_000_000)),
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
                Some(process(pid, started_at)),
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
                Some(process(pid, started_at)),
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
            Some(process(1, 10)),
            on_branch("/src/shop", "main"),
            upstream(3000),
            "node".into(),
            1,
        );
        registry.down(id(1, 3000), 2);
        registry.up(
            id(2, 3000),
            Some(process(2, 20)),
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
                Some(process(2, 20)),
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
            None,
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
}
